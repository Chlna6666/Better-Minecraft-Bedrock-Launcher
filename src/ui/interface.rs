//! One native window, two lazy GPUI presentations. The app's executor, stores,
//! tasks, plugin registry and child windows never restart during a switch.
use crate::config::settings::{self, Interface};
use crate::old_ui;
use crate::ui::{
    components::{button, modal},
    state::{agreement::AgreementState, launcher::LauncherState, theme::ThemeState},
};
use gpui::*;
use std::time::Duration;

const REVEAL_MS: u64 = 440;

/// Both presentations can coexist. Retire only the closed window's overlay
/// snapshots, including callback captures and import view handles; a native
/// close doesn't run an overlay's ordinary dismissal animation.
pub(crate) fn release_window_overlays(owner: u64, cx: &mut App) {
    use crate::ui::{components::dropdown::DropdownOverlayState, state::import::ImportOverlayState};
    use old_ui::{components::dropdown::DropdownOverlayState as OldDropdown,
                 state::import::ImportOverlayState as OldImport};

    if cx.try_global::<DropdownOverlayState>().and_then(|s| s.revision_for_window(owner)).is_some() {
        cx.global_mut::<DropdownOverlayState>().clear_for_window(owner);
    }
    if cx.try_global::<OldDropdown>().and_then(|s| s.revision_for_window(owner)).is_some() {
        cx.global_mut::<OldDropdown>().clear_for_window(owner);
    }
    if cx.try_global::<ImportOverlayState>().and_then(|s| s.entity_in(owner)).is_some() {
        let state = cx.global_mut::<ImportOverlayState>();
        state.active.take_if(|entry| entry.owner_window_id == owner);
        state.version.take_if(|entry| entry.owner_window_id == owner);
        state.plugin.take_if(|entry| entry.owner == owner);
    }
    if cx.try_global::<OldImport>().is_some_and(|s| {
        s.active.as_ref().is_some_and(|entry| entry.owner_window_id == owner)
    }) {
        cx.global_mut::<OldImport>().active.take();
    }
}

struct Session {
    choice: Interface,
    old: bool,
    prompt: bool,
    saving: bool,
    failed: bool,
    changing: bool,
}

impl Global for Session {}

impl Session {
    fn new(choice: Interface, offer: bool) -> Self {
        Self {
            choice,
            old: false,
            prompt: offer && choice == Interface::PendingUpgrade,
            saving: false,
            failed: false,
            changing: false,
        }
    }

    fn begin(&mut self, next: Interface) -> bool {
        if self.saving || self.changing || next == self.choice || next == Interface::PendingUpgrade
        {
            return false;
        }
        self.saving = true;
        self.failed = false;
        true
    }

    fn complete(&mut self, next: Interface, success: bool) {
        self.saving = false;
        self.failed = !success;
        if success {
            self.prompt = false;
            self.choice = next;
        }
    }
}

pub(crate) fn initialize(choice: Interface, offer: bool, cx: &mut App) {
    cx.set_global(Session::new(choice, offer));
}

// A detached settings page loses its element-owned image leases. Keep just
// the four bundled, display-sized assets used on the return trip; never pin
// whole wallpapers, account avatars or images from a downloaded instance.
#[derive(Default)]
struct SwitchArtwork {
    scale_factor: f32,
    logo: Option<SizedImagePreload>,
    empty: Option<SizedImagePreload>,
    samples: [Option<SizedImagePreload>; 2],
}

impl Global for SwitchArtwork {}

fn prepare_artwork(window: &Window, resume_settings: bool, cx: &mut App) {
    let mut preload = |path: &'static str, w, h, fit| {
        let target = cx.image_render_request(
            AssetLocation::Embedded(path.into()),
            size(px(w), px(h)),
            window.scale_factor(),
            fit,
        )?;
        Some(cx.preload_sized_image(target))
    };
    let artwork = SwitchArtwork {
        scale_factor: window.scale_factor(),
        logo: preload("images/logo.png", 31., 31., ObjectFit::Contain),
        empty: preload("images/logo.png", 124., 124., ObjectFit::Contain),
        samples: [false, true].map(|dark| {
            if !resume_settings {
                return None;
            }
            let (w, h) = if window.viewport_size().width <= px(760.) {
                (350., 95.)
            } else {
                (412., 145.)
            };
            preload(
                crate::core::version::covers::default_asset(dark),
                w,
                h,
                ObjectFit::Cover,
            )
        }),
    };
    cx.set_global(artwork);
}

