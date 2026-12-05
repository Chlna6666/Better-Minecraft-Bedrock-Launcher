//! Native tray icons with bounded event delivery to a UI loop.
use std::{
    collections::{HashMap, HashSet},
    sync::{
        LazyLock, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::mpsc;
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

/// A native menu entry.
#[derive(Clone, Copy, Debug)]
pub enum Entry<'a> {
    /// Clickable application command.
    Action {
        /// Unique identifier within this tray.
        id: u32,
        /// Localized visible text.
        label: &'a str,
    },
    /// Platform-standard separator.
    Separator,
}

/// Icon and localized menu supplied by the application.
pub struct Options<'a> {
    /// RGBA bytes in row-major order.
    pub rgba: Vec<u8>,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Platform tooltip, where supported.
    pub tooltip: &'a str,
    /// Menu commands in display order.
    pub entries: &'a [Entry<'a>],
    /// Stable Windows tray GUID; required for portable Windows notifications.
    pub windows_guid: Option<u128>,
}

/// Native tray input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    /// The icon was activated. On macOS, clicking instead opens its native menu.
    Activate,
    /// Windows custom context menu was requested at the clicked icon rectangle.
    #[cfg(windows)]
    ContextMenu {
        /// Physical screen x.
        x: i32,
        /// Physical screen y.
        y: i32,
        /// Icon width in physical pixels.
        width: i32,
        /// Icon height in physical pixels.
        height: i32,
    },
    /// A menu command was selected.
    Command(u32),
}

type Route = (mpsc::Sender<Event>, Event);
static ROUTES: LazyLock<Mutex<HashMap<String, Route>>> = LazyLock::new(Mutex::default);
static HANDLERS: OnceLock<()> = OnceLock::new();
static IDS: AtomicU64 = AtomicU64::new(0);

/// Native tray handle; create and drop on the desktop UI thread.
pub struct Tray {
    native: TrayIcon,
    keys: Vec<String>,
    menu_items: HashMap<u32, MenuItem>,
    #[cfg(windows)]
    guid: Option<u128>,
}

fn dispatch(key: &str, override_event: Option<Event>) {
    if let Ok(routes) = ROUTES.lock()
        && let Some((send, event)) = routes.get(key)
    {
        let _ = send.try_send(override_event.unwrap_or(*event));
    }
}

impl Tray {
    /// Creates a tray and an async receiver. Call from the running UI loop.
    ///
    /// This wrapper owns the process-wide tray-icon/muda event handlers. Linux
    /// requires a `StatusNotifierItem` host to display the icon.
    ///
    /// # Errors
    /// Returns errors from menu creation, icon decoding or platform setup.
    pub fn new(options: Options<'_>) -> anyhow::Result<(Self, mpsc::Receiver<Event>)> {
        Self::build(options, false)
    }

    /// Replaces the Windows right-click native menu with a custom popup event.
    ///
    /// # Errors
    /// Returns native initialization errors, as in [Self::new].
    #[cfg(windows)]
    pub fn with_custom_context_menu(
        options: Options<'_>,
    ) -> anyhow::Result<(Self, mpsc::Receiver<Event>)> {
        Self::build(options, true)
    }

