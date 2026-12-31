#![expect(
    unsafe_code,
    reason = "Windows clipboard integration owns raw OLE and global-memory handles"
)]

use std::{sync::LazyLock, thread, time::Duration};

use anyhow::{Context as _, Result, anyhow};
use collections::{FxHashMap, FxHashSet};
use itertools::Itertools;
use windows::Win32::{
    Foundation::{HANDLE, HGLOBAL},
    System::{
        DataExchange::{
            CloseClipboard, CountClipboardFormats, EmptyClipboard, EnumClipboardFormats,
            GetClipboardData, GetClipboardFormatNameW, IsClipboardFormatAvailable, OpenClipboard,
            RegisterClipboardFormatW, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT},
    },
    UI::{
        Input::KeyboardAndMouse::GetActiveWindow,
        Shell::{DragQueryFileW, HDROP},
    },
};
use windows_core::{Free as _, PCWSTR};

use gpui::{ClipboardEntry, ClipboardImage, ClipboardItem, ClipboardString, ImageFormat};

// https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-dragqueryfilew
const DRAGDROP_GET_FILES_COUNT: u32 = 0xFFFFFFFF;
const CLIPBOARD_OPEN_ATTEMPTS: usize = 6;

// Clipboard formats
static CLIPBOARD_HASH_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("GPUI internal text hash")));
static CLIPBOARD_METADATA_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("GPUI internal metadata")));
static CLIPBOARD_SVG_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("image/svg+xml")));
static CLIPBOARD_GIF_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("GIF")));
static CLIPBOARD_PNG_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("PNG")));
static CLIPBOARD_JPG_FORMAT: LazyLock<u32> =
    LazyLock::new(|| register_clipboard_format(windows::core::w!("JFIF")));

// Helper maps and sets
static FORMATS_MAP: LazyLock<FxHashMap<u32, ClipboardFormatType>> = LazyLock::new(|| {
    let mut formats_map = FxHashMap::default();
    formats_map.insert(CF_UNICODETEXT.0 as u32, ClipboardFormatType::Text);
    formats_map.insert(*CLIPBOARD_PNG_FORMAT, ClipboardFormatType::ClipboardImage);
    formats_map.insert(*CLIPBOARD_GIF_FORMAT, ClipboardFormatType::ClipboardImage);
    formats_map.insert(*CLIPBOARD_JPG_FORMAT, ClipboardFormatType::ClipboardImage);
    formats_map.insert(*CLIPBOARD_SVG_FORMAT, ClipboardFormatType::ClipboardImage);
    formats_map.insert(CF_HDROP.0 as u32, ClipboardFormatType::Files);
    formats_map
});
static FORMATS_SET: LazyLock<FxHashSet<u32>> = LazyLock::new(|| {
    let mut formats_map = FxHashSet::default();
    formats_map.insert(CF_UNICODETEXT.0 as u32);
    formats_map.insert(*CLIPBOARD_PNG_FORMAT);
    formats_map.insert(*CLIPBOARD_GIF_FORMAT);
    formats_map.insert(*CLIPBOARD_JPG_FORMAT);
    formats_map.insert(*CLIPBOARD_SVG_FORMAT);
    formats_map.insert(CF_HDROP.0 as u32);
    formats_map
});
static IMAGE_FORMATS_MAP: LazyLock<FxHashMap<u32, ImageFormat>> = LazyLock::new(|| {
    let mut formats_map = FxHashMap::default();
    formats_map.insert(*CLIPBOARD_PNG_FORMAT, ImageFormat::Png);
    formats_map.insert(*CLIPBOARD_GIF_FORMAT, ImageFormat::Gif);
    formats_map.insert(*CLIPBOARD_JPG_FORMAT, ImageFormat::Jpeg);
    formats_map.insert(*CLIPBOARD_SVG_FORMAT, ImageFormat::Svg);
    formats_map
});

#[derive(Debug, Clone, Copy)]
enum ClipboardFormatType {
    Text,
    ClipboardImage,
    Files,
}

pub(crate) fn write_to_clipboard(item: ClipboardItem) -> Result<()> {
    with_clipboard(|| write_clipboard_item(item))?
}

pub(crate) fn read_from_clipboard() -> Option<ClipboardItem> {
    match with_clipboard(|| {
        with_best_match_format(|item_format| match format_to_type(item_format) {
            ClipboardFormatType::Text => read_string_from_clipboard(),
            ClipboardFormatType::ClipboardImage => read_image_from_clipboard(item_format),
            ClipboardFormatType::Files => read_files_from_clipboard(),
        })
    }) {
        Ok(item) => item,
        Err(error) => {
            log::error!("Failed to read clipboard: {error:#}");
            None
        }
    }
}

