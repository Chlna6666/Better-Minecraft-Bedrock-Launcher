//! Tray-anchored popup positioning in Windows physical desktop coordinates.
#![allow(unsafe_code)]
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect},
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, GetWindowThreadProcessId, HWND_TOPMOST,
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SetWindowLongPtrW, SetWindowPos, WS_EX_APPWINDOW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        },
    },
};

/// Position, working area and scale captured from the tray's monitor.
#[derive(Clone, Copy)]
pub struct Anchor {
    icon: Edges,
    work: Edges,
    monitor: Edges,
    dpi: u32,
}

#[derive(Clone, Copy)]
struct Edges {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl From<RECT> for Edges {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

impl Anchor {
    /// Captures a placement anchor from a native tray event's physical rectangle.
    #[must_use]
    pub fn from_rect(x: i32, y: i32, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let rect = RECT {
            left: x,
            top: y,
            right: x.checked_add(width)?,
            bottom: y.checked_add(height)?,
        };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut dpi = 96;
        let mut dpi_y = 96;
        // SAFETY: RECT and MONITORINFO are initialized and all outputs are writable.
        unsafe {
            let monitor = MonitorFromRect(&raw const rect, MONITOR_DEFAULTTONEAREST);
            if monitor.is_null() || GetMonitorInfoW(monitor, &raw mut info) == 0 {
                return None;
            }
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi, &raw mut dpi_y) < 0
                || dpi == 0
            {
                dpi = 96;
            }
        }
        Some(Self {
            icon: rect.into(),
            work: info.rcWork.into(),
            monitor: info.rcMonitor.into(),
            dpi,
        })
    }

    /// Positions a live, caller-owned Win32 popup before showing it.
    /// Width, height and gap are specified in logical 96-DPI pixels. The popup
    /// is kept within the monitor work area and is not activated by this call.
    ///
    /// # Errors
    /// Returns an error for an invalid native window or failed positioning.
    pub fn place(self, hwnd: isize, width: u32, height: u32, gap: u32) -> std::io::Result<()> {
        let hwnd = hwnd as HWND;
        let (x, y, width, height) = self.bounds(width, height, gap);
        // SAFETY: Win32 validates the supplied opaque HWND; no dereference occurs.
        let ok = unsafe {
            let owner = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
            let current = windows_sys::Win32::System::Threading::GetCurrentThreadId();
            if owner == 0 || owner != current {
                false
            } else {
                let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let style = (style | WS_EX_TOOLWINDOW as isize)
                    & !((WS_EX_APPWINDOW | WS_EX_NOACTIVATE) as isize);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    x,
                    y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_FRAMECHANGED,
                ) != 0
            }
        };
        if ok {
            Ok(())
        } else {
            Err(std::io::Error::other(
                "could not position tray popup on its owner thread",
            ))
        }
    }

    fn bounds(self, width: u32, height: u32, gap: u32) -> (i32, i32, i32, i32) {
        let scale = |value: u32| {
            i32::try_from((u64::from(value) * u64::from(self.dpi) + 48) / 96).unwrap_or(i32::MAX)
        };
        let w = scale(width).clamp(1, (self.work.right - self.work.left).max(1));
        let h = scale(height).clamp(1, (self.work.bottom - self.work.top).max(1));
        let gap = scale(gap.min(64));
        let cx = self.icon.left + (self.icon.right - self.icon.left) / 2;
        let cy = self.icon.top + (self.icon.bottom - self.icon.top) / 2;
        let room = self.work;
        let bottom = self.icon.bottom > room.bottom
            || (room.bottom < self.monitor.bottom && cy >= (room.top + room.bottom) / 2);
        let top = self.icon.top < room.top
            || (room.top > self.monitor.top && cy < (room.top + room.bottom) / 2);
        let right = self.icon.right > room.right
            || (room.right < self.monitor.right && cx >= (room.left + room.right) / 2);
        let left = self.icon.left < room.left
            || (room.left > self.monitor.left && cx < (room.left + room.right) / 2);
        let (x, y) = if bottom {
            (cx - w / 2, self.icon.top.min(room.bottom) - gap - h)
        } else if top {
            (cx - w / 2, self.icon.bottom.max(room.top) + gap)
        } else if right {
            (self.icon.left.min(room.right) - gap - w, cy - h / 2)
        } else if left {
            (self.icon.right.max(room.left) + gap, cy - h / 2)
        } else if cy - room.top >= h + gap {
            (cx - w / 2, self.icon.top - gap - h)
        } else {
            (cx - w / 2, self.icon.bottom + gap)
        };
        (
            x.clamp(room.left, (room.right - w).max(room.left)),
            y.clamp(room.top, (room.bottom - h).max(room.top)),
            w,
            h,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_on_a_scaled_secondary_monitor_without_crossing_the_taskbar() {
        let anchor = Anchor {
            icon: Edges {
                left: -132,
                top: 1030,
                right: -108,
                bottom: 1054,
            },
            work: Edges {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1020,
            },
            monitor: Edges {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            },
            dpi: 144,
        };
        let (x, y, width, height) = anchor.bounds(360, 132, 8);
        assert_eq!((width, height), (540, 198));
        assert!(x >= -1920 && x + width <= 0);
        assert_eq!(y + height, 1008);
    }

    #[test]
    fn opens_below_top_panel() {
        let anchor = Anchor {
            icon: Edges {
                left: 860,
                top: 3,
                right: 888,
                bottom: 30,
            },
            work: Edges {
                left: 0,
                top: 32,
                right: 1920,
                bottom: 1080,
            },
            monitor: Edges {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            dpi: 96,
        };
        assert_eq!(anchor.bounds(360, 132, 8), (694, 40, 360, 132));
    }
}
