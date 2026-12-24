//! A retained material inspector: typing changes this view, not the 3D scene.
use super::block_catalog::{BlockCatalog, Entry};
use crate::ui::{
    components::input::{Input, InputEvent, InputSize, InputState},
    theme::ThemeColors,
};
use bedrock_world::{BlockState, NbtTag};
use gpui::{prelude::FluentBuilder as _, *};
use std::{path::PathBuf, sync::Arc};

const RESULT_LIMIT: usize = 6;

#[derive(Clone)]
pub(super) struct MaterialChanged(pub Option<BlockState>);

pub(super) struct MaterialPicker {
    input: Entity<InputState>,
    viewport: FocusHandle,
    three_d: bool,
    pending_source: Option<PathBuf>,
    load_task: Option<Task<()>>,
    catalog: Arc<BlockCatalog>,
    search_open: bool,
    matches: Vec<usize>,
    cursor: usize,
    variants: Vec<BlockState>,
    variant: usize,
    entry: Option<usize>,
    origin: String,
    query: SharedString,
    _input_subscription: Subscription,
    _key_subscription: Subscription,
}

impl EventEmitter<MaterialChanged> for MaterialPicker {}

impl MaterialPicker {
    pub fn new(
        viewport: FocusHandle,
        three_d: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_placeholder(t!("MapViewer.material.placeholder"),cx);
            input
        });
        let subscription =
            cx.subscribe_in(
                &input,
                window,
                |this, input, event, window, cx| match event {
                    InputEvent::Focus => {
                        this.search_open = true;
                        this.query = input.read(cx).value();
                        this.refresh(cx);
                    }
                    InputEvent::Change => {
                        this.search_open = true;
                        this.query = input.read(cx).value();
                        this.refresh(cx);
                    }
                    InputEvent::PressEnter { .. } => {
                        if !input.read(cx).is_composing() {
                            this.confirm_query(window, cx);
                        }
                    }
                    InputEvent::Blur => this.cancel_query(cx),
                },
            );
        // The selection field owns completion keys before inherited viewport
        // actions/focus traversal. Scope the handler to this exact focused input.
        let input_focus = input.read(cx).focus_handle(cx);
        let picker = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, app| {
            let key = event.keystroke.key.as_str();
            if !input_focus.is_focused(window)
                || !matches!(
                    key,
                    "tab" | "up" | "down" | "pageup" | "pagedown" | "enter" | "escape"
                )
            {
                return;
            }
            if picker
                .update(app, |this, cx| this.key(&event.keystroke, window, cx))
                .unwrap_or(false)
            {
                app.stop_propagation();
            }
        });
        Self {
            input,
            viewport,
            three_d,
            pending_source: None,
            load_task: None,
            catalog: Arc::new(BlockCatalog::default()),
            search_open: false,
            matches: Vec::new(),
            cursor: 0,
            variants: Vec::new(),
            variant: 0,
            entry: None,
            origin: String::new(),
            query: "".into(),
            _input_subscription: subscription,
            _key_subscription: keys,
        }
    }
    pub fn configure_source(&mut self, world: PathBuf) {
        self.pending_source = Some(world);
    }
    fn start_load(&mut self, cx: &mut Context<Self>) {
        let Some(world) = self.pending_source.take() else {
            return;
        };
        let packages = super::interactions::preview_3d_resource_package_paths(&world, cx);
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { BlockCatalog::shared(&world, &packages) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.load_task = None;
                this.set_catalog(result, cx);
            });
        }));
    }
    pub fn set_catalog(&mut self, catalog: Arc<BlockCatalog>, cx: &mut Context<Self>) {
        self.catalog = catalog;
        if self.variants.is_empty() {
            if !self.search_open
                && let Some(index) = self.catalog.exact("minecraft:stone")
            {
                self.select(index, cx);
            }
        } else {
            self.entry = self
                .current()
                .and_then(|state| self.catalog.exact(&state.name));
        }
        self.refresh(cx);
    }
    pub fn current(&self) -> Option<&BlockState> {
        self.variants.get(self.variant)
    }
    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.input.read(cx).focus_handle(cx).is_focused(window)
    }
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query = "".into();
        self.input.update(cx, |input, cx| input.set_text("", cx));
        self.search_open = true;
        self.refresh(cx);
        self.input.read(cx).focus_handle(cx).focus(window, cx);
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.matches = self.catalog.matches(&self.query);
        self.cursor = 0;
        cx.notify();
    }
    fn restore_text(&mut self, cx: &mut Context<Self>) {
        self.query = self
            .current()
            .map_or("".into(), |state| state.name.clone().into());
        let text = self.query.clone();
        self.input.update(cx, |input, cx| input.set_text(text, cx));
    }
    fn cancel_query(&mut self, cx: &mut Context<Self>) {
        self.search_open = false;
        self.restore_text(cx);
        cx.notify();
    }
    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_query(cx);
        self.viewport.focus(window, cx);
    }
    fn emit(&self, cx: &mut Context<Self>) {
        cx.emit(MaterialChanged(self.current().cloned()));
        cx.notify();
    }
    fn select(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some(entry) = self.catalog.entries.get(index) else {
            return false;
        };
        let variants = entry.variants();
        if variants.is_empty() {
            return false;
        }
        self.variants = variants;
        self.variant = 0;
        self.entry = Some(index);
        self.origin = entry.origin().into();
        self.cancel_query(cx);
        self.emit(cx);
        true
    }
    pub fn sample(&mut self, state: BlockState, cx: &mut Context<Self>) {
        self.entry = self.catalog.exact(&state.name);
        self.origin = "MapViewer.material.origin_sample".into();
        self.variants = vec![state];
        self.variant = 0;
        self.cancel_query(cx);
        self.emit(cx);
    }
    fn confirm_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_open {
            return;
        }
        // Exact matches take precedence (including an unavailable model). Never
        // silently replace a fully-qualified unknown name with a different block.
        let index = self
            .matches
            .get(self.cursor)
            .copied()
            .filter(|_| self.cursor > 0)
            .or_else(|| self.catalog.exact(&self.query))
            .or_else(|| {
                if self.query.contains(':')
                    && !self
                        .matches
                        .iter()
                        .any(|i| self.catalog.entries[*i].id.starts_with(self.query.as_ref()))
                {
                    None
                } else {
                    self.matches.get(self.cursor).copied()
                }
            });
        if index.is_some_and(|index| self.select(index, cx)) {
            self.viewport.focus(window, cx);
        } else {
            cx.notify();
        }
    }
    fn complete(&mut self, cx: &mut Context<Self>) {
        let Some(&index) = self.matches.get(self.cursor) else {
            return;
        };
        let entry = &self.catalog.entries[index];
        if !entry.available() && !entry.is_item() {
            return;
        }
        self.query = entry.id.clone().into();
        let query = self.query.clone();
        self.input.update(cx, |input, cx| input.set_text(query, cx));
        self.refresh(cx);
    }
    fn key(&mut self, event: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.input.read(cx).is_composing() || event.modifiers.secondary() || event.modifiers.alt
        {
            return false;
        }
        match event.key.as_str() {
            "tab" if !event.modifiers.shift => self.complete(cx),
            "up" => self.move_cursor(-1, cx),
            "down" => self.move_cursor(1, cx),
            "pageup" => self.move_cursor(-(RESULT_LIMIT as isize), cx),
            "pagedown" => self.move_cursor(RESULT_LIMIT as isize, cx),
            "enter" => self.confirm_query(window, cx),
            "escape" => self.cancel(window, cx),
            _ => return false,
        }
        true
    }
    fn move_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.matches.len().saturating_sub(1));
        cx.notify();
    }
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.variants.len() <= 1 {
            return;
        }
        let next = self
            .variant
            .saturating_add_signed(delta)
            .min(self.variants.len() - 1);
        if next != self.variant {
            self.variant = next;
            self.emit(cx);
        }
    }
}