pub(crate) fn with_file_names<F>(hdrop: HDROP, mut f: F)
where
    F: FnMut(String),
{
    let file_count = unsafe { DragQueryFileW(hdrop, DRAGDROP_GET_FILES_COUNT, None) };
    for file_index in 0..file_count {
        let filename_length = unsafe { DragQueryFileW(hdrop, file_index, None) } as usize;
        let mut buffer = vec![0u16; filename_length + 1];
        let ret = unsafe { DragQueryFileW(hdrop, file_index, Some(buffer.as_mut_slice())) };
        if ret == 0 {
            log::error!("unable to read file name of dragged file");
            continue;
        }
        match String::from_utf16(&buffer[0..filename_length]) {
            Ok(file_name) => f(file_name),
            Err(e) => {
                log::error!("dragged file name is not UTF-16: {}", e)
            }
        }
    }
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Result<Self> {
        let active_window = unsafe { GetActiveWindow() };
        let owner = (!active_window.0.is_null()).then_some(active_window);
        let mut last_error = None;

        for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
            match unsafe { OpenClipboard(owner) } {
                Ok(()) => return Ok(Self),
                Err(error) => last_error = Some(error),
            }
            if attempt + 1 < CLIPBOARD_OPEN_ATTEMPTS {
                thread::sleep(Duration::from_millis(1 << attempt));
            }
        }

        Err(last_error
            .context("OpenClipboard failed without a Windows error")?
            .into())
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        if let Err(error) = unsafe { CloseClipboard() } {
            log::error!("Failed to close clipboard: {error}");
        }
    }
}

fn with_clipboard<F, T>(f: F) -> Result<T>
where
    F: FnOnce() -> T,
{
    let _guard = ClipboardGuard::open()?;
    Ok(f())
}

fn register_clipboard_format(format: PCWSTR) -> u32 {
    let ret = unsafe { RegisterClipboardFormatW(format) };
    if ret == 0 {
        panic!(
            "Error when registering clipboard format: {}",
            std::io::Error::last_os_error()
        );
    }
    ret
}

#[inline]
fn format_to_type(item_format: u32) -> &'static ClipboardFormatType {
    FORMATS_MAP.get(&item_format).unwrap()
}

// The first entry is the primary representation. A prepared bitmap can include
// a BMP alternative for Windows applications that only request CF_DIB.
fn write_clipboard_item(item: ClipboardItem) -> Result<()> {
    let dib = match item.entries() {
        [ClipboardEntry::Image(_), ClipboardEntry::Image(bmp), ..]
            if bmp.format == ImageFormat::Bmp => Some(packed_dib(bmp.bytes())?),
        _ => None,
    };
    unsafe {
        EmptyClipboard()?;
    }
    match item.entries().first() {
        Some(entry) => match entry {
            ClipboardEntry::String(string) => {
                write_string_to_clipboard(string)?;
            }
            ClipboardEntry::Image(image) => {
                write_image_to_clipboard(image)?;
                if let Some(dib) = dib {
                    set_data_to_clipboard(dib, CF_DIB.0 as u32)?;
                }
            }
        },
        None => {
            // Writing an empty list of entries just clears the clipboard.
        }
    }
    Ok(())
}

fn packed_dib(bmp: &[u8]) -> Result<&[u8]> {
    // An uncompressed Windows BMP has a 14-byte BITMAPFILEHEADER that is
    // not part of a packed DIB; the DIB header, color table and pixels remain.
    anyhow::ensure!(bmp.len() >= 54 && bmp.starts_with(b"BM"), "Invalid clipboard bitmap");
    let offset = u32::from_le_bytes(bmp[10..14].try_into()?) as usize;
    anyhow::ensure!((54..bmp.len()).contains(&offset), "Invalid clipboard bitmap offset");
    Ok(&bmp[14..])
}

fn write_string_to_clipboard(item: &ClipboardString) -> Result<()> {
    let encode_wide = item.text().encode_utf16().chain(Some(0)).collect_vec();
    set_data_to_clipboard(utf16_as_bytes(&encode_wide), CF_UNICODETEXT.0 as u32)?;

    if let Some(metadata) = item.metadata() {
        let hash_bytes = ClipboardString::text_hash(item.text()).to_ne_bytes();
        set_data_to_clipboard(&hash_bytes, *CLIPBOARD_HASH_FORMAT)?;

        let metadata_wide = metadata.encode_utf16().chain(Some(0)).collect_vec();
        set_data_to_clipboard(utf16_as_bytes(&metadata_wide), *CLIPBOARD_METADATA_FORMAT)?;
    }
    Ok(())
}

