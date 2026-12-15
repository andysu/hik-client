//! Помилки ISAPI.

use std::time::Duration;

/// Помилка запиту до реєстратора.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IsapiError {
    /// 401 після повторної спроби з новим викликом автентифікації.
    #[error("невірний логін або пароль (HIK_PASS)")]
    Unauthorized,
    /// 401 без схеми, яку підтримує клієнт; пароль не надсилався.
    #[error("реєстратор не пропонує підтримуваної автентифікації{}", detail(.0))]
    UnsupportedAuth(String),
    /// Реєстратор пропонує лише Basic, а з'єднання без TLS.
    #[error(
        "реєстратор пропонує лише автентифікацію Basic: через HTTP пароль пішов би відкритим \
         текстом, тому його не надіслано; використайте HTTPS (--https)"
    )]
    InsecureBasic,
    /// 403: користувачу бракує прав.
    #[error("доступ заборонено{}", detail(.0))]
    Forbidden(String),
    /// 404 або «notSupport» у відповіді: ендпоінт не підтримує ця модель чи прошивка.
    #[error("не підтримується: {0}")]
    NotSupported(String),
    #[error("немає відповіді довше {} мс", .0.as_millis())]
    Timeout(Duration),
    #[error("мережа: {0}")]
    Network(String),
    /// Інший код HTTP; у повідомленні — опис помилки від реєстратора, якщо він є.
    #[error("HTTP {status}{}", detail(.message))]
    Http { status: u16, message: String },
    #[error("некоректна відповідь XML: {0}")]
    Xml(String),
    /// Пошук дав більше сторінок, ніж клієнт запитує за раз.
    #[error("забагато відрізків: показано перші {0}; звузьте період")]
    Truncated(usize),
    /// Невірні параметри запиту (до звернення до реєстратора).
    #[error("невірний запит: {0}")]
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
