//! Native Explorer thumbnail controls without a dependency on GPUI.
#![allow(unsafe_code)]

use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    ptr,
    rc::Rc,
};
use tokio::sync::{mpsc, watch};
use windows::{
    Win32::{
        Foundation::HWND as ComWindow,
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        UI::{
            Shell::{
                ITaskbarList3, THB_FLAGS, THB_ICON, THB_TOOLTIP, THBF_DISABLED, THBF_ENABLED,
                THUMBBUTTON, TaskbarList,
            },
            WindowsAndMessaging::HICON as ComIcon,
        },
    },
    core::w,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{
        Dwm::{
            DWMWA_FORCE_ICONIC_REPRESENTATION, DWMWA_HAS_ICONIC_BITMAP, DwmInvalidateIconicBitmaps,
            DwmSetIconicLivePreviewBitmap, DwmSetIconicThumbnail, DwmSetWindowAttribute,
        },
        Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, COLOR_MENUTEXT, CreateBitmap, CreateDIBSection,
            DIB_RGB_COLORS, DeleteObject, GetSysColor, HBITMAP,
        },
    },
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            CreateIconIndirect, DestroyIcon, GetClientRect, HICON, ICONINFO,
            RegisterWindowMessageW, SPI_GETHIGHCONTRAST, SystemParametersInfoW, WM_COMMAND,
            WM_DWMSENDICONICLIVEPREVIEWBITMAP, WM_DWMSENDICONICTHUMBNAIL, WM_NCDESTROY,
            WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
        },
    },
};

const MAX_IMAGE_SIDE: u32 = 1024;
const THBN_CLICKED: usize = 0x1800;

/// Validated RGBA8 pixels for a button icon or customized preview.
pub struct Artwork {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Artwork {
    /// Returns a bounded image, or rejects incompatible pixel dimensions.
    ///
    /// # Errors
    /// Returns an error for invalid dimensions or buffer length.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (1..=MAX_IMAGE_SIDE).contains(&width) && (1..=MAX_IMAGE_SIDE).contains(&height),
            "invalid taskbar image size"
        );
        anyhow::ensure!(
            rgba.len() == (width * height * 4) as usize,
            "invalid taskbar RGBA buffer length"
        );
        Ok(Self {
            width,
            height,
            rgba,
        })
    }
}

/// One native button. IDs, order and count are fixed for a given attachment.
pub struct Button<'a> {
    /// Unique action identifier used in the receiver.
    pub id: u16,
    /// Short accessibility label and tooltip.
    pub tooltip: &'a str,
    /// Action can currently be invoked.
    pub enabled: bool,
    /// Small transparent RGBA8 glyph.
    pub icon: &'a Artwork,
}

/// Explorer shell colors, independent of the application's own theme.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Appearance {
    /// Light system surfaces.
    Light,
    /// Dark system surfaces.
    Dark,
    /// A Windows contrast theme is active; use its menu text color.
    HighContrast {
        /// RGB foreground chosen by the user.
        foreground: [u8; 3],
    },
}

/// Query availability through Taskbar::appearance_changes rather than polling.
fn read_appearance() -> Appearance {
    #[repr(C)]
    struct HighContrast {
        size: u32,
        flags: u32,
        scheme: *mut u16,
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            key: *mut c_void,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
    }

    let mut high_contrast = HighContrast {
        size: std::mem::size_of::<HighContrast>() as u32,
        flags: 0,
        scheme: ptr::null_mut(),
    };
    // SAFETY: SPI_GETHIGHCONTRAST takes an initialized HIGHCONTRASTW. Read only
    // the returned flags; the optional scheme buffer is not used.
    if unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            high_contrast.size,
            (&raw mut high_contrast).cast(),
            0,
        )
    } != 0
        && high_contrast.flags & 1 != 0
    {
        // SAFETY: COLOR_MENUTEXT is a valid system color index.
        let color = unsafe { GetSysColor(COLOR_MENUTEXT) }.to_le_bytes();
        return Appearance::HighContrast {
            foreground: [color[0], color[1], color[2]],
        };
    }

    const HKEY_CURRENT_USER: *mut c_void = (0x8000_0001_u32 as i32 as isize) as *mut c_void;
    const RRF_RT_REG_DWORD: u32 = 0x10;
    let mut light = 1_u32;
    let mut size = 4_u32;
    // SAFETY: read-only predefined current-user key; the fixed-size output is
    // filtered to REG_DWORD and the key/value names are NUL-terminated.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize").as_ptr(),
            w!("SystemUsesLightTheme").as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&raw mut light).cast(),
            &raw mut size,
        )
    };
    if code == 0 && light == 0 {
        Appearance::Dark
    } else {
        Appearance::Light
    }
}

