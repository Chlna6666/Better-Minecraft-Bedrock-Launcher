//! Android single-window platform for GPUI. The Android application owns the Looper and Surface.
#![cfg(target_os = "android")]

use raw_window_handle::{
    AndroidNdkWindowHandle, DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle,
    WindowHandle,
};
use std::{
    cell::RefCell,
    ffi::c_void,
    ptr::NonNull,
    rc::{Rc, Weak},
};

mod platform;
pub use platform::{AndroidPlatform, AndroidWindow, Looper};

thread_local! {
    static PLATFORM: RefCell<Weak<AndroidPlatform>> = const { RefCell::new(Weak::new()) };
}

/// Binds the current Activity's platform weakly to this UI thread.
///
/// The Activity must retain the platform until it is destroyed.
pub fn install_platform(platform: &Rc<AndroidPlatform>) {
    PLATFORM.with(|cell| cell.replace(Rc::downgrade(platform)));
}

/// Returns the platform installed by this thread's Activity host.
pub fn current_platform() -> Option<Rc<AndroidPlatform>> {
    PLATFORM.with(|cell| cell.borrow().upgrade())
}

#[link(name = "android")]
unsafe extern "C" {
    fn ANativeWindow_release(window: *mut c_void);
}

/// Retains one reference to the native surface from Android's window API.
pub struct NativeWindow(NonNull<c_void>);
impl NativeWindow {
    /// Takes ownership of one existing native reference.
    ///
    /// # Safety
    /// The pointer must be a live ANativeWindow with a reference transferred to this object.
    pub unsafe fn from_owned(pointer: NonNull<c_void>) -> Self {
        Self(pointer)
    }
}
impl HasWindowHandle for NativeWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: self owns the ANativeWindow for the lifetime of the returned borrow.
        Ok(unsafe { WindowHandle::borrow_raw(AndroidNdkWindowHandle::new(self.0).into()) })
    }
}
impl HasDisplayHandle for NativeWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::android())
    }
}
impl Drop for NativeWindow {
    fn drop(&mut self) {
        // SAFETY: self exclusively owns one reference to the live ANativeWindow.
        unsafe { ANativeWindow_release(self.0.as_ptr()) }
    }
}
