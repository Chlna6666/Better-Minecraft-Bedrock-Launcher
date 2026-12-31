use crate::ClipboardItem;

use super::App;

impl App {
    /// Write data to the primary selection buffer.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub fn write_to_primary(&self, item: ClipboardItem) {
        self.platform.write_to_primary(item);
    }

    /// Write data to the platform clipboard.
    pub fn write_to_clipboard(&self, item: ClipboardItem) {
        self.platform.write_to_clipboard(item);
    }

    /// Writes to the platform clipboard, returning errors reported by the native backend.
    pub fn try_write_to_clipboard(&self, item: ClipboardItem) -> anyhow::Result<()> {
        self.platform.try_write_to_clipboard(item)
    }

    /// Read data from the primary selection buffer.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub fn read_from_primary(&self) -> Option<ClipboardItem> {
        self.platform.read_from_primary()
    }

    /// Read data from the platform clipboard.
    pub fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.platform.read_from_clipboard()
    }
}
