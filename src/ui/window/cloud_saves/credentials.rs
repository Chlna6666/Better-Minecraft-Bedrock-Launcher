//! Use a native, masked Windows prompt with optional credential storage.
//! No launcher account credentials, plaintext preferences or URL secrets.
use crate::core::minecraft::cloud_saves::{Credentials, Destination, Failure};
use gpui::Window;

#[cfg(windows)]
pub(super) fn owner(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(h) = HasWindowHandle::window_handle(window).ok()?.as_raw() else {
        return None;
    };
    Some(h.hwnd.get())
}
#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn owner(_: &Window) -> Option<isize> {
    None
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "Windows supplies the secure masked credential prompt"
)]
pub(super) fn prompt(
    parent: isize,
    destination: &Destination,
) -> Result<Option<(Credentials, bool)>, Failure> {
    use ::windows::{
        Win32::{
            Foundation::{ERROR_CANCELLED, ERROR_SUCCESS, HWND},
            Security::Credentials::*,
        },
        core::PCWSTR,
    };
    use secrecy::zeroize::Zeroizing;
    let (provider, endpoint) = match destination {
        Destination::WebDav(url) => ("WebDAV", url),
        Destination::S3(config) => ("S3 · Access Key ID / Secret Access Key", &config.endpoint),
        Destination::Folder(_) => return Err(Failure::Profile),
    };
    let origin = url::Url::parse(endpoint)
        .map_err(|_| Failure::Endpoint)?
        .origin()
        .ascii_serialization();
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let title = wide(&format!("BMCBL · {provider}"));
    let message = wide(&format!("{provider} · {origin}"));
    let target = wide(&format!("BMCBL/{provider}/{origin}"));
    let info = CREDUI_INFOW {
        cbSize: std::mem::size_of::<CREDUI_INFOW>() as u32,
        hwndParent: HWND(parent as *mut _),
        pszCaptionText: PCWSTR(title.as_ptr()),
        pszMessageText: PCWSTR(message.as_ptr()),
        ..Default::default()
    };
    let mut user = Zeroizing::new(vec![0u16; 514]);
    let mut pass = Zeroizing::new(vec![0u16; 257]);
    let mut remember = ::windows::core::BOOL(0);
    // SAFETY: all NUL-terminated strings and buffers remain live through the synchronous call.
    // The GPUI close guard retains the owner window while a connection is pending.
    let result = unsafe {
        CredUIPromptForCredentialsW(
            Some(&info),
            PCWSTR(target.as_ptr()),
            None,
            0,
            &mut user,
            &mut pass,
            Some(&mut remember),
            CREDUI_FLAGS_GENERIC_CREDENTIALS
                | CREDUI_FLAGS_SHOW_SAVE_CHECK_BOX
                | CREDUI_FLAGS_ALWAYS_SHOW_UI
                | CREDUI_FLAGS_DO_NOT_PERSIST,
        )
    };
    if result == ERROR_CANCELLED {
        return Ok(None);
    }
    if result != ERROR_SUCCESS {
        return Err(Failure::Authentication);
    }
    let text = |s: &[u16]| {
        String::from_utf16(&s[..s.iter().position(|v| *v == 0).unwrap_or(s.len())])
            .map_err(|_| Failure::Authentication)
    };
    Ok(Some((
        Credentials {
            username: text(&user)?,
            password: Zeroizing::new(text(&pass)?),
        },
        remember.as_bool(),
    )))
}

#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn prompt(_: isize, _: &Destination) -> Result<Option<(Credentials, bool)>, Failure> {
    Err(Failure::Authentication)
}

#[cfg(target_os = "linux")]
pub(super) fn owner(_: &Window) -> Option<isize> {
    Some(0)
}

#[cfg(target_os = "linux")]
pub(super) fn prompt(
    _: isize,
    destination: &Destination,
) -> Result<Option<(Credentials, bool)>, Failure> {
    use secrecy::zeroize::Zeroizing;
    let (endpoint, account, secret) = match destination {
        Destination::WebDav(url) => (url, "Username", "Password"),
        Destination::S3(config) => (&config.endpoint, "Access Key ID", "Secret Access Key"),
        Destination::Folder(_) => return Err(Failure::Profile),
    };
    let origin = url::Url::parse(endpoint)
        .map_err(|_| Failure::Endpoint)?
        .origin()
        .ascii_serialization();
    // Only the public origin and labels appear in argv. Secrets travel through a private pipe.
    let output = std::process::Command::new("/usr/bin/zenity")
        .args([
            "--forms",
            "--title=BMCBL",
            "--ok-label=Connect and save",
            "--separator=\u{1f}",
        ])
        .arg(format!("--text={origin}"))
        .arg(format!("--add-entry={account}"))
        .arg(format!("--add-password={secret}"))
        .output()
        .map_err(|_| Failure::Authentication)?;
    let bytes = Zeroizing::new(output.stdout);
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    if !output.status.success() {
        return Err(Failure::Authentication);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| Failure::Authentication)?;
    let (username, password) = text
        .trim_end_matches('\n')
        .split_once('\u{1f}')
        .ok_or(Failure::Authentication)?;
    Ok(Some((
        Credentials {
            username: username.into(),
            password: Zeroizing::new(password.into()),
        },
        true,
    )))
}
