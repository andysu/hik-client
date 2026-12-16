//! Помилки Hik-Connect.

use std::time::Duration;

/// Помилка запиту до хмари Hik-Connect. Тексти відповідей сервера сюди не потрапляють
/// повністю: у них можуть бути токени. Лише код і коротке повідомлення з `meta`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HikConnectError {
    #[error("невірний логін або пароль акаунта Hik-Connect")]
    WrongCredentials,
    /// Сервер вимагає капчу (зазвичай після кількох невдалих спроб входу).
    #[error(
        "Hik-Connect вимагає капчу: увійдіть в акаунт у застосунку Hik-Connect або на сайті, \
         потім повторіть"
    )]
    CaptchaRequired,
    /// Потрібен код підтвердження (SMS або e-mail).
    #[error("потрібен код підтвердження Hik-Connect")]
    VerificationRequired,
    /// Акаунт прив'язано до терміналу: вхід з нового пристрою заборонено.
    #[error(
        "вхід з нового пристрою заборонено прив'язкою до терміналу: вимкніть її в застосунку \
         Hik-Connect (налаштування акаунта)"
    )]
    TerminalBinding,
    /// Сесія закінчилась: потрібне оновлення або новий вхід.
    #[error("сесія Hik-Connect закінчилась")]
    SessionExpired,
    /// Сервер направив на домен, якому клієнт не довіряє: пароль туди не надсилається.
    #[error("Hik-Connect направив на недовірений домен {0}; вхід зупинено")]
    UntrustedDomain(String),
    /// Код помилки API (`meta.code`) з повідомленням сервера.
    #[error("Hik-Connect: помилка {code}{}", detail(.message))]
    Api { code: i64, message: String },
    #[error("Hik-Connect: HTTP {0}")]
    Http(u16),
    #[error("немає відповіді довше {} мс", .0.as_millis())]
    Timeout(Duration),
    #[error("мережа: {0}")]
    Network(String),
    #[error("некоректна відповідь Hik-Connect: {0}")]
    Json(String),
    /// Невірні параметри (до звернення до сервера).
    #[error("невірний запит: {0}")]
    Invalid(String),
}

fn detail(message: &str) -> String {
    if message.is_empty() {
        String::new()
    } else {
        format!(" ({message})")
    }
}

impl From<reqwest::Error> for HikConnectError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            // Тривалість reqwest не повідомляє; клієнт підставляє свою.
            return Self::Timeout(Duration::ZERO);
        }
        // Без URL: у ньому можуть бути параметри запиту.
        let e = e.without_url();
        let mut text = e.to_string();
        let mut source = std::error::Error::source(&e);
        while let Some(s) = source {
            text.push_str(": ");
            text.push_str(&s.to_string());
            source = s.source();
        }
        Self::Network(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages() {
        assert_eq!(
            HikConnectError::Api {
                code: 1234,
                message: "x".into()
            }
            .to_string(),
            "Hik-Connect: помилка 1234 (x)"
        );
        assert_eq!(
            HikConnectError::Api {
                code: 1,
                message: String::new()
            }
            .to_string(),
            "Hik-Connect: помилка 1"
        );
    }
}