fn utf16_as_bytes(data: &[u16]) -> &[u8] {
    // SAFETY: A byte slice has alignment one and remains within the initialized UTF-16 slice.
    unsafe { std::slice::from_raw_parts(data.as_ptr().cast(), std::mem::size_of_val(data)) }
}

fn set_data_to_clipboard(data: &[u8], format: u32) -> Result<()> {
    unsafe {
        let global = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1))?;
        let destination = GlobalLock(global).cast::<u8>();
        if destination.is_null() {
            free_global_memory(global);
            return Err(anyhow!(
                "GlobalLock failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        std::ptr::copy_nonoverlapping(data.as_ptr(), destination, data.len());
        if GlobalUnlock(global).is_err() {
            // GlobalUnlock returns zero when the final lock is released; that is expected here.
        }
        if let Err(error) = SetClipboardData(format, Some(HANDLE(global.0))) {
            free_global_memory(global);
            return Err(error.into());
        }
    }
    Ok(())
}

fn free_global_memory(mut global: HGLOBAL) {
    // SAFETY: The allocation was returned by GlobalAlloc and ownership was not transferred.
    unsafe { global.free() };
}

// Here writing PNG to the clipboard to better support other apps. For more info, please ref to
// the PR.
fn write_image_to_clipboard(item: &ClipboardImage) -> Result<()> {
    match item.format {
        ImageFormat::Svg => set_data_to_clipboard(item.bytes(), *CLIPBOARD_SVG_FORMAT)?,
        ImageFormat::Gif => {
            set_data_to_clipboard(item.bytes(), *CLIPBOARD_GIF_FORMAT)?;
            let png_bytes = convert_image_to_png_format(item.bytes(), ImageFormat::Gif)?;
            set_data_to_clipboard(&png_bytes, *CLIPBOARD_PNG_FORMAT)?;
        }
        ImageFormat::Png => {
            set_data_to_clipboard(item.bytes(), *CLIPBOARD_PNG_FORMAT)?;
        }
        ImageFormat::Jpeg => {
            set_data_to_clipboard(item.bytes(), *CLIPBOARD_JPG_FORMAT)?;
            let png_bytes = convert_image_to_png_format(item.bytes(), ImageFormat::Jpeg)?;
            set_data_to_clipboard(&png_bytes, *CLIPBOARD_PNG_FORMAT)?;
        }
        other => {
            log::warn!(
                "Clipboard unsupported image format: {:?}, convert to PNG instead.",
                item.format
            );
            let png_bytes = convert_image_to_png_format(item.bytes(), other)?;
            set_data_to_clipboard(&png_bytes, *CLIPBOARD_PNG_FORMAT)?;
        }
    }
    Ok(())
}

fn convert_image_to_png_format(bytes: &[u8], image_format: ImageFormat) -> Result<Vec<u8>> {
    let image = image::load_from_memory_with_format(bytes, image_codec_format(image_format))?;
    let mut output_buf = Vec::new();
    image.write_to(
        &mut std::io::Cursor::new(&mut output_buf),
        image::ImageFormat::Png,
    )?;
    Ok(output_buf)
}

// Here, we enumerate all formats on the clipboard and find the first one that we can process.
// The reason we don't use `GetPriorityClipboardFormat` is that it sometimes returns the
// wrong format.
// For instance, when copying a JPEG image from  Microsoft Word, there may be several formats
// on the clipboard: Jpeg, Png, Svg.
// If we use `GetPriorityClipboardFormat`, it will return Svg, which is not what we want.
fn with_best_match_format<F>(f: F) -> Option<ClipboardItem>
where
    F: Fn(u32) -> Option<ClipboardEntry>,
{
    let count = unsafe { CountClipboardFormats() };
    let mut clipboard_format = 0;
    for _ in 0..count {
        clipboard_format = unsafe { EnumClipboardFormats(clipboard_format) };
        let Some(item_format) = FORMATS_SET.get(&clipboard_format) else {
            continue;
        };
        if let Some(entry) = f(*item_format) {
            return Some(ClipboardItem::from_entries(vec![entry]));
        }
    }
    // log the formats that we don't support yet.
    {
        clipboard_format = 0;
        for _ in 0..count {
            clipboard_format = unsafe { EnumClipboardFormats(clipboard_format) };
            let mut buffer = [0u16; 64];
            unsafe { GetClipboardFormatNameW(clipboard_format, &mut buffer) };
            let format_name = String::from_utf16_lossy(&buffer);
            log::warn!(
                "Try to paste with unsupported clipboard format: {}, {}.",
                clipboard_format,
                format_name
            );
        }
    }
    None
}

fn read_string_from_clipboard() -> Option<ClipboardEntry> {
    let text = read_utf16_from_clipboard(CF_UNICODETEXT.0 as u32)?;
    let Some(hash) = read_hash_from_clipboard() else {
        return Some(ClipboardEntry::String(ClipboardString::new(text)));
    };
    let Some(metadata) = read_metadata_from_clipboard() else {
        return Some(ClipboardEntry::String(ClipboardString::new(text)));
    };
    if hash == ClipboardString::text_hash(&text) {
        Some(ClipboardEntry::String(ClipboardString::with_metadata(text, Some(metadata))))
    } else {
        Some(ClipboardEntry::String(ClipboardString::new(text)))
    }
}

fn read_hash_from_clipboard() -> Option<u64> {
    if unsafe { IsClipboardFormatAvailable(*CLIPBOARD_HASH_FORMAT).is_err() } {
        return None;
    }
    with_clipboard_data(*CLIPBOARD_HASH_FORMAT, |data_ptr, size| {
        if size < 8 {
            return None;
        }
        let hash_bytes: [u8; 8] = unsafe {
            std::slice::from_raw_parts(data_ptr.cast::<u8>(), 8)
                .try_into()
                .ok()
        }?;
        Some(u64::from_ne_bytes(hash_bytes))
    })?
}

fn read_metadata_from_clipboard() -> Option<String> {
    unsafe { IsClipboardFormatAvailable(*CLIPBOARD_METADATA_FORMAT).ok()? };
    read_utf16_from_clipboard(*CLIPBOARD_METADATA_FORMAT)
}

fn read_utf16_from_clipboard(format: u32) -> Option<String> {
    with_clipboard_data(format, |data_ptr, size| {
        let words = unsafe {
            std::slice::from_raw_parts(data_ptr.cast::<u16>(), size / std::mem::size_of::<u16>())
        };
        let text_end = words
            .iter()
            .position(|word| *word == 0)
            .unwrap_or(words.len());
        String::from_utf16_lossy(&words[..text_end])
    })
}

fn read_image_from_clipboard(format: u32) -> Option<ClipboardEntry> {
    let image_format = image_format_for_clipboard_id(format)?;
    read_image_for_type(format, *image_format)
}

#[inline]
fn image_format_for_clipboard_id(format_id: u32) -> Option<&'static ImageFormat> {
    IMAGE_FORMATS_MAP.get(&format_id)
}

