use gpui::*;

use crate::ui::state::launch_prereq::LaunchPrereqState;

mod panel;
pub(crate) use panel::dependency_list;

pub(crate) fn architecture_description(requirement: &crate::core::minecraft::package_architecture::ArchitectureRequirement) -> SharedString {
    use crate::core::minecraft::package_architecture::Compatibility;
    let compatibility = match requirement.compatibility {
        Compatibility::Native => t!("LaunchPrereq.architecture.native"),
        Compatibility::Emulated => t!("LaunchPrereq.architecture.emulated"),
        Compatibility::Unsupported => t!("LaunchPrereq.architecture.unsupported"),
        Compatibility::Unknown => t!("LaunchPrereq.architecture.unknown"),
    };
    #[cfg(target_arch = "aarch64")]
    if let Some(status) = prism_description(requirement) {
        return format!("{} · {}\n{}", requirement.package.label(), compatibility, status).into();
    }
    format!("{} · {}", requirement.package.label(), compatibility).into()
}

#[cfg(target_arch = "aarch64")]
fn prism_description(requirement: &crate::core::minecraft::package_architecture::ArchitectureRequirement) -> Option<SharedString> {
    use crate::core::minecraft::package_architecture::{Compatibility, PrismStatus};
    Some(match requirement.prism {
        PrismStatus::NotApplicable => {
            if crate::core::minecraft::package_architecture::host_architecture()
                == crate::core::minecraft::package_architecture::PackageArchitecture::Arm64
                && requirement.compatibility == Compatibility::Native
            {
                t!("LaunchPrereq.prism.notNeeded")
            } else {
                return None;
            }
        },
        PrismStatus::Ready => t!("LaunchPrereq.prism.ready"),
        PrismStatus::Legacy => t!("LaunchPrereq.prism.legacy"),
        PrismStatus::NeedsWindowsUpdate => t!("LaunchPrereq.prism.needsUpdate"),
        PrismStatus::Unsupported => t!("LaunchPrereq.prism.unsupported"),
        PrismStatus::Unknown => t!("LaunchPrereq.prism.unknown"),
    })
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn architecture_section(c: &crate::ui::theme::ThemeColors, r: &crate::core::minecraft::package_architecture::ArchitectureRequirement, scope: &'static str, enabled: bool) -> Div {
    use crate::core::minecraft::package_architecture::Compatibility;
    use crate::ui::components::button;
    let (label, color) = match r.compatibility {
        Compatibility::Native => (t!("LaunchPrereq.architecture.native"), c.stat_green_text),
        Compatibility::Emulated => (t!("LaunchPrereq.architecture.emulated"), c.text_primary),
        Compatibility::Unsupported => (t!("LaunchPrereq.architecture.unsupported"), c.danger),
        Compatibility::Unknown => (t!("LaunchPrereq.architecture.unknown"), c.stat_orange_text),
    };
    let actions = c.system_actions();
    let mut contents = v_stack().gap(px(6.))
        .child(h_stack().items_center().justify_between().gap(px(8.)).flex_wrap()
            .child(div().min_w(px(0.)).text_size(px(14.)).font_weight(FontWeight::SEMIBOLD)
                .child(format!("{} · {}", t!("LaunchPrereq.architecture.title"), r.package.label())))
            .child(div().text_size(px(12.)).text_color(color).child(label)));
    if let Some(description) = prism_description(r) {
        contents = contents.child(div().text_size(px(12.)).line_height(px(18.))
            .text_color(c.text_secondary).child(description));
    }
    if windows_update_recommended(r) {
        // A compatible older system can still check for updates; only a blocked
        // architecture gets a prominent primary action.
        contents = contents.child(h_stack().justify_end().child(button::command(&actions,
            SharedString::from(format!("{scope}-windows-update")),
            r.compatibility == Compatibility::Unsupported).child(t!("LaunchPrereq.prism.openUpdate"))
            .tab_stop(enabled).opacity(if enabled { 1. } else { 0.55 })
            .when(enabled, |b| b.on_click(|_, _, cx| open_prism_update(cx)))));
    }
    contents
}

pub(crate) fn architecture_visible(requirement: &crate::core::minecraft::package_architecture::ArchitectureRequirement) -> bool {
    use crate::core::minecraft::package_architecture::{Compatibility, PrismStatus};
    crate::core::minecraft::package_architecture::host_architecture()
        == crate::core::minecraft::package_architecture::PackageArchitecture::Arm64
        || requirement.prism != PrismStatus::NotApplicable
        || requirement.compatibility == Compatibility::Unsupported
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn third_party_emulation_visible(requirement: &crate::core::minecraft::package_architecture::ArchitectureRequirement) -> bool {
    use crate::core::minecraft::package_architecture::{PackageArchitecture, host_architecture};
    host_architecture() == PackageArchitecture::Arm64
        && matches!(requirement.package, PackageArchitecture::X86 | PackageArchitecture::X64)
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn open_box64_docs(cx: &mut App) {
    cx.open_url("https://github.com/ptitSeb/box64/blob/main/docs/COMPILE.md#box64ec-and-wowbox64-on-windows-on-arm");
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn open_fex_docs(cx: &mut App) {
    cx.open_url("https://github.com/FEX-Emu/FEX/discussions/5367");
}

pub(crate) fn manual_game_input(check: &crate::core::minecraft::launcher::preflight::LaunchPrerequisiteCheck) -> bool {
    check.platform == crate::core::minecraft::launcher::preflight::LaunchPlatform::Gdk
        && !crate::utils::mc_dependency::auto_game_input_supported(check.architecture.package)
}

pub(crate) fn open_game_input_docs(cx: &mut App) {
    cx.open_url(crate::utils::mc_dependency::GAMEINPUT_MANUAL_URL);
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn windows_update_recommended(requirement: &crate::core::minecraft::package_architecture::ArchitectureRequirement) -> bool {
    use crate::core::minecraft::package_architecture::{PackageArchitecture, PrismStatus};
    matches!(requirement.package, PackageArchitecture::X86 | PackageArchitecture::X64)
        && matches!(requirement.prism, PrismStatus::NeedsWindowsUpdate | PrismStatus::Legacy | PrismStatus::Unsupported | PrismStatus::Unknown)
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn open_prism_update(cx: &mut App) {
    if let Err(error) = crate::core::minecraft::package_architecture::open_windows_update() {
        crate::ui::components::toast::error(cx, format!("{}: {}", t!("LaunchPrereq.prism.openFailed"), error).into());
    }
}


pub fn render(window: &mut Window, cx: &mut App) -> AnyElement {
    // Onboarding is a separate guided tour, not a launch modal.
    let visible = cx.global::<LaunchPrereqState>().needs_attention();
    render_if(visible, window, cx)
}

pub(crate) fn render_if(visible: bool, window: &mut Window, cx: &mut App) -> AnyElement {
    let state = cx.global::<LaunchPrereqState>();
    let layer = if visible {
        panel::render(state, window, cx)
    } else {
        div().into_any_element()
    };
    crate::ui::components::modal::retained_dialog_keyboard(
        layer,
        "launch-prereq-keyboard",
        visible,
        crate::ui::hooks::launcher::dismiss_prerequisites,
        window,
        cx,
    )
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;
    use crate::ui::state::{
        i18n::I18n,
        launch_prereq::{LaunchPrereqMode, LaunchPrereqOperation},
        theme::ThemeState,
    };

    struct PrerequisiteProbe(FocusHandle);

    impl Render for PrerequisiteProbe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
                .child(div().track_focus(&self.0).child("Launch"))
                .child(super::render(window, cx))
        }
    }

    #[gpui::test]
    fn prerequisite_dialog_keyboard_protects_busy_operations_and_restores_focus(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            cx.set_global(crate::ui::components::toast::ToastState::default());
            let mut state = LaunchPrereqState::default();
            state.visible = false;
            state.mode = LaunchPrereqMode::Launch;
            cx.set_global(state);
        });
        let (view, visual) = cx.add_window_view(|_, cx| {
            cx.observe_global::<LaunchPrereqState>(|_, cx| cx.notify()).detach();
            PrerequisiteProbe(cx.focus_handle().tab_stop(true))
        });
        let trigger = view.read_with(visual, |view, _| view.0.clone());
        visual.update(|window, cx| {
            window.focus(&trigger, cx);
            cx.update_global(|state: &mut LaunchPrereqState, _| {
                state.visible = true;
                state.operation = Some(LaunchPrereqOperation::InstallingGameInput);
            });
        });
        visual.run_until_parked();
        for width in [760., 1069., 1366.] {
            visual.simulate_resize(size(px(width), px(660.)));
            visual.run_until_parked();
            let bounds = visual.debug_bounds("launch-prerequisite-dialog").expect("runtime paper mounted");
            assert_eq!(bounds.size.width, px(472.));
            assert!(bounds.size.height > px(0.) && bounds.size.height <= px(594.));
        }
        visual.simulate_keystrokes("tab shift-tab escape");
        visual.update(|window, cx| {
            assert!(!trigger.is_focused(window));
            let state = cx.global::<LaunchPrereqState>();
            assert!(state.visible);
            assert_eq!(state.operation, Some(LaunchPrereqOperation::InstallingGameInput));
            cx.update_global(|state: &mut LaunchPrereqState, _| {
                state.operation = None;
                state.error_message = Some("Fixture error".into());
            });
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            use crate::core::minecraft::launcher::preflight::{LaunchPlatform, LaunchPrerequisiteCheck};
            use crate::utils::mc_dependency::{MissingUwpDependency, UwpDependencyIssueKind};
            cx.update_global(|state: &mut LaunchPrereqState, _| {
                state.error_message = Some(format!("HTTP 403 Forbidden: https://example.com/{}", "a".repeat(220)).into());
                state.check = Some(LaunchPrerequisiteCheck {
                    architecture: Default::default(), platform: LaunchPlatform::Gdk,
                    developer_mode_required: false,
                    missing_uwp_dependencies: ["Microsoft.NET.Native.Runtime.1.4", "Microsoft.Services.Store.Engagement"]
                        .map(|name| MissingUwpDependency {
                            architecture: crate::core::minecraft::package_architecture::PackageArchitecture::X64,
                            name: name.into(), pfn: name.into(), min_version: None,
                            issue_kind: UwpDependencyIssueKind::Missing,
                        }).into(),
                    game_input_plan: None,
                    windows_app_sdk_plan: None,
                });
            });
        });
        visual.simulate_resize(size(px(420.), px(660.)));
        visual.run_until_parked();
        assert!(visual.debug_bounds("prereq-framework").is_none());
        let copy = visual.debug_bounds("prereq-copy-name-1").expect("copy package name");
        visual.simulate_click(copy.center(), Modifiers::none());
        visual.run_until_parked();
        assert_eq!(visual.cx.read_from_clipboard().and_then(|item| item.text()).as_deref(),
            Some("Microsoft.Services.Store.Engagement"));
        assert!(visual.debug_bounds("prereq-gaming").is_none());
        assert!(visual.debug_bounds("prereq-gdk").is_none());
        let warning = visual.debug_bounds("prereq-gdk-warning").expect("GDK compatibility warning");
        let footer = visual.debug_bounds("prereq-footer").expect("fixed actions");
        assert!(warning.bottom() <= footer.top() && footer.bottom() <= px(660.));
        for (gaming, id, url) in [
            (false, "prereq-framework", "https://www.mcappx.com/download/mc-framework/"),
            (true, "prereq-gaming", "https://www.mcappx.com/download/xbox-gaming-services/"),
        ] {
            visual.update(|_, cx| {
                cx.update_global(|state: &mut LaunchPrereqState, _| {
                    let check = state.check.as_mut().unwrap();
                    use crate::core::minecraft::launcher::preflight::LaunchPlatform;
                    check.platform = if gaming { LaunchPlatform::Gdk } else { LaunchPlatform::Uwp };
                    if gaming {
                        check.missing_uwp_dependencies.truncate(1);
                        check.missing_uwp_dependencies[0].name = "Microsoft.GamingServices".into();
                    }
                });
            });
            visual.run_until_parked();
            assert!(visual.debug_bounds("prereq-gdk").is_none());
            assert_eq!(visual.debug_bounds("prereq-gdk-warning").is_some(), gaming);
            let link = visual.debug_bounds(id).expect("component download page");
            visual.simulate_click(link.center(), Modifiers::none());
            visual.run_until_parked();
            assert_eq!(visual.cx.opened_url().as_deref(), Some(url));
        }
        visual.simulate_keystrokes("escape");
        visual.update(|window, cx| {
            assert!(!cx.global::<LaunchPrereqState>().visible);
            assert!(trigger.is_focused(window));
        });
    }
}
