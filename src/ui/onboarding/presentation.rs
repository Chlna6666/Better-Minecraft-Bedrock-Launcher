use std::{rc::Rc, sync::Arc, time::Duration};

use gpui::prelude::FluentBuilder as _;
use gpui::*;

use crate::config::settings::{THEME_MODE_DARK, THEME_MODE_LIGHT, THEME_MODE_SYSTEM};
use crate::i18n::{Locale, LocalizedText, catalog};
use crate::ui::animation::{self, SectionMotion};
use crate::ui::components::{
    button::{command, ghost_button, selectable},
    dropdown::{Dropdown, DropdownOption},
    icon::themed_icon,
    modal,
    scroll::ScrollableElement as _,
    tabs::{TabItem, Tabs},
    toast,
    toggle_switch::ToggleSwitch,
};
use crate::ui::state::{agreement::AgreementState, i18n::I18n, theme::ThemeState};
use crate::ui::theme::ThemeColors;
use crate::ui::views::settings::{
    apply_onboarding_language, onboarding_language_code, state::SettingsPageState,
    toggle_usage_stats,
};

use super::{
    coach,
    lesson_copy::{AccountSection, Topic},
    state::OnboardingTourState,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Page {
    #[default]
    Welcome,
    Agreement,
    Topics,
    Lesson(Topic),
}
impl Page {
    fn index(self) -> usize {
        match self {
            Self::Welcome => 0,
            Self::Agreement => 1,
            Self::Topics => 2,
            Self::Lesson(topic) => topic as usize + 3,
        }
    }

    fn back(self) -> Self {
        match self {
            Self::Welcome | Self::Agreement => Self::Welcome,
            Self::Topics => Self::Agreement,
            Self::Lesson(_) => Self::Topics,
        }
    }
}

struct Draft {
    page: Page,
    greeting_start: Option<std::time::Instant>,
    account_section: AccountSection,
    language: &'static str,
    system_locale: Locale,
    appearance_override: Option<&'static str>,
    preview_stats: bool,
    stats_details: bool,
    legal_document: Option<Arc<crate::ui::components::markdown::Document>>,
    legal_scroll: ScrollHandle,
    legal_saving: bool,
    legal_error: bool,
}
impl Draft {
    fn locale(&self) -> Locale {
        Locale::from_code(self.language).unwrap_or(self.system_locale)
    }
}

#[derive(Clone)]
struct Session {
    state: Entity<Draft>,
    view: EntityId,
    preview: bool,
}

impl Session {
    fn show(&self, page: Page, cx: &mut App) {
        self.state.update(cx, |state, _| {
            state.greeting_start = None;
            state.page = page;
            state.account_section = AccountSection::Switch;
            if page == Page::Agreement {
                state.legal_document = Some(crate::ui::state::agreement::localized_document(
                    state.locale(),
                ));
                state.legal_scroll = ScrollHandle::new();
                state.legal_error = false;
            }
        });
        cx.notify(self.view);
    }

    fn accept_agreement(&self, cx: &mut App) {
        let draft = self.state.read(cx);
        if draft.page != Page::Agreement || draft.legal_saving {
            return;
        }
        if !self.preview && cx.global::<AgreementState>().accepted {
            self.show(Page::Topics, cx);
            return;
        }
        if draft.legal_document.is_none() {
            return;
        }
        if self.preview {
            self.show(Page::Topics, cx);
            return;
        }
        self.state.update(cx, |draft, _| {
            draft.legal_saving = true;
            draft.legal_error = false;
        });
        cx.notify(self.view);
        let session = self.clone();
        cx.spawn(async move |cx| {
            let result = crate::tasks::runtime::blocking::run_io(
                crate::config::agreement::accept_current_agreement,
            )
            .await;
            let success = matches!(result, Ok(Ok(())));
            let _ = cx.update(|cx| {
                session.state.update(cx, |draft, _| {
                    draft.legal_saving = false;
                    draft.legal_error = !success;
                });
                if success {
                    cx.update_global(|agreement: &mut AgreementState, _| agreement.accept());
                    session.show(Page::Topics, cx);
                } else {
                    cx.notify(session.view);
                }
            });
        })
        .detach();
    }

    fn choose(&self, code: &'static str, cx: &mut App) {
        // Selecting a language is an explicit preference, independent of completing the guide.
        if !self.preview && onboarding_language_code(cx) != code {
            apply_onboarding_language(code, cx);
        }
        self.state.update(cx, |state, _| {
            state.greeting_start = None;
            state.language = code;
        });
        cx.notify(self.view);
    }

    fn choose_appearance(&self, mode: &'static str, cx: &mut App) {
        if !self.preview {
            ThemeState::set_mode_global(mode, cx);
        }
        self.state.update(cx, |state, _| {
            state.greeting_start = None;
            state.appearance_override = Some(mode);
        });
        cx.notify(self.view);
    }
}

pub(crate) const LANGUAGE_SELECT_ID: &str = "welcome-guide-language";

pub fn render_onboarding_tour(
    state: &OnboardingTourState,
    window: &mut Window,
    cx: &App,
) -> AnyElement {
    let colors = cx.global::<ThemeState>().colors(window.animation_time());
    if let Some(topic) = state.coach {
        return coach::render(topic, colors, window, cx);
    }
    Guide {
        colors,
        generation: state.generation,
        preview: false,
        start_at_topics: state.start_at_topics,
        exit: Rc::new(super::finish),
        error: state.error.clone(),
    }
    .into_any_element()
}

pub(crate) fn preview(colors: ThemeColors, close: impl Fn(&mut App) + 'static) -> AnyElement {
    Guide {
        colors,
        generation: 0,
        preview: true,
        start_at_topics: false,
        exit: Rc::new(close),
        error: None,
    }
    .into_any_element()
}

#[derive(IntoElement)]
struct Guide {
    colors: ThemeColors,
    generation: usize,
    preview: bool,
    start_at_topics: bool,
    exit: Rc<dyn Fn(&mut App)>,
    error: Option<LocalizedText>,
}

impl RenderOnce for Guide {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = self.colors;
        let preview = self.preview;
        let prefix = if preview {
            "guide-preview-draft"
        } else {
            "guide-live-draft"
        };
        let view = window.current_view();
        let now = window.animation_time();
        let state = window.use_keyed_state((prefix, self.generation), cx, |_, cx| {
            let system_locale = if preview {
                cx.global::<I18n>().locale()
            } else {
                cx.global::<OnboardingTourState>().system_locale
            };
            Draft {
                greeting_start: (!self.start_at_topics && !crate::core::ui_prefs::reduced_motion())
                    .then_some(now),
                page: if self.start_at_topics {
                    Page::Topics
                } else {
                    Page::Welcome
                },
                language: if preview {
                    "system"
                } else {
                    onboarding_language_code(cx)
                },
                system_locale,
                appearance_override: None,
                preview_stats: true,
                stats_details: false,
                legal_document: None,
                legal_scroll: ScrollHandle::new(),
                legal_saving: false,
                legal_error: false,
                account_section: AccountSection::Switch,
            }
        });
        let draft = state.read(cx);
        let page = draft.page;
        let account_section = draft.account_section;
        let agreement_accepted = !preview && cx.global::<AgreementState>().accepted;
        let legal_can_accept = (agreement_accepted || draft.legal_document.is_some()) && !draft.legal_saving;
        let legal_saving = draft.legal_saving;
        let legal_error = draft.legal_error;
        let locale = draft.locale();
        let system_locale = draft.system_locale;
        let language = draft.language;
        let theme = cx.global::<ThemeState>();
        let appearance = draft.appearance_override.unwrap_or(if theme.follow_system {
            THEME_MODE_SYSTEM
        } else if theme.target_dark {
            THEME_MODE_DARK
        } else {
            THEME_MODE_LIGHT
        });
        let c = if preview && draft.appearance_override.is_some() {
            let dark = match appearance {
                THEME_MODE_DARK => true,
                THEME_MODE_LIGHT => false,
                _ => matches!(
                    window.appearance(),
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                ),
            };
            ThemeColors::new(f32::from(dark), theme.accent)
        } else {
            c
        };
        let full = matches!(page, Page::Welcome | Page::Agreement);
        let first_welcome = page == Page::Welcome && draft.greeting_start.is_some();
        let opening =
            super::greeting::phase(window, draft.greeting_start, preview, self.generation);
        let welcome_dark = if preview {
            c.bg.l < 0.5
        } else {
            theme.target_dark
        };
        let session = Session {
            state,
            view,
            preview,
        };
        let narrow = window.viewport_size().width < px(680.);
        let short = window.viewport_size().height < px(620.);
        let edge = px(if narrow { 12. } else { 28. });
        let closer = modal::DismissHandle::default();
        let brand = h_stack()
            .gap(px(8.))
            .items_center()
            .child(brand_logo(26.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(14.))
                    .child("BMCBL"),
            );
        let step = match page {
            Page::Welcome => Some(1),
            Page::Agreement => Some(2),
            _ => None,
        };
        let header_label = text(locale, if preview { "preview" } else { "guide" });
        let header = h_stack()
            .w_full()
            .min_h(px(50.))
            .items_center()
            .justify_between()
            .gap(px(10.))
            .px(edge)
            .when(full && cfg!(target_os = "windows"), |bar| {
                bar.window_control_area(WindowControlArea::Drag)
            })
            .child(brand)
            .children((preview || step.is_some()).then(|| {
                div()
                    .text_size(px(12.))
                    .text_color(c.text_muted)
                    .child(if let Some(step) = step {
                        SharedString::from(format!("{header_label} · {step}/2"))
                    } else {
                        header_label
                    })
            }));
        let panel = match page {
            Page::Welcome => v_stack()
                .w_full()
                .items_center()
                .gap(px(if short { 16. } else { 23. }))
                .child(welcome(c, locale, short, narrow, opening))
                .child(language_picker(
                    c,
                    locale,
                    system_locale,
                    language,
                    &session,
                    window.viewport_size().width,
                ))
                .child(appearance_picker(
                    &c,
                    locale,
                    welcome_dark,
                    appearance == THEME_MODE_SYSTEM,
                    &session,
                ))
                .into_any_element(),
            Page::Agreement => agreement_page(c, locale, &session, narrow, cx),
            Page::Topics => topics_page(c, locale, &session, narrow, cx),
            Page::Lesson(topic) => lesson_page(c, locale, topic, account_section, &session, window),
        };
        let stage_motion = animation::section_entrance(
            window,
            if preview {
                "guide-preview-motion"
            } else {
                "guide-live-motion"
            },
            page.index(),
            SectionMotion {
                duration: Duration::from_millis(215),
                travel: 14.,
                from_opacity: 0.48,
            },
        );
        let footer_actions = match page {
            Page::Welcome => {
                let go = session.clone();
                primary(
                    &c,
                    "guide-continue",
                    text(locale, "continue"),
                    lucide_gpui::icon!(arrow_right),
                )
                .debug_selector(|| "guide-continue".to_string())
                .on_click(move |event, _, cx| {
                    if event.standard_click() {
                        go.show(Page::Agreement, cx);
                    }
                })
                .into_any_element()
            }
            Page::Agreement => {
                let go = session.clone();
                let label = if legal_saving {
                    text(locale, "agreement_saving")
                } else if agreement_accepted {
                    text(locale, "continue")
                } else {
                    copy(locale, "UserAgreement.accept_button")
                };
                if legal_can_accept {
                    primary(
                        &c,
                        "guide-agreement-accept",
                        label,
                        lucide_gpui::icon!(arrow_right),
                    )
                    .debug_selector(|| "guide-agreement-accept".to_string())
                    .on_click(move |event, _, cx| {
                        if event.standard_click() {
                            go.accept_agreement(cx);
                        }
                    })
                    .into_any_element()
                } else {
                    div()
                        .h(px(42.))
                        .rounded(px(12.))
                        .px(px(16.))
                        .flex()
                        .items_center()
                        .bg(c.surface)
                        .text_color(c.text_muted)
                        .child(label)
                        .into_any_element()
                }
            }
            Page::Topics if !preview && cx.global::<SettingsPageState>().stats_saving => {
                crate::ui::components::button::disabled_command(&c, text(locale, "finish"), false, false)
                    .h(px(38.))
                    .into_any_element()
            }
            Page::Topics => {
                let finish = closer.clone();
                command(&c, "guide-enter-launcher", false)
                    .h(px(38.))
                    .child(text(locale, "finish"))
                    .on_click(move |event, window, cx| {
                        if event.standard_click() {
                            finish.dismiss(cx);
                            window.refresh();
                        }
                    })
                    .into_any_element()
            }
            Page::Lesson(topic) => {
                let next_session = session.clone();
                let next = match topic {
                    Topic::InstallDirectory => Some((Topic::Game, "install_steps")),
                    Topic::Mods => Some((Topic::LeviLamina, "loader_steps")),
                    _ => None,
                };
                h_stack()
                    .items_center()
                    .gap(px(9.))
                    .flex_wrap()
                    .justify_end()
                    .children(next.map(|(topic, next_label)| {
                        ghost_button(&c, "guide-next-topic", text(locale, next_label)).on_click(
                            move |event, _, cx| {
                                if event.standard_click() {
                                    next_session.show(Page::Lesson(topic), cx);
                                }
                            },
                        )
                    }))
                    .child(
                        primary(
                            &c,
                            "guide-open-destination",
                            text(locale, "open_page"),
                            lucide_gpui::icon!(arrow_right),
                        )
                        .on_click(move |event, window, cx| {
                            if !event.standard_click() {
                                return;
                            }
                            if preview {
                                toast::success(cx, text(locale, "preview_only"));
                            } else {
                                coach::begin(topic, window, cx);
                            }
                        }),
                    )
                    .into_any_element()
            }
        };
        let back_session = session.clone();
        let footer = h_stack()
            .w_full()
            .min_h(px(64.))
            .flex_none()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(9.))
            .border_t_1()
            .border_color(c.border)
            .px(edge)
            .py(px(8.))
            .child(
                h_stack()
                    .gap(px(6.))
                    .flex_wrap()
                    .items_center()
                    .children(
                        (!legal_saving
                            && (matches!(page, Page::Agreement | Page::Lesson(_))
                                || (page == Page::Topics && !self.start_at_topics)))
                            .then(|| {
                                ghost_button(&c, "guide-back", "")
                                    .debug_selector(|| "guide-back".to_string())
                                    .child(themed_icon(
                                        lucide_gpui::icon!(chevron_left),
                                        15.,
                                        c.text_primary,
                                    ))
                                    .child(text(locale, "back"))
                                    .on_click(move |event, _, cx| {
                                        if event.standard_click() {
                                            back_session.show(page.back(), cx);
                                        }
                                    })
                            }),
                    )
                    .children((page == Page::Topics).then(|| {
                        ghost_button(&c, "guide-open-appearance", "")
                            .h(px(37.))
                            .child(themed_icon(lucide_gpui::icon!(palette), 15., c.accent_text))
                            .child(text(locale, "theme_color"))
                            .on_click(move |event, window, cx| {
                                if event.standard_click() {
                                    if preview {
                                        toast::success(cx, text(locale, "preview_only"));
                                    } else {
                                        coach::begin(Topic::Appearance, window, cx);
                                    }
                                }
                            })
                    })),
            )
            .children(
                (page == Page::Agreement && preview && !legal_saving)
                    .then(|| {
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .text_color(c.text_muted)
                            .child(copy(locale, "AgreementUi.preview_not_saved"))
                    }),
            )
            .children((page == Page::Agreement && legal_error).then(|| {
                div()
                    .flex_1()
                    .text_size(px(12.))
                    .text_color(c.danger)
                    .child(text(locale, "agreement_save_error"))
            }))
            .child(footer_actions);
        let scroll = if page == Page::Agreement {
            div()
                .size_full()
                .min_h(px(0.))
                .min_w(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .px(px(if narrow { 20. } else { 44. }))
                .pt(px(if short { 10. } else { 20. }))
                .pb(px(12.))
                .child(panel)
                .into_any_element()
        } else {
            div()
                .id(("guide-scroll", page.index()))
                .size_full()
                .min_h(px(0.))
                .min_w(px(0.))
                .overflow_y_scrollbar()
                .child(
                    div()
                        .w_full()
                        .min_h_full()
                        .flex()
                        .justify_center()
                        .items_center()
                        .px(edge)
                        .py(px(if short || !full { 14. } else { 24. }))
                        .child(
                            v_stack()
                                .w_full()
                                .max_w(px(760.))
                                .items_center()
                                .min_w(px(0.))
                                .children(self.error.map(|err| {
                                    div()
                                        .mb(px(12.))
                                        .text_size(px(13.))
                                        .text_color(c.danger)
                                        .child(cx.global::<I18n>().resolve(&err))
                                }))
                                .child(panel),
                        ),
                )
                .into_any_element()
        };
        let viewport = window.viewport_size();
        let canvas = v_stack()
            .min_w(px(0.))
            .min_h(px(0.))
            .when(full, |canvas| canvas.size_full().bg(c.bg))
            .when(!full, |canvas| {
                canvas
                    .w(px(780.).min((viewport.width - px(32.)).max(px(0.))))
                    .h(px(match page {
                        Page::Topics => 620.,
                        _ => 568.,
                    })
                    .min((viewport.height - px(32.)).max(px(0.))))
                    .rounded(px(22.))
                    .bg(c.paper)
                    .border_1()
                    .border_color(c.border)
                    .shadow(vec![BoxShadow {
                        color: black().alpha(0.22),
                        offset: point(px(0.), px(16.)),
                        blur_radius: px(44.),
                        spread_radius: px(-9.),
                    }])
            })
            .text_color(c.text_primary)
            .overflow_hidden()
            .pt(px(if full { 2. } else { 9. }))
            .child(header.flex_none())
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .min_w(px(0.))
                    .overflow_hidden()
                    // The introductory mark and text own their own tracks. A parent
                    // capture would flatten the moving ink and animate live controls.
                    .child(if first_welcome || page == Page::Agreement {
                        scroll
                    } else {
                        stage_motion(scroll)
                    }),
            )
            .child(footer);
        let options = modal::DismissOptions::default()
            .explicit_close()
            .with_handle(closer);
        modal::dismissible_layer(
            canvas,
            if full { c.bg } else { c.backdrop },
            if page == Page::Topics {
                self.exit
            } else {
                Rc::new(|_| {})
            },
            if full { options.full_window() } else { options },
        )
    }
}

