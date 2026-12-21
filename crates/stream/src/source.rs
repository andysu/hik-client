//! Воркер потоку: окремий потік «відкрити → декодувати → [`FrameSlot`]» з перепідключенням.
//!
//! Після мережевої помилки, таймауту чи закритого з'єднання живе джерело перепідключається
//! з паузою [`Backoff`]. Помилки, які повтор не виправить (логін, права, канал, формат),
//! зупиняють воркер подією [`SourceEvent::Failed`]: часті спроби з невірним паролем
//! можуть заблокувати користувача на реєстраторі. Виняток: якщо потік уже давав кадри,
//! «немає каналу» і «немає відеопотоку» повторюються, бо реєстратор після перезавантаження
//! може так відповідати, поки камера не піднялася; логін і права — ніколи.
//!
//! Архів ([`SourceConfig::archive`], Фаза 7): позиція — час запису кадру ([`Frame::time_ms`]),
//! керування — [`Source::send`] ([`Control`]). Після мережевої помилки архів відкривається
//! знову з поточної позиції. Реєстратор після кінця запису чи `endtime` просто перестає
//! надсилати дані, тож кінець запису — два сеанси поспіль, що замовкли, не просунувшись
//! ([`Silence`]); один такий сеанс може бути обривом або пробудженням диска.

use hikview_core::lang::tr;
use hikview_core::trf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ffmpeg::media::Type;
use ffmpeg_next as ffmpeg;

use hikview_core::time::RecTime;

use crate::backoff::Backoff;
use crate::convert::Converter;
use crate::error::{Stage, StreamError};
use crate::frame::Frame;
use crate::hw;
use crate::nal::{AuAssembler, NalCodec, NalInput, NalRange};
use crate::slot::FrameSlot;
use crate::step::{self, Step};

/// Налаштування джерела.
#[derive(Debug, Clone)]
pub struct SourceConfig {
    /// Файл або RTSP URL (уже з паролем; у події потрапляє лише маскований вигляд).
    pub url: String,
    /// Апаратне декодування: `auto` або назва пристрою FFmpeg; `None` — програмне.
    pub hwaccel: Option<String>,
    /// Потоків програмного декодера.
    pub threads: usize,
    /// Таймаут підключення і читання.
    pub timeout: Duration,
    /// Транспорт RTSP: `tcp` або `udp`.
    pub transport: String,
    /// Віддавати кадри в темпі запису (для файлів; live-джерело задає темп само).
    pub realtime: bool,
    /// Після кінця файлу почати спочатку.
    pub repeat: bool,
    /// Живе джерело: кінець потоку означає обрив, а не кінець запису.
    /// За замовчуванням — для RTSP.
    pub live: bool,
    /// Перепідключатися після помилок, які має сенс повторити (за замовчуванням — для живих).
    pub reconnect: bool,
    /// Пауза перед першою повторною спробою і верхня межа паузи.
    pub backoff_base: Duration,
    pub backoff_max: Duration,
    /// Перепідключитися, якщо декодер не видає кадрів довше цього часу (дані йдуть,
    /// а кадрів немає; мовчання мережі ловить `timeout`). До першого ключового кадру
    /// межа втричі більша: потік може початися посеред довгої групи кадрів (GOP).
    /// Має бути більшим за `timeout`, інакше потік, що відновився після мовчання
    /// мережі, буде розірвано як «немає кадрів».
    pub watchdog: Duration,
    /// Архів: у `url` підставляються `{start}` і `{end}` (формат `YYYYMMDDTHHMMSSZ`)
    /// для кожного відкриття; файл перемотується за часом від `start`.
    pub archive: Option<Archive>,
    /// Архів: з якого часу почати (у межах періоду); без нього — з `Archive::start`.
    pub archive_from: Option<RecTime>,
    /// Елементарний потік H.265 замість `url` (ретранслятор Hik-Connect, Фаза 11.9.3).
    /// Лише живе джерело: архів через ретранслятор — Фаза 11.9.5.
    pub nal: Option<NalInput>,
}

/// Період архіву в часі реєстратора.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Archive {
    /// Час початку файлу або запиту; з нього починається відтворення.
    pub start: RecTime,
    /// Кінець періоду: кадри після нього не показуються, воркер завершується `Ended`.
    pub end: RecTime,
}

/// Команда архіву.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// Перейти до часу запису.
    Seek(RecTime),
    /// Пауза (RTSP PAUSE; для файлу — зупинка читання).
    Pause,
    /// Продовжити після паузи.
    Resume,
    /// Швидкість відтворення.
    Speed(Speed),
    /// Крок на паузі: кадр чи ключовий кадр вперед або назад (див. [`crate::step`]).
    /// Під час відтворення застосунок спершу надсилає [`Control::Pause`].
    Step(Step),
}

/// Швидкість відтворення архіву. Швидше за x1 реєстратор не віддає (Фаза 7.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Speed {
    Half,
    #[default]
    Normal,
}

impl Speed {
    /// У скільки разів сповільнено час показу.
    fn stretch(self) -> f64 {
        match self {
            Self::Half => 2.0,
            Self::Normal => 1.0,
        }
    }
}

impl SourceConfig {
    pub fn new(url: impl Into<String>) -> Self {
        let url = url.into();
        let live = is_rtsp(&url);
        Self {
            url,
            hwaccel: None,
            threads: 1,
            timeout: Duration::from_secs(5),
            transport: "tcp".into(),
            realtime: !live,
            repeat: false,
            live,
            reconnect: live,
            backoff_base: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            watchdog: Duration::from_secs(10),
            archive: None,
            archive_from: None,
            nal: None,
        }
    }

    /// Живе джерело з елементарного потоку H.265: перепідключення, апаратне декодування,
    /// слот кадру і події — як у RTSP. `url` — лише опис для журналу.
    pub fn nal(input: NalInput) -> Self {
        let mut cfg = Self::new(input.0.describe());
        cfg.live = true;
        cfg.reconnect = true;
        cfg.realtime = false;
        cfg.nal = Some(input);
        cfg
    }

    /// Архів: `url` — RTSP-адреса з `{start}` і `{end}` або файл. Живим джерелом не є:
    /// кінець потоку — кінець запису; RTSP-архів після обриву відкривається з позиції.
    pub fn archive(url: impl Into<String>, archive: Archive) -> Self {
        let mut cfg = Self::new(url);
        cfg.live = false;
        cfg.archive = Some(archive);
        cfg
    }
}

/// Опис відкритого потоку.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInfo {
    pub width: u32,
    pub height: u32,
    pub codec: String,
    /// Пристрій апаратного декодування, підключений до декодера. Чи кадри справді
    /// апаратні, видно з [`SourceStats::hw_frames`]: декодер може перейти на програмне
    /// декодування, якщо пристрій не підтримує цей потік.
    pub hw_device: Option<String>,
}

/// Подія воркера. Викликається з потоку воркера.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceEvent {
    /// Початок спроби підключення; `attempt` — з одиниці, скидається після першого кадру.
    Connecting { attempt: u32 },
    /// Джерело відкрито, декодер готовий.
    Opened(StreamInfo),
    /// Перший кадр після підключення: потік працює.
    Running,
    /// Помилка; наступна спроба через `delay`.
    Retrying {
        error: StreamError,
        attempt: u32,
        delay: Duration,
    },
    /// Помилка без повторів: воркер зупинився.
    Failed(StreamError),
    /// Кінець файлу (без `repeat`): воркер зупинився.
    Ended,
}

/// Лічильники джерела.
#[derive(Debug)]
pub struct SourceStats {
    /// Кадрів передано в слот.
    pub frames: AtomicU64,
    /// Кадрів з апаратного декодера і з програмного.
    pub hw_frames: AtomicU64,
    pub sw_frames: AtomicU64,
    pub decode_errors: AtomicU64,
    /// Байтів відеопакетів прочитано (для бітрейту).
    pub bytes: AtomicU64,
    /// Повторних спроб підключення (вдалих і невдалих).
    pub reconnects: AtomicU64,
    /// Архів: час запису останнього показаного кадру, мс ([`Frame::time_ms`]);
    /// `i64::MIN` — ще немає.
    pub position_ms: AtomicI64,
    /// Архів на паузі.
    pub paused: AtomicBool,
    /// Кроків на паузі оброблено без перевідкриття (кадр показано або його немає); крок
    /// з перевідкриттям завершується першим кадром нового сеансу (`frames`).
    pub steps: AtomicU64,
}

impl Default for SourceStats {
    fn default() -> Self {
        Self {
            frames: AtomicU64::new(0),
            hw_frames: AtomicU64::new(0),
            sw_frames: AtomicU64::new(0),
            decode_errors: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            reconnects: AtomicU64::new(0),
            position_ms: AtomicI64::new(i64::MIN),
            paused: AtomicBool::new(false),
            steps: AtomicU64::new(0),
        }
    }
}

