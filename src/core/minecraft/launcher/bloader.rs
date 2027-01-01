// SPDX-FileCopyrightText: 2026 Chlna6666 and BMCBL contributors
// SPDX-License-Identifier: GPL-3.0-only
// BMCBL upstream: https://github.com/Chlna6666/Better-Minecraft-Bedrock-Launcher
//! Runtime BLoader release lookup, verified per-game-architecture cache and
//! deployment. Launcher and host architecture do not choose the guest DLL.
mod package;
mod update_policy;

use crate::tasks::TaskStage;
use crate::tasks::task_manager::{
    ProgressUpdate, TaskControl, TaskFinishStatus, TaskOptions, TaskType,
    append_task_log, create_task, finish_task, is_cancelled, register_cooperative_cancel,
    reset_progress, set_task_message, task_control, update_progress,
};
use anyhow::{Context, Result, ensure};
pub(crate) use package::{Architecture, Payload};
pub(crate) use update_policy::{UpdateOffer, pending_updates, subscribe_updates};
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const API: &str = "https://api.github.com/repos/Chlna6666/BLoader/releases/latest";
const MAX_METADATA: u64 = 4 * 1024 * 1024;
const CHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(60);
const CACHED_UPDATE_BUDGET: Duration = Duration::from_secs(25);
const FRESH_UPDATE_BUDGET: Duration = Duration::from_secs(180);

#[derive(Debug)]
struct Attempt {
    root: PathBuf,
    completed: Instant,
    failure: Option<String>,
    offer: Option<UpdateOffer>,
}

impl Attempt {
    fn reusable(&self, root: &Path, requested: Instant, force: bool, has_current: bool) -> bool {
        // A concurrent request, including a forced refresh, can use the result
        // completed while it waited. A later explicit retry bypasses TTL.
        if self.root != root || (!has_current && self.failure.is_none()) {
            return false;
        }
        if self.completed >= requested {
            return true;
        }
        !force && self.completed.elapsed() < if self.failure.is_some() {
            RETRY_INTERVAL
        } else {
            CHECK_INTERVAL
        }
    }
}

#[derive(Default)]
struct State {
    last_attempt: Option<Attempt>,
}
static X64: Mutex<State> = Mutex::const_new(State { last_attempt: None });
static ARM64: Mutex<State> = Mutex::const_new(State { last_attempt: None });

static X64_BACKGROUND: AtomicBool = AtomicBool::new(false);
static ARM64_BACKGROUND: AtomicBool = AtomicBool::new(false);
static X64_MANUAL_CHECK: AtomicBool = AtomicBool::new(false);
static ARM64_MANUAL_CHECK: AtomicBool = AtomicBool::new(false);

fn slot(arch: Architecture) -> &'static Mutex<State> {
    match arch { Architecture::X64 => &X64, Architecture::Arm64 => &ARM64 }
}

/// One task-center entry per real game architecture, even if several enabled
/// instances schedule the startup/management check simultaneously.
struct BackgroundGuard(&'static AtomicBool);
impl BackgroundGuard {
    fn acquire(flag: &'static AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok().map(|_| Self(flag))
    }
}
impl Drop for BackgroundGuard {
    fn drop(&mut self) { self.0.store(false, Ordering::Release); }
}

fn background_flag(arch: Architecture) -> &'static AtomicBool {
    match arch { Architecture::X64 => &X64_BACKGROUND, Architecture::Arm64 => &ARM64_BACKGROUND }
}

fn manual_flag(arch: Architecture) -> &'static AtomicBool {
    match arch { Architecture::X64 => &X64_MANUAL_CHECK, Architecture::Arm64 => &ARM64_MANUAL_CHECK }
}

fn automatic_enabled() -> bool {
    // The persisted preference defaults to true. If settings are genuinely
    // unavailable, do not replace a good runtime without affirmative consent.
    crate::config::settings::read_bloader_auto_update().unwrap_or(false)
}

