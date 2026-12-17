use crate::ui::components::markdown::{Document, parse_document};
use gpui::{Global, ScrollHandle, px};
use std::sync::Arc;

const AGREEMENT_ZH_MD: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/locales/agreement/zh.md"
));
const AGREEMENT_EN_MD: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/locales/agreement/en.md"
));

#[derive(Default)]
pub struct AgreementState {
    pub accepted: bool,
    pub show_modal: bool,
    in_onboarding: bool,
    pub agreement_scroll_handle: ScrollHandle,
    pub accept_unlocked: bool,
    cached_locale_key: Option<String>,
    cached_document: Arc<Document>,
}

impl Global for AgreementState {}

impl AgreementState {
    pub fn initialize(&mut self, accepted: bool, in_onboarding: bool) {
        self.in_onboarding = in_onboarding;
        self.accepted = accepted;
        self.show_modal = !accepted;
        self.agreement_scroll_handle = ScrollHandle::new();
        self.accept_unlocked = accepted;
    }

    pub fn accept(&mut self) {
        self.accepted = true;
        self.show_modal = false;
        self.accept_unlocked = true;
    }

    pub fn is_visible(&self) -> bool {
        self.show_modal && !self.accepted
    }

    pub fn shows_standalone(&self) -> bool {
        self.is_visible() && !self.in_onboarding
    }

    pub fn document(&mut self, locale_code: &str) -> Arc<Document> {
        let locale_key = if locale_code.to_ascii_lowercase().starts_with("zh") {
            "zh"
        } else {
            "en"
        };

        let needs_cache = self.cached_locale_key.as_deref() != Some(locale_key);
        if needs_cache {
            let markdown = if locale_key == "zh" {
                AGREEMENT_ZH_MD
            } else {
                AGREEMENT_EN_MD
            };
            self.cached_document = Arc::new(parse_document(markdown));
            self.cached_locale_key = Some(locale_key.to_string());
        }

        self.cached_document.clone()
    }

    pub fn cached_document(&self) -> Arc<Document> {
        self.cached_document.clone()
    }

    pub fn unlock_accept_if_scrolled_to_end(&mut self) -> bool {
        if self.accepted || self.accept_unlocked || !self.show_modal {
            return false;
        }

        let reached_bottom = scroll_reached_end(&self.agreement_scroll_handle);
        if reached_bottom {
            self.accept_unlocked = true;
            return true;
        }

        false
    }
}

pub(crate) fn scroll_reached_end(handle: &ScrollHandle) -> bool {
    let viewport = handle.bounds();
    let Some(content) = handle.bounds_for_item(0) else {
        return false;
    };
    let measured_overflow = (content.bottom() - viewport.bottom()).max(px(0.));
    let overflow = measured_overflow.max(handle.max_offset().height);
    let scroll = -handle.offset().y;
    viewport.size.height > px(1.) && content.size.height > px(1.) && scroll + px(2.) >= overflow
}

pub(crate) fn localized_document(locale: crate::i18n::Locale) -> Arc<Document> {
    let markdown = if matches!(
        locale,
        crate::i18n::Locale::ZhCn | crate::i18n::Locale::ZhTw
    ) {
        AGREEMENT_ZH_MD
    } else {
        AGREEMENT_EN_MD
    };
    Arc::new(parse_document(markdown))
}
