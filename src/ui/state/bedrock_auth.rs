use crate::core::bedrock_auth::{AuthPhase, AuthSnapshot, XboxProfile};
use crate::core::minecraft::player_directory::AccountIndex;
use crate::ui::animation::{SpringValue, apple_spring};
use crate::ui::theme::tokens::motion;
use gpui::{
    App, AssetLease, AssetLocation, BorrowAppContext as _, Global, ImageCacheError, RenderImage,
    ResourceImageLoader,
};
use std::time::Instant;
use std::{collections::HashMap, path::PathBuf, sync::Arc};

fn account_motion(value: f32, response: f32) -> SpringValue {
    SpringValue::new(value).with_spring(apple_spring(response, 1.0))
}

pub(crate) struct AccountRow {
    pub(crate) profile: XboxProfile,
    pub(crate) presence: SpringValue,
}

type AvatarLease = AssetLease<Result<Arc<RenderImage>, ImageCacheError>>;

pub(crate) struct BedrockAuthState {
    avatar_preloads: HashMap<PathBuf, AvatarLease>,
    pub(crate) snapshot: AuthSnapshot,
    pub(crate) player_directories: AccountIndex<gpui::SharedString>,
    system_player: Option<(u64, String)>,
    player_index_generation: u64,
    pub(crate) account_page_active: bool,
    pub(crate) device_login_dialog_open: bool,
    pub(crate) pending_delete_account_id: Option<String>,
    pub(crate) rows: Vec<AccountRow>,
    pub(crate) feedback: Option<String>,
    pub(crate) copied: Option<&'static str>,
    pub(crate) retry_account_id: Option<String>,
    pub(crate) keyboard_navigation: bool,
}

impl Default for BedrockAuthState {
    fn default() -> Self {
        Self {
            snapshot: AuthSnapshot::signed_out(),
            player_directories: AccountIndex::default(),
            system_player: None,
            player_index_generation: 0,
            avatar_preloads: HashMap::new(),
            account_page_active: false,
            device_login_dialog_open: false,
            pending_delete_account_id: None,
            rows: Vec::new(),
            feedback: None,
            copied: None,
            retry_account_id: None,
            keyboard_navigation: false,
        }
    }
}

impl Global for BedrockAuthState {}

impl BedrockAuthState {
    pub(crate) fn request_account_deletion(&mut self, account_id: String) {
        if crate::core::bedrock_auth::is_system_local_account(&account_id) {
            self.pending_delete_account_id = None;
            return;
        }
        self.pending_delete_account_id = Some(account_id);
    }

    pub(crate) fn clear_account_deletion(&mut self) {
        self.pending_delete_account_id = None;
    }

    fn schedule_player_index(&mut self, snapshot: &AuthSnapshot, cx: &mut App) {
        fn names(snapshot: &AuthSnapshot) -> impl Iterator<Item = (&str, &str)> {
            snapshot.profile.iter().chain(snapshot.accounts.iter())
                .map(|profile| (profile.xuid.as_str(), profile.gamertag.trim()))
        }
        let system = crate::core::bedrock_auth::system_player_identity();
        if system == self.system_player && names(&self.snapshot).eq(names(snapshot)) {
            return;
        }
        self.system_player = system.clone();
        self.player_index_generation = self.player_index_generation.wrapping_add(1);
        let generation = self.player_index_generation;
        // Do not expose names for a removed account while the new index is in flight.
        self.player_directories = AccountIndex::default();
        let profiles: Vec<_> = names(snapshot).map(|(id, name)| (id.to_owned(), name.to_owned())).collect();
        let build = cx.background_executor().spawn(async move {
            AccountIndex::new(profiles.iter().filter_map(|(id, name)| {
                if name.is_empty() {
                    return None;
                }
                Some((id.parse::<u64>().ok()?, gpui::SharedString::from(name.as_str())))
            }).chain(system.iter().map(|(xuid, name)| (*xuid, gpui::SharedString::from(name.as_str())))))
        });
        cx.spawn(async move |cx| {
            let index = build.await;
            let _ = cx.update(|cx| {
                if cx.global::<BedrockAuthState>().player_index_generation != generation {
                    return;
                }
                cx.update_global(|state: &mut BedrockAuthState, _| {
                    state.player_directories = index;
                });
            });
        }).detach();
    }

