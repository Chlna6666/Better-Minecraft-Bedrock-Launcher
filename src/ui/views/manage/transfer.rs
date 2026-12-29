use super::*;
use crate::core::minecraft::{
    assets::transfer::{self, Account, Mode, Request, Source},
    paths::{GameDataRoot, GameTargetDir},
    player_directory::{self, Identity},
};
use crate::ui::components::{dialog, gdk_player};
use std::path::{Path, PathBuf};

#[derive(Clone)]
struct Player {
    account: Account,
    label: SharedString,
}

#[derive(Clone)]
struct SourcePlayer {
    account: Source,
    label: SharedString,
}

#[derive(Clone)]
pub(super) struct TransferDialog {
    instance: SharedString,
    root: GameDataRoot,
    source: SourcePlayer,
    destinations: Vec<Player>,
    destination: Option<usize>,
    active_destination: Option<u64>,
    kind: GameTargetDir,
    paths: Vec<PathBuf>,
    keys: Vec<SharedString>,
    mode: Mode,
    move_allowed: bool,
    pub(super) pending: bool,
}

#[cfg(test)]
impl TransferDialog {
    pub(super) fn confirmed_target_for_test(&self) -> Option<(u64, bool)> {
        self.destination.and_then(|i| self.destinations.get(i)).map(|p| (p.account.xuid,self.mode == Mode::Move))
    }
}

fn active_target(cx: &App, id: u64) -> bool {
    super::world_account::active(cx) == Some(id)
}

fn target_kind(state: &ManagePageState) -> Option<GameTargetDir> {
    if !state.selected()?.is_gdk() {
        return None;
    }
    Some(match state.tab {
        ManageTab::Map => GameTargetDir::MinecraftWorlds,
        ManageTab::ResourcePack if state.pack_subtype == ManagePackSubtype::Resource => {
            GameTargetDir::ResourcePacks
        }
        ManageTab::ResourcePack => GameTargetDir::BehaviorPacks,
        ManageTab::SkinPack => GameTargetDir::SkinPacks,
        ManageTab::Cape => GameTargetDir::Capes,
        _ => return None,
    })
}

fn player(user: &state::ManageGdkUser, cx: &App) -> Option<Player> {
    let index = gdk_player::index(cx);
    let identity = index.map_or_else(
        || user.directory_evidence.identity(),
        |index| index.resolve(user.directory_evidence),
    );
    let Identity::Xbox(xuid) = identity else {
        return None;
    };
    Some(Player {
        account: Account {
            folder: user.folder_name.to_string(),
            xuid,
        },
        label: gdk_player::directory(index, &user.folder_name, user.directory_evidence).compact(),
    })
}

fn source(state: &ManagePageState, cx: &App, allow_unlinked: bool) -> Option<SourcePlayer> {
    let folder = state.selected_gdk_user.as_deref()?;
    let user = state
        .gdk_users
        .iter()
        .find(|user| user.folder_name.as_ref() == folder)?;
    if let Some(player) = player(user, cx) {
        return Some(SourcePlayer { account: Source::Verified(player.account), label: player.label });
    }
    let identity = gdk_player::index(cx).map_or_else(|| user.directory_evidence.identity(), |i| i.resolve(user.directory_evidence));
    (allow_unlinked && state.tab == ManageTab::Map && identity == Identity::Unknown
        && transfer::is_unlinked_directory(folder)).then(|| SourcePlayer {
        account: Source::UnlinkedWorld(folder.to_string()), label: t!("ManagePage.unknown_player"),
    })
}

fn private_asset(asset: &ManageAssetEntry, kind: GameTargetDir, source: &Source) -> bool {
    let parent = PathBuf::from("Users")
        .join(source.folder())
        .join("games")
        .join("com.mojang")
        .join(kind.name());
    Path::new(asset.file_path.as_ref())
        .parent()
        .is_some_and(|path| path.ends_with(parent))
}

