use crate::old_ui::theme::ThemeColors;
use super::remote_image::{self, RemoteImageKey};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone)]
pub enum Block {
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    Paragraph {
        spans: Vec<Span>,
    },
    List {
        ordered: bool,
        items: Vec<Vec<Span>>,
    },
    Table {
        rows: Vec<Vec<Vec<Span>>>,
    },
    Image {
        destination: String,
        alt: String,
        link: Option<String>,
        source: Option<RemoteImageKey>,
    },
    CodeBlock {
        language: Option<String>,
        code: String,
    },
    Quote {
        spans: Vec<Span>,
    },
    Rule,
}

/// An index into the immutable parsed document, not a second copy of its
/// text or span payload. Native List owns the actual row lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item {
    block: usize,
    list_item: Option<usize>,
}

impl Document {
    /// Explicit opt-in for an untrusted repository document. Other Markdown
    /// consumers continue to show image links without performing network IO.
    pub(crate) fn prepare_remote_images(&mut self, scope: u64, package: &str, readme: &str) {
        let mut admitted = std::collections::HashSet::new();
        for block in &mut self.blocks {
            let Block::Image { destination, source, .. } = block else { continue };
            *source = None;
            let Some(url) = remote_image::repository_image_url(package, readme, destination) else { continue };
            if admitted.len() >= remote_image::MAX_DOCUMENT_IMAGES && !admitted.contains(&url) {
                continue;
            }
            *source = RemoteImageKey::new(scope, url.clone());
            admitted.insert(url);
        }
    }

    pub(crate) fn release_remote_images(&self, cx: &mut App) {
        for block in &self.blocks {
            if let Block::Image { source: Some(source), .. } = block {
                source.release(cx);
            }
        }
    }

