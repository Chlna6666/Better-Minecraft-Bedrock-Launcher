use gpui::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext, FontWeight, Hsla, InteractiveElement, IntoElement, StatefulInteractiveElement,
    ObjectFit, ParentElement, SharedString, Styled, StyledImage, Window, div, img, px,
};

use crate::ui::components::dropdown::{Dropdown, DropdownOption};
use crate::ui::components::icon::themed_icon;
use crate::ui::components::input::{Input, InputEvent, InputSize, InputState};
use crate::ui::state::theme::ThemeState;
use crate::ui::theme::{ThemeColors, tokens::{font, radius, space}};

use bmcbl_plugin_runtime::{
    Align, BadgeNode, ButtonNode, CheckboxNode, ContainerNode, IconNode, ImageFit, ImageNode,
    InputNode, LayoutDirection, LinkNode, ListNode, ProgressNode, SelectNode, SpacerNode, TextNode,
    TextSizeToken, ThemeToken, ToggleNode, ViewNode, ViewStyle, ViewTree,
};

#[cfg(test)]
mod tests;

pub fn render_validated_view_tree(
    tree: &ViewTree,
    plugin_id: &str,
    page_id: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let colors = current_theme_colors(window.animation_time(), cx);
    render_node(
        &tree.nodes,
        tree.root,
        plugin_id,
        page_id,
        window,
        cx,
        colors,
        &[],
        None,
    )
}