    fn apply_snapshot(&mut self, snapshot: AuthSnapshot, now: Instant) {
        // Auth phases update contents without navigating or stealing focus.
        if self.snapshot.phase != snapshot.phase {
            self.copied = None;
            self.feedback = None;
            self.pending_delete_account_id = None;
        }
        if matches!(snapshot.phase, AuthPhase::SignedIn | AuthPhase::SignedOut)
            && self.retry_account_id.as_deref() == snapshot.active_account_id.as_deref()
        {
            self.retry_account_id = None;
        }
        self.sync_rows(&snapshot, now);
        if self
            .pending_delete_account_id
            .as_ref()
            .is_some_and(|id| !snapshot.accounts.iter().any(|profile| &profile.xuid == id))
        {
            self.pending_delete_account_id = None;
        }
        self.snapshot = snapshot;
    }

    fn sync_rows(&mut self, snapshot: &AuthSnapshot, now: Instant) {
        self.rows
            .retain(|row| row.presence.target() > 0.0 || row.presence.is_animating(now));
        for row in &mut self.rows {
            let profile = snapshot
                .accounts
                .iter()
                .find(|profile| profile.xuid == row.profile.xuid);
            row.presence.retarget(f32::from(profile.is_some()), now);
            if let Some(profile) = profile {
                row.profile = profile.clone();
            }
        }
        for profile in &snapshot.accounts {
            if !self.rows.iter().any(|row| row.profile.xuid == profile.xuid) {
                let mut presence = account_motion(
                    f32::from(!self.account_page_active),
                    motion::FEEDBACK_RESPONSE,
                );
                presence.retarget(1.0, now);
                self.rows.push(AccountRow {
                    profile: profile.clone(),
                    presence,
                });
            }
        }
    }
}

fn apply_profile_avatar_path(profile: &mut crate::core::bedrock_auth::XboxProfile) {
    if crate::core::bedrock_auth::is_system_local_account(&profile.xuid) {
        return;
    }
    profile.avatar_url = crate::core::xbox_avatar_cache::cached_avatar_path(profile)
        .map(|path| path.to_string_lossy().into_owned());
}

fn apply_cached_avatar_paths(snapshot: &mut AuthSnapshot) {
    if let Some(profile) = snapshot.profile.as_mut() {
        apply_profile_avatar_path(profile);
    }
    for profile in &mut snapshot.accounts {
        apply_profile_avatar_path(profile);
    }
}

fn warm_avatar_images(state: &mut BedrockAuthState, cx: &mut App) {
    // Real cache files are bounded thumbnails, not remote URLs. Keep the
    // active row and the first saved rows decoded independently of the account page.
    let paths = state
        .snapshot
        .profile
        .iter()
        .chain(state.snapshot.accounts.iter())
        .filter_map(|profile| profile.avatar_url.as_ref())
        .map(PathBuf::from)
        .take(9)
        .collect::<Vec<_>>();
    state.avatar_preloads.retain(|path, _| paths.contains(path));
    for path in paths {
        state
            .avatar_preloads
            .entry(path.clone())
            .or_insert_with(|| {
                cx.fetch_asset::<ResourceImageLoader>(&AssetLocation::Path(path.into()))
            });
    }
}

pub(crate) fn start_event_bridge(cx: &mut App) {
    cx.spawn_stream(crate::core::xbox_avatar_cache::event_stream(), |_, cx| {
        cx.update_global(|state: &mut BedrockAuthState, cx| {
            apply_cached_avatar_paths(&mut state.snapshot);
            for row in &mut state.rows {
                apply_profile_avatar_path(&mut row.profile);
            }
            warm_avatar_images(state, cx);
        });
    })
    .detach();

    let mut last_player = None;
    cx.spawn_stream(
        crate::core::bedrock_auth::event_stream(),
        move |mut snapshot, cx| {
            let mut profiles = snapshot.accounts.clone();
            if let Some(active_profile) = snapshot.profile.clone()
                && !profiles
                    .iter()
                    .any(|profile| profile.xuid == active_profile.xuid)
            {
                profiles.push(active_profile);
            }
            crate::core::xbox_avatar_cache::refresh_profiles(profiles);
            apply_cached_avatar_paths(&mut snapshot);

            cx.update_global(|state: &mut BedrockAuthState, cx| {
                state.schedule_player_index(&snapshot, cx);
                state.apply_snapshot(snapshot, Instant::now());
                warm_avatar_images(state, cx);
            });
            let player = crate::ui::components::gdk_player::active_xuid(cx);
            if player != last_player {
                last_player = player;
                if let Some(xuid) = player {
                    crate::ui::views::manage::state::follow_account(xuid, cx);
                    crate::old_ui::views::manage::state::follow_account(xuid, cx);
                }
            }
        },
    )
    .detach();

    // Startup schedules both independent account preloads before GPUI starts.
    // The UI layer only subscribes to the retained watch-channel results.
}

#[cfg(test)]
mod tests;
