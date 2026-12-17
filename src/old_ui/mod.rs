//! The pre-redesign GPUI frontend. Only the presentation and its ephemeral
//! state live here. Launch, accounts, configuration, plugins, map workspace,
//! game files and task services are shared with the current frontend.
pub mod animation;
pub mod components;
pub mod hooks;
pub mod main_window;
pub mod navigation;
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub mod onboarding;
pub mod overlays;
pub mod runtime;
pub mod state;
pub mod theme;
pub(crate) mod update_check;
pub mod views;
pub mod window;