impl SourceStats {
    /// Позиція архіву, якщо вже був кадр.
    pub fn position(&self) -> Option<i64> {
        let p = self.position_ms.load(Ordering::Relaxed);
        (p != i64::MIN).then_some(p)
    }
}

/// Запущене джерело. Зупиняється в [`Source::stop`] або при знищенні.
pub struct Source {
    stop: Arc<AtomicBool>,
    stats: Arc<SourceStats>,
    control: mpsc::Sender<Control>,
    thread: Option<JoinHandle<()>>,
}

impl Source {
    /// Запустити потік джерела. Кадри потрапляють у `slot`, події — в `events`
    /// (викликається з потоку джерела).
    pub fn spawn(
        config: SourceConfig,
        slot: Arc<FrameSlot<Frame>>,
        events: impl Fn(SourceEvent) + Send + 'static,
    ) -> std::io::Result<Self> {
        crate::init();
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(SourceStats::default());
        let (control, commands) = mpsc::channel();
        let thread = {
            let (stop, stats) = (Arc::clone(&stop), Arc::clone(&stats));
            thread::Builder::new()
                .name("hikview-source".into())
                .spawn(move || {
                    let mut ctx = Run {
                        config: &config,
                        slot: &slot,
                        stop,
                        stats: &stats,
                        commands,
                    };
                    ctx.run(&events);
                })?
        };
        Ok(Self {
            stop,
            stats,
            control,
            thread: Some(thread),
        })
    }

    /// Команда архіву; для живого джерела ігнорується.
    pub fn send(&self, command: Control) {
        let _ = self.control.send(command);
    }

    pub fn stats(&self) -> &SourceStats {
        &self.stats
    }

    /// Чи потік джерела ще працює.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Попросити потік зупинитися, не чекаючи його завершення (щоб зупинити кілька
    /// джерел паралельно, а потім дочекатися кожного в [`Source::stop`]).
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Чи потік джерела вже завершився (після [`Source::request_stop`] або сам).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Зупинити і дочекатися завершення потоку. Блокуюче читання FFmpeg перериває
    /// колбек переривання, паузу між спробами — перевірка прапорця щонайменше раз на 50 мс.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Мережеве RTSP-джерело, без урахування регістру схеми.
pub fn is_rtsp(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("rtsp://") || lower.starts_with("rtsps://")
}

/// Крайній термін для блокуючих операцій FFmpeg.
struct Deadline {
    base: Instant,
    /// Мілісекунди від `base`; `u64::MAX` — без терміну.
    at_ms: AtomicU64,
}

impl Deadline {
    fn arm(&self, timeout: Duration) {
        let at = (self.base.elapsed() + timeout).as_millis();
        self.at_ms
            .store(u64::try_from(at).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    fn expired(&self) -> bool {
        let at = self.at_ms.load(Ordering::Relaxed);
        at != u64::MAX && self.base.elapsed().as_millis() >= u128::from(at)
    }
}

struct Run<'a> {
    config: &'a SourceConfig,
    slot: &'a FrameSlot<Frame>,
    stop: Arc<AtomicBool>,
    stats: &'a SourceStats,
    commands: mpsc::Receiver<Control>,
}

/// Як закінчився сеанс без помилки.
enum End {
    Stopped,
    Ended,
    /// Архів: відкрити знову з часу (мс), без паузи і без події `Retrying`.
    Reopen(i64),
}

/// Стан архіву між сеансами.
struct ArchiveState {
    archive: Archive,
    /// З якого часу (мс) відкривати наступний сеанс.
    start_ms: i64,
    speed: Speed,
    /// Поточний сеанс відкрився (до першого кадру).
    opened: bool,
    /// Кадрів показано в поточному сеансі.
    delivered: u64,
    /// Пауза (`true`) чи продовження, надіслані між сеансами: застосовуються в
    /// наступному сеансі, інакше застосунок показував би паузу під час відтворення.
    deferred_pause: Option<bool>,
    /// Стати на паузу після першого показаного кадру сеансу (крок назад перемоткою).
    pause_after_frame: bool,
}

/// Темп показу: кадр показується тоді, коли настає його час від першого кадру, з
/// урахуванням швидкості. Стрибок PTS назад чи вперед більше ніж на секунду (прогалина
/// запису, скидання відліку після PLAY) починає відлік заново.
///
/// Стрибки враховуються лише в архіві (`resync`): у звичайному файлі пауза між кадрами
/// витримується як є.
#[derive(Default)]
struct Pacer {
    resync: bool,
    start: Option<(Duration, Instant)>,
    last: Option<Duration>,
}

impl Pacer {
    fn new(resync: bool) -> Self {
        Self {
            resync,
            ..Self::default()
        }
    }

    fn due(&mut self, pts: Duration, stretch: f64, now: Instant) -> Instant {
        if self.resync
            && let Some(last) = self.last
            && (pts < last || pts - last > Duration::from_secs(1))
        {
            self.start = None;
        }
        self.last = Some(pts);
        let (pts0, t0) = *self.start.get_or_insert((pts, now));
        t0 + pts.saturating_sub(pts0).mul_f64(stretch)
    }
}

/// Час запису кадру з PTS.
///
/// Файл: `початок + PTS` (точно). RTSP: реєстратор не передає абсолютного часу (Фаза 7.0),
/// тож перший кадр сеансу прив'язується до часу запиту, далі — `+ ΔPTS` (PTS іде за часом
/// запису, зокрема через прогалини). Стрибок PTS назад (FFmpeg скидає відлік після
/// RTSP PLAY) прив'язує відлік до часу останнього кадру.
struct Clock {
    /// Файл: час нуля PTS, мс.
    exact: Option<i64>,
    /// RTSP: час першого кадру сеансу, мс.
    base: i64,
    anchor: Option<(Duration, i64)>,
    last: Option<(Duration, i64)>,
}

impl Clock {
    fn file(zero_ms: i64) -> Self {
        Self {
            exact: Some(zero_ms),
            base: zero_ms,
            anchor: None,
            last: None,
        }
    }

    fn stream(start_ms: i64) -> Self {
        Self {
            exact: None,
            base: start_ms,
            anchor: None,
            last: None,
        }
    }

    fn time(&mut self, pts: Option<Duration>) -> Option<i64> {
        let pts = pts?;
        if let Some(zero) = self.exact {
            let t = zero + pts.as_millis() as i64;
            self.last = Some((pts, t));
            return Some(t);
        }
        match (self.anchor, self.last) {
            (Some(_), Some((prev, at))) if pts < prev => self.anchor = Some((pts, at)),
            (None, _) => self.anchor = Some((pts, self.base)),
            _ => {}
        }
        let (p0, t0) = self.anchor?;
        let t = t0 + (pts - p0).as_millis() as i64;
        self.last = Some((pts, t));
        Some(t)
    }
}

/// Визначення кінця запису за сеансами, що замовкли (таймаут читання).
///
/// Реєстратор після кінця запису мовчить, як і при обриві мережі чи пробудженні диска.
/// Кінець — коли два сеанси поспіль замовкли, не просунувшись далі ніж на [`PROGRESS`]
/// від часу, з якого їх відкрито: повтор з позиції починається з ключового кадру до
/// одного GOP раніше (до 4 с на DS-7108NI-Q1), і ці кадри прогресом не вважаються.
#[derive(Debug, Default)]
struct Silence {
    stalls: u32,
}

/// Скільки має просунутися сеанс, щоб його тишу вважати обривом, а не кінцем запису, мс.
const PROGRESS: i64 = 5_000;

impl Silence {
    /// Сеанс, відкритий з `from` (мс), замовк; `reached` — час його останнього кадру.
    /// `true` — кінець запису.
    fn silent(&mut self, from: i64, reached: Option<i64>) -> bool {
        if reached.is_some_and(|r| r > from + PROGRESS) {
            self.stalls = 0;
            return false;
        }
        self.stalls += 1;
        self.stalls >= 2
    }

