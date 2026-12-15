//! Воркер потоку: окремий потік «відкрити → декодувати → [`FrameSlot`]» з перепідключенням.
//!
//! Після мережевої помилки, таймауту чи закритого з'єднання живе джерело перепідключається
//! з паузою [`Backoff`]. Помилки, які повтор не виправить (логін, права, канал, формат),
//! зупиняють воркер подією [`SourceEvent::Failed`]: часті спроби з невірним паролем
//! можуть заблокувати користувача на реєстраторі. Виняток: якщо потік уже давав кадри,
//! «немає каналу» і «немає відеопотоку» повторюються, бо реєстратор після перезавантаження
//! може так відповідати, поки камера не піднялася; логін і права — ніколи.
//! `Pause`/`Seek` для архіву — у Фазі 7.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ffmpeg::media::Type;
use ffmpeg_next as ffmpeg;

use crate::backoff::Backoff;
use crate::convert::Converter;
use crate::error::{Stage, StreamError};
use crate::frame::Frame;
use crate::hw;
use crate::slot::FrameSlot;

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
        }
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
#[derive(Debug, Default)]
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
}

/// Запущене джерело. Зупиняється в [`Source::stop`] або при знищенні.
pub struct Source {
    stop: Arc<AtomicBool>,
    stats: Arc<SourceStats>,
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
                    };
                    ctx.run(&events);
                })?
        };
        Ok(Self {
            stop,
            stats,
            thread: Some(thread),
        })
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
}

/// Як закінчився сеанс без помилки.
enum End {
    Stopped,
    Ended,
}

/// Темп відтворення файлу: кадр показується тоді, коли настає його час від першого кадру.
#[derive(Default)]
struct Pacer {
    start: Option<(Duration, Instant)>,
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
            let error = match self.session(events, &mut backoff, &mut was_running) {
                Ok(End::Stopped) => return,
                Ok(End::Ended) => {
                    events(SourceEvent::Ended);
                    return;
                }
                Err(e) => e,
            };
            if self.stopped() {
                return;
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
            if !self.sleep(delay) {
                return;
            }
        }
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

    /// Один сеанс: відкрити джерело і декодувати до помилки, кінця або зупинки.
    fn session(
        &self,
        events: &impl Fn(SourceEvent),
        backoff: &mut Backoff,
        was_running: &mut bool,
    ) -> Result<End, StreamError> {
        let cfg = self.config;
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
        if is_rtsp(&cfg.url) {
            opts.set("rtsp_transport", &cfg.transport);
            opts.set("timeout", &cfg.timeout.as_micros().to_string());
            opts.set("max_delay", "0");
        }
        let fail = |stage, e: &ffmpeg::Error| StreamError::classify(stage, e, cfg.timeout);

        let opened = ffmpeg::format::input_with_interrupt_and_dictionary(&cfg.url, interrupt, opts);
        if self.stopped() {
            return Ok(End::Stopped);
        }
        let mut ictx = opened.map_err(|e| {
            if is_rtsp(&cfg.url) {
                StreamError::classify_rtsp_open(&e, cfg.timeout)
            } else {
                fail(Stage::Open, &e)
            }
        })?;

        let video = ictx
            .streams()
            .best(Type::Video)
            .ok_or_else(|| StreamError::Format("відеопотоку немає".into()))?;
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
        let mut pacer = Pacer::default();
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
                Ok(()) => false,
                Err(ffmpeg::Error::Eof) => true,
                Err(ffmpeg::Error::InvalidData) => continue,
                Err(_) if self.stopped() => return Ok(End::Stopped),
                Err(e) => return Err(fail(Stage::Read, &e)),
            };

            if eof {
                if cfg.live {
                    return Err(StreamError::Closed);
                }
                // Забрати кадри, що лишилися в декодері.
                if decoder.send_eof().is_ok() {
                    while decoder.receive_frame(&mut frame).is_ok() {
                        if self.deliver(
                            &frame,
                            &hw,
                            &mut sw_frame,
                            &mut converter,
                            time_base,
                            &mut pacer,
                        ) {
                            on_delivered(&mut running);
                        }
                    }
                }
                if self.stopped() {
                    return Ok(End::Stopped);
                }
                if !cfg.repeat {
                    return Ok(End::Ended);
                }
                deadline.arm(cfg.timeout);
                ictx.seek(0, ..).map_err(|e| fail(Stage::Read, &e))?;
                decoder.flush();
                pacer = Pacer::default();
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
            if decoder.send_packet(&packet).is_err() {
                self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            loop {
                match decoder.receive_frame(&mut frame) {
                    Ok(()) => {
                        last_output = Instant::now();
                        if self.deliver(
                            &frame,
                            &hw,
                            &mut sw_frame,
                            &mut converter,
                            time_base,
                            &mut pacer,
                        ) {
                            on_delivered(&mut running);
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

    fn deliver(
        &self,
        frame: &ffmpeg::frame::Video,
        hw: &Option<hw::HwDecode>,
        sw_frame: &mut ffmpeg::frame::Video,
        converter: &mut Converter,
        time_base: ffmpeg::Rational,
        pacer: &mut Pacer,
    ) -> bool {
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
                    return false;
                }
                // Копія не несе позначок кольору й часу апаратного кадру.
                copy_props(frame, sw_frame);
                &*sw_frame
            }
            _ => frame,
        };
        let out = match converter.convert(src, time_base) {
            Ok(out) => out,
            Err(_) => {
                self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                return false;
            }
        };
        if self.config.realtime {
            self.pace(pacer, out.pts);
            if self.stopped() {
                return false;
            }
        }
        self.stats.frames.fetch_add(1, Ordering::Relaxed);
        self.slot.publish(out);
        true
    }

    /// Почекати до часу кадру, перевіряючи зупинку.
    fn pace(&self, pacer: &mut Pacer, pts: Option<Duration>) {
        let Some(pts) = pts else { return };
        let (pts0, t0) = *pacer.start.get_or_insert((pts, Instant::now()));
        let due = t0 + pts.saturating_sub(pts0);
        while !self.stopped() {
            let now = Instant::now();
            if now >= due {
                break;
            }
            thread::sleep((due - now).min(Duration::from_millis(50)));
        }
    }
}

/// Перенести позначки кольору, час і ознаку ключового кадру з апаратного кадру в його копію
/// (`av_hwframe_transfer_data` їх не копіює).
fn copy_props(src: &ffmpeg::frame::Video, dst: &mut ffmpeg::frame::Video) {
    // SAFETY: обидва кадри живі; функція копіює лише метадані, буфери не чіпає.
    unsafe {
        ffmpeg::ffi::av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr());
    }
}
