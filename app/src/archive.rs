//! Архів однієї камери (Фаза 7.2): стан перегляду, пошук відрізків у фоновому потоці,
//! місцевий час. Воркер відтворення — той самий [`Feed`], що й у плиток.

use hikview_core::lang::tr;
use hikview_core::trf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hikview_core::time::RecTime;
use hikview_isapi::{Client, Config};
use hikview_stream::Speed;

use crate::tile::{Feed, State};
use crate::timeline::{self, Span, Zoom};

/// Найдовше очікування кадру кроку: далі кнопки знову доступні (watchdog джерела — 10 с).
pub const STEP_TIMEOUT: Duration = Duration::from_secs(12);
/// Розриви між відрізками до цієї тривалості на шкалі не показуються (реєстратор їх
/// перескакує сам).
const JOIN_MS: i64 = 2_000;
/// Перемотка назад у прогалину — до стількох останніх мс попереднього запису.
pub const BACK_MS: i64 = 10_000;
/// Сьогодні архів відкривається на стільки раніше поточного часу: останні ~45 с
/// реєстратор віддає із запізненням (Фаза 7.1).
pub const TODAY_LAG_S: i64 = 120;
/// Через Hik-Connect «сьогодні» після кінця останнього запису — його остання хвилина.
pub const RELAY_RECENT_MS: i64 = 60_000;

/// Результат фонового пошуку відрізків.
pub type SearchResult = Result<Found, String>;

#[derive(Debug, Clone)]
pub struct Found {
    pub records: Vec<Span>,
    pub segments: usize,
    pub took: Duration,
    /// Список неповний (помилка на пізнішій сторінці, забагато відрізків).
    pub incomplete: Option<String>,
    /// Періоди, за які реєстратор не віддав список (`deviceError`): записи там можуть
    /// бути, відтворення звідти дозволене.
    pub unavailable: Vec<Span>,
    /// Сьогодні: від останнього знайденого запису до поточного часу реєстратор нічого не
    /// перелічив (DS-7216HUHI-K2 V4.25 не віддає записи відкритого файлу); записи там
    /// можуть бути, відтворення звідти дозволене.
    pub pending: Option<Span>,
    /// Файли запису основного потоку (ISAPI) для збереження фрагмента; через Hik-Connect
    /// порожньо.
    pub files: Vec<RecFile>,
}

/// Файл запису на реєстраторі: межі (мс, час реєстратора) і адреса для завантаження.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecFile {
    pub start: i64,
    pub end: i64,
    pub uri: String,
}

/// З якого часу почати відтворення доби, коли прийде список відрізків.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// Явний час (`--at`, мс): у прогалині — початок наступного запису.
    At(i64),
    /// Сьогодні, трохи раніше поточного часу: у прогалині — кінець попереднього запису.
    Recent(i64),
    /// Перший запис доби.
    First,
    /// Через Hik-Connect, після кінця останнього відомого запису сьогоднішньої доби (новий
    /// пошук): з `t`, якщо запис подовжився чи з'явився наступний; інакше — нічого.
    Continue(i64),
}

/// Стан пошуку відрізків для шкали.
#[derive(Debug, Clone)]
pub enum Search {
    Running,
    Done(Found),
    Failed(String),
    /// ISAPI не налаштовано (без пароля чи з `--no-isapi`): шкала без відрізків.
    Unavailable,
}

