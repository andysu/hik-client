//! Пошук і завантаження записів: `ContentMgmt/search`, `ContentMgmt/download`.

use std::fmt;
use std::io::{Read, Write};
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::Deserialize;

use crate::client::Client;
use crate::{IsapiError, Method, auth, xml};

/// Записів на одну сторінку пошуку (як у `main`).
pub const PAGE_SIZE: u32 = 40;
/// Найбільше сторінок одного пошуку: 2000 відрізків.
pub const MAX_PAGES: u32 = 50;
/// Пауза перед повтором тимчасової помилки 500.
const RETRY_PAUSE: Duration = Duration::from_millis(250);
/// Найкоротший таймаут запиту пошуку: на DVR пошук за довгий період буває повільним
/// (у `main` — 15 с).
const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);

/// Час реєстратора: `YYYY-MM-DDTHH:MM:SS`, як його передає ISAPI (з `Z` чи без).
///
/// Часовий пояс не перетворюється: Hikvision здебільшого позначає `Z` місцевий час
/// реєстратора, тож значення лишається в часі реєстратора.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl RecTime {
    /// Розібрати `YYYY-MM-DDTHH:MM:SS` з необов'язковим `Z` чи зміщенням `±HH:MM`
    /// (зміщення відкидається), або лише дату `YYYY-MM-DD` (00:00:00).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (date, time) = match s.split_once(['T', ' ']) {
            Some((d, t)) => (d, t),
            None => (s, "00:00:00"),
        };
        let time = time.trim_end_matches('Z');
        let time = time.get(..8).unwrap_or(time);
        let d: Vec<&str> = date.split('-').collect();
        let t: Vec<&str> = time.split(':').collect();
        if d.len() != 3 || t.len() != 3 {
            return None;
        }
        let r = Self {
            year: d[0].parse().ok()?,
            month: d[1].parse().ok()?,
            day: d[2].parse().ok()?,
            hour: t[0].parse().ok()?,
            minute: t[1].parse().ok()?,
            second: t[2].parse().ok()?,
        };
        let valid = (1..=12).contains(&r.month)
            && (1..=days_in_month(r.year, r.month)).contains(&r.day)
            && r.hour < 24
            && r.minute < 60
            && r.second < 60;
        valid.then_some(r)
    }

    /// Формат запиту ISAPI: `YYYY-MM-DDTHH:MM:SSZ`.
    pub fn isapi(&self) -> String {
        format!("{self}Z")
    }

    /// Секунди від 1970-01-01T00:00:00 (без часового поясу) — для різниць.
    pub fn seconds(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day) * 86_400
            + i64::from(self.hour) * 3600
            + i64::from(self.minute) * 60
            + i64::from(self.second)
    }

    /// Наступна доба, 00:00:00.
    pub fn next_day(&self) -> Self {
        let (mut y, mut m, mut d) = (self.year, self.month, self.day + 1);
        if d > days_in_month(y, m) {
            d = 1;
            m += 1;
            if m > 12 {
                m = 1;
                y += 1;
            }
        }
        Self {
            year: y,
            month: m,
            day: d,
            hour: 0,
            minute: 0,
            second: 0,
        }
    }
}

impl fmt::Display for RecTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// Дні від 1970-01-01 (алгоритм Говарда Гіннанта).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Тип запису з `metadataMatches`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordType {
    /// Постійний запис за розкладом (`timing`).
    Continuous,
    /// Детектор руху (`motion`, `VMD`).
    Motion,
    /// Тривожний вхід (`alarm`).
    Alarm,
    /// Інша подія: назва, як її передав реєстратор.
    Other(String),
    /// Реєстратор тип не повідомив.
    Unknown,
}

impl RecordType {
    fn from_descriptor(d: Option<&str>) -> Self {
        let Some(d) = d.map(str::trim).filter(|d| !d.is_empty()) else {
            return Self::Unknown;
        };
        // `recordType.meta.hikvision.com/timing` → `timing`.
        let name = d.rsplit('/').next().unwrap_or(d);
        match name.to_ascii_lowercase().as_str() {
            // Пошук без фільтра: реєстратор позначає всі відрізки так, тип невідомий.
            "allevent" | "allrecordtype" | "all" => Self::Unknown,
            "timing" | "continuous" | "allday" => Self::Continuous,
            "motion" | "vmd" | "motiondetection" => Self::Motion,
            "alarm" | "alarminput" => Self::Alarm,
            _ => Self::Other(name.to_string()),
        }
    }
}

impl fmt::Display for RecordType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Continuous => f.write_str("постійний"),
            Self::Motion => f.write_str("рух"),
            Self::Alarm => f.write_str("тривога"),
            Self::Other(s) => f.write_str(s),
            Self::Unknown => f.write_str("—"),
        }
    }
}