pub(super) fn render_node(
    nodes: &[ViewNode],
    index: u32,
    plugin_id: &str,
    page_id: Option<&str>,
    window: &mut Window,
    cx: &mut App,
    colors: ThemeColors,
    multiline_inputs: &[String],
    select_width: Option<gpui::Pixels>,
) -> AnyElement {
    match &nodes[index as usize] {
        ViewNode::Container(ContainerNode { style, children }) => {
            let columns = style.direction == LayoutDirection::Row
                && style.align == Align::Stretch
                && style.full_width
                && children.len() == 2;
            let compact = columns && window.bounds().size.width <= px(1280.);
            let stretch_row = style.direction == LayoutDirection::Row
                && style.align == Align::Center
                && style.full_width;
            let surface = (style.background == Some(ThemeToken::Surface))
                .then(|| crate::ui::components::page_shell::preference_surface(&colors));
            let mut element = styled_container_on(style, &colors, surface);
            if columns {
                // A two-child full-width row is normally "field + action button".
                // Aligning to the start left the input's text visibly high next to
                // a centred button; a control row centres both instead, while a row
                // of cards keeps its top alignment.
                let controls_only = children.iter().all(|index| {
                    matches!(
                        nodes.get(*index as usize),
                        Some(
                            ViewNode::Input(_)
                                | ViewNode::Button(_)
                                | ViewNode::Text(_)
                                | ViewNode::Select(_)
                                | ViewNode::Toggle(_)
                                | ViewNode::Checkbox(_)
                                | ViewNode::Progress(_)
                        )
                    )
                });
                element = if controls_only {
                    element.items_center()
                } else {
                    element.items_start()
                };
                if compact {
                    element = element.flex_col();
                }
            }
            for (position, &index) in children.iter().enumerate() {
                let child = render_node(nodes, index, plugin_id, page_id, window, cx, colors, multiline_inputs, select_width);
                if columns {
                    let child = div().min_w(px(0.)).child(child);
                    element = element.child(if compact {
                        child.w_full()
                    } else if position == 0 {
                        child.flex_1()
                    } else {
                        child.w(px(330.)).flex_none()
                    });
                } else if stretch_row {
                    let cell = row_cell(&nodes[index as usize], child);
                    #[cfg(test)]
                    let cell = cell.debug_selector(|| format!("plugin-row-cell-{index}"));
                    element = element.child(cell);
                } else {
                    element = element.child(child);
                }
            }
            element.into_any_element()
        }
        ViewNode::Text(TextNode { text, style }) => {
            styled_text(text.clone(), style, &colors).into_any_element()
        }
        ViewNode::Button(ButtonNode {
            label,
            action_id,
            action_value,
            style,
        }) => {
            let action_id = action_id.to_string();
            let action_value = action_value.as_ref().map(|v| v.to_string());
            let plugin_id = plugin_id.to_string();
            let page_id = page_id.map(str::to_string);
            let id = SharedString::from(format!("plugin-button-{plugin_id}-{}-{action_id}-{index}", page_id.as_deref().unwrap_or_default()));
            use crate::ui::components::button::{danger_button, ghost_button, primary_button, secondary_button};
            if action_value.as_deref() == Some("bmcbl:disabled-command:v1") {
                let secondary = matches!(style.color, Some(ThemeToken::SecondaryText | ThemeToken::MutedText));
                let command = crate::ui::components::button::disabled_command(&colors, label.clone(), !secondary, secondary && style.text_size == TextSizeToken::Small);
                return command.when(style.full_width, |s| s.w_full()).into_any_element();
            }
            let mut button = match (style.color, style.text_size) {
                (Some(ThemeToken::Danger), _) => danger_button(&colors, id, label.clone()),
                (Some(ThemeToken::SecondaryText | ThemeToken::MutedText), TextSizeToken::Small) => {
                    ghost_button(&colors, id, label.clone())
                }
                (Some(ThemeToken::SecondaryText | ThemeToken::MutedText), _) => secondary_button(&colors, id, label.clone()),
                (_, TextSizeToken::Small) => primary_button(&colors, id, label.clone())
                    .px(px(12.))
                    .py(px(6.)),
                _ => primary_button(&colors, id, label.clone()),
            };
            if style.full_width {
                button = button.w_full();
            }
            button
                .on_click(move |event, _window, cx| {
                    if !event.standard_click() { return; }
                    crate::plugins::runtime::dispatch_plugin_action(
                        cx,
                        plugin_id.clone(),
                        page_id.clone(),
                        action_id.clone(),
                        action_value.clone(),
                    );
                })
                .into_any_element()
        }
        ViewNode::Input(node) => {
            if let Some(picker) = bmcbl_plugin_api::PathPicker::decode(node.action_value.as_deref()) {
                // A tool can insert or remove status rows before this field
                // while it reacts to a chosen file. Preserve the field's
                // focus, viewport and undo state across unrelated tree edits.
                let ordinal = path_picker_ordinal(nodes, index, &node.action_id);
                render_input(node, index, plugin_id, page_id, window, cx, Some((picker, ordinal)))
            } else if multiline_inputs.iter().any(|prefix| node.action_id.starts_with(prefix)) {
                render_multiline_input(node, plugin_id, page_id, window, cx, &colors, false)
            } else {
                render_input(node, index, plugin_id, page_id, window, cx, None)
            }
        },
        ViewNode::Checkbox(CheckboxNode {
            label,
            checked,
            action_id,
            action_value,
            style,
        }) => {
            let plugin_id = plugin_id.to_string();
            let page_id = page_id.map(str::to_string);
            let action_id = action_id.to_string();
            let action_value = action_value
                .as_ref()
                .map(|v| v.to_string())
                .or_else(|| Some((!*checked).to_string()));
            let id = SharedString::from(format!("plugin-checkbox-{plugin_id}-{}-{action_id}-{index}", page_id.as_deref().unwrap_or_default()));
            let mut checkbox = crate::ui::components::button::selectable(&colors, id)
                .flex_row()
                .items_center()
                .gap(px(space::SM))
                .min_h(px(28.))
                .p(px(f32::from(style.padding)))
                .rounded(px(radius::SM))
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(18.))
                        .rounded(px(radius::XS))
                        .border_1()
                        .border_color(if *checked { colors.accent } else { colors.border })
                        .bg(if *checked { colors.accent } else { colors.surface })
                        .children(checked.then(|| themed_icon(lucide_gpui::icon!(check), 12., colors.btn_primary_text))),
                )
                .child(styled_text(label.clone(), style, &colors).min_w(px(0.)).p_0());
            if style.full_width { checkbox = checkbox.w_full(); }
            checkbox
                .on_click(move |event, _window, cx| {
                    if !event.standard_click() { return; }
                    crate::plugins::runtime::dispatch_plugin_action(
                        cx,
                        plugin_id.clone(),
                        page_id.clone(),
                        action_id.clone(),
                        action_value.clone(),
                    );
                })
                .into_any_element()
        }
        ViewNode::Toggle(ToggleNode {
            label,
            enabled,
            action_id,
            action_value,
            style,
        }) => {
            let plugin_id = plugin_id.to_string();
            let page_id = page_id.map(str::to_string);
            let action_id = action_id.to_string();
            let action_value = action_value
                .as_ref()
                .map(|v| v.to_string())
                .or_else(|| Some((!*enabled).to_string()));
            let id = SharedString::from(format!("plugin-toggle-{plugin_id}-{}-{action_id}-{index}", page_id.as_deref().unwrap_or_default()));
            let toggle = crate::ui::components::toggle_switch::ToggleSwitch::new(id, &colors, *enabled, move |cx| {
                crate::plugins::runtime::dispatch_plugin_action(cx, plugin_id.clone(), page_id.clone(), action_id.clone(), action_value.clone());
            });
            div().w_full().min_w(px(0.)).flex().items_center().justify_between().gap(px(12.))
                .child(styled_text(label.clone(), style, &colors).p_0())
                .child(toggle)
                .into_any_element()
        }
        ViewNode::Select(SelectNode {
            label,
            action_id,
            options,
            selected,
            style,
        }) => {
            // A wrapping row of chips was used here, which overflowed as soon as a
            // plugin offered more than a handful of choices (a list of game
            // versions, for instance). The shared dropdown keeps the list closed
            // until it is asked for.
            if options.is_empty() {
                return styled_container(style, &colors)
                    .gap(px(6.0))
                    .child(styled_text(label.clone(), style, &colors).p_0())
                    .into_any_element();
            }
            let selected_index = selected
                .as_deref()
                .and_then(|value| options.iter().position(|option| option.value == value))
                .unwrap_or(0);
            let label_text = options
                .get(selected_index)
                .map(|option| SharedString::from(option.label.clone()))
                .unwrap_or_else(|| SharedString::from(label.clone()));
            let menu_options: Vec<DropdownOption> = options
                .iter()
                .map(|option| DropdownOption::from(SharedString::from(option.label.clone())))
                .collect();
            let values: Vec<String> = options.iter().map(|option| option.value.clone()).collect();
            let trigger_label = label_text;
            let plugin_id = plugin_id.to_string();
            let page_id = page_id.map(str::to_string);
            let action_id = action_id.to_string();
            let mut element = styled_container(style, &colors).gap(px(space::SM));
            if !label.is_empty() { element = element.child(styled_text(label.clone(), style, &colors).p_0()); }
            let dropdown = Dropdown::new(
                SharedString::from(format!(
                    "plugin-select-{}-{}-{}",
                    plugin_id,
                    page_id.as_deref().unwrap_or("page"),
                    action_id
                )),
                &colors,
                select_width.unwrap_or(px(260.)).min(px(260.)),
                trigger_label,
                menu_options,
                selected_index,
                true,
                move |index, _window, cx| {
                    let Some(value) = values.get(index).cloned() else {
                        return;
                    };
                    crate::plugins::runtime::dispatch_plugin_action(
                        cx,
                        plugin_id.clone(),
                        page_id.clone(),
                        action_id.clone(),
                        Some(value),
                    );
                },
            );
            element = element.child(if style.full_width { dropdown.fill_width() } else { dropdown });
            element.into_any_element()
        }
        ViewNode::Progress(ProgressNode {
            label,
            value,
            total,
            style,
        }) => {
            let ratio = total
                .filter(|total| *total > 0)
                .map(|total| (*value as f64 / total as f64).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let track = crate::ui::components::progress::track(&colors, px(8.));
            let fill = crate::ui::components::progress::fill(&colors, ratio as f32);
            #[cfg(test)]
            let track = track.debug_selector(|| format!("plugin-progress-track-{index}"));
            #[cfg(test)]
            let fill = fill.debug_selector(|| format!("plugin-progress-fill-{index}"));
            styled_container(style, &colors)
                .w_full()
                .gap(px(6.0))
                .child(styled_text(label.clone(), style, &colors).p_0())
                .child(track.child(fill))
                .into_any_element()
        }
        ViewNode::Link(LinkNode {
            label,
            url,
            tooltip,
            style,
        }) => {
            let id = SharedString::from(format!("plugin-link-{plugin_id}-{}-{index}", page_id.unwrap_or_default()));
            let plugin_id = plugin_id.to_string();
            let url = url.to_string();
            let link = styled_text(label.clone(), style, &colors)
                .id(id)
                .tab_index(0)
                .cursor_pointer()
                .focus_visible(|s| s.underline())
                .on_click(move |event, _window, cx| {
                    if !event.standard_click() { return; }
                    if let Err(error) =
                        crate::plugins::runtime::open_plugin_link(cx, &plugin_id, &url)
                    {
                        tracing::warn!(plugin_id, error = %error, "plugin link denied");
                    }
                });
            if let Some(tooltip) = tooltip.as_ref().filter(|text| !text.trim().is_empty()) {
                crate::ui::components::tooltip::Tooltip::new(tooltip.clone()).attach(link).into_any_element()
            } else {
                link.into_any_element()
            }
        }
        ViewNode::ItemList(ListNode { items, style }) => {
            let mut element = styled_container(style, &colors);
            for item in items {
                element = element.child(render_node(
                    nodes, *item, plugin_id, page_id, window, cx, colors, multiline_inputs, select_width,
                ));
            }
            element.into_any_element()
        }
        ViewNode::Separator => div()
            .h(px(1.0))
            .w_full()
            .bg(token_color(ThemeToken::Border, &colors))
            .into_any_element(),
        ViewNode::Badge(BadgeNode { label, style }) => styled_text(label.clone(), style, &colors)
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(8.0))
            .bg(token_color(
                style.background.unwrap_or(ThemeToken::Surface),
                &colors,
            ))
            .into_any_element(),
        ViewNode::Icon(IconNode { name, style }) => {
            let path = icon_path(name);
            let color = token_color(style.color.unwrap_or(ThemeToken::SecondaryText), &colors);
            div()
                .flex()
                .items_center()
                .justify_center()
                .child(themed_icon(path, 18.0, color))
                .into_any_element()
        }
        ViewNode::Image(ImageNode {
            src,
            alt: _alt,
            caption,
            placeholder,
            fallback,
            style,
            height,
            min_height,
            max_height,
            aspect_ratio_x,
            aspect_ratio_y,
            corner_radius,
            fit,
        }) => {
            // Fixed square images are thumbnails rather than full-width banners.
            let thumbnail = height.is_some()
                && *aspect_ratio_x == Some(1) && *aspect_ratio_y == Some(1)
                && !style.full_width && caption.is_empty();
            let frame_height = image_frame_height(
                *height, *min_height, *max_height, *aspect_ratio_x, *aspect_ratio_y,
            );
            // Inline bytes are decoded once per source change, not once per frame.
            let source = if src.starts_with("data:") {
                let key = SharedString::from(format!(
                    "plugin-inline-image-{plugin_id}-{}-{index}",
                    page_id.unwrap_or_default()
                ));
                let cached = window.use_keyed_state(key, cx, |_, cx| {
                    InlineImageState {
                        src: src.clone(),
                        image: crate::plugins::runtime::plugin_image(cx, plugin_id, src),
                    }
                });
                cached.update(cx, |cached, cx| {
                    if cached.src != *src {
                        cached.src.clone_from(src);
                        cached.image = crate::plugins::runtime::plugin_image(cx, plugin_id, src);
                    }
                    cached.image.clone()
                })
            } else {
                crate::plugins::runtime::plugin_image(cx, plugin_id, src)
            };
            let Some(source) = source else {
                let replacement = image_replacement_element(
                    image_state_label(fallback, "Image unavailable"),
                    colors,
                ).h(px(frame_height));
                return if thumbnail {
                    replacement.w(px(frame_height)).into_any_element()
                } else {
                    replacement.w_full().into_any_element()
                };
            };
            let radius = px(f32::from(corner_radius.unwrap_or(16)));
            let object_fit = match fit {
                ImageFit::Cover => ObjectFit::Cover,
                ImageFit::Contain => ObjectFit::Contain,
            };
            let loading_label = image_state_label(placeholder, "Loading image...");
            let fallback_label = image_state_label(fallback, "Image unavailable");
            let image_surface = div()
                .relative()
                .w_full()
                .h(px(frame_height))
                .rounded(radius)
                .overflow_hidden()
                .child(
                    img(source)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .rounded(radius)
                        .object_fit(object_fit)
                        .render_to_bounds()
                        .with_loading({
                            let loading_label = loading_label.clone();
                            let colors = colors;
                            move || {
                                image_replacement_element(loading_label.clone(), colors)
                                    .into_any_element()
                            }
                        })
                        .with_fallback({
                            let fallback_label = fallback_label.clone();
                            let colors = colors;
                            move || {
                                image_replacement_element(fallback_label.clone(), colors)
                                    .into_any_element()
                            }
                        }),
                );
            let mut frame = styled_container(style, &colors)
                .rounded(radius)
                .overflow_hidden()
                .child(image_surface);
            frame = if thumbnail { frame.w(px(frame_height)).flex_none() } else { frame.w_full() };
            let caption_text = caption.trim();
            if !caption_text.is_empty() {
                frame = frame
                    .bg(token_color(
                        style.background.unwrap_or(ThemeToken::Surface),
                        &colors,
                    ))
                    .border_1()
                    .border_color(token_color(ThemeToken::Border, &colors))
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .text_size(px(11.0))
                            .text_color(token_color(ThemeToken::MutedText, &colors))
                            .child(SharedString::from(caption_text.to_string())),
                    );
            }
            frame.into_any_element()
        }
        ViewNode::Spacer(SpacerNode { size }) => div().h(px(f32::from(*size))).into_any_element(),
    }
}

