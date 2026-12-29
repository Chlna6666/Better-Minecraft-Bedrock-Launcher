//! Account choices are resolved from current identities, not the directory label.
use super::*;
use crate::core::bedrock_auth::{
    self, AuthPhase, AuthSnapshot,
    world_launch::{Account, Provider, ProviderStatus, Selection},
};
use crate::core::minecraft::player_directory::{self, Identity};
use crate::ui::{
    components::{button, dialog, gdk_player},
    state::bedrock_auth::BedrockAuthState,
};

#[derive(Clone)]
pub(super) struct Prompt {
    serial: u64,
    instance: SharedString,
    key: SharedString,
    path: SharedString,
    folder: SharedString,
    name: SharedString,
    handle: modal::DismissHandle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TargetState {
    Pending,
    Unavailable,
    Ready { xuid: u64, provider: Provider },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PromptStatus {
    Checking,
    Available,
    Unavailable,
}

pub(super) fn active(cx: &App) -> Option<u64> {
    let state = cx.try_global::<BedrockAuthState>()?;
    let auth = &state.snapshot;
    let id = auth.active_account_id.as_deref()?;
    if auth.phase != AuthPhase::SignedIn
        || state.pending_delete_account_id.as_deref() == Some(id)
        || auth.profile.as_ref().is_none_or(|p| p.xuid != id)
        || !auth.accounts.iter().any(|p| p.xuid == id)
    {
        return None;
    }
    let xuid = gdk_player::active_xuid(cx)?;
    #[cfg(windows)]
    if bedrock_auth::is_system_local_account(id) && candidate(xuid, cx) != Some(Provider::System) {
        return None;
    }
    Some(xuid)
}

fn auth_snapshot(cx: &App) -> Option<&AuthSnapshot> {
    cx.try_global::<BedrockAuthState>()
        .map(|state| &state.snapshot)
}

fn known_xuids(cx: &App) -> Vec<u64> {
    let mut ids = Vec::new();
    if let Some(state) = cx.try_global::<BedrockAuthState>() {
        for profile in state
            .snapshot
            .profile
            .iter()
            .chain(state.snapshot.accounts.iter())
        {
            if let Ok(xuid) = profile.xuid.parse::<u64>()
                && xuid != 0
                && !ids.contains(&xuid)
            {
                ids.push(xuid);
            }
        }
    }
    if let Some((xuid, _)) = bedrock_auth::system_player_identity()
        && xuid != 0
        && !ids.contains(&xuid)
    {
        ids.push(xuid);
    }
    ids
}

fn resolve_owner(evidence: player_directory::Evidence, cx: &App) -> Option<u64> {
    match evidence.identity() {
        Identity::Shared | Identity::Conflict => return None,
        Identity::Xbox(xuid) => return Some(xuid),
        Identity::Unknown => {}
    }
    let mut matched = None;
    for xuid in known_xuids(cx) {
        if evidence.matches(xuid) {
            if matched.is_some_and(|previous| previous != xuid) {
                return None;
            }
            matched = Some(xuid);
        }
    }
    matched
}

fn directory_evidence(folder: &str, cx: &App) -> Option<player_directory::Evidence> {
    cx.try_global::<ManagePageState>()?
        .gdk_users
        .iter()
        .find(|user| user.folder_name.as_ref() == folder)
        .map(|user| user.directory_evidence)
}

fn owner(folder: &str, cx: &App) -> Option<u64> {
    let evidence = directory_evidence(folder, cx)?;
    resolve_owner(evidence, cx)
}

fn account_name(xuid: u64, cx: &App) -> Option<SharedString> {
    if let Some(state) = cx.try_global::<BedrockAuthState>() {
        let profile = state
            .snapshot
            .profile
            .iter()
            .chain(state.snapshot.accounts.iter())
            .find(|profile| profile.xuid.parse::<u64>().ok() == Some(xuid));
        if let Some(profile) = profile {
            let name = profile.gamertag.trim();
            if !name.is_empty() {
                return Some(SharedString::from(name.to_owned()));
            }
        }
    }
    if let Some((id, name)) = bedrock_auth::system_player_identity()
        && id == xuid
        && !name.trim().is_empty()
    {
        return Some(SharedString::from(name));
    }
    gdk_player::index(cx).and_then(|index| index.name(xuid)).cloned()
}

fn target(folder: &str, cx: &App) -> TargetState {
    let Some(snapshot) = auth_snapshot(cx) else {
        return TargetState::Unavailable;
    };
    let Some(evidence) = directory_evidence(folder, cx) else {
        return TargetState::Unavailable;
    };
    if matches!(evidence.identity(), Identity::Shared | Identity::Conflict) {
        return TargetState::Unavailable;
    }
    let Some(xuid) = resolve_owner(evidence, cx) else {
        return if bedrock_auth::world_launch::auth_is_pending(snapshot) {
            TargetState::Pending
        } else {
            TargetState::Unavailable
        };
    };
    match bedrock_auth::world_launch::provider_status(xuid, snapshot) {
        ProviderStatus::Ready(provider) => TargetState::Ready { xuid, provider },
        ProviderStatus::Pending => TargetState::Pending,
        ProviderStatus::Unavailable => TargetState::Unavailable,
    }
}

fn status(p: &Prompt, cx: &App) -> PromptStatus {
    match target(p.folder.as_ref(), cx) {
        TargetState::Pending => PromptStatus::Checking,
        TargetState::Unavailable => PromptStatus::Unavailable,
        TargetState::Ready { .. } => PromptStatus::Available,
    }
}

#[cfg(target_os = "windows")]
fn candidate(id: u64, cx: &App) -> Option<Provider> {
    let auth = cx.try_global::<BedrockAuthState>()?;
    if auth
        .pending_delete_account_id
        .as_ref()
        .is_some_and(|a| a == &id.to_string())
    {
        return None;
    }
    bedrock_auth::world_launch::provider(id, &auth.snapshot)
}

fn launch(version: &ManagedVersionEntry, asset: &ManageAssetEntry, account: Account, cx: &mut App) {
    let folder: String = byte_serialize(asset.folder_name.as_bytes()).collect();
    let descriptor = version.launch_descriptor(Some(format!("minecraft://?load={folder}").into()));
    if crate::ui::hooks::launcher::start_with_account(descriptor, Some(account), cx).is_none() {
        toast::error(cx, t!("MapAccount.busy"));
    }
}

pub(super) fn request(
    this: &mut ManagePageView,
    version: &ManagedVersionEntry,
    asset: &ManageAssetEntry,
    cx: &mut Context<ManagePageView>,
) {
    let Some(folder) = asset.gdk_user.clone() else {
        return;
    };
    let state = cx.global::<ManagePageState>();
    if state.selected().is_none_or(|v| v.path != version.path)
        || !state
            .assets
            .iter()
            .any(|a| a.key == asset.key && a.file_path == asset.file_path)
    {
        toast::error(cx, t!("AccountTransfer.changed"));
        return;
    }
    if let TargetState::Ready { xuid, provider } = target(folder.as_ref(), cx)
        && active(cx) == Some(xuid)
    {
        return launch(
            version,
            asset,
            Account {
                xuid,
                provider,
                selection: Selection::Current,
            },
            cx,
        );
    }
    static REQUESTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = REQUESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    this.world_account = Some(Prompt {
        serial,
        instance: version.path.clone(),
        key: asset.key.clone(),
        path: asset.file_path.clone(),
        folder,
        name: asset.display_name.clone(),
        handle: modal::DismissHandle::new(),
    });
    cx.notify();
}

#[derive(Clone, Copy)]
enum Choice {
    Launch(Selection),
    Transfer,
}

fn context<'a>(p: &Prompt, cx: &'a App) -> Option<(&'a ManagedVersionEntry, &'a ManageAssetEntry)> {
    let state = cx.global::<ManagePageState>();
    let version = state.selected().filter(|v| v.path == p.instance)?;
    let asset = state.assets.iter().find(|a| {
        a.key == p.key && a.file_path == p.path && a.gdk_user.as_ref() == Some(&p.folder)
    })?;
    Some((version, asset))
}

fn choose(view: &mut ManagePageView, choice: Choice, cx: &mut Context<ManagePageView>) {
    let Some(p) = view.world_account.clone() else {
        return;
    };
    let Some((version, asset)) = context(&p, cx).map(|(version, asset)| (version.clone(), asset.clone()))
    else {
        view.world_account = None;
        cx.notify();
        toast::error(cx, t!("AccountTransfer.changed"));
        return;
    };
    match choice {
        Choice::Launch(selection) => {
            let TargetState::Ready { xuid, provider } = target(&p.folder, cx) else {
                cx.notify();
                return;
            };
            view.world_account = None;
            launch(
                &version,
                &asset,
                Account {
                    xuid,
                    provider,
                    selection,
                },
                cx,
            );
            cx.notify();
        }
        Choice::Transfer => {
            if let Some(xuid) = active(cx)
                && transfer::can_transfer_to(cx.global::<ManagePageState>(), &asset, xuid, cx)
            {
                view.world_account = None;
                view.request_transfer_to(Some(p.key), Some(xuid), cx);
            } else {
                cx.notify();
            }
        }
    }
}

pub(super) fn render(
    p: &Prompt,
    c: &ThemeColors,
    view: WeakEntity<ManagePageView>,
    viewport: Size<Pixels>,
    cx: &App,
) -> AnyElement {
    let status = status(p, cx);
    let checking = matches!(status, PromptStatus::Checking);
    let can_launch = matches!(status, PromptStatus::Available) && context(p, cx).is_some();
    let can_transfer = context(p, cx)
        .zip(active(cx))
        .is_some_and(|((_, asset), xuid)| {
            transfer::can_transfer_to(cx.global::<ManagePageState>(), asset, xuid, cx)
        });
    let action =
        |id: &'static str, label: SharedString, selection: Choice, primary: bool, enabled: bool| {
            let v = view.clone();
            let button = if primary {
                button::primary_button(c, id, label)
            } else {
                button::secondary_button(c, id, label)
            };
            button
                .debug_selector(move || id.to_owned())
                .w_full()
                .min_h(px(36.))
                .when(enabled, |b| {
                    b.on_click(move |_, _, cx| {
                        let _ = v.update(cx, |v, cx| choose(v, selection, cx));
                    })
                })
                .when(!enabled, |b| b.opacity(0.45).tab_index(-1))
                .into_any_element()
        };
    let owner_name = owner(p.folder.as_ref(), cx)
        .and_then(|id| account_name(id, cx))
        .unwrap_or_else(|| t!("ManagePage.unknown_player"));
    let close = p.handle.clone();
    let mut body = v_stack()
        .id("world-account-choices")
        .min_h(px(0.))
        .overflow_y_scrollbar()
        .gap(px(9.))
        .px(px(20.))
        .pb(px(20.))
        .child(
            div()
                .line_height(px(20.))
                .text_size(px(13.))
                .text_color(c.text_secondary)
                .child(if can_launch {
                    t!(
                        "MapAccount.available",
                        name = p.name.as_ref(),
                        owner = owner_name.as_ref()
                    )
                } else if checking {
                    t!("MapAccount.checking", name = p.name.as_ref())
                } else {
                    t!("MapAccount.unavailable", name = p.name.as_ref())
                }),
        );
    if can_launch {
        body = body
            .child(action(
                "map-launch-once",
                t!("MapAccount.once"),
                Choice::Launch(Selection::Once),
                true,
                true,
            ))
            .child(action(
                "map-launch-switch",
                t!("MapAccount.switch"),
                Choice::Launch(Selection::Launcher),
                false,
                true,
            ));
    }
    body = body.child(action(
        "map-launch-transfer",
        t!("MapAccount.transfer"),
        Choice::Transfer,
        !can_launch,
        can_transfer,
    ));
    if !can_transfer && !checking {
        body = body.child(
            div()
                .text_size(px(12.))
                .text_color(c.text_secondary)
                .child(t!("MapAccount.no_target")),
        );
    }
    let panel = dialog::container(c, px(424.))
        .occlude()
        .max_h(viewport.height * 0.90)
        .child(dialog::title_bar(c, t!("MapAccount.title"), move |cx| {
            close.dismiss(cx)
        }))
        .child(body);
    modal::dismissible_layer(
        panel,
        c.backdrop,
        Rc::new(move |cx| {
            let _ = view.update(cx, |v, cx| {
                v.world_account = None;
                cx.notify();
            });
        }),
        modal::DismissOptions::default().with_handle(p.handle.clone()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::bedrock_auth::{AuthSnapshot, XboxProfile};
    use crate::core::minecraft::{
        paths::{BuildType, Edition, GameDataRoot},
        player_directory::{AccountIndex, Evidence, RecordedXuid, folder_id},
    };

    struct WindowProbe {
        view: Entity<ManagePageView>,
        _notify: Subscription,
    }
    impl Render for WindowProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().relative().children(render_manage_overlay(
                &ThemeColors::new(0., None),
                cx.global::<I18n>(),
                &self.view,
                window.viewport_size(),
                cx,
            ))
        }
    }

