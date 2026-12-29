use crate::ui::animation::ease_out_cubic;
use crate::ui::theme::ThemeColors;
use gpui::AnimationExt as _;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

mod measurement;

const OPEN_DURATION_SECS: f32 = 0.14;
const CLOSE_DURATION_SECS: f32 = 0.13;

const TRIGGER_HEIGHT: f32 = 40.0;
const MENU_MAX_HEIGHT: f32 = 330.0;
const MENU_DETAIL_MAX_HEIGHT: f32 = 312.0;
const MENU_ROW_HEIGHT: f32 = 34.0;
const MENU_DETAIL_ROW_HEIGHT: f32 = 44.0;
const MENU_GAP: f32 = 6.0;
const MENU_PADDING_TOP: f32 = 5.0;
const MENU_PADDING_BOTTOM: f32 = 5.0;
const MENU_ROW_GAP: f32 = 0.0;
const MENU_WINDOW_EDGE_PADDING: f32 = 10.0;
const MENU_MIN_PREVIEW_ROWS: f32 = 3.0;
const MENU_CONTENT_PADDING_X: f32 = 44.0;
const MENU_CHECK_ICON_ALLOWANCE: f32 = 28.0;
const MENU_MIN_WIDTH: f32 = 154.0;
const MENU_MAX_WIDTH: f32 = 360.0;

#[derive(Clone, Eq, PartialEq)]
pub struct DropdownOption {
    pub label: SharedString,
    pub detail: Option<SharedString>,
}

impl From<&'static str> for DropdownOption {
    fn from(value: &'static str) -> Self {
        Self {
            label: SharedString::from(value),
            detail: None,
        }
    }
}

impl From<SharedString> for DropdownOption {
    fn from(value: SharedString) -> Self {
        Self {
            label: value,
            detail: None,
        }
    }
}

struct DropdownState {
    focus: FocusHandle,
    phase: DropdownPhase,
    animation_duration: Duration,
    trigger_bounds: Option<Bounds<Pixels>>,
    menu_scroll_handle: UniformListScrollHandle,
    open_generation: u64,
    scroll_bound_generation: u64,
    label_measurement: Option<measurement::LabelMeasurement>,
    option_generation: Option<u64>,
    keyboard_highlight: Option<usize>,
    scheduled_phase: Option<DropdownPhase>,
}

type DropdownTriggerBuilder =
    Rc<dyn Fn(&ThemeColors, Pixels, Pixels, bool, DropdownMotion, &SharedString) -> AnyElement>;

/// A dropdown's discrete motion target, shared by its trigger and retained popup.
///
/// The transition keeps the short cubic opening/closing timing, including the remaining
/// curve duration after reversal. GPUI retargets an active track from its presented value.
#[derive(Clone, Copy)]
pub struct DropdownMotion {
    phase: DropdownPhase,
    duration: Duration,
}

impl DropdownMotion {
    fn target(self) -> f32 {
        if matches!(
            self.phase,
            DropdownPhase::Opening { .. } | DropdownPhase::Open
        ) {
            1.0
        } else {
            0.0
        }
    }

    fn source(self) -> f32 {
        let (at, length) = match self.phase {
            DropdownPhase::Opening { at } => (at, OPEN_DURATION_SECS),
            DropdownPhase::Closing { at } => (at, CLOSE_DURATION_SECS),
            DropdownPhase::Closed | DropdownPhase::Open => return self.target(),
        };
        let elapsed = Duration::from_secs_f32(length).saturating_sub(self.duration);
        phase_progress(self.phase, at + elapsed)
    }

    fn animation(self) -> Animation {
        Animation::from_spec(
            AnimationSpec::new(self.duration)
                .ease(Easing::OutCubic)
                .fill_mode(FillMode::Forwards),
        )
    }

    /// Rotate a custom trigger's chevron on the presentation lane.
    ///
    /// The supplied SVG keeps its size, tint and opacity. Completion renders the owning view
    /// once to settle the phase or remove the closing overlay; intermediate frames do not.
    pub fn chevron(self, icon: Svg) -> AnyElement {
        if self.phase == DropdownPhase::Closed {
            return icon.into_any_element();
        }
        let target = self.target();
        icon.with_visual_animation(
            "dropdown-chevron",
            self.animation().with_property(AnimationProperty::rotation(
                radians(self.source() * std::f32::consts::PI),
                radians(target * std::f32::consts::PI),
            )),
        )
        .expect("rotation is a declared presentation property")
        .into_any_element()
    }
}

impl DropdownState {
    fn set_phase(&mut self, phase: DropdownPhase, now: Instant) {
        if phase != self.phase {
            self.animation_duration = match phase {
                DropdownPhase::Opening { at } => Duration::from_secs_f32(OPEN_DURATION_SECS)
                    .saturating_sub(now.saturating_duration_since(at)),
                DropdownPhase::Closing { at } => Duration::from_secs_f32(CLOSE_DURATION_SECS)
                    .saturating_sub(now.saturating_duration_since(at)),
                DropdownPhase::Closed | DropdownPhase::Open => self.animation_duration,
            };
        }
        self.phase = phase;
    }
}

pub struct DropdownOverlayState {
    active_by_window: HashMap<u64, DropdownOverlaySnapshot>,
    next_revision: u64,
}

impl Default for DropdownOverlayState {
    fn default() -> Self {
        Self {
            active_by_window: HashMap::new(),
            next_revision: 0,
        }
    }
}

impl Global for DropdownOverlayState {}

#[derive(Clone)]
struct DropdownOverlaySnapshot {
    revision: u64,
    id: ElementId,
    parent_view_id: EntityId,
    state: WeakEntity<DropdownState>,
    colors: ThemeColors,
    width: Pixels,
    trigger_bounds: Option<Bounds<Pixels>>,
    options: Rc<Vec<DropdownOption>>,
    selected_index: usize,
    keyboard_highlight: Option<usize>,
    menu_scroll_handle: UniformListScrollHandle,
    on_select: Rc<dyn Fn(usize, &mut Window, &mut App)>,
    scroll_id: SharedString,
    top_left: Point<Pixels>,
    open_up: bool,
    phase: DropdownPhase,
    animation_duration: Duration,
    menu_h: Pixels,
    row_height: Pixels,
    activate_on_press: bool,
}