struct InlineImageState {
    src: String,
    image: Option<gpui::EncodedImageBytes>,
}

struct PluginInput {
    input: gpui::Entity<InputState>,
    value: String,
    placeholder: String,
    _events: gpui::Subscription,
}

fn path_picker_ordinal(nodes: &[ViewNode], index: u32, action: &str) -> usize {
    nodes[..index as usize].iter().filter(|node| {
        matches!(node, ViewNode::Input(input)
            if input.action_id == action
                && bmcbl_plugin_api::PathPicker::decode(input.action_value.as_deref()).is_some())
    }).count()
}

fn render_input(
    node: &InputNode,
    index: u32,
    plugin_id: &str,
    page_id: Option<&str>,
    window: &mut Window,
    cx: &mut App,
    picker: Option<(bmcbl_plugin_api::PathPicker, usize)>,
) -> AnyElement {
    let generation = picker.as_ref().and_then(|_| page_id.and_then(|page|
        crate::plugins::runtime::path_picker_generation(cx, plugin_id, page)));
    let key = if let (Some((_, ordinal)), Some(generation), Some(page_id)) =
        (&picker, generation, page_id)
    {
        SharedString::from(format!(
            "plugin-path-input-{plugin_id:?}-{page_id:?}-{:?}-{ordinal}-{generation}",
            node.action_id,
        ))
    } else {
        SharedString::from(format!(
            "plugin-input-{plugin_id}-{}-{}-{index}",
            page_id.unwrap_or_default(),
            node.action_id
        ))
    };
    let state = window.use_keyed_state(key.clone(), cx, |window, cx| {
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            input.set_text(node.value.clone(), cx);
            input.set_placeholder(node.placeholder.clone(), cx);
            input
        });
        let plugin = plugin_id.to_owned();
        let page = page_id.map(str::to_owned);
        let action = node.action_id.clone();
        let events = window.subscribe(&input, cx, move |input, event, _, cx| {
            let action_id = match event {
                InputEvent::Change => action.clone(),
                InputEvent::PressEnter { .. } => format!("{action}-submit"),
                InputEvent::Focus | InputEvent::Blur => return,
            };
            let value = input.read(cx).value().to_string();
            crate::plugins::runtime::dispatch_plugin_action(
                cx,
                plugin.clone(),
                page.clone(),
                action_id,
                Some(value),
            );
        });
        PluginInput {
            input,
            value: node.value.clone(),
            placeholder: node.placeholder.clone(),
            _events: events,
        }
    });
    let input = state.update(cx, |state, cx| {
        if state.value != node.value || state.placeholder != node.placeholder {
            state.value = node.value.clone();
            state.placeholder = node.placeholder.clone();
            state.input.update(cx, |input, cx| {
                if input.value().as_ref() != state.value {
                    input.set_text(state.value.clone(), cx);
                }
                input.set_placeholder(state.placeholder.clone(), cx);
            });
        }
        state.input.clone()
    });
    if let (Some((picker, _)), Some(page_id), Some(generation)) = (picker, page_id, generation)
    {
        let plugin = plugin_id.to_owned();
        let page = page_id.to_owned();
        let action = node.action_id.clone();
        let colors = current_theme_colors(window.animation_time(), cx);
        return crate::ui::components::path_picker::path_field(
            key, &input, &node.placeholder, &picker, &colors, window, cx,
            move |value, cx| {
                if crate::plugins::runtime::path_picker_generation(cx, &plugin, &page) != Some(generation) {
                    return false;
                }
                crate::plugins::runtime::dispatch_path_picker_action(
                    cx, plugin.clone(), page.clone(), generation, action.clone(), value,
                );
                true
            },
        );
    }
    let mut control = Input::new(&input).min_w(px(0.));
    if node.style.text_size == TextSizeToken::Small {
        // A definite height lets the input's full-height text area resolve inside a row.
        control = control
            .with_size(InputSize::Small)
            .appearance(false)
            .h(px(32.))
            .px(px(8.));
    }
    if node.style.full_width {
        control.w_full().into_any_element()
    } else {
        control.into_any_element()
    }
}