fn destination_players(state: &ManagePageState, source: &Source, cx: &App) -> Vec<Player> {
    let mut seen = HashSet::new();
    let mut rows: Vec<_> = state
        .gdk_users
        .iter()
        .filter_map(|user| player(user, cx))
        .filter(|p| {
            Some(p.account.xuid) != source.xuid() && !p.account.folder.eq_ignore_ascii_case(source.folder())
        })
        .filter(|p| seen.insert(p.account.xuid))
        .collect();
    if let Some(index) = gdk_player::index(cx) {
        for (xuid, name) in index.known_accounts() {
            let folder = player_directory::folder_id(xuid).to_string();
            if Some(xuid) != source.xuid() && !folder.eq_ignore_ascii_case(source.folder())
                && !seen.contains(&xuid)
                && !state
                    .gdk_users
                    .iter()
                    .any(|user| user.folder_name.as_ref().eq_ignore_ascii_case(&folder))
            {
                rows.push(Player {
                    account: Account { folder, xuid },
                    label: name.clone(),
                });
            }
        }
    }
    rows.sort_by(|a, b| {
        a.label
            .cmp(&b.label)
            .then_with(|| a.account.folder.cmp(&b.account.folder))
    });
    rows
}

pub(super) fn can_transfer_asset(
    state: &ManagePageState,
    asset: &ManageAssetEntry,
    cx: &App,
) -> bool {
    let Some(kind) = target_kind(state) else {
        return false;
    };
    let Some(source) = source(state, cx, false) else {
        return false;
    };
    private_asset(asset, kind, &source.account)
        && !destination_players(state, &source.account, cx).is_empty()
}

pub(super) fn can_transfer_to(state: &ManagePageState, asset: &ManageAssetEntry, xuid: u64, cx: &App) -> bool {
    target_kind(state).zip(source(state, cx, true)).is_some_and(|(kind, source)| {
        private_asset(asset, kind, &source.account)
            && destination_players(state, &source.account, cx).iter().any(|p| p.account.xuid == xuid)
    })
}

pub(super) fn can_transfer_selection(state: &ManagePageState, cx: &App) -> bool {
    let Some(kind) = target_kind(state) else {
        return false;
    };
    let Some(source) = source(state, cx, false) else {
        return false;
    };
    !state.selected_asset_keys.is_empty()
        && state.selected_asset_keys.iter().all(|key| {
            state
                .assets
                .iter()
                .find(|asset| &asset.key == key)
                .is_some_and(|asset| private_asset(asset, kind, &source.account))
        })
        && !destination_players(state, &source.account, cx).is_empty()
}

impl ManagePageView {
    pub(super) fn request_transfer(&mut self, key: Option<SharedString>, cx: &mut Context<Self>) {
        self.request_transfer_to(key, None, cx);
    }

