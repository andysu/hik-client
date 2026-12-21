//! Помилки Hik-Connect.

use std::time::Duration;

/// Помилка запиту до хмари Hik-Connect. Тексти відповідей сервера сюди не потрапляють
/// повністю: у них можуть бути токени. Лише код і коротке повідомлення з `meta`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HikConnectError {
    #[error(
        "{}",
        hikview_core::lang::tr(
            "невірний логін або пароль акаунта Hik-Connect",
            "wrong Hik-Connect account login or password"
        )
    )]
    WrongCredentials,
    /// Сервер вимагає капчу (зазвичай після кількох невдалих спроб входу).
    #[error(
        "{}",
        hikview_core::lang::tr(
            "Hik-Connect вимагає капчу: увійдіть в акаунт у застосунку Hik-Connect або на сайті, \
         потім повторіть",
            "Hik-Connect requires a captcha: sign in to the account in the Hik-Connect app or on the website, \
         then try again"
        )
    )]
    CaptchaRequired,
    /// Потрібен код підтвердження (SMS або e-mail).
    #[error(
        "{}",
        hikview_core::lang::tr(
            "потрібен код підтвердження Hik-Connect",
            "a Hik-Connect confirmation code is needed"
        )
    )]
    VerificationRequired,
    /// Акаунт прив'язано до терміналу: вхід з нового пристрою заборонено.
    #[error(
        "{}",
        hikview_core::lang::tr(
            "вхід з нового пристрою заборонено прив'язкою до терміналу: вимкніть її в застосунку \
         Hik-Connect (налаштування акаунта)",
            "sign-in from a new device is blocked by terminal binding: turn it off in the \
         Hik-Connect app (account settings)"
        )
    )]
    TerminalBinding,
    /// Сесія закінчилась: потрібне оновлення або новий вхід.
    #[error(
        "{}",
        hikview_core::lang::tr(
            "сесія Hik-Connect закінчилась",
            "the Hik-Connect session has expired"
        )
    )]
    SessionExpired,
    /// Сервер направив на домен, якому клієнт не довіряє: пароль туди не надсилається.
    #[error("{}", hikview_core::trf!("Hik-Connect направив на недовірений домен {0}; вхід зупинено", "Hik-Connect redirected to an untrusted domain {0}; sign-in stopped", .0))]
    UntrustedDomain(String),
    /// Код помилки API (`meta.code`) з повідомленням сервера.
    #[error("{}", hikview_core::trf!("Hik-Connect: помилка {code}{}", "Hik-Connect: error {code}{}", detail(.message), code = .code))]
    Api { code: i64, message: String },
    #[error("Hik-Connect: HTTP {0}")]
    Http(u16),
    #[error("{}", hikview_core::trf!("немає відповіді довше {} мс", "no response for more than {} ms", .0.as_millis()))]
    Timeout(Duration),
    #[error("{}", hikview_core::trf!("мережа: {0}", "network: {0}", .0))]
    Network(String),
    #[error("{}", hikview_core::trf!("некоректна відповідь Hik-Connect: {0}", "invalid Hik-Connect response: {0}", .0))]
    Json(String),
    /// Невірні параметри (до звернення до сервера).
    #[error("{}", hikview_core::trf!("невірний запит: {0}", "invalid request: {0}", .0))]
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