    pub fn linearize(&self) -> Vec<Item> {
        let mut items = Vec::with_capacity(self.blocks.len());
        for (block, value) in self.blocks.iter().enumerate() {
            let count = match value {
                Block::List { items, .. } => Some(items.len()),
                Block::Table { rows } => Some(rows.len()),
                _ => None,
            };
            if let Some(count) = count {
                items.extend((0..count).map(|index| Item { block, list_item: Some(index) }));
            } else {
                items.push(Item { block, list_item: None });
            }
        }
        items
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ParseState {
    current_heading: Option<(u8, Vec<Span>)>,
    current_paragraph: Option<Vec<Span>>,
    item_stack: Vec<Vec<Span>>,
    list_items: Vec<Vec<Span>>,
    list_depth: usize,
    list_ordered: bool,
    blockquote_depth: usize,
    code_block_language: Option<String>,
    code_block_content: String,
    strong_depth: usize,
    emphasis_depth: usize,
    strike_depth: usize,
    active_link: Option<String>,
    image: Option<(String, String)>,
    table_rows: Vec<Vec<Vec<Span>>>,
    table_row: Vec<Vec<Span>>,
    table_cell: Option<Vec<Span>>,
}

pub fn parse_document(markdown: &str) -> Document {
    parse(markdown, false)
}

pub(crate) fn parse_repository_readme(markdown: &str) -> Document {
    parse(markdown, true)
}

fn parse(markdown: &str, html_images: bool) -> Document {
    let markdown = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let normalized_markdown = normalize_update_metadata_lines(markdown);
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);

    let parser = Parser::new_ext(&normalized_markdown, options);
    let mut state = ParseState::default();
    let mut blocks = Vec::new();

    for (event, range) in parser.into_offset_iter() {
        match event {
            Event::Start(Tag::HtmlBlock) if html_images => {
                parse_html_images(&normalized_markdown[range], &mut state, &mut blocks);
            }
            Event::InlineHtml(html) if html_images => {
                parse_html_images(&html, &mut state, &mut blocks);
            }
            Event::Start(tag) => start_tag(tag, &mut state),
            Event::End(tag_end) => end_tag(tag_end, &mut state, &mut blocks),
            Event::Text(text) => push_text(&text, &mut state, false),
            Event::Code(code) => push_text(&code, &mut state, true),
            Event::SoftBreak | Event::HardBreak => push_text("\n", &mut state, false),
            Event::Rule => blocks.push(Block::Rule),
            _ => {}
        }
    }

    flush_unclosed_state(&mut state, &mut blocks);
    Document { blocks }
}

fn parse_html_images(html: &str, state: &mut ParseState, blocks: &mut Vec<Block>) {
    if !html.as_bytes().windows(4).any(|part| part.eq_ignore_ascii_case(b"<img")) {
        return;
    }
    static IMAGES: std::sync::LazyLock<scraper::Selector> =
        std::sync::LazyLock::new(|| scraper::Selector::parse("img").expect("valid image selector"));
    for image in scraper::Html::parse_fragment(html).select(&IMAGES) {
        if let Some(src) = image.attr("src").map(str::trim).filter(|src| !src.is_empty()) {
            let alt = image.attr("alt").unwrap_or_default();
            push_image(state, blocks, src.to_owned(), alt.to_owned());
        }
    }
}

fn normalize_update_metadata_lines(markdown: &str) -> String {
    let mut normalized = String::with_capacity(markdown.len() + 32);
    for line in markdown.lines() {
        normalized.push_str(line);
        normalized.push('\n');
        if line.starts_with("发布日期：")
            || line.starts_with("范围：")
            || line.starts_with("基准提交：")
        {
            normalized.push('\n');
        }
    }
    normalized
}

/// Shared variable-height GPUI list renderer. Callers own the native ListState
/// for the displayed document; rows borrow the immutable document by index.
pub fn render_list(
    document: Arc<Document>,
    items: Arc<Vec<Item>>,
    state: ListState,
    colors: ThemeColors,
    is_dark: bool,
) -> impl IntoElement {
    list(state, move |index, _window, _cx| {
        items.get(index).map_or_else(
            || div().into_any_element(),
            |item| div().id(ElementId::NamedInteger("markdown-row".into(), index as u64))
                .child(render_item(&document, *item, &colors, is_dark)).into_any_element(),
        )
    }).size_full()
}

pub fn render_document(
    document: &Document,
    colors: &ThemeColors,
    is_dark: bool,
) -> Div {
    let mut column = div().flex().flex_col().gap(px(6.));

    for (index, block) in document.blocks.iter().enumerate() {
        column = column.child(div().id(ElementId::NamedInteger("markdown-block".into(), index as u64))
            .child(render_block(block, colors, is_dark)));
    }

    column
}

fn start_tag(tag: Tag<'_>, state: &mut ParseState) {
    match tag {
        Tag::Table(_) => {
            state.table_rows.clear();
            state.table_row.clear();
        }
        Tag::TableHead | Tag::TableRow => state.table_row.clear(),
        Tag::TableCell => state.table_cell = Some(Vec::new()),
        Tag::Heading { level, .. } => {
            state.current_heading = Some((level as u8, Vec::new()));
        }
        Tag::Paragraph => {
            if state.current_paragraph.is_none() {
                state.current_paragraph = Some(Vec::new());
            }
        }
        Tag::List(start) => {
            if state.list_depth == 0 {
                state.list_ordered = start.is_some();
                state.list_items.clear();
            }
            state.list_depth += 1;
        }
        Tag::Item => {
            state.item_stack.push(Vec::new());
        }
        Tag::Strong => state.strong_depth += 1,
        Tag::Emphasis => state.emphasis_depth += 1,
        Tag::Strikethrough => state.strike_depth += 1,
        Tag::BlockQuote(_) => state.blockquote_depth += 1,
        Tag::Link { dest_url, .. } => {
            state.active_link = Some(dest_url.to_string());
        }
        Tag::Image { dest_url, .. } => {
            state.image = Some((dest_url.to_string(), String::new()));
        }
        Tag::CodeBlock(kind) => {
            state.code_block_content.clear();
            state.code_block_language = Some(match kind {
                CodeBlockKind::Indented => String::new(),
                CodeBlockKind::Fenced(lang) => lang.to_string(),
            });
        }
        _ => {}
    }
}

fn end_tag(tag_end: TagEnd, state: &mut ParseState, blocks: &mut Vec<Block>) {
    match tag_end {
        TagEnd::TableCell => {
            state.table_row.push(state.table_cell.take().unwrap_or_default());
        }
        TagEnd::TableHead | TagEnd::TableRow => {
            if !state.table_row.is_empty() {
                state.table_rows.push(std::mem::take(&mut state.table_row));
            }
        }
        TagEnd::Table => {
            if !state.table_rows.is_empty() {
                blocks.push(Block::Table { rows: std::mem::take(&mut state.table_rows) });
            }
        }
        TagEnd::Heading { .. } => {
            if let Some((level, spans)) = state.current_heading.take()
                && !spans.is_empty()
            {
                blocks.push(Block::Heading { level, spans });
            }
        }
        TagEnd::Paragraph => {
            if let Some(spans) = state.current_paragraph.take()
                && !spans.is_empty()
            {
                if state.blockquote_depth > 0 {
                    blocks.push(Block::Quote { spans });
                } else if state.item_stack.is_empty() {
                    blocks.push(Block::Paragraph { spans });
                } else {
                    append_spans_to_current_item(spans, state);
                }
            }
        }
        TagEnd::Item => {
            if let Some(spans) = state.item_stack.pop()
                && !spans.is_empty()
            {
                if let Some(parent) = state.item_stack.last_mut() {
                    if !parent.is_empty() {
                        parent.push(Span {
                            text: "\n".to_string(),
                            style: Style::default(),
                        });
                    }
                    parent.push(Span {
                        text: "  • ".to_string(),
                        style: Style::default(),
                    });
                    parent.extend(spans);
                } else {
                    state.list_items.push(spans);
                }
            }
        }
        TagEnd::List(_) => {
            if state.list_depth > 0 {
                state.list_depth -= 1;
            }
            if state.list_depth == 0 {
                if !state.list_items.is_empty() {
                    blocks.push(Block::List {
                        ordered: state.list_ordered,
                        items: std::mem::take(&mut state.list_items),
                    });
                }
            }
        }
        TagEnd::Strong => state.strong_depth = state.strong_depth.saturating_sub(1),
        TagEnd::Emphasis => state.emphasis_depth = state.emphasis_depth.saturating_sub(1),
        TagEnd::Strikethrough => state.strike_depth = state.strike_depth.saturating_sub(1),
        TagEnd::BlockQuote(_) => {
            state.blockquote_depth = state.blockquote_depth.saturating_sub(1);
        }
        TagEnd::Link => {
            state.active_link = None;
        }
        TagEnd::Image => {
            if let Some((destination, alt)) = state.image.take() {
                push_image(state, blocks, destination, alt);
            }
        }
        TagEnd::CodeBlock => {
            let language = state.code_block_language.take();
            let code = std::mem::take(&mut state.code_block_content);
            if !code.trim().is_empty() {
                let language = language.and_then(|lang| {
                    let trimmed = lang.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                });
                blocks.push(Block::CodeBlock { language, code });
            }
        }
        _ => {}
    }
}

fn push_image(state: &mut ParseState, blocks: &mut Vec<Block>, destination: String, alt: String) {
    if state.current_heading.is_none()
        && state.item_stack.is_empty()
        && state.table_cell.is_none()
        && state.blockquote_depth == 0
    {
        // Images have their own List row. Resume a paragraph after flushing its preceding text.
        if let Some(spans) = state.current_paragraph.as_mut() {
            if spans.iter().any(|span| !span.text.trim().is_empty()) {
                blocks.push(Block::Paragraph { spans: std::mem::take(spans) });
            }
        }
        blocks.push(Block::Image { destination, alt, link: state.active_link.clone(), source: None });
    } else {
        let link = state.active_link.clone().or(Some(destination));
        let text = if alt.is_empty() { "[Image]".to_owned() } else { format!("[{alt}]") };
        if let Some(spans) = active_spans_mut(state) {
            push_span(spans, &text, Style { link, ..Style::default() });
        }
    }
}

fn push_text(text: &str, state: &mut ParseState, is_inline_code: bool) {
    if let Some((_, alt)) = state.image.as_mut() {
        alt.push_str(text);
        return;
    }
    if state.code_block_language.is_some() {
        state.code_block_content.push_str(text);
        return;
    }

    if text.is_empty() {
        return;
    }

    let style = Style {
        bold: state.strong_depth > 0,
        italic: state.emphasis_depth > 0,
        strike: state.strike_depth > 0,
        code: is_inline_code,
        link: state.active_link.clone(),
    };

    if let Some(spans) = active_spans_mut(state) {
        push_span(spans, text, style);
    }
}

fn push_span(spans: &mut Vec<Span>, text: &str, style: Style) {
    if let Some(last) = spans.last_mut()
        && last.style == style
    {
        last.text.push_str(text);
        return;
    }

    spans.push(Span {
        text: text.to_string(),
        style,
    });
}

fn append_spans_to_current_item(spans: Vec<Span>, state: &mut ParseState) {
    if let Some(item_spans) = state.item_stack.last_mut() {
        if !item_spans.is_empty() {
            item_spans.push(Span {
                text: "\n".to_string(),
                style: Style::default(),
            });
        }
        item_spans.extend(spans);
    }
}

fn active_spans_mut(state: &mut ParseState) -> Option<&mut Vec<Span>> {
    if state.table_cell.is_some() {
        return state.table_cell.as_mut();
    }
    if let Some((_, spans)) = state.current_heading.as_mut() {
        return Some(spans);
    }
    if let Some(spans) = state.item_stack.last_mut() {
        return Some(spans);
    }
    state.current_paragraph.as_mut()
}

fn flush_unclosed_state(state: &mut ParseState, blocks: &mut Vec<Block>) {
    if let Some((level, spans)) = state.current_heading.take()
        && !spans.is_empty()
    {
        blocks.push(Block::Heading { level, spans });
    }

    while let Some(spans) = state.item_stack.pop() {
        if !spans.is_empty() {
            state.list_items.push(spans);
        }
    }

    if !state.list_items.is_empty() {
        blocks.push(Block::List {
            ordered: state.list_ordered,
            items: std::mem::take(&mut state.list_items),
        });
    }

    if let Some(spans) = state.current_paragraph.take()
        && !spans.is_empty()
    {
        blocks.push(Block::Paragraph { spans });
    }

    if !state.code_block_content.trim().is_empty() {
        let language = state.code_block_language.take();
        let code = std::mem::take(&mut state.code_block_content);
        blocks.push(Block::CodeBlock { language, code });
    }
}

pub fn render_item(
    document: &Document,
    item: Item,
    colors: &ThemeColors,
    is_dark: bool,
) -> AnyElement {
    let Some(block) = document.blocks.get(item.block) else {
        return div().into_any_element();
    };
    match block {
        Block::Heading { level, spans } => {
            let (font_size, line_height, padding_bottom, with_divider) = match *level {
                1 => (px(20.), px(28.), px(8.), true),
                2 => (px(17.), px(25.), px(6.), true),
                _ => (px(15.), px(22.), px(0.), false),
            };

            div()
                .w_full()
                .pt(px(4.))
                .pb(padding_bottom)
                .when(with_divider, |this| {
                    this.border_b_1().border_color(colors.border)
                })
                .child(render_inline_styled_text(
                    spans,
                    colors,
                    font_size,
                    line_height,
                    true,
                    is_dark,
                    true,
                ))
                .into_any_element()
        }
        Block::Paragraph { spans } => div()
            .w_full()
            .py(px(2.))
            .child(render_inline_styled_text(
                spans,
                colors,
                px(13.5),
                px(21.),
                false,
                is_dark,
                true,
            ))
            .into_any_element(),
        Block::List { ordered, items } => {
            let Some(index) = item.list_item else { return div().into_any_element(); };
            let Some(spans) = items.get(index) else { return div().into_any_element(); };
            let marker = if *ordered { SharedString::from(format!("{}.", index + 1)) }
                else { SharedString::from("•") };
            div()
            .w_full()
            .py(px(2.))
            .flex()
            .items_start()
            .gap(px(8.))
            .child(
                div()
                    .w(px(16.))
                    .flex_shrink_0()
                    .text_size(px(13.5))
                    .line_height(px(21.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(colors.accent)
                    .child(marker),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .child(render_inline_styled_text(
                        spans,
                        colors,
                        px(13.5),
                        px(21.),
                        false,
                        is_dark,
                        true,
                    )),
            )
            .into_any_element()
        }
        Block::Image { destination, alt, link, source } =>
            render_image_block(destination, alt, link.as_deref(), source.as_ref(), colors),
        Block::Table { rows } => {
            let Some(index) = item.list_item else { return div().into_any_element(); };
            rows.get(index).map_or_else(|| div().into_any_element(), |row| {
                render_table_row(row, index == 0, colors, is_dark).into_any_element()
            })
        }
        Block::CodeBlock { language, code } => div()
            .w_full()
            .py(px(4.))
            .child(render_code_block(
                language.as_deref(),
                code,
                colors,
                is_dark,
            ))
            .into_any_element(),
        Block::Quote { spans } => div()
            .w_full()
            .py(px(2.))
            .pl(px(10.))
            .border_l_2()
            .border_color(colors.accent.opacity(0.5))
            .child(render_inline_styled_text(
                spans,
                colors,
                px(13.5),
                px(21.),
                false,
                is_dark,
                true,
            ))
            .into_any_element(),
        Block::Rule => div()
            .h(px(1.))
            .my(px(4.))
            .w_full()
            .bg(colors.border)
            .into_any_element(),
    }
}

fn render_block(block: &Block, colors: &ThemeColors, is_dark: bool) -> AnyElement {
    match block {
        Block::Heading { level, spans } => {
            let (font_size, line_height, padding_bottom, with_divider) = match *level {
                1 => (px(21.), px(30.), px(8.), true),
                2 => (px(18.), px(27.), px(7.), true),
                _ => (px(16.), px(24.), px(0.), false),
            };

            div()
                .w_full()
                .pt(px(2.))
                .pb(padding_bottom)
                .when(with_divider, |this| {
                    this.border_b_1().border_color(colors.border)
                })
                .child(render_inline_styled_text(
                    spans,
                    colors,
                    font_size,
                    line_height,
                    true,
                    is_dark,
                    true,
                ))
                .into_any_element()
        }
        Block::Paragraph { spans } => div()
            .w_full()
            .child(render_inline_styled_text(
                spans,
                colors,
                px(14.),
                px(22.),
                false,
                is_dark,
                true,
            ))
            .into_any_element(),
        Block::Quote { spans } => div()
            .w_full()
            .pl(px(10.))
            .border_l_2()
            .border_color(colors.border)
            .child(render_inline_styled_text(
                spans,
                colors,
                px(14.),
                px(22.),
                false,
                is_dark,
                true,
            ))
            .into_any_element(),
        Block::List { ordered, items } => {
            let mut list = div().flex().flex_col().gap(px(4.));
            for (index, item_spans) in items.iter().enumerate() {
                let marker = if *ordered {
                    format!("{}.", index + 1)
                } else {
                    "•".to_string()
                };

                list = list.child(
                    div().id(ElementId::NamedInteger("markdown-list-item".into(), index as u64))
                        .w_full()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(px(16.))
                                .text_size(px(14.))
                                .line_height(px(22.))
                                .text_color(colors.text_secondary)
                                .child(marker),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(render_inline_styled_text(
                                    item_spans,
                                    colors,
                                    px(14.),
                                    px(22.),
                                    false,
                                    is_dark,
                                    true,
                                )),
                        ),
                );
            }
            list.into_any_element()
        }
        Block::Image { destination, alt, link, source } =>
            render_image_block(destination, alt, link.as_deref(), source.as_ref(), colors),
        Block::Table { rows } => div().w_full().flex().flex_col()
            .children(rows.iter().enumerate().map(|(index, row)| {
                div().id(ElementId::NamedInteger("markdown-table-row".into(), index as u64))
                    .child(render_table_row(row, index == 0, colors, is_dark))
            }))
            .into_any_element(),
        Block::CodeBlock { language, code } => {
            render_code_block(language.as_deref(), code, colors, is_dark).into_any_element()
        }
        Block::Rule => div()
            .h(px(1.))
            .w_full()
            .bg(colors.border)
            .into_any_element(),
    }
}

fn render_image_block(
    destination: &str, alt: &str, link: Option<&str>, source: Option<&RemoteImageKey>,
    colors: &ThemeColors,
) -> AnyElement {
    let label = if alt.trim().is_empty() { destination } else { alt };
    let url = link.and_then(web_link).or_else(|| source.and_then(|source| web_link(source.url())))
        .or_else(|| web_link(destination));
    let mut caption = div().id("markdown-image-caption").w_full().min_w(px(0.))
        .text_size(px(12.)).text_color(colors.text_muted).child(label.to_owned());
    if let Some(url) = url {
        caption = caption.text_color(colors.accent).cursor_pointer().on_click(move |_, _, cx| cx.open_url(&url));
    }
    let mut body = div().w_full().min_w(px(0.)).flex().flex_col().gap(px(4.)).py(px(4.));
    if let Some(source) = source {
        body = body.child(remote_image::render(source, colors));
    }
    body.child(caption).into_any_element()
}

fn render_table_row(row: &[Vec<Span>], header: bool, colors: &ThemeColors, is_dark: bool) -> Div {
    div().w_full().flex().items_start()
        .border_b_1().border_color(colors.border)
        .when(header, |element| element.bg(Hsla { a: 0.06, ..colors.text_primary }))
        .children(row.iter().enumerate().map(|(index, cell)| {
            div().id(ElementId::NamedInteger("markdown-table-cell".into(), index as u64))
                .flex_1().min_w(px(0.)).px(px(8.)).py(px(6.))
                .child(render_inline_styled_text(cell, colors, px(13.), px(20.), header, is_dark, true))
        }))
}

// Remote Markdown is untrusted: links are user-triggered and only ordinary
// web URLs may be opened. Never pass file/custom schemes or credentials.
fn web_link(destination: &str) -> Option<String> {
    let url = url::Url::parse(destination).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(url.to_string())
}

fn render_inline_styled_text(
    spans: &[Span],
    colors: &ThemeColors,
    font_size: Pixels,
    line_height: Pixels,
    is_heading: bool,
    is_dark: bool,
    allow_inline_code_pills: bool,
) -> AnyElement {
    if spans.is_empty() {
        return div().into_any_element();
    }

    let code_background = inline_code_background(is_dark);
    let code_background_padding = TextBackgroundPadding {
        top: px(1.),
        right: px(4.),
        bottom: px(1.),
        left: px(4.),
    };
    let mut combined_text = String::new();
    let mut highlights = Vec::new();
    let mut link_ranges: Vec<std::ops::Range<usize>> = Vec::new();
    let mut link_urls = Vec::new();

    for span in spans {
        let mut text = span.text.clone();
        if !span.style.code {
            text = soft_wrap_markdown_text(&text);
        }
        if text.is_empty() {
            continue;
        }

        let link = span.style.link.as_deref().and_then(web_link);
        let mut color = colors.text_primary;
        if link.is_some() {
            color = colors.accent;
        }
        if span.style.code {
            color = colors.text_primary;
        }

        let mut font_weight = if is_heading {
            FontWeight::EXTRA_BOLD
        } else {
            FontWeight::NORMAL
        };
        if span.style.bold {
            font_weight = FontWeight::BOLD;
        }

        let underline = link.as_ref().map(|_| UnderlineStyle {
            thickness: px(1.),
            color: Some(colors.accent),
            wavy: false,
        });

        let strikethrough = span.style.strike.then_some(StrikethroughStyle {
            thickness: px(1.),
            color: Some(color),
        });

        let range_start = combined_text.len();
        combined_text.push_str(&text);
        let range_end = combined_text.len();
        if let Some(url) = link {
            if link_urls.last() == Some(&url)
                && link_ranges.last().is_some_and(|range| range.end == range_start)
            {
                if let Some(range) = link_ranges.last_mut() {
                    range.end = range_end;
                }
            } else {
                link_ranges.push(range_start..range_end);
                link_urls.push(url);
            }
        }
        highlights.push((
            range_start..range_end,
            HighlightStyle {
                color: Some(color),
                font_weight: Some(font_weight),
                font_style: span.style.italic.then_some(FontStyle::Italic),
                background_color: (span.style.code && allow_inline_code_pills)
                    .then_some(code_background),
                background_corner_radius: (span.style.code && allow_inline_code_pills)
                    .then_some(px(4.)),
                background_padding: (span.style.code && allow_inline_code_pills)
                    .then_some(code_background_padding),
                underline,
                strikethrough,
                fade_out: None,
            },
        ));
    }

    if combined_text.is_empty() {
        return div().into_any_element();
    }

    let text = StyledText::new(SharedString::from(combined_text)).with_highlights(highlights);
    let text = if link_ranges.is_empty() {
        text.into_any_element()
    } else {
        InteractiveText::new("markdown-links", text)
            .on_click(link_ranges, move |index, _window, cx| {
                if let Some(url) = link_urls.get(index) {
                    cx.open_url(url);
                }
            })
            .into_any_element()
    };
    div()
        .w_full()
        .text_size(font_size)
        .line_height(line_height)
        .whitespace_normal()
        .child(text)
        .into_any_element()
}

fn inline_code_background(is_dark: bool) -> Hsla {
    if is_dark {
        Hsla {
            a: 0.36,
            ..rgb(0x6e7681).into()
        }
    } else {
        Hsla {
            a: 0.28,
            ..rgb(0xafb8c1).into()
        }
    }
}

fn render_code_block(
    language: Option<&str>,
    code: &str,
    colors: &ThemeColors,
    is_dark: bool,
) -> Div {
    let mut lines = div().flex().flex_col().gap(px(2.));

    for line in code.lines() {
        let line = if line.is_empty() { " " } else { line };
        lines = lines.child(
            div()
                .w_full()
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(if is_dark {
                    colors.text_secondary
                } else {
                    colors.text_primary
                })
                .whitespace_normal()
                .child(line.to_string()),
        );
    }

    let language_label = language.unwrap_or("text").trim();

    div()
        .w_full()
        .mt(px(2.))
        .rounded(px(crate::old_ui::theme::tokens::radius::MD))
        .bg(if is_dark {
            hsla(0.60, 0.09, 0.22, 1.0)
        } else {
            hsla(0.60, 0.08, 0.97, 1.0)
        })
        .border_1()
        .border_color(colors.border)
        .overflow_hidden()
        .child(
            div()
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .bg(if is_dark {
                    hsla(0.60, 0.08, 0.27, 1.0)
                } else {
                    hsla(0.60, 0.06, 0.94, 1.0)
                })
                .border_b_1()
                .border_color(colors.border)
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_muted)
                .child(language_label.to_string()),
        )
        .child(div().w_full().px(px(10.)).py(px(8.)).child(lines))
}

fn soft_wrap_markdown_text(input: &str) -> String {
    const ZERO_WIDTH_SPACE: char = '\u{200B}';
    let mut wrapped = String::with_capacity(input.len() + input.len() / 8);
    let mut run_without_space = 0usize;

    for ch in input.chars() {
        if ch.is_whitespace() {
            run_without_space = 0;
        } else {
            run_without_space += 1;
        }

        wrapped.push(ch);

        if matches!(
            ch,
            '/' | '\\' | '.' | '-' | '_' | ':' | '?' | '&' | '=' | '#' | '%'
        ) {
            wrapped.push(ZERO_WIDTH_SPACE);
            run_without_space = 0;
        } else if run_without_space >= 28 {
            wrapped.push(ZERO_WIDTH_SPACE);
            run_without_space = 0;
        }
    }

    wrapped
}

#[cfg(test)]
mod tests {
    use super::{Block, Item, parse_document, parse_repository_readme};