pub(super) fn logo(cx: &App, home: bool, scale_factor: f32) -> Img {
    // The preload is tied to the initial physical size. After moving the
    // window to a HiDPI display, let GPUI size the original image anew.
    cx.try_global::<SwitchArtwork>()
        .filter(|art| art.scale_factor == scale_factor)
        .and_then(|art| {
            if home {
                art.empty.as_ref()
            } else {
                art.logo.as_ref()
            }
        })
        .and_then(|lease| lease.get()?.ok())
        .map_or_else(|| img("images/logo.png"), img)
}

pub(super) fn appearance_sample(cx: &App, dark: bool) -> Img {
    cx.try_global::<SwitchArtwork>()
        .and_then(|art| art.samples[usize::from(dark)].as_ref())
        .and_then(|lease| lease.get()?.ok())
        .map_or_else(
            || img(crate::core::version::covers::default_asset(dark)),
            img,
        )
}

pub(super) fn changing(cx: &App) -> bool {
    cx.try_global::<Session>().is_some_and(|s| s.changing)
}

pub(crate) fn open_import(path: std::path::PathBuf, cx: &mut App) {
    if cx.global::<Session>().choice.is_old() {
        prepare_old(cx);
        cx.update_global(|s: &mut Session, _| s.old = true);
        old_ui::window::import::open_import_path(path, Default::default(), cx);
    } else {
        super::window::import::open_import_path(path, Default::default(), cx);
    }
}

pub(crate) fn old_active(cx: &App) -> bool {
    cx.try_global::<Session>().is_some_and(|s| s.old)
}

pub(crate) fn choose(next: Interface, cx: &mut App) {
    if !cx.update_global(|state: &mut Session, _| state.begin(next)) {
        return;
    }
    cx.spawn(async move |cx| {
        // Atomic single-field edit on the blocking pool. A failed write leaves
        // the current presentation and the invitation in place for a retry.
        let saved =
            crate::tasks::runtime::blocking::run_io(move || settings::persist_interface(next))
                .await;
        let success = matches!(saved, Ok(Ok(())));
        if !success {
            tracing::warn!(?saved, "could not persist the selected launcher interface");
        }
        let _ = cx.update(|cx| {
            cx.update_global(|state: &mut Session, _| state.complete(next, success));
            if !success && !cx.global::<Session>().prompt {
                if old_active(cx) {
                    old_ui::components::toast::push(cx, t!("Interface.save_failed"));
                } else {
                    super::components::toast::push(cx, t!("Interface.save_failed"));
                }
            }
        });
    })
    .detach();
}

fn gates_open(cx: &App) -> bool {
    if !cx.global::<AgreementState>().accepted {
        return false;
    }
    #[cfg(any(windows, target_os = "linux"))]
    if cx
        .global::<super::onboarding::state::OnboardingTourState>()
        .blocks_startup()
    {
        return false;
    }
    #[cfg(windows)]
    if super::overlays::storage_migration::visible(cx) {
        return false;
    }
    true
}

fn prepare_old(cx: &mut App) {
    use old_ui::{components, main_window, state, views};
    if cx.try_global::<main_window::AppChromeState>().is_some() {
        return;
    }
    components::input::init(cx);
    components::code_editor::init(cx);
    views::download::init(cx);
    cx.default_global::<state::navigation::NavState>();
    cx.default_global::<views::download::state::DownloadPageState>();
    cx.default_global::<state::import::AssetChangeState>();
    cx.default_global::<state::import::ImportOverlayState>();
    cx.default_global::<views::manage::state::ManagePageState>();
    old_ui::hooks::local_versions::sync_manage_page_state(cx);
    let config = settings::read().unwrap_or_else(|_| settings::default_config());
    cx.set_global(views::settings::state::SettingsPageState::from_config(
        &config,
    ));
    cx.default_global::<state::update::UpdateState>();
    cx.default_global::<state::agreement::AgreementState>();
    // The app only admits the previous UI after the shared mandatory gates.
    cx.update_global(|s: &mut state::agreement::AgreementState, _| s.initialize(true));
    #[cfg(windows)]
    cx.set_global(old_ui::overlays::storage_migration::StorageMigrationState::new(None));
    #[cfg(any(windows, target_os = "linux"))]
    {
        cx.default_global::<old_ui::onboarding::state::OnboardingTourState>();
        cx.update_global(
            |s: &mut old_ui::onboarding::state::OnboardingTourState, _| s.initialize(true),
        );
    }
    cx.default_global::<state::bedrock_auth::BedrockAuthState>();
    cx.default_global::<main_window::AppChromeState>();
    cx.default_global::<components::toast::ToastState>();
    cx.default_global::<components::dropdown::DropdownOverlayState>();
    views::download::start_task_event_bridge(cx);
    state::bedrock_auth::start_event_bridge(cx);
    views::manage::snapshots::start_asset_change_bridge(cx);
}

