use crate::i18n::LocalizedText;
use gpui::Global;

/// Startup owns visibility; the window retains its own course and language draft.
#[derive(Default)]
pub struct OnboardingTourState {
    pub visible: bool,
    pub(crate) system_locale: crate::i18n::Locale,
    pub(super) generation: usize,
    pub(super) coach: Option<super::lesson_copy::Topic>,
    pub(super) start_at_topics: bool,
    pub(super) error: Option<LocalizedText>,
}

impl Global for OnboardingTourState {}

impl OnboardingTourState {
    pub fn initialize(&mut self, completed: bool, system_locale: crate::i18n::Locale) {
        self.visible = !completed;
        self.system_locale = system_locale;
    }

    pub(super) fn reopen(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.error = None;
        self.coach = None;
        self.start_at_topics = false;
        self.visible = true;
    }
}
