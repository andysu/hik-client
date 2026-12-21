//! Помилки потоку і їх розпізнавання за кодом FFmpeg.
//!
//! Код помилки FFmpeg не каже, на якому кроці протоколу RTSP вона виникла,
//! тому класифікація враховує етап роботи воркера ([`Stage`]).

use std::time::Duration;

use ffmpeg_next as ffmpeg;
use ffmpeg_next::error::{
    ECONNABORTED, ECONNREFUSED, ECONNRESET, EHOSTUNREACH, ENETDOWN, ENETRESET, ENETUNREACH, ENOENT,
    ENOTCONN, EPIPE, ETIMEDOUT,
};

/// Етап, на якому виникла помилка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Відкриття джерела: з'єднання, DESCRIBE/SETUP/PLAY, аналіз потоку, відкриття декодера.
    Open,
    /// Читання пакетів після успішного відкриття.
    Read,
    /// Передача пакета декодеру або отримання кадру.
    Decode,
}

/// Помилка потоку з погляду застосунку.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    /// Реєстратор недоступний: з'єднання відхилено, мережа чи вузол недосяжні, з'єднання скинуто.
    #[error("{}", hikview_core::trf!("немає зв'язку з реєстратором: {0}", "no connection to the recorder: {0}", .0))]
    Network(String),
    /// Немає відповіді або даних довше за таймаут.
    #[error("{}", hikview_core::trf!("немає даних довше {} мс", "no data for more than {} ms", .0.as_millis()))]
    Timeout(Duration),
    /// RTSP 401: невірний логін або пароль.
    #[error(
        "{}",
        hikview_core::lang::tr("невірний логін або пароль", "wrong login or password")
    )]
    Auth,
    /// RTSP 403: у користувача немає права на перегляд.
    #[error(
        "{}",
        hikview_core::lang::tr(
            "доступ заборонено (немає права на перегляд)",
            "access denied (no viewing permission)"
        )
    )]
    Forbidden,
    /// RTSP 404: такого каналу або потоку немає; для файлу — файлу немає.
    #[error(
        "{}",
        hikview_core::lang::tr("канал або потік не знайдено", "channel or stream not found")
    )]
    NotFound,
    /// Hikvision відповідає `500` на `SETUP`, коли вичерпано ліміт сесій
    /// (DS-7108NI-Q1: 16 сесій, docs/hikvision-notes.md).
    #[error(
        "{}",
        hikview_core::lang::tr(
            "реєстратор відмовив: немає вільних сесій",
            "the recorder refused: no free sessions"
        )
    )]
    SessionLimit,
    /// Дані надходять, але кадрів немає довше заданого часу (watchdog воркера).
    #[error("{}", hikview_core::trf!("немає кадрів довше {} мс", "no frames for more than {} ms", .0.as_millis()))]
    NoFrames(Duration),
    /// Реєстратор закрив з'єднання після відкриття потоку.
    #[error(
        "{}",
        hikview_core::lang::tr(
            "реєстратор закрив з'єднання",
            "the recorder closed the connection"
        )
    )]
    Closed,
    /// Інша відповідь сервера з помилкою (4XX, 5XX після відкриття).
    #[error("{}", hikview_core::trf!("помилка сервера: {0}", "server error: {0}", .0))]
    Server(String),
    /// Архів: реєстратор відповів `400` на запит відтворення — з цього часу запису немає
    /// або він ще не доступний (останні ~45 с запису на DS-7108NI-Q1).
    #[error(
        "{}",
        hikview_core::lang::tr(
            "запису з цього часу немає або він ще не доступний",
            "there is no recording from this time, or it is not available yet"
        )
    )]
    NoRecord,
    /// Потік не вдалося розібрати: немає відео, невідомий кодек, пошкоджені дані.
    #[error("{}", hikview_core::trf!("непідтримуваний або пошкоджений потік: {0}", "unsupported or damaged stream: {0}", .0))]
    Format(String),
    /// Помилка декодера.
    #[error("{}", hikview_core::trf!("помилка декодування: {0}", "decoding error: {0}", .0))]
    Decode(String),
    /// Ключ розшифровки відео (код перевірки пристрою) відсутній або не підходить.
    #[error("{0}")]
    Key(String),
    /// Сервер відмовив так, що повтор не допоможе (наприклад, пристрій не підключений до
    /// ретранслятора Hik-Connect або сесія акаунта закінчилася).
    #[error("{0}")]
    Refused(String),
    /// Паніка у воркері (помилка програми): потік перепідключається, подробиці — у журналі.
    #[error("{}", hikview_core::trf!("внутрішня помилка: {0}", "internal error: {0}", .0))]
    Internal(String),
}