fn primary(
    c: &ThemeColors,
    id: &'static str,
    title: SharedString,
    icon: &'static str,
) -> Stateful<Div> {
    command(c, id, true)
        .h(px(42.))
        .px(px(16.))
        .rounded(px(12.))
        .child(title)
        .child(themed_icon(icon, 15., c.btn_primary_text))
}

pub(super) fn text(locale: Locale, key: &'static str) -> SharedString {
    catalog::initialize();
    catalog::lookup(locale, &format!("WelcomeGuide.{key}"))
        .map(|entry| SharedString::new_static(entry.text))
        .unwrap_or_else(|| key.into())
}

fn copy(locale: Locale, key: &'static str) -> SharedString {
    catalog::initialize();
    catalog::lookup(locale, key)
        .map(|entry| SharedString::new_static(entry.text))
        .unwrap_or_else(|| key.into())
}

fn title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(34.))
        .line_height(relative(1.16))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub(super) fn paragraph(c: &ThemeColors, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(15.))
        .line_height(px(23.))
        .text_color(c.text_secondary)
        .child(text.into())
}

fn brand_logo(size: f32) -> Div {
    div().size(px(size)).flex_none().child(
        img("images/logo.png")
            .size_full()
            .object_fit(ObjectFit::Contain),
    )
}