/// Workspace input uses the launcher's shared multiline PlainText control.
struct WorkspaceInput {
    editor: gpui::Entity<crate::ui::components::code_editor::CodeEditorState>,
    value: String,
    _events: gpui::Subscription,
}

pub(super) fn render_multiline_input(
    node: &InputNode,
    plugin_id: &str,
    page_id: Option<&str>,
    window: &mut Window,
    cx: &mut App,
    colors: &ThemeColors,
    fill: bool,
) -> AnyElement {
    use crate::ui::components::code_editor::{CodeEditor, CodeEditorEvent, CodeEditorState};
    let key = SharedString::from(format!("workspace-input-{plugin_id}-{}-{}", page_id.unwrap_or_default(), node.action_id));
    let state = window.use_keyed_state(key, cx, |window, cx| {
        let editor = cx.new(|cx| {
            let mut editor = CodeEditorState::plain_text(cx);
            editor.set_value(node.value.clone(), cx);
            editor
        });
        let plugin = plugin_id.to_owned();
        let page = page_id.map(str::to_owned);
        let action = node.action_id.clone();
        let events = window.subscribe(&editor, cx, move |editor, event, _, cx| {
            let id = match event {
                CodeEditorEvent::Change => action.clone(),
                CodeEditorEvent::SaveRequested => format!("{action}-submit"),
                _ => return,
            };
            let value = editor.read(cx).value().to_string();
            crate::plugins::runtime::dispatch_plugin_action(cx, plugin.clone(), page.clone(), id, Some(value));
        });
        WorkspaceInput { editor, value: node.value.clone(), _events: events }
    });
    let editor = state.update(cx, |state, cx| {
        if state.value != node.value {
            state.value = node.value.clone();
            state.editor.update(cx, |editor, cx| {
                if editor.value().as_ref() != state.value {
                    editor.set_value(state.value.clone(), cx);
                }
            });
        }
        state.editor.clone()
    });
    let height = (window.viewport_size().height / px(1.) - 470.).clamp(80., 360.);
    let frame = if fill { div().size_full().min_h(px(0.)).min_w(px(0.)) } else { div().w_full().h(px(height)) };
    frame.child(
        CodeEditor::new(&editor, colors).placeholder(node.placeholder.clone())
            .size_full().rounded(px(8.)).bg(colors.canvas_field)
            .text_size(px(14.)).line_height(px(23.))
            .text_color(colors.text_primary)
    ).into_any_element()
}

