//! Explorer notifications for an unpackaged application.
use super::super::notification::Message;
use windows_sys::{
    Win32::{
        Foundation::HWND,
        UI::Shell::{
            NIF_GUID, NIF_INFO, NIIF_INFO, NIIF_RESPECT_QUIET_TIME, NIM_MODIFY, NOTIFYICONDATAW,
            Shell_NotifyIconW,
        },
    },
    core::GUID,
};

pub(super) fn notify(hwnd: HWND, guid: Option<u128>, message: Message<'_>) -> anyhow::Result<()> {
    let guid = guid.ok_or_else(|| anyhow::anyhow!("tray has no configured GUID"))?;
    let mut data = NOTIFYICONDATAW {
        cbSize: u32::try_from(std::mem::size_of::<NOTIFYICONDATAW>())?,
        hWnd: hwnd,
        uFlags: NIF_GUID | NIF_INFO,
        guidItem: GUID::from_u128(guid),
        dwInfoFlags: NIIF_INFO | NIIF_RESPECT_QUIET_TIME,
        ..Default::default()
    };
    let (title, body) = if message.body.is_empty() {
        ("", message.title)
    } else {
        (message.title, message.body)
    };
    write_utf16(title, &mut data.szInfoTitle);
    write_utf16(body, &mut data.szInfo);
    // SAFETY: data is fully initialized for this synchronous Win32 call.
    #[allow(unsafe_code)]
    let accepted = unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const data) };
    anyhow::ensure!(accepted != 0, "Explorer rejected the notification");
    Ok(())
}

fn write_utf16(text: &str, target: &mut [u16]) {
    let mut written = 0;
    for character in text.chars().filter(|ch| *ch != '\0') {
        let mut encoded = [0; 2];
        let units = character.encode_utf16(&mut encoded);
        let end = written + units.len();
        if end >= target.len() {
            break;
        }
        target[written..end].copy_from_slice(units);
        written = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_strings_are_terminated_without_splitting_surrogates() {
        let mut buffer = [0; 4];
        write_utf16("A\0🐈B", &mut buffer);
        assert_eq!(String::from_utf16(&buffer[..3]).unwrap(), "A🐈");
        assert_eq!(buffer[3], 0);
        let mut awkward = [0; 3];
        write_utf16("A🐈", &mut awkward);
        assert_eq!(awkward, [65, 0, 0]);
    }
}
