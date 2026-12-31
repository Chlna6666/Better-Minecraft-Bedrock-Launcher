#![expect(
    unsafe_code,
    reason = "the Wayland clipboard boundary uses raw handles and libc"
)]

use std::{
    fs::File,
    io::{self, ErrorKind, Read, Write},
    os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use calloop::{LoopHandle, PostAction};
use filedescriptor::{FileDescriptor, Pipe};
use wayland_client::{Connection, protocol::wl_data_offer::WlDataOffer};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1;

use gpui::{ClipboardEntry, ClipboardImage, ClipboardItem, ImageFormat};

/// Text mime types that we'll offer to other programs.
const TEXT_MIME_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
pub(crate) const FILE_LIST_MIME_TYPE: &str = "text/uri-list";

/// Text mime types that we'll accept from other programs.
pub(crate) const ALLOWED_TEXT_MIME_TYPES: [&str; 2] = ["text/plain;charset=utf-8", "UTF8_STRING"];
const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_millis(500);

fn read_clipboard_fd(mut fd: FileDescriptor) -> io::Result<Vec<u8>> {
    fd.set_non_blocking(true).map_err(io::Error::other)?;
    let mut file = fd.as_file().map_err(io::Error::other)?;
    let deadline = Instant::now() + CLIPBOARD_READ_TIMEOUT;
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 8 * 1024];

    loop {
        match file.read(&mut buffer) {
            Ok(0) => return Ok(bytes),
            Ok(read) => bytes.extend_from_slice(&buffer[..read]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(io::Error::new(
                        ErrorKind::TimedOut,
                        "Wayland clipboard owner did not provide data in time",
                    ));
                };
                let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
                let mut descriptor = libc::pollfd {
                    fd: file.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let result = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
                if result == 0 {
                    return Err(io::Error::new(
                        ErrorKind::TimedOut,
                        "Wayland clipboard owner did not provide data in time",
                    ));
                }
                if result < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Immutable user data on each protocol source. An in-flight paste must never
/// return bytes from a subsequent copy, even after ownership has changed.
pub(crate) struct SelectionSource {
    item: ClipboardItem,
    text: Option<String>,
}

impl SelectionSource {
    pub(super) fn new(item: ClipboardItem) -> Arc<Self> {
        let text = item.text();
        Arc::new(Self { item, text })
    }

    pub(super) fn mime_types(&self) -> impl Iterator<Item = &'static str> + '_ {
        TEXT_MIME_TYPES
            .into_iter()
            .filter(|_| self.text.is_some())
            .chain(
                ImageFormat::formats().filter_map(|format| {
                    self.bytes(format.mime_type()).map(|_| format.mime_type())
                }),
            )
    }

    fn bytes(&self, mime: &str) -> Option<&[u8]> {
        if TEXT_MIME_TYPES.contains(&mime) {
            return self.text.as_deref().map(str::as_bytes);
        }
        self.item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::Image(image)
                if image.format.mime_type() == mime && !image.bytes.is_empty() =>
            {
                Some(image.bytes.as_slice())
            }
            _ => None,
        })
    }

    pub(super) fn send<T: 'static>(
        self: &Arc<Self>,
        event_loop: &LoopHandle<'static, T>,
        mime: String,
        fd: OwnedFd,
    ) -> anyhow::Result<()> {
        if self.bytes(&mime).is_none_or(<[u8]>::is_empty) {
            return Ok(()); // Also closes the fd for the private ownership marker.
        }
        let source = Arc::clone(self);
        let file = File::from(fd);
        // Some consumers supply an open output file instead of a pipe. Regular
        // files can't be registered with epoll; don't block the UI on disk I/O.
        if file.metadata()?.is_file() {
            smol::spawn(async move {
                let result = smol::unblock(move || {
                    let mut file = file;
                    file.write_all(source.bytes(&mime).unwrap_or_default())
                })
                .await;
                if let Err(error) = result {
                    log::debug!("Wayland clipboard output: {error}");
                }
            })
            .detach();
            return Ok(());
        }
        let mut fd = FileDescriptor::new(file);
        fd.set_non_blocking(true)?;
        let mut written = 0;
        event_loop
            .insert_source(
                calloop::generic::Generic::new(fd, calloop::Interest::WRITE, calloop::Mode::Level),
                move |_, file, _| {
                    let bytes = source.bytes(&mime).unwrap_or_default();
                    // A slow receiver must not suspend the compositor event loop.
                    let end = bytes.len().min(written + 64 * 1024);
                    match unsafe { file.get_mut() }.write(&bytes[written..end]) {
                        Ok(0) => Ok(PostAction::Remove),
                        Ok(n) => {
                            written += n;
                            Ok(if written == bytes.len() {
                                PostAction::Remove
                            } else {
                                PostAction::Continue
                            })
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                ErrorKind::WouldBlock | ErrorKind::Interrupted
                            ) =>
                        {
                            Ok(PostAction::Continue)
                        }
                        Err(_) => Ok(PostAction::Remove),
                    }
                },
            )
            .map_err(|error| anyhow::anyhow!("could not register clipboard transfer: {error}"))?;
        Ok(())
    }
}

pub(crate) struct Clipboard {
    connection: Connection,
    self_mime: String,

    // Internal clipboard
    contents: Weak<SelectionSource>,
    primary_contents: Weak<SelectionSource>,

    // External clipboard
    cached_read: Option<ClipboardItem>,
    current_offer: Option<DataOffer<WlDataOffer>>,
    cached_primary_read: Option<ClipboardItem>,
    current_primary_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>,
}

pub(crate) trait ReceiveData {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>);
}