    #[test]
    fn repository_readme_renders_html_and_markdown_images_in_order() {
        let text = "# Arke\n\n<div align=\"center\">\n<img src=\"./assets/ARKE_title.png\" width=\"50%\">\n</div>\n\nBefore <img src='assets/badge.png' alt='A &amp; B'> after.\n\n![ITRP](assets/showcase_ITRP.png)";
        let mut document = parse_repository_readme(text);
        document.prepare_remote_images(42, "github.com/LiteLDev/Arke", "README.md");
        let images = document.blocks.iter().enumerate().filter_map(|(index, block)| match block {
            Block::Image { source: Some(source), alt, .. } => Some((index, source.url(), alt.as_str())),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(images, [
            (1, "https://raw.githubusercontent.com/LiteLDev/Arke/HEAD/assets/ARKE_title.png", ""),
            (3, "https://raw.githubusercontent.com/LiteLDev/Arke/HEAD/assets/badge.png", "A & B"),
            (5, "https://raw.githubusercontent.com/LiteLDev/Arke/HEAD/assets/showcase_ITRP.png", "ITRP"),
        ]);
        assert_eq!(parse_document(text).blocks.iter().filter(|block| matches!(block, Block::Image { .. })).count(), 1);
    }

    #[test]
    fn native_list_items_index_the_original_document() {
        let document = parse_document("# Heading\n\n- one\n- two\n\nText");
        let rows = document.linearize();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0], Item { block: 0, list_item: None });
        assert_eq!(rows[1], Item { block: 1, list_item: Some(0) });
        assert_eq!(rows[2], Item { block: 1, list_item: Some(1) });
        assert_eq!(rows[3], Item { block: 2, list_item: None });
    }