pub struct ArchiveView {
    /// Плитка, у текстуру якої йдуть кадри архіву.
    pub tile: usize,
    pub channel: u32,
    /// Початок доби, мс.
    pub day: i64,
    pub feed: Feed,
    /// Куди можна перейти: відрізки запису разом із періодами без списку.
    pub records: Vec<Span>,
    /// Періоди без списку (`deviceError`, сьогодні — ще не перелічене) — на шкалі штриховані.
    pub unavailable: Vec<Span>,
    pub search: Search,
    pub search_generation: u64,
    pub zoom: Zoom,
    /// Відкритий список записів за добу (кнопка «Записи», `L`).
    pub list_open: bool,
    /// Крок на паузі надіслано, кадру ще немає: лічильники джерела (`frames`, `steps`)
    /// на момент надсилання і час.
    pub stepping: Option<(u64, u64, Instant)>,
    pub speed: Speed,
    pub paused: bool,
    /// Пауза, задана під час буферизації чи перед згортанням вікна: ставиться з першим кадром.
    pub pending_pause: bool,
    /// Доба — сьогодні: запис після кінця останнього знайденого відрізка може бути.
    pub today: bool,
    /// Старт, що чекає на список відрізків.
    pub waiting: Option<Start>,
    /// Ціль останньої перемотки: до першого кадру після неї позицією показується вона.
    pub seek: Option<(i64, Instant)>,
    /// Позиція на момент зупинки (вікно приховане): з неї продовжити.
    pub resume_at: Option<i64>,
    /// Запасні моменти старту «сьогодні», раніше за поточний: реєстратор може ще не
    /// віддавати останні хвилини, хоча пошук їх показує. Наступний — після «запису немає».
    pub fallback: Vec<i64>,
    /// Архів через ретранслятор Hik-Connect: лише швидкість x1.
    pub relay: bool,
}

impl ArchiveView {
    pub fn new(tile: usize, channel: u32, day: i64, feed: Feed) -> Self {
        Self {
            tile,
            channel,
            day,
            feed,
            relay: false,
            records: Vec::new(),
            unavailable: Vec::new(),
            search: Search::Running,
            search_generation: 0,
            zoom: Zoom::Day,
            list_open: false,
            stepping: None,
            speed: Speed::Normal,
            paused: false,
            pending_pause: false,
            today: false,
            waiting: None,
            seek: None,
            resume_at: None,
            fallback: Vec::new(),
        }
    }

    /// Крок ще виконується: після надсилання джерело не показало кадру і не завершило
    /// крок, і минуло менше [`STEP_TIMEOUT`]. Сеанс, що зупинився чи впав, кроку не
    /// завершить.
    pub fn stepping_now(&self) -> bool {
        let Some((frames, steps, since)) = self.stepping else {
            return false;
        };
        if since.elapsed() > STEP_TIMEOUT
            || matches!(
                self.feed.state,
                State::Failed(_) | State::Ended | State::Idle
            )
        {
            return false;
        }
        let Some(s) = self.feed.source() else {
            return false;
        };
        let stats = s.stats();
        stats.frames.load(std::sync::atomic::Ordering::Relaxed) == frames
            && stats.steps.load(std::sync::atomic::Ordering::Relaxed) == steps
    }

    /// Поточна позиція: ціль перемотки до першого кадру, інакше час останнього кадру.
    pub fn position(&self) -> Option<i64> {
        if let Some((t, _)) = self.seek {
            return Some(t);
        }
        self.feed.source().and_then(|s| s.stats().position())
    }

    /// Позиція, а поки відтворення не почалось — момент, з якого архів має стартувати
    /// (щоб швидке повторне перемикання камери не губило час).
    pub fn target(&self) -> Option<i64> {
        self.position().or(match self.waiting {
            Some(Start::At(t) | Start::Recent(t)) => Some(t),
            _ => None,
        })
    }

    pub fn day_time(&self) -> RecTime {
        RecTime::from_seconds(self.day.div_euclid(1000))
    }

    /// Куди перейти з урахуванням прогалин; `None` — запису в цьому напрямку немає.
    pub fn snap(&self, t: i64, forward: bool) -> Option<i64> {
        let t = t.clamp(self.day, self.day + timeline::DAY_MS - 1000);
        // Сьогодні список відрізків — знімок на момент пошуку, а запис триває (реєстратор
        // з безперервним записом; через Hik-Connect запис за подією, список — межа).
        if self.today && !self.relay && self.records.last().is_some_and(|last| t >= last.end) {
            return Some(t);
        }
        timeline::snap(t, &self.records, forward, BACK_MS)
    }

