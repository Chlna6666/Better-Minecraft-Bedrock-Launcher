use crate::ui::components::{
    button, dialog, icon::themed_icon, input::{Input, InputEvent, InputState}, modal,
    scroll::ScrollableElement as _, tooltip::Tooltip,
};
use crate::ui::state::i18n::I18n;
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::state::SettingsPageState;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use std::rc::Rc;

const CARGO_MANIFEST: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
const DEPENDENCY_METADATA: &[DependencyMetadata] =
    include!(concat!(env!("OUT_DIR"), "/dependency_metadata.rs"));

#[derive(Clone, Debug, Eq, PartialEq)]
struct DependencyGroup {
    name: String,
    items: Vec<DependencyItem>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DependencyItem {
    name: String,
    details: String,
    version: String,
    license: String,
    source_url: String,
    source_kind: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DependencyMetadata {
    name: &'static str,
    version: &'static str,
    license: &'static str,
    source_url: &'static str,
    source_kind: &'static str,
}

/// The build manifest and generated metadata are immutable for this process.
pub(super) fn dependency_count() -> usize {
    dependency_rows().len()
}

pub(in crate::ui::views::settings) fn preview_dependencies() -> impl Iterator<Item = [&'static str; 5]> {
    dependency_rows().iter().map(|row| [
        row.name.as_str(),
        row.version.as_str(),
        row.license.as_str(),
        row.source_url.as_str(),
        row.source_kind.as_str(),
    ])
}

fn dependency_rows() -> &'static [DependencyItem] {
    static ROWS: std::sync::OnceLock<Vec<DependencyItem>> = std::sync::OnceLock::new();
    ROWS.get_or_init(|| {
        distinct_dependencies(
            parse_dependency_groups(CARGO_MANIFEST, DEPENDENCY_METADATA).unwrap_or_default(),
        )
    })
}

fn distinct_dependencies(groups: Vec<DependencyGroup>) -> Vec<DependencyItem> {
    let mut by_identity = std::collections::HashMap::<_, usize>::new();
    let mut rows: Vec<DependencyItem> = Vec::new();
    for item in groups.into_iter().flat_map(|group| group.items) {
        let identity = (
            item.name.clone(), item.version.clone(), item.license.clone(),
            item.source_kind.clone(), item.source_url.clone(),
        );
        if let Some(&index) = by_identity.get(&identity) {
            let description = &mut rows[index].details;
            if !item.details.is_empty() && !description.lines().any(|line| line == item.details) {
                if !description.is_empty() {
                    description.push('\n');
                }
                description.push_str(&item.details);
            }
        } else {
            by_identity.insert(identity, rows.len());
            rows.push(item);
        }
    }
    rows
}

pub(super) fn open_dependencies_modal(cx: &mut App) {
    cx.update_global(|state: &mut SettingsPageState, _cx| {
        state.open_about_dependencies();
    });
}

pub(super) fn render_dependencies_modal(
    colors: &ThemeColors,
    _i18n: &I18n,
    settings: &SettingsPageState,
    window_width: Pixels,
    window_height: Pixels,
) -> AnyElement {
    let close = |cx: &mut App| cx.update_global(|s: &mut SettingsPageState, _| s.close_about_dependencies());
    let scroll = settings.about_dependencies_scroll_handle.clone();
    let handle = settings.about_dependencies_dismiss.clone();
    let key_dismiss = handle.clone();
    let title_dismiss = handle.clone();
    let done_dismiss = handle.clone();
    let font = match settings.font_source.as_ref() {
        crate::config::settings::FONT_SOURCE_LOCAL => settings.local_font_family.clone(),
        crate::config::settings::FONT_SOURCE_SYSTEM => settings.system_font_family.clone(),
        _ => "".into(),
    };
    let font = if font.is_empty() { t!("AboutSection.dependencies.system_default") } else { font };
    let (width, height) = dependency_modal_size_px(window_width / px(1.), window_height / px(1.));
    let system = colors.system_actions();
    let card = dialog::container(colors, px(width)).max_h(px(height))
        .capture_key_down(move |event, window, cx| {
            if event.keystroke.key.as_str() == "escape" {
                key_dismiss.dismiss(cx);
                window.prevent_default();
                cx.stop_propagation();
            }
        })
        .child(dialog::title_bar(colors, t!("AboutPage.fonts_and_dependencies"), move |cx| title_dismiss.dismiss(cx)))
        .child(
            div().id("about-dependencies-body").min_h(px(0.)).flex_shrink()
                .overflow_y_scrollbar().track_scroll(&scroll)
                .pl(px(24.)).pr(px(32.)).pt(px(6.)).pb(px(18.))
                .child(DependencyBrowser { colors: *colors, font, scroll }),
        )
        .child(dialog::actions(
            colors,
            div(),
            button::primary_button(&system, "about-dependencies-done", t!("AgreementUi.done"))
                .h(px(34.)).min_w(px(76.))
                .on_click(move |event, _, cx| { if event.standard_click() { done_dismiss.dismiss(cx); } }),
        ));
    modal::dismissible_layer(card, colors.bg, Rc::new(close), modal::DismissOptions::default().with_handle(handle))
}

fn dependency_modal_size_px(window_width: f32, window_height: f32) -> (f32, f32) {
    ((window_width * 0.94).min(650.0).max(0.0), (window_height * 0.90).max(0.0))
}

#[derive(IntoElement)]
struct DependencyBrowser {
    colors: ThemeColors,
    font: SharedString,
    scroll: ScrollHandle,
}

struct DependencyResults {
    colors: ThemeColors,
    font: SharedString,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl RenderOnce for DependencyBrowser {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        window.use_keyed_state("about-dependency-filter", cx, |window, cx| {
            let input = cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                input.set_placeholder(t!("AboutSection.dependencies.search"), cx);
                input
            });
            let focus = input.read(cx).focus_handle(cx);
            window.on_next_frame(move |window, cx| {
                if cx.global::<SettingsPageState>().about_dependencies_open {
                    focus.focus(window, cx);
                }
            });
            let subscription = cx.subscribe(&input, move |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    self.scroll.set_offset(point(px(0.), px(0.)));
                }
                if matches!(event, InputEvent::Change | InputEvent::Focus | InputEvent::Blur) {
                    cx.notify();
                }
            });
            DependencyResults { colors: self.colors, font: self.font, input, _subscription: subscription }
        })
    }
}

