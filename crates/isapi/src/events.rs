//! Потік подій реєстратора: `GET /ISAPI/Event/notification/alertStream` (Фаза 9).
//!
//! Реєстратор тримає відповідь відкритою і пише в неї подію за подією: зазвичай
//! `multipart/mixed` з частинами XML `EventNotificationAlert`, деякі прошивки — суцільний
//! XML без меж частин. Розбір не залежить від цього: у потоці шукаються елементи
//! `<EventNotificationAlert …>…</EventNotificationAlert>`, решта (межі частин, заголовки
//! частин, знімки JPEG деяких подій) пропускається.

use std::io::Read;
use std::time::Duration;

use serde::Deserialize;

use crate::client::Client;
use crate::{IsapiError, Method, xml};

const OPEN: &[u8] = b"<EventNotificationAlert";
const CLOSE: &[u8] = b"</EventNotificationAlert>";
/// Найбільший розмір однієї події в буфері: довша вважається зіпсованою і відкидається.
const MAX_ALERT: usize = 256 * 1024;

/// Подія реєстратора.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    /// Канал (`channelID`, інакше `dynChannelID`); `None` — подія пристрою (диск тощо).
    pub channel: Option<u32>,
    /// Тип як його дає реєстратор: `VMD`, `linedetection`, `videoloss`, `IO`…
    pub kind: String,
    /// `eventState` = `active`. Неактивні — зокрема «пульс» `videoloss` кожні кілька
    /// секунд на багатьох прошивках.
    pub active: bool,
    /// `dateTime` як є (місцевий час реєстратора з поясом чи без).
    pub time: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AlertXml {
    #[serde(rename = "channelID")]
    channel_id: Option<String>,
    #[serde(rename = "dynChannelID")]
    dyn_channel_id: Option<String>,
    event_type: Option<String>,
    event_state: Option<String>,
    event_description: Option<String>,
    date_time: Option<String>,
}

impl Alert {
    /// Розібрати один елемент `EventNotificationAlert`; без `eventType` — `None`.
    pub fn parse(text: &str) -> Option<Self> {
        let x: AlertXml = xml::parse(text).ok()?;
        let kind = x.event_type?.trim().to_string();
        if kind.is_empty() {
            return None;
        }
        // Канал 0 — «немає»: тоді номер у `dynChannelID`.
        let number = |s: &Option<String>| {
            s.as_deref()
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&c| c > 0)
        };
        let channel = number(&x.channel_id).or(number(&x.dyn_channel_id));
        let text = |s: Option<String>| s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        Some(Self {
            channel,
            kind,
            active: x
                .event_state
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("active")),
            time: text(x.date_time),
            description: text(x.event_description),
        })
    }
}

/// Розбір потоку подій частинами, як вони приходять із мережі.
#[derive(Debug, Default)]
pub struct AlertParser {
    buf: Vec<u8>,
}

impl AlertParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Додати прочитані байти; повертає події, що завершилися в них.
    pub fn push(&mut self, data: &[u8]) -> Vec<Alert> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            let Some(start) = find(&self.buf, OPEN) else {
                // Початку події немає: лишити хвіст, у якому міг початися тег.
                let keep = self.buf.len().min(OPEN.len() - 1);
                self.buf.drain(..self.buf.len() - keep);
                break;
            };
            let Some(end) = find(&self.buf[start..], CLOSE) else {
                self.buf.drain(..start);
                if self.buf.len() > MAX_ALERT {
                    // Зіпсована подія: відкинути її початок і шукати наступну.
                    self.buf.drain(..OPEN.len());
                    continue;
                }
                break;
            };
            let end = start + end + CLOSE.len();
            // Обірвана подія перед цілою: читати від останнього початку перед кінцем.
            let start = start + rfind(&self.buf[start..end], OPEN).unwrap_or(0);
            if let Ok(text) = std::str::from_utf8(&self.buf[start..end])
                && let Some(alert) = Alert::parse(text)
            {
                out.push(alert);
            }
            self.buf.drain(..end);
        }
        out
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).rposition(|w| w == needle)
}

/// Що сталося в потоці: для `on_data` у [`Client::alert_stream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamItem {
    /// Прийшли байти без завершеної події (межа частини, «пульс» тощо): з'єднання живе.
    Data,
    Alert(Alert),
}