    /// Час старту за запитом `start` і списком відрізків; `None` — записів за добу немає.
    pub fn start_time(&self, start: Start) -> Option<i64> {
        let found = matches!(self.search, Search::Done(_));
        match start {
            Start::At(t) => self.snap(t, true).or(Some(t)),
            // Через Hik-Connect: останній запис до `t` — з `t`, якщо він ще триває, інакше
            // з його останньої хвилини (короткий запис за подією — з початку; з прогалини
            // ретранслятор не віддає нічого).
            Start::Recent(t) if self.relay && found => self
                .records
                .iter()
                .rev()
                .find(|s| s.start <= t)
                .map(|s| {
                    if t < s.end - 1_000 {
                        t
                    } else {
                        s.start.max(s.end - RELAY_RECENT_MS)
                    }
                })
                .or_else(|| self.records.first().map(|s| s.start)),
            Start::Recent(t) => self.snap(t, false).or(Some(t)),
            Start::Continue(t) => self
                .records
                .iter()
                .find(|s| s.end > t + 1_000)
                .map(|s| s.start.max(t)),
            Start::First if found => self.records.first().map(|s| s.start),
            // Без списку — з початку доби: реєстратор сам почне з першого запису.
            Start::First => Some(self.day),
        }
    }

    /// Текст стану відтворення по центру кадру; `None` — іде відео.
    pub fn status_text(&self) -> Option<String> {
        match &self.feed.state {
            State::Running if self.seek.is_none() => None,
            State::Running | State::Connecting { .. } | State::Opened | State::Queued => {
                Some(tr("Буферизація…", "Buffering…").into())
            }
            State::Retrying { error, .. } => {
                Some(trf!("Перепідключення: {error}", "Reconnecting: {error}"))
            }
            State::Failed(e) => Some(capitalize(e)),
            State::Ended => Some(tr("Кінець запису", "End of recording").into()),
            State::Paused => Some(
                tr(
                    "Вікно приховане: відтворення зупинено",
                    "Window hidden: playback stopped",
                )
                .into(),
            ),
            State::Idle if self.waiting.is_some() => {
                Some(tr("Пошук записів…", "Searching recordings…").into())
            }
            State::Idle => {
                Some(tr("Немає записів за цю добу", "No recordings for this day").into())
            }
        }
    }

    /// Рядок стану пошуку для панелі.
    pub fn search_text(&self) -> String {
        match &self.search {
            Search::Running => tr("пошук записів…", "searching recordings…").into(),
            Search::Done(f)
                if f.records.is_empty() && f.unavailable.is_empty() && f.pending.is_none() =>
            {
                tr("записів за добу немає", "no recordings for the day").into()
            }
            Search::Done(f) => {
                let mut parts = Vec::new();
                if !f.records.is_empty() {
                    let total: i64 = f.records.iter().map(Span::len).sum();
                    parts.push(trf!(
                        "записано {} год {:02} хв",
                        "recorded {} h {:02} min",
                        total / 3_600_000,
                        total / 60_000 % 60
                    ));
                }
                if !f.unavailable.is_empty() {
                    let missing: i64 = f.unavailable.iter().map(Span::len).sum();
                    parts.push(trf!(
                        "реєстратор не віддав список записів за {} (Device Error), записи можуть бути — клікніть по смузі", "the recorder did not return the recording list for {} (Device Error); there may be recordings — click the bar",
                        hours_text(missing)
                    ));
                }
                if let Some(p) = f.pending {
                    parts.push(trf!(
                        "після {} реєстратор ще не перелічив записів — якщо вони є, клікніть по смузі", "the recorder has not listed recordings after {} yet — if there are any, click the bar",
                        clock(p.start)
                    ));
                }
                let mut s = parts.join("; ");
                if let Some(note) = &f.incomplete {
                    s += &trf!(" (неповно: {note})", " (incomplete: {note})");
                }
                s
            }
            Search::Failed(e) => trf!("пошук не вдався: {e}", "search failed: {e}"),
            Search::Unavailable => tr(
                "список записів недоступний (без ISAPI)",
                "recording list unavailable (no ISAPI)",
            )
            .into(),
        }
    }
}

/// Рядок списку записів за добу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub span: Span,
    pub kind: RowKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// Відрізок запису зі списку реєстратора.
    Record,
    /// Реєстратор не віддав список (`deviceError`).
    Unavailable,
    /// Сьогодні після останнього запису реєстратор ще нічого не перелічив.
    Pending,
}

