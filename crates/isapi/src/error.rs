//! Помилки ISAPI.

use std::time::Duration;

/// Помилка запиту до реєстратора.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IsapiError {
    /// 401 після повторної спроби з новим викликом автентифікації.
    #[error(
        "{}",
        hikview_core::lang::tr(
            "невірний логін або пароль (HIK_PASS)",
            "wrong login or password (HIK_PASS)"
        )
    )]
    Unauthorized,
    /// 401 без схеми, яку підтримує клієнт; пароль не надсилався.
    #[error("{}", hikview_core::trf!("реєстратор не пропонує підтримуваної автентифікації{}", "the recorder offers no supported authentication{}", detail(.0)))]
    UnsupportedAuth(String),
    /// Реєстратор пропонує лише Basic, а з'єднання без TLS.
    #[error(
        "{}",
        hikview_core::lang::tr(
            "реєстратор пропонує лише автентифікацію Basic: через HTTP пароль пішов би відкритим \
         текстом, тому його не надіслано; використайте HTTPS (--https)",
            "the recorder offers only Basic authentication: over HTTP the password would go in plain \
         text, so it was not sent; use HTTPS (--https)"
        )
    )]
    InsecureBasic,
    /// 403: користувачу бракує прав.
    #[error("{}", hikview_core::trf!("доступ заборонено{}", "access denied{}", detail(.0)))]
    Forbidden(String),
    /// 404 або «notSupport» у відповіді: ендпоінт не підтримує ця модель чи прошивка.
    #[error("{}", hikview_core::trf!("не підтримується: {0}", "not supported: {0}", .0))]
    NotSupported(String),
    #[error("{}", hikview_core::trf!("немає відповіді довше {} мс", "no response for more than {} ms", .0.as_millis()))]
    Timeout(Duration),
    #[error("{}", hikview_core::trf!("мережа: {0}", "network: {0}", .0))]
    Network(String),
    /// Інший код HTTP; у повідомленні — опис помилки від реєстратора, якщо він є.
    #[error("HTTP {status}{}", detail(.message))]
    Http { status: u16, message: String },
    #[error("{}", hikview_core::trf!("некоректна відповідь XML: {0}", "invalid XML response: {0}", .0))]
    Xml(String),
    /// Пошук дав більше сторінок, ніж клієнт запитує за раз.
    #[error("{}", hikview_core::trf!("забагато відрізків: показано перші {0}; звузьте період", "too many segments: the first {0} are shown; narrow the period", .0))]
    Truncated(usize),
    /// Невірні параметри запиту (до звернення до реєстратора).
    #[error("{}", hikview_core::trf!("невірний запит: {0}", "invalid request: {0}", .0))]
    Invalid(String),
}

fn detail(message: &str) -> String {
    if message.is_empty() {
        String::new()
    } else {
        format!(": {message}")
    }
}

impl From<reqwest::Error> for IsapiError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            // Тривалість таймауту reqwest не повідомляє; клієнт підставляє свою.
            return Self::Timeout(Duration::ZERO);
        }
        // Повний ланцюжок причин: сам reqwest пише лише «error sending request».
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
            IsapiError::Forbidden(String::new()).to_string(),
            "доступ заборонено"
        );
        assert_eq!(
            IsapiError::Http {
                status: 500,
                message: "deviceError".into()
            }
            .to_string(),
            "HTTP 500: deviceError"
        );
        assert_eq!(
            IsapiError::Timeout(Duration::from_secs(5)).to_string(),
            "немає відповіді довше 5000 мс"
        );
    }
}
