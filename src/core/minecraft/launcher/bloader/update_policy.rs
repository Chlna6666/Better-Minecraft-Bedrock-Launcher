// SPDX-FileCopyrightText: 2026 Chlna6666 and BMCBL contributors
// SPDX-License-Identifier: GPL-3.0-only
//! Small per-architecture update offer queue. No UI or network dependency.
use super::{Architecture, package::Artifact};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tokio::sync::broadcast;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UpdateOffer {
    pub architecture: Architecture,
    pub current_version: String,
    pub available_version: String,
    digest: String,
    pub(super) root: PathBuf,
    pub(super) game: PathBuf,
}

impl UpdateOffer {
    pub(super) fn new(root: &Path, game: &Path, current_version: &str, artifact: &Artifact) -> Self {
        Self {
            architecture: artifact.architecture,
            current_version: current_version.to_owned(),
            available_version: artifact.version.clone(),
            digest: artifact.sha256.clone(),
            root: root.to_owned(),
            game: game.to_owned(),
        }
    }

    pub(super) fn matches(&self, root: &Path, artifact: &Artifact) -> bool {
        self.root == root
            && self.architecture == artifact.architecture
            && self.available_version == artifact.version
            && self.digest == artifact.sha256
    }

    fn same_candidate(&self, other: &Self) -> bool {
        self.architecture == other.architecture
            && self.root == other.root
            && self.available_version == other.available_version
            && self.digest == other.digest
    }

    pub(super) fn still_relevant(&self, current: &super::package::Cached) -> bool {
        let local = semver::Version::parse(&current.payload.version);
        let available = semver::Version::parse(&self.available_version);
        local.ok().zip(available.ok()).is_some_and(|(local, available)| local <= available)
            && !current.artifact.as_ref().is_some_and(|artifact| {
                artifact.sha256 == self.digest
            })
    }
}

/// A verified current bundle makes a differing official release optional.
/// Missing or invalid current always needs installation/repair. Explicit
/// approval authorizes only the displayed digest for that runtime/architecture.
pub(super) fn may_replace(
    has_current: bool,
    auto: bool,
    accepted: Option<&UpdateOffer>,
    root: &Path,
    artifact: &Artifact,
) -> bool {
    !has_current || auto || accepted.is_some_and(|offer| offer.matches(root, artifact))
}

#[derive(Default)]
struct Offers {
    pending: Vec<UpdateOffer>,
    // Only one remembered candidate per architecture, scoped to runtime root.
    // "Later" suppresses repeat automatic prompts for the session, not a
    // deliberately requested refresh, nor a distinct version/digest.
    seen: Vec<UpdateOffer>,
}

impl Offers {
    fn publish(&mut self, offer: UpdateOffer, reopen: bool) -> bool {
        if let Some(existing) = self.pending.iter_mut().find(|p| p.same_candidate(&offer)) {
            // A different enabled instance of this architecture need not
            // redraw the same dialog; keep the most recent validated path.
            let changed = existing.current_version != offer.current_version;
            *existing = offer;
            return changed;
        }
        if !reopen && self.seen.iter().any(|p| p.same_candidate(&offer)) {
            return false;
        }
        self.seen.retain(|p| p.architecture != offer.architecture);
        self.pending.retain(|p| p.architecture != offer.architecture);
        self.seen.push(offer.clone());
        self.pending.push(offer);
        self.pending.sort_by_key(|p| p.architecture.label());
        true
    }

    fn take(&mut self, selected: &[UpdateOffer]) -> Vec<UpdateOffer> {
        let mut removed = Vec::with_capacity(selected.len().min(2));
        self.pending.retain(|offer| {
            if selected.iter().any(|selected| selected.same_candidate(offer)) {
                removed.push(offer.clone());
                false
            } else {
                true
            }
        });
        removed
    }

    fn clear_arch(&mut self, arch: Architecture) -> bool {
        let previous = self.pending.len();
        self.pending.retain(|offer| offer.architecture != arch);
        self.seen.retain(|offer| offer.architecture != arch);
        self.pending.len() != previous
    }

    fn take_for_automatic(&mut self) -> Vec<UpdateOffer> {
        let pending = std::mem::take(&mut self.pending);
        // If automation is switched back off before a task is admitted, it
        // may show the candidate again rather than losing the new choice.
        self.seen.retain(|offer| !pending.iter().any(|p| p.same_candidate(offer)));
        pending
    }
}