    pub(super) fn request_transfer_to(&mut self, key: Option<SharedString>, active_destination: Option<u64>, cx: &mut Context<Self>) {
        if self.transfer_dialog.as_ref().is_some_and(|d| d.pending) {
            return;
        }
        let state = cx.global::<ManagePageState>();
        let (Some(instance), Some(root), Some(kind), Some(source)) = (
            state.selected().map(|v| v.path.clone()),
            self.game_root.clone(),
            target_kind(state),
            source(state, cx, active_destination.is_some()),
        ) else {
            toast::error(cx, t!("AccountTransfer.unavailable"));
            return;
        };
        let keys = key.map_or_else(|| state.selected_asset_keys.clone(), |key| vec![key]);
        let entries: Vec<_> = keys
            .iter()
            .filter_map(|key| state.assets.iter().find(|asset| &asset.key == key))
            .collect();
        if keys.is_empty()
            || entries.len() != keys.len()
            || entries
                .iter()
                .any(|asset| !private_asset(asset, kind, &source.account))
        {
            toast::error(cx, t!("AccountTransfer.unavailable"));
            return;
        }
        let mut destinations = destination_players(state, &source.account, cx);
        if let Some(xuid) = active_destination {
            if !active_target(cx, xuid) {
                toast::error(cx, t!("AccountTransfer.changed"));
                return;
            }
            destinations.retain(|p| p.account.xuid == xuid);
        }
        if destinations.is_empty() {
            toast::error(cx, t!("AccountTransfer.unavailable"));
            return;
        }
        let move_allowed = kind != GameTargetDir::SkinPacks
            || !entries.iter().any(|asset| {
                state
                    .version_config
                    .vanilla_skin_pack_redirect
                    .as_ref()
                    .is_some_and(|default| {
                        default
                            .replace('/', "\\")
                            .eq_ignore_ascii_case(&asset.open_path.replace('/', "\\"))
                    })
            });
        let paths = entries
            .iter()
            .map(|asset| PathBuf::from(asset.file_path.as_ref()))
            .collect();
        self.transfer_dialog = Some(TransferDialog {
            instance,
            root,
            source,
            kind,
            paths,
            keys,
            active_destination,
            destination: (destinations.len() == 1).then_some(0),
            destinations,
            mode: Mode::Copy,
            move_allowed,
            pending: false,
        });
        cx.notify();
    }

    fn submit_transfer(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.transfer_dialog.as_ref() else {
            return;
        };
        if draft.pending {
            return;
        }
        let Some(target) = draft
            .destination
            .and_then(|index| draft.destinations.get(index))
        else {
            toast::error(cx, t!("AccountTransfer.choose_target"));
            return;
        };
        let state = cx.global::<ManagePageState>();
        // Do not execute a stale dialog after a directory/account/instance switch.
        if draft.active_destination.is_some_and(|xuid| !active_target(cx, xuid) || target.account.xuid != xuid)
            || state.selected().is_none_or(|v| v.path != draft.instance)
            || self.game_root.as_ref() != Some(&draft.root)
            || target_kind(state) != Some(draft.kind)
            || source(state, cx, draft.active_destination.is_some()).is_none_or(|p| p.account != draft.source.account)
            || !destination_players(state, &draft.source.account, cx)
                .iter()
                .any(|p| p.account == target.account)
            || !draft.keys.iter().zip(&draft.paths).all(|(key, path)| {
                state
                    .assets
                    .iter()
                    .any(|asset| &asset.key == key && Path::new(asset.file_path.as_ref()) == path)
            })
            || (draft.mode == Mode::Move
                && (!draft.move_allowed
                    || (draft.kind == GameTargetDir::SkinPacks
                        && state
                            .version_config
                            .vanilla_skin_pack_redirect
                            .as_ref()
                            .is_some_and(|path| {
                                draft.paths.iter().any(|asset| {
                                    path.replace('/', "\\").eq_ignore_ascii_case(
                                        &asset.to_string_lossy().replace('/', "\\"),
                                    )
                                })
                            }))))
        {
            self.transfer_dialog = None;
            cx.notify();
            toast::error(cx, t!("AccountTransfer.changed"));
            return;
        }
        if crate::ui::window::map_viewer::has_open_editors(cx) {
            toast::error(cx, t!("AccountTransfer.close_editors"));
            return;
        }
        let request = Request {
            root: draft.root.clone(),
            source: draft.source.account.clone(),
            destination: target.account.clone(),
            kind: draft.kind,
            paths: draft.paths.clone(),
            mode: draft.mode,
        };
        let mode = request.mode;
        let keys = draft.keys.clone();
        let count = request.paths.len().to_string();
        self.transfer_dialog.as_mut().unwrap().pending = true;
        cx.notify();
        let owner = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result =
                crate::tasks::runtime::blocking::run_io(move || transfer::transfer(&request)).await;
            let _ = cx.update(|cx| {
                let _ = owner.update(cx, |this, cx| {
                    if this
                        .transfer_dialog
                        .as_ref()
                        .is_some_and(|dialog| dialog.pending)
                    {
                        this.transfer_dialog = None;
                    }
                    if matches!(&result, Ok(Ok(_))) && mode == Mode::Move {
                        cx.update_global(|state: &mut ManagePageState, _| {
                            state.selected_asset_keys.retain(|key| !keys.contains(key));
                        });
                    }
                    cx.notify();
                });
                match result {
                    Ok(Ok(_)) => toast::success(cx, t!("AccountTransfer.done", count = &count)),
                    Ok(Err(error)) => toast::error(cx, reason(error)),
                    Err(error) => toast::error(cx, SharedString::from(error)),
                };
            });
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }
}

