mod actions;
mod bottom_panel;
mod block_catalog;
mod block_picker;
mod canvas;
mod canvas_controls;
mod editor;
#[cfg(debug_assertions)]
mod entity_debug_paint;
mod exact_selection_ops;
mod generator_height;
mod generator_panel;
mod generator_preview;
mod history_panel;
mod image_generator_panel;
mod import_actions;
mod import_panel;
mod import_preview;
mod import_workspace;
mod input;
mod interactions;
mod layout;
mod lifecycle;
mod load_risk_panel;
pub(crate) mod map_history;
mod map_image_panel;
mod mcstructure;
mod menu_overlay;
mod menus;
mod model;
mod overlays;
mod paint;
mod panels;
mod player_item_menu;
mod player_map_preview;
mod player_panel;
mod player_item_icons;
mod player_workspace;
mod players;
mod prelude;
mod render_support;

mod preview_3d;
mod preview_3d_obj;
mod preview_3d_source;
mod preview_detached;
mod preview_panel;
mod preview_panel_render;
mod professional_panel;
mod query_cache;
mod region_package;
mod right_panel;
mod selection;
mod slime_scan_dialog;
mod state;
mod status_bar;
mod studio;
#[cfg(test)]
mod r#tests;
mod tile_cache;
mod tile_occupancy;
mod viewport_tiles;
mod tile_render;
mod tile_render_composite;
mod tile_render_core;
mod tile_state;
mod tool_stripe;
mod top_bar;
mod transfer_phase;
mod view;
mod viewport;
pub(crate) mod world3d;

pub use actions::init;
pub use model::Init;
pub use studio::open;

pub(crate) fn has_open_editors(cx: &gpui::App) -> bool {
    studio::has_open_documents(cx) || world3d::has_live_editor()
}