static OFFERS: Mutex<Offers> = Mutex::new(Offers { pending: Vec::new(), seen: Vec::new() });

fn events() -> &'static broadcast::Sender<()> {
    static EVENTS: OnceLock<broadcast::Sender<()>> = OnceLock::new();
    EVENTS.get_or_init(|| broadcast::channel(16).0)
}

fn with_offers<T>(operation: impl FnOnce(&mut Offers) -> T) -> T {
    operation(&mut OFFERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

fn notify() { let _ = events().send(()); }

pub(super) fn publish(offer: UpdateOffer, reopen: bool) {
    if with_offers(|offers| offers.publish(offer, reopen)) { notify(); }
}

pub(super) fn clear(arch: Architecture) {
    if with_offers(|offers| offers.clear_arch(arch)) { notify(); }
}

pub(super) fn take(selected: &[UpdateOffer]) -> Vec<UpdateOffer> {
    let removed = with_offers(|offers| offers.take(selected));
    if !removed.is_empty() { notify(); }
    removed
}

pub(super) fn take_for_automatic() -> Vec<UpdateOffer> {
    let removed = with_offers(Offers::take_for_automatic);
    if !removed.is_empty() { notify(); }
    removed
}

pub(crate) fn pending_updates() -> Vec<UpdateOffer> {
    with_offers(|offers| offers.pending.clone())
}

pub(crate) fn subscribe_updates() -> broadcast::Receiver<()> {
    events().subscribe()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn asset(arch: Architecture, version: &str, digest: char) -> Artifact {
        Artifact { version: version.into(), architecture: arch, size: 10, sha256: digest.to_string().repeat(64) }
    }
    fn candidate(arch: Architecture, version: &str, digest: char) -> UpdateOffer {
        UpdateOffer::new(Path::new("runtime"), Path::new("instance/game.exe"), "0.2.136", &asset(arch, version, digest))
    }

    #[test]
    fn optional_update_requires_setting_or_exact_explicit_approval_but_repair_never_does() {
        let root = Path::new("runtime");
        let official = asset(Architecture::X64, "0.2.138", 'a');
        let approved = candidate(Architecture::X64, "0.2.138", 'a');
        assert!(!may_replace(true, false, None, root, &official));
        assert!(may_replace(true, true, None, root, &official));
        assert!(may_replace(false, false, None, root, &official));
        assert!(may_replace(true, false, Some(&approved), root, &official));
        for wrong in [
            asset(Architecture::X64, "0.2.139", 'a'),
            asset(Architecture::X64, "0.2.138", 'b'),
            asset(Architecture::Arm64, "0.2.138", 'a'),
        ] { assert!(!may_replace(true, false, Some(&approved), root, &wrong)); }
        assert!(!may_replace(true, false, Some(&approved), Path::new("other"), &official));
    }

    #[test]
    fn two_arch_offers_dedupe_manual_reopen_and_stale_accept_does_not_consume_newer() {
        let mut state = Offers::default();
        let x = candidate(Architecture::X64, "0.2.138", 'a');
        let arm = candidate(Architecture::Arm64, "0.2.138", 'b');
        assert!(state.publish(x.clone(), false));
        assert!(!state.publish(x.clone(), true));
        assert!(state.publish(arm.clone(), false));
        assert_eq!(state.pending.len(), 2);
        assert_eq!(state.take(std::slice::from_ref(&x)), vec![x.clone()]);
        assert!(!state.publish(x.clone(), false));
        assert!(state.publish(x.clone(), true));
        let newer = candidate(Architecture::X64, "0.2.139", 'c');
        assert!(state.publish(newer.clone(), false));
        assert!(state.take(std::slice::from_ref(&x)).is_empty());
        assert_eq!(state.take(&[newer, arm]).len(), 2);
        assert!(state.pending.is_empty());
    }

    #[test]
    fn enabling_automation_dismisses_pending_and_allows_reoffer_if_disabled_again() {
        let mut state = Offers::default();
        let x = candidate(Architecture::X64, "0.2.138", 'a');
        assert!(state.publish(x.clone(), false));
        assert_eq!(state.take_for_automatic(), vec![x.clone()]);
        assert!(state.pending.is_empty());
        assert!(state.publish(x.clone(), false));
        assert!(state.clear_arch(Architecture::X64));
        assert!(state.publish(x, false));
    }
}