impl Render for DependencyResults {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.colors;
        let input = self.input.clone();
        let query = input.read(cx).value().trim().to_lowercase();
        let wide = window.viewport_size().width > px(760.);
        let rows = dependency_rows();
        let count = rows.len().to_string();
        let summary = t!("AboutSection.dependencies.summary", font = self.font.as_ref(), count = &count);
        let mut content = v_stack().w_full().min_w(px(0.))
            .child(div().text_size(px(13.)).line_height(px(22.)).text_color(c.text_secondary).child(summary))
            .child(dependency_search_field(&c, &input));
        let mut any = false;
        for (index, row) in rows.iter().enumerate().filter(|(_, row)| matches_dependency(row, &query)) {
            any = true;
            content = content.child(dependency_row(&c, index, row, wide));
        }
        content.when(!any, |panel| panel.child(v_stack().w_full().items_center().py(px(48.)).gap(px(9.))
            .child(themed_icon(lucide_gpui::icon!(inbox), 30., c.text_secondary))
            .child(div().text_size(px(13.)).line_height(px(22.75)).py(px(3.)).text_color(c.text_secondary).child(t!("AboutSection.dependencies.empty")))))
    }
}

pub(in crate::ui::views::settings) fn dependency_search_field(
    c: &ThemeColors, input: &Entity<InputState>,
) -> Div {
    h_stack().w_full().h(px(39.)).mt(px(16.)).mb(px(8.))
        .items_center().gap(px(7.)).px(px(11.)).rounded(px(10.))
        .border_1().border_color(c.border).bg(c.surface)
        .child(themed_icon(lucide_gpui::icon!(search), 16., c.text_secondary))
        .child(Input::new(input).min_w(px(0.)).w_full().h(px(37.))
            .appearance(false).bordered(false).focus_bordered(false).text_size(px(13.)))
}