fn welcome(
    c: ThemeColors,
    locale: Locale,
    short: bool,
    narrow: bool,
    opening: super::greeting::Phase,
) -> AnyElement {
    let compact = short || narrow;
    let logo = brand_logo(if compact { 52. } else { 66. });
    let title = title(text(locale, "welcome")).text_size(px(if compact { 26. } else { 30. }));
    let promise = div()
        .max_w(px(476.))
        .child(paragraph(&c, text(locale, "promise")));
    v_stack()
        .w_full()
        .items_center()
        .text_center()
        .gap(px(if short { 6. } else { 9. }))
        .child(super::greeting::mark(logo, opening))
        .child(super::greeting::ink(
            c,
            locale,
            text(locale, "hello"),
            if compact { 48. } else { 60. },
            opening,
        ))
        .child(super::greeting::line(
            title,
            "guide-welcome-title",
            54,
            6.,
            opening,
        ))
        .child(super::greeting::line(
            promise,
            "guide-welcome-promise",
            94,
            8.,
            opening,
        ))
        .into_any_element()
}

fn language_name(locale: Locale) -> &'static str {
    match locale {
        Locale::ZhCn => "简体中文",
        Locale::ZhTw => "繁體中文",
        Locale::EnUs => "English",
        Locale::JaJp => "日本語",
        Locale::KoKr => "한국어",
    }
}