#[derive(Clone)]
struct DropdownOptionContext {
    colors: ThemeColors,
    options: Rc<Vec<DropdownOption>>,
    selected_index: usize,
    keyboard_highlight: Option<usize>,
    state: WeakEntity<DropdownState>,
    on_select: Rc<dyn Fn(usize, &mut Window, &mut App)>,
    parent_view_id: EntityId,
    owner_window_id: u64,
    overlay_id: ElementId,
    activate_on_press: bool,
    interactive: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DropdownPhase {
    Closed,
    Opening { at: Instant },
    Open,
    Closing { at: Instant },
}

impl DropdownPhase {
    fn accepts_input(self) -> bool {
        matches!(self, Self::Opening { .. } | Self::Open)
    }

    fn is_visible(self) -> bool {
        matches!(
            self,
            Self::Opening { .. } | Self::Open | Self::Closing { .. }
        )
    }
}

impl DropdownOverlayState {
    pub(crate) fn revision_for_id(&self, owner_window_id: u64, id: &'static str) -> Option<u64> {
        self.active_for_window(owner_window_id)
            .filter(|snapshot| snapshot.id == ElementId::from(id))
            .map(|snapshot| snapshot.revision)
    }

    fn set_active(&mut self, owner_window_id: u64, mut snapshot: DropdownOverlaySnapshot) {
        self.next_revision = self.next_revision.wrapping_add(1);
        snapshot.revision = self.next_revision;
        self.active_by_window.insert(owner_window_id, snapshot);
    }

    /// Identifies the current overlay snapshot for this window. Clearing returns `None`,
    /// so observers can repaint a removed overlay without waking unrelated windows.
    pub(crate) fn revision_for_window(&self, owner_window_id: u64) -> Option<u64> {
        self.active_for_window(owner_window_id)
            .map(|active| active.revision)
    }

    pub(crate) fn clear_for_window(&mut self, owner_window_id: u64) {
        self.active_by_window.remove(&owner_window_id);
    }

    fn active_for_window(&self, owner_window_id: u64) -> Option<&DropdownOverlaySnapshot> {
        self.active_by_window.get(&owner_window_id)
    }