enum NetworkReady {
    Current(Payload),
    Download(package::Artifact, Vec<u8>),
    Deferred(Payload, UpdateOffer),
}

struct Ready {
    payload: Payload,
    /// An offline/current fallback is usable, but doesn't mean an online
    /// release check succeeded. Preserve this distinction through task UI.
    failure: Option<String>,
    offer: Option<UpdateOffer>,
}

impl Ready {
    fn message(&self) -> String {
        let status = if let Some(error) = &self.failure {
            format!("{} · {error}", t!("BLoaderRuntime.offlineCurrent"))
        } else if let Some(offer) = &self.offer {
            format!("{} · {}", t!("BLoaderRuntime.updateAvailable"), offer.available_version)
        } else {
            t!("BLoaderRuntime.ready").to_string()
        };
        format!("BLoader {} ({}) · {status}", self.payload.version, self.payload.architecture.label())
    }
}

fn report(task: Option<&str>, text: String) {
    if let Some(task) = task {
        append_task_log(task, text.clone());
        set_task_message(task, Some(text));
    }
}

fn cancelled(control: Option<&TaskControl>) -> bool {
    control.is_some_and(TaskControl::cancelled_requested)
}

async fn cancelable<T>(
    control: Option<&TaskControl>,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    if let Some(control) = control {
        tokio::select! {
            biased;
            _ = control.wait_cancelled() => anyhow::bail!("BLoader preparation cancelled"),
            result = future => result,
        }
    } else {
        future.await
    }
}

async fn body(
    mut response: reqwest::Response,
    limit: u64,
    control: Option<&TaskControl>,
    progress: impl Fn(u64),
) -> Result<Vec<u8>> {
    response = response
        .error_for_status()
        .map_err(|error| error.without_url())?;
    ensure!(
        response.content_length().is_none_or(|size| size <= limit),
        "BLoader response exceeds limit"
    );
    let mut bytes =
        Vec::with_capacity(response.content_length().unwrap_or_default().min(limit) as usize);
    loop {
        let chunk = cancelable(control, async {
            Ok(
                tokio::time::timeout(Duration::from_secs(15), response.chunk())
                    .await
                    .context("BLoader source stopped responding")?
                    .map_err(|error| error.without_url())?,
            )
        })
        .await?;
        let Some(chunk) = chunk else { break };
        ensure!(
            bytes.len() as u64 + chunk.len() as u64 <= limit,
            "BLoader response exceeds declared size"
        );
        bytes.extend_from_slice(&chunk);
        progress(bytes.len() as u64);
    }
    Ok(bytes)
}

async fn latest(arch: Architecture, control: Option<&TaskControl>) -> Result<package::Artifact> {
    let client = crate::http::proxy::clients::client()?;
    let response = cancelable(control, async {
        Ok(crate::github::api_request(&client, API)
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .map_err(|error| error.without_url())?)
    })
    .await?;
    ensure!(
        response.url().scheme() == "https" && response.url().host_str() == Some("api.github.com"),
        "Unexpected BLoader release metadata origin"
    );
    package::select_release(
        serde_json::from_slice(&body(response, MAX_METADATA, control, |_| {}).await?)?,
        arch,
    )
}