impl StreamError {
    /// Розпізнати помилку FFmpeg.
    ///
    /// `timeout` — таймаут, з яким працював воркер: його повертає [`StreamError::Timeout`],
    /// коли FFmpeg перервано колбеком переривання (`Exit`) або мережевим таймаутом.
    /// Переривання через зупинку воркера сюди передавати не треба: це не помилка.
    pub fn classify(stage: Stage, err: &ffmpeg::Error, timeout: Duration) -> Self {
        use ffmpeg::Error as E;
        let text = err.to_string();
        match *err {
            E::Exit => Self::Timeout(timeout),
            E::Other { errno } if errno == ETIMEDOUT => Self::Timeout(timeout),
            E::HttpUnauthorized => Self::Auth,
            E::HttpForbidden => Self::Forbidden,
            E::HttpNotFound => Self::NotFound,
            // Файл не знайдено (локальне джерело).
            E::Other { errno } if errno == ENOENT => Self::NotFound,
            // Під час відкриття 5XX від Hikvision означає вичерпаний ліміт сесій:
            // так реєстратор відповідає на SETUP (перевірено на DS-7108NI-Q1).
            // Чи це SETUP, а не DESCRIBE, з коду помилки FFmpeg не видно.
            E::HttpServerError if stage == Stage::Open => Self::SessionLimit,
            E::HttpServerError | E::HttpBadRequest | E::HttpOther4xx => Self::Server(text),
            E::Eof if stage == Stage::Decode => Self::Decode(text),
            E::Eof => Self::Closed,
            E::Other { errno } if errno == ECONNRESET || errno == EPIPE || errno == ENOTCONN => {
                if stage == Stage::Open {
                    Self::Network(text)
                } else {
                    Self::Closed
                }
            }
            E::Other { errno }
                if [
                    ECONNREFUSED,
                    EHOSTUNREACH,
                    ENETUNREACH,
                    ENETDOWN,
                    ENETRESET,
                    ECONNABORTED,
                ]
                .contains(&errno) =>
            {
                Self::Network(text)
            }
            E::DecoderNotFound
            | E::StreamNotFound
            | E::DemuxerNotFound
            | E::ProtocolNotFound
            | E::PatchWelcome => Self::Format(text),
            _ => match stage {
                Stage::Decode => Self::Decode(text),
                Stage::Open | Stage::Read if *err == E::InvalidData => Self::Format(text),
                Stage::Open | Stage::Read => Self::Network(text),
            },
        }
    }

    /// Помилка відкриття мережевого RTSP-потоку.
    ///
    /// Коли реєстратор розриває з'єднання під час підключення, FFmpeg повідомляє
    /// «Invalid data found» замість скинутого з'єднання. Так DS-7108NI-Q1 відповідав
    /// на підключення з невірним або відсутнім паролем (перевірено 2026-12-15). Це не
    /// пошкоджений потік: помилку повторюємо з паузою і підказуємо перевірити пароль.
    pub fn classify_rtsp_open(err: &ffmpeg::Error, timeout: Duration) -> Self {
        if *err == ffmpeg::Error::InvalidData {
            return Self::Network(hikview_core::trf!(
                "реєстратор розірвав з'єднання під час підключення \
                 (перевірте логін і пароль HIK_PASS): {err}",
                "the recorder dropped the connection while connecting \
                 (check the login and password, HIK_PASS): {err}"
            ));
        }
        Self::classify(Stage::Open, err, timeout)
    }