fn dependency_name(
    c: &ThemeColors,
    id: impl Into<ElementId>,
    title: SharedString,
    linked: bool,
    follow: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    let title = div().min_w(px(0.)).line_height(px(20.)).text_size(px(13.))
        .font_weight(FontWeight::MEDIUM).child(title);
    let ink = c.system_actions().accent_text;
    h_stack().id(id).min_w(px(0.)).items_center().gap(px(4.)).child(title)
        .when(linked, |name| {
            name.tab_index(0).cursor_pointer()
                .hover(move |style| style.text_color(ink).underline())
                .focus_visible(move |style| style.text_color(ink).underline())
                .child(themed_icon(lucide_gpui::icon!(arrow_up_right), 12., c.text_primary))
                .on_click(move |event, _, cx| {
                    if event.standard_click() { follow(cx); }
                })
        })
}

fn matches_dependency(item: &DependencyItem, query: &str) -> bool {
    query.is_empty() || [&item.name, &item.version, &item.license, &item.source_url, &item.source_kind]
        .iter().any(|value| value.to_lowercase().contains(query))
}

fn dependency_row(c: &ThemeColors, index: usize, item: &DependencyItem, wide: bool) -> Div {
    let url = item.source_url.clone();
    let linked = url.starts_with("https://");
    dependency_row_contents(
        c, ("dependency-source", index), item.name.clone().into(), item.version.clone().into(),
        &item.license, &item.source_kind, linked, Some(&item.details), wide,
        move |cx| cx.open_url(url.as_str()),
    )
}

pub(in crate::ui::views::settings) fn dependency_row_contents(
    c: &ThemeColors,
    id: impl Into<ElementId>,
    title: SharedString,
    version: SharedString,
    license: &str,
    source: &str,
    linked: bool,
    details: Option<&str>,
    wide: bool,
    follow: impl Fn(&mut App) + 'static,
) -> Div {
    let source = match source {
        "registry" => t!("AboutSection.dependencies.source_registry"),
        "git" => t!("AboutSection.dependencies.source_git"),
        "path" => t!("AboutSection.dependencies.source_path"),
        other => SharedString::from(other.to_owned()),
    };
    let license: SharedString = if license.is_empty() {
        t!("AboutSection.dependencies.unknown")
    } else { license.to_owned().into() };
    let text = |label: SharedString| div().min_w(px(0.)).line_height(px(20.)).text_size(px(13.)).child(label);
    let label = dependency_name(c, id, title, linked, follow);
    let name = if let Some(details) = details.filter(|details| linked && !details.is_empty()) {
        Tooltip::new(SharedString::from(details.to_owned())).attach(label).into_any_element()
    } else {
        label.into_any_element()
    };
    v_stack().w_full().py(px(12.)).gap(px(4.)).border_b_1().border_color(c.border)
        .child(h_stack().w_full().items_center().gap(px(12.))
            .child(v_stack().flex_1().min_w(px(0.)).gap(px(3.)).child(name)
                .child(text(source).text_size(px(12.)).text_color(c.text_secondary)))
            .child(text(version).w(if wide { relative(0.21) } else { px(80.).into() }))
            .when(wide, |row| row.child(text(license.clone()).w(relative(0.38)).text_right().text_color(c.text_secondary))))
        .when(!wide, |row| row.child(text(license).text_color(c.text_secondary)))
}

fn parse_dependency_groups(
    manifest: &str,
    metadata: &[DependencyMetadata],
) -> Result<Vec<DependencyGroup>, toml::de::Error> {
    let value = toml::from_str::<toml::Value>(manifest)?;
    let mut groups = Vec::new();

    collect_dependency_group(
        &value,
        "dependencies",
        "dependencies",
        metadata,
        &mut groups,
    );
    collect_dependency_group(
        &value,
        "build-dependencies",
        "build-dependencies",
        metadata,
        &mut groups,
    );
    collect_dependency_group(
        &value,
        "dev-dependencies",
        "dev-dependencies",
        metadata,
        &mut groups,
    );

    if let Some(targets) = value.get("target").and_then(toml::Value::as_table) {
        let mut target_names = targets.keys().cloned().collect::<Vec<_>>();
        target_names.sort();
        for target_name in target_names {
            let Some(target_value) = targets.get(&target_name) else {
                continue;
            };
            collect_dependency_group(
                target_value,
                "dependencies",
                &format!("target.'{target_name}'.dependencies"),
                metadata,
                &mut groups,
            );
        }
    }

    Ok(groups)
}