async fn download(
    artifact: &package::Artifact,
    control: Option<&TaskControl>,
    task: Option<&str>,
    standalone: bool,
) -> Result<Vec<u8>> {
    let client = crate::http::proxy::clients::download_client()?;
    let url = artifact.url();
    let candidates = crate::github::configured_download_urls(&url).unwrap_or_else(|_| vec![url]);
    let mut failure = None;
    for candidate in candidates {
        ensure!(!cancelled(control), "BLoader preparation cancelled");
        if !reqwest::Url::parse(&candidate).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
        }) {
            continue;
        }
        report(
            task,
            format!(
                "BLoader {} · {} ({})",
                artifact.version,
                t!("TaskStage.downloading"),
                artifact.architecture.label()
            ),
        );
        // A mirror retry starts a new byte counter. Install/launch parents
        // keep their own totals; only the dedicated dependency task exposes
        // BLoader's byte progress.
        if standalone && let Some(task) = task {
            reset_progress(task, Some(artifact.size), Some(TaskStage::DOWNLOADING));
        }
        let last = std::cell::Cell::new(0);
        let last_bytes = std::cell::Cell::new(0);
        let result = async {
            let response = cancelable(control, async {
                Ok(client
                    .get(candidate)
                    .timeout(Duration::from_secs(45))
                    .send()
                    .await
                    .map_err(|error| error.without_url())?)
            })
            .await?;
            ensure!(
                response.url().scheme() == "https",
                "Insecure BLoader download redirect"
            );
            let bytes = body(response, artifact.size, control, move |done| {
                // Keep parent install/launch counters intact; only update its
                // stage message at 10% increments for this small dependency.
                let percent = (done * 100 / artifact.size).min(100);
                if percent >= last.get() + 10 || percent == 100 {
                    last.set(percent);
                    if let Some(task) = task {
                        if standalone {
                            let advanced = done.saturating_sub(last_bytes.replace(done));
                            update_progress(task, ProgressUpdate::advance(advanced));
                        }
                        set_task_message(task, Some(format!("BLoader {} · {percent}%", artifact.version)));
                    }
                }
            })
            .await?;
            artifact.verify_archive(&bytes)?;
            Ok::<_, anyhow::Error>(bytes)
        }
        .await;
        match result {
            Ok(bytes) => return Ok(bytes),
            Err(error) => failure = Some(error),
        }
    }
    Err(failure.unwrap_or_else(|| anyhow::anyhow!("No trusted BLoader download source")))
}

async fn game_architecture(game: PathBuf) -> Result<Architecture> {
    let arch = crate::tasks::runtime::blocking::run_io(move || Architecture::of_game(&game))
        .await.map_err(anyhow::Error::msg)??;
    #[cfg(target_os = "linux")]
    ensure!(arch == Architecture::X64, "Current Linux GDK Wine/Proton runner supports x64 game payloads only");
    Ok(arch)
}

fn state_result(state: &mut State, root: PathBuf, failure: Option<String>, offer: Option<UpdateOffer>) {
    state.last_attempt = Some(Attempt { root, completed: Instant::now(), failure, offer });
}

/// Re-read the committed runtime after HTTP metadata and again before any
/// replacement. A second launcher may have advanced or damaged it; never
/// authorize an optional update or a fallback from an out-of-date snapshot.
async fn resolve_verified_current(
    root: &Path,
    arch: Architecture,
    game: &Path,
    artifact: &package::Artifact,
    accepted: Option<&UpdateOffer>,
) -> Result<Option<NetworkReady>> {
    let cache_root = root.to_owned();
    let current = crate::tasks::runtime::blocking::run_io(move || package::cached(&cache_root, arch).ok())
        .await.map_err(anyhow::Error::msg)?;
    let Some(current) = current else { return Ok(None) };
    let prior = semver::Version::parse(&current.payload.version)?;
    let remote = semver::Version::parse(&artifact.version)?;
    ensure!(prior <= remote, "Refusing BLoader downgrade");
    if current.artifact.as_ref().is_some_and(|installed| installed.sha256 == artifact.sha256) {
        return Ok(Some(NetworkReady::Current(current.payload)));
    }
    // A same-version replacement with a different digest is also optional
    // while there is a verified current. First installation/repair is not.
    if !update_policy::may_replace(true, automatic_enabled(), accepted, root, artifact) {
        let offer = UpdateOffer::new(root, game, &current.payload.version, artifact);
        return Ok(Some(NetworkReady::Deferred(current.payload, offer)));
    }
    Ok(None)
}