    fn clear_if_matches(&mut self, owner_window_id: u64, id: &ElementId) {
        if self
            .active_by_window
            .get(&owner_window_id)
            .is_some_and(|active| &active.id == id)
        {
            self.active_by_window.remove(&owner_window_id);
        }
    }
}

fn opening_progress(now: Instant, at: Instant) -> f32 {
    let t = (now.duration_since(at).as_secs_f32() / OPEN_DURATION_SECS).clamp(0.0, 1.0);
    ease_out_cubic(t)
}

fn closing_progress(now: Instant, at: Instant) -> f32 {
    let t = (now.duration_since(at).as_secs_f32() / CLOSE_DURATION_SECS).clamp(0.0, 1.0);
    1.0 - ease_out_cubic(t)
}

fn phase_progress(phase: DropdownPhase, now: Instant) -> f32 {
    match phase {
        DropdownPhase::Closed => 0.0,
        DropdownPhase::Open => 1.0,
        DropdownPhase::Opening { at } => opening_progress(now, at),
        DropdownPhase::Closing { at } => closing_progress(now, at),
    }
    .clamp(0.0, 1.0)
}

fn inverse_ease_out_cubic(progress: f32) -> f32 {
    let progress = progress.clamp(0.0, 1.0);
    1.0 - (1.0 - progress).cbrt()
}

fn opening_phase_from_progress(now: Instant, progress: f32) -> DropdownPhase {
    let elapsed = Duration::from_secs_f32(
        OPEN_DURATION_SECS * inverse_ease_out_cubic(progress.clamp(0.0, 1.0)),
    );
    DropdownPhase::Opening {
        at: now.checked_sub(elapsed).unwrap_or(now),
    }
}

fn closing_phase_from_progress(now: Instant, progress: f32) -> DropdownPhase {
    let elapsed = Duration::from_secs_f32(
        CLOSE_DURATION_SECS * inverse_ease_out_cubic(1.0 - progress.clamp(0.0, 1.0)),
    );
    DropdownPhase::Closing {
        at: now.checked_sub(elapsed).unwrap_or(now),
    }
}

fn toggle_dropdown_phase(phase: DropdownPhase, now: Instant) -> DropdownPhase {
    match phase {
        DropdownPhase::Closed => DropdownPhase::Opening { at: now },
        DropdownPhase::Open => DropdownPhase::Closing { at: now },
        DropdownPhase::Opening { .. } => {
            closing_phase_from_progress(now, phase_progress(phase, now))
        }
        DropdownPhase::Closing { .. } => {
            opening_phase_from_progress(now, phase_progress(phase, now))
        }
    }
}

fn begin_dropdown_close(phase: DropdownPhase, now: Instant) -> DropdownPhase {
    match phase {
        DropdownPhase::Closed | DropdownPhase::Closing { .. } => phase,
        DropdownPhase::Open => DropdownPhase::Closing { at: now },
        DropdownPhase::Opening { .. } => {
            closing_phase_from_progress(now, phase_progress(phase, now))
        }
    }
}

fn phase_after_deadline(phase: DropdownPhase, now: Instant) -> DropdownPhase {
    match phase {
        DropdownPhase::Opening { at }
            if now.saturating_duration_since(at) >= Duration::from_secs_f32(OPEN_DURATION_SECS) =>
        {
            DropdownPhase::Open
        }
        DropdownPhase::Closing { at }
            if now.saturating_duration_since(at)
                >= Duration::from_secs_f32(CLOSE_DURATION_SECS) =>
        {
            DropdownPhase::Closed
        }
        phase => phase,
    }
}

fn desired_dropdown_height(option_count: f32, row_height: Pixels) -> Pixels {
    px(MENU_PADDING_TOP + MENU_PADDING_BOTTOM) + (row_height + px(MENU_ROW_GAP)) * option_count
}

fn choose_dropdown_direction(
    available_above: Pixels,
    available_below: Pixels,
    desired_height: Pixels,
) -> bool {
    let can_fit_below = available_below >= desired_height;
    let can_fit_above = available_above >= desired_height;

    if can_fit_below && !can_fit_above {
        return false;
    }
    if can_fit_above && !can_fit_below {
        return true;
    }
    if can_fit_above && can_fit_below {
        return available_above > available_below;
    }

    available_above > available_below
}

fn desired_dropdown_menu_width(
    widest_label: Pixels,
    trigger_width: Pixels,
    window_width: Pixels,
) -> Pixels {
    let desired_width = widest_label + px(MENU_CONTENT_PADDING_X + MENU_CHECK_ICON_ALLOWANCE);
    let max_width =
        (window_width - px(MENU_WINDOW_EDGE_PADDING * 2.0)).clamp(px(1.), px(MENU_MAX_WIDTH));

    desired_width
        .max(trigger_width)
        .max(px(MENU_MIN_WIDTH))
        .min(max_width)
}

fn option_row(context: &DropdownOptionContext, index: usize, height: Pixels) -> AnyElement {
    let option = &context.options[index];
    let is_selected = index == context.selected_index;
    let item_bg = if is_selected {
        Hsla {
            a: 0.12,
            ..context.colors.accent
        }
    } else {
        Hsla {
            a: 0.0,
            ..context.colors.surface
        }
    };
    let keyboard_focused = context.keyboard_highlight == Some(index);
    let item_fg = if is_selected {
        context.colors.accent_text
    } else {
        context.colors.text_primary
    };
    let state = context.state.clone();
    let on_select = context.on_select.clone();
    let parent_view_id = context.parent_view_id;
    let owner_window_id = context.owner_window_id;
    let overlay_id = context.overlay_id.clone();

    let select = Rc::new(move |window: &mut Window, cx: &mut App| {
        cx.stop_propagation();
        (on_select)(index, window, cx);

        let now = Instant::now();
        if let Err(error) = state.update(cx, |state, _| {
            state.set_phase(begin_dropdown_close(state.phase, now), now);
        }) {
            cx.update_global(|overlay: &mut DropdownOverlayState, _cx| {
                overlay.clear_if_matches(owner_window_id, &overlay_id);
            });
            tracing::debug!("dropdown close after selection skipped: {error:?}");
        } else {
            cx.notify(parent_view_id);
        }
    });
    let select_on_press = select.clone();
    div()
        .h(height + px(MENU_ROW_GAP))
        .pb(px(MENU_ROW_GAP))
        .child(
            div()
                .id(("dropdown-option", index))
                .h(height)
                .rounded(px(9.))
                .px(px(10.))
                .flex()
                .items_center()
                .justify_between()
                .cursor_pointer()
                .bg(item_bg)
                .border_1()
                .border_color(transparent_black())
                .when(keyboard_focused, |row| {
                    row.border_color(context.colors.accent_text)
                })
                .child(
                    div()
                        .min_w(px(0.))
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(px(13.))
                                .font_weight(if is_selected {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(item_fg)
                                .child(option.label.clone()),
                        )
                        .when_some(option.detail.clone(), |this, detail| {
                            this.child(
                                div()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .text_size(px(11.))
                                    .text_color(context.colors.text_secondary)
                                    .child(detail),
                            )
                        }),
                )
                .when(is_selected, |this| {
                    this.child(
                        svg()
                            .path(lucide_gpui::icon!(check))
                            .w(px(16.))
                            .h(px(16.))
                            .flex_shrink_0()
                            .opacity(0.9)
                            .text_color(item_fg),
                    )
                })
                .hover(|style| {
                    style.bg(Hsla {
                        a: 0.60,
                        ..context.colors.surface_hover
                    })
                })
                .when(context.interactive && context.activate_on_press, |row| {
                    row.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        select_on_press(window, cx)
                    })
                })
                .when(context.interactive && !context.activate_on_press, |row| {
                    row.on_click(move |_, window, cx| select(window, cx))
                }),
        )
        .into_any_element()
}

