use gpui::{prelude::*, *};
use std::ops::Range;

pub(crate) struct Preview {
    focus: FocusHandle,
    text: String,
    cursor: usize,
    marked: Option<Range<usize>>,
    taps: u32,
    renderer_label: &'static str,
    import_state: String,
    export_state: String,
}
impl Preview {
    pub(crate) fn new(cx: &mut Context<Self>, backend: RendererBackend) -> Self {
        Self {
            focus: cx.focus_handle(),
            text: String::new(),
            cursor: 0,
            marked: None,
            taps: 0,
            renderer_label: match backend {
                RendererBackend::NovaOpenGl => "OpenGL ES · Android SurfaceView · GPUI touch + IME",
                RendererBackend::NovaVulkan => "Vulkan · Android SurfaceView · GPUI touch + IME",
                _ => "Nova · Android SurfaceView · GPUI touch + IME",
            },
            export_state: "保存测试文件 / Save test document".into(),
            import_state: "选择文件 / Open document".into(),
        }
    }
    fn byte(&self, utf16: usize) -> usize {
        let mut units = 0;
        for (byte, ch) in self.text.char_indices() {
            if units + ch.len_utf16() > utf16 {
                return byte;
            }
            units += ch.len_utf16();
        }
        self.text.len()
    }
    fn replace(&mut self, range: Option<Range<usize>>, value: &str, composing: bool) {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or(self.cursor..self.cursor);
        let start = self.byte(range.start);
        let end = self.byte(range.end.max(range.start));
        let actual = self.text[..start].encode_utf16().count();
        self.text.replace_range(start..end, value);
        self.cursor = actual + value.encode_utf16().count();
        self.marked = (composing && !value.is_empty()).then_some(actual..self.cursor);
    }
}
impl Render for Preview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.focus.clone();
        let entity = cx.entity();
        let text = if self.text.is_empty() {
            "点这里输入文字 / Tap to type".into()
        } else {
            self.text.clone()
        };
        let status = if self.marked.is_some() {
            "正在组合 / Composing"
        } else {
            "输入可以提交 / Ready"
        };
        div()
            .size_full()
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .bg(rgb(0x111a29))
            .text_color(rgb(0xe4efff))
            .child(div().text_3xl().child("BMCBL · GPUI Android"))
            .child(
                div()
                    .text_color(rgb(0x92a9ca))
                    .child(self.renderer_label),
            )
            .child(
                div()
                    .id("android-touch-count")
                    .p_4()
                    .bg(rgb(0x24496d))
                    .rounded_md()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.taps += 1;
                        super::log(4, &format!("GPUI preview touch taps={}", this.taps));
                        cx.notify();
                    }))
                    .child(format!("触控次数 / Taps: {}", self.taps)),
            )
            .child(
                div()
                    .id("android-edit")
                    .relative()
                    .p_4()
                    .bg(rgb(0x25364c))
                    .rounded_md()
                    .track_focus(&self.focus)
                    .on_click(cx.listener(|this, _, window, cx| this.focus.focus(window, cx)))
                    .child(div().text_lg().child(text))
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, cx| {
                                window.set_input_handler(
                                    &focus,
                                    ElementInputHandler::new(bounds, entity),
                                    cx,
                                );
                            },
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
            .child(div().text_sm().child(status))
            .child(
                div()
                    .id("android-import")
                    .p_4()
                    .bg(rgb(0x24496d))
                    .rounded_md()
                    .on_click(cx.listener(|_, _, _, cx| start_import(false, cx)))
                    .child(self.import_state.clone()),
            )
            .child(
                div()
                    .id("android-import-multiple")
                    .p_4()
                    .bg(rgb(0x24496d))
                    .rounded_md()
                    .on_click(cx.listener(|_, _, _, cx| start_import(true, cx)))
                    .child("选择多个文件 / Select multiple documents"),
            )
            .child(
                div()
                    .id("android-export")
                    .p_4()
                    .bg(rgb(0x24496d))
                    .rounded_md()
                    .on_click(cx.listener(|_, _, _, cx| start_export(cx)))
                    .child(self.export_state.clone()),
            )
    }
}
fn start_import(multiple: bool, cx: &mut Context<Preview>) {
    let selected = cx.prompt_for_files(
        PathPromptOptions {
            files: true,
            directories: false,
            multiple,
            prompt: None,
        },
        &["txt", "mcpack"],
    );
    cx.spawn(async move |view, cx| {
        let state = match selected.await {
            Ok(Ok(Some(paths))) => {
                let names = paths
                    .iter()
                    .filter_map(|p| p.file_name())
                    .map(|name| name.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(", ");
                let bytes = paths
                    .iter()
                    .map(|path| path.metadata().map(|m| m.len()))
                    .collect::<std::io::Result<Vec<_>>>();
                match bytes {
                    Ok(bytes) => {
                        super::log(
                            4,
                            &format!(
                                "GPUI SAF imported files={} bytes={}",
                                paths.len(),
                                bytes.iter().sum::<u64>()
                            ),
                        );
                        format!("已选 / Selected: {names}")
                    }
                    Err(error) => format!("无法读取 / {error}"),
                }
            }
            Ok(Ok(None)) => {
                super::log(4, "GPUI SAF cancelled");
                "取消选择 / Cancelled".into()
            }
            Ok(Err(error)) => {
                super::log(5, &format!("GPUI SAF rejected: {error}"));
                format!("文件选择失败 / {error}")
            }
            Err(error) => format!("文件选择失败 / {error}"),
        };
        let _ = view.update(cx, |view, cx| {
            view.import_state = state;
            cx.notify();
        });
    })
    .detach();
}

fn start_export(cx: &mut Context<Preview>) {
    cx.spawn(async move |view, cx| {
        let outcome: anyhow::Result<Option<String>> = async {
            let root = cx.update(|cx| cx.app_path())??;
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let source = root.join(format!("saf-export-smoke-{nonce}.txt"));
            std::fs::write(&source, b"BMCBL Android SAF export smoke test\n")?;
            let outcome = match cx
                .update(|cx| cx.export_document(&source, "BMCBL-SAF-export.txt", "text/plain"))
            {
                Ok(receiver) => receiver.await.unwrap_or_else(|error| Err(error.into())),
                Err(error) => Err(error),
            };
            let _ = std::fs::remove_file(&source);
            outcome
        }
        .await;
        let text = match outcome {
            Ok(Some(name)) => {
                super::log(4, "GPUI SAF export complete");
                format!("已保存 / Saved: {name}")
            }
            Ok(None) => {
                super::log(4, "GPUI SAF export cancelled");
                "取消保存 / Save cancelled".into()
            }
            Err(error) => {
                super::log(5, &format!("GPUI SAF export error: {error}"));
                format!("保存失败 / {error}")
            }
        };
        let _ = view.update(cx, |view, cx| {
            view.export_state = text;
            cx.notify();
        });
    })
    .detach();
}

impl EntityInputHandler for Preview {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let start = self.byte(range.start);
        let end = self.byte(range.end.max(range.start));
        *actual = Some(
            self.text[..start].encode_utf16().count()..self.text[..end].encode_utf16().count(),
        );
        Some(self.text[start..end].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Utf16Selection> {
        Some(Utf16Selection {
            range: self.cursor..self.cursor,
            reversed: false,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone()
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(range, text, false);
        super::log(
            4,
            &format!(
                "GPUI preview commit utf16={}",
                self.text.encode_utf16().count()
            ),
        );
        cx.notify();
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(range, text, true);
        if let Some((marked, selected)) = self.marked.as_ref().zip(selected) {
            self.cursor = marked.start + selected.end.min(marked.len());
        }
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element)
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.cursor)
    }
}