impl ReceiveData for WlDataOffer {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

impl ReceiveData for ZwpPrimarySelectionOfferV1 {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

#[derive(Clone, Debug)]
/// Wrapper for `WlDataOffer` and `ZwpPrimarySelectionOfferV1`, used to help track mime types.
pub(crate) struct DataOffer<T: ReceiveData> {
    pub inner: T,
    mime_types: Vec<String>,
}

impl<T: ReceiveData> DataOffer<T> {
    pub fn new(offer: T) -> Self {
        Self {
            inner: offer,
            mime_types: Vec::new(),
        }
    }

    pub fn add_mime_type(&mut self, mime_type: String) {
        self.mime_types.push(mime_type)
    }

    fn has_mime_type(&self, mime_type: &str) -> bool {
        self.mime_types.iter().any(|t| t == mime_type)
    }

    fn read_bytes(&self, connection: &Connection, mime_type: &str) -> Option<Vec<u8>> {
        let pipe = Pipe::new().unwrap();
        self.inner
            .receive_data(mime_type.to_string(), pipe.write.as_fd());
        let fd = pipe.read;
        drop(pipe.write);

        connection.flush().unwrap();

        match read_clipboard_fd(fd) {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                log::error!("error reading clipboard pipe: {err:?}");
                None
            }
        }
    }

    fn read_text(&self, connection: &Connection) -> Option<ClipboardItem> {
        let mime_type = self.mime_types.iter().find(|&mime_type| {
            ALLOWED_TEXT_MIME_TYPES
                .iter()
                .any(|&allowed| allowed == mime_type)
        })?;
        let bytes = self.read_bytes(connection, mime_type)?;
        let text_content = match String::from_utf8(bytes) {
            Ok(content) => content,
            Err(e) => {
                log::error!("Failed to convert clipboard content to UTF-8: {}", e);
                return None;
            }
        };

        // Normalize the text to unix line endings, otherwise
        // copying from eg: firefox inserts a lot of blank
        // lines, and that is super annoying.
        let result = text_content.replace("\r\n", "\n");
        Some(ClipboardItem::new_string(result))
    }

    fn read_image(&self, connection: &Connection) -> Option<ClipboardItem> {
        for format in ImageFormat::formats() {
            let mime_type = format.mime_type();
            if !self.has_mime_type(mime_type) {
                continue;
            }

            if let Some(bytes) = self.read_bytes(connection, mime_type) {
                return Some(ClipboardItem::from_entries(vec![ClipboardEntry::Image(
                    ClipboardImage::from_bytes(format, bytes),
                )]));
            }
        }
        None
    }
}

impl Clipboard {
    pub fn new(connection: Connection) -> Self {
        Self {
            connection,
            self_mime: format!("pid/{}", std::process::id()),

            contents: Weak::new(),
            primary_contents: Weak::new(),

            cached_read: None,
            current_offer: None,
            cached_primary_read: None,
            current_primary_offer: None,
        }
    }

    pub fn set(&mut self, source: &Arc<SelectionSource>) {
        self.contents = Arc::downgrade(source);
        self.cached_read = None;
    }

    pub fn set_primary(&mut self, source: &Arc<SelectionSource>) {
        self.primary_contents = Arc::downgrade(source);
        self.cached_primary_read = None;
    }