    fn identity(id: u64, name: &str) -> XboxProfile {
        XboxProfile {
            xuid: id.to_string(),
            gamertag: name.into(),
            display_name: name.into(),
            gamerscore: None,
            avatar_url: None,
        }
    }

    fn seed(cx: &mut App) {
        let folder = folder_id(42).to_string();
        let path = std::path::PathBuf::from("fixture")
            .join("Users")
            .join(&folder)
            .join("games/com.mojang/minecraftWorlds/map");
        let asset=data::asset_from_world(serde_json::from_value(serde_json::json!({
            "folder_name":"map","folder_path":path.to_string_lossy(),"level_name":"Isolated demo","gdk_user":folder
        })).unwrap());
        let version = ManagedVersionEntry {
            folder: "fixture".into(),
            name: "fixture".into(),
            version: "26.40".into(),
            manifest_version: "1.26.40.5".into(),
            path: "fixture-version".into(),
            kind: "gdk".into(),
            icon_path: None,
            mod_loaders: Arc::from([]),
            game_info: Default::default(),
        };
        let auth = BedrockAuthState::default();
        cx.set_global(auth);
        cx.update_global(|s: &mut BedrockAuthState, _| {
            s.snapshot = AuthSnapshot {
                phase: AuthPhase::SignedIn,
                profile: Some(identity(9, "Current")),
                accounts: vec![identity(9, "Current"), identity(42, "Owner")],
                active_account_id: Some("9".into()),
                ..AuthSnapshot::signed_out()
            };
            s.player_directories = AccountIndex::new([(9, "Current".into()), (42, "Owner".into())]);
        });
        cx.set_global(ManagePageState {
            loaded: true,
            assets_loaded: true,
            tab: ManageTab::Map,
            selected_folder: Some("fixture".into()),
            selected_gdk_user: Some(folder.into()),
            gdk_users: [42, 9]
                .into_iter()
                .map(|id| {
                    let f = folder_id(id).to_string();
                    state::ManageGdkUser {
                        folder_name: f.clone().into(),
                        directory_evidence: Evidence::new(&f, RecordedXuid::Value(id)),
                        has_worlds: id == 42,
                        has_screenshots: false,
                        has_servers: false,
                        last_modified: None,
                    }
                })
                .collect::<Vec<_>>()
                .into(),
            assets: Arc::from([asset]),
            versions: Arc::from([version]),
            ..Default::default()
        });
        cx.set_global(I18n::new());
        cx.set_global(ThemeState::default());
        cx.default_global::<AssetChangeState>();
        cx.default_global::<toast::ToastState>();
        cx.default_global::<crate::ui::components::dropdown::DropdownOverlayState>();
    }