fn language_picker(
    c: ThemeColors,
    locale: Locale,
    system: Locale,
    current: &'static str,
    session: &Session,
    viewport_width: Pixels,
) -> AnyElement {
    let options = std::iter::once(("system", text(locale, "system_language")))
        .chain(
            Locale::all()
                .iter()
                .map(|&language| (language.code(), language_name(language).into())),
        )
        .collect::<Vec<(&'static str, SharedString)>>();
    let index = options
        .iter()
        .position(|(code, _)| *code == current)
        .unwrap_or(0);
    let shown: SharedString = if index == 0 {
        format!("{} · {}", options[0].1, language_name(system)).into()
    } else {
        options[index].1.clone()
    };
    let codes = options.iter().map(|(code, _)| *code).collect::<Vec<_>>();
    let language_session = session.clone();
    let width = px(336.).min((viewport_width - px(56.)).max(px(130.)));
    let control = Dropdown::new(
        LANGUAGE_SELECT_ID,
        &c,
        width,
        shown,
        options
            .into_iter()
            .map(|(_, name)| DropdownOption::from(name))
            .collect(),
        index,
        true,
        move |i, _, cx| {
            if let Some(code) = codes.get(i) {
                language_session.choose(code, cx);
            }
        },
    )
    .with_height(px(40.))
    .rounded(px(11.));
    v_stack()
        .items_center()
        .gap(px(7.))
        .child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text(locale, "language")),
        )
        .child(control)
        .into_any_element()
}