async fn prepare_current(
    state: &mut State,
    root: PathBuf,
    arch: Architecture,
    game: PathBuf,
    requested: Instant,
    force: bool,
    accepted: Option<&UpdateOffer>,
    task: Option<&str>,
    standalone: bool,
    control: Option<Arc<TaskControl>>,
) -> Result<Ready> {
    let cancel = control.as_deref();
    ensure!(!cancelled(cancel), "BLoader preparation cancelled");
    if let Some(accepted) = accepted {
        ensure!(accepted.root == root && accepted.architecture == arch,
            "BLoader runtime location or game architecture changed");
    }
    let game_dir = game.parent().context("Invalid game directory")?.to_owned();
    let cache_root = root.clone();
    // Normal launches within the check interval read only current.bundle.
    // Migration/old cleanup is maintenance on first use or a due/forced
    // check, not a per-launch historical file scan.
    let maintenance = state.last_attempt.as_ref().is_none_or(|attempt|
        attempt.root != root || (force && attempt.completed < requested)
            || attempt.completed.elapsed() >= CHECK_INTERVAL);
    let cached = crate::tasks::runtime::blocking::run_io(move || {
        if !maintenance && let Ok(current) = package::cached(&cache_root, arch) {
            return Some(current);
        }
        package::migrate_cache(&cache_root, arch, Some(&game_dir)).unwrap_or_else(|error| {
            tracing::warn!(%error, architecture=arch.label(), "BLoader current runtime unavailable or migration failed");
            package::cached(&cache_root, arch).ok()
        })
    }).await.map_err(anyhow::Error::msg)?;
    ensure!(!cancelled(cancel), "BLoader preparation cancelled");
    if automatic_enabled() {
        update_policy::clear(arch);
    }
    if let Some(current) = &cached {
        if current.artifact.is_none() {
            report(task, format!("BLoader {} · {}", current.payload.version, t!("BLoaderRuntime.legacy")));
        }
    } else {
        // No verified current means the dependency is mandatory. A stale
        // optional update prompt must not offer "continue" with a broken one.
        update_policy::clear(arch);
    }

    if let Some(attempt) = &state.last_attempt
        && accepted.is_none()
        && !(automatic_enabled() && attempt.offer.is_some())
        && attempt.reusable(&root, requested, force, cached.is_some())
    {
        if let Some(cached) = cached {
            let offer = attempt.offer.as_ref().filter(|offer| offer.still_relevant(&cached)).cloned();
            if let Some(offer) = &offer {
                // "Later" suppresses an automatic check, but an explicit
                // manual check can reopen the same available release.
                update_policy::publish(offer.clone(), force);
            } else if attempt.offer.is_some() {
                update_policy::clear(arch);
            }
            let ready = Ready { payload: cached.payload, failure: attempt.failure.clone(), offer };
            report(task, ready.message());
            return Ok(ready);
        }
        if let Some(failure) = &attempt.failure {
            anyhow::bail!("{failure}");
        }
    }

    report(task, format!("BLoader {} · {}", arch.label(), t!("BLoaderRuntime.checking")));
    if standalone && let Some(task) = task {
        reset_progress(task, None, Some(TaskStage::PREPARING_UPDATE));
    }
    let budget = if cached.is_some() { CACHED_UPDATE_BUDGET } else { FRESH_UPDATE_BUDGET };
    let network = async {
        let artifact = latest(arch, cancel).await?;
        if let Some(resolution) = resolve_verified_current(&root, arch, &game, &artifact, accepted).await? {
            return Ok::<_, anyhow::Error>(resolution);
        }
        let bytes = download(&artifact, cancel, task, standalone).await?;
        Ok(NetworkReady::Download(artifact, bytes))
    };
    let result = cancelable(cancel, async {
        tokio::time::timeout(budget, network).await.context("BLoader update timed out")?
    }).await;
    ensure!(!cancelled(cancel), "BLoader preparation cancelled");

    // A switch toggled off while downloading should keep the valid current,
    // unless the user separately accepted this very release. Recheck both the
    // preference and current integrity before replacing the bundle.
    let result = match result {
        Ok(NetworkReady::Download(artifact, archive)) => {
            match resolve_verified_current(&root, arch, &game, &artifact, accepted).await {
                Ok(Some(NetworkReady::Current(payload))) => Ok((payload, None)),
                Ok(Some(NetworkReady::Deferred(payload, offer))) => Ok((payload, Some(offer))),
                Ok(Some(NetworkReady::Download(..))) => unreachable!("current resolution cannot download"),
                Ok(None) => {
                    let cache_root = root.clone();
                    let control_worker = control.clone();
                    report(task, format!("BLoader {} · {}", artifact.version, t!("TaskStage.verifying")));
                    if standalone && let Some(task) = task {
                        update_progress(task, ProgressUpdate::advance(0).stage(TaskStage::VERIFYING));
                    }
                    crate::tasks::runtime::blocking::run_io(move || {
                        package::publish_cache(&cache_root, &artifact, &archive, || cancelled(control_worker.as_deref()))
                    }).await.map_err(anyhow::Error::msg)?.map(|payload| (payload, None))
                }
                Err(error) => Err(error),
            }
        }
        Ok(NetworkReady::Current(payload)) => Ok((payload, None)),
        Ok(NetworkReady::Deferred(payload, offer)) => Ok((payload, Some(offer))),
        Err(error) => Err(error),
    };
    ensure!(!cancelled(cancel), "BLoader preparation cancelled");

    match result {
        Ok((payload, offer)) => {
            state_result(state, root, None, offer.clone());
            if let Some(offer) = &offer {
                update_policy::publish(offer.clone(), force || accepted.is_some());
            } else {
                update_policy::clear(arch);
            }
            let ready = Ready { payload, failure: None, offer };
            report(task, ready.message());
            Ok(ready)
        }
        Err(error) => {
            let failure = error.to_string();
            state_result(state, root.clone(), Some(failure.clone()), None);
            // Revalidate the actually committed current at fallback time.
            // A concurrent publisher may have replaced it; do not deploy a
            // previous generation kept in memory after a successful update.
            let fallback = crate::tasks::runtime::blocking::run_io(move || package::cached(&root, arch).ok())
                .await.map_err(anyhow::Error::msg)?;
            ensure!(!cancelled(cancel), "BLoader preparation cancelled");
            if let Some(current) = fallback {
                let ready = Ready { payload: current.payload, failure: Some(failure), offer: None };
                report(task, ready.message());
                Ok(ready)
            } else {
                update_policy::clear(arch);
                Err(error)
            }
        }
    }
}
async fn for_game(
    game: &Path, task: Option<&str>, force: bool, deploy: bool,
) -> Result<Ready> {
    let requested = Instant::now();
    let control = task.and_then(task_control);
    let arch = game_architecture(game.to_owned()).await?;
    let root = crate::utils::file_ops::runtime_dir();
    let mut state = cancelable(control.as_deref(), async { Ok(slot(arch).lock().await) }).await?;
    let ready = prepare_current(&mut state, root, arch, game.to_owned(), requested, force, None, task, false, control.clone()).await?;
    if !deploy {
        return Ok(ready);
    }
    // Hold the same architecture operation lock across deployment: another
    // local check cannot replace the runtime mid-preparation. A game always
    // receives a matching, verified DLL and diagnostic EXE as a pair.
    let version = ready.payload.version.clone();
    let failure = ready.failure.clone();
    let offer = ready.offer.clone();
    let game = game.to_owned();
    let control_worker = control.clone();
    let payload = ready.payload;
    let payload = crate::tasks::runtime::blocking::run_io(move || {
        ensure!(!cancelled(control_worker.as_deref()), "BLoader preparation cancelled");
        package::deploy(&game, &payload)?;
        Ok::<_, anyhow::Error>(payload)
    }).await.map_err(anyhow::Error::msg)??;
    report(task, format!("BLoader: {version} ({})", arch.label()));
    Ok(Ready { payload, failure, offer })
}