    #[gpui::test]
    fn world_account_owner_removed_while_open_hides_both_choices_and_reuses_transfer(
        cx: &mut TestAppContext,
    ) {
        cx.update(seed);
        let (probe, visual) = cx.add_window_view(|_, cx| {
            let view = cx.new(ManagePageView::new);
            view.update(cx, |v, cx| {
                let s = cx.global::<ManagePageState>();
                let a = &s.assets[0];
                v.game_root = Some(GameDataRoot {
                    path: Arc::from(std::path::Path::new("fixture")),
                    build_type: BuildType::Gdk,
                    edition: Edition::Release,
                });
                v.world_account = Some(Prompt {
                    serial: 42,
                    instance: s.versions[0].path.clone(),
                    key: a.key.clone(),
                    path: a.file_path.clone(),
                    folder: a.gdk_user.clone().unwrap(),
                    name: a.display_name.clone(),
                    handle: modal::DismissHandle::new(),
                });
            });
            let n = cx.observe(&view, |_, _, cx| cx.notify());
            WindowProbe { view, _notify: n }
        });
        for w in [1069., 420.] {
            visual.simulate_resize(size(px(w), px(600.)));
            let once = visual.debug_bounds("map-launch-once").unwrap();
            let switch = visual.debug_bounds("map-launch-switch").unwrap();
            let transfer = visual.debug_bounds("map-launch-transfer").unwrap();
            assert!(once.bottom() <= switch.top() && switch.bottom() <= transfer.top());
            assert!(transfer.left() >= px(0.) && transfer.right() <= px(w));
        }
        visual.update(|_, cx| {
            cx.update_global(|s: &mut BedrockAuthState, _| {
                s.snapshot.accounts.retain(|p| p.xuid != "42")
            })
        });
        assert!(visual.debug_bounds("map-launch-once").is_none());
        assert!(visual.debug_bounds("map-launch-switch").is_none());
        let transfer = visual.debug_bounds("map-launch-transfer").unwrap();
        visual.simulate_click(transfer.center(), Modifiers::default());
        visual.update(|_, cx| {
            let view = probe.read(cx).view.read(cx);
            assert!(view.world_account.is_none());
            let transfer = view.transfer_dialog.as_ref().unwrap();
            assert_eq!(transfer.confirmed_target_for_test(), Some((9, false)));
            let auth = &cx.global::<BedrockAuthState>().snapshot;
            assert_eq!(auth.active_account_id.as_deref(), Some("9"));
        });
    }
    #[gpui::test]
    fn world_account_deleted_before_launch_opens_transfer_only_and_close_is_passive(
        cx: &mut TestAppContext,
    ) {
        cx.update(seed);
        cx.update(|cx| {
            cx.update_global(|s: &mut BedrockAuthState, _| {
                s.snapshot.accounts.retain(|p| p.xuid != "42")
            })
        });
        let (probe, visual) = cx.add_window_view(|_, cx| {
            let view = cx.new(ManagePageView::new);
            view.update(cx, |this, cx| {
                let state = cx.global::<ManagePageState>();
                let (version, asset) = (state.versions[0].clone(), state.assets[0].clone());
                launch_map_version(this, &version, &asset, cx);
                let prompt = this
                    .world_account
                    .as_ref()
                    .expect("world account prompt opens");
                assert!(matches!(status(prompt, cx), PromptStatus::Unavailable));
            });
            let n = cx.observe(&view, |_, _, cx| cx.notify());
            WindowProbe { view, _notify: n }
        });
        assert!(visual.debug_bounds("map-launch-once").is_none());
        assert!(visual.debug_bounds("map-launch-switch").is_none());
        assert!(visual.debug_bounds("map-launch-transfer").is_some());
        let handle = visual.update(|_, cx| {
            probe
                .read(cx)
                .view
                .read(cx)
                .world_account
                .as_ref()
                .unwrap()
                .handle
                .clone()
        });
        visual.simulate_keystrokes("escape");
        visual.update(|window, _| {
            assert!(handle.finish_requested_close_for_test(window.animation_time()))
        });
        probe.update(visual, |_, cx| cx.notify());
        visual.run_until_parked();
        visual.update(|_, cx| {
            let view = probe.read(cx).view.read(cx);
            assert!(view.world_account.is_none());
            assert!(view.transfer_dialog.is_none());
            assert_eq!(
                cx.global::<BedrockAuthState>()
                    .snapshot
                    .active_account_id
                    .as_deref(),
                Some("9")
            );
        });
    }

