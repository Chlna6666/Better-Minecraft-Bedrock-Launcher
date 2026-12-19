//! Shared settings pane and session boundary for both launcher UIs.
use super::{
    Sessions, credentials,
    presentation::{content, reason},
};
use crate::{
    core::minecraft::cloud_saves::{
        Connection, Destination, Failure, S3Config,
        profiles::{Catalog, MAX_PROFILES, Profile},
    },
    ui::{
        components::{
            button::command,
            icon::themed_icon,
            input::{Input, InputState},
        },
        state::{i18n::I18n, theme::ThemeState},
        theme::ThemeColors,
    },
};
use gpui::{prelude::FluentBuilder as _, *};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct StorageSessions {
    pub(super) catalog: Option<Catalog>,
    pub(super) connection: Option<Connection>,
    pub(super) revision: u64,
    pub(super) busy: bool,
    pub(super) error: Option<Failure>,
}
impl Global for StorageSessions {}

enum Change {
    Load,
    Settings(Catalog),
    Connect(Destination, Option<isize>),
}

enum Changed {
    Config(Catalog, Result<Option<Connection>, Failure>),
    Connected(Connection),
    Cancel,
}

/// A setting cannot change or start a new connection during a snapshot operation.
pub(super) fn operation_in_progress(cx: &App) -> bool {
    cx.try_global::<Sessions>().is_some_and(|sessions| {
        sessions
            .0
            .iter()
            .filter_map(|(_, view)| view.upgrade())
            .any(|v| v.read(cx).busy)
    })
}

impl StorageSessions {
    fn run(change: Change, cx: &mut App) {
        if cx.try_global::<Self>().is_some_and(|s| s.busy) || operation_in_progress(cx) {
            return;
        }
        let state = cx.default_global::<Self>();
        let previous = state.catalog.clone();
        let session = state.connection.clone();
        state.busy = true;
        state.error = None;
        cx.spawn(async move |cx| {
            let result = crate::tasks::runtime::blocking::run_io(move || {
                let loaded = |catalog: Catalog| {
                    let result = match catalog.selected() {
                        Some(profile)
                            if previous.as_ref().and_then(Catalog::selected) == Some(profile) =>
                        {
                            Ok(session.clone())
                        }
                        Some(profile) => profile.restore_connection().and_then(|connection| {
                            if let Some(c) = &connection {
                                c.test()?;
                            }
                            Ok(connection)
                        }),
                        None => Ok(None),
                    };
                    Changed::Config(catalog, result)
                };
                let changed =
                    match change {
                        Change::Load => loaded(Catalog::load()?),
                        Change::Settings(catalog) => {
                            catalog.save()?;
                            #[cfg(any(windows, target_os = "linux"))]
                            for profile in previous.iter().flat_map(|c| &c.profiles) {
                                if !catalog.profiles.iter().any(|p| {
                                    p.id == profile.id && p.destination == profile.destination
                                }) {
                                    if profile.remember(None).is_err() {
                                        tracing::warn!("无法清除已移除的云存档配置凭据");
                                    }
                                }
                            }
                            loaded(catalog)
                        }
                        Change::Connect(destination, parent) => {
                            let profile = previous
                                .as_ref()
                                .and_then(Catalog::selected)
                                .filter(|p| p.destination == destination)
                                .ok_or(Failure::Profile)?;
                            let mut remember = false;
                            let connection = match destination {
                                Destination::Folder(path) => Connection::folder(path),
                                remote => {
                                    let Some((auth, save)) = credentials::prompt(
                                        parent.ok_or(Failure::Authentication)?,
                                        &remote,
                                    )?
                                    else {
                                        return Ok(Changed::Cancel);
                                    };
                                    remember = save;
                                    match remote {
                                        Destination::WebDav(url) => Connection::webdav(&url, auth)?,
                                        Destination::S3(config) => Connection::s3(config, auth)?,
                                        Destination::Folder(_) => unreachable!(),
                                    }
                                }
                            };
                            connection.test()?;
                            #[cfg(any(windows, target_os = "linux"))]
                            profile.remember(remember.then_some(&connection))?;
                            #[cfg(not(any(windows, target_os = "linux")))]
                            let _ = (profile, remember);
                            Changed::Connected(connection)
                        }
                    };
                Ok(changed)
            })
            .await
            .unwrap_or(Err(Failure::Storage));
            let _ = cx.update_global(|s: &mut Self, _| {
                s.busy = false;
                match result {
                    Ok(Changed::Config(catalog, result)) => {
                        if s.catalog.as_ref().and_then(Catalog::selected) != catalog.selected() {
                            match result {
                                Ok(connection) => s.connection = connection,
                                Err(error) => {
                                    s.connection = None;
                                    s.error = Some(error);
                                }
                            }
                            s.revision = s.revision.wrapping_add(1);
                        }
                        s.catalog = Some(catalog);
                    }
                    Ok(Changed::Connected(connection)) => {
                        s.connection = Some(connection);
                        s.revision = s.revision.wrapping_add(1);
                    }
                    Ok(Changed::Cancel) => {}
                    Err(error) => s.error = Some(error),
                }
            });
        })
        .detach();
    }

