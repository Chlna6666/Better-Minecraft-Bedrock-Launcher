use super::chrome::{self, Panel};
use super::*;
use crate::ui::animation::request_layout_frame;
use crate::ui::components::chrome_material::ChromeMaterial;
use crate::ui::components::input::{InputEvent, InputState};
use crate::ui::state::bedrock_auth::BedrockAuthState;
use crate::ui::theme::ThemeColors;
use crate::ui::views::{
    manage::state::ManagePageState, settings::state::SettingsPageState,
};

mod cover_editor;
mod icon_editor;
pub(super) mod notifications;
mod panels;
mod search;
use icon_editor::IconEditor;
use panels::Sheet;

fn chrome_material(cx: &App) -> ChromeMaterial {
    let state = cx.global::<SettingsPageState>();
    ChromeMaterial {
        mode: state.glass_material,
        blur_px: state.chrome_blur_preview.for_material(state.glass_material),
    }
}

fn titlebar_over_photo(cx: &App) -> bool {
    let state = cx.global::<SettingsPageState>();
    if state.background_opacity_preview <= 0. {
        return false;
    }
    match state.background_option.as_ref() {
        "local" => super::background_support::has_supported_background_extension(
            state.local_image_path.trim(),
        ),
        "network" => {
            let url = state.network_image_url.trim();
            url.starts_with("https://") || url.starts_with("http://")
        }
        _ => false,
    }
}

pub(super) fn navigate_focus(event: &KeyDownEvent, window: &mut Window, cx: &mut App) {
    let key = &event.keystroke;
    if key.key == "k" && (key.modifiers.control || key.modifiers.platform) && !key.modifiers.alt {
        chrome::show(Panel::Search, cx);
        cx.stop_propagation();
        return;
    }
    if key.key == "escape" && crate::ui::components::dropdown::dismiss_active(window, cx) {
        cx.stop_propagation();
        return;
    }
    if key.key == "escape" && cx.global::<AppChromeState>().panel == Panel::InstanceCover {
        return;
    }
    if key.key == "escape" && cx.global::<AppChromeState>().panel != Panel::Closed {
        chrome::show(Panel::Closed, cx);
        cx.stop_propagation();
        return;
    }
    if !key.modifiers.modified()
        && cx.global::<AppChromeState>().panel == Panel::Closed
        && crate::ui::navigation::current_route(cx) == crate::ui::navigation::AppRoute::Home
    {
        let direction = match key.key.as_str() {
            "left" => -1,
            "right" => 1,
            _ => 0,
        };
        if direction != 0 {
            crate::ui::views::home::step(cx, direction);
            cx.stop_propagation();
            return;
        }
    }
    let mut modifiers = key.modifiers;
    modifiers.shift = false;
    if key.key != "tab" || modifiers.modified() {
        return;
    }
    cx.stop_propagation();
    if key.modifiers.shift {
        window.focus_prev(cx)
    } else {
        window.focus_next(cx)
    }
}

pub(super) struct AppChromeView {
    _subscriptions: Vec<Subscription>,
    index: usize,
    reduced: bool,
    glass: ChromeMaterial,
    titlebar_over_photo: bool,
    blocked: bool,
    trigger: FocusHandle,
    panel: Panel,
    icon_editor: Option<IconEditor>,
    cover_editor: Option<cover_editor::CoverEditor>,
    panel_focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    picker_input: Entity<InputState>,
    picker_search_focus: FocusHandle,
    search: Entity<InputState>,
    search_highlight: usize,
    search_scroll: ScrollHandle,
    sheet: Sheet,
    startup: startup_entrance::Frame,
}