fn appearance_picker(
    c: &ThemeColors,
    locale: Locale,
    dark: bool,
    follows_system: bool,
    session: &Session,
) -> Div {
    // Keep the independent brightness toggle available even while following the OS.
    let quick = session.clone();
    let system = session.clone();
    let (mode, label, icon) = if dark {
        (THEME_MODE_LIGHT, "switch_light", lucide_gpui::icon!(sun))
    } else {
        (THEME_MODE_DARK, "switch_dark", lucide_gpui::icon!(moon))
    };
    let system_ink = if follows_system {
        c.accent_text
    } else {
        c.text_secondary
    };
    h_stack()
        .w_full()
        .items_center()
        .justify_center()
        .flex_wrap()
        .gap(px(8.))
        .child(
            ghost_button(c, "guide-quick-mode", "")
                .h(px(38.))
                .rounded(px(10.))
                .border_1()
                .border_color(c.border)
                .child(themed_icon(icon, 15., c.text_primary))
                .child(text(locale, label))
                .on_click(move |event, window, cx| {
                    if event.standard_click() {
                        quick.choose_appearance(mode, cx);
                        window.refresh();
                    }
                }),
        )
        .child(
            ghost_button(c, "guide-system-mode", "")
                .h(px(38.))
                .rounded(px(10.))
                .text_color(system_ink)
                .when(follows_system, |button| button.bg(c.accent_wash))
                .child(themed_icon(lucide_gpui::icon!(monitor), 15., system_ink))
                .child(text(locale, "system_appearance"))
                .child(div().size(px(13.)).flex_none().children(
                    follows_system.then(|| themed_icon(lucide_gpui::icon!(check), 13., system_ink)),
                ))
                .on_click(move |event, window, cx| {
                    if event.standard_click() {
                        system.choose_appearance(THEME_MODE_SYSTEM, cx);
                        window.refresh();
                    }
                }),
        )
}

fn statistics_row(c: &ThemeColors, locale: Locale, session: &Session, cx: &App) -> Div {
    let draft = session.state.read(cx);
    let expanded = draft.stats_details;
    let preview = session.preview;
    let enabled = if preview {
        draft.preview_stats
    } else {
        cx.global::<SettingsPageState>().stats_upload
    };
    let details = session.clone();
    let toggle = session.clone();
    let heading = h_stack()
        .debug_selector(move || format!("guide-statistics-{}", if enabled { "on" } else { "off" }))
        .w_full()
        .items_center()
        .gap(px(10.))
        .child(
            h_stack()
                .min_w(px(0.))
                .flex_1()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(text(locale, "stats")),
                )
                .child(
                    ghost_button(c, "guide-stats-details", text(locale, "stats_more"))
                        .h(px(30.))
                        .px(px(6.))
                        .gap(px(3.))
                        .text_size(px(12.))
                        .text_color(c.accent_text)
                        .child(themed_icon(
                            if expanded {
                                lucide_gpui::icon!(chevron_up)
                            } else {
                                lucide_gpui::icon!(chevron_down)
                            },
                            13.,
                            c.accent_text,
                        ))
                        .on_click(move |event, _, cx| {
                            if event.standard_click() {
                                details.state.update(cx, |state, _| {
                                    state.stats_details = !state.stats_details
                                });
                                cx.notify(details.view);
                            }
                        }),
                ),
        )
        .child(ToggleSwitch::new(
            "guide-stats-toggle",
            c,
            enabled,
            move |cx| {
                if toggle.preview {
                    toggle
                        .state
                        .update(cx, |state, _| state.preview_stats = !state.preview_stats);
                } else {
                    toggle_usage_stats(cx, Some(toggle.view));
                }
                cx.notify(toggle.view);
            },
        ));
    v_stack()
        .w_full()
        .min_w(px(0.))
        .gap(px(3.))
        .child(heading)
        .child(
            paragraph(c, text(locale, "stats_reason"))
                .text_size(px(13.))
                .line_height(px(19.)),
        )
        .when(expanded, |row| {
            row.child(
                paragraph(c, text(locale, "stats_data"))
                    .text_size(px(13.))
                    .line_height(px(19.)),
            )
            .child(
                h_stack().child(
                    ghost_button(c, "guide-stats-source", text(locale, "stats_source"))
                        .h(px(30.))
                        .px(px(0.))
                        .text_size(px(13.))
                        .text_color(c.accent_text)
                        .child(themed_icon(
                            lucide_gpui::icon!(arrow_up_right),
                            14.,
                            c.accent_text,
                        ))
                        .on_click(move |event, _, cx| {
                            if event.standard_click() {
                                if preview {
                                    toast::success(cx, text(locale, "preview_only"));
                                } else {
                                    cx.open_url("https://github.com/Chlna6666/Sonde");
                                }
                            }
                        }),
                ),
            )
        })
}

