//! Камера пристрою з Hik-Connect через ретранслятор (Фаза 11.9.4): джерело кадрів для
//! воркера (`hikview_stream::NalOpener`) поверх спільного сеансу `Relay`.

use hikview_core::lang::tr;
use hikview_core::trf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hikview_hikconnect::HikConnectError as E;
use hikview_hikconnect::relay::{self, Relay, RelayError, RelayStream, Request};
use hikview_hikconnect::video;
use hikview_stream::{NalCodec, NalOpener, NalRange, NalStream, NalUnit, StreamError};

/// Пристрій, відкритий через ретранслятор: спільний сеанс і код перевірки.
pub struct RelayView {
    pub relay: Arc<Relay>,
    pub serial: String,
    /// Код перевірки (ключ шифрування відео), якщо збережено.
    pub code: Option<String>,
    /// Акаунт, якому належить сесія.
    pub account: String,
    /// Код перевірки не підійшов (чи його немає): решта потоків пристрою з тим самим
    /// кодом не відкривається, плитки одразу показують цю помилку.
    pub key_error: Option<String>,
}

impl std::fmt::Debug for RelayView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayView")
            .field("serial", &hikview_hikconnect::mask_tail(&self.serial, 4))
            .field("code", &self.code.is_some())
            .finish_non_exhaustive()
    }
}

/// Помилка ретранслятора як помилка потоку: що повторювати, вирішує `RelayError`.
pub fn stream_error(e: RelayError) -> StreamError {
    let retry = e.retryable();
    match e {
        RelayError::NeedCode => StreamError::Key(
            tr("відео зашифроване: введіть код перевірки пристрою («Змінити» на екрані пристроїв)", "the video is encrypted: enter the device verification code (“Edit” on the devices screen)")
                .into(),
        ),
        RelayError::WrongCode => StreamError::Key(
            tr("код перевірки не підійшов: виправте його («Змінити» на екрані пристроїв)", "the verification code is wrong: correct it (“Edit” on the devices screen)").into(),
        ),
        RelayError::NoChannel(_) => StreamError::NotFound,
        // Архів: запису з цього часу немає (джерело вирішує, кінець це чи прогалина).
        RelayError::Refused(relay::RESULT_NO_RECORD) => StreamError::NoRecord,
        RelayError::Api(E::SessionExpired) => StreamError::Refused(
            tr("сесія Hik-Connect закінчилася: увійдіть у вікні «Додати з Hik-Connect»", "the Hik-Connect session has expired: sign in using the “Add devices from Hik-Connect” window").into(),
        ),
        RelayError::Api(E::Network(m)) => StreamError::Network(format!("Hik-Connect: {m}")),
        RelayError::Api(E::Timeout(d)) => StreamError::Timeout(d),
        e if retry => StreamError::Server(format!("Hik-Connect: {e}")),
        e => StreamError::Refused(format!("Hik-Connect: {e}")),
    }
}

/// Потік каналу через ретранслятор.
pub struct RelayOpener {
    pub relay: Arc<Relay>,
    pub serial: String,
    pub channel: u32,
    /// `relay::STREAM_MAIN` або `relay::STREAM_SUB`.
    pub stream: u32,
    pub code: Option<String>,
    pub timeout: Duration,
}

struct Stream(RelayStream);

impl NalStream for Stream {
    fn next(&mut self, until: Instant) -> Result<Option<NalUnit>, StreamError> {
        self.0
            .next_nal(until)
            .map(|n| {
                n.map(|n| NalUnit {
                    data: n.data,
                    ts: n.ts,
                    codec: match n.codec {
                        video::Codec::H264 => NalCodec::H264,
                        video::Codec::H265 => NalCodec::H265,
                    },
                })
            })
            .map_err(stream_error)
    }
}

impl NalOpener for RelayOpener {
    fn open(&self, range: Option<NalRange>) -> Result<Box<dyn NalStream>, StreamError> {
        // Архів ретранслятор віддає лише основним потоком, у реальному часі.
        let req = match range {
            Some(r) => Request::Playback {
                begin: r.from.to_string(),
                end: r.to.to_string(),
            },
            None => Request::Live {
                stream: self.stream,
            },
        };
        self.relay
            .open(
                &self.serial,
                self.channel,
                &req,
                self.code.as_deref(),
                self.timeout,
            )
            .map(|s| Box::new(Stream(s)) as Box<dyn NalStream>)
            .map_err(stream_error)
    }

    fn describe(&self) -> String {
        format!(
            "Hik-Connect {} канал {} ({})",
            hikview_hikconnect::mask_tail(&self.serial, 4),
            self.channel,
            if self.stream == relay::STREAM_MAIN {
                "основний"
            } else {
                "субпотік"
            }
        )
    }
}

/// Підпис плитки каналу: назва з Hik-Connect або номер.
pub fn label(ch: &relay::RelayChannel) -> String {
    if ch.name.is_empty() {
        trf!("Канал {}", "Channel {}", ch.channel)
    } else {
        ch.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_errors_map_to_stream_errors() {
        let key = stream_error(RelayError::WrongCode);
        assert!(matches!(&key, StreamError::Key(m) if m.contains("не підійшов")));
        assert!(!key.is_retryable());
        assert!(!stream_error(RelayError::NeedCode).is_retryable());
        let not_connected = stream_error(RelayError::Refused(relay::RESULT_NOT_CONNECTED));
        assert!(matches!(&not_connected, StreamError::Refused(m) if m.contains("не підключений")));
        assert!(!not_connected.is_retryable());
        assert!(stream_error(RelayError::Refused(5405)).is_retryable());
        assert!(stream_error(RelayError::Api(E::Network("x".into()))).is_retryable());
        assert!(stream_error(RelayError::NoServer).is_retryable());
        assert!(!stream_error(RelayError::Api(E::SessionExpired)).is_retryable());
        assert_eq!(
            stream_error(RelayError::NoChannel(3)),
            StreamError::NotFound
        );
    }

    #[test]
    fn labels_and_masked_description() {
        let ch = |name: &str| relay::RelayChannel {
            channel: 2,
            name: name.into(),
            stream_biz_url: String::new(),
            server: None,
        };
        assert_eq!(label(&ch("Двір")), "Двір");
        assert_eq!(label(&ch("")), "Канал 2");
        let client =
            hikview_hikconnect::Client::new(hikview_hikconnect::Config::new("0".repeat(32)))
                .unwrap();
        let session = hikview_hikconnect::Session {
            base_url: "https://api.example.com".into(),
            session_id: "s".into(),
            refresh_id: "r".into(),
            user_id: "u".into(),
            expires_at: None,
        };
        let o = RelayOpener {
            relay: Arc::new(Relay::new(client, session)),
            serial: "ABCDEFG12345".into(),
            channel: 2,
            stream: relay::STREAM_SUB,
            code: Some("SECRET".into()),
            timeout: Duration::from_secs(1),
        };
        let d = o.describe();
        assert!(!d.contains("ABCDEFG") && d.contains("2345") && !d.contains("SECRET"));
    }
}