impl Row {
    /// Текст рядка: `07:22:42–07:23:10 · 28 с`; без списку — `07:00–10:00 · список недоступний`.
    pub fn text(&self) -> String {
        let (a, b) = (self.span.start, self.span.end);
        match self.kind {
            RowKind::Record => format!("{}–{} · {}", clock_s(a), clock_s(b), duration_text(b - a)),
            RowKind::Unavailable => trf!(
                "{}–{} · список недоступний",
                "{}–{} · list unavailable",
                clock(a),
                clock(b)
            ),
            RowKind::Pending => trf!(
                "{}–{} · ще не перелічено",
                "{}–{} · not listed yet",
                clock(a),
                clock(b)
            ),
        }
    }
}

/// Рядки списку записів: відрізки і проміжки без списку, за часом.
pub fn day_rows(f: &Found) -> Vec<Row> {
    let mut rows: Vec<Row> = f
        .records
        .iter()
        .map(|&span| Row {
            span,
            kind: RowKind::Record,
        })
        .chain(f.unavailable.iter().map(|&span| Row {
            span,
            kind: RowKind::Unavailable,
        }))
        .chain(f.pending.map(|span| Row {
            span,
            kind: RowKind::Pending,
        }))
        .collect();
    rows.sort_by_key(|r| (r.span.start, r.span.end));
    rows
}

/// Рядок, що відповідає позиції `p`: той, у якому `p`, інакше останній, що почався до `p`.
pub fn current_row(rows: &[Row], p: i64) -> Option<usize> {
    rows.iter()
        .position(|r| r.span.contains(p))
        .or_else(|| rows.iter().rposition(|r| r.span.start <= p))
}

/// Час доби `HH:MM:SS`.
fn clock_s(ms: i64) -> String {
    let t = RecTime::from_seconds(ms.div_euclid(1000));
    format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second)
}

/// Тривалість запису: «28 с», «2 хв 05 с», «1 год 02 хв».
fn duration_text(ms: i64) -> String {
    let s = ms / 1000;
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => trf!("{s} с", "{s} s"),
        (0, m, s) => trf!("{m} хв {s:02} с", "{m} min {s:02} s"),
        (h, m, _) => trf!("{h} год {m:02} хв", "{h} h {m:02} min"),
    }
}

/// Сьогодні реєстратор міг не перелічити записи після цього часу.
const PENDING_MIN_MS: i64 = 10 * 60_000;

/// Проміжок «сьогодні» без списку: від кінця останнього відомого запису (або початку доби)
/// до `now`, якщо він довший за 10 хв.
pub fn today_pending(known: &[Span], day: i64, now: i64) -> Option<Span> {
    let start = known.iter().map(|s| s.end).max().unwrap_or(day).max(day);
    (now - start >= PENDING_MIN_MS).then_some(Span { start, end: now })
}

/// Час доби `HH:MM` з мс від початку епохи (час реєстратора).
fn clock(ms: i64) -> String {
    let t = RecTime::from_seconds(ms.div_euclid(1000));
    format!("{:02}:{:02}", t.hour, t.minute)
}