fn agreement_page(
    c: ThemeColors,
    locale: Locale,
    session: &Session,
    narrow: bool,
    cx: &App,
) -> AnyElement {
    use crate::ui::overlays::user_agreement::{DocumentLayout, document_body};

    let draft = session.state.read(cx);
    let Some(document) = draft.legal_document.as_ref() else {
        return div().into_any_element();
    };
    v_stack()
        .w_full()
        .max_w(px(792.))
        .flex_1()
        .min_h(px(0.))
        .gap(px(if narrow { 12. } else { 17. }))
        .child(
            title(copy(locale, "UserAgreement.title"))
                .text_size(px(if narrow { 26. } else { 32. }))
                .flex_none(),
        )
        .child(
            document_body(
                document.as_ref(),
                &c,
                c.bg.l < 0.5,
                draft.legal_scroll.clone(),
                None,
                DocumentLayout::ReadingPage { narrow },
            )
            .debug_selector(|| "guide-agreement-document".to_string())
            .flex_1()
            .border_t_1()
            .border_color(c.border)
            .pt(px(12.)),
        )
        .into_any_element()
}

fn other_topics() -> impl Iterator<Item = Topic> {
    std::iter::once(Topic::InstallDirectory)
        .chain(Topic::ALL)
        .filter(|&topic| topic != Topic::Game)
}

fn topics_page(
    c: ThemeColors,
    locale: Locale,
    session: &Session,
    narrow: bool,
    cx: &App,
) -> AnyElement {
    // Reading the steps never starts an install, dismisses the guide or changes preferences.
    let guide = session.clone();
    let intro = h_stack()
        .w_full()
        .gap(px(12.))
        .when(narrow, |row| row.flex_col().items_start())
        .when(!narrow, |row| row.items_center())
        .child(
            v_stack()
                .min_w(px(0.))
                .when(narrow, |body| body.w_full())
                .when(!narrow, |body| body.flex_1())
                .gap(px(5.))
                .child(title(Topic::Game.title(locale)).text_size(px(25.)))
                .child(
                    paragraph(&c, Topic::Game.subtitle(locale))
                        .text_size(px(14.))
                        .line_height(px(20.)),
                ),
        )
        .child(
            command(&c, ("guide-topic", Topic::Game as usize), true)
                .h(px(38.))
                .child(text(locale, "install_steps"))
                .child(themed_icon(
                    lucide_gpui::icon!(arrow_right),
                    15.,
                    c.btn_primary_text,
                ))
                .on_click(move |event, _, cx| {
                    if event.standard_click() {
                        guide.show(Page::Lesson(Topic::Game), cx);
                    }
                }),
        );
    let help = v_stack()
        .w_full()
        .border_b_1()
        .border_color(c.border)
        .child(
            div()
                .pb(px(5.))
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(c.text_secondary)
                .child(text(locale, "optional_topics")),
        )
        .children(other_topics().map(|topic| {
            let guide = session.clone();
            let id = if topic == Topic::InstallDirectory {
                ElementId::from("guide-install-directory")
            } else {
                ElementId::from(("guide-topic", topic as usize))
            };
            selectable(&c, id)
                .w_full()
                .min_h(px(38.))
                .flex()
                .items_center()
                .gap(px(12.))
                .border_t_1()
                .border_color(c.border)
                .py(px(7.))
                .px(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .child(topic.title(locale)),
                )
                .child(themed_icon(
                    lucide_gpui::icon!(chevron_right),
                    14.,
                    c.text_muted,
                ))
                .on_click(move |event, _, cx| {
                    if event.standard_click() {
                        guide.show(Page::Lesson(topic), cx);
                    }
                })
        }));
    v_stack()
        .w_full()
        .max_w(px(660.))
        .gap(px(18.))
        .child(intro)
        .child(statistics_row(&c, locale, session, cx))
        .child(help)
        .into_any_element()
}

fn topic_badge(c: &ThemeColors, topic: Topic) -> Div {
    let icon = match topic {
        Topic::Account => lucide_gpui::icon!(user_round),
        Topic::Game => lucide_gpui::icon!(download),
        Topic::Library | Topic::InstallDirectory => lucide_gpui::icon!(folder_open),
        Topic::Mods => lucide_gpui::icon!(blocks),
        Topic::LeviLamina => lucide_gpui::icon!(layers),
        Topic::Tools => lucide_gpui::icon!(wrench),
        Topic::Appearance => lucide_gpui::icon!(palette),
    };
    center()
        .size(px(39.))
        .flex_none()
        .rounded(px(10.))
        .bg(c.accent_wash)
        .child(themed_icon(icon, 19., c.accent_text))
}