fn material_text(key:&str,cx:&App)->SharedString{
    cx.global::<crate::ui::state::i18n::I18n>().lookup(key).unwrap_or_else(||key.to_owned().into())
}
fn tag_label(tag: &NbtTag) -> String {
    match tag {
        NbtTag::Byte(v) => v.to_string(),
        NbtTag::Short(v) => v.to_string(),
        NbtTag::Int(v) => v.to_string(),
        NbtTag::Long(v) => v.to_string(),
        NbtTag::String(v) => v.clone(),
        _ => format!("{tag:?}"),
    }
}
fn entry_label(entry: &Entry, chinese: bool) -> &str {
    if chinese {
        &entry.label
    } else {
        &entry.english
    }
}
fn entry_row(entry: &Entry, active: bool, colors: &ThemeColors, chinese: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .px(px(8.))
        .py(px(5.))
        .rounded(px(6.))
        .bg(if active {
            colors.accent_wash
        } else {
            colors.paper
        })
        .child(
            div()
                .truncate()
                .text_color(if !entry.available() {
                    colors.text_muted
                } else if active {
                    colors.accent_text
                } else {
                    colors.text_primary
                })
                .child(entry_label(entry, chinese).to_owned()),
        )
        .child(
            div()
                .text_size(px(10.))
                .truncate()
                .text_color(colors.text_muted)
                .child(if entry.is_item(){format!("{} · {}",entry.id,t!("MapViewer.material.item_only"))}else{entry.id.clone()}),
        )
}
fn key_button(colors: &ThemeColors, label: impl Into<SharedString>, enabled: bool) -> Div {
    div()
        .h(px(24.))
        .min_w(px(24.))
        .px(px(6.))
        .rounded(px(5.))
        .bg(colors.surface)
        .flex()
        .items_center()
        .justify_center()
        .text_color(if enabled {
            colors.text_primary
        } else {
            colors.text_muted
        })
        .when(enabled, |e| e.cursor_pointer())
        .child(label.into())
}
impl Render for MaterialPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.start_load(cx);
        let colors = cx
            .global::<crate::ui::state::theme::ThemeState>()
            .colors(_window.animation_time());
        let colors = &colors;
        let chinese = cx
            .try_global::<crate::ui::state::i18n::I18n>()
            .is_some_and(|i| {
                matches!(
                    i.locale(),
                    crate::i18n::Locale::ZhCn | crate::i18n::Locale::ZhTw
                )
            });
        let version_label:SharedString=if self.catalog.version=="?"{t!("MapViewer.material.unknown_version")}else{self.catalog.version.clone().into()};
        let mut panel = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .text_size(px(12.))
            .min_w(px(0.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text_primary)
                            .child(if self.three_d{t!("MapViewer.material.brush")}else{t!("MapViewer.material.fill")}),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(colors.text_muted)
                            .child(if self.three_d {
                                t!("MapViewer.material.shortcut")
                            } else {
                                t!("MapViewer.material.complete")
                            }),
                    ),
            )
            .child(
                Input::new(&self.input)
                    .with_size(InputSize::Small)
                    .cleanable(true),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(colors.text_muted)
                    .child(t!("MapViewer.material.count",version=version_label,count=self.catalog.vanilla_count)),
            );
        if self.search_open {
            let mut results = div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .p(px(4.))
                .rounded(px(8.))
                .border_1()
                .border_color(colors.border)
                .bg(colors.paper);
            let start = (self.cursor / RESULT_LIMIT) * RESULT_LIMIT;
            for (row, &index) in self
                .matches
                .iter()
                .enumerate()
                .skip(start)
                .take(RESULT_LIMIT)
            {
                let entry = &self.catalog.entries[index];
                let enabled = entry.available();
                results = results.child(
                    entry_row(entry, row == self.cursor, colors, chinese).when(enabled, |row| {
                        row.cursor_pointer()
                            .hover(|style| style.bg(colors.surface_hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    if this.select(index, cx) {
                                        this.viewport.focus(window, cx);
                                    }
                                    cx.stop_propagation();
                                }),
                            )
                    }),
                );
            }
            if self.matches.is_empty() {
                results = results.child(
                    div()
                        .p(px(8.))
                        .text_color(colors.text_muted)
                        .child(t!("MapViewer.material.no_match")),
                );
            } else if self
                .matches
                .get(self.cursor)
                .is_some_and(|i| !self.catalog.entries[*i].available())
            {
                results = results.child(
                    div()
                        .p(px(5.))
                        .text_size(px(10.))
                        .text_color(colors.text_muted)
                        .child(if self.matches.get(self.cursor).is_some_and(|i|self.catalog.entries[*i].is_item()){t!("MapViewer.material.item_only")}else{t!("MapViewer.material.unverified")}),
                );
            }
            panel = panel.child(results);
            if self.matches.len() > RESULT_LIMIT {
                panel = panel.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(key_button(colors, "‹", start > 0).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.move_cursor(-(RESULT_LIMIT as isize), cx)
                            }),
                        ))
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(colors.text_muted)
                                .child(t!("MapViewer.material.page",page=start/RESULT_LIMIT+1,pages=self.matches.len().div_ceil(RESULT_LIMIT),count=self.matches.len())),
                        )
                        .child(
                            key_button(colors, "›", start + RESULT_LIMIT < self.matches.len())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.move_cursor(RESULT_LIMIT as isize, cx)
                                    }),
                                ),
                        ),
                );
            }
            panel = panel.child(
                div()
                    .text_size(px(10.))
                    .text_color(colors.text_muted)
                    .child(t!("MapViewer.material.keys")),
            );
        } else if let Some(state) = self.current() {
            let mut selected = div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .p(px(8.))
                .rounded(px(8.))
                .bg(colors.surface)
                .child(
                    div()
                        .text_color(colors.text_primary)
                        .font_weight(FontWeight::MEDIUM)
                        .child(
                            self.entry
                                .and_then(|i| self.catalog.entries.get(i))
                                .map_or(state.name.clone(), |e| entry_label(e, chinese).to_owned()),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(colors.text_secondary)
                        .child(material_text(&self.origin,cx)),
                );
            if !state.states.is_empty() {
                for (key, value) in state.states.iter() {
                    selected = selected.child(
                        div()
                            .text_size(px(10.))
                            .text_color(colors.text_secondary)
                            .child(format!("{key}: {}", tag_label(value))),
                    );
                }
            }
            if self.variants.len() > 1 {
                selected = selected.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(4.))
                        .child(key_button(colors, "‹", self.variant > 0).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.step(-1, cx)),
                        ))
                        .child(div().text_size(px(11.)).child(t!("MapViewer.material.variant",index=self.variant+1,count=self.variants.len())))
                        .child(
                            key_button(colors, "›", self.variant + 1 < self.variants.len())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| this.step(1, cx)),
                                ),
                        ),
                );
            }
            panel = panel.child(selected);
        } else {
            panel = panel.child(
                div()
                    .text_size(px(11.))
                    .text_color(colors.text_muted)
                    .child(t!("MapViewer.material.choose")),
            );
        }
        panel.child(
            div()
                .text_size(px(10.))
                .text_color(colors.text_muted)
                .child(if self.catalog.version.is_empty() {
                    t!("MapViewer.material.loading")
                } else {
                    material_text(&self.catalog.coverage,cx)
                }),
        )
    }
}