fn read_image_for_type(format_number: u32, format: ImageFormat) -> Option<ClipboardEntry> {
    let bytes = with_clipboard_data(format_number, |data_ptr, size| {
        unsafe { std::slice::from_raw_parts(data_ptr as *mut u8 as _, size).to_vec() }
    })?;
    Some(ClipboardEntry::Image(ClipboardImage::from_bytes(format, bytes)))
}

fn read_files_from_clipboard() -> Option<ClipboardEntry> {
    let handle = unsafe { GetClipboardData(CF_HDROP.0 as u32).ok()? };
    let hdrop = HDROP(handle.0);
    let mut filenames = Vec::new();
    with_file_names(hdrop, |file_name| filenames.push(file_name));
    let text = filenames.join("\n");
    Some(ClipboardEntry::String(ClipboardString::new(text)))
}

fn with_clipboard_data<F, R>(format: u32, f: F) -> Option<R>
where
    F: FnOnce(*mut std::ffi::c_void, usize) -> R,
{
    let global = HGLOBAL(unsafe { GetClipboardData(format).ok() }?.0);
    let size = unsafe { GlobalSize(global) };
    let data_ptr = unsafe { GlobalLock(global) };
    if data_ptr.is_null() {
        log::error!(
            "Failed to lock clipboard data for format {format}: {}",
            std::io::Error::last_os_error()
        );
        return None;
    }
    let result = f(data_ptr, size);
    if unsafe { GlobalUnlock(global) }.is_err() {
        // GlobalUnlock returns zero when the final lock is released; that is expected here.
    }
    Some(result)
}

fn image_codec_format(value: ImageFormat) -> image::ImageFormat {
        match value {
            ImageFormat::Png => image::ImageFormat::Png,
            ImageFormat::Jpeg => image::ImageFormat::Jpeg,
            ImageFormat::Webp => image::ImageFormat::WebP,
            ImageFormat::Gif => image::ImageFormat::Gif,
            // TODO: ImageFormat::Svg
            ImageFormat::Bmp => image::ImageFormat::Bmp,
            ImageFormat::Tiff => image::ImageFormat::Tiff,
            _ => unreachable!(),
        }
    }