    pub fn set_offer(&mut self, data_offer: Option<DataOffer<WlDataOffer>>) {
        self.cached_read = None;
        self.current_offer = data_offer;
    }

    pub fn set_primary_offer(&mut self, data_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>) {
        self.cached_primary_read = None;
        self.current_primary_offer = data_offer;
    }

    pub fn self_mime(&self) -> String {
        self.self_mime.clone()
    }

    pub fn read(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_offer.as_ref()?;
        if let Some(cached) = self.cached_read.clone() {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self.contents.upgrade().map(|source| source.item.clone());
        }

        let item = offer
            .read_text(&self.connection)
            .or_else(|| offer.read_image(&self.connection))?;

        self.cached_read = Some(item.clone());
        Some(item)
    }

    pub fn read_primary(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_primary_offer.as_ref()?;
        if let Some(cached) = self.cached_primary_read.clone() {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self
                .primary_contents
                .upgrade()
                .map(|source| source.item.clone());
        }

        let item = offer
            .read_text(&self.connection)
            .or_else(|| offer.read_image(&self.connection))?;

        self.cached_primary_read = Some(item.clone());
        Some(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_offer_never_advertises_a_text_fallback() {
        let source =
            SelectionSource::new(ClipboardImage::from_bytes(ImageFormat::Png, vec![1, 2]).into());
        assert_eq!(source.mime_types().collect::<Vec<_>>(), ["image/png"]);
        assert_eq!(source.bytes("text/plain"), None);
        assert_eq!(source.bytes("image/jpeg"), None);
        assert_eq!(source.bytes("image/png"), Some(&[1, 2][..]));
    }

    #[test]
    fn mixed_offer_serves_requested_representation_only() {
        let source = SelectionSource::new(ClipboardItem::from_entries(vec![
            String::from("猫").into(),
            ClipboardImage::from_bytes(ImageFormat::Jpeg, vec![0xff, 0xd8]).into(),
            String::from("🐈").into(),
        ]));
        assert_eq!(
            source.mime_types().collect::<Vec<_>>(),
            [
                "text/plain;charset=utf-8",
                "UTF8_STRING",
                "text/plain",
                "image/jpeg"
            ]
        );
        assert_eq!(source.bytes("text/plain"), Some("猫🐈".as_bytes()));
        assert_eq!(source.bytes("image/jpeg"), Some(&[0xff, 0xd8][..]));
        assert_eq!(source.bytes("image/png"), None);
    }

    #[test]
    fn slow_receiver_keeps_the_original_copy_without_blocking_the_event_loop() {
        use std::{os::fd::OwnedFd, os::unix::net::UnixStream, sync::mpsc, thread};
        let mut event_loop = calloop::EventLoop::<'static, ()>::try_new().unwrap();
        let (input, output) = UnixStream::pair().unwrap();
        let expected = vec![0x51; 2 * 1024 * 1024];
        let source = SelectionSource::new(
            ClipboardImage::from_bytes(ImageFormat::Png, expected.clone()).into(),
        );
        source
            .send(
                &event_loop.handle(),
                "image/png".into(),
                OwnedFd::from(output),
            )
            .unwrap();
        drop(source);
        // No consumer yet. Dispatch must return instead of filling the socket and blocking.
        event_loop
            .dispatch(Duration::from_millis(1), &mut ())
            .unwrap();
        let (tx, rx) = mpsc::channel();
        let consumer = thread::spawn(move || {
            let mut input = input;
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes).unwrap();
            tx.send(bytes).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            event_loop
                .dispatch(Duration::from_millis(5), &mut ())
                .unwrap();
            if let Ok(bytes) = rx.try_recv() {
                assert_eq!(bytes, expected);
                break;
            }
            assert!(Instant::now() < deadline);
        }
        consumer.join().unwrap();
    }

    #[test]
    fn clipboard_pipe_read_returns_available_data() {
        let pipe = Pipe::new().expect("pipe should be created");
        let mut writer = pipe.write;
        writer
            .write_all(b"clipboard text")
            .expect("clipboard data should be written");
        drop(writer);

        let bytes = read_clipboard_fd(pipe.read).expect("clipboard data should be read");

        assert_eq!(bytes, b"clipboard text");
    }

    #[test]
    fn clipboard_pipe_read_times_out_when_owner_stalls() {
        let pipe = Pipe::new().expect("pipe should be created");
        let _writer = pipe.write;
        let started = Instant::now();

        let error = read_clipboard_fd(pipe.read).expect_err("stalled clipboard should time out");

        assert_eq!(error.kind(), ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