/// Cache-only check for installer/management. It never edits the game EXE,
/// instance DLLs, or running game.
pub(crate) async fn check_game(game: &Path, task: Option<&str>, force: bool) -> Result<String, String> {
    for_game(game, task, force, false).await.map(|ready| ready.payload.version)
        .map_err(|error| format!("{} · {error:#}", t!("BLoaderRuntime.notReady")))
}

/// Ensure current runtime and deploy its pair before the caller alters the
/// game's PE imports. Every launch checks the real target architecture and
/// current validity, with bounded TTL for release-network checks.
pub(crate) async fn prepare(game: &Path, task: Option<&str>) -> Result<String, String> {
    for_game(game, task, false, true).await.map(|ready| ready.payload.version)
        .map_err(|error| format!("{} · {error:#}", t!("BLoaderRuntime.unavailable")))
}

/// An enabled instance with a missing/invalid executable is an explicit
/// runtime check failure, not an invisible success or a download for an
/// inferred architecture.
pub(crate) fn schedule_failed_check(error: String) {
    if let Ok(task) = create_task(
        TaskOptions::new(format!("BLoader · {}", t!("BLoaderRuntime.updateTask")), TaskStage::PREPARING_UPDATE)
            .kind(TaskType::Transfer)
    ) {
        let message = format!("{} · {error}", t!("BLoaderRuntime.notReady"));
        append_task_log(&task, message.clone());
        finish_task(&task, TaskFinishStatus::Error, Some(message));
    }
}