/// Main-thread guard for controls owned by a live top-level Windows window.
pub struct Taskbar {
    state: Rc<State>,
}

struct State {
    hwnd: HWND,
    created_message: u32,
    attached: Cell<bool>,
    appearance: watch::Sender<Appearance>,
    last_thumbnail: Cell<Option<LPARAM>>,
    buttons_added: Cell<bool>,
    ic: RefCell<Option<ITaskbarList3>>,
    _apartment: Apartment,
    commands: mpsc::Sender<u16>,
    buttons: RefCell<Rc<[OwnedButton]>>,
    artwork: RefCell<Option<Artwork>>,
}

struct Apartment(bool);
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: the guard is dropped on the same thread that initialized COM.
            unsafe { CoUninitialize() };
        }
    }
}

struct OwnedButton {
    id: u16,
    tip: [u16; 260],
    enabled: bool,
    icon: Icon,
}

struct Icon(HICON);
impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: this is a private icon allocated by CreateIconIndirect.
        unsafe {
            DestroyIcon(self.0);
        }
    }
}

struct Bitmap(HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: this is an owned GDI bitmap, never selected into a DC.
        unsafe {
            DeleteObject(self.0);
        }
    }
}

fn fit(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let w = max_width.min(width);
    let h = max_height.min(height);
    if w * height <= h * width {
        (w, (w * height / width).max(1))
    } else {
        ((h * width / height).max(1), h)
    }
}

impl Artwork {
    fn bitmap(&self, width: u32, height: u32) -> Option<Bitmap> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).ok()?,
                biWidth: i32::try_from(width).ok()?,
                biHeight: -i32::try_from(height).ok()?,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = ptr::null_mut();
        // SAFETY: valid top-down 32-bit DIB descriptor and output address, no DC attachment.
        let raw = unsafe {
            CreateDIBSection(
                ptr::null_mut(),
                &raw const info,
                DIB_RGB_COLORS,
                &raw mut bits,
                ptr::null_mut(),
                0,
            )
        };
        if raw.is_null() {
            return None;
        }
        let bitmap = Bitmap(raw);
        if bits.is_null() {
            return None;
        }
        // SAFETY: a 32-bit DIB has no extra row padding; the owned bitmap guards these bytes.
        let out = unsafe {
            std::slice::from_raw_parts_mut(bits.cast::<u8>(), (width * height * 4) as usize)
        };
        for y in 0..height {
            for x in 0..width {
                let src =
                    ((y * self.height / height * self.width + x * self.width / width) * 4) as usize;
                let dst = ((y * width + x) * 4) as usize;
                let a = u16::from(self.rgba[src + 3]);
                for channel in 0..3 {
                    out[dst + channel] =
                        ((u16::from(self.rgba[src + 2 - channel]) * a + 127) / 255) as u8;
                }
                out[dst + 3] = self.rgba[src + 3];
            }
        }
        Some(bitmap)
    }

    fn icon(&self) -> anyhow::Result<Icon> {
        let (width, height) = fit(self.width, self.height, 64, 64);
        let color = self
            .bitmap(width, height)
            .ok_or_else(|| anyhow::anyhow!("cannot allocate taskbar button bitmap"))?;
        let zero = vec![0_u8; (width.div_ceil(16) * 2 * height) as usize];
        // SAFETY: initialized scan lines with WORD alignment, valid for CreateBitmap.
        let mask = unsafe { CreateBitmap(width as i32, height as i32, 1, 1, zero.as_ptr().cast()) };
        anyhow::ensure!(!mask.is_null(), "cannot allocate taskbar button mask");
        let mask = Bitmap(mask);
        let info = ICONINFO {
            fIcon: 1,
            hbmMask: mask.0,
            hbmColor: color.0,
            ..Default::default()
        };
        // SAFETY: the two input bitmaps are valid; CreateIconIndirect copies their pixels.
        let icon = unsafe { CreateIconIndirect(&raw const info) };
        anyhow::ensure!(!icon.is_null(), "cannot allocate taskbar icon");
        Ok(Icon(icon))
    }
}