fn row_cell(node: &ViewNode, child: AnyElement) -> gpui::Div {
    let fills_row = match node {
        ViewNode::Container(node) => node.style.full_width,
        ViewNode::Text(node) => node.style.full_width,
        ViewNode::Input(node) => node.style.full_width,
        ViewNode::Button(node) => node.style.full_width,
        ViewNode::Select(node) => node.style.full_width,
        _ => false,
    };
    let cell = div().min_w(px(0.)).child(child);
    if fills_row { cell.flex_1() } else { cell.flex_none() }
}

fn styled_container(style: &ViewStyle, colors: &ThemeColors) -> gpui::Div {
    styled_container_on(style, colors, None)
}

fn styled_container_on(
    style: &ViewStyle,
    colors: &ThemeColors,
    surface: Option<gpui::Div>,
) -> gpui::Div {
    let has_surface = surface.is_some();
    let mut element = surface
        .unwrap_or_else(div)
        .flex()
        .gap(px(f32::from(style.gap)));
    element = match style.direction {
        LayoutDirection::Row => element.flex_row(),
        LayoutDirection::Column => element.flex_col(),
    };
    element = match style.align {
        Align::Start => element.items_start(),
        Align::Center => element.items_center(),
        Align::End => element.items_end(),
        Align::Stretch => element,
    };
    if style.padding > 0 {
        element = element.p(px(f32::from(style.padding)));
    }
    if !has_surface && let Some(background) = style.background {
        element = element.bg(token_color(background, colors));
    }
    if style.full_width {
        element = element.w_full();
    }
    if let Some(radius) = style.corner_radius {
        element = element.rounded(px(f32::from(radius)));
    }
    element
}