    fn reset(&mut self) {
        self.stalls = 0;
    }
}

/// З кількох `Seek` у черзі лишити останній (перетягування шкали дає серію перемоток);
/// порядок інших команд зберігається.
fn collapse_seeks(mut commands: Vec<Control>) -> Vec<Control> {
    if let Some(last) = commands.iter().rposition(|c| matches!(c, Control::Seek(_))) {
        let mut i = 0;
        commands.retain(|c| {
            let keep = !matches!(c, Control::Seek(_)) || i == last;
            i += 1;
            keep
        });
    }
    commands
}

/// Чим закінчилася пауза перед повтором сеансу архіву.
enum Wait {
    Stopped,
    Elapsed,
    /// Перемотка: повторити одразу з нового часу.
    Seek,
}

/// Що робити з кадром після декодування.
enum Delivery {
    /// Показано.
    Shown,
    /// Не показано (до цільового часу перемотки, помилка перетворення, зупинка).
    Skipped,
    /// Архів дійшов до кінця періоду.
    PastEnd,
}

impl Run<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Цикл перепідключення.
    fn run(&mut self, events: &impl Fn(SourceEvent)) {
        let cfg = self.config;
        let mut backoff = Backoff::new(cfg.backoff_base, cfg.backoff_max);
        let mut first = true;
        // Чи потік уже давав кадри: тоді 404 і «немає відеопотоку» — ймовірно, тимчасовий
        // стан реєстратора після перезавантаження, і їх варто повторювати.
        let mut was_running = false;
        let mut archive = cfg.archive.map(|a| ArchiveState {
            archive: a,
            start_ms: cfg.archive_from.map_or(a.start.seconds() * 1000, |t| {
                clamp_ms(t.seconds() * 1000, &a)
            }),
            speed: Speed::Normal,
            opened: false,
            delivered: 0,
            deferred_pause: None,
            pause_after_frame: false,
        });
        let mut silence = Silence::default();
        // Чи йшло відтворення після останньої перемотки: тоді тиша — кінець запису,
        // інакше — запису з цього часу немає.
        let mut played = false;
        loop {
            if self.stopped() {
                return;
            }
            if !first {
                self.stats.reconnects.fetch_add(1, Ordering::Relaxed);
            }
            first = false;
            events(SourceEvent::Connecting {
                attempt: backoff.attempt() + 1,
            });
            let from = archive.as_ref().map(|a| a.start_ms);
            if let Some(a) = archive.as_mut() {
                a.opened = false;
                a.delivered = 0;
            }
            // Паніка в сеансі (помилка програми) — як звичайна помилка з повтором: камера
            // показує «помилка» і перепідключається, решта застосунку працює (Фаза 12.2).
            let session = hikview_core::panic::catch(|| {
                self.session(events, &mut backoff, &mut was_running, archive.as_mut())
            })
            .unwrap_or_else(|p| Err(StreamError::Internal(p)));
            let error = match session {
                Ok(End::Stopped) => return,
                Ok(End::Ended) => {
                    events(SourceEvent::Ended);
                    return;
                }
                Ok(End::Reopen(at)) => {
                    if let Some(a) = archive.as_mut() {
                        a.start_ms = at;
                    }
                    silence.reset();
                    played = false;
                    first = true;
                    continue;
                }
                Err(e) => e,
            };
            if self.stopped() {
                return;
            }
            if let Some(a) = archive.as_mut() {
                // Позиція — лише з сеансу, який дав кадри: інакше вона від попереднього
                // сеансу, а `start_ms` уже містить ціль перемотки.
                let reached = (a.delivered > 0).then(|| self.stats.position()).flatten();
                played |= reached.is_some();
                // Сеанс дійшов до кінця періоду (за 2 с) і замовк: кінець запису.
                let end_ms = a.archive.end.seconds() * 1000;
                if reached.is_some_and(|p| p >= end_ms - 2_000)
                    && matches!(error, StreamError::Timeout(_) | StreamError::Closed)
                {
                    events(SourceEvent::Ended);
                    return;
                }
                let silent = (a.opened && matches!(error, StreamError::Timeout(_)))
                    || error == StreamError::NoRecord;
                if silent && silence.silent(from.unwrap_or(a.start_ms), reached) {
                    events(if played {
                        SourceEvent::Ended
                    } else {
                        SourceEvent::Failed(StreamError::NoRecord)
                    });
                    return;
                }
                if let Some(p) = reached {
                    a.start_ms = p;
                }
            }
            let retry = error.is_retryable()
                || (was_running && matches!(error, StreamError::NotFound | StreamError::Format(_)));
            if !cfg.reconnect || !retry {
                events(SourceEvent::Failed(error));
                return;
            }
            let delay = backoff.next_delay();
            events(SourceEvent::Retrying {
                error,
                attempt: backoff.attempt(),
                delay,
            });
            match archive.as_mut() {
                // В архіві команди, надіслані між сеансами, не губляться: перемотка
                // перериває паузу перед повтором і відкриває сеанс з нового часу.
                Some(a) => match self.wait_retry(delay, a) {
                    Wait::Stopped => return,
                    Wait::Elapsed => {}
                    Wait::Seek => {
                        silence.reset();
                        played = false;
                        first = true;
                        backoff = Backoff::new(cfg.backoff_base, cfg.backoff_max);
                    }
                },
                None => {
                    if !self.sleep(delay) {
                        return;
                    }
                }
            }
        }
    }

    /// Пауза перед повтором сеансу архіву з обробкою команд: швидкість запам'ятовується,
    /// перемотка змінює час старту і перериває паузу, пауза і продовження відкладаються
    /// до наступного сеансу (застосунок міг надіслати їх, поки сеанс уже обривався).
    fn wait_retry(&self, delay: Duration, a: &mut ArchiveState) -> Wait {
        let until = Instant::now() + delay;
        let mut sought = false;
        while !self.stopped() {
            for command in collapse_seeks(self.commands.try_iter().collect()) {
                match command {
                    Control::Seek(t) => {
                        a.start_ms = clamp_ms(t.seconds() * 1000, &a.archive);
                        a.pause_after_frame = false;
                        sought = true;
                    }
                    Control::Speed(speed) => a.speed = speed,
                    Control::Pause => a.deferred_pause = Some(true),
                    Control::Resume => {
                        a.deferred_pause = Some(false);
                        a.pause_after_frame = false;
                    }
                    Control::Step(_) => {}
                }
            }
            let now = Instant::now();
            if sought {
                return Wait::Seek;
            }
            if now >= until {
                return Wait::Elapsed;
            }
            thread::sleep((until - now).min(Duration::from_millis(20)));
        }
        Wait::Stopped
    }

    /// Пауза з перевіркою зупинки; `false` — зупинено.
    fn sleep(&self, delay: Duration) -> bool {
        let until = Instant::now() + delay;
        while !self.stopped() {
            let now = Instant::now();
            if now >= until {
                return true;
            }
            thread::sleep((until - now).min(Duration::from_millis(50)));
        }
        false
    }

    /// Адреса сеансу: для архіву з підставленими `{start}` і `{end}`.
    fn url(&self, archive: Option<&ArchiveState>) -> String {
        match archive {
            Some(a) => self
                .config
                .url
                .replace(
                    "{start}",
                    &RecTime::from_seconds(a.start_ms.div_euclid(1000)).compact(),
                )
                .replace("{end}", &a.archive.end.compact()),
            None => self.config.url.clone(),
        }
    }