    #[test]
    fn image_alt_text_preserves_destination_without_loading_remote_content() {
        let document = parse_document("![Screenshot](https://example.com/mod.png)");
        let Block::Image { destination, alt, source, .. } = &document.blocks[0] else { panic!("expected image"); };
        assert_eq!(alt, "Screenshot");
        assert_eq!(destination, "https://example.com/mod.png");
        assert!(source.is_none());
        assert_eq!(document.linearize().len(), 1);
    }

    #[test]
    fn repository_images_are_opt_in_and_bounded() {
        let mut document = parse_document(&((0..20).map(|i| format!("![image](assets/{i}.png)\n\n")).collect::<String>()));
        document.prepare_remote_images(42, "github.com/Test/Mod", "README.md");
        assert_eq!(document.blocks.iter().filter(|block| matches!(block, Block::Image { source: Some(_), .. })).count(),
            super::remote_image::MAX_DOCUMENT_IMAGES);
    }

    #[test]
    fn markdown_links_only_allow_web_urls() {
        assert!(super::web_link("https://github.com/Test/Mod").is_some());
        assert!(super::web_link("http://example.com").is_some());
        for url in ["file:///etc/passwd", "javascript:alert(1)", "data:text/html,x", "custom:launch", "https://user:pass@example.com", "../README.md"] {
            assert!(super::web_link(url).is_none(), "{url}");
        }
    }

    #[test]
    fn table_rows_index_original_cells() {
        let document = parse_document("| Name | Version |\n| --- | --- |\n| Mod | **1.0** |");
        let Block::Table { rows } = &document.blocks[0] else { panic!("expected table"); };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0][0].text, "Name");
        assert_eq!(rows[1][1][0].text, "1.0");
        assert!(rows[1][1][0].style.bold);
        assert_eq!(document.linearize().len(), 2);
    }

    #[test]
    fn parses_complete_markdown_list_items() {
        let markdown = (1..=64)
            .map(|index| format!("- item {index}"))
            .collect::<Vec<_>>()
            .join("\n");

        let document = parse_document(&markdown);

        let list_item_count = document
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::List { items, .. } => Some(items.len()),
                _ => None,
            })
            .sum::<usize>();

        assert_eq!(list_item_count, 64);
    }
}