impl AppChromeView {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let window_handle = window.any_window_handle();
        let picker_input = cx.new(|cx| InputState::new(window, cx));
        let search = cx.new(|cx| InputState::new(window, cx));
        let index = cx.global::<AppChromeState>().index;
        let subscriptions = vec![
            cx.observe_global_in::<AppChromeState>(window, Self::sync),
            cx.observe_global::<BedrockAuthState>(|_, cx| cx.notify()),
            cx.observe_global::<I18n>(|_, cx| cx.notify()),
            cx.observe_global::<ThemeState>(|_, cx| cx.notify()),
            cx.observe_global::<UpdateState>(|_, cx| cx.notify()),
            cx.observe_global::<ManagePageState>(|this, cx| {
                if matches!(this.panel, Panel::Launcher | Panel::InstanceActions | Panel::Search) {
                    cx.notify();
                }
            }),
            cx.observe_global::<SettingsPageState>(|this, cx| {
                let glass = chrome_material(cx);
                let over_photo = titlebar_over_photo(cx);
                if glass != this.glass || over_photo != this.titlebar_over_photo {
                    this.glass = glass;
                    this.titlebar_over_photo = over_photo;
                    cx.notify();
                }
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                ThemeState::system_appearance_changed(window.appearance(), cx);
            }),
            cx.observe_window_activation(window, |this, _, cx| {
                this.reduced = crate::core::ui_prefs::reduced_motion();
                cx.notify();
            }),
            cx.observe_window_bounds(window, |_, _, cx| cx.notify()),
            cx.subscribe(&picker_input, |this, input, event: &InputEvent, cx| {
                if this.panel != Panel::Launcher { return; }
                match event {
                    InputEvent::Focus => {
                        // Reversing a visible collapse by focusing its field is
                        // allowed. A fully hidden field is not mounted.
                        this.sheet.set_search_open(true);
                        cx.notify();
                    }
                    InputEvent::Change => {
                        this.sheet.reset_query(!input.read(cx).value().trim().is_empty());
                        cx.notify();
                    }
                    InputEvent::PressEnter { secondary: false } if this.sheet.search_is_open() && !input.read(cx).is_composing() => {
                        this.choose_highlighted(cx);
                    }
                    _ => {}
                }
            }),
            cx.subscribe(&search, move |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { secondary: false } if this.panel == Panel::Search => {
                    let Some(action) = this.highlighted_search_action(cx) else { return };
                    let view = cx.weak_entity();
                    cx.defer(move |cx| {
                        let _ = window_handle.update(cx, |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                if this.panel == Panel::Search {
                                    this.activate_search(action, window, cx);
                                }
                            });
                        });
                    });
                }
                InputEvent::Change if this.panel == Panel::Search => {
                    this.reset_search_results();
                    cx.notify();
                }
                _ => {}
            }),
        ];
        Self {
            _subscriptions: subscriptions,
            index,
            reduced: crate::core::ui_prefs::reduced_motion(),
            glass: chrome_material(cx),
            titlebar_over_photo: titlebar_over_photo(cx),
            blocked: false,
            trigger: cx.focus_handle().tab_stop(true),
            panel: Panel::Closed,
            icon_editor: None,
            cover_editor: None,
            panel_focus: cx.focus_handle(),
            return_focus: None,
            picker_input,
            picker_search_focus: cx.focus_handle().tab_stop(true),
            search,
            search_highlight: 0,
            search_scroll: ScrollHandle::new(),
            sheet: Sheet::default(),
            startup: startup_entrance::Frame::default(),
        }
    }

    pub(super) fn set_startup_frame(
        &mut self, frame: startup_entrance::Frame, cx: &mut Context<Self>,
    ) {
        if self.startup != frame {
            self.startup = frame;
            cx.notify();
        }
    }

    pub(super) fn set_auth_blocked(
        &mut self,
        blocked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.blocked = blocked;
        if blocked {
            if self.panel != Panel::Closed {
                chrome::show(Panel::Closed, cx);
            }
            self.return_focus = None;
            self.sheet = Sheet::default();
        }
        self.sync(window, cx);
        cx.notify();
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.global::<AppChromeState>();
        let panel = if self.blocked {
            Panel::Closed
        } else {
            state.panel
        };
        if self.index != state.index {
            self.index = state.index;
            cx.notify();
        }
        if self.panel == panel {
            return;
        }
        if self.panel == Panel::Closed && panel != Panel::Closed {
            self.return_focus = window.focused(cx);
        }
        if self.panel == Panel::Launcher && panel == Panel::Closed && !self.blocked && !self.reduced
        {
            self.sheet.close();
        } else if panel != Panel::Launcher || !self.sheet.visible {
            self.sheet = Sheet::default();
        }
        self.panel = panel;
        if panel != Panel::InstanceIcon { self.icon_editor = None; }
        if panel != Panel::InstanceCover { self.cover_editor = None; }
        if panel != Panel::Closed {
            window.focus(&self.panel_focus, cx);
        }
        match panel {
            Panel::Closed => {
                if let Some(focus) = self.return_focus.take()
                    && !self.blocked
                {
                    window.focus(&focus, cx);
                }
            }
            Panel::Search => {
                self.reset_search_results();
                crate::ui::hooks::local_versions::ensure_loaded(
                    crate::ui::hooks::local_versions::VersionRefresh::IfNeeded,
                    cx,
                );
                self.search.update(cx, |state, cx| {
                    state.set_text("", cx);
                    state.set_placeholder(t!("GlobalSearch.placeholder"), cx);
                    window.focus(&state.focus_handle(cx), cx);
                });
            }
            Panel::Launcher => {
                self.sheet.open(self.reduced);
                self.sheet.set_search_open(false);
                self.sheet.reset_query(false);
                self.picker_input.update(cx, |state, cx| {
                    state.set_text("", cx);
                    state.set_placeholder(t!("ManagePage.search_placeholder"), cx);
                });
            }
            Panel::AddInstance | Panel::InstanceActions | Panel::Notifications => {}
            Panel::InstanceCover => {
                let target = cx.global::<AppChromeState>().icon_target.as_ref();
                self.cover_editor = target.and_then(|target| {
                    cx.global::<ManagePageState>().versions.iter().find(|entry| &entry.path == target)
                        .map(|entry| cover_editor::CoverEditor::new(entry.path.clone(), entry.game_info.home_cover()))
                });
            }
            Panel::InstanceIcon => {
                let instances = cx.global::<ManagePageState>();
                let target = cx.global::<AppChromeState>().icon_target.as_ref();
                let instance = match target {
                    Some(target) => instances.versions.iter().find(|entry| &entry.path == target),
                    None => instances.selected(),
                };
                self.icon_editor = instance.cloned().map(IconEditor::new);
            }
        }
        cx.notify();
    }
}