    /// Чи має сенс перепідключатися автоматично.
    ///
    /// Помилки, які виправляє лише користувач (логін, права, номер каналу, кодек),
    /// повторювати не треба: реєстратор відповість так само, а часті спроби з невірним
    /// паролем можуть заблокувати користувача на реєстраторі.
    pub fn is_retryable(&self) -> bool {
        !matches!(
            self,
            Self::Auth
                | Self::Forbidden
                | Self::NotFound
                | Self::Format(_)
                | Self::Key(_)
                | Self::Refused(_)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffmpeg::Error as E;

    const T: Duration = Duration::from_secs(5);

    fn c(stage: Stage, err: E) -> StreamError {
        StreamError::classify(stage, &err, T)
    }

    #[test]
    fn rtsp_reset_on_open_is_retryable() {
        let e = StreamError::classify_rtsp_open(&E::InvalidData, T);
        assert!(matches!(&e, StreamError::Network(m) if m.contains("HIK_PASS")));
        assert!(e.is_retryable());
        // Решта кодів — як у звичайній класифікації.
        assert_eq!(
            StreamError::classify_rtsp_open(&E::HttpUnauthorized, T),
            StreamError::Auth
        );
        // Для файлу «Invalid data» — справді пошкоджений потік.
        assert!(matches!(
            c(Stage::Open, E::InvalidData),
            StreamError::Format(_)
        ));
    }

    #[test]
    fn rtsp_status_codes() {
        assert_eq!(c(Stage::Open, E::HttpUnauthorized), StreamError::Auth);
        assert_eq!(c(Stage::Open, E::HttpForbidden), StreamError::Forbidden);
        assert_eq!(c(Stage::Open, E::HttpNotFound), StreamError::NotFound);
        assert_eq!(
            c(Stage::Open, E::Other { errno: ENOENT }),
            StreamError::NotFound
        );
        assert_eq!(
            c(Stage::Open, E::HttpServerError),
            StreamError::SessionLimit
        );
        assert!(matches!(
            c(Stage::Read, E::HttpServerError),
            StreamError::Server(_)
        ));
        assert!(matches!(
            c(Stage::Open, E::HttpOther4xx),
            StreamError::Server(_)
        ));
    }

    #[test]
    fn timeouts() {
        assert_eq!(c(Stage::Open, E::Exit), StreamError::Timeout(T));
        assert_eq!(c(Stage::Read, E::Exit), StreamError::Timeout(T));
        assert_eq!(
            c(Stage::Read, E::Other { errno: ETIMEDOUT }),
            StreamError::Timeout(T)
        );
        assert_eq!(
            StreamError::Timeout(T).to_string(),
            "немає даних довше 5000 мс"
        );
    }

    #[test]
    fn network_and_closed() {
        for errno in [ECONNREFUSED, EHOSTUNREACH, ENETUNREACH, ENETDOWN] {
            assert!(matches!(
                c(Stage::Open, E::Other { errno }),
                StreamError::Network(_)
            ));
        }
        assert_eq!(c(Stage::Read, E::Eof), StreamError::Closed);
        assert_eq!(
            c(Stage::Read, E::Other { errno: ECONNRESET }),
            StreamError::Closed
        );
        assert!(matches!(
            c(Stage::Open, E::Other { errno: ECONNRESET }),
            StreamError::Network(_)
        ));
    }

    #[test]
    fn format_and_decode() {
        assert!(matches!(
            c(Stage::Open, E::DecoderNotFound),
            StreamError::Format(_)
        ));
        assert!(matches!(
            c(Stage::Open, E::InvalidData),
            StreamError::Format(_)
        ));
        assert!(matches!(
            c(Stage::Decode, E::InvalidData),
            StreamError::Decode(_)
        ));
        assert!(matches!(c(Stage::Decode, E::Eof), StreamError::Decode(_)));
    }

    #[test]
    fn retry_policy() {
        assert!(StreamError::SessionLimit.is_retryable());
        assert!(StreamError::Timeout(T).is_retryable());
        assert!(StreamError::Closed.is_retryable());
        assert!(StreamError::Network(String::new()).is_retryable());
        assert!(!StreamError::Auth.is_retryable());
        assert!(!StreamError::Forbidden.is_retryable());
        assert!(!StreamError::NotFound.is_retryable());
        assert!(!StreamError::Format(String::new()).is_retryable());
    }
}
