//! Мова системи (14.L): тег першої мови користувача — для вибору «як у системі».

/// Тег мови системи на кшталт `uk-UA` чи `en_US.UTF-8`; `None` — невідома.
pub fn system_language() -> Option<String> {
    platform().filter(|t| !t.trim().is_empty())
}

/// macOS: перша з мов у «Системні параметри → Мова і регіон». Змінні середовища тут
/// не годяться: з Finder програма їх не отримує.
#[cfg(target_os = "macos")]
fn platform() -> Option<String> {
    let list = objc2_foundation::NSLocale::preferredLanguages();
    list.firstObject().map(|s| s.to_string())
}

/// Windows: мова інтерфейсу користувача. Повертає тег лише для української, бо нам
/// важливо тільки, українська це чи ні.
#[cfg(windows)]
fn platform() -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // SAFETY: функція без аргументів, лише повертає LANGID.
    let id = unsafe { GetUserDefaultUILanguage() };
    // Основна мова — молодші 10 бітів; LANG_UKRAINIAN = 0x22.
    Some(if id & 0x3ff == 0x22 { "uk" } else { "other" }.to_string())
}

/// Linux та інші: як gettext — `LANGUAGE` (перша зі списку), потім `LC_ALL`,
/// `LC_MESSAGES`, `LANG`.
#[cfg(not(any(target_os = "macos", windows)))]
fn platform() -> Option<String> {
    from_env(|k| std::env::var(k).ok())
}

#[cfg_attr(any(target_os = "macos", windows), allow(dead_code))]
fn from_env(var: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = |k: &str| var(k).filter(|v| !v.trim().is_empty());
    // `LANGUAGE` gettext бере до уваги, лише коли локаль задано і вона не C/POSIX.
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(set);
    let c_locale = locale
        .as_deref()
        .is_some_and(|l| l == "C" || l == "POSIX" || l.starts_with("C."));
    if locale.is_some()
        && !c_locale
        && let Some(first) =
            set("LANGUAGE").and_then(|l| l.split(':').find(|s| !s.is_empty()).map(str::to_string))
    {
        return Some(first);
    }
    locale
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn linux_order() {
        assert_eq!(from_env(env(&[])), None);
        assert_eq!(
            from_env(env(&[("LANG", "uk_UA.UTF-8")])).as_deref(),
            Some("uk_UA.UTF-8")
        );
        assert_eq!(
            from_env(env(&[
                ("LANG", "en_US.UTF-8"),
                ("LC_MESSAGES", "uk_UA.UTF-8")
            ]))
            .as_deref(),
            Some("uk_UA.UTF-8")
        );
        assert_eq!(
            from_env(env(&[("LC_ALL", "de_DE.UTF-8"), ("LANG", "uk_UA.UTF-8")])).as_deref(),
            Some("de_DE.UTF-8")
        );
        assert_eq!(
            from_env(env(&[("LANG", "en_US.UTF-8"), ("LANGUAGE", "uk:en")])).as_deref(),
            Some("uk")
        );
        // З локаллю C `LANGUAGE` не діє; порожні значення пропускаються.
        assert_eq!(
            from_env(env(&[("LC_ALL", "C"), ("LANGUAGE", "uk")])).as_deref(),
            Some("C")
        );
        assert_eq!(from_env(env(&[("LANGUAGE", "uk")])), None);
        assert_eq!(
            from_env(env(&[("LC_ALL", ""), ("LANG", "uk_UA.UTF-8")])).as_deref(),
            Some("uk_UA.UTF-8")
        );
    }
}