impl Client {
    /// Тримати потік подій відкритим і передавати кожну подію в `on_item`; `false` з
    /// `on_item` закриває потік. Повертає `Ok`, коли реєстратор закрив з'єднання, `on_item`
    /// попросив зупинитись чи минув `max_duration` (тоді — [`IsapiError::Timeout`]). Мертве
    /// з'єднання (вимкнений кабель) виявляє TCP keepalive клієнта — за кілька десятків
    /// секунд.
    pub fn alert_stream(
        &self,
        max_duration: Duration,
        mut on_item: impl FnMut(StreamItem) -> bool,
    ) -> Result<(), IsapiError> {
        let mut response = self.send_with_timeout(
            Method::GET,
            "/ISAPI/Event/notification/alertStream",
            None,
            max_duration,
        )?;
        let mut parser = AlertParser::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let n = match response.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(crate::records::read_error(e, max_duration)),
            };
            let alerts = parser.push(&buf[..n]);
            if alerts.is_empty() && !on_item(StreamItem::Data) {
                return Ok(());
            }
            for a in alerts {
                if !on_item(StreamItem::Alert(a)) {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VMD: &str = r#"<EventNotificationAlert version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema">
<ipAddress>10.0.0.2</ipAddress>
<portNo>80</portNo>
<protocol>HTTP</protocol>
<macAddress>00:00:00:00:00:00</macAddress>
<channelID>3</channelID>
<dateTime>2026-12-20T14:02:10+02:00</dateTime>
<activePostCount>1</activePostCount>
<eventType>VMD</eventType>
<eventState>active</eventState>
<eventDescription>Motion alarm</eventDescription>
</EventNotificationAlert>"#;

    const HEARTBEAT: &str = r#"<EventNotificationAlert version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema">
<ipAddress>10.0.0.2</ipAddress>
<dynChannelID>1</dynChannelID>
<channelID>0</channelID>
<dateTime>2026-12-20T14:02:11+02:00</dateTime>
<activePostCount>0</activePostCount>
<eventType>videoloss</eventType>
<eventState>inactive</eventState>
<eventDescription>videoloss alarm</eventDescription>
</EventNotificationAlert>"#;

    #[test]
    fn parses_alert_fields() {
        let a = Alert::parse(VMD).unwrap();
        assert_eq!(a.channel, Some(3));
        assert_eq!(a.kind, "VMD");
        assert!(a.active);
        assert_eq!(a.time.as_deref(), Some("2026-12-20T14:02:10+02:00"));
        assert_eq!(a.description.as_deref(), Some("Motion alarm"));
        // channelID 0 — береться dynChannelID.
        let h = Alert::parse(HEARTBEAT).unwrap();
        assert_eq!((h.channel, h.active), (Some(1), false));
        assert!(Alert::parse("<EventNotificationAlert></EventNotificationAlert>").is_none());
    }

    #[test]
    fn multipart_stream_in_small_pieces() {
        let stream = format!(
            "--boundary\r\nContent-Type: application/xml; charset=\"UTF-8\"\r\nContent-Length: {}\r\n\r\n{VMD}\r\n--boundary\r\nContent-Type: image/jpeg\r\n\r\n\u{ff}\u{d8} binary\r\n--boundary\r\nContent-Type: application/xml\r\n\r\n{HEARTBEAT}\r\n",
            VMD.len()
        );
        // Будь-яке розбиття на шматки дає ті самі події.
        for size in [1, 7, 64, stream.len()] {
            let mut p = AlertParser::new();
            let alerts: Vec<Alert> = stream
                .as_bytes()
                .chunks(size)
                .flat_map(|c| p.push(c))
                .collect();
            let kinds: Vec<&str> = alerts.iter().map(|a| a.kind.as_str()).collect();
            assert_eq!(kinds, ["VMD", "videoloss"], "шматки по {size}");
            assert!(p.buf.len() < OPEN.len(), "буфер не росте: {}", p.buf.len());
        }
    }

    #[test]
    fn raw_xml_stream_and_broken_alert() {
        let mut p = AlertParser::new();
        let mut alerts = p.push(format!("{VMD}{HEARTBEAT}").as_bytes());
        assert_eq!(alerts.len(), 2);
        // Початок без кінця довший за межу відкидається, наступна подія читається.
        let mut junk = b"<EventNotificationAlert>".to_vec();
        junk.resize(MAX_ALERT + 10, b'x');
        alerts = p.push(&junk);
        assert!(alerts.is_empty());
        alerts = p.push(VMD.as_bytes());
        assert_eq!(alerts.len(), 1);
        // Обірвана подія, а за нею ціла в тому самому шматку.
        alerts = p.push(format!("<EventNotificationAlert><eventType>VMD{HEARTBEAT}").as_bytes());
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].kind, "videoloss");
    }
}