    fn build(
        options: Options<'_>,
        custom_context: bool,
    ) -> anyhow::Result<(Self, mpsc::Receiver<Event>)> {
        let mut commands = HashSet::new();
        for entry in options.entries {
            if let Entry::Action { id, .. } = entry {
                anyhow::ensure!(commands.insert(*id), "duplicate tray command {id}");
            }
        }
        HANDLERS.get_or_init(|| {
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(|event: MenuEvent| {
                dispatch(&event.id.0, None);
            })));
            TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
                if matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                ) && !cfg!(target_os = "macos")
                {
                    dispatch(&event.id().0, None);
                }
                #[cfg(windows)]
                if let TrayIconEvent::Click {
                    id,
                    rect,
                    button: MouseButton::Right,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    dispatch(
                        &format!("{}-context", id.0),
                        Some(Event::ContextMenu {
                            x: rect.position.x as i32,
                            y: rect.position.y as i32,
                            width: rect.size.width as i32,
                            height: rect.size.height as i32,
                        }),
                    );
                }
            }));
        });
        let (send, receive) = mpsc::channel(32);
        let id = format!("egpui-{}", IDS.fetch_add(1, Ordering::Relaxed));
        let mut keys = vec![(id.clone(), Event::Activate)];
        #[cfg(windows)]
        if custom_context {
            keys.push((format!("{id}-context"), Event::Activate));
        }
        let menu = Menu::new();
        let mut menu_items = HashMap::new();
        for entry in options.entries {
            match entry {
                Entry::Action { id: command, label } => {
                    let key = format!("{id}-command-{command}");
                    let item = MenuItem::with_id(key.clone(), *label, true, None);
                    menu.append(&item)?;
                    menu_items.insert(*command, item);
                    keys.push((key, Event::Command(*command)));
                }
                Entry::Separator => menu.append(&PredefinedMenuItem::separator())?,
            }
        }
        let icon = Icon::from_rgba(options.rgba, options.width, options.height)?;
        let builder = TrayIconBuilder::new()
            .with_id(id)
            .with_icon(icon)
            .with_tooltip(options.tooltip)
            .with_menu(Box::new(menu))
            .with_menu_on_right_click(!custom_context)
            .with_menu_on_left_click(cfg!(target_os = "macos"));
        #[cfg(windows)]
        let builder = match options.windows_guid {
            Some(guid) => builder.with_guid(guid),
            None => builder,
        };
        let native = builder.build()?;
        let mut routes = ROUTES
            .lock()
            .map_err(|_| anyhow::anyhow!("tray routes poisoned"))?;
        for (key, event) in &keys {
            routes.insert(key.clone(), (send.clone(), *event));
        }
        Ok((
            Self {
                native,
                menu_items,
                keys: keys.into_iter().map(|(key, _)| key).collect(),
                #[cfg(windows)]
                guid: options.windows_guid,
            },
            receive,
        ))
    }

    /// Changes a native menu command label without rebuilding the icon.
    pub fn set_entry_label(&self, id: u32, label: &str) {
        if let Some(item) = self.menu_items.get(&id) {
            item.set_text(label);
        }
    }

    /// Changes the tooltip on platforms that support one.
    ///
    /// # Errors
    /// Returns native tray failures.
    pub fn set_tooltip(&self, tooltip: &str) -> anyhow::Result<()> {
        self.native.set_tooltip(Some(tooltip))?;
        Ok(())
    }

    /// Submits a portable Windows notification via this tray icon.
    ///
    /// # Errors
    /// Returns an error if the icon has no stable GUID or Explorer rejects it.
    #[cfg(windows)]
    pub fn notify(&self, message: super::notification::Message<'_>) -> anyhow::Result<()> {
        windows::notify(self.native.window_handle(), self.guid, message)
    }

    /// Obtains a snapshot of the icon position and its monitor work area.
    ///
    /// Windows desktop coordinates are physical pixels, including negative
    /// positions on monitors left of or above the primary screen.
    #[cfg(windows)]
    #[must_use]
    pub fn anchor(&self) -> Option<Anchor> {
        let rect = self.native.rect()?;
        Anchor::from_rect(
            rect.position.x as i32,
            rect.position.y as i32,
            rect.size.width as i32,
            rect.size.height as i32,
        )
    }

    /// Whether Explorer can currently locate this icon (including overflow).
    #[cfg(windows)]
    #[must_use]
    pub fn is_registered(&self) -> bool {
        self.native.rect().is_some()
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if let Ok(mut routes) = ROUTES.lock() {
            for key in &self.keys {
                routes.remove(key);
            }
        }
    }
}

#[cfg(windows)]
mod windows;

#[cfg(windows)]
mod placement;
#[cfg(windows)]
pub use placement::Anchor;