fn reason(error: transfer::Error) -> SharedString {
    match error {
        transfer::Error::UnsafePath => t!("AccountTransfer.unavailable"),
        transfer::Error::Busy => t!("AccountTransfer.busy"),
        transfer::Error::Changed => t!("AccountTransfer.changed"),
        transfer::Error::Exists => t!("AccountTransfer.exists"),
        transfer::Error::Invalid => t!("AccountTransfer.invalid"),
        transfer::Error::Dependency => t!("AccountTransfer.dependency"),
        transfer::Error::Storage => t!("AccountTransfer.storage"),
        transfer::Error::Partial => t!("AccountTransfer.partial"),
    }
}

pub(super) fn render(
    draft: &TransferDialog,
    c: &ThemeColors,
    i18n: &I18n,
    view: WeakEntity<ManagePageView>,
) -> AnyElement {
    let set_target = view.clone();
    let target = Dropdown::new(
        "account-transfer-destination",
        c,
        px(360.),
        draft
            .destination
            .and_then(|i| draft.destinations.get(i))
            .map(|p| SharedString::from(format!("{} · {}", p.label, p.account.folder)))
            .unwrap_or_else(|| t!("AccountTransfer.choose_target")),
        draft
            .destinations
            .iter()
            .map(|p| DropdownOption {
                label: p.label.clone(),
                detail: Some(p.account.folder.clone().into()),
            })
            .collect(),
        draft.destination.unwrap_or(usize::MAX),
        !draft.pending && draft.active_destination.is_none(),
        move |index, _, cx| {
            let _ = set_target.update(cx, |this, cx| {
                if let Some(draft) = this.transfer_dialog.as_mut().filter(|d| !d.pending)
                    && index < draft.destinations.len()
                {
                    draft.destination = Some(index);
                    cx.notify();
                }
            });
        },
    )
    .with_height(px(36.));
    let set_mode = view.clone();
    let mut choices = vec![DropdownOption {
        label: t!("AccountTransfer.copy"),
        detail: Some(t!("AccountTransfer.copy_detail")),
    }];
    if draft.move_allowed {
        choices.push(DropdownOption {
            label: t!("AccountTransfer.move"),
            detail: Some(t!("AccountTransfer.move_detail")),
        });
    }
    let mode = Dropdown::new(
        "account-transfer-mode",
        c,
        px(360.),
        if draft.mode == Mode::Move {
            t!("AccountTransfer.move")
        } else {
            t!("AccountTransfer.copy")
        },
        choices,
        usize::from(draft.mode == Mode::Move),
        !draft.pending && draft.move_allowed,
        move |index, _, cx| {
            let _ = set_mode.update(cx, |this, cx| {
                if let Some(draft) = this.transfer_dialog.as_mut().filter(|d| !d.pending) {
                    draft.mode = if index == 1 && draft.move_allowed {
                        Mode::Move
                    } else {
                        Mode::Copy
                    };
                    cx.notify();
                }
            });
        },
    )
    .with_height(px(36.));
    let count = draft.paths.len().to_string();
    let from = SharedString::from(format!(
        "{} · {}",
        draft.source.label, draft.source.account.folder()
    ));
    let content = v_stack()
        .gap(px(12.))
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .child(t!("AccountTransfer.target")),
        )
        .child(target)
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .child(t!("AccountTransfer.operation")),
        )
        .child(mode)
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(c.text_secondary)
                .child(if !draft.move_allowed {
                    t!("AccountTransfer.default_skin")
                } else if draft.mode == Mode::Move {
                    t!("AccountTransfer.move_detail")
                } else {
                    t!("AccountTransfer.copy_detail")
                }),
        )
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(c.text_secondary)
                .child(t!("AccountTransfer.local_only")),
        );
    let cancel = view.clone();
    dialog::prompt_dialog(
        i18n,
        c,
        t!("AccountTransfer.title"),
        t!(
            "AccountTransfer.summary",
            count = &count,
            name = from.as_ref()
        ),
        content,
        if draft.mode == Mode::Move {
            t!("AccountTransfer.move")
        } else {
            t!("AccountTransfer.copy")
        },
        draft.pending,
        modal::DismissHandle::new(),
        Rc::new(move |cx| {
            let _ = cancel.update(cx, |this, cx| {
                if !this
                    .transfer_dialog
                    .as_ref()
                    .is_some_and(|draft| draft.pending)
                {
                    this.transfer_dialog = None;
                    cx.notify();
                }
            });
        }),
        move |_, _, cx| {
            let _ = view.update(cx, |this, cx| this.submit_transfer(cx));
        },
    )
}

