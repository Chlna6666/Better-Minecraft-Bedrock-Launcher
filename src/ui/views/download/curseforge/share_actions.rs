use crate::ui::components::{
    button::{ghost_button, primary_button},
    code_editor::{CodeEditor, CodeEditorState},
    dialog,
    icon::themed_icon,
    modal, toast,
};
use crate::ui::theme::ThemeColors;
use crate::ui::views::download::common::{format_count, format_date_ymd};
use crate::ui::views::download::state::CurseForgeModEntry;
use crate::ui::views::download::state::DownloadPageState;
use gpui::*;
use std::rc::Rc;

pub(crate) fn handle_clipboard_share_paste(cx: &mut App) {
    let text = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    handle_share_text(&text, cx);
}

pub(super) fn project_url(mod_entry: &CurseForgeModEntry) -> SharedString {
    SharedString::from(format!(
        "https://www.curseforge.com/projects/{}",
        mod_entry.id
    ))
}

pub(super) fn copy_link(mod_entry: &CurseForgeModEntry, cx: &mut App) {
    write_text_to_clipboard(project_url(mod_entry), cx);
    toast::push(cx, t!("CurseForge.share_link_copied"));
}

pub(super) fn copy_share_text(mod_entry: &CurseForgeModEntry, cx: &mut App) {
    let url = project_url(mod_entry);
    let name = mod_entry.name.to_string();
    let id = mod_entry.id.to_string();
    let content = t!(
        "CurseForge.share_text",
        name = &name,
        url = url.as_ref(),
        id = &id
    );
    write_text_to_clipboard(content, cx);
    toast::push(cx, t!("CurseForge.share_text_copied"));
}

