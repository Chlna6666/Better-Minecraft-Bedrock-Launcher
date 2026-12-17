//! Keep the shell's initial fade from stacking with the launcher entrance.
use gpui::{App, Timer, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::HWND,
    Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute},
};

pub(super) fn prepare(window: &Window, cx: &mut App) {
    if !set_shell_transition(window, true) {
        return;
    }
    let handle = window.any_window_handle();
    cx.spawn(async move |cx| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            Timer::after(Duration::from_millis(50)).await;
            match handle.update(cx, |_, window, _| {
                if (window.is_window_visible() && window.is_content_ready())
                    || Instant::now() >= deadline
                {
                    // All later minimize, maximize and restore operations use
                    // the user's OS transition setting, as before.
                    let _ = set_shell_transition(window, false);
                    true
                } else {
                    false
                }
            }) {
                Ok(false) => {}
                Ok(true) | Err(_) => break,
            }
        }
    })
    .detach();
}

fn set_shell_transition(window: &Window, disable: bool) -> bool {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return false;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut std::ffi::c_void);
    let flag = i32::from(disable); // Win32 BOOL
    // SAFETY: GPUI owns this live HWND; DWM consumes a stack BOOL synchronously.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&raw const flag).cast(),
            std::mem::size_of::<i32>() as u32,
        )
        .is_ok()
    }
}
