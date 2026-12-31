//! One non-modal workbench per launcher. A document owns its own editor,
//! history, viewport and write targets; the activity rail never changes worlds.
use super::view::window_options;
use super::{
    layout::{IDE_ACTIVITY_WIDTH, IDE_CAPTION_WIDTH, IDE_DOCUMENT_HEIGHT},
    model::{Init, View},
    prelude::*,
};
use crate::ui::components::{button::command, icon::themed_icon, tooltip::Tooltip};
use bedrock_world::{BedrockGameMode, CreateOptions, FlatWorldPlan};

#[derive(Clone)]
struct StudioWindow {
    owner: WindowId,
    handle: AnyWindowHandle,
    studio: WeakEntity<Studio>,
}
impl Global for StudioWindow {}

pub(super) fn has_open_documents(cx: &App) -> bool {
    cx.try_global::<StudioWindow>().and_then(|w| w.studio.upgrade())
        .is_some_and(|studio| !studio.read(cx).worlds.is_empty())
}

#[cfg(windows)]
fn hwnd(window: &Window) -> Option<::windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(h) = HasWindowHandle::window_handle(window).ok()?.as_raw() else {
        return None;
    };
    Some(::windows::Win32::Foundation::HWND(h.hwnd.get() as *mut _))
}

#[cfg(windows)]
#[expect(unsafe_code, reason = "GPUI Windows has no owned-window option")]
fn bind_owner(window: &Window, owner: ::windows::Win32::Foundation::HWND) -> bool {
    use ::windows::Win32::UI::WindowsAndMessaging::{
        GW_OWNER, GWLP_HWNDPARENT, GetWindow, SetWindowLongPtrW,
    };
    let Some(child) = hwnd(window) else {
        return false;
    };
    if child == owner {
        return false;
    }
    // SAFETY: both top-level HWNDs belong to the same UI thread. This changes
    // ownership only; it does not reparent the editor into a WS_CHILD control.
    unsafe {
        SetWindowLongPtrW(child, GWLP_HWNDPARENT, owner.0 as isize);
        GetWindow(child, GW_OWNER).ok() == Some(owner)
    }
}