struct Presentation {
    root: AnyView,
    legacy: Option<Entity<old_ui::main_window::MainWindowView>>,
}

impl Presentation {
    fn set_presented(&self, presented: bool, window: &mut Window, cx: &mut App) {
        if let Some(legacy) = &self.legacy {
            legacy.update(cx, |view, cx| view.set_presented(presented, window, cx));
        }
    }
}

fn mount(
    old: bool,
    check_updates: bool,
    switching: bool,
    window: &mut Window,
    cx: &mut App,
) -> Presentation {
    if old {
        prepare_old(cx);
        let view = cx.new(|cx| {
            old_ui::main_window::MainWindowView::new(check_updates, switching, window, cx)
        });
        Presentation {
            root: cx
                .new(|cx| old_ui::runtime::root_view::RootView::new(view.clone(), window, cx))
                .into(),
            legacy: Some(view),
        }
    } else {
        let view = cx.new(|cx| {
            super::main_window::MainWindowView::new(check_updates, switching, window, cx)
        });
        Presentation {
            root: cx
                .new(|cx| super::runtime::root_view::RootView::new(view, window, cx))
                .into(),
            legacy: None,
        }
    }
}

pub(crate) struct Host {
    current: Presentation,
    other: Option<Presentation>,
    old: bool,
    waiting_for_gates: bool,
    departing_invitation: bool,
    invitation_visible: bool,
    revealing: bool,
    sequence: u64,
    _subscriptions: Vec<Subscription>,
}

impl Host {
    pub(crate) fn new(check_updates: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ready = gates_open(cx);
        let old = ready && cx.global::<Session>().choice.is_old();
        cx.update_global(|s: &mut Session, _| s.old = old);
        if old {
            prepare_artwork(window, false, cx);
        }
        let current = mount(old, check_updates, false, window, cx);
        current.set_presented(true, window, cx);
        let mut subscriptions = vec![
            cx.observe_global::<Session>(|_, cx| cx.notify()),
            cx.observe_global::<AgreementState>(|_, cx| cx.notify()),
            cx.observe_global::<LauncherState>(|_, cx| {
                if cx.global::<Session>().prompt {
                    cx.notify();
                }
            }),
        ];
        #[cfg(any(windows, target_os = "linux"))]
        subscriptions.push(
            cx.observe_global::<super::onboarding::state::OnboardingTourState>(|_, cx| cx.notify()),
        );
        #[cfg(windows)]
        subscriptions.push(
            cx.observe_global::<super::overlays::storage_migration::StorageMigrationState>(
                |_, cx| cx.notify(),
            ),
        );
        Self {
            current,
            other: None,
            old,
            waiting_for_gates: !ready,
            departing_invitation: false,
            invitation_visible: false,
            revealing: false,
            sequence: 0,
            _subscriptions: subscriptions,
        }
    }