fn tooltip(value: &str) -> [u16; 260] {
    let mut tip = [0; 260];
    let mut offset = 0;
    for ch in value.chars().filter(|ch| *ch != '\0') {
        let len = ch.len_utf16();
        if offset + len >= tip.len() {
            break;
        }
        ch.encode_utf16(&mut tip[offset..offset + len]);
        offset += len;
    }
    tip
}

impl Taskbar {
    /// Installs the native bridge; the receiver wakes the application on a button click.
    ///
    /// # Safety
    /// The non-null HWND must refer to a live top-level window of the calling process,
    /// created on this GUI thread. Only one taskbar bridge may manage a given HWND.
    ///
    /// # Errors
    /// Reports unsupported COM initialization or failure installing the native subclass.
    pub unsafe fn attach(hwnd: isize) -> anyhow::Result<(Self, mpsc::Receiver<u16>)> {
        anyhow::ensure!(hwnd != 0, "taskbar window is null");
        // SAFETY: called on the owning thread by the caller's contract.
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        // An already initialized MTA is compatible with the Shell's COM proxy.
        if result.0 != 0x8001_0106_u32 as i32 {
            result.ok()?;
        }
        let apartment = Apartment(result.is_ok());
        let (commands, events) = mpsc::channel(32);
        // SAFETY: registered message name is a static NUL-terminated string.
        let created_message =
            unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated").as_ptr()) };
        anyhow::ensure!(
            created_message != 0,
            "cannot register Explorer taskbar message"
        );
        let state = Rc::new(State {
            hwnd: hwnd as HWND,
            created_message,
            attached: Cell::new(false),
            appearance: watch::channel(read_appearance()).0,
            last_thumbnail: Cell::new(None),
            buttons_added: Cell::new(false),
            ic: RefCell::new(None),
            _apartment: apartment,
            commands,
            buttons: RefCell::new(Rc::from([])),
            artwork: RefCell::new(None),
        });
        let data = Rc::into_raw(state.clone()) as usize;
        // SAFETY: the subclass retains one strong Rc, reclaimed on drop or destruction;
        // the caller guarantees this is the live HWND on the owning GUI thread.
        if unsafe { SetWindowSubclass(state.hwnd, Some(subclass), data, data) } == 0 {
            // SAFETY: failed install did not take ownership.
            unsafe { drop(Rc::from_raw(data as *const State)) };
            anyhow::bail!("cannot attach taskbar subclass");
        }
        state.attached.set(true);
        Ok((Self { state }, events))
    }

    /// Returns the current Windows shell appearance.
    #[must_use]
    pub fn appearance(&self) -> Appearance {
        *self.state.appearance.borrow()
    }

    /// Subscribes to Shell theme and system color changes delivered to the HWND.
    #[must_use]
    pub fn appearance_changes(&self) -> watch::Receiver<Appearance> {
        self.state.appearance.subscribe()
    }

    /// Refreshes a previously displayed custom thumbnail without replacing the
    /// application window or changing its taskbar registration.
    pub fn refresh_preview(&self) {
        if self.state.attached.get() && self.state.artwork.borrow().is_some() {
            // SAFETY: the subclass records destruction before this path can run.
            unsafe { DwmInvalidateIconicBitmaps(self.state.hwnd) };
            if let Some(bounds) = self.state.last_thumbnail.get() {
                self.state.send_bitmap(WM_DWMSENDICONICTHUMBNAIL, bounds);
            }
        }
    }