    pub(super) fn ensure(cx: &mut App) {
        let start = cx
            .try_global::<Self>()
            .is_none_or(|s| s.catalog.is_none() && s.error.is_none());
        if start {
            Self::run(Change::Load, cx);
        }
    }

    pub(super) fn connect(window: &Window, cx: &mut App) {
        if let Some(profile) = cx
            .global::<Self>()
            .catalog
            .as_ref()
            .and_then(Catalog::selected)
        {
            Self::run(
                Change::Connect(profile.destination.clone(), credentials::owner(window)),
                cx,
            );
        }
    }

    fn disconnect(cx: &mut App) {
        if !operation_in_progress(cx) && !cx.global::<Self>().busy {
            cx.update_global(|s: &mut Self, _| {
                s.connection = None;
                s.error = None;
                s.revision = s.revision.wrapping_add(1);
            });
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Folder,
    Dav,
    S3,
}
impl Provider {
    fn from(destination: &Destination) -> Self {
        match destination {
            Destination::Folder(_) => Self::Folder,
            Destination::WebDav(_) => Self::Dav,
            Destination::S3(_) => Self::S3,
        }
    }
    fn label(self) -> SharedString {
        match self {
            Self::Folder => t!("CloudSaves.mounted"),
            Self::Dav => "WebDAV".into(),
            Self::S3 => t!("CloudSaves.s3"),
        }
    }
}

pub(super) fn provider(destination: &Destination) -> SharedString {
    Provider::from(destination).label()
}

/// Display a non-secret destination: login-bearing URLs never reach the UI.
pub(super) fn detail(destination: &Destination) -> SharedString {
    match destination {
        Destination::Folder(dir) => dir.display().to_string().into(),
        Destination::WebDav(url) => url.as_str().into(),
        Destination::S3(config) => {
            let endpoint = config.endpoint.trim_end_matches('/');
            let prefix = &config.prefix;
            let bucket = &config.bucket;
            if prefix.is_empty() {
                format!("{endpoint} · {bucket}").into()
            } else {
                format!("{endpoint} · {bucket}/{prefix}").into()
            }
        }
    }
}

struct Draft {
    id: Option<Uuid>,
    provider: Provider,
    name: Entity<InputState>,
    endpoint: Entity<InputState>,
    bucket: Entity<InputState>,
    region: Entity<InputState>,
    prefix: Entity<InputState>,
    folder: Option<PathBuf>,
    path_style: bool,
}

impl Draft {
    fn new(profile: Option<&Profile>, window: &mut Window, cx: &mut App) -> Self {
        let destination = profile.map(|p| &p.destination);
        let (endpoint, bucket, region, prefix, folder, path_style) = match destination {
            Some(Destination::Folder(dir)) => ("", "", "us-east-1", "", Some(dir.clone()), true),
            Some(Destination::WebDav(url)) => (url.as_str(), "", "us-east-1", "", None, true),
            Some(Destination::S3(s)) => (
                s.endpoint.as_str(),
                s.bucket.as_str(),
                s.region.as_str(),
                s.prefix.as_str(),
                None,
                s.path_style,
            ),
            None => ("", "", "us-east-1", "", None, true),
        };
        let mut field = |value: &str, placeholder: SharedString| {
            cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_placeholder(placeholder, cx);
                input.set_value(value.to_owned(), window, cx);
                input
            })
        };
        Self {
            id: profile.map(|p| p.id),
            provider: destination.map(Provider::from).unwrap_or(Provider::Folder),
            name: field(
                profile.map_or("", |p| p.name.as_str()),
                t!("CloudSaves.profile_name_hint"),
            ),
            endpoint: field(endpoint, "https://…".into()),
            bucket: field(bucket, "minecraft-backups".into()),
            region: field(region, "us-east-1".into()),
            prefix: field(prefix, "bmcbl/worlds".into()),
            folder,
            path_style,
        }
    }