fn collect_dependency_group(
    value: &toml::Value,
    key: &str,
    group_name: &str,
    metadata: &[DependencyMetadata],
    groups: &mut Vec<DependencyGroup>,
) {
    let Some(table) = value.get(key).and_then(toml::Value::as_table) else {
        return;
    };

    let mut items = table
        .iter()
        .map(|(name, value)| DependencyItem {
            name: name.to_string(),
            details: dependency_details(value),
            version: dependency_version(value)
                .or_else(|| metadata_field(metadata, name, |item| item.version))
                .unwrap_or_default(),
            license: metadata_field(metadata, name, |item| item.license).unwrap_or_default(),
            source_url: metadata_field(metadata, name, |item| item.source_url)
                .or_else(|| dependency_source_url(name, value))
                .unwrap_or_default(),
            source_kind: metadata_field(metadata, name, |item| item.source_kind)
                .or_else(|| dependency_source_kind(value))
                .unwrap_or_default(),
        })
        .collect::<Vec<_>>();
    items.sort_by_key(|item| item.name.to_ascii_lowercase());

    if !items.is_empty() {
        groups.push(DependencyGroup {
            name: group_name.to_string(),
            items,
        });
    }
}

fn metadata_field(
    metadata: &[DependencyMetadata],
    name: &str,
    field: impl Fn(&DependencyMetadata) -> &'static str,
) -> Option<String> {
    metadata
        .iter()
        .find(|item| item.name.eq_ignore_ascii_case(name))
        .map(field)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
}

fn dependency_version(value: &toml::Value) -> Option<String> {
    match value {
        toml::Value::String(version) => Some(version.clone()),
        toml::Value::Table(table) => table
            .get("version")
            .and_then(toml::Value::as_str)
            .map(str::to_string),
        _ => None,
    }
}

fn dependency_source_url(name: &str, value: &toml::Value) -> Option<String> {
    if let toml::Value::Table(table) = value {
        if let Some(git) = table.get("git").and_then(toml::Value::as_str) {
            return Some(clean_git_url(git));
        }

        if table.get("path").is_some() {
            return None;
        }
    }

    Some(format!("https://crates.io/crates/{name}"))
}

fn dependency_source_kind(value: &toml::Value) -> Option<String> {
    match value {
        toml::Value::String(_) => Some("registry".to_string()),
        toml::Value::Table(table) if table.get("git").is_some() => Some("git".to_string()),
        toml::Value::Table(table) if table.get("path").is_some() => Some("path".to_string()),
        toml::Value::Table(table) if table.get("version").is_some() => Some("registry".to_string()),
        _ => None,
    }
}

fn clean_git_url(url: &str) -> String {
    let without_prefix = url.strip_prefix("git+").unwrap_or(url);
    without_prefix
        .split(['?', '#'])
        .next()
        .unwrap_or(without_prefix)
        .to_string()
}

fn dependency_details(value: &toml::Value) -> String {
    match value {
        toml::Value::String(version) => version.clone(),
        toml::Value::Table(table) => ordered_dependency_table_keys(table)
            .into_iter()
            .map(|(key, value)| format!("{key} = {}", dependency_value(value)))
            .collect::<Vec<_>>()
            .join(", "),
        other => dependency_value(other),
    }
}

fn ordered_dependency_table_keys<'a>(
    table: &'a toml::map::Map<String, toml::Value>,
) -> Vec<(&'a str, &'a toml::Value)> {
    let preferred_order = [
        "version",
        "path",
        "git",
        "branch",
        "tag",
        "rev",
        "features",
        "default-features",
    ];
    let mut entries = Vec::with_capacity(table.len());

    for key in preferred_order {
        if let Some(value) = table.get(key) {
            entries.push((key, value));
        }
    }

    let mut remaining = table
        .iter()
        .filter(|(key, _value)| !preferred_order.contains(&key.as_str()))
        .map(|(key, value)| (key.as_str(), value))
        .collect::<Vec<_>>();
    remaining.sort_by_key(|(key, _value)| key.to_ascii_lowercase());
    entries.extend(remaining);

    entries
}