    /// Sets or refreshes at most seven native thumbnail buttons. Once published,
    /// retain their IDs and order while changing glyphs, labels or enabled state.
    ///
    /// # Errors
    /// Returns an error for malformed buttons or failed icon creation.
    pub fn set_buttons(&self, buttons: &[Button<'_>]) -> anyhow::Result<()> {
        let prior = self.state.buttons.borrow().clone();
        anyhow::ensure!(
            (1..=7).contains(&buttons.len()),
            "Explorer supports one to seven buttons"
        );
        for (index, button) in buttons.iter().enumerate() {
            anyhow::ensure!(
                !buttons[..index].iter().any(|other| other.id == button.id),
                "duplicate taskbar button"
            );
        }
        anyhow::ensure!(
            prior.is_empty() || prior.iter().map(|b| b.id).eq(buttons.iter().map(|b| b.id)),
            "Explorer cannot change published button IDs"
        );
        let mut owned = Vec::with_capacity(buttons.len());
        for button in buttons {
            owned.push(OwnedButton {
                id: button.id,
                tip: tooltip(button.tooltip),
                enabled: button.enabled,
                icon: button.icon.icon()?,
            });
        }
        *self.state.buttons.borrow_mut() = owned.into();
        self.state.apply_buttons();
        Ok(())
    }

    /// Supplies artwork or restores the ordinary live window preview when absent.
    pub fn set_artwork(&self, artwork: Option<Artwork>) {
        let force = i32::from(artwork.is_some());
        let previous = self.state.artwork.borrow().is_some();
        *self.state.artwork.borrow_mut() = artwork;
        if self.state.attached.get() {
            // SAFETY: the subclass marks the HWND detached before it is destroyed.
            unsafe {
                if previous != (force != 0) {
                    for attr in [DWMWA_HAS_ICONIC_BITMAP, DWMWA_FORCE_ICONIC_REPRESENTATION] {
                        DwmSetWindowAttribute(
                            self.state.hwnd,
                            attr as u32,
                            (&raw const force).cast(),
                            4,
                        );
                    }
                }
                if force == 0 {
                    self.state.last_thumbnail.set(None);
                    DwmInvalidateIconicBitmaps(self.state.hwnd);
                }
            }
        }
        if force != 0 {
            self.refresh_preview();
        }
    }
}

impl State {
    fn apply_buttons(&self) {
        if !self.attached.get() {
            return;
        }
        let buttons = self.buttons.borrow().clone();
        if buttons.is_empty() {
            return;
        }
        let existing = self.ic.borrow().clone();
        let client: ITaskbarList3 = match existing {
            Some(value) => value,
            None => {
                // SAFETY: attach initialized COM on this thread.
                let native: windows::core::Result<ITaskbarList3> =
                    unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) };
                let Ok(client) = native else {
                    return;
                };
                // SAFETY: the newly-created interface remains alive for the call.
                if unsafe { client.HrInit() }.is_err() {
                    return;
                }
                *self.ic.borrow_mut() = Some(client.clone());
                client
            }
        };
        let values = buttons
            .iter()
            .map(|button| THUMBBUTTON {
                dwMask: THB_FLAGS | THB_ICON | THB_TOOLTIP,
                iId: u32::from(button.id),
                hIcon: ComIcon(button.icon.0),
                szTip: button.tip,
                dwFlags: if button.enabled {
                    THBF_ENABLED
                } else {
                    THBF_DISABLED
                },
                ..Default::default()
            })
            .collect::<Vec<_>>();
        // SAFETY: HWND and icons are alive, no RefCell is borrowed across COM.
        // Add the first set, update it afterwards; the opposite operation can
        // recover a stale registration across Explorer/taskbar recreation.
        let applied = unsafe {
            let hwnd = ComWindow(self.hwnd);
            if self.buttons_added.get() {
                client
                    .ThumbBarUpdateButtons(hwnd, &values)
                    .or_else(|_| client.ThumbBarAddButtons(hwnd, &values))
            } else {
                client
                    .ThumbBarAddButtons(hwnd, &values)
                    .or_else(|_| client.ThumbBarUpdateButtons(hwnd, &values))
            }
        };
        self.buttons_added.set(applied.is_ok());
    }

    fn send_bitmap(&self, message: u32, lparam: LPARAM) -> bool {
        let (max_w, max_h) = if message == WM_DWMSENDICONICTHUMBNAIL {
            (
                ((lparam as usize) >> 16) as u16 as u32,
                (lparam as usize) as u16 as u32,
            )
        } else {
            let mut bounds = RECT::default();
            // SAFETY: live window and initialized RECT with appropriate layout.
            if unsafe { GetClientRect(self.hwnd, &raw mut bounds) } == 0 {
                return false;
            }
            (bounds.right.max(0) as u32, bounds.bottom.max(0) as u32)
        };
        if max_w == 0 || max_h == 0 {
            return false;
        }
        let Some((bitmap, width, height)) = self.artwork.borrow().as_ref().and_then(|source| {
            let (width, height) = fit(source.width, source.height, max_w, max_h);
            source
                .bitmap(width, height)
                .map(|bitmap| (bitmap, width, height))
        }) else {
            return false;
        };
        let center = POINT {
            x: ((max_w - width) / 2) as i32,
            y: ((max_h - height) / 2) as i32,
        };
        // SAFETY: DWM consumes the owned bitmap synchronously. No application's code is
        // called and no UI update is required to answer an Explorer request.
        unsafe {
            if message == WM_DWMSENDICONICTHUMBNAIL {
                DwmSetIconicThumbnail(self.hwnd, bitmap.0, 0) >= 0
            } else {
                DwmSetIconicLivePreviewBitmap(self.hwnd, bitmap.0, &raw const center, 0) >= 0
            }
        }
    }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    // SAFETY: SetWindowSubclass was registered with an owned strong Rc. Keep a separate
    // reference alive across nested native callbacks (including WM_NCDESTROY).
    let state = unsafe {
        Rc::increment_strong_count(data as *const State);
        Rc::from_raw(data as *const State)
    };
    if msg == WM_NCDESTROY {
        if state.attached.replace(false) {
            // SAFETY: original HWND and same callback/id. The retained Rc is released once.
            unsafe {
                RemoveWindowSubclass(hwnd, Some(subclass), id);
                drop(Rc::from_raw(data as *const State));
            }
        }
    } else if msg == state.created_message {
        let old_client = state.ic.borrow_mut().take();
        drop(old_client);
        state.buttons_added.set(false);
        state.apply_buttons();
    } else if matches!(msg, WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE) {
        let appearance = read_appearance();
        state.appearance.send_if_modified(|previous| {
            if *previous == appearance {
                false
            } else {
                *previous = appearance;
                true
            }
        });
    } else if msg == WM_COMMAND && ((wp >> 16) & 0xffff) == THBN_CLICKED {
        let command = (wp & 0xffff) as u16;
        if state
            .buttons
            .borrow()
            .iter()
            .any(|button| button.id == command && button.enabled)
        {
            let _ = state.commands.try_send(command);
            return 0;
        }
    } else if matches!(
        msg,
        WM_DWMSENDICONICTHUMBNAIL | WM_DWMSENDICONICLIVEPREVIEWBITMAP
    ) {
        if msg == WM_DWMSENDICONICTHUMBNAIL && lp != 0 {
            state.last_thumbnail.set(Some(lp));
        }
        if state.send_bitmap(msg, lp) {
            return 0;
        }
    }
    // SAFETY: forward unhandled and lifecycle messages down the native subclass chain.
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

impl Drop for Taskbar {
    fn drop(&mut self) {
        if !self.state.attached.get() {
            return;
        }
        self.set_artwork(None);
        let data = Rc::as_ptr(&self.state) as usize;
        // SAFETY: same HWND, callback and id registered in attach on this GUI thread.
        if unsafe { RemoveWindowSubclass(self.state.hwnd, Some(subclass), data) } != 0 {
            self.state.attached.set(false);
            // SAFETY: successfully removed the callback, reclaims its single strong ref.
            unsafe {
                drop(Rc::from_raw(data as *const State));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_thumbnail_within_requested_dimensions() {
        assert_eq!(fit(512, 512, 180, 100), (100, 100));
        assert_eq!(fit(600, 300, 200, 200), (200, 100));
        assert_eq!(fit(60, 60, 80, 80), (60, 60));
    }

    #[test]
    fn rejects_bad_bitmap_and_terminates_tooltip() {
        assert!(Artwork::new(40, 40, vec![]).is_err());
        assert!(Artwork::new(2048, 10, vec![]).is_err());
        let tip = tooltip(&format!("{}🐈", "x".repeat(258)));
        assert_eq!(tip[258], 0);
        assert_eq!(tip[259], 0);
    }
}