    /// Один сеанс: відкрити джерело і декодувати до помилки, кінця або зупинки.
    fn session(
        &self,
        events: &impl Fn(SourceEvent),
        backoff: &mut Backoff,
        was_running: &mut bool,
        mut archive: Option<&mut ArchiveState>,
    ) -> Result<End, StreamError> {
        let cfg = self.config;
        if let Some(input) = &cfg.nal {
            return self.session_nal(input, events, backoff, was_running, archive);
        }
        let url = self.url(archive.as_deref());
        let rtsp = is_rtsp(&url);
        let deadline = Arc::new(Deadline {
            base: Instant::now(),
            at_ms: AtomicU64::new(u64::MAX),
        });
        deadline.arm(cfg.timeout);
        let interrupt = {
            let deadline = Arc::clone(&deadline);
            let stop = Arc::clone(&self.stop);
            move || stop.load(Ordering::Relaxed) || deadline.expired()
        };

        let mut opts = ffmpeg::Dictionary::new();
        opts.set("probesize", "65536");
        opts.set("analyzeduration", "500000");
        if rtsp {
            opts.set("rtsp_transport", &cfg.transport);
            opts.set("timeout", &cfg.timeout.as_micros().to_string());
            opts.set("max_delay", "0");
        }
        let fail = |stage, e: &ffmpeg::Error| StreamError::classify(stage, e, cfg.timeout);

        let opened = ffmpeg::format::input_with_interrupt_and_dictionary(&url, interrupt, opts);
        if self.stopped() {
            return Ok(End::Stopped);
        }
        let mut ictx = opened.map_err(|e| {
            if archive.is_some() && e == ffmpeg::Error::HttpBadRequest {
                StreamError::NoRecord
            } else if rtsp {
                StreamError::classify_rtsp_open(&e, cfg.timeout)
            } else {
                fail(Stage::Open, &e)
            }
        })?;

        let video = ictx.streams().best(Type::Video).ok_or_else(|| {
            StreamError::Format(tr("відеопотоку немає", "no video stream").into())
        })?;
        let video_index = video.index();
        let time_base = video.time_base();
        let mut codec_ctx = ffmpeg::codec::context::Context::from_parameters(video.parameters())
            .map_err(|e| fail(Stage::Open, &e))?;
        if cfg.threads > 1 {
            codec_ctx.set_threading(ffmpeg::threading::Config {
                kind: ffmpeg::threading::Type::Frame,
                count: cfg.threads,
            });
        }
        // Невдале апаратне декодування — не помилка: працюємо програмно.
        let hw = cfg
            .hwaccel
            .as_deref()
            .and_then(|wanted| hw::attach(&mut codec_ctx, wanted).ok());
        let mut decoder = codec_ctx
            .decoder()
            .video()
            .map_err(|e| fail(Stage::Open, &e))?;
        if self.stopped() {
            return Ok(End::Stopped);
        }

        // Архів: годинник, кінець періоду і (для файлу) перемотка до часу старту.
        let mut clock = None;
        let mut skip_before = None;
        let end_ms = archive.as_deref().map(|a| a.archive.end.seconds() * 1000);
        if let Some(a) = archive.as_deref_mut() {
            a.opened = true;
            let zero = a.archive.start.seconds() * 1000;
            if rtsp {
                clock = Some(Clock::stream(a.start_ms));
            } else {
                clock = Some(Clock::file(zero));
                if a.start_ms > zero {
                    seek_file(&mut ictx, a.start_ms - zero).map_err(|e| fail(Stage::Read, &e))?;
                    skip_before = Some(a.start_ms);
                }
            }
        }

        events(SourceEvent::Opened(StreamInfo {
            width: decoder.width(),
            height: decoder.height(),
            codec: decoder
                .codec()
                .map(|c| c.name().to_string())
                .unwrap_or_else(|| "?".into()),
            hw_device: hw.as_ref().map(|h| h.device.clone()),
        }));

        let mut frame = ffmpeg::frame::Video::empty();
        let mut sw_frame = ffmpeg::frame::Video::empty();
        let mut converter = Converter::new();
        // Архів: стиснені пакети останніх секунд і показаний кадр (PTS, час) — для кроку
        // на паузі; `detached` — декодер після кроку з кешу не в такт із читанням потоку.
        let mut cache = archive
            .is_some()
            .then(|| step::Cache::new(ms_to_units(step::CACHE_SPAN_MS, time_base)));
        let mut shown: Option<(i64, i64)> = None;
        let mut detached = false;
        let mut join = PtsJoin::new(ms_to_units(1_000, time_base));
        let resync = archive.is_some();
        let mut pacer = Pacer::new(resync);
        let mut seen_key = false;
        let mut running = false;
        // Час останнього кадру з декодера (до першого — час відкриття) для watchdog.
        // Рахується вихід декодера, а не переданий кадр: постійна помилка перетворення
        // не має перетворюватися на нескінченні перепідключення.
        let mut last_output = Instant::now();
        let mut on_delivered = |running: &mut bool| {
            if !*running {
                *running = true;
                *was_running = true;
                backoff.reset();
                events(SourceEvent::Running);
            }
        };

        loop {
            if self.stopped() {
                return Ok(End::Stopped);
            }
            // Команди архіву.
            if let Some(a) = archive.as_deref_mut() {
                // RTSP-перемотка — перевідкриття: спершу дочитати пачку команд, щоб
                // швидкість, задана разом з перемоткою, не загубилася.
                let mut reopen = None;
                let mut batch: Vec<Control> = Vec::new();
                if a.deferred_pause.take() == Some(true) {
                    batch.push(Control::Pause);
                }
                batch.extend(self.commands.try_iter());
                // Перемотка чи продовження скасовують паузу після першого кадру
                // (крок назад за межі кешу): застосунок уже вважає, що йде відтворення.
                if batch
                    .iter()
                    .any(|c| matches!(c, Control::Seek(_) | Control::Resume))
                {
                    a.pause_after_frame = false;
                }
                let mut queue: std::collections::VecDeque<Control> = collapse_seeks(batch).into();
                while let Some(command) = queue.pop_front() {
                    match command {
                        Control::Pause | Control::Resume if reopen.is_some() => {}
                        Control::Speed(speed) => {
                            a.speed = speed;
                            pacer = Pacer::new(resync);
                        }
                        // Крок приходить на паузі (застосунок спершу надсилає паузу; крок у тій
                        // самій пачці обробляє цикл паузи нижче).
                        Control::Resume | Control::Step(_) => {}
                        Control::Seek(t) => {
                            let at = clamp_ms(t.seconds() * 1000, &a.archive);
                            if rtsp {
                                reopen = Some(at);
                                continue;
                            }
                            let zero = a.archive.start.seconds() * 1000;
                            deadline.arm(cfg.timeout);
                            seek_file(&mut ictx, at - zero).map_err(|e| fail(Stage::Read, &e))?;
                            decoder.flush();
                            skip_before = Some(at);
                            seen_key = false;
                            pacer = Pacer::new(resync);
                            last_output = Instant::now();
                            if let Some(c) = cache.as_mut() {
                                c.clear();
                            }
                            shown = None;
                            detached = false;
                        }
                        // Пауза триває і після кроку: цикл до продовження, перемотки чи зупинки.
                        Control::Pause => loop {
                            // Команди, що прийшли в одній пачці з паузою (пауза і крок
                            // під час відтворення), — раніше за нові з каналу.
                            let next = match queue.pop_front() {
                                Some(Control::Step(s)) => Paused::Step(s),
                                // Черга розбирається до першого виклику `paused`, тож
                                // мережевої паузи ще не було: потік і далі йде.
                                Some(Control::Resume) => Paused::Resumed,
                                Some(Control::Seek(t)) => Paused::Reopen(Some(t)),
                                Some(Control::Speed(speed)) => {
                                    a.speed = speed;
                                    continue;
                                }
                                Some(Control::Pause) => continue,
                                None => self.paused(
                                    Some(&mut ictx),
                                    rtsp,
                                    Some(&deadline),
                                    &mut a.speed,
                                ),
                            };
                            match next {
                                Paused::Stopped => return Ok(End::Stopped),
                                Paused::Reopen(t) => {
                                    a.pause_after_frame = false;
                                    let at = t
                                        .map(|t| clamp_ms(t.seconds() * 1000, &a.archive))
                                        .or_else(|| {
                                            (a.delivered > 0)
                                                .then(|| self.stats.position())
                                                .flatten()
                                        })
                                        .unwrap_or(a.start_ms);
                                    return Ok(End::Reopen(at));
                                }
                                Paused::Resumed => {
                                    // Після кроку з кешу декодер не в такт із потоком:
                                    // продовжити з показаного кадру.
                                    if std::mem::take(&mut detached) {
                                        let at = shown.map_or(a.start_ms, |(_, t)| t);
                                        if rtsp {
                                            return Ok(End::Reopen(at));
                                        }
                                        let zero = a.archive.start.seconds() * 1000;
                                        deadline.arm(cfg.timeout);
                                        seek_file(&mut ictx, at - zero)
                                            .map_err(|e| fail(Stage::Read, &e))?;
                                        decoder.flush();
                                        skip_before = Some(at + 1);
                                        seen_key = false;
                                        if let Some(c) = cache.as_mut() {
                                            c.clear();
                                        }
                                    }
                                    pacer = Pacer::new(resync);
                                    last_output = Instant::now();
                                    break;
                                }
                                Paused::Step(s) => {
                                    let step_from = shown.map(|(_, t)| t);
                                    let step_started = Instant::now();
                                    let end = self.step(
                                        s,
                                        &mut Stepping {
                                            ictx: &mut ictx,
                                            decoder: &mut decoder,
                                            cache: cache.as_mut(),
                                            shown: &mut shown,
                                            detached: &mut detached,
                                            video_index,
                                            time_base,
                                            hw: &hw,
                                            sw_frame: &mut sw_frame,
                                            converter: &mut converter,
                                            clock: &mut clock,
                                            rtsp,
                                            deadline: &deadline,
                                            join: &mut join,
                                        },
                                    )?;
                                    tracing::info!(
                                        "архів: крок {s:?} з {} → {} за {} мс",
                                        step_from.map_or("—".into(), log_clock),
                                        match end {
                                            StepEnd::Shown => format!(
                                                "кадр {}",
                                                shown.map_or("—".into(), |(_, t)| log_clock(t))
                                            ),
                                            StepEnd::Nothing => "кадру немає".into(),
                                            StepEnd::Reopen(at) =>
                                                format!("перевідкриття з {}", log_clock(at)),
                                            StepEnd::Stopped => "зупинено".into(),
                                        },
                                        step_started.elapsed().as_millis()
                                    );
                                    match end {
                                        StepEnd::Stopped => return Ok(End::Stopped),
                                        StepEnd::Reopen(at) => {
                                            // Перемотка чи продовження далі в тій самій пачці
                                            // важливіші за крок.
                                            let seek = queue.iter().rev().find_map(|c| match c {
                                                Control::Seek(t) => Some(t.seconds() * 1000),
                                                _ => None,
                                            });
                                            a.pause_after_frame = seek.is_none()
                                                && !queue
                                                    .iter()
                                                    .any(|c| matches!(c, Control::Resume));
                                            return Ok(End::Reopen(clamp_ms(
                                                seek.unwrap_or(at),
                                                &a.archive,
                                            )));
                                        }
                                        StepEnd::Shown | StepEnd::Nothing => {
                                            self.stats.steps.fetch_add(1, Ordering::Relaxed);
                                        }
                                    }
                                }
                            }
                        },
                    }
                }
                if let Some(at) = reopen {
                    return Ok(End::Reopen(at));
                }
            }
            let limit = if seen_key {
                cfg.watchdog
            } else {
                cfg.watchdog.saturating_mul(3)
            };
            if last_output.elapsed() > limit {
                return Err(StreamError::NoFrames(limit));
            }
            deadline.arm(cfg.timeout);
            // Новий пакет на кожне читання: див. витік у Фазі 1.5 (FFmpeg 9.x не звільняє
            // буфер переданого пакета в av_read_frame).
            let mut packet = ffmpeg::Packet::empty();
            let eof = match packet.read(&mut ictx) {
                Ok(()) => {
                    if rtsp && packet.stream() == video_index {
                        join.fix(&mut packet);
                    }
                    false
                }
                Err(ffmpeg::Error::Eof) => true,
                Err(ffmpeg::Error::InvalidData) => continue,
                Err(_) if self.stopped() => return Ok(End::Stopped),
                Err(e) => return Err(fail(Stage::Read, &e)),
            };

            // RTSP-архів показується в темпі за PTS і на x1: реєстратор шле в темпі x1, але
            // після x0,5 у буфері TCP лишається запас, який інакше пішов би пачкою.
            // Файл без `realtime` (тести) читається без темпу, якщо швидкість x1.
            let pace = match archive.as_deref() {
                Some(a) if rtsp || cfg.realtime || a.speed != Speed::Normal => {
                    Some(a.speed.stretch())
                }
                Some(_) => None,
                None => cfg.realtime.then_some(1.0),
            };
            let mut deliver = |frame: &ffmpeg::frame::Video,
                               clock: &mut Option<Clock>,
                               pacer: &mut Pacer|
             -> Delivery {
                self.deliver(
                    frame,
                    &hw,
                    &mut sw_frame,
                    &mut converter,
                    time_base,
                    pacer,
                    clock.as_mut(),
                    &mut skip_before,
                    end_ms,
                    pace,
                )
            };

            if eof {
                // RTSP-архів на `endtime` не закінчується (дані просто припиняються),
                // тож кінець потоку — обрив з'єднання.
                if cfg.live || (rtsp && archive.is_some()) {
                    return Err(StreamError::Closed);
                }
                // Забрати кадри, що лишилися в декодері.
                if decoder.send_eof().is_ok() {
                    while decoder.receive_frame(&mut frame).is_ok() {
                        match deliver(&frame, &mut clock, &mut pacer) {
                            Delivery::Shown => {
                                on_delivered(&mut running);
                                if let Some(a) = archive.as_deref_mut() {
                                    a.delivered += 1;
                                }
                            }
                            Delivery::PastEnd => return Ok(End::Ended),
                            Delivery::Skipped => {}
                        }
                    }
                }
                if self.stopped() {
                    return Ok(End::Stopped);
                }
                if !cfg.repeat || archive.is_some() {
                    return Ok(End::Ended);
                }
                deadline.arm(cfg.timeout);
                ictx.seek(0, ..).map_err(|e| fail(Stage::Read, &e))?;
                decoder.flush();
                pacer = Pacer::new(resync);
                seen_key = false;
                last_output = Instant::now();
                continue;
            }

            if packet.stream() != video_index {
                continue;
            }
            self.stats
                .bytes
                .fetch_add(packet.size() as u64, Ordering::Relaxed);
            // До першого ключового кадру декодеру нема від чого відштовхнутися.
            if !seen_key {
                if !packet.is_key() {
                    continue;
                }
                seen_key = true;
                last_output = Instant::now();
            }
            if let Some(c) = cache.as_mut() {
                c.push(packet.clone(), packet.pts(), packet.is_key(), packet.size());
            }
            if decoder.send_packet(&packet).is_err() {
                self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            loop {
                match decoder.receive_frame(&mut frame) {
                    Ok(()) => {
                        last_output = Instant::now();
                        match deliver(&frame, &mut clock, &mut pacer) {
                            Delivery::Shown => {
                                on_delivered(&mut running);
                                if let Some(a) = archive.as_deref_mut() {
                                    a.delivered += 1;
                                    // Перший кадр після RTSP-перевідкриття може не мати
                                    // best_effort_timestamp: тоді PTS самого кадру.
                                    shown = frame.timestamp().or(frame.pts()).map(|p| {
                                        (p, self.stats.position_ms.load(Ordering::Relaxed))
                                    });
                                    // Пауза — на першому кадрі з часом: перший кадр
                                    // RTSP-сеансу буває без PTS, і кроку з нього не
                                    // було б від чого рахувати.
                                    if shown.is_some() && std::mem::take(&mut a.pause_after_frame) {
                                        a.deferred_pause = Some(true);
                                    }
                                }
                            }
                            Delivery::PastEnd => return Ok(End::Ended),
                            Delivery::Skipped => {}
                        }
                    }
                    Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => break,
                    Err(ffmpeg::Error::Eof) => break,
                    Err(_) => {
                        self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                }
            }
        }
    }

    /// Сеанс елементарного потоку H.265 або H.264: відкрити, збирати NAL у кадри,
    /// декодувати. Декодер обирається за кодеком першого NAL. Кадр без контейнера: розмір
    /// відомий лише з першого декодованого кадру, тож `Opened` надсилається перед ним.
    ///
    /// Архів: сеанс відкривається з `start_ms`; перемотка — новий сеанс з нового часу,
    /// пауза закриває потік, продовження відкриває знову з позиції.
    fn session_nal(
        &self,
        input: &NalInput,
        events: &impl Fn(SourceEvent),
        backoff: &mut Backoff,
        was_running: &mut bool,
        mut archive: Option<&mut ArchiveState>,
    ) -> Result<End, StreamError> {
        let cfg = self.config;
        // Відкриття (запити до хмари, з'єднання з ретранслятором) перервати не можна, тож
        // воно йде в окремому потоці: зупинка джерела не чекає на нього, результат
        // запізнілого відкриття відкидається.
        let (tx, rx) = mpsc::channel();
        let opener = Arc::clone(&input.0);
        let range = archive.as_deref().map(|a| NalRange {
            from: RecTime::from_seconds(a.start_ms.div_euclid(1000)),
            to: a.archive.end,
        });
        thread::Builder::new()
            .name("hikview-nal-open".into())
            .spawn(move || {
                let _ = tx.send(opener.open(range));
            })
            .map_err(|e| StreamError::Network(e.to_string()))?;
        let mut stream = loop {
            if self.stopped() {
                return Ok(End::Stopped);
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(r) => break r?,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(StreamError::Network(
                        tr(
                            "відкриття потоку перервано",
                            "opening the stream was interrupted",
                        )
                        .into(),
                    ));
                }
            }
        };
        if self.stopped() {
            return Ok(End::Stopped);
        }
        // Декодер — за кодеком першого NAL.
        let mut decoder: Option<(ffmpeg::decoder::Video, NalCodec)> = None;
        let mut codec_name = String::new();
        let mut hw: Option<hw::HwDecode> = None;
        let time_base = ffmpeg::Rational::new(1, 90_000);
        // Архів: годинник від часу старту сеансу, кінець періоду.
        let end_ms = archive.as_deref().map(|a| a.archive.end.seconds() * 1000);
        let mut clock = archive.as_deref_mut().map(|a| {
            a.opened = true;
            Clock::stream(a.start_ms)
        });

        let mut frame = ffmpeg::frame::Video::empty();
        let mut sw_frame = ffmpeg::frame::Video::empty();
        let mut converter = Converter::new();
        let resync = archive.is_some();
        let mut pacer = Pacer::new(resync);
        let mut assembler = AuAssembler::default();
        let mut seen_key = false;
        let mut running = false;
        let mut opened = false;
        let mut last_data = Instant::now();
        let mut last_output = Instant::now();
        loop {
            if self.stopped() {
                return Ok(End::Stopped);
            }
            // Команди архіву.
            if let Some(a) = archive.as_deref_mut() {
                let mut batch: Vec<Control> = Vec::new();
                if a.deferred_pause.take() == Some(true) {
                    batch.push(Control::Pause);
                }
                batch.extend(self.commands.try_iter());
                // Перемотка — новий сеанс: спершу дочитати пачку, щоб швидкість не загубилася.
                let mut reopen = None;
                for command in collapse_seeks(batch) {
                    match command {
                        Control::Seek(t) => {
                            reopen = Some(clamp_ms(t.seconds() * 1000, &a.archive));
                        }
                        Control::Speed(speed) => {
                            a.speed = speed;
                            pacer = Pacer::new(resync);
                        }
                        Control::Resume | Control::Step(_) => {}
                        Control::Pause if reopen.is_some() => {}
                        Control::Pause => {
                            // Потік закривається: ретранслятор не має паузи.
                            let position = (a.delivered > 0)
                                .then(|| self.stats.position())
                                .flatten()
                                .unwrap_or(a.start_ms);
                            drop(stream);
                            // Покрокового перегляду через ретранслятор немає: крок лишає паузу.
                            let result = loop {
                                match self.paused(None, false, None, &mut a.speed) {
                                    Paused::Step(_) => {}
                                    other => break other,
                                }
                            };
                            return match result {
                                Paused::Stopped => Ok(End::Stopped),
                                Paused::Reopen(Some(t)) => {
                                    Ok(End::Reopen(clamp_ms(t.seconds() * 1000, &a.archive)))
                                }
                                Paused::Reopen(None) | Paused::Resumed => Ok(End::Reopen(position)),
                                Paused::Step(_) => unreachable!("крок оброблено вище"),
                            };
                        }
                    }
                }
                if let Some(at) = reopen {
                    return Ok(End::Reopen(at));
                }
            }
            let limit = if seen_key {
                cfg.watchdog
            } else {
                cfg.watchdog.saturating_mul(3)
            };
            if last_output.elapsed() > limit {
                return Err(StreamError::NoFrames(limit));
            }
            let until = Instant::now() + cfg.timeout.min(Duration::from_millis(100));
            let Some(nal) = stream.next(until)? else {
                if last_data.elapsed() > cfg.timeout {
                    return Err(StreamError::Timeout(cfg.timeout));
                }
                continue;
            };
            last_data = Instant::now();
            self.stats
                .bytes
                .fetch_add(nal.data.len() as u64, Ordering::Relaxed);
            let decoder = match &mut decoder {
                Some((d, c)) if *c == nal.codec => d,
                // Кодек змінився (налаштування пристрою під час перегляду): новий сеанс.
                Some(_) => {
                    return Err(StreamError::Server(
                        tr("кодек потоку змінився", "the stream codec changed").into(),
                    ));
                }
                slot @ None => {
                    let (d, name, h) = open_nal_decoder(nal.codec, cfg)?;
                    codec_name = name;
                    hw = h;
                    &mut slot.insert((d, nal.codec)).0
                }
            };
            let Some(au) = assembler.push(&nal) else {
                continue;
            };
            // До першого ключового кадру декодеру нема від чого відштовхнутися.
            if !seen_key {
                if !au.key {
                    continue;
                }
                seen_key = true;
                last_output = Instant::now();
            }
            let mut packet = ffmpeg::Packet::copy(&au.data);
            packet.set_pts(i64::try_from(au.ts).ok());
            if au.key {
                packet.set_flags(ffmpeg::packet::Flags::KEY);
            }
            if decoder.send_packet(&packet).is_err() {
                self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            loop {
                match decoder.receive_frame(&mut frame) {
                    Ok(()) => {
                        last_output = Instant::now();
                        if !opened {
                            opened = true;
                            events(SourceEvent::Opened(StreamInfo {
                                width: frame.width(),
                                height: frame.height(),
                                codec: codec_name.clone(),
                                hw_device: hw.as_ref().map(|h| h.device.clone()),
                            }));
                        }
                        // Архів показується в темпі за мітками, як RTSP-архів.
                        let pace = archive.as_deref().map(|a| a.speed.stretch());
                        let shown = self.deliver(
                            &frame,
                            &hw,
                            &mut sw_frame,
                            &mut converter,
                            time_base,
                            &mut pacer,
                            clock.as_mut(),
                            &mut None,
                            end_ms,
                            pace,
                        );
                        match shown {
                            Delivery::Shown => {
                                if let Some(a) = archive.as_deref_mut() {
                                    a.delivered += 1;
                                }
                                if !running {
                                    running = true;
                                    *was_running = true;
                                    backoff.reset();
                                    events(SourceEvent::Running);
                                }
                            }
                            Delivery::PastEnd => return Ok(End::Ended),
                            Delivery::Skipped => {}
                        }
                    }
                    Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => break,
                    Err(ffmpeg::Error::Eof) => break,
                    Err(_) => {
                        self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                }
            }
        }
    }

    /// Пауза архіву до `Resume`, `Seek` або зупинки.
    ///
    /// RTSP: PAUSE і PLAY. Після довгої паузи (сеанс міг закритися за таймаутом
    /// реєстратора) або невдалого PLAY — відкрити знову з позиції.
    fn paused(
        &self,
        mut ictx: Option<&mut ffmpeg::format::context::Input>,
        rtsp: bool,
        deadline: Option<&Deadline>,
        speed: &mut Speed,
    ) -> Paused {
        const LONG: Duration = Duration::from_secs(30);
        let since = Instant::now();
        let mut rtsp_paused = false;
        if rtsp && let (Some(ictx), Some(deadline)) = (ictx.as_deref_mut(), deadline) {
            deadline.arm(self.config.timeout);
            rtsp_paused = ictx.pause().is_ok();
        }
        self.stats.paused.store(true, Ordering::Relaxed);
        let result = loop {
            if self.stopped() {
                break Paused::Stopped;
            }
            let command = match self.commands.recv_timeout(Duration::from_millis(50)) {
                // Із серії перемоток узяти останню.
                Ok(Control::Seek(t)) => Ok(collapse_seeks(self.commands.try_iter().collect())
                    .into_iter()
                    .rev()
                    .find(|c| matches!(c, Control::Seek(_)))
                    .unwrap_or(Control::Seek(t))),
                other => other,
            };
            match command {
                Ok(Control::Resume) => {
                    if !rtsp {
                        break Paused::Resumed;
                    }
                    if !rtsp_paused || since.elapsed() > LONG {
                        break Paused::Reopen(None);
                    }
                    let (Some(ictx), Some(deadline)) = (ictx.as_deref_mut(), deadline) else {
                        break Paused::Reopen(None);
                    };
                    deadline.arm(self.config.timeout);
                    break if ictx.play().is_ok() {
                        Paused::Resumed
                    } else {
                        Paused::Reopen(None)
                    };
                }
                Ok(Control::Seek(t)) => break Paused::Reopen(Some(t)),
                Ok(Control::Step(s)) => break Paused::Step(s),
                // Швидкість, задана на паузі, діє після продовження.
                Ok(Control::Speed(s)) => *speed = s,
                Ok(Control::Pause) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break Paused::Stopped,
            }
        };
        self.stats.paused.store(false, Ordering::Relaxed);
        result
    }

    /// Крок на паузі (див. [`crate::step`]). Кадр показується одразу, без темпу; час —
    /// від показаного кадру за різницею PTS, для кадрів з потоку — за годинником сеансу.
    fn step(&self, s: Step, x: &mut Stepping<'_>) -> Result<StepEnd, StreamError> {
        let Some(cache) = x.cache.as_deref_mut() else {
            return Ok(StepEnd::Nothing);
        };
        // Показаний кадр без PTS (перший після перевідкриття): назад — перевідкриття від
        // позиції, вперед — перший кадр потоку.
        let (shown_pts, shown_ms) = match *x.shown {
            Some(s) => s,
            None => {
                let Some(pos) = self.stats.position() else {
                    return Ok(StepEnd::Nothing);
                };
                if s.back() {
                    return Ok(StepEnd::Reopen(pos - 4_000));
                }
                (i64::MIN, pos)
            }
        };
        let tb = x.time_base;
        let to_ms = |pts: i64| {
            if shown_pts == i64::MIN {
                shown_ms
            } else {
                shown_ms + units_to_ms(pts - shown_pts, tb)
            }
        };
        // Чи підходить кадр для кроку вперед чи ключового кадру назад.
        let fits = |pts: i64, key: bool| match s {
            Step::FrameForward => pts > shown_pts,
            Step::KeyForward => pts > shown_pts && key,
            Step::KeyBack | Step::FrameBack => true,
        };
        let start = if s.back() {
            cache.key_before(shown_pts)
        } else if *x.detached {
            cache.key_at(shown_pts)
        } else {
            None
        };
        if s.back() && start.is_none() {
            // Раніше кешу: перемотка на GOP раніше (сеанс почнеться з ключового кадру не
            // пізніше цього часу), пауза на першому кадрі сеансу.
            let gop = cache.gop().map_or(4_000, |g| units_to_ms(g, tb)).max(1_000);
            return Ok(StepEnd::Reopen(shown_ms - gop));
        }
        let mut frame = ffmpeg::frame::Video::empty();
        if let Some(start) = start {
            // Повторне декодування з кешу від ключового кадру.
            x.decoder.flush();
            let mut best = None;
            let mut done = false;
            let mut next = start;
            while next < cache.len() && !done {
                if self.stopped() {
                    return Ok(StepEnd::Stopped);
                }
                if x.decoder.send_packet(cache.get(next)).is_err() {
                    self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                }
                next += 1;
                while x.decoder.receive_frame(&mut frame).is_ok() {
                    let Some(pts) = frame.timestamp() else {
                        continue;
                    };
                    if s == Step::FrameBack {
                        if pts < shown_pts {
                            best = Some(frame_ref(&frame));
                        } else {
                            done = true;
                            break;
                        }
                    } else if fits(pts, frame.is_key()) {
                        best = Some(frame_ref(&frame));
                        done = true;
                        break;
                    }
                }
            }
            if let Some(found) = best.filter(|_| done || s.back()) {
                // Декодер відстав від читання потоку, якщо кеш пройдено не весь.
                *x.detached = done || next < cache.len();
                let pts = found.timestamp().unwrap_or(shown_pts);
                let t = to_ms(pts);
                self.publish(&found, x, t);
                *x.shown = Some((pts, t));
                return Ok(StepEnd::Shown);
            }
            if s.back() {
                tracing::info!(
                    "архів: крок назад з кешу: ключовий #{start} з {}, пакетів {}, кадру раніше показаного немає",
                    cache.len(),
                    next - start
                );
                return Ok(StepEnd::Nothing);
            }
            // Вперед: кеш пройдено весь — декодер знову в такт із потоком.
            *x.detached = false;
        }
        // Вперед із потоку.
        if x.rtsp {
            x.deadline.arm(self.config.timeout);
            if x.ictx.play().is_err() {
                return Ok(StepEnd::Reopen(shown_ms + 1));
            }
        }
        let started = Instant::now();
        loop {
            if self.stopped() {
                return Ok(StepEnd::Stopped);
            }
            if started.elapsed() > self.config.watchdog {
                return Ok(StepEnd::Nothing);
            }
            x.deadline.arm(self.config.timeout);
            let mut packet = ffmpeg::Packet::empty();
            match packet.read(x.ictx) {
                Ok(()) => {}
                Err(ffmpeg::Error::Eof) => return Ok(StepEnd::Nothing),
                Err(ffmpeg::Error::InvalidData) => continue,
                Err(_) if self.stopped() => return Ok(StepEnd::Stopped),
                Err(e) => {
                    return Err(StreamError::classify(Stage::Read, &e, self.config.timeout));
                }
            }
            if packet.stream() != x.video_index {
                continue;
            }
            if x.rtsp {
                x.join.fix(&mut packet);
            }
            self.stats
                .bytes
                .fetch_add(packet.size() as u64, Ordering::Relaxed);
            if let Some(c) = x.cache.as_deref_mut() {
                c.push(packet.clone(), packet.pts(), packet.is_key(), packet.size());
            }
            if x.decoder.send_packet(&packet).is_err() {
                self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            while x.decoder.receive_frame(&mut frame).is_ok() {
                let Some(pts) = frame.timestamp() else {
                    continue;
                };
                // Годинник бачить кожен кадр, щоб після продовження час ішов далі.
                let clocked = x
                    .clock
                    .as_mut()
                    .and_then(|c| c.time(crate::convert::to_duration(pts, tb)));
                if fits(pts, frame.is_key()) {
                    let t = clocked.unwrap_or_else(|| to_ms(pts));
                    let found = frame_ref(&frame);
                    self.publish(&found, x, t);
                    *x.shown = Some((pts, t));
                    return Ok(StepEnd::Shown);
                }
            }
        }
    }

    /// Показати кадр кроку з часом `time_ms`.
    fn publish(&self, frame: &ffmpeg::frame::Video, x: &mut Stepping<'_>, time_ms: i64) {
        let Some(mut out) = self.frame_out(frame, x.hw, x.sw_frame, x.converter, x.time_base)
        else {
            return;
        };
        out.time_ms = Some(time_ms);
        self.stats.position_ms.store(time_ms, Ordering::Relaxed);
        self.stats.frames.fetch_add(1, Ordering::Relaxed);
        self.slot.publish(out);
    }

    /// Кадр декодера → [`Frame`]: копія з GPU для апаратного кадру і перетворення формату.
    fn frame_out(
        &self,
        frame: &ffmpeg::frame::Video,
        hw: &Option<hw::HwDecode>,
        sw_frame: &mut ffmpeg::frame::Video,
        converter: &mut Converter,
        time_base: ffmpeg::Rational,
    ) -> Option<Frame> {
        let is_hw = hw.as_ref().is_some_and(|h| h.is_hw_frame(frame));
        let counter = if is_hw {
            &self.stats.hw_frames
        } else {
            &self.stats.sw_frames
        };
        counter.fetch_add(1, Ordering::Relaxed);
        let src = match hw {
            Some(hw) if is_hw => {
                if hw.transfer(frame, sw_frame).is_err() {
                    self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                // Копія не несе позначок кольору й часу апаратного кадру.
                copy_props(frame, sw_frame);
                &*sw_frame
            }
            _ => frame,
        };
        match converter.convert(src, time_base) {
            Ok(out) => Some(out),
            Err(_) => {
                self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver(
        &self,
        frame: &ffmpeg::frame::Video,
        hw: &Option<hw::HwDecode>,
        sw_frame: &mut ffmpeg::frame::Video,
        converter: &mut Converter,
        time_base: ffmpeg::Rational,
        pacer: &mut Pacer,
        clock: Option<&mut Clock>,
        skip_before: &mut Option<i64>,
        end_ms: Option<i64>,
        pace: Option<f64>,
    ) -> Delivery {
        let Some(mut out) = self.frame_out(frame, hw, sw_frame, converter, time_base) else {
            return Delivery::Skipped;
        };
        if let Some(clock) = clock {
            out.time_ms = clock.time(out.pts);
            if let Some(t) = out.time_ms {
                // Файл після перемотки: кадри від ключового до цільового часу не показувати.
                if skip_before.is_some_and(|s| t < s) {
                    return Delivery::Skipped;
                }
                *skip_before = None;
                if end_ms.is_some_and(|e| t >= e) {
                    return Delivery::PastEnd;
                }
            }
        }
        if let (Some(stretch), Some(pts)) = (pace, out.pts) {
            let due = pacer.due(pts, stretch, Instant::now());
            self.wait_until(due);
            if self.stopped() {
                return Delivery::Skipped;
            }
        }
        if let Some(t) = out.time_ms {
            self.stats.position_ms.store(t, Ordering::Relaxed);
        }
        self.stats.frames.fetch_add(1, Ordering::Relaxed);
        self.slot.publish(out);
        Delivery::Shown
    }

    /// Почекати до `due`, перевіряючи зупинку.
    fn wait_until(&self, due: Instant) {
        while !self.stopped() {
            let now = Instant::now();
            if now >= due {
                break;
            }
            thread::sleep((due - now).min(Duration::from_millis(50)));
        }
    }
}

/// Час запису `HH:MM:SS.mmm` для журналу.
fn log_clock(ms: i64) -> String {
    let t = RecTime::from_seconds(ms.div_euclid(1000));
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        t.hour,
        t.minute,
        t.second,
        ms.rem_euclid(1000)
    )
}

/// RTSP: PLAY після PAUSE у FFmpeg 9.1 скидає час RTP (`rtsp_read_play`), і PTS пакетів
/// починаються майже з нуля. Тут час продовжується від попереднього пакета, щоб крок,
/// кеш кроку і годинник бачили один ряд: інакше крок уперед після паузи чекав кадр
/// «пізніше показаного» до watchdog (10 с), не читаючи команд.
struct PtsJoin {
    /// Стрибок назад, більший за цей (одиниці потоку), — скидання, а не перестановка
    /// B-кадрів.
    jump: i64,
    last: Option<i64>,
    offset: i64,
}

impl PtsJoin {
    fn new(jump: i64) -> Self {
        Self {
            jump: jump.max(1),
            last: None,
            offset: 0,
        }
    }

    fn fix(&mut self, packet: &mut ffmpeg::Packet) {
        let Some(pts) = packet.pts() else { return };
        let (pts, dts) = self.shift(pts, packet.dts());
        packet.set_pts(Some(pts));
        packet.set_dts(dts);
    }

    /// Новий PTS і DTS пакета з урахуванням скидань.
    fn shift(&mut self, pts: i64, dts: Option<i64>) -> (i64, Option<i64>) {
        let mut p = pts + self.offset;
        if let Some(last) = self.last
            && p < last - self.jump
        {
            let step = last + 1 - p;
            self.offset += step;
            p += step;
        }
        self.last = Some(self.last.map_or(p, |l| l.max(p)));
        (p, dts.map(|d| d + self.offset))
    }
}

/// Нове посилання на той самий кадр (`av_frame_ref`). `Video::clone` з ffmpeg-next копіює
/// дані в новий буфер і для апаратного кадру (VA-API, VideoToolbox) дає порожній кадр без
/// поверхні: крок тоді нічого не показував.
fn frame_ref(frame: &ffmpeg::frame::Video) -> ffmpeg::frame::Video {
    let mut out = ffmpeg::frame::Video::empty();
    // SAFETY: обидва кадри живі; `av_frame_ref` додає посилання на буфери і копіює поля.
    unsafe {
        ffmpeg::ffi::av_frame_ref(out.as_mut_ptr(), frame.as_ptr());
    }
    out
}

/// Стан сеансу, потрібний для кроку на паузі.
struct Stepping<'a> {
    join: &'a mut PtsJoin,
    ictx: &'a mut ffmpeg::format::context::Input,
    decoder: &'a mut ffmpeg::decoder::Video,
    cache: Option<&'a mut step::Cache<ffmpeg::Packet>>,
    shown: &'a mut Option<(i64, i64)>,
    detached: &'a mut bool,
    video_index: usize,
    time_base: ffmpeg::Rational,
    hw: &'a Option<hw::HwDecode>,
    sw_frame: &'a mut ffmpeg::frame::Video,
    converter: &'a mut Converter,
    clock: &'a mut Option<Clock>,
    rtsp: bool,
    deadline: &'a Deadline,
}

/// Результат кроку на паузі.
enum StepEnd {
    Shown,
    /// Потрібного кадру немає (кінець файлу, кадр не знайдено): лишається показаний.
    Nothing,
    /// Відкрити з часу (мс) і стати на паузу на першому кадрі.
    Reopen(i64),
    Stopped,
}

/// Мілісекунди → одиниці часу потоку.
fn ms_to_units(ms: i64, tb: ffmpeg::Rational) -> i64 {
    let (num, den) = (i64::from(tb.numerator()), i64::from(tb.denominator()));
    if num <= 0 {
        return ms;
    }
    ms * den / (num * 1000)
}

/// Одиниці часу потоку → мілісекунди.
fn units_to_ms(units: i64, tb: ffmpeg::Rational) -> i64 {
    let (num, den) = (i64::from(tb.numerator()), i64::from(tb.denominator()));
    if den <= 0 {
        return units;
    }
    units * num * 1000 / den
}

/// Результат паузи архіву.
enum Paused {
    Resumed,
    /// Відкрити знову: з часу `Seek` або з поточної позиції.
    Reopen(Option<RecTime>),
    /// Крок на паузі; після нього — знову пауза.
    Step(Step),
    Stopped,
}

/// Декодер елементарного потоку: назва кодека для `Opened` і апаратний пристрій, якщо
/// вдалося його підключити.
fn open_nal_decoder(
    codec: NalCodec,
    cfg: &SourceConfig,
) -> Result<(ffmpeg::decoder::Video, String, Option<hw::HwDecode>), StreamError> {
    let (id, label) = match codec {
        NalCodec::H264 => (ffmpeg::codec::Id::H264, "H.264"),
        NalCodec::H265 => (ffmpeg::codec::Id::HEVC, "H.265"),
    };
    let found = ffmpeg::decoder::find(id).ok_or_else(|| {
        StreamError::Format(trf!(
            "FFmpeg зібрано без декодера {label}",
            "FFmpeg was built without the {label} decoder"
        ))
    })?;
    let mut ctx = ffmpeg::codec::context::Context::new_with_codec(found);
    if cfg.threads > 1 {
        ctx.set_threading(ffmpeg::threading::Config {
            kind: ffmpeg::threading::Type::Frame,
            count: cfg.threads,
        });
    }
    let hw = cfg
        .hwaccel
        .as_deref()
        .and_then(|wanted| hw::attach(&mut ctx, wanted).ok());
    let decoder = ctx
        .decoder()
        .video()
        .map_err(|e| StreamError::classify(Stage::Open, &e, cfg.timeout))?;
    Ok((decoder, found.name().to_string(), hw))
}

/// Час у межах періоду архіву, мс.
fn clamp_ms(ms: i64, archive: &Archive) -> i64 {
    let start = archive.start.seconds() * 1000;
    let last = (archive.end.seconds() * 1000 - 1000).max(start);
    ms.clamp(start, last)
}

/// Перемотати файл до `offset_ms` від початку (до ключового кадру не пізніше цього часу).
fn seek_file(
    ictx: &mut ffmpeg::format::context::Input,
    offset_ms: i64,
) -> Result<(), ffmpeg::Error> {
    let ts = offset_ms.max(0) * 1000;
    ictx.seek(ts, ..ts + 1)
}

/// Перенести позначки кольору, час і ознаку ключового кадру з апаратного кадру в його копію
/// (`av_hwframe_transfer_data` їх не копіює).
fn copy_props(src: &ffmpeg::frame::Video, dst: &mut ffmpeg::frame::Video) {
    // SAFETY: обидва кадри живі; функція копіює лише метадані, буфери не чіпає.
    unsafe {
        ffmpeg::ffi::av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr());
    }
}

#[cfg(test)]
mod archive_tests {
    use super::*;

    #[test]
    fn pts_join_continues_after_rtsp_play_reset() {
        let mut j = PtsJoin::new(90_000);
        // Перестановка B-кадрів (назад менше ніж на 1 с) — без змін.
        assert_eq!(
            j.shift(27_000_000, Some(26_996_400)),
            (27_000_000, Some(26_996_400))
        );
        assert_eq!(j.shift(26_996_400, None), (26_996_400, None));
        // PLAY після паузи: час RTP знову з нуля — ряд продовжується.
        assert_eq!(j.shift(3_600, Some(0)), (27_000_001, Some(26_996_401)));
        assert_eq!(j.shift(7_200, Some(3_600)), (27_003_601, Some(27_000_001)));
    }

    fn s(ms: u64) -> Option<Duration> {
        Some(Duration::from_millis(ms))
    }

    #[test]
    fn rtsp_clock_follows_pts_and_gaps() {
        // Перший кадр — час запиту, незалежно від початкового PTS.
        let mut c = Clock::stream(1_000_000);
        assert_eq!(c.time(s(5_000)), Some(1_000_000));
        assert_eq!(c.time(s(5_050)), Some(1_000_050));
        // Прогалина запису: PTS стрибає вперед, час — теж.
        assert_eq!(c.time(s(81_550)), Some(1_076_550));
        // Скидання відліку після PLAY: продовжити від останнього кадру.
        assert_eq!(c.time(s(0)), Some(1_076_550));
        assert_eq!(c.time(s(50)), Some(1_076_600));
        assert_eq!(c.time(None), None);
    }

    #[test]
    fn file_clock_is_exact() {
        let mut c = Clock::file(2_000);
        assert_eq!(c.time(s(700)), Some(2_700));
        assert_eq!(c.time(s(100)), Some(2_100));
    }

    #[test]
    fn pacer_stretches_and_restarts_on_jumps() {
        let now = Instant::now();
        let mut p = Pacer::new(true);
        assert_eq!(p.due(Duration::from_millis(0), 2.0, now), now);
        assert_eq!(
            p.due(Duration::from_millis(100), 2.0, now),
            now + Duration::from_millis(200)
        );
        // Прогалина: відлік заново, без очікування тривалості прогалини.
        let later = now + Duration::from_millis(250);
        assert_eq!(p.due(Duration::from_secs(80), 1.0, later), later);
        // Стрибок назад — так само.
        assert_eq!(p.due(Duration::from_millis(10), 1.0, later), later);
    }

    #[test]
    fn archive_bounds() {
        let a = Archive {
            start: RecTime::parse("2026-12-15T08:00:00").unwrap(),
            end: RecTime::parse("2026-12-15T09:00:00").unwrap(),
        };
        let start = a.start.seconds() * 1000;
        let end = a.end.seconds() * 1000;
        assert_eq!(clamp_ms(start - 5, &a), start);
        assert_eq!(clamp_ms(end + 5, &a), end - 1000);
        assert_eq!(clamp_ms(start + 10, &a), start + 10);
        // Період коротший за секунду не панікує.
        let short = Archive {
            start: a.start,
            end: a.start,
        };
        assert_eq!(clamp_ms(start + 10, &short), start);
    }

    #[test]
    fn pacer_waits_gaps_outside_archive() {
        let now = Instant::now();
        let mut p = Pacer::new(false);
        p.due(Duration::ZERO, 1.0, now);
        assert_eq!(
            p.due(Duration::from_secs(5), 1.0, now),
            now + Duration::from_secs(5)
        );
    }

    #[test]
    fn end_of_recording_needs_two_silent_sessions() {
        let mut s = Silence::default();
        // Пробудження диска чи обрив одразу після відкриття: ще не кінець.
        assert!(!s.silent(0, None));
        // Далі сеанс пішов і замовк на краю запису: прогрес є — повтор з позиції.
        assert!(!s.silent(0, Some(60_000)));
        // Повтор з позиції дав лише останній GOP (до 4 с): тиша без прогресу, двічі — кінець.
        assert!(!s.silent(60_000, Some(63_900)));
        assert!(s.silent(60_000, Some(63_900)));
        // Перемотка скидає лічильник.
        s.reset();
        assert!(!s.silent(0, None));
    }

    #[test]
    fn only_last_seek_is_kept() {
        let t = |s: i64| Control::Seek(RecTime::from_seconds(s));
        let got = collapse_seeks(vec![
            t(1),
            Control::Pause,
            t(2),
            Control::Speed(Speed::Half),
            t(3),
        ]);
        assert_eq!(got, vec![Control::Pause, Control::Speed(Speed::Half), t(3)]);
        assert_eq!(collapse_seeks(vec![Control::Resume]), vec![Control::Resume]);
    }
}