fn styled_text(
    text: impl Into<SharedString>,
    style: &ViewStyle,
    colors: &ThemeColors,
) -> gpui::Div {
    let mut element = styled_container(style, colors)
        .text_color(token_color(
            style.color.unwrap_or(ThemeToken::PrimaryText),
            colors,
        ))
        .text_size(text_size(style.text_size))
        .child(text.into());

    if style.emphasis {
        element = element.font_weight(FontWeight::SEMIBOLD);
    }

    element
}

fn image_frame_height(
    height: Option<u16>,
    min_height: Option<u16>,
    max_height: Option<u16>,
    aspect_ratio_x: Option<u16>,
    aspect_ratio_y: Option<u16>,
) -> f32 {
    let base = if let Some(height) = height {
        f32::from(height)
    } else if let (Some(width), Some(height)) = (aspect_ratio_x, aspect_ratio_y) {
        320.0 * (f32::from(height) / f32::from(width).max(1.0))
    } else {
        180.0
    };
    let minimum = f32::from(min_height.unwrap_or(96));
    let maximum = f32::from(max_height.unwrap_or(420)).max(minimum);
    base.clamp(minimum, maximum)
}

fn image_state_label(value: &str, default_value: &'static str) -> SharedString {
    let label = value.trim();
    if label.is_empty() {
        SharedString::from(default_value)
    } else {
        SharedString::from(label.to_string())
    }
}