pub fn open(init: Option<Init>, launcher: &Window, cx: &mut App) {
    let owner = launcher.window_handle().window_id();
    if let Some(old) = cx
        .try_global::<StudioWindow>()
        .filter(|s| s.owner == owner)
        .cloned()
        && let Some(studio) = old.studio.upgrade()
        && cx
            .update_window(old.handle, |_, window, cx| {
                if window.is_minimized() {
                    window.restore_window();
                }
                window.activate_window();
                studio.update(cx, |s, cx| s.enter(init.clone(), window, cx));
            })
            .is_ok()
    {
        return;
    }
    #[cfg(windows)]
    let Some(owner_hwnd) = hwnd(launcher) else {
        return;
    };
    let options = window_options(cx, #[cfg(windows)] t!("MapStudio.title"));
    if let Err(error) = cx.open_window(options, move |window, cx| {
        #[cfg(windows)]
        if !bind_owner(window, owner_hwnd) {
            tracing::warn!("2D editor owner unavailable");
        }
        let host = cx.new(|cx| Studio::new(init, window, cx));
        cx.set_global(StudioWindow {
            owner,
            handle: window.window_handle(),
            studio: host.downgrade(),
        });
        let closing = host.clone();
        window.on_window_should_close(cx, move |window, cx| {
            closing.update(cx, |s, cx| s.close_window(window, cx))
        });
        window.activate_window();
        cx.new(|cx| crate::ui::runtime::root_view::RootView::new(host, window, cx))
    }) {
        tracing::error!(%error,"failed to open map workbench");
    }
}

const MAX_WORLDS: usize = 4;
struct Document {
    name: SharedString,
    path: PathBuf,
    view: Entity<View>,
}

pub(super) struct Studio {
    worlds: Vec<Document>,
    current: Option<usize>,
    blank: bool,
    creating: bool,
    fields: [Entity<InputState>; 5],
    output: Option<PathBuf>,
    busy: bool,
    error: Option<String>,
}

#[cfg(all(windows,debug_assertions))]
pub(super) fn native_material_fixture(path:PathBuf,window:&mut Window,cx:&mut App)->Entity<Studio>{
    let studio=cx.new(|cx|Studio::new(Some(Init{
        version:None,world_name:"2D material smoke".into(),world_path:path,initial_mode:RenderMode::SurfaceBlocks,
    }),window,cx));
    studio.update(cx,|studio,cx|{
        if let Some(document)=studio.worlds.first(){
            document.view.update(cx,|view,cx|{
                let selection=super::world3d::World3dSelection::from_corners(Dimension::Overworld,[2,-60,2],[5,-60,5]);
                view.set_selection_from_editor(Dimension::Overworld,Some(selection),cx);
            });
        }
    });
    studio
}

impl Studio {
    fn new(init: Option<Init>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let fields: [Entity<InputState>; 5] =
            ["", "0", "8", "8", "bedrock*1, dirt*2, grass_block*1"].map(|default| {
                cx.new(|cx| {
                    let mut input = InputState::new(window, cx);
                    input.set_value(SharedString::from(default), window, cx);
                    input
                })
            });
        for input in &fields {
            cx.subscribe(input, |s: &mut Studio, _source, event: &InputEvent, cx| {
                if s.current.is_none() && matches!(event, InputEvent::Change) {
                    s.error = None;
                    cx.notify()
                }
            })
            .detach();
        }
        let mut this = Self {
            worlds: vec![],
            current: None,
            blank: false,
            creating: false,
            fields,
            output: None,
            busy: false,
            error: None,
        };
        this.enter(init, window, cx);
        this
    }

    fn select(&mut self, target: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.current != target {
            if let Some(i) = self.current {
                self.worlds[i]
                    .view
                    .update(cx, |v, cx| v.set_document_active(false, cx));
            }
            self.current = target;
        }
        if let Some(i) = target {
            let doc = &self.worlds[i];
            window.set_title(t!("MapViewer.window_title", name = &doc.name).as_ref());
            doc.view.update(cx, |v, cx| {
                v.set_document_active(true, cx);
                v.map_focus_handle.focus(window, cx);
            });
        } else {
            self.blank = true;
            window.set_title(t!("MapStudio.title").as_ref());
        }
        cx.notify();
    }

    fn enter(&mut self, init: Option<Init>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(init) = init else {
            self.select(None, window, cx);
            return;
        };
        let key = path_key(&init.world_path);
        let index = if let Some(i) = self.worlds.iter().position(|d| path_key(&d.path) == key) {
            i
        } else {
            if self.worlds.len() >= MAX_WORLDS {
                toast::error(cx, t!("MapStudio.limit"));
                return;
            }
            let name = init.world_name.clone();
            let path = init.world_path.clone();
            let studio = cx.entity().downgrade();
            let view = cx.new(|cx| View::new(init, studio, window, cx));
            view.update(cx, |v, cx| v.spawn_viewport_watchdog(cx));
            self.worlds.push(Document { name, path, view });
            self.worlds.len() - 1
        };
        self.select(Some(index), window, cx);
    }

    fn close_tab(&mut self, id: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if let Some(i) = id {
            if self.worlds[i].view.read(cx).map_write_busy() {
                toast::error(cx, t!("MapStudio.wait"));
                return;
            }
            self.worlds
                .remove(i)
                .view
                .update(cx, |v, cx| v.release_window_resources(cx));
            self.current = match self.current {
                Some(active) if active == i => {
                    self.worlds.len().checked_sub(1).map(|last| i.min(last))
                }
                Some(active) if active > i => Some(active - 1),
                other => other,
            };
        } else {
            self.blank = false;
            if self.current.is_none() {
                self.current = self.worlds.len().checked_sub(1);
            }
        }
        self.select(self.current, window, cx);
    }

    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.busy || self.worlds.iter().any(|d| d.view.read(cx).map_write_busy()) {
            toast::error(cx, t!("MapStudio.wait"));
            return false;
        }
        Self::save_bounds(window);
        for doc in self.worlds.drain(..) {
            doc.view.update(cx, |v, cx| v.release_window_resources(cx));
        }
        window.remove_window();
        true
    }

    pub(super) fn tab_row(&self, c: &ThemeColors, width: f32, studio: WeakEntity<Self>) -> Div {
        let n = (self.worlds.len() + usize::from(self.blank)).max(1) as f32;
        let w = ((width - IDE_ACTIVITY_WIDTH - IDE_CAPTION_WIDTH - 248.) / n).clamp(62., 185.);
        let tab = |id: Option<usize>, name: SharedString, hint: String| {
            let active = self.current == id;
            let open = studio.clone();
            let close = studio.clone();
            let i = id.unwrap_or(MAX_WORLDS);
            let ink = if active {
                c.text_primary
            } else {
                c.text_secondary
            };
            let button = div()
                .id(("studio-tab", i))
                .h_full()
                .flex()
                .flex_1()
                .min_w(px(0.))
                .items_center()
                .window_control_area(WindowControlArea::Client)
                .pl(px(10.))
                .pr(px(3.))
                .gap(px(6.))
                .cursor_pointer()
                .when(w >= 100., |d| {
                    d.child(themed_icon(
                        if id.is_some() {
                            lucide_gpui::icon!(map)
                        } else {
                            lucide_gpui::icon!(file)
                        },
                        15.,
                        if active { c.accent } else { ink },
                    ))
                })
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(ink)
                        .child(name),
                )
                .on_click(move |_, window, cx| {
                    let _ = open.update(cx, |s, cx| s.select(id, window, cx));
                });
            div()
                .h_full()
                .w(px(w))
                .flex_none()
                .relative()
                .flex()
                .items_center()
                .border_r_1()
                .border_color(c.border)
                .when(active, |d| {
                    d.bg(c.paper).font_weight(FontWeight::MEDIUM).child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(2.))
                            .bg(c.accent),
                    )
                })
                .when(!active, |d| d.hover(|st| st.bg(c.surface_hover)))
                .child(Tooltip::new(hint).attach(button))
                .when(id.is_some() || !self.worlds.is_empty(), |d| {
                    d.child(
                        div()
                            .id(("close-world", i))
                            .window_control_area(WindowControlArea::Client)
                            .size(px(20.))
                            .mr(px(5.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .cursor_pointer()
                            .hover(|st| st.bg(c.surface_hover))
                            .child(themed_icon(lucide_gpui::icon!(x), 13., c.text_secondary))
                            .on_click(move |_, window, cx| {
                                let _ = close.update(cx, |s, cx| s.close_tab(id, window, cx));
                            }),
                    )
                })
        };
        let new = studio.clone();
        div()
            .h_full()
            .flex_none()
            .flex()
            .items_center()
            // A document strip owns the corner, even on a blank tab. Keep the
            // activity rail below it and align the separator with the rail edge.
            .child(
                div()
                    .w(px(IDE_ACTIVITY_WIDTH))
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_color(c.border)
                    .child(img("images/logo.png").size(px(20.)).object_fit(ObjectFit::Contain)),
            )
            .children(
                self.worlds
                    .iter()
                    .enumerate()
                    .map(|(i, d)| tab(Some(i), d.name.clone(), d.path.display().to_string())),
            )
            .when(self.blank, |d| {
                d.child(tab(
                    None,
                    t!("MapStudio.blank"),
                    t!("MapStudio.blurb").to_string(),
                ))
            })
            .child(
                Tooltip::new(t!("MapStudio.new_tab")).attach(
                    div()
                        .id("new-world-tab")
                        .window_control_area(WindowControlArea::Client)
                        .size(px(28.))
                        .ml(px(5.))
                        .flex()
                        .justify_center()
                        .items_center()
                        .cursor_pointer()
                        .rounded(px(5.))
                        .hover(|st| st.bg(c.surface_hover))
                        .child(themed_icon(lucide_gpui::icon!(plus), 16., c.text_primary))
                        .on_click(move |_, window, cx| {
                            let _ = new.update(cx, |s, cx| s.select(None, window, cx));
                        }),
                ),
            )
    }

    pub(super) fn caption_controls(
        c: &ThemeColors,
        window: &Window,
        studio: WeakEntity<Self>,
    ) -> Div {
        let control = |id: &'static str, path, closing: bool| {
            let mut ink = *c;
            let hover = if closing {
                ink.text_primary = c.danger;
                c.danger.alpha(0.13)
            } else {
                c.surface_hover
            };
            crate::ui::components::button::icon_action_with_hover(&ink, id, path, Some(hover))
                .size(px(30.))
                .w(px(36.))
                .rounded(px(6.))
                .border_color(transparent_black())
                .occlude()
                .window_control_area(WindowControlArea::Client)
        };
        let zoom = if window.is_maximized() {
            lucide_gpui::icon!(copy)
        } else {
            lucide_gpui::icon!(square)
        };
        div()
            .flex()
            .items_center()
            .flex_none()
            .w(px(IDE_CAPTION_WIDTH))
            .child(
                div()
                    .mx(px(8.))
                    .w(px(1.))
                    .h(px(16.))
                    .flex_none()
                    .bg(c.border),
            )
            .child(
                control("editor-minimize", lucide_gpui::icon!(minus), false)
                    .on_click(|_, window, _| window.minimize_window()),
            )
            .child(
                control("editor-maximize", zoom, false)
                    .on_click(|_, window, _| window.zoom_window()),
            )
            .child(
                control("editor-close", lucide_gpui::icon!(x), true).on_click(
                    move |_, window, cx| {
                        let _ = studio.update(cx, |s, cx| {
                            s.close_window(window, cx);
                        });
                    },
                ),
            )
    }

    // Both the document strip and Alt+F4 save the normal bounds and retire
    // viewport work. Window::remove_window alone bypasses CloseRequested.
    fn save_bounds(window: &Window) {
        let restored_bounds = window.window_bounds().bounds();
        let prefs = crate::core::ui_prefs::MapViewerWindowPrefs {
            width: restored_bounds.size.width / px(1.0),
            height: restored_bounds.size.height / px(1.0),
        };
        crate::core::ui_prefs::cache_map_viewer_window_prefs(prefs);
        if let Err(error) = crate::tasks::runtime::spawn_io(async move {
            let result = crate::tasks::runtime::blocking::run_io(move || {
                crate::core::ui_prefs::save_map_viewer_window_prefs(&prefs)
            })
            .await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(%error, "failed to save map viewer window size");
                }
                Err(error) => {
                    tracing::warn!(%error, "map viewer window size save worker failed");
                }
            }
        }) {
            tracing::warn!(%error, "failed to schedule map viewer window size save");
        }
    }

    fn pick(&mut self, output: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(dialog) = crate::utils::file_picker::prompt_for_directory_path(window) else {
            return;
        };
        self.busy = true;
        cx.spawn_in(window, async move |handle, cx| {
            let folder = dialog.await;
            let _ = handle.update_in(cx, |s, window, cx| {
                s.busy = false;
                if let Some(dir) = folder {
                    if output {
                        s.output = Some(dir);
                        s.error = None;
                    } else {
                        s.load(dir, None, window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load(
        &mut self,
        path: PathBuf,
        create: Option<NewWorld>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if self.worlds.len() >= MAX_WORLDS {
            self.error = Some(t!("MapStudio.limit").to_string());
            cx.notify();
            return;
        }
        self.error = None;
        self.busy = true;
        cx.notify();
        cx.spawn_in(window, async move |handle, cx| {
            let result =
                crate::tasks::runtime::blocking::run_io(move || open_folder(&path, create))
                    .await
                    .unwrap_or_else(|err| Err(err.to_string()));
            let _ = handle.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(init) => {
                        this.creating = false;
                        this.blank = false;
                        this.output = None;
                        this.enter(Some(init), window, cx);
                    }
                    Err(err) => this.error = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn new_world(&self, cx: &App) -> Result<NewWorld, SharedString> {
        let text = |i: usize| self.fields[i].read(cx).value().trim().to_owned();
        let name = text(0);
        if !valid_name(&name) {
            return Err(t!("MapStudio.bad_name"));
        }
        let seed = text(1)
            .parse::<i64>()
            .map_err(|_| t!("MapStudio.bad_seed"))?;
        let plan = FlatWorldPlan::parse(
            text(2).parse().unwrap_or_default(),
            text(3).parse().unwrap_or_default(),
            &text(4),
        )
        .map_err(|err| SharedString::from(err.to_string()))?;
        Ok(NewWorld { name, seed, plan })
    }

    fn create_panel(&self, c: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let field = |i: usize, label: SharedString| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.))
                .gap(px(5.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(c.text_secondary)
                        .child(label),
                )
                .child(
                    Input::new(&self.fields[i])
                        .w_full()
                        .h(px(36.))
                        .cleanable(false),
                )
        };
        let grid = div().flex().w_full().gap(px(14.));
        let plan = self.new_world(cx);
        let info = match &plan {
            Ok(spec) => {
                let (chunks, blocks, y) = spec.plan.dimensions();
                t!("MapStudio.summary", chunks = chunks, blocks = blocks, y = y)
            }
            Err(err) => err.clone(),
        };
        let path = self
            .output
            .as_ref()
            .map(|root| match &plan {
                Ok(s) => root.join(&s.name).to_string_lossy().into_owned(),
                Err(_) => root.to_string_lossy().into_owned(),
            })
            .unwrap_or_else(|| t!("MapStudio.destination").to_string());
        let enabled = self.output.is_some() && plan.is_ok() && !self.busy;
        div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(720.))
            .gap(px(15.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("MapStudio.create")),
                    )
                    .child(
                        command(c, "map-back", false)
                            .child(t!("common.back"))
                            .on_click(cx.listener(|s, _, _, cx| {
                                if !s.busy {
                                    s.creating = false;
                                    s.error = None;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                grid.child(field(0, t!("Import.mapName")))
                    .child(field(1, t!("MapStudio.seed"))),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(c.border)
                    .pt(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("MapStudio.developer")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(c.text_secondary)
                            .child(t!("MapStudio.format")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .w_full()
                    .gap(px(14.))
                    .child(field(2, t!("MapStudio.width")))
                    .child(field(3, t!("MapStudio.depth"))),
            )
            .child(field(4, t!("MapStudio.layers")))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(c.text_secondary)
                    .child(t!("MapStudio.example")),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(info),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .border_t_1()
                    .border_color(c.border)
                    .pt(px(14.))
                    .child(
                        command(c, "map-where", false)
                            .child(t!("MapStudio.choose"))
                            .on_click(cx.listener(|s, _, window, cx| {
                                s.pick(true, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .flex_1()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(c.text_secondary)
                            .child(path),
                    )
                    .child(
                        command(c, "map-create", true)
                            .child(t!("MapStudio.commit"))
                            .when(!enabled, |d| d.opacity(0.45).cursor_default())
                            .when(enabled, |d| {
                                d.on_click(cx.listener(|s, _, window, cx| {
                                    if let Some(root) = s.output.clone()
                                        && let Ok(spec) = s.new_world(cx)
                                    {
                                        s.load(root.join(&spec.name), Some(spec), window, cx);
                                    }
                                }))
                            }),
                    ),
            )
    }

    fn blank_panel(&self, c: &ThemeColors, cx: &mut Context<Self>) -> Div {
        let pick = command(c, "map-open", true)
            .child(themed_icon(
                lucide_gpui::icon!(folder_open),
                16.,
                c.btn_primary_text,
            ))
            .child(t!("MapStudio.open"))
            .on_click(cx.listener(|s, _, window, cx| {
                s.pick(false, window, cx);
            }));
        let create = command(c, "map-new", false)
            .child(themed_icon(lucide_gpui::icon!(plus), 16., c.text_primary))
            .child(t!("MapStudio.create"))
            .on_click(cx.listener(|s, _, _, cx| {
                if !s.busy {
                    s.creating = true;
                    s.error = None;
                    cx.notify();
                }
            }));
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.))
            .pt(px(42.))
            .child(themed_icon(lucide_gpui::icon!(map), 44., c.text_secondary))
            .child(
                div()
                    .text_size(px(23.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t!("MapStudio.title")),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(c.text_secondary)
                    .child(t!("MapStudio.hint")),
            )
            .child(
                div()
                    .flex()
                    .pt(px(10.))
                    .gap(px(10.))
                    .child(pick)
                    .child(create),
            )
    }
}

fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\");
    if cfg!(windows) {
        text.trim_start_matches(r"\\?\")
            .trim_end_matches('\\')
            .to_lowercase()
    } else {
        path.to_string_lossy().into_owned()
    }
}

impl Render for Studio {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Winit can deliver Alt+F4 as a key event instead of CloseRequested,
        // including when a canvas or an input owns the keyboard focus.
        let root = div().relative().size_full().when(cfg!(windows), |d| {
            d.capture_key_down(cx.listener(|s, event: &gpui::KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if key.key == "f4" && key.modifiers.alt && !key.modifiers.control
                    && !key.modifiers.shift && !event.is_held
                {
                    cx.stop_propagation();
                    s.close_window(window, cx);
                }
            }))
        });
        if let Some(i) = self.current {
            return root.child(self.worlds[i].view.clone())
                .child(toast::window_layer(window, cx)).into_any_element();
        }
        let c = cx.global::<ThemeState>().colors(window.animation_time());
        let weak = cx.entity().downgrade();
        let bar = div()
            .flex()
            .items_center()
            .h(px(IDE_DOCUMENT_HEIGHT))
            .flex_none()
            .border_b_1()
            .border_color(c.border)
            .bg(c.surface)
            .pr(px(6.))
            .when(cfg!(windows), |d| {
                d.window_control_area(WindowControlArea::Drag)
            })
            .child(self.tab_row(&c, window.viewport_size().width / px(1.), weak.clone()))
            .child(div().flex_1())
            .when(cfg!(windows), |d| {
                d.child(Self::caption_controls(&c, window, weak))
            });
        let page = if self.creating {
            self.create_panel(&c, cx)
        } else {
            self.blank_panel(&c, cx)
        };
        let padding = if self.creating {
            24.
        } else {
            (window.viewport_size().height / px(1.) * 0.22).max(36.)
        };
        root.flex()
            .flex_col()
            .bg(c.paper)
            .text_color(c.text_primary)
            .text_size(px(14.))
            .child(bar)
            .child(
                div()
                    .id("map-studio-start")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .on_drop(cx.listener(|s, paths: &ExternalPaths, window, cx| {
                        if !s.creating
                            && let [path] = paths.paths()
                        {
                            s.load(path.clone(), None, window, cx);
                        }
                        cx.stop_propagation();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .px(px(28.))
                            .pt(px(padding))
                            .pb(px(32.))
                            .gap(px(12.))
                            .child(page)
                            .when(self.busy, |d| {
                                d.child(
                                    div()
                                        .text_color(c.text_secondary)
                                        .child(t!("MapStudio.wait")),
                                )
                            })
                            .when_some(self.error.as_ref(), |d, e| {
                                d.child(div().max_w(px(720.)).text_color(c.danger).child(e.clone()))
                            }),
                    ),
            )
            .child(toast::window_layer(window, cx))
            .into_any_element()
    }
}

struct NewWorld {
    name: String,
    seed: i64,
    plan: FlatWorldPlan,
}

fn valid_name(s: &str) -> bool {
    let stem = s
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !s.is_empty()
        && s.chars().count() <= 80
        && !s.starts_with('.')
        && !s.ends_with(['.', ' '])
        && !s
            .chars()
            .any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|x| x.len() == 1 && x.as_bytes()[0].is_ascii_digit())
        })
}

fn open_folder(path: &Path, create: Option<NewWorld>) -> Result<Init, String> {
    if let Some(spec) = create {
        let mut options = CreateOptions::new(&spec.name, spec.seed);
        options.game_mode = BedrockGameMode::Creative;
        spec.plan
            .create_new(path, options)
            .map_err(|e| e.to_string())?;
    }
    let level = path.join("level.dat");
    if !level.is_file()
        || !path.join("db/CURRENT").is_file()
        || level
            .metadata()
            .map_or(true, |m| m.len() > 16 * 1024 * 1024)
    {
        return Err("Bedrock: level.dat + db/CURRENT".to_owned());
    }
    let world = bedrock_world::World::open(
        path,
        bedrock_world::OpenOptions {
            read_only: true,
            ..Default::default()
        },
    )
    .map_err(|err| err.to_string())?;
    let dat = world.read_level_dat().map_err(|e| e.to_string())?;
    let bedrock_world::NbtTag::Compound(root) = dat.root else {
        return Err("level.dat: NBT".to_owned());
    };
    let name = match root.get("LevelName") {
        Some(bedrock_world::NbtTag::String(name)) if !name.trim().is_empty() => name.clone(),
        _ => path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
    };
    Ok(Init {
        version: None,
        world_path: path.into(),
        world_name: name.into(),
        initial_mode: RenderMode::SurfaceBlocks,
    })
}

#[cfg(test)]
mod tests {
    use super::valid_name;
    #[test]
    fn new_world_names_are_single_safe_segments() {
        for bad in [
            "",
            "..",
            "../server",
            "minecraft/world",
            "CON.txt",
            "com1",
            "d:",
            "NUL",
            "world.",
            "x\0y",
            "folder\\db",
        ] {
            assert!(!valid_name(bad));
        }
        assert!(valid_name("空岛 01"));
    }
}