/// Відрізок запису.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Трек: канал × 100 + 1.
    pub track: u32,
    pub start: RecTime,
    pub end: RecTime,
    pub kind: RecordType,
    /// Адреса для `ContentMgmt/download` і RTSP-відтворення.
    pub playback_uri: String,
}

impl Segment {
    pub fn duration(&self) -> Duration {
        Duration::from_secs((self.end.seconds() - self.start.seconds()).max(0) as u64)
    }
}

/// Результат пошуку.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Search {
    pub segments: Vec<Segment>,
    /// Сторінок запитано.
    pub pages: u32,
    /// Пошук обірвався на сторінці після першої: відрізки неповні, тут причина.
    pub incomplete: Option<IsapiError>,
    /// Реєстратор не прийняв `metadataList` і пошук повторено без нього
    /// (тип запису тоді невідомий).
    pub without_metadata: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CmSearchResult {
    response_status_strg: Option<String>,
    #[serde(default)]
    match_list: MatchList,
}

#[derive(Debug, Default, Deserialize)]
struct MatchList {
    #[serde(rename = "searchMatchItem", default)]
    items: Vec<MatchItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MatchItem {
    #[serde(rename = "trackID")]
    track_id: Option<String>,
    time_span: Option<TimeSpan>,
    media_segment_descriptor: Option<MediaSegment>,
    metadata_matches: Option<MetadataMatches>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TimeSpan {
    start_time: String,
    end_time: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaSegment {
    #[serde(rename = "playbackURI")]
    playback_uri: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MetadataMatches {
    metadata_descriptor: Option<String>,
}

/// Новий `searchID`: UUID версії 4 з випадкових бітів.
pub fn search_id() -> String {
    let a = auth::random_u64();
    let b = auth::random_u64();
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&a.to_be_bytes());
    bytes[8..].copy_from_slice(&b.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let h: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

/// Екранувати текст для XML.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn search_body(
    id: &str,
    track: u32,
    from: &RecTime,
    to: &RecTime,
    position: u32,
    metadata: bool,
    kind: Option<&str>,
) -> String {
    let metadata = if metadata {
        let kind = kind.map(|k| format!("/{}", escape(k))).unwrap_or_default();
        format!(
            "\n  <metadataList>\n    <metadataDescriptor>//recordType.meta.std-cgi.com{kind}</metadataDescriptor>\n  </metadataList>"
        )
    } else {
        String::new()
    };
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<CMSearchDescription>
  <searchID>{id}</searchID>
  <trackList>
    <trackID>{track}</trackID>
  </trackList>
  <timeSpanList>
    <timeSpan>
      <startTime>{}</startTime>
      <endTime>{}</endTime>
    </timeSpan>
  </timeSpanList>
  <maxResults>{PAGE_SIZE}</maxResults>
  <searchResultPostion>{position}</searchResultPostion>{metadata}
</CMSearchDescription>"#,
        from.isapi(),
        to.isapi()
    )
}

/// `500` з `deviceError`: так реєстратор відповідає на порожній чи вимкнений канал,
/// а частина прошивок — і на `metadataList`.
fn device_error(e: &IsapiError) -> bool {
    matches!(e, IsapiError::Http { status: 500, message } if message.contains("deviceError"))
}

impl Client {
    fn search_page(&self, body: &str, first: bool) -> Result<CmSearchResult, IsapiError> {
        let timeout = self.timeout().max(SEARCH_TIMEOUT);
        let run = || {
            self.xml_request_timeout::<CmSearchResult>(
                Method::POST,
                "/ISAPI/ContentMgmt/search",
                Some(body),
                Some(timeout),
            )
        };
        match run() {
            // Тимчасова 500 на першій сторінці — один повтор; `deviceError` обробляє
            // викликач (повтор без metadataList).
            Err(e @ IsapiError::Http { status: 500, .. }) if first && !device_error(&e) => {
                std::thread::sleep(RETRY_PAUSE);
                run()
            }
            r => r,
        }
    }

    /// Відрізки запису каналу за період `[from, to)`, у часі реєстратора.
    ///
    /// - `500 deviceError` на першій сторінці: повтор без `metadataList`; знову
    ///   `deviceError` — записів немає (порожній результат).
    /// - Помилка на наступних сторінках: уже отримані відрізки зберігаються, причина —
    ///   у [`Search::incomplete`].
    pub fn search(&self, channel: u32, from: RecTime, to: RecTime) -> Result<Search, IsapiError> {
        self.search_kind(channel, from, to, None)
    }

    /// Як [`Client::search`], лише записи типу `kind` — назва типу ISAPI
    /// (`metadataDescriptor` `//recordType.meta.std-cgi.com/<kind>`), наприклад `timing`
    /// чи `VMD`. Реєстратор, який не приймає `metadataList`, фільтр ігнорує:
    /// тоді [`Search::without_metadata`].
    ///
    /// Тип відрізка береться лише з відповіді: прошивка може ігнорувати невідомий
    /// фільтр і повернути всі відрізки (DS-7108NI-Q1 V4.76 на `SMART`).
    pub fn search_kind(
        &self,
        channel: u32,
        from: RecTime,
        to: RecTime,
        kind: Option<&str>,
    ) -> Result<Search, IsapiError> {
        if channel == 0 {
            return Err(IsapiError::Invalid("номер каналу починається з 1".into()));
        }
        if to <= from {
            return Err(IsapiError::Invalid(
                "кінець періоду має бути пізніше початку".into(),
            ));
        }
        let track = channel * 100 + 1;
        let id = search_id();
        let mut out = Search::default();
        let mut metadata = !self.search_without_metadata.load(Ordering::Relaxed);
        let mut position = 0;
        while out.pages < MAX_PAGES {
            let first = out.pages == 0;
            let body = search_body(&id, track, &from, &to, position, metadata, kind);
            let page = match self.search_page(&body, first) {
                Ok(p) => p,
                Err(e) if first && device_error(&e) && metadata => {
                    metadata = false;
                    out.without_metadata = true;
                    let body = search_body(&id, track, &from, &to, position, false, None);
                    match self.search_page(&body, false) {
                        Ok(p) => {
                            // Без metadataList працює, з ним — ні: запам'ятати.
                            self.search_without_metadata.store(true, Ordering::Relaxed);
                            p
                        }
                        Err(e) if device_error(&e) => return Ok(out),
                        Err(e) => return Err(e),
                    }
                }
                Err(e) if first => return Err(e),
                Err(e) => {
                    out.incomplete = Some(e);
                    return Ok(out);
                }
            };
            out.pages += 1;
            let count = page.match_list.items.len() as u32;
            for item in page.match_list.items {
                let Some(span) = item.time_span else { continue };
                let (Some(start), Some(end)) = (
                    RecTime::parse(&span.start_time),
                    RecTime::parse(&span.end_time),
                ) else {
                    continue;
                };
                out.segments.push(Segment {
                    track: item
                        .track_id
                        .and_then(|t| t.trim().parse().ok())
                        .unwrap_or(track),
                    start,
                    end,
                    kind: RecordType::from_descriptor(
                        item.metadata_matches
                            .as_ref()
                            .and_then(|m| m.metadata_descriptor.as_deref()),
                    ),
                    playback_uri: item
                        .media_segment_descriptor
                        .and_then(|m| xml::text(m.playback_uri.as_deref()))
                        .unwrap_or_default(),
                });
            }
            let more = page
                .response_status_strg
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("MORE"));
            if !more || count == 0 {
                return Ok(out);
            }
            position += count;
        }
        // Вийшли за ліміт сторінок, а реєстратор має ще.
        out.incomplete = Some(IsapiError::Truncated(out.segments.len()));
        Ok(out)
    }

    /// Завантажити запис за `playbackURI` у `out`. `progress` отримує кількість
    /// байтів після кожного блоку; `false` зупиняє завантаження. Повертає кількість
    /// байтів і `Content-Type` відповіді.
    ///
    /// Спершу `GET` з тілом (так описано в ISAPI), а якщо реєстратор його не приймає —
    /// `POST`. Загальний таймаут — `max_duration`, таймаут підключення — з [`crate::Config`].
    pub fn download(
        &self,
        playback_uri: &str,
        out: &mut impl Write,
        max_duration: Duration,
        mut progress: impl FnMut(u64) -> bool,
    ) -> Result<Download, IsapiError> {
        let uri = playback_uri.trim();
        if uri.is_empty() {
            return Err(IsapiError::Invalid("порожній playbackURI".into()));
        }
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><downloadRequest version="1.0" xmlns="http://www.isapi.org/ver20/XMLSchema"><playbackURI>{}</playbackURI></downloadRequest>"#,
            escape(uri)
        );
        let send = |method| {
            self.send_with_timeout(
                method,
                "/ISAPI/ContentMgmt/download",
                Some(("application/xml", body.as_bytes())),
                max_duration,
            )
        };
        // Непідтримуваний метод Hikvision повідомляє по-різному: 400, 403 (зокрема
        // `methodNotAllowed`), 405 або `notSupport`.
        let (mut response, method) = match send(Method::GET) {
            Ok(r) => (r, "GET"),
            Err(
                IsapiError::NotSupported(_)
                | IsapiError::Forbidden(_)
                | IsapiError::Http {
                    status: 400 | 405, ..
                },
            ) => (send(Method::POST)?, "POST"),
            Err(e) => return Err(e),
        };
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        // Помилка замість запису: XML чи HTML з кодом 200.
        let lower = content_type.to_ascii_lowercase();
        if lower.contains("xml") || lower.starts_with("text/") {
            let mut text = String::new();
            let _ = (&mut response).take(64 * 1024).read_to_string(&mut text);
            let message = crate::xml::ResponseStatus::from_root(&text)
                .map(|rs| rs.message())
                .unwrap_or_else(|| text.chars().take(200).collect());
            return Err(IsapiError::Http {
                status: response.status().as_u16(),
                message: format!("замість запису відповідь {content_type}: {message}"),
            });
        }
        let mut total = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match response.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(read_error(e, max_duration)),
            };
            out.write_all(&buf[..n])
                .map_err(|e| IsapiError::Network(format!("запис у файл: {e}")))?;
            total += n as u64;
            if !progress(total) {
                return Ok(Download {
                    bytes: total,
                    content_type,
                    method,
                    stopped: true,
                });
            }
        }
        Ok(Download {
            bytes: total,
            content_type,
            method,
            stopped: false,
        })
    }
}