    fn destination(&self, cx: &App) -> Result<Destination, Failure> {
        let value = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        match self.provider {
            Provider::Folder => self
                .folder
                .clone()
                .map(Destination::Folder)
                .ok_or(Failure::UnsafePath),
            Provider::Dav => Ok(Destination::WebDav(value(&self.endpoint))),
            Provider::S3 => Ok(Destination::S3(S3Config {
                endpoint: value(&self.endpoint),
                bucket: value(&self.bucket),
                region: value(&self.region),
                prefix: value(&self.prefix),
                path_style: self.path_style,
            })),
        }
    }
}

pub(crate) struct StorageSettings {
    _subscriptions: Vec<Subscription>,
    draft: Option<Draft>,
    remove: Option<Uuid>,
    choosing_folder: bool,
    saving: bool,
    invalid: Option<Failure>,
}

impl StorageSettings {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        StorageSessions::ensure(cx);
        Self {
            _subscriptions: vec![
                cx.observe_global::<StorageSessions>(|this, cx| {
                    let settings = cx.global::<StorageSessions>();
                    if this.saving && !settings.busy {
                        this.saving = false;
                        if settings.error.is_none() {
                            this.draft = None;
                            this.remove = None;
                        }
                    }
                    cx.notify();
                }),
                cx.observe_global::<Sessions>(|_, cx| cx.notify()),
                cx.observe_global::<ThemeState>(|_, cx| cx.notify()),
                cx.observe_global::<I18n>(|_, cx| cx.notify()),
            ],
            draft: None,
            remove: None,
            choosing_folder: false,
            saving: false,
            invalid: None,
        }
    }

    fn open_form(
        &mut self,
        profile: Option<&Profile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remove = None;
        self.invalid = None;
        self.draft = Some(Draft::new(profile, window, cx));
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if cx.global::<StorageSessions>().busy || operation_in_progress(cx) {
            return;
        }
        let Some(mut catalog) = cx.global::<StorageSessions>().catalog.clone() else {
            return;
        };
        let Some(draft) = &self.draft else { return };
        let result = draft
            .destination(cx)
            .and_then(|dest| catalog.edit(draft.id, draft.name.read(cx).value().as_str(), dest));
        match result {
            Ok(()) => {
                if draft.id.is_none() && catalog.profiles.len() == 1 {
                    catalog.active = Some(catalog.profiles[0].id);
                }
                self.invalid = None;
                self.saving = true;
                StorageSessions::run(Change::Settings(catalog), cx);
            }
            Err(problem) => self.invalid = Some(problem),
        }
        cx.notify();
    }

    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing_folder || cx.global::<StorageSessions>().busy {
            return;
        }
        let Some(dialog) = crate::utils::file_picker::prompt_for_directory_path(window) else {
            return;
        };
        self.choosing_folder = true;
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let path = dialog.await;
            let _ = view.update_in(cx, |s, _, cx| {
                s.choosing_folder = false;
                if let Some(dir) = path
                    && let Some(draft) = &mut s.draft
                    && draft.provider == Provider::Folder
                {
                    draft.folder = Some(dir);
                    s.invalid = None;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn action(
    c: &ThemeColors,
    id: impl Into<ElementId>,
    caption: SharedString,
    emphatic: bool,
    locked: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    let button = command(c, id, emphatic).child(caption);
    if locked {
        button.tab_stop(false).opacity(0.45).cursor_default()
    } else {
        button.on_click(move |ev, window, cx| {
            if ev.standard_click() {
                click(ev, window, cx)
            }
        })
    }
}

fn heading(caption: SharedString) -> Div {
    div()
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(16.))
        .child(caption)
}

fn box_surface(c: &ThemeColors) -> Div {
    v_stack()
        .min_w(px(0.))
        .w_full()
        .rounded(px(12.))
        .border_1()
        .border_color(c.border)
        .bg(c.paper)
        .overflow_hidden()
}

fn field(c: &ThemeColors, label: SharedString, value: &Entity<InputState>) -> Div {
    v_stack()
        .min_w(px(0.))
        .flex_1()
        .gap(px(5.))
        .child(
            div()
                .text_size(px(12.))
                .text_color(c.text_secondary)
                .child(label),
        )
        .child(Input::new(value).w_full().h(px(36.)))
}

impl StorageSettings {
    fn form(&self, c: &ThemeColors, draft: &Draft, locked: bool, cx: &Context<Self>) -> Div {
        let operation_locked = locked || self.choosing_folder;
        let label = if draft.id.is_some() {
            t!("CloudSaves.edit")
        } else {
            t!("CloudSaves.add")
        };
        let providers = [Provider::Folder, Provider::Dav, Provider::S3]
            .into_iter()
            .enumerate()
            .map(|(index, provider)| {
                let active = draft.provider == provider;
                let permitted =
                    provider == Provider::Folder || cfg!(any(windows, target_os = "linux"));
                action(
                    c,
                    ("cloud-provider", index),
                    provider.label(),
                    active,
                    operation_locked || active || !permitted || draft.id.is_some(),
                    cx.listener(move |s, _, window, cx| {
                        if let Some(draft) = &mut s.draft {
                            draft.provider = provider;
                            draft
                                .endpoint
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            s.invalid = None;
                            cx.notify();
                        }
                    }),
                )
                .opacity(if active {
                    1.
                } else if operation_locked || !permitted || draft.id.is_some() {
                    0.55
                } else {
                    1.
                })
            });
        let controls =
            match draft.provider {
                Provider::Folder => h_stack()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_color(c.text_secondary)
                            .child(
                                draft
                                    .folder
                                    .as_ref()
                                    .map(|p| SharedString::from(p.display().to_string()))
                                    .unwrap_or_else(|| t!("CloudSaves.folder_unselected")),
                            ),
                    )
                    .child(action(
                        c,
                        "cloud-choose-folder",
                        t!("CloudSaves.select_folder"),
                        false,
                        operation_locked,
                        cx.listener(|s, _, w, cx| s.pick_folder(w, cx)),
                    )),
                Provider::Dav => field(c, t!("CloudSaves.dav_collection"), &draft.endpoint),
                Provider::S3 => v_stack()
                    .gap(px(12.))
                    .child(
                        h_stack()
                            .items_center()
                            .gap(px(12.))
                            .child(field(c, t!("CloudSaves.s3_bucket"), &draft.bucket))
                            .child(field(c, t!("CloudSaves.s3_region"), &draft.region)),
                    )
                    .child(field(c, t!("CloudSaves.s3_prefix"), &draft.prefix))
                    .child(
                        h_stack()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_color(c.text_secondary)
                                    .child(t!("CloudSaves.s3_address")),
                            )
                            .children([true, false].into_iter().enumerate().map(
                                |(i, path_style)| {
                                    let selected = draft.path_style == path_style;
                                    action(
                                        c,
                                        ("cloud-s3-address", i),
                                        if path_style {
                                            t!("CloudSaves.s3_path")
                                        } else {
                                            t!("CloudSaves.s3_host")
                                        },
                                        selected,
                                        operation_locked,
                                        cx.listener(move |s, _, _, cx| {
                                            if let Some(draft) = &mut s.draft {
                                                draft.path_style = path_style;
                                            }
                                            cx.notify();
                                        }),
                                    )
                                },
                            )),
                    ),
            };
        let help = match draft.provider {
            Provider::Folder => t!("CloudSaves.help_folder"),
            Provider::Dav => t!("CloudSaves.help_dav"),
            Provider::S3 => t!("CloudSaves.help_s3"),
        };
        box_surface(c)
            .p(px(16.))
            .gap(px(12.))
            .child(heading(label))
            .child(
                h_stack()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.))
                    .children(providers),
            )
            .child(
                h_stack()
                    .items_center()
                    .gap(px(12.))
                    .child(field(c, t!("CloudSaves.profile_name"), &draft.name))
                    .when(draft.provider == Provider::S3, |row| {
                        row.child(field(c, t!("CloudSaves.s3_endpoint"), &draft.endpoint))
                    }),
            )
            .child(controls)
            .child(
                div()
                    .text_color(c.text_secondary)
                    .text_size(px(12.))
                    .child(help),
            )
            .child(
                h_stack()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(action(
                        c,
                        "cloud-settings-cancel",
                        t!("common.cancel"),
                        false,
                        operation_locked,
                        cx.listener(|s, _, _, cx| {
                            s.draft = None;
                            s.invalid = None;
                            cx.notify();
                        }),
                    ))
                    .child(action(
                        c,
                        "cloud-settings-save",
                        t!("common.save"),
                        true,
                        operation_locked,
                        cx.listener(|s, _, _, cx| s.save(cx)),
                    )),
            )
    }

    fn list(&self, c: &ThemeColors, catalog: &Catalog, locked: bool, cx: &Context<Self>) -> Div {
        let mut rows = box_surface(c);
        if catalog.profiles.is_empty() {
            rows = rows.child(
                div()
                    .p(px(16.))
                    .text_color(c.text_secondary)
                    .child(t!("CloudSaves.no_profiles")),
            );
        }
        for (index, profile) in catalog.profiles.iter().enumerate() {
            let active = catalog.active == Some(profile.id);
            let removing = self.remove == Some(profile.id);
            let id = profile.id;
            let cloned = profile.clone();
            let selectable = cfg!(any(windows, target_os = "linux"))
                || matches!(profile.destination, Destination::Folder(_));
            let row = h_stack()
                .items_center()
                .gap(px(8.))
                .min_h(px(62.))
                .px(px(15.))
                .py(px(8.))
                .when(index > 0, |e| e.border_t_1().border_color(c.border))
                .child(themed_icon(
                    lucide_gpui::icon!(hard_drive),
                    18.,
                    if active {
                        c.accent_text
                    } else {
                        c.text_secondary
                    },
                ));
            rows = rows.child(if removing {
                row.child(content(
                    t!("CloudSaves.confirm_remove", name = &profile.name),
                    t!("CloudSaves.remove_tip"),
                    c,
                ))
                .child(action(
                    c,
                    ("cloud-remove-cancel", index),
                    t!("common.cancel"),
                    false,
                    locked,
                    cx.listener(|s, _, _, cx| {
                        s.remove = None;
                        cx.notify();
                    }),
                ))
                .child(
                    action(
                        c,
                        ("cloud-remove-confirm", index),
                        t!("CloudSaves.remove"),
                        false,
                        locked,
                        cx.listener(move |s, _, _, cx| {
                            if let Some(mut catalog) =
                                cx.global::<StorageSessions>().catalog.clone()
                            {
                                catalog.remove(id);
                                s.saving = true;
                                StorageSessions::run(Change::Settings(catalog), cx);
                            }
                        }),
                    )
                    .text_color(c.danger),
                )
            } else {
                row.child(content(
                    profile.name.clone().into(),
                    format!(
                        "{} · {}",
                        provider(&profile.destination),
                        detail(&profile.destination)
                    )
                    .into(),
                    c,
                ))
                .when(active, |e| {
                    e.child(
                        div()
                            .text_color(c.accent_text)
                            .text_size(px(12.))
                            .child(t!("CloudSaves.selected")),
                    )
                })
                .when(!active, |e| {
                    e.child(action(
                        c,
                        ("cloud-select-store", index),
                        t!("CloudSaves.select_store"),
                        false,
                        locked || !selectable,
                        cx.listener(move |s, _, _, cx| {
                            if let Some(mut catalog) =
                                cx.global::<StorageSessions>().catalog.clone()
                                && catalog.select(Some(id)).is_ok()
                            {
                                s.remove = None;
                                StorageSessions::run(Change::Settings(catalog), cx);
                            }
                        }),
                    ))
                })
                .child(action(
                    c,
                    ("cloud-edit-store", index),
                    t!("CloudSaves.edit"),
                    false,
                    locked,
                    cx.listener(move |s, _, w, cx| s.open_form(Some(&cloned), w, cx)),
                ))
                .child(action(
                    c,
                    ("cloud-remove-store", index),
                    t!("CloudSaves.remove"),
                    false,
                    locked,
                    cx.listener(move |s, _, _, cx| {
                        s.remove = Some(id);
                        cx.notify();
                    }),
                ))
            });
        }
        rows
    }

    fn selected(
        &self,
        c: &ThemeColors,
        state: &StorageSessions,
        locked: bool,
        _cx: &Context<Self>,
    ) -> Div {
        let Some(profile) = state.catalog.as_ref().and_then(Catalog::selected) else {
            return box_surface(c).p(px(15.)).child(content(
                t!("CloudSaves.current"),
                t!("CloudSaves.off"),
                c,
            ));
        };
        let dest = profile.destination.clone();
        let connected = state.connection.is_some();
        let can_connect =
            cfg!(any(windows, target_os = "linux")) || matches!(dest, Destination::Folder(_));
        box_surface(c).p(px(15.)).child(
            h_stack()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(content(
                    t!("CloudSaves.current"),
                    format!(
                        "{} · {}",
                        profile.name,
                        if state.busy {
                            t!("CloudSaves.working")
                        } else if connected {
                            t!("CloudSaves.ready")
                        } else {
                            t!("CloudSaves.disconnected")
                        }
                    )
                    .into(),
                    c,
                ))
                .child(action(
                    c,
                    "cloud-enable-session",
                    if connected {
                        t!("CloudSaves.disconnect")
                    } else {
                        t!("CloudSaves.connect")
                    },
                    !connected,
                    locked || !can_connect,
                    move |_, w, cx| {
                        if connected {
                            StorageSessions::disconnect(cx);
                        } else if cx
                            .global::<StorageSessions>()
                            .catalog
                            .as_ref()
                            .and_then(Catalog::selected)
                            .is_some_and(|p| p.destination == dest)
                        {
                            StorageSessions::run(
                                Change::Connect(dest.clone(), credentials::owner(w)),
                                cx,
                            );
                        }
                    },
                ))
                .child(action(
                    c,
                    "cloud-disable-settings",
                    t!("CloudSaves.disable"),
                    false,
                    locked,
                    move |_, _, cx| {
                        if let Some(mut catalog) = cx.global::<StorageSessions>().catalog.clone()
                            && catalog.select(None).is_ok()
                        {
                            StorageSessions::run(Change::Settings(catalog), cx);
                        }
                    },
                )),
        )
    }
}