pub fn render_overlay(window: &mut Window, state: &DropdownOverlayState) -> AnyElement {
    let owner_window_id = window.window_handle().window_id().as_u64();
    let Some(active) = state.active_for_window(owner_window_id) else {
        return div().into_any_element();
    };

    let colors = active.colors;
    let menu_scroll_handle = active.menu_scroll_handle.clone();
    let options = active.options.clone();
    let selected_index = normalize_selected_index(active.selected_index, options.len());
    let motion = DropdownMotion {
        phase: active.phase,
        duration: active.animation_duration,
    };
    let target = motion.target();

    if active.menu_h <= px(1.0) || active.width <= px(1.0) {
        return div().absolute().inset_0().into_any_element();
    }

    let option_context = DropdownOptionContext {
        colors,
        options: options.clone(),
        selected_index,
        keyboard_highlight: active.keyboard_highlight,
        state: active.state.clone(),
        on_select: active.on_select.clone(),
        parent_view_id: active.parent_view_id,
        owner_window_id,
        overlay_id: active.id.clone(),
        activate_on_press: active.activate_on_press,
        interactive: active.phase.accepts_input(),
    };
    let option_count = options.len();
    let row_height = active.row_height;
    let option_list = uniform_list(
        active.scroll_id.clone(),
        option_count,
        move |range, _window, _cx| {
            range
                .map(|index| option_row(&option_context, index, row_height))
                .collect::<Vec<_>>()
        },
    )
    .with_sizing_behavior(gpui::ListSizingBehavior::Auto)
    .with_item_height(row_height + px(MENU_ROW_GAP))
    .track_scroll(menu_scroll_handle)
    .h_full();
    // Keep the menu and its hit geometry at final bounds during the fade.
    // A reveal mask trims glyphs in intermediate frames and isn't part of the final design.
    let popup = div()
        .absolute()
        .left(active.top_left.x)
        .top(active.top_left.y)
        .w(active.width)
        .h(active.menu_h)
        .rounded(px(14.))
        .bg(colors.paper)
        .border_1()
        .border_color(colors.border)
        .shadow(vec![BoxShadow {
            color: rgba(0x0b173520).into(),
            offset: point(px(0.), px(8.)),
            blur_radius: px(32.),
            spread_radius: px(0.),
        }])
        .when(active.phase.accepts_input(), |popup| {
            popup.occlude()
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        })
        .child(
            div()
                .size_full()
                .rounded(px(14.))
                .overflow_hidden()
                .p(px(MENU_PADDING_TOP))
                .child(option_list),
        )
        .with_visual_animation(
            active.id.clone(),
            motion
                .animation()
                .with_property(AnimationProperty::opacity(motion.source(), target)),
        )
        .expect("opacity is a declared presentation property");

    div()
        .absolute()
        .inset_0()
        // The closing pixels may persist, but cannot swallow the next click.
        .when(active.phase.accepts_input(), |layer| layer.occlude().on_any_mouse_down({
            let state = active.state.clone();
            let parent_view_id = active.parent_view_id;
            let overlay_id = active.id.clone();
            let trigger_bounds = active.trigger_bounds.clone();
            move |event, _window, cx| {
                cx.stop_propagation();
                let now = Instant::now();
                let clicked_trigger = trigger_bounds
                    .as_ref()
                    .is_some_and(|bounds| bounds.contains(&event.position));

                match state.update(cx, |s, _| {
                    let previous_phase = s.phase;
                    let next_phase = if clicked_trigger {
                        toggle_dropdown_phase(previous_phase, now)
                    } else {
                        begin_dropdown_close(previous_phase, now)
                    };

                    if clicked_trigger
                        && !matches!(previous_phase, DropdownPhase::Opening { .. })
                        && matches!(next_phase, DropdownPhase::Opening { .. })
                    {
                        s.open_generation = s.open_generation.wrapping_add(1);
                        s.scroll_bound_generation = 0;
                    }

                    s.set_phase(next_phase, now);
                    next_phase != previous_phase
                }) {
                    Ok(changed) => {
                        if changed {
                            cx.notify(parent_view_id);
                        }
                    }
                    Err(err) => {
                        cx.update_global(|overlay: &mut DropdownOverlayState, _cx| {
                            overlay.clear_if_matches(owner_window_id, &overlay_id);
                        });
                        tracing::debug!("dropdown overlay click skipped: {err:?}");
                    }
                }
            }
        }))
        .child(popup)
        .into_any_element()
}

pub(crate) fn dismiss_active(window: &Window, cx: &mut App) -> bool {
    let window_id = window.window_handle().window_id().as_u64();
    let Some((state, parent, id)) = cx
        .try_global::<DropdownOverlayState>()
        .and_then(|overlay| overlay.active_for_window(window_id))
        .filter(|active| active.phase.accepts_input())
        .map(|active| {
            (
                active.state.clone(),
                active.parent_view_id,
                active.id.clone(),
            )
        })
    else {
        return false;
    };
    let now = Instant::now();
    if state
        .update(cx, |state, _| {
            state.set_phase(begin_dropdown_close(state.phase, now), now);
        })
        .is_ok()
    {
        cx.notify(parent);
    } else {
        cx.update_global(|overlay: &mut DropdownOverlayState, _| {
            overlay.clear_if_matches(window_id, &id);
        });
    }
    true
}

pub fn has_interactive_overlay(window: &Window, state: &DropdownOverlayState) -> bool {
    let owner_window_id = window.window_handle().window_id().as_u64();
    let Some(active) = state.active_for_window(owner_window_id) else {
        return false;
    };

    active.phase.accepts_input()
}

/// Lightweight dropdown with:
/// - fixed-edge open/close animation (no "middle expansion")
/// - paint-only reveal clip over final menu geometry
/// - space-aware flip toward the side with more room
/// - hidden scrollbars
#[derive(IntoElement)]
pub struct Dropdown {
    id: ElementId,
    colors: ThemeColors,
    width: Pixels,
    trigger_height: Pixels,
    enabled: bool,
    label: SharedString,
    options: Vec<DropdownOption>,
    selected_index: usize,
    trigger_builder: DropdownTriggerBuilder,
    on_select: Rc<dyn Fn(usize, &mut Window, &mut App)>,
    rounded: Option<Pixels>,
    menu_width_limit: Option<Pixels>,
    trigger_fit: Option<(Pixels, Pixels)>,
    fill_width: bool,
    on_open: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
    align_end: bool,
    flat: bool,
    activate_on_press: bool,
}