#[cfg(all(windows, debug_assertions))]
pub(crate) fn native_transfer_fixture(options_mode: bool) -> anyhow::Result<()> {
    use crate::core::minecraft::{
        paths::{BuildType, Edition, user_com_mojang_dir},
        player_directory::{self, AccountIndex, Evidence, RecordedXuid},
    };
    use crate::ui::components::{dropdown, toast};
    use std::sync::atomic::{AtomicBool, Ordering};
    let sandbox = PathBuf::from(
        std::env::var_os("BMCBL_TRANSFER_TEST_PROFILE")
            .ok_or_else(|| anyhow::anyhow!("isolated test profile required"))?,
    );
    anyhow::ensure!(
        sandbox.join("transfer-probe-only.marker").is_file()
            && std::env::var_os("APPDATA").as_deref() == Some(sandbox.as_os_str())
            && std::env::var_os("LOCALAPPDATA").as_deref() == Some(sandbox.as_os_str()),
        "refuse non-isolated profile"
    );
    let root = GameDataRoot {
        path: Arc::from(sandbox.join("Minecraft Bedrock").as_path()),
        build_type: BuildType::Gdk,
        edition: Edition::Release,
    };
    let accounts = [
        (10, "Fixture Alpha"),
        (20, "Fixture Beta"),
        (30, "Fixture Gamma"),
    ];
    let a = player_directory::folder_id(10).to_string();
    if options_mode {
        let folder = user_com_mojang_dir(&root.path, &a).join("minecraftpe");
        std::fs::create_dir_all(&folder)?;
        let path = folder.join("options.txt");
        anyhow::ensure!(!path.exists(), "new fixture required");
        use crate::core::minecraft::options::schema::{FIELDS, Kind, Version};
        let mut cfg = String::from("gfx_vsync:1\r\ngfx_fullscreen:0\r\ngfx_gamma:0.5\r\ngfx_field_of_view:60\r\ngfx_msaa:4\r\ngfx_ui_profile:0\r\ngraphics_api:0\r\ngraphics_mode:2\r\ngfx_max_framerate:0\r\naudio_main:1\r\naudio_music:0.8\r\nctrl_autojump_mouse:1\r\nlast_xuid:10\r\nfuture:fixture:123\r\n");
        let version = Version::parse("1.26.40.5");
        for f in FIELDS.iter().filter(|f| f.available(version)) {
            if cfg.lines().filter_map(|line| line.split_once(':')).any(|(k, _)| k == f.key) {
                continue;
            }
            let value = match f.kind {
                Kind::Flag | Kind::Unit => "1".into(),
                Kind::Calibration => "1.0".into(),
                Kind::Int(min, _) | Kind::Range(min, _) => min.to_string(),
                Kind::Choice(xs) => xs[0].to_owned(),
                Kind::Lang => "zh_CN".into(),
            };
            cfg.push_str(&format!("{}:{}\r\n", f.key, value));
        }
        // A realistic long list for viewport, thumb-travel and filtering probes.
        for i in 0..94 {
            cfg.push_str(&format!("fixture_unknown_{i:03}:value_{i}\r\n"));
        }
        std::fs::write(path, cfg)?;
    }
    let source = user_com_mojang_dir(&root.path, &a).join("minecraftWorlds");
    std::fs::create_dir_all(&source)?;
    let sample = source.join("fixture-world");
    anyhow::ensure!(!sample.exists(), "use a new isolated fixture");
    bedrock_world::FlatWorldPlan::parse(2, 2, "bedrock*1,dirt*2,grass_block*1")?.create_new(
        &sample,
        bedrock_world::CreateOptions::new("孤立地图 · 转移测试", -123),
    )?;
    for (xuid, _) in &accounts[1..] {
        std::fs::create_dir_all(user_com_mojang_dir(
            &root.path,
            &player_directory::folder_id(*xuid).to_string(),
        ))?;
    }
    let assets: Arc<[_]> = crate::core::minecraft::worlds::list(&root, Some(&a), true)?
        .into_iter()
        .map(data::asset_from_world)
        .collect();
    anyhow::ensure!(assets.len() == 1, "fixture missing real world");
    crate::tasks::runtime::initialize_app_runtime()?;
    struct Probe {
        owner: Entity<ManagePageView>,
        _subscriptions: Vec<Subscription>,
    }
    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let colors = cx.global::<ThemeState>().colors(window.animation_time());
            let state = cx.global::<ManagePageState>().clone();
            let version = state.selected().unwrap().clone();
            let width = (f32::from(window.viewport_size().width) - 64.).max(280.);
            let content = self.owner.update(cx, |view, cx| {
                render_map_grid(
                    &colors,
                    &version,
                    &state,
                    &[0],
                    &view.asset_scroll_handle,
                    width,
                    cx,
                )
            });
            let overlay = render_manage_overlay(
                &colors,
                cx.global::<I18n>(),
                &self.owner,
                window.viewport_size(),
                cx,
            );
            let menu =
                dropdown::render_overlay(window, cx.global::<dropdown::DropdownOverlayState>());
            let now = window.animation_time();
            let notices = toast::render_overlay(
                window,
                cx,
                &colors,
                now,
                cx.global::<toast::ToastState>(),
                toast::ToastOverlayOptions::new(toast::ToastPlacement::BottomRight),
            );
            div()
                .size_full()
                .relative()
                .bg(colors.bg)
                .text_color(colors.text_primary)
                .child(
                    v_stack()
                        .size_full()
                        .px(px(32.))
                        .pt(px(25.))
                        .gap(px(16.))
                        .child(
                            div()
                                .text_size(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("BMCBL · 账户资源迁移（隔离测试）"),
                        )
                        .child("Fixture Alpha · 真实本地地图")
                        .child(div().flex_1().min_h(px(0.)).child(content)),
                )
                .children(overlay)
                .child(menu)
                .child(notices)
        }
    }
    let opened = Arc::new(AtomicBool::new(false));
    let result = opened.clone();
    gpui_platform::application_with_renderer_options(RendererOptions {
        backend: RendererBackend::NovaDx11,
        fallback: RendererFallback::Disabled,
        power_preference: GpuPowerPreference::HighPerformance,
        ..RendererOptions::default()
    })
    .with_assets(crate::assets::asset_source::AppAssets)
    .with_platform_default_font(gpui::DefaultFontConfig::system_family("Microsoft YaHei UI"))
    .run(move |cx| {
        crate::utils::ui_thread::mark_event_loop_thread();
        let mut i18n = I18n::new();
        i18n.set_locale(crate::i18n::Locale::ZhCn);
        assert!(i18n.clone().register_global().is_ok());
        cx.set_global(i18n);
        cx.set_global(ThemeState::default());
        cx.default_global::<dropdown::DropdownOverlayState>();
        cx.default_global::<toast::ToastState>();
        cx.default_global::<crate::ui::state::diagnostics::DiagnosticsState>();
        cx.default_global::<crate::ui::state::import::AssetChangeState>();
        cx.default_global::<crate::ui::state::bedrock_auth::BedrockAuthState>();
        cx.update_global(
            |s: &mut crate::ui::state::bedrock_auth::BedrockAuthState, _| {
                s.player_directories =
                    AccountIndex::new(accounts.map(|(id, name)| (id, SharedString::from(name))));
            },
        );
        let users: Arc<[_]> = accounts
            .iter()
            .map(|(xuid, _)| {
                let folder = player_directory::folder_id(*xuid).to_string();
                state::ManageGdkUser {
                    folder_name: folder.clone().into(),
                    directory_evidence: Evidence::new(&folder, RecordedXuid::Value(*xuid)),
                    has_worlds: *xuid == 10,
                    has_screenshots: false,
                    has_servers: false,
                    last_modified: None,
                }
            })
            .collect();
        cx.set_global(ManagePageState {
            tab: ManageTab::Map,
            loaded: true,
            assets_loaded: true,
            selected_gdk_user: Some(a.into()),
            selected_folder: Some("fixture".into()),
            gdk_users: users,
            assets,
            versions: Arc::from([ManagedVersionEntry {
                folder: "fixture".into(),
                name: "隔离测试".into(),
                version: "1.26.40.5".into(),
                manifest_version: "1.26.40.5".into(),
                path: sandbox
                    .join("fixture")
                    .to_string_lossy()
                    .into_owned()
                    .into(),
                kind: "gdk".into(),
                icon_path: None,
                mod_loaders: Arc::from([]),
                game_info: Arc::new(crate::core::version::game_info::GameInfo::default()),
            }]),
            ..ManagePageState::default()
        });
        if options_mode {
            crate::ui::components::input::init(cx);
            crate::ui::components::code_editor::init(cx);
        }
        let title = SharedString::from(if options_mode {
            "BMCBL - options native smoke"
        } else {
            "BMCBL - account transfer native smoke"
        });
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(1069.), px(660.)), cx)),
            window_min_size: Some(size(px(650.), px(520.))),
            titlebar: Some(TitlebarOptions {
                title: Some(title.clone()),
                appears_transparent: false,
                ..Default::default()
            }),
            window_background: WindowBackgroundAppearance::Opaque,
            ..Default::default()
        };
        match cx.open_window(options, move |window, cx| {
            window.set_title(&title);
            window.on_window_should_close(cx, |_, cx| {
                cx.quit();
                true
            });
            window.activate_window();
            let owner = cx.new(ManagePageView::new);
            owner.update(cx, |view, cx| {
                view.game_root = Some(root);
                if options_mode {
                    view.open_options(window, cx);
                }
            });
            cx.new(|cx| {
                let subscriptions = vec![
                    cx.observe(&owner, |_, _, cx| cx.notify()),
                    cx.observe_global::<dropdown::DropdownOverlayState>(|_, cx| cx.notify()),
                    cx.observe_global::<toast::ToastState>(|_, cx| cx.notify()),
                ];
                Probe {
                    owner,
                    _subscriptions: subscriptions,
                }
            })
        }) {
            Ok(_) => result.store(true, Ordering::Release),
            Err(error) => {
                eprintln!("transfer native fixture: {error:#}");
                cx.quit();
            }
        }
        cx.activate(true);
    });
    anyhow::ensure!(
        opened.load(Ordering::Acquire),
        "transfer fixture did not open"
    );
    Ok(())
}
