#[cfg(debug_assertions)]
use crate::ui::theme::parse_hex_color;
use crate::ui::window::debug::state::DebugState;
#[cfg(debug_assertions)]
use crate::ui::window::debug::state::{DebugInspectorSnapshot, InspectorGeometry};
#[cfg(debug_assertions)]
use gpui::diagnostics::inspector::InspectorElementId;
use gpui::*;

#[cfg(debug_assertions)]
fn format_rgba_hex(color: Hsla) -> SharedString {
    let rgba: Rgba = color.into();
    let r = (rgba.r * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = (rgba.g * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = (rgba.b * 255.0).round().clamp(0.0, 255.0) as u8;
    SharedString::from(format!("#{r:02x}{g:02x}{b:02x}"))
}

#[cfg(debug_assertions)]
fn format_background(background: Background) -> SharedString {
    SharedString::from(format!("{background:?}"))
}

#[cfg(debug_assertions)]
fn snapshot_identity(
    active_id: Option<&InspectorElementId>,
    picking: bool,
) -> DebugInspectorSnapshot {
    let mut snapshot = DebugInspectorSnapshot {
        enabled: true,
        picking,
        selected_id: active_id.cloned(),
        ..Default::default()
    };
    if let Some(id) = active_id {
        snapshot.selected_label =
            format!("instance={} global={}", id.instance_id, id.path.global_id).into();
        snapshot.source_location = format!(
            "{}:{}",
            id.path.source_location.file(),
            id.path.source_location.line()
        )
        .into();
    }
    snapshot
}

#[cfg(debug_assertions)]
fn capture_div(snapshot: &mut DebugInspectorSnapshot, state: &gpui::DivInspection) {
    snapshot.geometry = Some(InspectorGeometry {
        x: f32::from(state.bounds.origin.x),
        y: f32::from(state.bounds.origin.y),
        width: f32::from(state.bounds.size.width),
        height: f32::from(state.bounds.size.height),
        content_width: f32::from(state.content_size.width),
        content_height: f32::from(state.content_size.height),
    });
    if let Some(fill) = state.base_style.background.as_ref()
        && let Some(background) = fill.color()
    {
        snapshot.background_hex = format_background(background);
    }
    if let Some(border) = state.base_style.border_color {
        snapshot.border_hex = format_rgba_hex(border);
    }
    snapshot.opacity = Some(state.base_style.opacity.unwrap_or(1.0));
}

#[cfg(debug_assertions)]
fn publish_inspector(cx: &mut App, snapshot: DebugInspectorSnapshot) {
    if cx.read_global(|state: &DebugState, _| state.inspector == snapshot) {
        return;
    }
    cx.update_global(|state: &mut DebugState, _| {
        state.sync_inspector(snapshot);
    });
}

pub fn configure_devtools(cx: &mut App) {
    #[cfg(not(debug_assertions))]
    let _ = cx;
    #[cfg(debug_assertions)]
    {
        use std::{cell::RefCell, rc::Rc};
        // The registered renderer receives the actual selected Div state during the Inspector's
        // prepaint pass. Accessing Window::with_inspector_state at that point would fail because
        // GPUI temporarily takes the inspector out of its window.
        let captured = Rc::new(RefCell::new(None::<DebugInspectorSnapshot>));
        let target = captured.clone();
        cx.register_inspector_element::<gpui::DivInspection, _, _>(move |_, _| {
            let target = target.clone();
            move |id, state, _, _| {
                let mut snapshot = snapshot_identity(Some(&id), false);
                capture_div(&mut snapshot, state);
                *target.borrow_mut() = Some(snapshot);
                Empty
            }
        });
        cx.set_inspector_renderer(Box::new(move |inspector, window, cx| {
            let is_main = cx.has_global::<DebugState>()
                && cx.read_global(|state: &DebugState, _| {
                    state.main_window_id == Some(window.window_handle().window_id().as_u64())
                });
            if is_main {
                captured.borrow_mut().take();
                let picking = inspector.is_picking();
                let _ = inspector.render_inspector_states(window, cx);
                let mut snapshot = captured
                    .borrow_mut()
                    .take()
                    .unwrap_or_else(|| snapshot_identity(inspector.active_element_id(), picking));
                snapshot.picking = picking;
                if cx.read_global(|state: &DebugState, _| state.inspector != snapshot) {
                    let window_id = window.window_handle().window_id().as_u64();
                    cx.defer(move |cx| {
                        // Do not publish a queued snapshot after closing the inspector or
                        // replacing its owning main window.
                        if cx.has_global::<DebugState>()
                            && cx.read_global(|s: &DebugState, _| {
                                s.main_window_id == Some(window_id) && s.inspector.enabled
                            })
                        {
                            publish_inspector(cx, snapshot);
                        }
                    });
                }
            }
            Empty.into_any_element()
        }));
    }
}
pub fn find_window_by_id(target_id: Option<u64>, cx: &App) -> Option<AnyWindowHandle> {
    let target_id = target_id?;
    cx.windows()
        .into_iter()
        .find(|window| window.window_id().as_u64() == target_id)
}

pub fn is_open(cx: &App) -> bool {
    find_window_by_id(
        cx.read_global(|debug: &DebugState, _cx| debug.debug_window_id),
        cx,
    )
    .is_some()
}

pub fn toggle_main_window_inspector(cx: &mut App) {
    #[cfg(not(debug_assertions))]
    let _ = cx;
    #[cfg(debug_assertions)]
    {
        let (id, enabled) =
            cx.read_global(|state: &DebugState, _| (state.main_window_id, state.inspector.enabled));
        if let Some(window) = find_window_by_id(id, cx) {
            let _ = window.update(cx, |_, window, cx| window.toggle_inspector(cx));
            publish_inspector(
                cx,
                DebugInspectorSnapshot {
                    enabled: !enabled,
                    picking: !enabled,
                    ..Default::default()
                },
            );
        }
    }
}

pub fn begin_main_window_pick(cx: &mut App) {
    #[cfg(not(debug_assertions))]
    let _ = cx;
    #[cfg(debug_assertions)]
    {
        let (id, enabled) =
            cx.read_global(|state: &DebugState, _| (state.main_window_id, state.inspector.enabled));
        if let Some(window) = find_window_by_id(id, cx) {
            let _ = window.update(cx, |_, window, cx| {
                if !window.is_inspector_picking(cx) {
                    if enabled {
                        window.toggle_inspector(cx);
                    }
                    window.toggle_inspector(cx);
                }
            });
            publish_inspector(
                cx,
                DebugInspectorSnapshot {
                    enabled: true,
                    picking: true,
                    ..Default::default()
                },
            );
        }
    }
}
#[cfg(debug_assertions)]
fn edit_selected_div(cx: &mut App, update: impl FnOnce(&mut Option<gpui::DivInspection>)) -> bool {
    let (main_window_id, selected_id) = cx.read_global(|debug: &DebugState, _| {
        (
            debug.main_window_id,
            (!debug.inspector.picking)
                .then(|| debug.inspector.selected_id.clone())
                .flatten(),
        )
    });
    let Some(selected_id) = selected_id else {
        return false;
    };
    let Some(main_window) = find_window_by_id(main_window_id, cx) else {
        return false;
    };
    main_window
        .update(cx, |_, window, cx| {
            window
                .with_inspector_state(
                    Some(&selected_id),
                    cx,
                    |state: &mut Option<gpui::DivInspection>, window| {
                        if state.is_none() {
                            return false;
                        }
                        update(state);
                        window.refresh();
                        true
                    },
                )
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

#[cfg(debug_assertions)]
fn with_selected_div_state(cx: &mut App, update: impl FnOnce(&mut gpui::DivInspection)) {
    if edit_selected_div(cx, |state| {
        if let Some(state) = state.as_mut() {
            update(state)
        }
    }) {
        cx.refresh_windows();
    }
}

pub fn set_selected_element_opacity(cx: &mut App, opacity: f32) {
    #[cfg(not(debug_assertions))]
    let _ = (cx, opacity);
    tracing::debug!("debug devtools action: set_selected_element_opacity opacity={opacity:.2}");
    #[cfg(debug_assertions)]
    with_selected_div_state(cx, move |state| {
        state.base_style.opacity = Some(opacity.clamp(0.0, 1.0));
    });
}

pub fn set_selected_element_background(cx: &mut App, hex: &str) {
    #[cfg(not(debug_assertions))]
    let _ = (cx, hex);
    tracing::debug!("debug devtools action: set_selected_element_background hex={hex}");
    #[cfg(debug_assertions)]
    if let Some(color) = parse_hex_color(hex) {
        with_selected_div_state(cx, move |state| {
            state.base_style.background = Some(color.into());
        });
    }
}

pub fn clear_selected_element_background(cx: &mut App) {
    #[cfg(not(debug_assertions))]
    let _ = (cx);
    tracing::debug!("debug devtools action: clear_selected_element_background");
    #[cfg(debug_assertions)]
    with_selected_div_state(cx, move |state| {
        state.base_style.background = None;
    });
}

pub fn reset_selected_element_styles(cx: &mut App) -> bool {
    // Dropping the inspector override lets GPUI recapture the original style on the next
    // layout pass. Setting background=None and opacity=1 is not a restoration.
    #[cfg(debug_assertions)]
    {
        let reset = edit_selected_div(cx, |state| *state = None);
        if reset {
            cx.refresh_windows();
        }
        reset
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = cx;
        false
    }
}