impl Dropdown {
    pub fn new(
        id: impl Into<ElementId>,
        colors: &ThemeColors,
        width: Pixels,
        label: SharedString,
        options: Vec<DropdownOption>,
        selected_index: usize,
        enabled: bool,
        on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            colors: colors.clone(),
            width,
            trigger_height: px(TRIGGER_HEIGHT),
            enabled,
            label,
            options,
            selected_index,
            trigger_builder: Rc::new(default_dropdown_trigger),
            on_select: Rc::new(on_select),
            rounded: None,
            menu_width_limit: None,
            trigger_fit: None,
            fill_width: false,
            on_open: None,
            align_end: false,
            flat: false,
            activate_on_press: false,
        }
    }

    /// Build a dropdown with custom trigger content and the same retained motion contract.
    ///
    /// The builder must attach `motion.chevron(...)` to its arrow so completion settles the
    /// dropdown state once. The motion is a target declaration, not a per-frame progress sample.
    pub fn with_trigger(
        id: impl Into<ElementId>,
        colors: &ThemeColors,
        width: Pixels,
        trigger_height: Pixels,
        label: SharedString,
        options: Vec<DropdownOption>,
        selected_index: usize,
        enabled: bool,
        trigger_builder: impl Fn(
            &ThemeColors,
            Pixels,
            Pixels,
            bool,
            DropdownMotion,
            &SharedString,
        ) -> AnyElement
        + 'static,
        on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            colors: colors.clone(),
            width,
            trigger_height,
            enabled,
            label,
            options,
            selected_index,
            trigger_builder: Rc::new(trigger_builder),
            on_select: Rc::new(on_select),
            rounded: None,
            menu_width_limit: None,
            trigger_fit: None,
            fill_width: false,
            on_open: None,
            align_end: false,
            flat: false,
            activate_on_press: false,
        }
    }

    pub fn rounded(mut self, rounded: Pixels) -> Self {
        self.rounded = Some(rounded);
        self
    }

    pub fn with_height(mut self, trigger_height: Pixels) -> Self {
        self.trigger_height = trigger_height;
        self
    }

    pub(crate) fn flat_trigger(mut self) -> Self {
        self.flat = true;
        self
    }

    /// Open a contextual inspector menu on press; Enter/Space still use keyboard focus.
    pub(crate) fn activate_on_press(mut self) -> Self {
        self.activate_on_press = true;
        self
    }

    pub(crate) fn align_menu_end(mut self) -> Self {
        self.align_end = true;
        self
    }

    /// Fit the default trigger to its caption, treating the configured width as a cap.
    /// The popup remains sized from its options.
    pub(crate) fn fit_trigger_label(self) -> Self {
        self.fit_trigger_label_with_metrics(
            px(13.),
            px(DEFAULT_TRIGGER_LEFT
                + DEFAULT_TRIGGER_RIGHT
                + DEFAULT_TRIGGER_GAP
                + DEFAULT_TRIGGER_CHEVRON
                + 2.),
        )
    }

    /// Custom triggers supply their own label size and horizontal padding/icon footprint.
    pub(crate) fn fit_trigger_label_with_metrics(
        mut self,
        font_size: Pixels,
        chrome: Pixels,
    ) -> Self {
        self.trigger_fit = Some((font_size, chrome));
        self
    }

    /// Fill the allocated field width and anchor the menu to actual trigger bounds.
    pub fn fill_width(mut self) -> Self {
        self.fill_width = true;
        self
    }

    pub(crate) fn on_open(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_open = Some(Rc::new(handler));
        self
    }

    pub(crate) fn with_menu_width_limit(mut self, limit: Pixels) -> Self {
        self.menu_width_limit = Some(limit);
        self
    }
}

impl RenderOnce for Dropdown {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Dropdown {
            id,
            colors,
            width,
            trigger_height,
            enabled,
            label,
            options,
            selected_index,
            trigger_builder,
            on_select,
            rounded,
            menu_width_limit,
            trigger_fit,
            fill_width,
            on_open,
            align_end,
            flat,
            activate_on_press,
        } = self;

        tracing::trace!(
            target: "bmcbl::ui::render_trace",
            component = "dropdown-trigger",
            dropdown = ?id,
            "dropdown trigger render"
        );
        let selected_index = normalize_selected_index(selected_index, options.len());

        let state = window.use_keyed_state(id.clone(), cx, |_, cx| DropdownState {
            focus: cx.focus_handle().tab_stop(true),
            phase: DropdownPhase::Closed,
            animation_duration: Duration::from_secs_f32(OPEN_DURATION_SECS),
            trigger_bounds: None,
            menu_scroll_handle: UniformListScrollHandle::new(),
            open_generation: 0,
            scroll_bound_generation: 0,
            label_measurement: None,
            option_generation: None,
            keyboard_highlight: None,
            scheduled_phase: None,
        });

        let parent_view_id = window.current_view();
        let owner_window_id = window.window_handle().window_id().as_u64();
        let snapshot = state.read(cx);
        let focus = snapshot.focus.clone();
        let phase = snapshot.phase;
        let trigger_bounds = snapshot.trigger_bounds.clone();

        let now = window.animation_time();
        let reduced = crate::core::ui_prefs::reduced_motion();
        let phase = if reduced {
            match phase {
                DropdownPhase::Opening { .. } => DropdownPhase::Open,
                DropdownPhase::Closing { .. } => DropdownPhase::Closed,
                steady => steady,
            }
        } else {
            phase_after_deadline(phase, now)
        };
        if phase != state.read(cx).phase {
            state.update(cx, |s, _| s.set_phase(phase, now));
        }
        let motion = DropdownMotion {
            phase,
            duration: if reduced {
                Duration::ZERO
            } else {
                state.read(cx).animation_duration
            },
        };

        // Visual tracks run in the presentation lane. Wake the owner once to
        // retire the popup/input barrier, even if the rest of the window is idle.
        if matches!(
            phase,
            DropdownPhase::Opening { .. } | DropdownPhase::Closing { .. }
        ) && state.read(cx).scheduled_phase != Some(phase)
        {
            state.update(cx, |s, _| s.scheduled_phase = Some(phase));
            let weak = state.downgrade();
            let remaining = motion.duration;
            cx.spawn(async move |cx| {
                cx.background_executor().timer(remaining).await;
                let _ = cx.update(|cx| {
                    if weak
                        .upgrade()
                        .is_some_and(|state| state.read(cx).phase == phase)
                    {
                        cx.notify(parent_view_id);
                    }
                });
            })
            .detach();
        }

        let width = if let Some((font_size, chrome)) = trigger_fit {
            (measurement::measure_trigger_label(window, &label, font_size).ceil() + chrome)
                .min(width)
        } else {
            width
        };