/// Тривалість для рядка стану: «5 год», «1 год 30 хв», «45 хв».
fn hours_text(ms: i64) -> String {
    let (h, m) = (ms / 3_600_000, ms / 60_000 % 60);
    match (h, m) {
        (0, m) => trf!("{m} хв", "{m} min"),
        (h, 0) => trf!("{h} год", "{h} h"),
        (h, m) => trf!("{h} год {m} хв", "{h} h {m} min"),
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// Запасні моменти для старту «сьогодні» з `t`: 1, 5, 15 і 60 хв раніше, не раніше початку
/// доби `day`; порядок — від найближчого.
pub fn fallback_times(t: i64, day: i64) -> Vec<i64> {
    [60_000, 300_000, 900_000, 3_600_000]
        .iter()
        .map(|back| t - back)
        .filter(|&f| f >= day)
        .collect()
}

/// Пошук відрізків доби у фоновому потоці; результат — у `done`. `false` — потік не запустився.
pub fn spawn_search(
    cfg: Config,
    channel: u32,
    day: RecTime,
    done: impl FnOnce(SearchResult) + Send + 'static,
) -> bool {
    let spawned = std::thread::Builder::new()
        .name("hikview-search".into())
        .spawn(move || {
            let started = Instant::now();
            let result = hikview_core::panic::catch(|| {
                Client::new(cfg)
                    .and_then(|c| c.search(channel, day, day.next_day()))
                    .map(|found| Found {
                        segments: found.segments.len(),
                        records: timeline::merge(
                            found
                                .segments
                                .iter()
                                .map(|s| Span {
                                    start: s.start.seconds() * 1000,
                                    end: s.end.seconds() * 1000,
                                })
                                .collect(),
                            JOIN_MS,
                        ),
                        took: started.elapsed(),
                        incomplete: found.incomplete.map(|e| e.to_string()),
                        pending: None,
                        unavailable: found
                            .unavailable
                            .iter()
                            .map(|(a, b)| Span {
                                start: a.seconds() * 1000,
                                end: b.seconds() * 1000,
                            })
                            .collect(),
                        files: found
                            .segments
                            .iter()
                            .filter(|s| !s.playback_uri.is_empty())
                            .map(|s| RecFile {
                                start: s.start.seconds() * 1000,
                                end: s.end.seconds() * 1000,
                                uri: s.playback_uri.clone(),
                            })
                            .collect(),
                    })
                    .map_err(|e| e.to_string())
            })
            .unwrap_or_else(|p| Err(trf!("внутрішня помилка: {p}", "internal error: {p}")));
            done(result);
        });
    if let Err(e) = &spawned {
        tracing::info!("архів: потік пошуку не запустився: {e}");
    }
    spawned.is_ok()
}

/// Пошук записів доби через Hik-Connect (пристрій за NAT, Фаза 11.9.5) у фоновому потоці.
/// Сьогодні — до поточного часу: про майбутнє хмара не знає. `false` — потік не запустився.
pub fn spawn_relay_search(
    relay: std::sync::Arc<hikview_hikconnect::relay::Relay>,
    serial: String,
    channel: u32,
    day: RecTime,
    done: impl FnOnce(SearchResult) + Send + 'static,
) -> bool {
    let to = day.next_day().seconds().min(local_now().seconds());
    let spawned = std::thread::Builder::new()
        .name("hikview-search".into())
        .spawn(move || {
            let started = Instant::now();
            let result = hikview_core::panic::catch(|| {
                relay
                    .records(&serial, channel, day, RecTime::from_seconds(to))
                    .map(|found| Found {
                        segments: found.records.len(),
                        records: relay_spans(&found.records),
                        took: started.elapsed(),
                        incomplete: found.incomplete,
                        unavailable: Vec::new(),
                        pending: None,
                        files: Vec::new(),
                    })
                    .map_err(|e| e.to_string())
            })
            .unwrap_or_else(|p| Err(trf!("внутрішня помилка: {p}", "internal error: {p}")));
            done(result);
        });
    if let Err(e) = &spawned {
        tracing::info!("архів: потік пошуку не запустився: {e}");
    }
    spawned.is_ok()
}

/// Відтворення через ретранслятор з `t` (мс): з `t` до кінця запису, в якому `t`, або з
/// початку наступного запису до його кінця. Без запису попереду (сьогодні запис міг
/// з'явитися після пошуку, чи списку немає) — з `t` до кінця доби `day_end`.
pub fn relay_range(records: &[Span], t: i64, day_end: i64) -> (i64, i64) {
    if let Some(s) = records.iter().find(|s| s.start <= t && t < s.end - 1_000) {
        return (t, s.end);
    }
    match records.iter().find(|s| s.start > t) {
        Some(s) => (s.start, s.end),
        None => (t, day_end),
    }
}

/// Початок першого запису, що починається пізніше позиції `p` (мс) більше ніж на секунду.
pub fn next_record(records: &[Span], p: i64) -> Option<i64> {
    records.iter().map(|s| s.start).find(|&t| t > p + 1_000)
}

/// Записи Hik-Connect як проміжки шкали (мс).
fn relay_spans(records: &[hikview_hikconnect::records::Record]) -> Vec<Span> {
    timeline::merge(
        records
            .iter()
            .map(|r| Span {
                start: r.begin.seconds() * 1000,
                end: r.end.seconds() * 1000,
            })
            .collect(),
        JOIN_MS,
    )
}

/// Сусід `current` у черзі `order` на `d` кроків, по колу; `current` поза чергою чи
/// черга з однієї камери — `None`.
pub fn neighbour(order: &[usize], current: usize, d: i64) -> Option<usize> {
    let n = order.len() as i64;
    let at = order.iter().position(|&t| t == current)? as i64;
    let next = order[(at + d).rem_euclid(n) as usize];
    (next != current).then_some(next)
}

/// Місцевий час комп'ютера як час реєстратора (реєстратор позначає місцевий час як `Z`;
/// розбіжності годинників на DS-7108NI-Q1 не помічено, docs/hikvision-notes.md).
pub fn local_now() -> RecTime {
    let utc = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    RecTime::from_seconds(utc + utc_offset(utc))
}

#[cfg(unix)]
pub fn utc_offset(utc: i64) -> i64 {
    let t = utc as libc::time_t;
    // SAFETY: `localtime_r` пише лише в переданий `tm` і не зберігає вказівників.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        0
    } else {
        tm.tm_gmtoff as i64
    }
}

#[cfg(not(unix))]
pub fn utc_offset(_utc: i64) -> i64 {
    0
}

#[cfg(test)]
mod relay_tests {
    use super::*;

    #[test]
    fn next_record_skips_current_and_gaps() {
        let r = [
            Span {
                start: 1_000,
                end: 5_000,
            },
            Span {
                start: 20_000,
                end: 30_000,
            },
        ];
        assert_eq!(next_record(&r, -2_000), Some(1_000));
        // Початок у межах секунди від позиції — той самий запис.
        assert_eq!(next_record(&r, 0), Some(20_000));
        assert_eq!(next_record(&r, 4_800), Some(20_000));
        assert_eq!(next_record(&r, 19_500), None);
        assert_eq!(next_record(&r, 31_000), None);
    }

    #[test]
    fn relay_recent_start_is_last_minute_of_long_record() {
        let feed = Feed::new(
            "x".into(),
            std::sync::Arc::new(hikview_stream::FrameSlot::new()),
            State::Idle,
        );
        let mut a = ArchiveView::new(0, 1, 0, feed);
        a.relay = true;
        a.today = true;
        a.records = vec![
            Span {
                start: 1_000,
                end: 31_000,
            },
            Span {
                start: 100_000,
                end: 4_000_000,
            },
        ];
        a.search = Search::Done(Found {
            records: a.records.clone(),
            segments: 2,
            took: Duration::ZERO,
            incomplete: None,
            unavailable: Vec::new(),
            pending: None,
            files: Vec::new(),
        });
        // Продовження: запис подовжився — з `t`; з'явився наступний — з його початку.
        assert_eq!(a.start_time(Start::Continue(2_000_000)), Some(2_000_000));
        assert_eq!(a.start_time(Start::Continue(50_000)), Some(100_000));
        assert_eq!(a.start_time(Start::Continue(3_999_500)), None);
        // Довгий запис закінчився раніше `t` — остання хвилина, а не початок.
        assert_eq!(a.start_time(Start::Recent(5_000_000)), Some(3_940_000));
        // Запис ще триває — з `t`.
        assert_eq!(a.start_time(Start::Recent(2_000_000)), Some(2_000_000));
        // Короткий запис — з початку.
        assert_eq!(a.start_time(Start::Recent(50_000)), Some(1_000));
    }

    #[test]
    fn relay_range_is_one_record() {
        let r = [
            Span {
                start: 1_000,
                end: 5_000,
            },
            Span {
                start: 20_000,
                end: 30_000,
            },
        ];
        assert_eq!(relay_range(&r, 2_000, 99_000), (2_000, 5_000));
        // Кінець запису і прогалина — наступний запис цілком.
        assert_eq!(relay_range(&r, 4_500, 99_000), (20_000, 30_000));
        assert_eq!(relay_range(&r, 10_000, 99_000), (20_000, 30_000));
        assert_eq!(relay_range(&r, 0, 99_000), (1_000, 5_000));
        assert_eq!(relay_range(&r, 31_000, 99_000), (31_000, 99_000));
        assert_eq!(relay_range(&[], 7_000, 99_000), (7_000, 99_000));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hikview_stream::FrameSlot;

    use super::*;

    fn view() -> ArchiveView {
        let feed = Feed::new("x".into(), Arc::new(FrameSlot::new()), State::Idle);
        let day = RecTime::parse("2026-12-15").unwrap().seconds() * 1000;
        let mut v = ArchiveView::new(0, 1, day, feed);
        v.records = vec![
            Span {
                start: day + 3_600_000,
                end: day + 7_200_000,
            },
            Span {
                start: day + 36_000_000,
                end: day + 37_000_000,
            },
        ];
        v
    }

    #[test]
    fn snap_stays_inside_the_day() {
        let v = view();
        assert_eq!(v.snap(v.day - 5_000, true), Some(v.day + 3_600_000));
        assert_eq!(v.snap(v.day + 8_000_000, true), Some(v.day + 36_000_000));
        assert_eq!(
            v.snap(v.day + 8_000_000, false),
            Some(v.day + 7_200_000 - BACK_MS)
        );
        assert_eq!(v.snap(v.day + 40_000_000, true), None);
    }

    #[test]
    fn start_time_avoids_gaps() {
        let mut v = view();
        // Пошук ще не завершився або не вдався: явний час як є, перший запис — початок доби.
        assert_eq!(v.start_time(Start::First), Some(v.day));
        v.search = Search::Done(Found {
            records: v.records.clone(),
            segments: 2,
            took: Duration::ZERO,
            incomplete: None,
            unavailable: Vec::new(),
            pending: None,
            files: Vec::new(),
        });
        assert_eq!(v.start_time(Start::First), Some(v.day + 3_600_000));
        assert_eq!(
            v.start_time(Start::At(v.day + 8_000_000)),
            Some(v.day + 36_000_000)
        );
        assert_eq!(
            v.start_time(Start::Recent(v.day + 8_000_000)),
            Some(v.day + 7_200_000 - BACK_MS)
        );
        // Після останнього запису: вчора — як є (реєстратор відповість «запису немає»),
        // сьогодні — як є, бо запис міг тривати після пошуку.
        assert_eq!(
            v.start_time(Start::At(v.day + 40_000_000)),
            Some(v.day + 40_000_000)
        );
        assert_eq!(
            v.snap(v.day + 40_000_000, false),
            Some(v.day + 37_000_000 - BACK_MS)
        );
        v.today = true;
        assert_eq!(v.snap(v.day + 40_000_000, false), Some(v.day + 40_000_000));
        assert_eq!(v.snap(v.day + 40_000_000, true), Some(v.day + 40_000_000));
        v.search = Search::Done(Found {
            records: Vec::new(),
            segments: 0,
            took: Duration::ZERO,
            incomplete: None,
            unavailable: Vec::new(),
            pending: None,
            files: Vec::new(),
        });
        v.records.clear();
        assert_eq!(v.start_time(Start::First), None);
    }

    #[test]
    fn fallback_steps_back_inside_the_day() {
        let day = 1_000_000_000;
        assert_eq!(
            fallback_times(day + 7_200_000, day),
            vec![
                day + 7_140_000,
                day + 6_900_000,
                day + 6_300_000,
                day + 3_600_000
            ]
        );
        assert_eq!(
            fallback_times(day + 400_000, day),
            vec![day + 340_000, day + 100_000]
        );
        assert!(fallback_times(day + 10_000, day).is_empty());
    }

    #[test]
    fn status_and_search_texts() {
        let mut v = view();
        v.waiting = Some(Start::First);
        assert_eq!(v.status_text().as_deref(), Some("Пошук записів…"));
        v.feed.state = State::Failed("запису з цього часу немає".into());
        assert_eq!(
            v.status_text().as_deref(),
            Some("Запису з цього часу немає")
        );
        v.feed.state = State::Running;
        assert_eq!(v.status_text(), None);
        v.seek = Some((v.day, Instant::now()));
        assert_eq!(v.status_text().as_deref(), Some("Буферизація…"));
        assert_eq!(v.position(), Some(v.day));
        v.search = Search::Done(Found {
            records: v.records.clone(),
            segments: 3,
            took: Duration::ZERO,
            incomplete: None,
            unavailable: Vec::new(),
            pending: None,
            files: Vec::new(),
        });
        assert_eq!(v.search_text(), "записано 1 год 16 хв");
    }

    #[test]
    fn unavailable_hours_are_reported_and_playable() {
        let mut v = view();
        let h = 3_600_000;
        let gap = Span {
            start: v.day + 7 * h,
            end: v.day + 10 * h,
        };
        v.records = vec![gap];
        v.unavailable = vec![gap];
        v.search = Search::Done(Found {
            records: Vec::new(),
            segments: 0,
            took: Duration::ZERO,
            incomplete: None,
            unavailable: vec![gap],
            pending: None,
            files: Vec::new(),
        });
        assert_eq!(
            v.search_text(),
            "реєстратор не віддав список записів за 3 год (Device Error), записи можуть бути — клікніть по смузі"
        );
        // Клік у період без списку — з того самого часу; доба — з його початку.
        assert_eq!(v.start_time(Start::At(gap.start + h)), Some(gap.start + h));
        assert_eq!(v.start_time(Start::First), Some(gap.start));
        assert_eq!(hours_text(90 * 60_000), "1 год 30 хв");
        assert_eq!(hours_text(45 * 60_000), "45 хв");
    }

    #[test]
    fn day_rows_and_current_row() {
        let day = RecTime::parse("2026-12-17").unwrap().seconds() * 1000;
        let at = |h: i64, m: i64, s: i64| day + (h * 3600 + m * 60 + s) * 1000;
        let found = Found {
            records: vec![
                Span {
                    start: at(7, 22, 42),
                    end: at(7, 23, 10),
                },
                Span {
                    start: at(10, 16, 52),
                    end: at(10, 19, 4),
                },
            ],
            segments: 2,
            took: Duration::ZERO,
            incomplete: None,
            unavailable: vec![Span {
                start: at(8, 0, 0),
                end: at(10, 0, 0),
            }],
            pending: Some(Span {
                start: at(10, 19, 4),
                end: at(14, 0, 0),
            }),
            files: Vec::new(),
        };
        let rows = day_rows(&found);
        let texts: Vec<String> = rows.iter().map(Row::text).collect();
        assert_eq!(
            texts,
            [
                "07:22:42–07:23:10 · 28 с",
                "08:00–10:00 · список недоступний",
                "10:16:52–10:19:04 · 2 хв 12 с",
                "10:19–14:00 · ще не перелічено",
            ]
        );
        assert_eq!(current_row(&rows, at(7, 23, 0)), Some(0));
        // У прогалині — останній рядок, що почався раніше.
        assert_eq!(current_row(&rows, at(7, 40, 0)), Some(0));
        assert_eq!(current_row(&rows, at(9, 0, 0)), Some(1));
        assert_eq!(current_row(&rows, at(6, 0, 0)), None);
        assert_eq!(duration_text(3_720_000), "1 год 02 хв");
    }

    #[test]
    fn today_pending_after_last_known_record() {
        let day = RecTime::parse("2026-12-18").unwrap().seconds() * 1000;
        let h = 3_600_000;
        let rec = [Span {
            start: day + 7 * h,
            end: day + 8 * h,
        }];
        assert_eq!(
            today_pending(&rec, day, day + 14 * h),
            Some(Span {
                start: day + 8 * h,
                end: day + 14 * h
            })
        );
        assert_eq!(today_pending(&[], day, day + h).map(|s| s.start), Some(day));
        // Свіжий запис — список повний.
        assert_eq!(today_pending(&rec, day, day + 8 * h + 60_000), None);
        assert_eq!(clock(day + 8 * h + 5 * 60_000), "08:05");
    }

    #[test]
    fn neighbour_wraps_around() {
        let order = [4, 0, 2];
        assert_eq!(neighbour(&order, 0, 1), Some(2));
        assert_eq!(neighbour(&order, 2, 1), Some(4));
        assert_eq!(neighbour(&order, 4, -1), Some(2));
        assert_eq!(neighbour(&order, 7, 1), None);
        assert_eq!(neighbour(&[3], 3, 1), None);
    }

    #[test]
    fn local_time_is_plausible() {
        let now = local_now();
        assert!(now.seconds() > RecTime::parse("2024-01-01").unwrap().seconds());
    }
}