    #[gpui::test]
    fn first_click_during_auth_restore_offers_owner_actions_without_waiting(
        cx: &mut TestAppContext,
    ) {
        cx.update(seed);
        cx.update(|cx| {
            cx.update_global(|s: &mut BedrockAuthState, _| {
                s.snapshot.phase = AuthPhase::Restoring;
                s.snapshot.profile = None;
                s.snapshot.active_account_id = None;
            })
        });
        let (_probe, visual) = cx.add_window_view(|_, cx| {
            let view = cx.new(ManagePageView::new);
            view.update(cx, |this, cx| {
                let state = cx.global::<ManagePageState>();
                let (version, asset) = (state.versions[0].clone(), state.assets[0].clone());
                launch_map_version(this, &version, &asset, cx);
                let prompt = this.world_account.as_ref().expect("prompt opens");
                assert!(matches!(status(prompt, cx), PromptStatus::Available));
            });
            let n = cx.observe(&view, |_, _, cx| cx.notify());
            WindowProbe { view, _notify: n }
        });
        assert!(visual.debug_bounds("map-launch-once").is_some());
        assert!(visual.debug_bounds("map-launch-switch").is_some());
        assert!(visual.debug_bounds("map-launch-transfer").is_some());
    }

    #[gpui::test]
    fn first_click_before_account_catalog_loads_checks_instead_of_unavailable(
        cx: &mut TestAppContext,
    ) {
        cx.update(seed);
        cx.update(|cx| {
            cx.update_global(|s: &mut BedrockAuthState, _| {
                s.snapshot.phase = AuthPhase::Restoring;
                s.snapshot.profile = None;
                s.snapshot.accounts.clear();
                s.snapshot.active_account_id = None;
            })
        });
        let (_probe, visual) = cx.add_window_view(|_, cx| {
            let view = cx.new(ManagePageView::new);
            view.update(cx, |this, cx| {
                let state = cx.global::<ManagePageState>();
                let (version, asset) = (state.versions[0].clone(), state.assets[0].clone());
                launch_map_version(this, &version, &asset, cx);
                let prompt = this.world_account.as_ref().expect("prompt opens");
                assert!(matches!(status(prompt, cx), PromptStatus::Checking));
            });
            let n = cx.observe(&view, |_, _, cx| cx.notify());
            WindowProbe { view, _notify: n }
        });
        assert!(visual.debug_bounds("map-launch-once").is_none());
        assert!(visual.debug_bounds("map-launch-switch").is_none());
        assert!(visual.debug_bounds("map-launch-transfer").is_some());
    }

    #[gpui::test]
    fn owner_resolves_from_account_snapshot_before_player_index_is_built(
        cx: &mut TestAppContext,
    ) {
        cx.update(seed);
        cx.update(|cx| {
            cx.update_global(|state: &mut BedrockAuthState, _| {
                state.player_directories = AccountIndex::default();
            });
            let folder = folder_id(42).to_string();
            cx.update_global(|state: &mut ManagePageState, _| {
                state.gdk_users = vec![state::ManageGdkUser {
                    folder_name: folder.clone().into(),
                    directory_evidence: Evidence::new(&folder, RecordedXuid::Missing),
                    has_worlds: true,
                    has_screenshots: false,
                    has_servers: false,
                    last_modified: None,
                }]
                .into();
            });
            assert_eq!(super::owner(&folder, cx), Some(42));
        });
    }
}