        let trigger_content =
            (trigger_builder)(&colors, width, trigger_height, enabled, motion, &label);

        let toggle_pointer = Rc::new({
            let state = state.clone();
            let focus = focus.clone();
            let on_open = on_open.clone();
            move |window: &mut Window, cx: &mut App| {
                if !enabled {
                    return;
                }
                window.focus(&focus, cx);
                let now = Instant::now();
                let (changed, opened) = state.update(cx, |s, _| {
                    let previous_phase = s.phase;
                    let next_phase = toggle_dropdown_phase(previous_phase, now);
                    if next_phase == previous_phase {
                        return (false, false);
                    }
                    let opened = !matches!(previous_phase, DropdownPhase::Opening { .. })
                        && matches!(next_phase, DropdownPhase::Opening { .. });
                    if opened {
                        s.open_generation = s.open_generation.wrapping_add(1);
                        s.scroll_bound_generation = 0;
                        s.keyboard_highlight = None;
                    }
                    s.set_phase(next_phase, now);
                    (true, opened)
                });
                if changed {
                    cx.notify(parent_view_id);
                    if opened && let Some(on_open) = &on_open {
                        on_open(window, cx);
                    }
                }
            }
        });
        let toggle_on_press = toggle_pointer.clone();

        let trigger = div()
            .id(id.clone())
            .track_focus(&focus)
            .focus_visible(|s| s.border_color(colors.accent_text))
            .font_weight(FontWeight::NORMAL)
            .w(width)
            .when(fill_width, |element| element.w_full().min_w(px(0.)))
            .h(trigger_height)
            .rounded(rounded.unwrap_or(px(10.)))
            .relative()
            .text_color(if enabled {
                colors.text_primary
            } else {
                colors.text_muted
            })
            .bg(if flat {
                if motion.target() > 0. {
                    colors.surface_hover
                } else {
                    transparent_black()
                }
            } else {
                colors.surface
            })
            .border_1()
            .border_color(if flat {
                transparent_black()
            } else {
                colors.border
            })
            .when(!enabled, |this| this.opacity(0.65))
            .active(|s| s.opacity(0.88))
            .hover(|s| s.bg(colors.surface_hover))
            .child(trigger_content)
            .on_key_down({
                let state = state.clone();
                let option_count = options.len();
                let on_select = on_select.clone();
                move |event: &KeyDownEvent, window, cx| {
                    let key = event.keystroke.key.as_str();
                    if !enabled
                        || (option_count == 0 && on_open.is_none())
                        || event.keystroke.modifiers.modified()
                        || !matches!(key, "up" | "down" | "enter" | "space" | "escape")
                    {
                        return;
                    }
                    let now = Instant::now();
                    let active = matches!(
                        state.read(cx).phase,
                        DropdownPhase::Opening { .. } | DropdownPhase::Open
                    );
                    if (key == "escape" && !active)
                        || (active && option_count == 0 && matches!(key, "up" | "down"))
                    {
                        return;
                    }
                    let chosen = state.update(cx, |s, _| {
                        if !active {
                            s.open_generation = s.open_generation.wrapping_add(1);
                            s.scroll_bound_generation = 0;
                            s.keyboard_highlight = Some(if selected_index == usize::MAX {
                                0
                            } else {
                                selected_index
                            });
                            s.set_phase(toggle_dropdown_phase(s.phase, now), now);
                            return None;
                        }
                        if key == "escape" || key == "enter" || key == "space" {
                            let commit = if key == "escape" {
                                None
                            } else {
                                s.keyboard_highlight.or_else(|| {
                                    (selected_index < option_count).then_some(selected_index)
                                })
                            };
                            s.set_phase(begin_dropdown_close(s.phase, now), now);
                            return commit;
                        }
                        let previous = s.keyboard_highlight.unwrap_or_else(|| {
                            if selected_index == usize::MAX {
                                0
                            } else {
                                selected_index
                            }
                        });
                        let index = if key == "up" {
                            previous.saturating_sub(1)
                        } else {
                            previous.saturating_add(1).min(option_count - 1)
                        };
                        s.keyboard_highlight = Some(index);
                        s.scroll_bound_generation = s.open_generation;
                        s.menu_scroll_handle.scroll_to_item(
                            index,
                            if key == "up" {
                                ScrollStrategy::Top
                            } else {
                                ScrollStrategy::Bottom
                            },
                        );
                        None
                    });
                    cx.stop_propagation();
                    if !active && let Some(on_open) = &on_open {
                        on_open(window, cx);
                    }
                    if let Some(index) = chosen.filter(|&index| index < option_count) {
                        on_select(index, window, cx);
                    }
                    cx.notify(parent_view_id);
                }
            })
            .when(activate_on_press, |trigger| {
                trigger.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    toggle_on_press(window, cx)
                })
            })
            .when(!activate_on_press, |trigger| {
                trigger.on_click(move |event, window, cx| {
                    if event.standard_click() && !event.is_keyboard() {
                        toggle_pointer(window, cx);
                    }
                })
            })
            .child(
                canvas(
                    {
                        let state = state.clone();
                        let parent_view_id = parent_view_id;
                        move |bounds, _, cx| {
                            if state.read(cx).trigger_bounds == Some(bounds) {
                                return;
                            }
                            let should_notify = state.update(cx, |s, _| {
                                if s.trigger_bounds == Some(bounds) {
                                    return false;
                                }
                                s.trigger_bounds = Some(bounds);
                                s.phase.is_visible()
                            });

                            if should_notify {
                                cx.notify(parent_view_id);
                            }
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bottom(px(0.)),
            );

        if !phase.is_visible() {
            if cx.read_global(|overlay: &DropdownOverlayState, _| {
                overlay
                    .active_for_window(owner_window_id)
                    .is_some_and(|active| active.id == id)
            }) {
                cx.update_global(|overlay: &mut DropdownOverlayState, _| {
                    overlay.clear_if_matches(owner_window_id, &id);
                });
            }
            return trigger;
        }

        let scroll_id: SharedString = SharedString::from(format!("dropdown-scroll-{:?}", id));
        let (scroll_bound_generation, open_generation, menu_scroll_handle) = {
            let snapshot = state.read(cx);
            (
                snapshot.scroll_bound_generation,
                snapshot.open_generation,
                snapshot.menu_scroll_handle.clone(),
            )
        };

        if scroll_bound_generation != open_generation {
            state.update(cx, |s, _| {
                if s.scroll_bound_generation == s.open_generation {
                    return;
                }

                if let Some(index) = s
                    .keyboard_highlight
                    .or_else(|| (selected_index != usize::MAX).then_some(selected_index))
                {
                    s.menu_scroll_handle
                        .scroll_to_item(index, ScrollStrategy::Top);
                }
                s.scroll_bound_generation = s.open_generation;
            });
        }

        // Canvas prepaint bounds are already window-relative: Window::layout_bounds applies
        // the current element_offset before passing Bounds into Element::prepaint. Do not add
        // element_offset again here; doing so double-translates dropdowns rendered inside
        // deferred/modal subtrees and can move the popup outside the visible modal.
        let window_size = window.bounds().size;
        // The measurement and overlay share one immutable option snapshot.
        // Closed triggers allocate neither an Rc option owner nor a scroll id.
        let cached = state
            .read(cx)
            .label_measurement
            .as_ref()
            .and_then(|cache| cache.cached(window, &options));
        let (options, widest_label) = if let Some(cached) = cached {
            if state.read(cx).option_generation != Some(open_generation) {
                state.update(cx, |state, _| state.option_generation = Some(open_generation));
            }
            cached
        } else {
            let measurement = measurement::LabelMeasurement::measure(window, options);
            let snapshot = measurement.snapshot();
            state.update(cx, |state, _| {
                // A refresh can insert/remove rows while the menu is open.
                // Preserve the keyboard target by option identity, not by its old index.
                if state.option_generation == Some(open_generation)
                    && let Some(previous_index) = state.keyboard_highlight
                    && let Some(previous) = state.label_measurement.as_ref()
                        .and_then(|old| old.snapshot().0.get(previous_index).cloned())
                {
                    state.keyboard_highlight = snapshot.0.iter().position(|item| item == &previous);
                }
                state.option_generation = Some(open_generation);
                state.label_measurement = Some(measurement);
            });
            snapshot
        };
        let menu_anchor_width = if trigger_fit.is_some() { px(0.) } else if fill_width { trigger_bounds.as_ref().map(|b| b.size.width).unwrap_or(width) } else { width };
        let menu_width =
            desired_dropdown_menu_width(widest_label, menu_anchor_width, window_size.width);
        let menu_width = menu_width_limit.map_or(menu_width, |limit| {
            menu_width.min(limit.max(menu_anchor_width))
        });
        let has_details = options.iter().any(|option| option.detail.is_some());
        let (row_height, max_h) = if has_details {
            (px(MENU_DETAIL_ROW_HEIGHT), px(MENU_DETAIL_MAX_HEIGHT))
        } else {
            (px(MENU_ROW_HEIGHT), px(MENU_MAX_HEIGHT))
        };
        let desired_h = desired_dropdown_height(options.len() as f32, row_height);
        let capped_h = desired_h.min(max_h).min(window_size.height * 0.46);
        let available_space = trigger_bounds.clone().map(|bounds| {
            let safe_top = px(MENU_WINDOW_EDGE_PADDING);
            let safe_bottom = window_size.height - px(MENU_WINDOW_EDGE_PADDING);
            let above = (bounds.origin.y - safe_top - px(MENU_GAP)).max(px(0.0));
            let below =
                (safe_bottom - (bounds.origin.y + bounds.size.height) - px(MENU_GAP)).max(px(0.0));

            (above, below)
        });
        let open_up = available_space
            .map(|(above, below)| {
                let preferred_up = choose_dropdown_direction(above, below, capped_h);
                if preferred_up {
                    return true;
                }

                let minimum_preview =
                    desired_dropdown_height(MENU_MIN_PREVIEW_ROWS, row_height).min(capped_h);
                below < minimum_preview && above > below
            })
            .unwrap_or(false);
        let available_h = available_space
            .map(|(above, below)| if open_up { above } else { below })
            .unwrap_or(max_h);
        let menu_h = available_h.min(capped_h);
        let safe_left = px(MENU_WINDOW_EDGE_PADDING);
        let safe_right = window_size.width - px(MENU_WINDOW_EDGE_PADDING);
        let max_left = (safe_right - menu_width).max(safe_left);

        let final_top_left = trigger_bounds
            .as_ref()
            .map(|b| {
                let edge = if align_end {
                    b.right() - menu_width
                } else {
                    b.origin.x
                };
                let left = edge.clamp(safe_left, max_left);
                if open_up {
                    point(left, b.origin.y - px(MENU_GAP) - menu_h)
                } else {
                    point(left, b.origin.y + b.size.height + px(MENU_GAP))
                }
            })
            .unwrap_or(point(px(0.), px(0.)));

        let overlay_snapshot = DropdownOverlaySnapshot {
            revision: 0,
            id: id.clone(),
            parent_view_id,
            state: state.downgrade(),
            colors,
            width: menu_width,
            options: options.clone(),
            selected_index,
            keyboard_highlight: state.read(cx).keyboard_highlight,
            menu_scroll_handle,
            on_select: on_select.clone(),
            scroll_id,
            top_left: final_top_left,
            trigger_bounds,
            open_up,
            phase,
            animation_duration: motion.duration,
            menu_h,
            row_height,
            activate_on_press,
        };

        let should_update_overlay = cx.read_global(|overlay: &DropdownOverlayState, _cx| {
            match (
                phase.is_visible(),
                overlay.active_for_window(owner_window_id),
            ) {
                (false, Some(active)) => active.id == id,
                (false, None) => false,
                (true, Some(active)) if !phase.accepts_input() && active.id != id => false,
                (true, Some(active)) => {
                    active.id != overlay_snapshot.id
                        || active.colors != overlay_snapshot.colors
                        || active.phase != overlay_snapshot.phase
                        || active.activate_on_press != overlay_snapshot.activate_on_press
                        || active.top_left != overlay_snapshot.top_left
                        || active.open_up != overlay_snapshot.open_up
                        || active.menu_h != overlay_snapshot.menu_h
                        || active.width != overlay_snapshot.width
                        || active.selected_index != overlay_snapshot.selected_index
                        || active.keyboard_highlight != overlay_snapshot.keyboard_highlight
                        || (!Rc::ptr_eq(&active.options, &overlay_snapshot.options)
                            && active.options != overlay_snapshot.options)
                        || active.trigger_bounds != overlay_snapshot.trigger_bounds
                }
                (true, None) => true,
            }
        });

        if should_update_overlay {
            cx.update_global(|overlay: &mut DropdownOverlayState, _cx| {
                if phase.is_visible() {
                    overlay.set_active(owner_window_id, overlay_snapshot);
                } else {
                    overlay.clear_if_matches(owner_window_id, &id);
                }
            });
        }

        div()
            .id(SharedString::from(format!("dropdown-shell-{:?}", id)))
            .relative()
            .child(trigger)
    }
}

fn normalize_selected_index(selected_index: usize, option_count: usize) -> usize {
    if selected_index == usize::MAX {
        return usize::MAX;
    }

    selected_index.min(option_count.saturating_sub(1))
}

const DEFAULT_TRIGGER_LEFT: f32 = 10.;
const DEFAULT_TRIGGER_RIGHT: f32 = 9.;
const DEFAULT_TRIGGER_GAP: f32 = 8.;
const DEFAULT_TRIGGER_CHEVRON: f32 = 14.;

fn default_dropdown_trigger(
    colors: &ThemeColors,
    _width: Pixels,
    _trigger_height: Pixels,
    enabled: bool,
    motion: DropdownMotion,
    label: &SharedString,
) -> AnyElement {
    let chevron = svg()
        .path(lucide_gpui::icon!(chevron_down))
        .size(px(DEFAULT_TRIGGER_CHEVRON))
        .opacity(if enabled { 0.80 } else { 0.35 })
        .text_color(colors.text_secondary);
    let chevron = motion.chevron(chevron);

    div()
        .size_full()
        .pl(px(DEFAULT_TRIGGER_LEFT))
        .pr(px(DEFAULT_TRIGGER_RIGHT))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(DEFAULT_TRIGGER_GAP))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(13.))
                .text_color(if enabled {
                    colors.text_primary
                } else {
                    colors.text_muted
                })
                .overflow_hidden()
                .text_ellipsis()
                .child(label.clone()),
        )
        .child(chevron)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn dropdown_height_matches_virtual_row_pitch() {
        assert_eq!(desired_dropdown_height(0.0, px(MENU_ROW_HEIGHT)), px(10.0));
        assert_eq!(desired_dropdown_height(1.0, px(MENU_ROW_HEIGHT)), px(44.0));
        assert_eq!(desired_dropdown_height(3.0, px(MENU_ROW_HEIGHT)), px(112.0));
        assert_eq!(
            desired_dropdown_height(6.0, px(MENU_DETAIL_ROW_HEIGHT)),
            px(274.0)
        );
    }

    #[gpui::test]
    fn reversal_retains_the_remaining_cubic_curve_duration(cx: &mut TestAppContext) {
        let start = Instant::now();
        let reverse_at = start + Duration::from_millis(100);
        let opening = DropdownPhase::Opening { at: start };
        let opening_progress = phase_progress(opening, reverse_at);
        let mut state = DropdownState {
            focus: cx.update(|cx| cx.focus_handle()),
            phase: opening,
            animation_duration: Duration::from_secs_f32(OPEN_DURATION_SECS),
            trigger_bounds: None,
            menu_scroll_handle: UniformListScrollHandle::new(),
            open_generation: 1,
            scroll_bound_generation: 1,
            label_measurement: None,
            option_generation: None,
            keyboard_highlight: None,
            scheduled_phase: None,
        };
        state.set_phase(toggle_dropdown_phase(opening, reverse_at), reverse_at);
        let closing_motion = DropdownMotion { phase: state.phase, duration: state.animation_duration };
        assert!((closing_motion.source() - opening_progress).abs() < 0.0001);
        assert!(!state.phase.accepts_input());
        assert!(state.phase.is_visible());
        let reopen_at = reverse_at + state.animation_duration.mul_f32(0.25);
        let reopened = toggle_dropdown_phase(state.phase, reopen_at);
        let remaining = match reopened {
            DropdownPhase::Opening { at } => Duration::from_secs_f32(OPEN_DURATION_SECS)
                .saturating_sub(reopen_at.saturating_duration_since(at)),
            _ => panic!("closing dropdown did not reverse"),
        };
        assert!((DropdownMotion { phase: reopened, duration: remaining }.source()
            - phase_progress(state.phase, reopen_at)).abs() < 0.0001);
        assert!(reopened.accepts_input());
        assert!(state.animation_duration > Duration::ZERO);
        assert!(state.animation_duration < Duration::from_secs_f32(CLOSE_DURATION_SECS));
        let halfway = state.animation_duration.mul_f32(0.5);
        let legacy_sample = phase_progress(state.phase, reverse_at + halfway);
        let retained_sample = opening_progress * (1.0 - ease_out_cubic(0.5));
        assert!((legacy_sample - retained_sample).abs() < 0.0001);
        let duration = state.animation_duration;
        state.set_phase(state.phase, reverse_at + halfway);
        assert_eq!(
            state.animation_duration, duration,
            "unrelated renders must not retarget timing"
        );
    }
}