    fn activate(&mut self, old: bool, animate: bool, window: &mut Window, cx: &mut Context<Self>) {
        if old == self.old {
            return;
        }
        if old {
            prepare_artwork(window, !self.waiting_for_gates, cx);
        }
        let next = self
            .other
            .take()
            .unwrap_or_else(|| mount(old, false, true, window, cx));
        // Keep only one instance per frontend. Detached roots do not paint;
        // input entities and unsaved drafts survive the return trip.
        self.current.set_presented(false, window, cx);
        self.other = Some(std::mem::replace(&mut self.current, next));
        self.old = old;
        self.departing_invitation = self.invitation_visible;
        if let Ok(config) = settings::read() {
            if old {
                cx.update_global(
                    |s: &mut old_ui::views::settings::state::SettingsPageState, _| {
                        s.apply_config(&config)
                    },
                );
            } else {
                cx.update_global(
                    |s: &mut super::views::settings::state::SettingsPageState, _| {
                        s.apply_config(&config)
                    },
                );
            }
        }
        self.revealing = animate && !crate::core::ui_prefs::reduced_motion();
        cx.update_global(|s: &mut Session, _| {
            s.old = old;
            s.changing = self.revealing;
        });
        window.blur(cx);
        if self.revealing {
            let handle = window.window_handle();
            self.sequence = self.sequence.wrapping_add(1);
            let sequence = self.sequence;
            cx.spawn(async move |owner, cx| {
                Timer::after(Duration::from_millis(REVEAL_MS + 20)).await;
                let _ = cx.update_window(handle, |_, window, cx| {
                    owner.update(cx, |this, cx| {
                        if this.sequence == sequence {
                            this.revealing = false;
                            this.current.set_presented(true, window, cx);
                            cx.update_global(|s: &mut Session, _| s.changing = false);
                            cx.notify();
                        }
                    })
                });
            })
            .detach();
        } else {
            self.current.set_presented(true, window, cx);
        }
    }
}

/// A solid presentation slides over the outgoing surface. Compositing both
/// frontends with opacity multiplies the two backgrounds and ghosts the text.
fn stage(
    view: impl IntoElement,
    sequence: u64,
    entering: bool,
    offset: Pixels,
    bg: Hsla,
) -> AnyElement {
    let (key, track) = if entering {
        (
            "interface-in",
            AnimationProperty::clipped_translation(point(px(0.), offset), point(px(0.), px(0.))),
        )
    } else {
        (
            "interface-out",
            AnimationProperty::scale_opacity(1., 0.94, 1., 0.68, TransformOrigin::new(0.5, 0.5)),
        )
    };
    div()
        .absolute()
        .inset_0()
        .bg(bg)
        .child(view)
        .with_visual_animation(
            (key, sequence),
            Animation::from_spec(
                AnimationSpec::new(Duration::from_millis(REVEAL_MS))
                    .ease(Easing::CubicBezier {
                        x1: 0.27,
                        y1: 0.03,
                        x2: 0.18,
                        y2: 1.0,
                    })
                    .fill_mode(FillMode::Both),
            )
            .with_property(track),
        )
        .expect("interface reveal uses retained visual properties")
        .into_any_element()
}

