//! Native notifications with explicit application identity.

/// Localized notification content.
#[derive(Clone, Copy, Debug)]
pub struct Message<'a> {
    /// Short heading.
    pub title: &'a str,
    /// Explanatory text.
    pub body: &'a str,
}

/// Application identity used by the desktop.
#[derive(Clone, Copy, Debug)]
pub struct Identity<'a> {
    /// Localized name.
    pub name: &'a str,
    /// Installed AUMID on Windows, desktop entry name on Linux (no suffix).
    /// macOS uses the current bundle identifier instead.
    pub app_id: &'a str,
}

/// Submits a native notification; call off of the GPUI event loop.
/// For portable Windows use the tray's notify method instead.
/// macOS requires an app bundle and notification permission.
///
/// # Errors
/// Returns dispatch or identity errors. Acceptance does not guarantee display.
pub fn show(identity: Identity<'_>, message: Message<'_>) -> anyhow::Result<()> {
    native_show(identity, message)
}

/// Prompts for macOS notification permission. Call after an explicit user action
/// and off the GPUI event loop.
///
/// # Errors
/// Returns bundle or platform errors. A denied permission returns false.
#[cfg(target_os = "macos")]
pub fn request_permission() -> anyhow::Result<bool> {
    Ok(mac_usernotifications::blocking::request_auth()?)
}

#[cfg(target_os = "macos")]
fn native_show(_: Identity<'_>, message: Message<'_>) -> anyhow::Result<()> {
    mac_usernotifications::Notification::new()
        .title(message.title)
        .message(message.body)
        .send_blocking()?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn native_show(identity: Identity<'_>, message: Message<'_>) -> anyhow::Result<()> {
    let mut native = notify_rust::Notification::new();
    native
        .appname(identity.name)
        .summary(message.title)
        .body(message.body);
    #[cfg(windows)]
    {
        anyhow::ensure!(
            !identity.app_id.is_empty(),
            "Windows toast requires a registered AUMID"
        );
        native.app_id(identity.app_id);
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if !identity.app_id.is_empty() {
        native.hint(notify_rust::Hint::DesktopEntry(identity.app_id.into()));
    }
    native.show()?;
    Ok(())
}