fn image_replacement_element(label: SharedString, colors: ThemeColors) -> gpui::Div {
    div()
        .flex()
        .size_full()
        .items_center()
        .justify_center()
        .bg(token_color(ThemeToken::Surface, &colors))
        .text_size(px(12.0))
        .text_color(token_color(ThemeToken::MutedText, &colors))
        .child(label)
}

fn current_theme_colors(now: std::time::Instant, cx: &App) -> ThemeColors {
    let theme = cx.global::<ThemeState>();
    theme.colors(now)
}

fn token_color(token: ThemeToken, colors: &ThemeColors) -> Hsla {
    match token {
        ThemeToken::PrimaryText => colors.text_primary,
        ThemeToken::SecondaryText => colors.text_secondary,
        ThemeToken::MutedText => colors.text_muted,
        ThemeToken::Accent => colors.accent,
        ThemeToken::Surface => colors.surface,
        ThemeToken::Border => colors.border,
        ThemeToken::Danger => colors.danger,
    }
}

fn text_size(size: TextSizeToken) -> gpui::Pixels {
    match size {
        TextSizeToken::Small => px(font::FOOTNOTE),
        TextSizeToken::Body => px(font::BODY),
        TextSizeToken::Title => px(font::TITLE),
    }
}

/// Resolve only host-owned icons. Guest-provided names can never select an
/// arbitrary asset path; the toolbox and rendered page share this registry.
pub(crate) fn registered_icon_path(name: &str) -> Option<&'static str> {
    Some(match name {
        "settings" => lucide_gpui::icon!(settings),
        "alert" => lucide_gpui::icon!(circle_alert),
        "star" => lucide_gpui::icon!(star),
        "plug" => lucide_gpui::icon!(plug),
        "users" => lucide_gpui::icon!(users),
        "activity" => lucide_gpui::icon!(activity),
        "network" => lucide_gpui::icon!(network),
        "arrow_left_right" | "arrow-left-right" => lucide_gpui::icon!(arrow_left_right),
        "languages" => lucide_gpui::icon!(languages),
        "puzzle" => lucide_gpui::icon!(puzzle),
        "info" => lucide_gpui::icon!(info),
        _ => return None,
    })
}

pub(crate) fn icon_path(name: &str) -> &'static str {
    registered_icon_path(name).unwrap_or(lucide_gpui::icon!(info))
}

pub fn fallback_panel(message: impl Into<SharedString>) -> gpui::Div {
    let colors = crate::ui::theme::ThemeColors::new(0., None);
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(14.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(token_color(ThemeToken::Border, &colors))
        .bg(token_color(ThemeToken::Surface, &colors))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(token_color(ThemeToken::Danger, &colors))
                .child("Plugin view error"),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(token_color(ThemeToken::SecondaryText, &colors))
                .child(message.into()),
        )
}

pub fn loading_panel(message: impl Into<SharedString>) -> gpui::Div {
    let colors = crate::ui::theme::ThemeColors::new(0., None);
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .p(px(24.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(token_color(ThemeToken::Border, &colors))
        .bg(token_color(ThemeToken::Surface, &colors))
        .child(
            div()
                .text_size(px(13.0))
                .text_color(token_color(ThemeToken::SecondaryText, &colors))
                .child(message.into()),
        )
}