/// A global manual check with nothing installed/enabled is a completed check,
/// not a false download or a guessed target architecture.
pub(crate) fn schedule_no_eligible_check() {
    if let Ok(task) = create_task(
        TaskOptions::new(format!("BLoader · {}", t!("BLoaderRuntime.updateTask")), TaskStage::PREPARING_UPDATE)
            .kind(TaskType::Transfer)
    ) {
        finish_task(&task, TaskFinishStatus::Completed, Some(t!("BLoaderRuntime.noEnabledInstances").to_string()));
    }
}

pub(crate) fn dismiss_updates(offers: &[UpdateOffer]) {
    let _ = update_policy::take(offers);
}

pub(crate) fn install_updates(offers: Vec<UpdateOffer>) {
    // Claim only offers which are still pending. A stale UI or double click
    // cannot start a second transfer or authorize a newer unseen digest.
    for offer in update_policy::take(&offers) {
        schedule_operation(offer.game.clone(), true, Some(offer), false);
    }
}

/// Settings invokes this after a successfully persisted preference change.
/// Enabling background updates consumes outstanding reminders and refreshes
/// them without a modal; toggling off does not abort a mandatory repair.
pub(crate) fn automatic_updates_changed() {
    if automatic_enabled() {
        for offer in update_policy::take_for_automatic() {
            schedule_operation(offer.game, false, None, true);
        }
    }
}

/// Queue a non-blocking, architecture-coalesced cache-only check. Startup
/// supplies enabled installed instances; settings supply the instance just
/// enabled or explicitly refreshed. The task center owns cancellation,
/// progress, and the offline-current vs not-ready result.
pub(crate) fn schedule_check(game: PathBuf, force: bool) {
    schedule_operation(game, force, None, false);
}

