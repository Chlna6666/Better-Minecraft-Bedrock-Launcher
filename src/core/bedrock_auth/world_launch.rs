//! Intent from a *specific* private GDK map. Contains public identifiers only;
//! never put an OAuth credential, provider payload or selection in game arguments.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Provider {
    Saved,
    #[cfg(windows)]
    System,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Selection {
    Once,
    Launcher,
    Current,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Account {
    pub(crate) xuid: u64,
    pub(crate) provider: Provider,
    pub(crate) selection: Selection,
}

#[cfg(windows)]
fn system_matches(xuid: u64) -> bool {
    let local = local_account_snapshot();
    local.signed_in && !local.verifying && !local.cached_identity && local.xbox_id == Some(xuid)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProviderStatus {
    Ready(Provider),
    Pending,
    Unavailable,
}

fn auth_phase_settled(phase: AuthPhase) -> bool {
    matches!(phase, AuthPhase::SignedOut | AuthPhase::SignedIn | AuthPhase::Error)
}

/// Whether the account snapshot may still change into a launchable state
/// without waiting for an in-flight verification to complete.
pub(crate) fn auth_is_pending(snapshot: &AuthSnapshot) -> bool {
    (!auth_phase_settled(snapshot.phase) && snapshot.accounts.is_empty())
        || local_account_identity_pending()
}

/// Resolve a known launch provider for the dialog. This deliberately does not
/// probe keyrings or verify live identities; the launch flow performs those
/// checks when the user starts the game.
pub(crate) fn provider_status(xuid: u64, snapshot: &AuthSnapshot) -> ProviderStatus {
    if xuid == 0 {
        return ProviderStatus::Unavailable;
    }
    let id = xuid.to_string();
    let saved = snapshot.accounts.iter().any(|profile| profile.xuid == id);
    #[cfg(windows)]
    if system_candidate(xuid)
        && (!saved || snapshot.active_account_id.as_deref() == Some(SYSTEM_LOCAL_ACCOUNT_ID))
    {
        return ProviderStatus::Ready(Provider::System);
    }
    if saved {
        return ProviderStatus::Ready(Provider::Saved);
    }
    if auth_is_pending(snapshot) {
        ProviderStatus::Pending
    } else {
        ProviderStatus::Unavailable
    }
}

#[cfg(windows)]
fn system_candidate(xuid: u64) -> bool {
    local_account_snapshot().xbox_id == Some(xuid)
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn provider(xuid: u64, snapshot: &AuthSnapshot) -> Option<Provider> {
    if xuid == 0 || !auth_phase_settled(snapshot.phase) {
        return None;
    }
    let id = xuid.to_string();
    let saved = snapshot.accounts.iter().any(|p| p.xuid == id);
    #[cfg(windows)]
    if system_matches(xuid)
        && (!saved || snapshot.active_account_id.as_deref() == Some(SYSTEM_LOCAL_ACCOUNT_ID))
    {
        return Some(Provider::System);
    }
    saved.then_some(Provider::Saved)
}

pub(crate) async fn still_present(xuid: u64, provider: Provider) -> bool {
    match provider {
        #[cfg(windows)]
        Provider::System => {
            system_matches(xuid)
                && crate::tasks::runtime::blocking::run_io(move || {
                    crate::core::system_xbox_user::probe_default_user_xuid() == Some(xuid)
                })
                .await
                .unwrap_or(false)
        }
        Provider::Saved => managed::has_saved_login(xuid).await,
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) async fn available(xuid: u64, provider: Provider) -> bool {
    #[cfg(target_os = "linux")]
    if !crate::tasks::runtime::blocking::run_io(
        crate::core::minecraft::launcher::task::supports_world_account_runner,
    )
    .await
    .unwrap_or(false)
    {
        return false;
    }
    #[cfg(windows)]
    if provider == Provider::System {
        return system_matches(xuid)
            && crate::tasks::runtime::blocking::run_io(move || {
                crate::core::system_xbox_user::verify_default_user(xuid)
            })
            .await
            .unwrap_or(false);
    }
    still_present(xuid, provider).await
}

impl Account {
    fn selector(self) -> String {
        match self.provider {
            Provider::Saved => self.xuid.to_string(),
            #[cfg(windows)]
            Provider::System => SYSTEM_LOCAL_ACCOUNT_ID.into(),
        }
    }

    fn matches(self, snapshot: &AuthSnapshot) -> bool {
        snapshot.phase == AuthPhase::SignedIn
            && snapshot.active_account_id.as_deref() == Some(self.selector().as_str())
            && snapshot
                .profile
                .as_ref()
                .is_some_and(|p| p.xuid == self.selector())
            && match self.provider {
                #[cfg(windows)]
                Provider::System => system_matches(self.xuid),
                Provider::Saved => true,
            }
    }
}

/// Keep the decision testable without a keyring, real Xbox account or game.
trait Accounts {
    type Session;
    async fn available(&self, account: Account) -> bool;
    fn selected(&self, account: Account) -> bool;
    async fn select(&self, account: Account) -> Result<(), String>;
    async fn session(&self, account: Account) -> Result<Option<Self::Session>, String>;
}

struct LauncherAccounts;

impl Accounts for LauncherAccounts {
    type Session = PreparedLaunchAuth;
    async fn available(&self, a: Account) -> bool {
        still_present(a.xuid, a.provider).await
    }
    fn selected(&self, a: Account) -> bool {
        a.matches(&AUTH_STATE.1.borrow())
    }
    async fn select(&self, a: Account) -> Result<(), String> {
        if managed_game_running() {
            return Err("请先退出正在运行的游戏，再切换启动器账号".into());
        }
        let mut events = AUTH_STATE.1.clone();
        switch_account(a.selector())?;
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            loop {
                {
                    let snapshot = events.borrow_and_update();
                    if a.matches(&snapshot) {
                        return Ok(());
                    }
                    if matches!(
                        snapshot.phase,
                        AuthPhase::Error | AuthPhase::SignedOut | AuthPhase::SigningOut
                    ) || !snapshot.accounts.iter().any(|p| p.xuid == a.selector())
                    {
                        return Err("地图所属账号未能完成验证，游戏未启动".to_string());
                    }
                }
                events
                    .changed()
                    .await
                    .map_err(|_| "登录状态不可用".to_string())?;
            }
        })
        .await
        .map_err(|_| "等待账号切换超时，游戏未启动".to_string())?
    }
    async fn session(&self, a: Account) -> Result<Option<PreparedLaunchAuth>, String> {
        match a.provider {
            // No managed credential: Windows supplies its own authenticated user.
            // resolve verifies that live user on both sides of this handoff.
            #[cfg(windows)]
            Provider::System
                if a.selection == Selection::Current || available(a.xuid, a.provider).await =>
            {
                Ok(None)
            }
            #[cfg(windows)]
            Provider::System => Err("无法验证 Windows 当前登录的地图所属账号".into()),
            Provider::Saved => {
                let id = a.selector();
                managed::prepare_account_launch(managed::SessionAccount::Specific(&id))
                    .await?
                    .filter(|s| s.xuid == id)
                    .map(Some)
                    .ok_or_else(|| "所选账号验证失败，游戏未启动".into())
            }
        }
    }
}

/// A missing owner never means "launch the game with the default account".
async fn resolve<A: Accounts>(backend: &A, account: Account) -> Result<Option<A::Session>, String> {
    if !backend.available(account).await {
        return Err("地图所属账号已不可用，请返回地图列表选择迁移".into());
    }
    if account.selection == Selection::Current && !backend.selected(account) {
        return Err("当前账号已变化，游戏未启动".into());
    }
    // Authenticate the requested identity before committing a persistent switch.
    let session = backend.session(account).await?;
    if !backend.available(account).await {
        return Err("所选账号已变化，游戏未启动".into());
    }
    if account.selection == Selection::Launcher && !backend.selected(account) {
        backend.select(account).await?;
    }
    if account.selection != Selection::Once && !backend.selected(account) {
        return Err("当前账号已变化，游戏未启动".into());
    }
    Ok(session)
}

pub(crate) async fn prepare(account: Account) -> Result<Option<PreparedLaunchAuth>, String> {
    initialize();
    resolve(&LauncherAccounts, account).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::bedrock_auth::{AuthPhase, AuthSnapshot, XboxProfile};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

    #[derive(Default)]
    struct Fixture {
        selected: AtomicU64,
        saved: AtomicBool,
        revoke: AtomicBool,
        switches: AtomicU64,
        sessions: AtomicU64,
    }
    impl Accounts for Fixture {
        type Session = u64;
        async fn available(&self, a: Account) -> bool {
            a.xuid == 42 && self.saved.load(SeqCst)
        }
        fn selected(&self, a: Account) -> bool {
            self.selected.load(SeqCst) == a.xuid
        }
        async fn select(&self, a: Account) -> Result<(), String> {
            self.switches.fetch_add(1, SeqCst);
            self.selected.store(a.xuid, SeqCst);
            Ok(())
        }
        async fn session(&self, a: Account) -> Result<Option<u64>, String> {
            self.sessions.fetch_add(1, SeqCst);
            if self.revoke.load(SeqCst) {
                self.saved.store(false, SeqCst);
            }
            Ok(Some(a.xuid))
        }
    }
    fn account(selection: Selection) -> Account {
        Account {
            xuid: 42,
            provider: Provider::Saved,
            selection,
        }
    }
    fn fixture() -> Fixture {
        let f = Fixture::default();
        f.selected.store(9, SeqCst);
        f.saved.store(true, SeqCst);
        f
    }
    #[tokio::test]
    async fn once_uses_owner_but_never_changes_default() {
        let f = fixture();
        assert_eq!(resolve(&f, account(Selection::Once)).await, Ok(Some(42)));
        assert_eq!(f.selected.load(SeqCst), 9);
        assert_eq!(f.switches.load(SeqCst), 0);
    }
    #[tokio::test]
    async fn persistent_switch_only_once_and_current_is_pinned() {
        let f = fixture();
        assert!(resolve(&f, account(Selection::Current)).await.is_err());
        assert_eq!(f.sessions.load(SeqCst), 0);
        assert_eq!(
            resolve(&f, account(Selection::Launcher)).await,
            Ok(Some(42))
        );
        assert_eq!(
            resolve(&f, account(Selection::Launcher)).await,
            Ok(Some(42))
        );
        assert_eq!(f.switches.load(SeqCst), 1);
    }
    #[tokio::test]
    async fn revoked_before_choice_or_during_validation_never_falls_back() {
        let f = fixture();
        f.saved.store(false, SeqCst);
        assert!(resolve(&f, account(Selection::Launcher)).await.is_err());
        assert_eq!(f.switches.load(SeqCst), 0);
        assert_eq!(f.sessions.load(SeqCst), 0);
        f.saved.store(true, SeqCst);
        f.revoke.store(true, SeqCst);
        assert!(resolve(&f, account(Selection::Once)).await.is_err());
        assert_eq!(f.selected.load(SeqCst), 9);
    }

    #[test]
    fn provider_status_uses_known_accounts_without_waiting_for_verification() {
        let mut snapshot = AuthSnapshot::signed_out();
        snapshot.accounts.push(XboxProfile {
            xuid: "42".into(),
            gamertag: "Owner".into(),
            display_name: "Owner".into(),
            gamerscore: None,
            avatar_url: None,
        });
        snapshot.phase = AuthPhase::Restoring;
        assert_eq!(
            provider_status(42, &snapshot),
            ProviderStatus::Ready(Provider::Saved)
        );
        let mut loading = AuthSnapshot::signed_out();
        loading.phase = AuthPhase::Restoring;
        assert_eq!(provider_status(42, &loading), ProviderStatus::Pending);
        snapshot.phase = AuthPhase::SignedIn;
        assert_eq!(
            provider_status(42, &snapshot),
            ProviderStatus::Ready(Provider::Saved)
        );
        assert_eq!(provider_status(0, &snapshot), ProviderStatus::Unavailable);
    }
}