impl Render for AppChromeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = window.animation_time();
        let theme = cx.global::<ThemeState>();
        let c = theme.colors(now);
        if theme.is_animating(now) {
            request_layout_frame(window);
        }
        let mut root = div()
            .absolute()
            .inset_0()
            .when(self.titlebar_over_photo, |root| {
                // Gradually blend the themed title tint into the same photo.
                // It is only paint: the native drag/client regions stay in titlebar.
                let h = crate::ui::components::page_shell::PAGE_INSET_TOP
                    + crate::ui::components::page_shell::compact_chrome_extra(window.viewport_size().width);
                root.child(
                    div().absolute().left_0().right_0().top_0().h(h + px(30.))
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(c.bg.alpha(0.42), 0.),
                            linear_color_stop(c.bg.alpha(0.), 1.),
                        )),
                )
            })
            .child(self.startup.paint(startup_entrance::Zone::Title, chrome::titlebar(
                &c,
                chrome::auth::trigger(
                    &cx.global::<BedrockAuthState>().snapshot,
                    &c,
                    self.blocked || self.panel != Panel::Closed,
                    self.trigger.clone(),
                ),
                self.glass,
                self.titlebar_over_photo,
                self.index,
                window.viewport_size().width,
                window.scale_factor(),
                cx,
            )));
        if self.panel == Panel::Search {
            root = root.child(self.search_panel(&c, cx));
        }
        if self.panel == Panel::Notifications {
            root = root.child(notifications::panel(&c, window.viewport_size().height, cx));
        }
        if self.panel == Panel::AddInstance {
            root = root.child(self.instance_commands(&c, None));
        } else if self.panel == Panel::InstanceActions {
            root = root.child(self.instance_commands(&c, cx.global::<ManagePageState>().selected()));
        }
        if self.panel == Panel::InstanceIcon && let Some(panel) = self.icon_panel(&c, window, cx) {
            root = root.child(panel);
        }
        if self.panel == Panel::InstanceCover && let Some(panel) = self.cover_panel(&c, window, cx) {
            root = root.child(panel);
        }
        if self.sheet.visible {
            root = root.child(self.launch_sheet(&c, window, cx));
        }
        root
    }
}
