//! Пошук і завантаження записів: `ContentMgmt/search`, `ContentMgmt/download`.

use hikview_core::lang::tr;
use std::fmt;
use std::io::{Read, Write};
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::Deserialize;

use crate::client::Client;
use crate::{IsapiError, Method, auth, xml};
pub use hikview_core::time::RecTime;

/// Записів на одну сторінку пошуку (як у `main`).
pub const PAGE_SIZE: u32 = 40;
/// Найбільше сторінок одного пошуку: 2000 відрізків.
pub const MAX_PAGES: u32 = 50;
/// Пауза перед повтором тимчасової помилки 500.
const RETRY_PAUSE: Duration = Duration::from_millis(250);
/// Пошук по годинах після `deviceError` — для періодів до стількох годин; довший період
/// позначається недоступним цілком.
const SPLIT_MAX_HOURS: i64 = 48;
/// Найкоротший таймаут запиту пошуку: на DVR пошук за довгий період буває повільним
/// (у `main` — 15 с).
const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);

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
            Self::Continuous => f.write_str(tr("постійний", "continuous")),
            Self::Motion => f.write_str(tr("рух", "motion")),
            Self::Alarm => f.write_str(tr("тривога", "alarm")),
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
    /// Періоди `[від, до)`, за які реєстратор не віддав список (`500 deviceError` і на
    /// пошук по годинах): записи там можуть бути. DS-7216HUHI-K2 V4.25 так відповідає
    /// саме за години з записами.
    pub unavailable: Vec<(RecTime, RecTime)>,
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

/// `playbackURI` з іншими `starttime` і `endtime` (додаються, якщо їх не було).
/// Інші параметри (`name`, `size`) лишаються.
pub fn with_range(uri: &str, from: &RecTime, to: &RecTime) -> String {
    let (base, query) = uri.split_once('?').unwrap_or((uri, ""));
    let mut parts: Vec<String> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .filter(|p| {
            let key = p.split('=').next().unwrap_or("").to_ascii_lowercase();
            key != "starttime" && key != "endtime"
        })
        .map(str::to_string)
        .collect();
    parts.insert(0, format!("endtime={}", to.compact()));
    parts.insert(0, format!("starttime={}", from.compact()));
    format!("{base}?{}", parts.join("&"))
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

/// `500` з `deviceError`: так реєстратор відповідає на порожній чи вимкнений канал, DS-7216HUHI-K2
/// V4.25 — на період із записами, які не може перелічити,
/// а частина прошивок — і на `metadataList`.
/// Додати `[a, b)` до недоступних періодів, злити з попереднім, якщо вони суміжні.
fn mark_unavailable(list: &mut Vec<(RecTime, RecTime)>, a: RecTime, b: RecTime) {
    match list.last_mut() {
        Some(last) if last.1 == a => last.1 = b,
        _ => list.push((a, b)),
    }
}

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
    ///   `deviceError` — пошук по годинах (період до 48 год), години з `deviceError` — у
    ///   [`Search::unavailable`]. Порожній канал так дає всі години недоступними.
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
        let mut out = Search::default();
        if !self.search_span(track, from, to, kind, true, &mut out)? {
            return Ok(out);
        }
        // `deviceError` з `metadataList` і без нього. Частина прошивок так відповідає на
        // порожній канал, а DS-7216HUHI-K2 V4.25 — на період із записами, який не може
        // перелічити; по годинах вона віддає те, що може.
        let hours = (to.seconds() - from.seconds() + 3_599) / 3_600;
        if hours <= 1 || hours > SPLIT_MAX_HOURS {
            out.unavailable.push((from, to));
            return Ok(out);
        }
        // По годинах — у тому ж режимі metadataList, що й до цього пошуку.
        out.without_metadata = self.search_without_metadata.load(Ordering::Relaxed);
        let mut answered = false;
        let mut a = from;
        while a < to {
            let b = RecTime::from_seconds((a.seconds() + 3_600).min(to.seconds()));
            match self.search_span(track, a, b, kind, false, &mut out) {
                Ok(false) => answered = true,
                Ok(true) => mark_unavailable(&mut out.unavailable, a, b),
                Err(e) => {
                    // Решта періоду лишається невідомою.
                    mark_unavailable(&mut out.unavailable, a, to);
                    out.incomplete = Some(e);
                    break;
                }
            }
            a = b;
        }
        if !answered && out.incomplete.is_none() {
            // Жодна година не відповіла: порожній чи вимкнений канал — записів немає.
            out.unavailable.clear();
        }
        // Запис через межу години приходить за обидві години.
        let mut seen = std::collections::HashSet::new();
        out.segments
            .retain(|s| seen.insert((s.start, s.end, s.playback_uri.clone())));
        Ok(out)
    }

    /// Пошук за один період, з усіма сторінками; відрізки додаються в `out`. `Ok(true)` —
    /// перша сторінка відповіла `deviceError` (з `fallback` — і без `metadataList` теж).
    fn search_span(
        &self,
        track: u32,
        from: RecTime,
        to: RecTime,
        kind: Option<&str>,
        fallback: bool,
        out: &mut Search,
    ) -> Result<bool, IsapiError> {
        let id = search_id();
        let mut metadata = !self.search_without_metadata.load(Ordering::Relaxed);
        let mut position = 0;
        let mut pages = 0;
        while pages < MAX_PAGES {
            let first = pages == 0;
            let body = search_body(&id, track, &from, &to, position, metadata, kind);
            let page = match self.search_page(&body, first) {
                Ok(p) => p,
                Err(e) if first && device_error(&e) && metadata && fallback => {
                    metadata = false;
                    out.without_metadata = true;
                    let body = search_body(&id, track, &from, &to, position, false, None);
                    match self.search_page(&body, false) {
                        Ok(p) => {
                            // Без metadataList реєстратор віддав записи, з ним — ні:
                            // запам'ятати. Порожня відповідь нічого не доводить: такі
                            // прошивки відповідають `deviceError` і без нього.
                            if !p.match_list.items.is_empty() {
                                self.search_without_metadata.store(true, Ordering::Relaxed);
                            }
                            p
                        }
                        Err(e) if device_error(&e) => return Ok(true),
                        Err(e) => return Err(e),
                    }
                }
                Err(e) if first && device_error(&e) => return Ok(true),
                Err(e) if first => return Err(e),
                Err(e) => {
                    out.incomplete = Some(e);
                    return Ok(false);
                }
            };
            pages += 1;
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
                return Ok(false);
            }
            position += count;
        }
        // Вийшли за ліміт сторінок, а реєстратор має ще.
        out.incomplete = Some(IsapiError::Truncated(out.segments.len()));
        Ok(false)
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
pub(crate) fn read_error(e: std::io::Error, timeout: Duration) -> IsapiError {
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
    fn range_in_playback_uri() {
        let from = RecTime::parse("2026-12-15T08:00:00").unwrap();
        let to = from.add_seconds(60);
        assert_eq!(
            with_range(
                "rtsp://h/Streaming/tracks/101/?starttime=20261215T075500Z&endtime=20261215T081000Z&name=00001&size=99",
                &from,
                &to
            ),
            "rtsp://h/Streaming/tracks/101/?starttime=20261215T080000Z&endtime=20261215T080100Z&name=00001&size=99"
        );
        assert_eq!(
            with_range("rtsp://h/t", &from, &to),
            "rtsp://h/t?starttime=20261215T080000Z&endtime=20261215T080100Z"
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
