//! Архів однієї камери (Фаза 7.2): стан перегляду, пошук відрізків у фоновому потоці,
//! місцевий час. Воркер відтворення — той самий [`Feed`], що й у плиток.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hikview_core::time::RecTime;
use hikview_isapi::{Client, Config};
use hikview_stream::Speed;

use crate::tile::{Feed, State};
use crate::timeline::{self, Span, Zoom};

/// Розриви між відрізками до цієї тривалості на шкалі не показуються (реєстратор їх
/// перескакує сам).
const JOIN_MS: i64 = 2_000;
/// Перемотка назад у прогалину — до стількох останніх мс попереднього запису.
pub const BACK_MS: i64 = 10_000;
/// Сьогодні архів відкривається на стільки раніше поточного часу: останні ~45 с
/// реєстратор віддає із запізненням (Фаза 7.1).
pub const TODAY_LAG_S: i64 = 120;

/// Результат фонового пошуку відрізків.
pub type SearchResult = Result<Found, String>;

#[derive(Debug, Clone)]
pub struct Found {
    pub records: Vec<Span>,
    pub segments: usize,
    pub took: Duration,
    /// Список неповний (помилка на пізнішій сторінці, забагато відрізків).
    pub incomplete: Option<String>,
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
    pub records: Vec<Span>,
    pub search: Search,
    pub search_generation: u64,
    pub zoom: Zoom,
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
}

impl ArchiveView {
    pub fn new(tile: usize, channel: u32, day: i64, feed: Feed) -> Self {
        Self {
            tile,
            channel,
            day,
            feed,
            records: Vec::new(),
            search: Search::Running,
            search_generation: 0,
            zoom: Zoom::Day,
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

    /// Поточна позиція: ціль перемотки до першого кадру, інакше час останнього кадру.
    pub fn position(&self) -> Option<i64> {
        if let Some((t, _)) = self.seek {
            return Some(t);
        }
        self.feed.source().and_then(|s| s.stats().position())
    }

    pub fn day_time(&self) -> RecTime {
        RecTime::from_seconds(self.day.div_euclid(1000))
    }

    /// Куди перейти з урахуванням прогалин; `None` — запису в цьому напрямку немає.
    pub fn snap(&self, t: i64, forward: bool) -> Option<i64> {
        let t = t.clamp(self.day, self.day + timeline::DAY_MS - 1000);
        // Сьогодні список відрізків — знімок на момент пошуку, а запис триває.
        if self.today && self.records.last().is_some_and(|last| t >= last.end) {
            return Some(t);
        }
        timeline::snap(t, &self.records, forward, BACK_MS)
    }

    /// Час старту за запитом `start` і списком відрізків; `None` — записів за добу немає.
    pub fn start_time(&self, start: Start) -> Option<i64> {
        let found = matches!(self.search, Search::Done(_));
        match start {
            Start::At(t) => self.snap(t, true).or(Some(t)),
            Start::Recent(t) => self.snap(t, false).or(Some(t)),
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
                Some("Буферизація…".into())
            }
            State::Retrying { error, .. } => Some(format!("Перепідключення: {error}")),
            State::Failed(e) => Some(capitalize(e)),
            State::Ended => Some("Кінець запису".into()),
            State::Paused => Some("Вікно приховане: відтворення зупинено".into()),
            State::Idle if self.waiting.is_some() => Some("Пошук записів…".into()),
            State::Idle => Some("Немає записів за цю добу".into()),
        }
    }

    /// Рядок стану пошуку для панелі.
    pub fn search_text(&self) -> String {
        match &self.search {
            Search::Running => "пошук записів…".into(),
            Search::Done(f) if f.records.is_empty() => "записів за добу немає".into(),
            Search::Done(f) => {
                let total: i64 = f.records.iter().map(Span::len).sum();
                let mut s = format!(
                    "записано {} год {:02} хв",
                    total / 3_600_000,
                    total / 60_000 % 60
                );
                if let Some(note) = &f.incomplete {
                    s += &format!(" (неповно: {note})");
                }
                s
            }
            Search::Failed(e) => format!("пошук не вдався: {e}"),
            Search::Unavailable => "список записів недоступний (без ISAPI)".into(),
        }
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
            let result = Client::new(cfg)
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
                })
                .map_err(|e| e.to_string());
            done(result);
        });
    if let Err(e) = &spawned {
        eprintln!("архів: потік пошуку не запустився: {e}");
    }
    spawned.is_ok()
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
fn utc_offset(utc: i64) -> i64 {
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
fn utc_offset(_utc: i64) -> i64 {
    0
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
        });
        assert_eq!(v.search_text(), "записано 1 год 16 хв");
    }

    #[test]
    fn local_time_is_plausible() {
        let now = local_now();
        assert!(now.seconds() > RecTime::parse("2024-01-01").unwrap().seconds());
    }
}
