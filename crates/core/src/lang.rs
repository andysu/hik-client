//! Мова інтерфейсу (14.L): українська або англійська. Рядки — парами просто в коді:
//! [`tr`] для готового тексту і [`trf!`](crate::trf) для тексту з підстановками, тож
//! переклад не відривається від місця, де його показують, і компілятор бачить обидва.
//!
//! Мова ставиться один раз на старті ([`set`]) і далі лише читається. Журнал, `--diagnose`
//! і `--help` лишаються українською.

use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

/// Мова, якою показується інтерфейс.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Lang {
    #[default]
    Uk,
    En,
}

/// Вибір у меню і в `ui.toml`: як у системі або конкретна мова.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    System,
    Uk,
    En,
}

impl Language {
    pub const ALL: [Language; 3] = [Language::System, Language::Uk, Language::En];

    /// Назва в меню. Мови — кожна своєю мовою, щоб її знайшов той, хто іншої не читає.
    pub fn label(self) -> &'static str {
        match self {
            Language::System => tr("Як у системі", "System default"),
            Language::Uk => "Українська",
            Language::En => "English",
        }
    }

    /// Мова інтерфейсу: для «як у системі» — за мовою системи (`system`, тег на кшталт
    /// `uk-UA` чи `en_US.UTF-8`; `None` — невідома).
    pub fn resolve(self, system: Option<&str>) -> Lang {
        match self {
            Language::Uk => Lang::Uk,
            Language::En => Lang::En,
            Language::System => system.map_or(Lang::En, from_tag),
        }
    }

    pub(crate) fn is_system(&self) -> bool {
        *self == Language::System
    }
}

/// Мова за тегом системи: українська — українська, будь-яка інша — англійська.
pub fn from_tag(tag: &str) -> Lang {
    let primary = tag
        .trim()
        .split(['-', '_', '.', '@'])
        .next()
        .unwrap_or_default();
    if primary.eq_ignore_ascii_case("uk") {
        Lang::Uk
    } else {
        Lang::En
    }
}

/// Значення `ui.toml`: невідоме (новіша версія, ручне редагування) — як у системі.
pub(crate) fn language_or_system<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Language, D::Error> {
    let value = toml::Value::deserialize(d)?;
    Ok(match value.as_str().unwrap_or_default() {
        "uk" => Language::Uk,
        "en" => Language::En,
        _ => Language::System,
    })
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Поставити мову інтерфейсу (на старті, до першого кадру).
pub fn set(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

/// Поточна мова інтерфейсу.
pub fn current() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::En,
        _ => Lang::Uk,
    }
}

/// Чи інтерфейс англійською.
pub fn is_en() -> bool {
    current() == Lang::En
}

/// Текст поточною мовою.
pub fn tr<'a>(uk: &'a str, en: &'a str) -> &'a str {
    if is_en() { en } else { uk }
}

/// Текст із підстановками поточною мовою: `trf!("Канал {n}", "Channel {n}")`, як
/// `format!` (імена змінних у рядку і `name = value` — теж), але з двома рядками.
#[macro_export]
macro_rules! trf {
    ($uk:literal, $en:literal $(,)?) => {
        if $crate::lang::is_en() {
            format!($en)
        } else {
            format!($uk)
        }
    };
    ($uk:literal, $en:literal, $($args:tt)+) => {
        if $crate::lang::is_en() {
            format!($en, $($args)+)
        } else {
            format!($uk, $($args)+)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags() {
        for t in ["uk", "uk-UA", "uk_UA.UTF-8", "UK", " uk-Cyrl-UA "] {
            assert_eq!(from_tag(t), Lang::Uk, "{t}");
        }
        for t in [
            "en",
            "en-US",
            "de_DE.UTF-8",
            "C",
            "POSIX",
            "",
            "ru-UA",
            "ukr",
        ] {
            assert_eq!(from_tag(t), Lang::En, "{t}");
        }
    }

    #[test]
    fn resolve() {
        assert_eq!(Language::Uk.resolve(Some("en-US")), Lang::Uk);
        assert_eq!(Language::En.resolve(Some("uk-UA")), Lang::En);
        assert_eq!(Language::System.resolve(Some("uk-UA")), Lang::Uk);
        assert_eq!(Language::System.resolve(Some("fr-FR")), Lang::En);
        assert_eq!(Language::System.resolve(None), Lang::En);
    }
}