fn schedule_operation(game: PathBuf, force: bool, accepted: Option<UpdateOffer>, preference_enabled: bool) {
    let requested = Instant::now();
    if let Err(error) = crate::tasks::runtime::spawn_io(async move {
        let arch = match game_architecture(game.clone()).await {
            Ok(arch) => arch,
            Err(error) => {
                // Relevant enabled instances with an invalid executable must
                // surface the reason, not silently look successfully checked.
                schedule_failed_check(format!("{error:#}"));
                tracing::warn!(%error, "BLoader runtime check could not determine game architecture");
                return;
            }
        };
        // Keep automatic checks and manual checks separately coalesced. An
        // explicit install must queue behind the check which emitted its
        // offer, even if that TaskCenter entry has not just finished yet.
        let _background = if accepted.is_some() || preference_enabled {
            None
        } else {
            let flag = if force { manual_flag(arch) } else { background_flag(arch) };
            let Some(guard) = BackgroundGuard::acquire(flag) else { return; };
            Some(guard)
        };
        let root = crate::utils::file_ops::runtime_dir();
        let task = match create_task(
            TaskOptions::new(format!("BLoader · {}", t!("BLoaderRuntime.updateTask")), TaskStage::PREPARING_UPDATE)
                .detail(arch.label()).kind(TaskType::Transfer)
        ) {
            Ok(task) => task,
            Err(error) => {
                tracing::warn!(%error, "Failed to create BLoader runtime task");
                return;
            }
        };
        register_cooperative_cancel(task.clone());
        let control = task_control(&task);
        let outcome = async {
            let mut state = cancelable(control.as_deref(), async { Ok(slot(arch).lock().await) }).await?;
            prepare_current(&mut state, root, arch, game, requested, force, accepted.as_ref(), Some(&task), true, control.clone()).await
        }.await;
        match outcome {
            _ if is_cancelled(&task) => finish_task(&task, TaskFinishStatus::Cancelled, None),
            Ok(ready) => {
                // Explicit network refresh failure is an error even if the
                // verified runtime remains available. Automatic readiness
                // checks can finish with an explicit offline-current notice.
                let status = if force && ready.failure.is_some() { TaskFinishStatus::Error } else { TaskFinishStatus::Completed };
                finish_task(&task, status, Some(ready.message()));
            }
            Err(error) => {
                let message = format!("{} · {error}", t!("BLoaderRuntime.notReady"));
                append_task_log(&task, message.clone());
                finish_task(&task, TaskFinishStatus::Error, Some(message));
            }
        }
    }) {
        tracing::warn!(%error, "Failed to schedule BLoader runtime check");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_ttl_is_arch_root_and_current_aware_and_coalesces_waiters() {
        let root = PathBuf::from("runtime-a");
        let now = Instant::now();
        let recent = Attempt { root: root.clone(), completed: now - Duration::from_secs(1), failure: None, offer: None };
        assert!(recent.reusable(&root, now, false, true));
        assert!(!recent.reusable(&root, now, true, true));
        assert!(!recent.reusable(&root, now, false, false));
        assert!(!recent.reusable(Path::new("runtime-b"), now, false, true));
        assert!(recent.reusable(&root, now - Duration::from_secs(2), true, true));
        let stale = Attempt { root: root.clone(), completed: now - (CHECK_INTERVAL + Duration::from_secs(1)), failure: None, offer: None };
        assert!(!stale.reusable(&root, now, false, true));
        let failed = Attempt { root: root.clone(), completed: now - Duration::from_secs(1), failure: Some("offline".into()), offer: None };
        assert!(failed.reusable(&root, now, false, false));
        assert!(!failed.reusable(&root, now, true, false));
        assert!(failed.reusable(&root, now - Duration::from_secs(2), true, false));
    }

    #[test]
    fn background_arch_guard_coalesces_and_releases_on_all_exits() {
        static ONE: AtomicBool = AtomicBool::new(false);
        static OTHER: AtomicBool = AtomicBool::new(false);
        let guard = BackgroundGuard::acquire(&ONE).unwrap();
        let other = BackgroundGuard::acquire(&OTHER).unwrap();
        assert!(BackgroundGuard::acquire(&ONE).is_none());
        drop(guard);
        assert!(BackgroundGuard::acquire(&ONE).is_some());
        assert!(BackgroundGuard::acquire(&OTHER).is_none());
        drop(other);
        assert!(BackgroundGuard::acquire(&OTHER).is_some());
    }
}