impl Render for Host {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let desired = cx.global::<Session>().choice.is_old();
        let ready = gates_open(cx);
        if ready {
            self.activate(desired, !self.waiting_for_gates, window, cx);
            self.waiting_for_gates = false;
        }
        let session = cx.global::<Session>();
        let ask =
            ready && self.old && session.prompt && !cx.global::<LauncherState>().modal_visible;
        self.invitation_visible = ask;
        let colors = cx.global::<ThemeState>().colors(window.animation_time());
        let base = div().relative().size_full().overflow_hidden().bg(colors.bg);
        let page = if self.revealing
            && let Some(previous) = &self.other
        {
            let offset = window.viewport_size().height * if self.old { -1. } else { 1. };
            // Retain the invitation on the departing page; clearing it a frame
            // too early exposes the previous home page as a visible flash.
            let outgoing =
                div()
                    .size_full()
                    .child(previous.root.clone())
                    .when(self.departing_invitation, |page| {
                        page.child(modal::backdrop_surface(colors.backdrop)).child(
                            div()
                                .absolute()
                                .inset_0()
                                .p(px(16.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(upgrade_card(&colors.system_actions(), true, false)),
                        )
                    });
            base.bg(colors.surface)
                .child(stage(outgoing, self.sequence, false, offset, colors.bg))
                .child(stage(
                    self.current.root.clone(),
                    self.sequence,
                    true,
                    offset,
                    colors.bg,
                ))
                .child(div().absolute().inset_0().occlude())
        } else {
            base.child(self.current.root.clone())
        };
        let invitation = if ask {
            upgrade_dialog(&colors.system_actions(), session.saving, session.failed)
        } else {
            div().into_any_element()
        };
        page.child(modal::retained_dialog_keyboard(
            invitation,
            "launcher-interface-offer",
            ask,
            |cx| choose(Interface::OldUi, cx),
            window,
            cx,
        ))
    }
}

fn upgrade_dialog(c: &super::theme::ThemeColors, saving: bool, failed: bool) -> AnyElement {
    modal::retained_layer(
        upgrade_card(c, saving, failed),
        c.backdrop,
        true,
        "upgrade-interface",
        Duration::from_millis(250),
    )
}

fn upgrade_card(c: &super::theme::ThemeColors, saving: bool, failed: bool) -> Div {
    v_stack()
        .w(px(438.))
        .max_w(relative(1.0))
        .p(px(24.))
        .gap(px(12.))
        .rounded(px(22.))
        .bg(c.paper)
        .border_1()
        .border_color(c.border)
        .child(
            h_stack()
                .items_center()
                .gap(px(13.))
                .child(
                    img("images/logo.png")
                        .size(px(40.))
                        .object_fit(ObjectFit::Contain),
                )
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.text_primary)
                        .child(t!("Interface.invitation")),
                ),
        )
        .child(
            div()
                .text_size(px(14.))
                .line_height(px(22.))
                .text_color(c.text_primary)
                .child(t!("Interface.body")),
        )
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(20.))
                .text_color(if failed { c.danger } else { c.text_secondary })
                .child(if failed {
                    t!("Interface.save_failed")
                } else {
                    t!("Interface.return")
                }),
        )
        .child(
            h_stack()
                .mt(px(6.))
                .w_full()
                .justify_end()
                .gap(px(8.))
                .opacity(if saving { 0.55 } else { 1. })
                .child(
                    button::secondary_button(c, "keep-old-interface", t!("Interface.keep"))
                        .on_click(|_, _, cx| choose(Interface::OldUi, cx)),
                )
                .child(
                    button::primary_button(c, "try-new-interface", t!("Interface.switch"))
                        .on_click(|_, _, cx| choose(Interface::Ui, cx)),
                ),
        )
}

/// The Old UI uses its own native controls to issue the same preference edit.
#[derive(IntoElement)]
pub(crate) struct Selector;

impl RenderOnce for Selector {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = cx
            .global::<ThemeState>()
            .colors(window.animation_time())
            .system_actions();
        let option = |choice: Interface, label: &'static str| {
            let selected = choice == Interface::Ui;
            let control = if selected {
                button::primary_button(&c, label, label)
            } else {
                button::secondary_button(&c, label, label)
            };
            control
                .min_w(px(70.))
                .on_click(move |_, _, cx| choose(choice, cx))
        };
        h_stack()
            .w_full()
            .items_center()
            .gap(px(12.))
            .p(px(14.))
            .rounded(px(13.))
            .bg(c.paper)
            .border_1()
            .border_color(c.border)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(14.))
                    .text_color(c.text_primary)
                    .font_weight(FontWeight::MEDIUM)
                    .child(t!("Interface.label")),
            )
            .child(
                h_stack()
                    .gap(px(6.))
                    .child(option(Interface::Ui, "UI"))
                    .child(option(Interface::OldUi, "Old UI")),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn invitation_and_choices_are_not_implicit_consent() {
        for choice in [Interface::OldUi, Interface::Ui] {
            assert!(!Session::new(choice, true).prompt);
        }
        assert!(!Session::new(Interface::PendingUpgrade, false).prompt);
        let mut state = Session::new(Interface::PendingUpgrade, true);
        assert!(state.prompt && state.choice.is_old());
        assert!(state.begin(Interface::Ui));
        assert!(!state.begin(Interface::OldUi));
        assert!(state.choice.is_old());
        state.complete(Interface::Ui, false);
        assert!(state.failed && state.prompt && state.choice.is_old());
        assert!(state.begin(Interface::OldUi));
        state.complete(Interface::OldUi, true);
        assert!(!state.prompt && !state.failed);
        assert!(!state.begin(Interface::OldUi));
        assert!(state.begin(Interface::Ui));
        state.complete(Interface::Ui, true);
        assert_eq!(state.choice, Interface::Ui);
        state.changing = true;
        assert!(!state.begin(Interface::OldUi));
    }
}