impl Render for StorageSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = cx.global::<ThemeState>().colors(window.animation_time());
        let state = cx.global::<StorageSessions>();
        let transfer = operation_in_progress(cx);
        let locked = state.busy || transfer;
        let status = self.invalid.or(state.error).map(reason).or_else(|| {
            if transfer {
                Some(t!("CloudSaves.transfer_locked"))
            } else if state.busy {
                Some(t!("CloudSaves.working"))
            } else {
                None
            }
        });
        let mut pane = v_stack()
            .w_full()
            .max_w(px(860.))
            .min_w(px(0.))
            .gap(px(12.))
            .pb(px(18.))
            .text_color(c.text_primary)
            .text_size(px(13.))
            .child(
                div()
                    .text_color(c.text_secondary)
                    .child(t!("CloudSaves.settings_tip")),
            );
        if let Some(catalog) = &state.catalog {
            if let Some(draft) = &self.draft {
                pane = pane.child(self.form(&c, draft, locked, cx));
            } else {
                pane = pane
                    .child(self.selected(&c, state, locked, cx))
                    .child(
                        h_stack()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(heading(t!("CloudSaves.profiles")))
                            .child(action(
                                &c,
                                "cloud-add-store",
                                t!("CloudSaves.add"),
                                false,
                                locked || catalog.profiles.len() >= MAX_PROFILES,
                                cx.listener(|s, _, w, cx| s.open_form(None, w, cx)),
                            )),
                    )
                    .child(self.list(&c, catalog, locked, cx))
                    .when(!cfg!(any(windows, target_os = "linux")), |d| {
                        d.child(
                            div()
                                .text_color(c.text_secondary)
                                .child(t!("CloudSaves.folder_tip")),
                        )
                    });
            }
        } else if state.error.is_some() {
            pane = pane.child(action(
                &c,
                "cloud-reload-settings",
                t!("common.refresh"),
                false,
                locked,
                |_, _, cx| StorageSessions::run(Change::Load, cx),
            ));
        }
        pane = pane.when_some(status, |d, text| {
            d.child(
                div()
                    .text_size(px(12.))
                    .text_color(if self.invalid.is_some() || state.error.is_some() {
                        c.danger
                    } else {
                        c.text_secondary
                    })
                    .child(text),
            )
        });
        v_stack()
            .id("cloud-storage-settings")
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .overflow_y_scroll()
            .child(h_stack().w_full().flex_none().justify_center().child(pane))
    }
}
