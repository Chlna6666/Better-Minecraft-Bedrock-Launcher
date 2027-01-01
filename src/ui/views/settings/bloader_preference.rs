// SPDX-FileCopyrightText: 2026 Chlna6666 and BMCBL contributors
// SPDX-License-Identifier: GPL-3.0-only
//! Dedicated, serialized preference save shared by the new and legacy UI.
//! Unrelated SettingsSnapshot saves never mutate this field.
use gpui::*;
use std::sync::atomic::{AtomicBool, Ordering};

use super::state::SettingsPageState as ModernSettings;
use crate::old_ui::components::toast as legacy_toast;
use crate::old_ui::views::settings::state::SettingsPageState as LegacySettings;
use crate::ui::components::toast as modern_toast;

static PENDING: AtomicBool = AtomicBool::new(false);

struct PendingGuard(&'static AtomicBool);
impl PendingGuard {
    fn acquire(flag: &'static AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(flag))
    }
}
impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) fn pending() -> bool {
    PENDING.load(Ordering::Acquire)
}

/// Publish the effective persisted value only after the write has completed.
/// A failed write still reads the cached authoritative setting for UI recovery.
fn commit_with(
    target: bool,
    persist: impl FnOnce(bool) -> std::io::Result<bool>,
    read: impl FnOnce() -> std::io::Result<bool>,
    changed: impl FnOnce(),
) -> (Result<(), String>, Option<bool>) {
    let result = persist(target);
    if matches!(result, Ok(true)) {
        changed();
    }
    let actual = read().ok().or_else(|| result.is_ok().then_some(target));
    (
        result.map(|_| ()).map_err(|error| error.to_string()),
        actual,
    )
}

fn update_ui(cx: &mut App, saving: bool, actual: Option<bool>) {
    if cx.try_global::<ModernSettings>().is_some() {
        cx.update_global(|state: &mut ModernSettings, _| {
            state.bloader_auto_update_saving = saving;
            if let Some(value) = actual {
                state.bloader_auto_update = value;
            }
        });
    }
    if cx.try_global::<LegacySettings>().is_some() {
        cx.update_global(|state: &mut LegacySettings, _| {
            state.bloader_auto_update_saving = saving;
            if let Some(value) = actual {
                state.bloader_auto_update = value;
            }
        });
    }
}

enum SaveToast {
    Modern(modern_toast::ToastId),
    Legacy(legacy_toast::ToastId),
}
impl SaveToast {
    fn new(cx: &mut App, legacy: bool) -> Self {
        if legacy {
            Self::Legacy(legacy_toast::pending(cx, t!("Settings.saving")))
        } else {
            Self::Modern(modern_toast::pending(cx, t!("Settings.saving")))
        }
    }

    fn finish(self, cx: &mut App, result: Result<(), String>) {
        let (success, message) = match result {
            Ok(()) => (true, t!("Settings.saved")),
            Err(error) => {
                tracing::warn!(%error, "BLoader auto-update preference save failed");
                (false, t!("Settings.save_failed_with_error", error = &error))
            }
        };
        match self {
            Self::Modern(id) => modern_toast::resolve(
                cx,
                id,
                if success {
                    modern_toast::ToastKind::Success
                } else {
                    modern_toast::ToastKind::Error
                },
                message,
            ),
            Self::Legacy(id) => legacy_toast::resolve(
                cx,
                id,
                if success {
                    legacy_toast::ToastKind::Success
                } else {
                    legacy_toast::ToastKind::Error
                },
                message,
            ),
        }
    }
}

pub(crate) fn toggle(cx: &mut App, legacy: bool) {
    let selected = if legacy {
        cx.try_global::<LegacySettings>()
            .filter(|s| s.loaded)
            .map(|s| s.bloader_auto_update)
    } else {
        cx.try_global::<ModernSettings>()
            .filter(|s| s.loaded)
            .map(|s| s.bloader_auto_update)
    };
    let Some(current) = selected else {
        if legacy {
            legacy_toast::error(cx, t!("Settings.load_retry"));
        } else {
            modern_toast::error(cx, t!("Settings.load_retry"));
        }
        return;
    };
    let Some(guard) = PendingGuard::acquire(&PENDING) else {
        return;
    };
    update_ui(cx, true, None);
    let feedback = SaveToast::new(cx, legacy);
    cx.spawn(async move |cx| {
        let outcome = crate::tasks::runtime::blocking::run_io(move || {
            commit_with(
                !current,
                crate::config::settings::persist_bloader_auto_update,
                crate::config::settings::read_bloader_auto_update,
                crate::core::minecraft::launcher::bloader::automatic_updates_changed,
            )
        })
        .await;
        let (result, actual) = outcome.unwrap_or_else(|error| (Err(error.to_string()), None));
        let _ = cx.update(move |cx| {
            drop(guard);
            update_ui(cx, false, actual);
            feedback.finish(cx, result);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{AtomicBool, PendingGuard, commit_with};
    use std::cell::Cell;
    #[test]
    fn pending_serializes_new_and_old_ui_requests() {
        static FLAG: AtomicBool = AtomicBool::new(false);
        let first = PendingGuard::acquire(&FLAG).unwrap();
        assert!(PendingGuard::acquire(&FLAG).is_none());
        drop(first);
        assert!(PendingGuard::acquire(&FLAG).is_some());
    }

    #[test]
    fn successful_commit_notifies_only_when_changed_and_reads_effective_value() {
        let cached = Cell::new(true);
        let changed = Cell::new(0);
        let persist = |target| Ok(cached.replace(target) != target);
        let read = || Ok(cached.get());
        let notify = || changed.set(changed.get() + 1);
        assert_eq!(
            commit_with(false, persist, read, notify),
            (Ok(()), Some(false))
        );
        assert_eq!(
            commit_with(false, persist, read, notify),
            (Ok(()), Some(false))
        );
        assert_eq!(changed.get(), 1);
    }

    #[test]
    fn failed_persist_keeps_authoritative_value_and_does_not_notify() {
        let (result, actual) = commit_with(
            false,
            |_| Err(std::io::Error::other("disk failure")),
            || Ok(true),
            || panic!("must not notify"),
        );
        assert!(result.is_err());
        assert_eq!(actual, Some(true));
    }
}
