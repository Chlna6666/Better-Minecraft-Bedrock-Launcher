//! Desktop services independent of a particular GPUI revision.
pub mod instance;
pub mod notification;
pub mod tray;

/// Windows Explorer taskbar thumbnail and native thumbnail buttons.
#[cfg(windows)]
pub mod taskbar;