fn account_sections(
    c: ThemeColors,
    locale: Locale,
    active: AccountSection,
    session: &Session,
) -> Tabs {
    let items = [
        (AccountSection::Switch, "account_switch"),
        (AccountSection::Compatibility, "account_compatibility"),
        (AccountSection::Privacy, "account_privacy"),
    ]
    .into_iter()
    .map(|(section, key)| {
        let session = session.clone();
        TabItem::new(key, text(locale, key), active == section, move |_, cx| {
            if session.state.read(cx).account_section != section {
                session
                    .state
                    .update(cx, |state, _| state.account_section = section);
                cx.notify(session.view);
            }
        })
    })
    .collect();
    Tabs::new(
        "guide-account-sections",
        &ThemeColors {
            paper: c.surface,
            accent_wash: c.paper,
            ..c
        },
        items,
    )
    .height(px(36.))
    .reference_segment()
    .embedded()
}

fn lesson_page(
    c: ThemeColors,
    locale: Locale,
    topic: Topic,
    account_section: AccountSection,
    session: &Session,
    window: &mut Window,
) -> AnyElement {
    let account = topic == Topic::Account;
    let steps = if account {
        account_section.steps(locale)
    } else {
        topic.steps(locale)
    };
    let rows = v_stack()
        .w_full()
        .mt(px(1.))
        .border_t_1()
        .border_color(c.border)
        .children(steps.iter().enumerate().map(|(index, (label, desc))| {
            h_stack()
                .w_full()
                .min_w(px(0.))
                .gap(px(14.))
                .items_start()
                .py(px(if account { 9. } else { 11. }))
                .border_b_1()
                .border_color(c.border)
                .child(
                    center()
                        .size(px(26.))
                        .flex_none()
                        .rounded_full()
                        .bg(c.surface)
                        .text_size(px(12.))
                        .text_color(c.accent_text)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child((index + 1).to_string()),
                )
                .child(
                    v_stack()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(*label),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .line_height(px(19.))
                                .text_color(c.text_secondary)
                                .child(*desc),
                        ),
                )
        }))
        .into_any_element();
    let mut page = v_stack().w_full().max_w(px(660.)).gap(px(12.));
    if account {
        let motion = animation::section_entrance(
            window,
            if session.preview {
                "guide-preview-account"
            } else {
                "guide-live-account"
            },
            account_section as usize,
            SectionMotion {
                duration: Duration::from_millis(165),
                travel: 8.,
                from_opacity: 0.65,
            },
        );
        page = page
            .child(
                h_stack()
                    .w_full()
                    .items_center()
                    .gap(px(12.))
                    .child(topic_badge(&c, topic))
                    .child(
                        v_stack()
                            .min_w(px(0.))
                            .flex_1()
                            .gap(px(2.))
                            .child(title(topic.title(locale)).text_size(px(25.)))
                            .child(
                                paragraph(&c, topic.subtitle(locale))
                                    .text_size(px(13.))
                                    .line_height(px(19.)),
                            ),
                    ),
            )
            .child(account_sections(c, locale, account_section, session))
            .child(motion(rows));
    } else {
        page = page
            .child(topic_badge(&c, topic))
            .child(title(topic.title(locale)))
            .child(paragraph(&c, topic.subtitle(locale)))
            .child(rows);
    }
    page.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn agreement_accepts_explicitly_without_scrolling(cx: &mut TestAppContext) {
        struct GuideProbe;
        impl Render for GuideProbe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                preview(ThemeColors::new(0., None), |_| {})
            }
        }
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
            cx.set_global(AgreementState::default());
        });
        let (_, visual) = cx.add_window_view(|_, _| GuideProbe);
        visual.simulate_resize(size(px(1069.), px(660.)));
        visual.run_until_parked();
        let next = visual.debug_bounds("guide-continue").expect("welcome");
        visual.simulate_click(next.center(), Modifiers::none());
        visual.run_until_parked();

        // No wheel events or scroll gestures: the whole document remains readable,
        // while the explicitly labelled action is already available.
        for viewport in [
            size(px(1069.), px(660.)),
            size(px(420.), px(520.)),
            size(px(760.), px(380.)),
        ] {
            visual.simulate_resize(viewport);
            visual.run_until_parked();
            let document = visual.debug_bounds("guide-agreement-document").expect("readable terms");
            let accept = visual.debug_bounds("guide-agreement-accept").expect("enabled action");
            assert!(document.size.height > px(0.) && document.bottom() <= accept.top());
            assert!(accept.bottom() <= viewport.height);
            visual.simulate_keystrokes("escape");
            assert!(visual.debug_bounds("guide-agreement-accept").is_some());
        }

        let back = visual.debug_bounds("guide-back").expect("back");
        visual.simulate_click(back.center(), Modifiers::none());
        visual.run_until_parked();
        assert!(visual.debug_bounds("guide-continue").is_some());
        assert!(visual.debug_bounds("guide-agreement-accept").is_none());
        visual.update(|_, cx| assert!(!cx.global::<AgreementState>().accepted));

        let next = visual.debug_bounds("guide-continue").unwrap();
        visual.simulate_click(next.center(), Modifiers::none());
        visual.run_until_parked();
        let accept = visual.debug_bounds("guide-agreement-accept").unwrap();
        visual.simulate_click(accept.center(), Modifiers::none());
        visual.run_until_parked();
        assert!(visual.debug_bounds("guide-statistics-on").is_some());
        // A preview records no real consent even when its action is clicked.
        visual.update(|_, cx| assert!(!cx.global::<AgreementState>().accepted));

        let back = visual.debug_bounds("guide-back").unwrap();
        visual.simulate_click(back.center(), Modifiers::none());
        visual.run_until_parked();
        let accept = visual.debug_bounds("guide-agreement-accept").unwrap();
        let document = visual.debug_bounds("guide-agreement-document").unwrap().center();
        // Focus the action but release outside it: this must not accept.
        visual.simulate_mouse_down(accept.center(), MouseButton::Left, Modifiers::none());
        visual.simulate_mouse_move(document, Some(MouseButton::Left), Modifiers::none());
        visual.simulate_mouse_up(document, MouseButton::Left, Modifiers::none());
        visual.run_until_parked();
        assert!(visual.debug_bounds("guide-agreement-accept").is_some());
        visual.simulate_event(KeyUpEvent { keystroke: Keystroke::parse("enter").unwrap() });
        visual.run_until_parked();
        assert!(visual.debug_bounds("guide-statistics-on").is_some());
        visual.update(|_, cx| assert!(!cx.global::<AgreementState>().accepted));
    }

    #[gpui::test]
    fn telemetry_guide_switch_starts_on_and_can_be_turned_off(cx: &mut TestAppContext) {
        struct GuideProbe;
        impl Render for GuideProbe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                Guide {
                    colors: ThemeColors::new(0., None),
                    generation: 0,
                    preview: true,
                    start_at_topics: true,
                    exit: Rc::new(|_| {}),
                    error: None,
                }
            }
        }
        cx.update(|cx| {
            cx.set_global(I18n::new());
            cx.set_global(ThemeState::default());
        });
        let (_, visual) = cx.add_window_view(|_, _| GuideProbe);
        for viewport in [size(px(1069.), px(660.)), size(px(420.), px(520.))] {
            visual.simulate_resize(viewport);
            visual.run_until_parked();
            for (before, after) in [
                ("guide-statistics-on", "guide-statistics-off"),
                ("guide-statistics-off", "guide-statistics-on"),
            ] {
                let row = visual.debug_bounds(before).expect("visible statistics control");
                let button = point(row.right() - px(21.), row.center().y);
                assert!(button.y > px(0.) && button.y < viewport.height);
                visual.simulate_click(button, Modifiers::none());
                visual.run_until_parked();
                assert!(visual.debug_bounds(after).is_some());
            }
        }
    }

    #[::core::prelude::v1::test]
    fn account_help_keeps_compatibility_and_security_in_the_same_topic() {
        for &locale in Locale::all() {
            assert_eq!(
                AccountSection::Switch.steps(locale),
                Topic::Account.steps(locale)
            );
            let compatibility = AccountSection::Compatibility.steps(locale);
            assert_eq!(compatibility.len(), 3);
            assert!(compatibility[0].1.contains("1.21.12000.20"));
            assert!(compatibility[1].0.contains("UWP"));
            assert!(compatibility[2].1.contains("UMU"));
            let security = AccountSection::Privacy.steps(locale);
            assert_eq!(security.len(), 3);
            assert!(security[0].1.contains("Windows") && security[0].1.contains("Linux"));
            assert!(
                security[1].1.contains("BLoader") && security[1].1.contains("xgameruntime.dll")
            );
        }
    }

    #[::core::prelude::v1::test]
    fn statistics_disclosure_is_available_in_every_guide_language() {
        for &locale in Locale::all() {
            for key in [
                "stats",
                "stats_reason",
                "stats_more",
                "stats_data",
                "stats_source",
            ] {
                assert_ne!(text(locale, key).as_ref(), key);
            }
            assert!(text(locale, "stats_reason").contains("BMCBL"));
            assert!(text(locale, "stats_data").contains("Sonde"));
            assert!(text(locale, "stats_source").contains("Sonde"));
        }
    }

    #[::core::prelude::v1::test]
    fn catalog_has_one_game_entry_and_keeps_every_optional_lesson() {
        let other = other_topics().collect::<Vec<_>>();
        assert!(!other.contains(&Topic::Game));
        assert_eq!(other.len(), Topic::ALL.len());
        for topic in Topic::ALL.into_iter().chain([Topic::InstallDirectory]) {
            let entries = std::iter::once(Topic::Game).chain(other.iter().copied());
            assert_eq!(entries.filter(|&entry| entry == topic).count(), 1);
        }
        for &locale in Locale::all() {
            for key in ["install_steps", "optional_topics", "finish"] {
                assert_ne!(text(locale, key).as_ref(), key);
            }
        }
    }

    #[::core::prelude::v1::test]
    fn welcome_leads_directly_to_optional_lessons() {
        assert_eq!(Page::Agreement.back(), Page::Welcome);
        assert_eq!(Page::Topics.back(), Page::Agreement);
        let mut indices = std::collections::BTreeSet::from([
            Page::Welcome.index(),
            Page::Agreement.index(),
            Page::Topics.index(),
        ]);
        for topic in Topic::ALL.into_iter().chain([Topic::InstallDirectory]) {
            assert!(indices.insert(Page::Lesson(topic).index()));
            assert_eq!(Page::Lesson(topic).back(), Page::Topics);
            for &locale in Locale::all() {
                assert_eq!(topic.steps(locale).len(), 3);
            }
        }
    }
}