/// Помилка читання тіла: reqwest загортає свої помилки (зокрема таймаут) в `io::Error`.
fn read_error(e: std::io::Error, timeout: Duration) -> IsapiError {
    if e.kind() == std::io::ErrorKind::TimedOut {
        return IsapiError::Timeout(timeout);
    }
    let text = e.to_string();
    match e
        .into_inner()
        .map(|inner| inner.downcast::<reqwest::Error>())
    {
        Some(Ok(re)) => crate::client::timed(*re, timeout),
        _ => IsapiError::Network(text),
    }
}

/// Результат [`Client::download`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub bytes: u64,
    pub content_type: String,
    /// Метод, який прийняв реєстратор.
    pub method: &'static str,
    /// Зупинено колбеком `progress`.
    pub stopped: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rec_time() {
        let t = RecTime::parse("2026-12-14T08:00:05Z").unwrap();
        assert_eq!(t.isapi(), "2026-12-14T08:00:05Z");
        assert_eq!(RecTime::parse("2026-12-14 08:00:05").unwrap(), t);
        assert_eq!(RecTime::parse("2026-12-14T08:00:05+02:00").unwrap(), t);
        assert_eq!(
            RecTime::parse("2026-12-14").unwrap().to_string(),
            "2026-12-14T00:00:00"
        );
        assert!(RecTime::parse("2026-02-29").is_none());
        assert!(RecTime::parse("2028-02-29").is_some());
        assert!(RecTime::parse("2026-12-14T24:00:00").is_none());
        assert!(RecTime::parse("x").is_none());
        let a = RecTime::parse("2026-12-31T23:59:00").unwrap();
        let b = a.next_day();
        assert_eq!(b.to_string(), "2027-01-01T00:00:00");
        assert_eq!(b.seconds() - a.seconds(), 60);
        assert_eq!(RecTime::parse("1970-01-02").unwrap().seconds(), 86_400);
    }

    #[test]
    fn record_types() {
        let t = |d: &str| RecordType::from_descriptor(Some(d));
        assert_eq!(
            t("recordType.meta.hikvision.com/timing"),
            RecordType::Continuous
        );
        assert_eq!(t("recordType.meta.std-cgi.com/VMD"), RecordType::Motion);
        assert_eq!(
            t("recordType.meta.std-cgi.com/AlarmInput"),
            RecordType::Alarm
        );
        assert_eq!(
            t("recordType.meta.std-cgi.com/lineDetection"),
            RecordType::Other("lineDetection".into())
        );
        assert_eq!(RecordType::from_descriptor(None), RecordType::Unknown);
        assert_eq!(
            t("recordType.meta.std-cgi.com/allEvent"),
            RecordType::Unknown
        );
    }

    #[test]
    fn uuid_format() {
        let id = search_id();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(id, search_id());
    }

    #[test]
    fn body_has_required_fields() {
        let from = RecTime::parse("2026-12-14").unwrap();
        let b = search_body("id-1", 501, &from, &from.next_day(), 40, true, None);
        for part in [
            "<searchID>id-1</searchID>",
            "<trackID>501</trackID>",
            "<startTime>2026-12-14T00:00:00Z</startTime>",
            "<endTime>2026-12-15T00:00:00Z</endTime>",
            "<maxResults>40</maxResults>",
            "<searchResultPostion>40</searchResultPostion>",
            "<metadataList>",
        ] {
            assert!(b.contains(part), "{part}");
        }
        assert!(
            !search_body("i", 1, &from, &from.next_day(), 0, false, None).contains("metadataList")
        );
        assert!(
            search_body("i", 1, &from, &from.next_day(), 0, true, Some("VMD")).contains(
                "<metadataDescriptor>//recordType.meta.std-cgi.com/VMD</metadataDescriptor>"
            )
        );
        assert_eq!(escape("a&b<c>"), "a&amp;b&lt;c&gt;");
    }
}