pub(super) fn copy_analysis(
    mod_entry: &CurseForgeModEntry,
    categories: &[SharedString],
    cx: &mut App,
) {
    let authors = if mod_entry.author_names.is_empty() {
        t!("CurseForge.unknown_author").to_string()
    } else {
        mod_entry
            .author_names
            .iter()
            .map(|name| name.as_ref())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let category_text = if categories.is_empty() {
        t!("CurseForge.uncategorized").to_string()
    } else {
        categories
            .iter()
            .map(|value| value.as_ref())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let name = mod_entry.name.to_string();
    let updated = format_date_ymd(mod_entry.date_modified.as_ref());
    let downloads = format_count(mod_entry.download_count);
    let url = project_url(mod_entry);
    let content = t!(
        "CurseForge.analysis_text",
        name = &name,
        authors = &authors,
        updated = updated.as_ref(),
        downloads = downloads.as_ref(),
        categories = &category_text,
        url = url.as_ref()
    );
    write_text_to_clipboard(content, cx);
    toast::push(cx, t!("CurseForge.analysis_copied"));
}

pub(super) fn handle_share_text(text: &str, cx: &mut App) {
    let Some(mod_id) = parse_shared_id(text) else {
        toast::error(cx, t!("CurseForge.share_invalid"));
        return;
    };

    toast::push(
        cx,
        t!("CurseForge.share_id_detected", id = &mod_id.to_string()),
    );
    super::modals::open_mod_page(mod_id, cx);
}

fn write_text_to_clipboard(message: impl Into<SharedString>, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(message.into().to_string()));
}

pub(super) fn parse_shared_id(text: &str) -> Option<i32> {
    if let Ok(id) = text.trim().parse::<i32>()
        && id > 0
    {
        return Some(id);
    }
    for line in text.lines() {
        let line = line.trim().replace('\u{ff1a}', ":").replace('\u{200b}', "");
        if let Some(pos) = line.to_ascii_lowercase().find("id:") {
            let tail = line[pos + 3..].trim_start();
            let count = tail.bytes().take_while(u8::is_ascii_digit).count();
            if let Ok(n) = tail[..count].parse::<i32>()
                && n > 0
            {
                return Some(n);
            }
        }
        if let Ok(url) = reqwest::Url::parse(&line)
            && matches!(url.scheme(), "http" | "https")
            && matches!(
                url.host_str(),
                Some("www.curseforge.com" | "curseforge.com")
            )
            && let Some(id) = url.path().trim_end_matches('/').strip_prefix("/projects/")
            && let Ok(n) = id.parse::<i32>()
            && n > 0
        {
            return Some(n);
        }
    }
    None
}

/// Share text stays local until the user chooses to open a recognized project ID.
pub(crate) struct ShareImport {
    editor: Entity<CodeEditorState>,
    preview: bool,
    error: bool,
    pending: Option<i32>,
}

impl ShareImport {
    pub(crate) fn new(preview: bool, cx: &mut Context<Self>) -> Self {
        Self {
            editor: cx.new(CodeEditorState::plain_text),
            preview,
            error: false,
            pending: None,
        }
    }
}

fn share_label(zh: &'static str, en: &'static str) -> SharedString {
    use crate::i18n::Locale;
    match crate::ui::state::i18n::global_i18n().locale() {
        Locale::ZhCn | Locale::ZhTw => zh.into(),
        _ => en.into(),
    }
}

pub(super) fn open_share_import(cx: &mut App) {
    if cx
        .global::<DownloadPageState>()
        .curseforge_share_import
        .is_some()
    {
        return;
    }
    let editor = cx.new(|cx| ShareImport::new(false, cx));
    cx.update_global(|state: &mut DownloadPageState, _| {
        state.curseforge_share_import = Some(editor);
    });
}

pub(crate) fn render_share_import(
    colors: &ThemeColors,
    model: Entity<ShareImport>,
    on_result: Rc<dyn Fn(Option<i32>, &mut App)>,
) -> AnyElement {
    let dismiss = modal::DismissHandle::new();
    let close = dismiss.clone();
    let content = ShareImportContent {
        model: model.clone(),
        colors: *colors,
        dismiss: dismiss.clone(),
    };
    let body = dialog::container(colors, px(472.))
        .child(dialog::title_bar(
            colors,
            share_label("从分享链接导入", "Import a share link"),
            move |cx| close.dismiss(cx),
        ))
        .child(content);
    modal::dismissible_layer(
        body,
        colors.backdrop,
        Rc::new(move |cx| {
            let id = model.read(cx).pending;
            on_result(id, cx);
        }),
        modal::DismissOptions::default().with_handle(dismiss),
    )
}

#[derive(IntoElement)]
struct ShareImportContent {
    model: Entity<ShareImport>,
    colors: ThemeColors,
    dismiss: modal::DismissHandle,
}

impl RenderOnce for ShareImportContent {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let ShareImportContent {
            model,
            colors,
            dismiss,
        } = self;
        let state = model.read(cx);
        let editor = state.editor.clone();
        let editor_for_open = editor.clone();
        let error = state.error;
        let preview = state.preview;
        let system = colors.system_actions();

        let submit: Rc<dyn Fn(&str, &mut App)> = Rc::new(move |text, cx| {
            let id = parse_shared_id(text);
            model.update(cx, |form, cx| {
                form.error = id.is_none();
                form.pending = id;
                cx.notify();
            });
            if id.is_some() {
                dismiss.dismiss(cx);
            }
        });
        let enter = submit.clone();
        let paste = ghost_button(&system, "cf-share-import-paste", "")
            .h(px(36.))
            .px(px(6.))
            .text_color(system.accent_text)
            .tab_stop(true)
            .child(themed_icon(
                lucide_gpui::icon!(copy),
                14.,
                system.accent_text,
            ))
            .child(share_label("从剪贴板打开", "Open from clipboard"))
            .on_click(move |_, window, cx| {
                let text = if preview {
                    "1032401".to_owned()
                } else {
                    cx.read_from_clipboard()
                        .and_then(|item| item.text())
                        .unwrap_or_default()
                };
                if !text.is_empty() {
                    editor.update(cx, |editor, cx| editor.set_value(text.clone(), cx));
                }
                submit(&text, cx);
                window.refresh();
            });
        let open = primary_button(
            &system,
            "cf-share-import-open",
            share_label("打开项目", "Open project"),
        )
        .h(px(34.))
        .min_w(px(82.))
        .tab_stop(true)
        .on_click(move |_, window, cx| {
            let value = editor_for_open.read(cx).value();
            enter(value.as_ref(), cx);
            window.refresh();
        });
        let message = if error {
            t!("CurseForge.share_invalid")
        } else if preview {
            share_label("离线示例 ID · 1032401", "Offline example ID · 1032401")
        } else {
            share_label(
                "支持项目 ID、CurseForge 链接或分享文本",
                "Use a project ID, CurseForge link, or shared text",
            )
        };
        v_stack()
            .child(
                v_stack()
                    .px(px(24.))
                    .pt(px(6.))
                    .pb(px(18.))
                    .gap(px(5.))
                    .child(
                        div().w_full().h(px(113.)).child(
                            CodeEditor::new(&state.editor, &colors)
                                .placeholder(share_label(
                                    "粘贴项目链接、ID 或分享文本",
                                    "Paste a project link, ID, or shared text",
                                ))
                                .size_full()
                                .rounded(px(10.))
                                .bg(colors.surface)
                                .border_1()
                                .border_color(if error { colors.danger } else { colors.border })
                                .text_size(px(13.))
                                .line_height(px(23.))
                                .text_color(colors.text_primary),
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(23.))
                            .text_color(if error {
                                colors.danger
                            } else {
                                colors.text_secondary
                            })
                            .child(message),
                    ),
            )
            .child(dialog::actions(
                &colors,
                h_stack().flex_1().child(paste),
                open,
            ))
    }
}

pub(in crate::ui::views::download) fn production_share_import(
    colors: &ThemeColors,
    cx: &App,
) -> Option<AnyElement> {
    let model = cx
        .global::<DownloadPageState>()
        .curseforge_share_import
        .clone()?;
    let identity = model.entity_id();
    Some(render_share_import(
        colors,
        model,
        Rc::new(move |id, cx| {
            let active = cx.update_global(|state: &mut DownloadPageState, _| {
                if state
                    .curseforge_share_import
                    .as_ref()
                    .map(Entity::entity_id)
                    != Some(identity)
                {
                    return false;
                }
                state.curseforge_share_import = None;
                true
            });
            if active && let Some(id) = id {
                super::modals::open_mod_page(id, cx);
            }
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::parse_shared_id;

    #[test]
    fn accepts_copied_project_links_and_share_text() {
        assert_eq!(
            parse_shared_id("https://www.curseforge.com/projects/123/?ref=share"),
            Some(123)
        );
        assert_eq!(parse_shared_id("资源\nID： 321"), Some(321));
        assert_eq!(
            parse_shared_id("https://unrelated.example/projects/123"),
            None
        );
        assert_eq!(parse_shared_id("ID: 0"), None);
        assert_eq!(parse_shared_id(" 123 "), Some(123));
    }
}
