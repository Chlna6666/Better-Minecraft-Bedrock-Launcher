//! Onboarding lesson copy loaded from the embedded language catalog.
//!
//! Strings live in `assets/locales/extra/<locale>.lang` under
//! `WelcomeGuide.lesson.*`, alongside the rest of the welcome guide.

use crate::i18n::{Locale, catalog};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Topic {
    Account,
    Game,
    Library,
    Mods,
    LeviLamina,
    Tools,
    Appearance,
    InstallDirectory,
}

impl Topic {
    pub(super) const ALL: [Self; 6] = [
        Self::Account,
        Self::Game,
        Self::Library,
        Self::Mods,
        Self::LeviLamina,
        Self::Tools,
    ];

    const fn slug(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Game => "game",
            Self::Library => "library",
            Self::Mods => "mods",
            Self::LeviLamina => "levi_lamina",
            Self::Tools => "tools",
            Self::Appearance => "appearance",
            Self::InstallDirectory => "install_directory",
        }
    }

    const fn step_count(self) -> usize {
        match self {
            Self::Appearance => 1,
            _ => 3,
        }
    }

    pub(super) fn title(self, locale: Locale) -> &'static str {
        lesson_text(locale, self.slug(), "title")
    }

    pub(super) fn subtitle(self, locale: Locale) -> &'static str {
        lesson_text(locale, self.slug(), "subtitle")
    }

    pub(super) fn steps(self, locale: Locale) -> Vec<(&'static str, &'static str)> {
        lesson_steps(locale, self.slug(), self.step_count())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum AccountSection {
    #[default]
    Switch,
    Compatibility,
    Privacy,
}

impl AccountSection {
    pub(super) fn steps(self, locale: Locale) -> Vec<(&'static str, &'static str)> {
        match self {
            Self::Switch => Topic::Account.steps(locale),
            Self::Compatibility => lesson_steps(locale, "account.compatibility", 3),
            Self::Privacy => lesson_steps(locale, "account.privacy", 3),
        }
    }
}

fn lesson_text(locale: Locale, section: &str, field: &str) -> &'static str {
    catalog::initialize();
    let key = format!("WelcomeGuide.lesson.{section}.{field}");
    catalog::lookup(locale, &key)
        .map(|entry| entry.text)
        .unwrap_or("")
}

fn lesson_steps(locale: Locale, section: &str, count: usize) -> Vec<(&'static str, &'static str)> {
    (1..=count)
        .map(|index| {
            (
                lesson_text(locale, section, &format!("step{index}.label")),
                lesson_text(locale, section, &format!("step{index}.body")),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_topic_and_account_section_has_localized_copy() {
        for &locale in Locale::all() {
            for topic in Topic::ALL
                .into_iter()
                .chain([Topic::Appearance, Topic::InstallDirectory])
            {
                assert!(
                    !topic.title(locale).is_empty(),
                    "{topic:?} title for {locale:?}"
                );
                assert!(
                    !topic.subtitle(locale).is_empty(),
                    "{topic:?} subtitle for {locale:?}"
                );
                let steps = topic.steps(locale);
                assert_eq!(steps.len(), topic.step_count());
                for (label, body) in steps {
                    assert!(!label.is_empty(), "{topic:?} label for {locale:?}");
                    assert!(!body.is_empty(), "{topic:?} body for {locale:?}");
                }
            }
            for section in [
                AccountSection::Switch,
                AccountSection::Compatibility,
                AccountSection::Privacy,
            ] {
                let steps = section.steps(locale);
                assert_eq!(steps.len(), 3);
                for (label, body) in steps {
                    assert!(!label.is_empty(), "{section:?} label for {locale:?}");
                    assert!(!body.is_empty(), "{section:?} body for {locale:?}");
                }
            }
        }
    }
}
