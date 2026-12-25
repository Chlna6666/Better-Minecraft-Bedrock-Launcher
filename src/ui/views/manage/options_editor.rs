use super::*;
use crate::core::minecraft::{
    options::{
        self, Document, Error, Target,
        schema::{Field, Group, Kind, Version},
    },
    player_directory,
};
use crate::tasks::runtime::blocking::run_io;
use crate::ui::components::{
    code_editor::{CodeEditor, CodeEditorState},
    scroll::Scrollbar,
    toggle_switch::ToggleSwitch,
};

pub(super) struct Editor {
    owner: WeakEntity<ManagePageView>,
    instance: SharedString,
    target: Target,
    scope: SharedString,
    typed_keys: HashSet<&'static str>,
    other: bool,
    other_key: Option<SharedString>,
    limit: usize,
    words: options::vocabulary::Vocabulary,
    doc: Option<Document>,
    draft: SharedString,
    code: Entity<CodeEditorState>,
    input: Entity<InputState>,
    search: Entity<InputState>,
    list_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
    selected: Option<&'static Field>,
    raw: bool,
    busy: bool,
    discard: bool,
    message: Option<SharedString>,
    _subs: Vec<Subscription>,
}
fn field_label(f: &Field, words: &options::vocabulary::Vocabulary, cx: &App) -> SharedString {
    if let Some(label) = words.labels.get(f.key) {
        return label.clone().into();
    }
    cx.global::<I18n>()
        .lookup(&format!("GameOptions.field.{}", f.key))
        .unwrap_or_else(|| f.key.into())
}
fn group_label(g: Group) -> SharedString {
    match g {
        Group::Video => t!("GameOptions.video"),
        Group::Interface => t!("GameOptions.interface"),
        Group::Audio => t!("GameOptions.audio"),
        Group::Input => t!("GameOptions.input"),
    }
}
fn reason(e: Error) -> SharedString {
    match e {
        Error::Missing => t!("GameOptions.missing"),
        Error::Unsafe => t!("GameOptions.unsafe"),
        Error::Busy => t!("GameOptions.busy"),
        Error::Changed => t!("GameOptions.conflict"),
        Error::Encoding => t!("GameOptions.encoding"),
        Error::Storage => t!("GameOptions.storage"),
        Error::Invalid(n) => t!("GameOptions.invalid", line = &n.to_string()),
        Error::Protected(n) => t!("GameOptions.protected", line = &n.to_string()),
        Error::Duplicate(n) => t!("GameOptions.duplicate", line = &n.to_string()),
    }
}
impl ManagePageView {
    pub(super) fn open_options(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.global::<ManagePageState>();
        let Some(ver) = state.selected() else { return };
        let Some(root) = self.game_root.clone() else {
            toast::error(cx, t!("GameOptions.missing"));
            return;
        };
        let (folder, scope) = if ver.is_gdk() {
            let Some(user) = state
                .selected_gdk_user
                .as_ref()
                .and_then(|id| state.gdk_users.iter().find(|u| &u.folder_name == id))
            else {
                toast::error(cx, t!("GameOptions.select"));
                return;
            };
            let index = crate::ui::components::gdk_player::index(cx);
            if player_directory::is_shared(&user.folder_name)
                || matches!(
                    index.map_or_else(
                        || user.directory_evidence.identity(),
                        |x| x.resolve(user.directory_evidence)
                    ),
                    player_directory::Identity::Conflict
                )
            {
                toast::error(cx, t!("GameOptions.unsafe"));
                return;
            }
            (
                Some(user.folder_name.to_string()),
                crate::ui::components::gdk_player::directory(
                    index,
                    &user.folder_name,
                    user.directory_evidence,
                )
                .compact(),
            )
        } else {
            (None, t!("GameOptions.uwp"))
        };
        let version = if ver.manifest_version.is_empty() {
            &ver.version
        } else {
            &ver.manifest_version
        };
        let target = Target {
            root,
            user: folder,
            version: Version::parse(version),
        };
        let label = format!("{}   ·   {}   ·   options.txt", scope, version).into();
        let instance = ver.path.clone();
        let owner = cx.entity().downgrade();
        self.options_editor = Some(cx.new(|cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            let search = cx.new(|cx| {
                let mut s = InputState::new(window, cx);
                s.set_placeholder(t!("GameOptions.search"), cx);
                s
            });
            let code = cx.new(|cx| {
                let mut s = CodeEditorState::new(cx);
                s.set_language(CodeEditorLanguage::PlainText, cx);
                s
            });
            let subs = vec![
                cx.subscribe(&search, |s: &mut Editor, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        s.limit = 40;
                        s.list_scroll.set_offset(point(px(0.), px(0.)));
                        cx.notify()
                    }
                }),
                cx.subscribe(
                    &input,
                    |this: &mut Editor, input, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) && !this.raw && !this.busy {
                            let v = input.read(cx).value();
                            this.update_value(v.as_ref(), cx);
                        }
                    },
                ),
                cx.subscribe(
                    &code,
                    |this: &mut Editor, code, event: &CodeEditorEvent, cx| {
                        if this.raw && !this.busy {
                            match event {
                                CodeEditorEvent::Change => {
                                    this.draft = code.read(cx).value();
                                    this.message = None;
                                    this.discard = false;
                                    cx.notify()
                                }
                                CodeEditorEvent::SaveRequested => this.save(cx),
                                _ => {}
                            }
                        }
                    },
                ),
            ];
            let mut ed = Editor {
                owner,
                instance,
                target,
                scope: label,
                typed_keys: HashSet::new(),
                other: false,
                other_key: None,
                limit: 40,
                words: Default::default(),
                doc: None,
                draft: "".into(),
                code,
                input,
                search,
                list_scroll: ScrollHandle::new(),
                detail_scroll: ScrollHandle::new(),
                selected: None,
                raw: false,
                busy: false,
                discard: false,
                message: None,
                _subs: subs,
            };
            ed.reload(cx);
            ed
        }));
        cx.notify()
    }
}
impl Editor {
    fn matches(&self, cx: &App) -> bool {
        let state = cx.global::<ManagePageState>();
        let Some(o) = self.owner.upgrade() else {
            return false;
        };
        o.read(cx).game_root.as_ref() == Some(&self.target.root)
            && state.selected().is_some_and(|v| v.path == self.instance)
            && (!state.selected().unwrap().is_gdk()
                || state.selected_gdk_user.as_deref() == self.target.user.as_deref())
    }
    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let target = self.target.clone();
        let instance = std::path::PathBuf::from(self.instance.as_ref());
        let locale = cx.global::<I18n>().locale().code().to_owned();
        cx.spawn(async move |this, cx| {
            let result = run_io(move || {
                options::load(target)
                    .map(|doc| (doc, options::vocabulary::load(&instance, &locale)))
            })
            .await;
            let _ = this.update(cx, |s, cx| {
                s.busy = false;
                match result {
                    Ok(Ok((doc, words))) => {
                        s.typed_keys = options::fields(&doc.original, doc.target.version)
                            .into_iter()
                            .filter(|(f, v)| f.kind.valid(v))
                            .map(|(f, _)| f.key)
                            .collect();
                        s.words = words;
                        s.draft = doc.original.to_string().into();
                        s.doc = Some(doc);
                        s.message = None;
                        s.discard = false;
                        s.synchronize(cx)
                    }
                    Ok(Err(e)) => s.message = Some(reason(e)),
                    Err(_) => s.message = Some(reason(Error::Storage)),
                };
                cx.notify()
            });
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }
    fn synchronize(&mut self, cx: &mut Context<Self>) {
        if self.raw {
            self.code
                .update(cx, |s, cx| s.set_value(self.draft.clone(), cx))
        } else if self.other {
            let rows = options::other_rows(&self.draft, &self.typed_keys);
            let select = rows
                .iter()
                .find(|row| self.other_key.as_deref() == Some(row.0))
                .or(rows.first())
                .copied();
            self.other_key = select.map(|row| SharedString::from(row.0.to_owned()));
            let value = select.map(|r| r.1.to_owned()).unwrap_or_default();
            self.input.update(cx, |s, cx| s.set_text(value, cx));
        } else {
            let all: Vec<_> = options::fields(&self.draft, self.target.version)
                .into_iter()
                .filter(|(f, _)| self.typed_keys.contains(f.key))
                .collect();
            let chosen = all
                .iter()
                .find(|(f, _)| self.selected.is_some_and(|p| p.key == f.key))
                .or(all.first())
                .copied();
            self.selected = chosen.map(|i| i.0);
            self.input.update(cx, |s, cx| {
                s.set_text(chosen.map(|i| i.1.to_owned()).unwrap_or_default(), cx)
            });
        }
    }
    fn update_value(&mut self, v: &str, cx: &mut Context<Self>) {
        let key = if self.other {
            self.other_key.as_deref()
        } else {
            self.selected.map(|f| f.key)
        };
        if let Some(k) = key
            && let Some(s) = options::replace(&self.draft, k, v)
        {
            self.draft = s.into();
            self.message = None;
            self.discard = false;
            cx.notify()
        }
    }
    fn dirty(&self) -> bool {
        self.doc
            .as_ref()
            .is_some_and(|d| d.original.as_ref() != self.draft.as_ref())
    }
    fn close(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.dirty() && !self.discard {
            self.message = Some(t!("GameOptions.discard"));
            self.discard = true;
            cx.notify();
            return;
        }
        let _ = self.owner.update(cx, |s, cx| {
            s.options_editor = None;
            cx.notify()
        });
    }
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.dirty() {
            return;
        }
        if !self.matches(cx) {
            self.message = Some(reason(Error::Changed));
            cx.notify();
            return;
        }
        let Some(mut d) = self.doc.clone() else {
            return;
        };
        if !self.words.languages.is_empty()
            && let Some((_, lang)) = options::fields(&self.draft, self.target.version)
                .into_iter()
                .find(|(f, _)| f.key == "game_language")
            && !lang.is_empty()
            && !self.words.languages.iter().any(|l| l == lang)
            && !options::fields(&d.original, self.target.version)
                .iter()
                .any(|(f, v)| f.key == "game_language" && *v == lang)
        {
            self.message = Some(t!("GameOptions.bad_value"));
            cx.notify();
            return;
        }
        if let Err(e) = options::validate(&d, &self.draft) {
            self.message = Some(reason(e));
            cx.notify();
            return;
        }
        let text = self.draft.to_string();
        self.busy = true;
        self.discard = false;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let saved = run_io(move || {
                options::save(&d, &text)?;
                d.original = Arc::from(text);
                Ok::<_, Error>(d)
            })
            .await;
            let _ = this.update(cx, |s, cx| {
                s.busy = false;
                match saved {
                    Ok(Ok(d)) => {
                        s.doc = Some(d);
                        s.message = Some(t!("GameOptions.saved"))
                    }
                    Ok(Err(e)) => s.message = Some(reason(e)),
                    Err(_) => s.message = Some(reason(Error::Storage)),
                }
                cx.notify()
            });
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }
    fn switch(&mut self, raw: bool, cx: &mut Context<Self>) {
        if self.busy || self.raw == raw {
            return;
        }
        self.raw = raw;
        self.synchronize(cx);
        cx.notify()
    }
    fn visual(&self, c: &ThemeColors, cx: &mut Context<Self>) -> AnyElement {
        let q = self.search.read(cx).value().trim().to_lowercase();
        let mut last = None;
        let mut list = v_stack().gap(px(2.));
        let mut known = options::fields(&self.draft, self.target.version);
        known.sort_by_key(|(f, _)| f.group as u8);
        if !self.other {
            for (f, v) in known {
                if !self.typed_keys.contains(f.key) {
                    continue;
                }
                let name = field_label(f, &self.words, cx);
                if !q.is_empty()
                    && !name.to_lowercase().contains(&q)
                    && !f.key.to_lowercase().contains(&q)
                {
                    continue;
                }
                if last != Some(f.group) {
                    last = Some(f.group);
                    list = list.child(
                        div()
                            .mt(px(8.))
                            .px(px(8.))
                            .text_size(px(12.))
                            .text_color(c.text_secondary)
                            .child(group_label(f.group)),
                    )
                }
                let active = self.selected.is_some_and(|s| s.key == f.key);
                let brief = v.to_string();
                list = list.child(
                    div()
                        .id(f.key)
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .when(active, |d| d.bg(c.surface_hover))
                        .hover(|s| s.bg(c.surface_hover))
                        .child(
                            h_stack()
                                .justify_between()
                                .gap(px(6.))
                                .child(div().min_w(px(0.)).truncate().child(name))
                                .child(
                                    div()
                                        .text_color(c.text_secondary)
                                        .max_w(px(55.))
                                        .truncate()
                                        .child(brief),
                                ),
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.selected = Some(f);
                            s.detail_scroll.set_offset(point(px(0.), px(0.)));
                            s.synchronize(cx);
                            cx.notify()
                        })),
                );
            }
        } else {
            let candidates = options::other_rows(&self.draft, &self.typed_keys);
            let rows: Vec<_> = candidates
                .into_iter()
                .filter(|(k, _)| k.to_lowercase().contains(&q))
                .collect();
            let mut group = "";
            for (key, _) in rows.iter().copied().take(self.limit) {
                let prefix = key.split_once('_').map_or("·", |p| p.0);
                if prefix != group {
                    group = prefix;
                    list = list.child(
                        div()
                            .pt(px(7.))
                            .px(px(8.))
                            .text_color(c.text_secondary)
                            .text_size(px(12.))
                            .child(prefix.to_owned()),
                    );
                }
                let owned: SharedString = key.to_owned().into();
                let active = self.other_key.as_ref() == Some(&owned);
                list = list.child(
                    div()
                        .id(SharedString::from(format!("options-other-{key}")))
                        .py(px(5.))
                        .px(px(8.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .when(active, |d| d.bg(c.surface_hover))
                        .hover(|s| s.bg(c.surface_hover))
                        .child(div().truncate().child(owned.clone()))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.other_key = Some(owned.clone());
                            s.detail_scroll.set_offset(point(px(0.), px(0.)));
                            s.synchronize(cx);
                            cx.notify()
                        })),
                );
            }
            if rows.is_empty() {
                list = list.child(t!("GameOptions.other_empty"));
            }
            if rows.len() > self.limit {
                list = list.child(
                    ghost_button(c, "options-more-rows", t!("GameOptions.more")).on_click(
                        cx.listener(|s, _, _, cx| {
                            s.limit += 40;
                            cx.notify()
                        }),
                    ),
                );
            }
        }
        let mut detail = v_stack()
            .w_full()
            .min_w(px(0.))
            .gap(px(10.))
            .pl(px(6.))
            .pt(px(10.))
            .pb(px(8.));
        if self.other {
            if let Some(key) = &self.other_key {
                detail = detail
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(key.clone()),
                    )
                    .child(Input::new(&self.input).w_full())
                    .child(
                        div()
                            .text_color(c.text_secondary)
                            .text_size(px(12.))
                            .child(t!("GameOptions.other_hint")),
                    );
            }
        } else if let Some(f) = self.selected {
            let value = self.input.read(cx).value();
            let valid = f.kind.valid(&value);
            detail = detail
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(field_label(f, &self.words, cx)),
                )
                .child(div().text_color(c.text_secondary).child(f.key));
            let ctrl = match f.kind {
                Kind::Flag => {
                    let view = cx.entity().downgrade();
                    ToggleSwitch::new("game-opts-toggle", c, value.as_ref() == "1", move |cx| {
                        let _ = view.update(cx, |s, cx| {
                            let val = if s.input.read(cx).value().as_ref() == "1" {
                                "0"
                            } else {
                                "1"
                            };
                            s.update_value(val, cx);
                            s.input.update(cx, |i, cx| i.set_text(val, cx));
                        });
                    })
                    .into_any_element()
                }
                Kind::Choice(items) => {
                    let index = items.iter().position(|x| *x == value.as_ref());
                    let view = cx.entity().downgrade();
                    let name = |v: &str| -> SharedString {
                        if f.key == "graphics_mode" {
                            let term = match v {
                                "0" => "graphics_mode.0",
                                "1" => "graphics_mode.1",
                                "2" => "graphics_mode.2",
                                "3" => "graphics_mode.3",
                                _ => "",
                            };
                            if let Some(label) = self.words.labels.get(term) {
                                return label.clone().into();
                            }
                        }
                        let mapped = match f.key {
                            "shadow_quality" | "cloud_quality" => {
                                ["low", "medium", "high", "ultra"]
                                    .get(v.parse::<usize>().unwrap_or(usize::MAX))
                                    .copied()
                            }
                            "volumetric_fog_quality" | "reflections_quality" => {
                                ["off", "low", "medium", "high", "ultra"]
                                    .get(v.parse::<usize>().unwrap_or(usize::MAX))
                                    .copied()
                            }
                            "graphics_quality_preset_mode" => ["perf", "visuals", "custom"]
                                .get(v.parse::<usize>().unwrap_or(usize::MAX))
                                .copied(),
                            "block_light_quality" => ["standard", "vol", "point", "point", "point"]
                                .get(v.parse::<usize>().unwrap_or(usize::MAX))
                                .copied(),
                            "upscaling_mode" if v == "1" => Some("bilinear"),
                            _ => None,
                        };
                        if let Some(term) = mapped {
                            let label = cx
                                .global::<I18n>()
                                .lookup(&format!("GameOptions.{term}"))
                                .unwrap_or_else(|| v.to_owned().into());
                            if f.key == "block_light_quality" && (v == "3" || v == "4") {
                                format!("{}{}", label, if v == "3" { "+" } else { "++" }).into()
                            } else {
                                label
                            }
                        } else if f.key == "upscaling_mode" && v == "0" {
                            "TAAU".into()
                        } else if f.key == "graphics_mode" {
                            match v {
                                "0" => t!("GameOptions.gfxmode0"),
                                "1" => t!("GameOptions.gfxmode1"),
                                "2" => t!("GameOptions.gfxmode2"),
                                "3" => t!("GameOptions.gfxmode3"),
                                _ => v.to_owned().into(),
                            }
                        } else if f.key == "gfx_ui_profile" {
                            if v == "0" {
                                t!("GameOptions.classic")
                            } else {
                                t!("GameOptions.pocket")
                            }
                        } else {
                            v.to_owned().into()
                        }
                    };
                    Dropdown::new(
                        "game-opts-enum",
                        c,
                        px(160.),
                        index
                            .map(|i| name(items[i]))
                            .unwrap_or_else(|| value.clone()),
                        items
                            .iter()
                            .map(|i| DropdownOption {
                                label: name(i),
                                detail: None,
                            })
                            .collect(),
                        index.unwrap_or(usize::MAX),
                        true,
                        move |i, _, cx| {
                            if let Some(v) = items.get(i) {
                                let _ = view.update(cx, |s, cx| {
                                    s.update_value(v, cx);
                                    s.input.update(cx, |x, cx| x.set_text(*v, cx));
                                });
                            }
                        },
                    )
                    .into_any_element()
                }
                Kind::Lang if !self.words.languages.is_empty() => {
                    let mut langs = vec![String::new()];
                    langs.extend(self.words.languages.clone());
                    let index = langs
                        .iter()
                        .position(|x| x.as_str() == value.as_ref())
                        .unwrap_or(usize::MAX);
                    let names = langs
                        .iter()
                        .map(|s| DropdownOption {
                            label: if s.is_empty() {
                                t!("GameOptions.system_lang")
                            } else {
                                s.clone().into()
                            },
                            detail: None,
                        })
                        .collect();
                    let view = cx.entity().downgrade();
                    Dropdown::new(
                        "game-opts-language",
                        c,
                        px(160.),
                        if value.is_empty() {
                            t!("GameOptions.system_lang")
                        } else {
                            value.clone()
                        },
                        names,
                        index,
                        true,
                        move |i, _, cx| {
                            if let Some(v) = langs.get(i) {
                                let _ = view.update(cx, |s, cx| {
                                    s.update_value(v, cx);
                                    s.input.update(cx, |x, cx| x.set_text(v.clone(), cx));
                                });
                            }
                        },
                    )
                    .into_any_element()
                }
                _ => Input::new(&self.input).w_full().into_any_element(),
            };
            let hint: SharedString = match f.kind {
                _ if f.key == "graphics_api" => t!("GameOptions.api_hint"),
                _ if f.key == "gfx_max_framerate" => t!("GameOptions.fps_hint"),
                Kind::Flag => t!("GameOptions.boolean"),
                Kind::Choice(_) => t!("GameOptions.enumeration"),
                Kind::Lang => t!("GameOptions.language_hint"),
                Kind::Unit => "0.0 … 1.0".into(),
                Kind::Calibration => "0.25 … 1.5".into(),
                Kind::Range(a, b) => format!("{a} … {b}").into(),
                Kind::Int(a, b) if b != i32::MAX => format!("{a} … {b}").into(),
                Kind::Int(_, _) => t!("GameOptions.integer"),
            };
            detail = detail
                .child(ctrl)
                .child(
                    div()
                        .text_color(c.text_secondary)
                        .text_size(px(12.))
                        .child(hint),
                )
                .when(!valid, |d| d.child(t!("GameOptions.bad_value")));
        } else {
            detail = detail.child(t!("GameOptions.no_known"));
        }
        h_stack()
            .size_full()
            .min_h(px(0.))
            .items_start()
            .gap(px(12.))
            .child(
                v_stack()
                    .w(relative(0.46))
                    .h_full()
                    .min_h(px(0.))
                    .gap(px(6.))
                    .child(
                        h_stack()
                            .gap(px(3.))
                            .child(
                                ghost_button(c, "opts-verified", t!("GameOptions.catalog"))
                                    .when(!self.other, |b| b.bg(c.surface_hover))
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        if s.other != false {
                                            s.other = false;
                                            s.limit = 40;
                                            s.list_scroll.set_offset(point(px(0.), px(0.)));
                                            s.detail_scroll.set_offset(point(px(0.), px(0.)));
                                            s.synchronize(cx);
                                        }
                                        cx.notify()
                                    })),
                            )
                            .child(
                                ghost_button(c, "opts-other", t!("GameOptions.other"))
                                    .when(self.other, |b| b.bg(c.surface_hover))
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        if s.other != true {
                                            s.other = true;
                                            s.limit = 40;
                                            s.list_scroll.set_offset(point(px(0.), px(0.)));
                                            s.detail_scroll.set_offset(point(px(0.), px(0.)));
                                            s.synchronize(cx);
                                        }
                                        cx.notify()
                                    })),
                            ),
                    )
                    .child(Input::new(&self.search).w_full().cleanable(true))
                    .child(
                        h_stack()
                            .w_full()
                            .flex_1()
                            .min_h(px(0.))
                            // Reserve a real gutter: the scrollbar must never paint over field values.
                            .child(
                                div()
                                    .id("game-opts-list")
                                    .flex_1()
                                    .min_w(px(0.))
                                    .h_full()
                                    .pr(px(4.))
                                    .overflow_y_scroll()
                                    .track_scroll(&self.list_scroll)
                                    .child(list),
                            )
                            .child(
                                Scrollbar::new("game-opts-scrollbar", &self.list_scroll, c)
                                    .thumb_only(),
                            ),
                    ),
            )
            .child(
                h_stack()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .child(
                        div()
                            .id("game-opts-detail")
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .pr(px(4.))
                            .overflow_y_scroll()
                            .track_scroll(&self.detail_scroll)
                            .child(detail),
                    )
                    .child(
                        Scrollbar::new("game-opts-detail-scrollbar", &self.detail_scroll, c)
                            .thumb_only(),
                    ),
            )
            .into_any_element()
    }
}
impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = cx.global::<ThemeState>().colors(window.animation_time());
        let loaded = self.doc.is_some();
        let body = if self.busy {
            div().child(t!("GameOptions.working")).into_any_element()
        } else if !loaded {
            div().into_any_element()
        } else if self.raw {
            CodeEditor::new(&self.code, &c)
                .w_full()
                .h_full()
                .into_any_element()
        } else {
            self.visual(&c, cx)
        };
        let actions = h_stack()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(12.))
                    .text_color(c.text_secondary)
                    .child(
                        self.message
                            .clone()
                            .unwrap_or_else(|| t!("GameOptions.footer")),
                    ),
            )
            .child(
                ghost_button(
                    &c,
                    "opts-close",
                    if self.discard {
                        t!("GameOptions.discard_action")
                    } else {
                        t!("common.close")
                    },
                )
                .on_click(cx.listener(|s, _, _, cx| s.close(cx))),
            )
            .child(
                primary_button(&c.system_actions(), "opts-save", t!("common.save"))
                    .opacity(if self.dirty() && !self.busy { 1. } else { 0.45 })
                    .on_click(cx.listener(|s, _, _, cx| s.save(cx))),
            );
        v_stack()
            .w_full()
            .h_full()
            .max_w(px(860.))
            .max_h(px(590.))
            .min_h(px(0.))
            .rounded(px(18.))
            .border_1()
            .border_color(c.border)
            .bg(c.paper)
            .text_color(c.text_primary)
            .text_size(px(14.))
            .p(px(18.))
            .gap(px(12.))
            .child(
                h_stack()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        v_stack()
                            .min_w(px(0.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(19.))
                                    .child(t!("GameOptions.title")),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_color(c.text_secondary)
                                    .text_size(px(12.))
                                    .child(self.scope.clone()),
                            ),
                    )
                    .child(
                        h_stack()
                            .gap(px(3.))
                            .child(
                                ghost_button(&c, "opts-visual", t!("GameOptions.visual"))
                                    .when(!self.raw, |b| b.bg(c.surface_hover))
                                    .on_click(cx.listener(|s, _, _, cx| s.switch(false, cx))),
                            )
                            .child(
                                ghost_button(&c, "opts-raw", t!("GameOptions.raw"))
                                    .when(self.raw, |b| b.bg(c.surface_hover))
                                    .on_click(cx.listener(|s, _, _, cx| s.switch(true, cx))),
                            ),
                    ),
            )
            .child(div().flex_1().min_h(px(0.)).child(body))
            .child(actions)
    }
}