fn dependency_value(value: &toml::Value) -> String {
    match value {
        toml::Value::String(value) => format!("\"{value}\""),
        toml::Value::Integer(value) => value.to_string(),
        toml::Value::Float(value) => value.to_string(),
        toml::Value::Boolean(value) => value.to_string(),
        toml::Value::Datetime(value) => value.to_string(),
        toml::Value::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(dependency_value)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        toml::Value::Table(table) => format!(
            "{{ {} }}",
            ordered_dependency_table_keys(table)
                .into_iter()
                .map(|(key, value)| format!("{key} = {}", dependency_value(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DependencyItem, DependencyMetadata, dependency_modal_size_px, matches_dependency, parse_dependency_groups,
    };

    #[test]
    fn dependency_modal_size_fits_small_windows() {
        assert_eq!(dependency_modal_size_px(1200.0, 900.0), (650.0, 810.0));
        for (w, h, expected_w, expected_h) in [(420., 360., 394.8, 324.), (280., 240., 263.2, 216.)] {
            let (width, height) = dependency_modal_size_px(w, h);
            assert!((width - expected_w).abs() < 0.01);
            assert!((height - expected_h).abs() < 0.01);
        }
    }

    #[test]
    fn search_uses_real_name_version_license_and_source() {
        let item = DependencyItem {
            name: "serde_json".into(), version: "1.2.3".into(), license: "MIT OR Apache-2.0".into(),
            source_url: "https://github.com/serde-rs/json".into(), source_kind: "registry".into(),
            details: "features = [\"preserve_order\"]".into(),
        };
        for term in ["", "serde", "1.2.3", "apache-2.0", "github.com", "registry"] {
            assert!(matches_dependency(&item, term), "{term}");
        }
        assert!(!matches_dependency(&item, "does-not-exist"));
        assert!(!matches_dependency(&item, "preserve_order"));
    }

    #[test]
    fn parse_dependency_groups_preserves_inline_table_details() {
        let manifest = r#"
[dependencies]
serde = { version = "1.0", features = ["derive", "rc"] }
gpui = { path = "crates/gpui/gpui" }
simple = "0.1"

[build-dependencies]
chrono = "0.4"

[target.'cfg(windows)'.dependencies]
winreg = "0.56"
"#;

        let groups = parse_dependency_groups(manifest, &[]).expect("manifest should parse");

        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].name, "dependencies");
        assert_eq!(groups[0].items[0].name, "gpui");
        assert_eq!(groups[0].items[0].details, "path = \"crates/gpui/gpui\"");
        assert_eq!(groups[0].items[1].name, "serde");
        assert_eq!(
            groups[0].items[1].details,
            "version = \"1.0\", features = [\"derive\", \"rc\"]"
        );
        assert_eq!(groups[0].items[2].name, "simple");
        assert_eq!(groups[0].items[2].details, "0.1");
        assert_eq!(groups[1].name, "build-dependencies");
        assert_eq!(groups[2].name, "target.'cfg(windows)'.dependencies");
    }

    #[test]
    fn parse_dependency_groups_adds_license_and_source_metadata() {
        let manifest = r#"
[dependencies]
serde = { version = "1.0", features = ["derive"] }
gpui = { path = "crates/gpui/gpui" }
"#;
        let metadata = [
            DependencyMetadata {
                name: "serde",
                version: "1.0.219",
                license: "MIT OR Apache-2.0",
                source_url: "https://github.com/serde-rs/serde",
                source_kind: "registry",
            },
            DependencyMetadata {
                name: "gpui",
                version: "0.1.0",
                license: "Apache-2.0",
                source_url: "https://github.com/zed-industries/zed",
                source_kind: "path",
            },
        ];

        let groups = parse_dependency_groups(manifest, &metadata)
            .expect("manifest should parse");

        let gpui = &groups[0].items[0];
        assert_eq!(gpui.name, "gpui");
        assert_eq!(gpui.license, "Apache-2.0");
        assert_eq!(gpui.source_url, "https://github.com/zed-industries/zed");
        assert_eq!(gpui.source_kind, "path");

        let serde = &groups[0].items[1];
        assert_eq!(serde.name, "serde");
        assert_eq!(serde.license, "MIT OR Apache-2.0");
        assert_eq!(serde.source_url, "https://github.com/serde-rs/serde");
        assert_eq!(serde.source_kind, "registry");
    }
}
