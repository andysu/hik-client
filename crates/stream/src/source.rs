//! Джерело кадрів: окремий потік «відкрити → декодувати → [`FrameSlot`]».
//!
//! Перша частина воркера Фази 2.3: без перепідключення, автомата станів і watchdog.
//! Помилка завершує потік подією [`SourceEvent::Error`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ffmpeg::media::Type;
use ffmpeg_next as ffmpeg;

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

/// Подія джерела.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceEvent {
    /// Джерело відкрито, декодер готовий.
    Opened(StreamInfo),
    /// Робота зупинилася через помилку.
    Error(StreamError),
    /// Кінець файлу (без `repeat`).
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
                    match ctx.run(&events) {
                        Ok(Some(event)) | Err(event) => events(event),
                        Ok(None) => {}
                    }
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

    /// Зупинити і дочекатися завершення потоку. Блокуюче читання FFmpeg перериває
    /// колбек переривання, тож очікування не довше одного кадру або таймауту сокета.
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

/// Темп відтворення файлу: кадр показується тоді, коли настає його час від першого кадру.
#[derive(Default)]
struct Pacer {
    start: Option<(Duration, Instant)>,
}

impl Run<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// `Ok(None)` — зупинено ззовні; `Ok(Some)` чи `Err` — подія завершення.
    fn run(&mut self, events: &impl Fn(SourceEvent)) -> Result<Option<SourceEvent>, SourceEvent> {
        let cfg = self.config;
        let live = is_rtsp(&cfg.url);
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
        if live {
            opts.set("rtsp_transport", &cfg.transport);
            opts.set("timeout", &cfg.timeout.as_micros().to_string());
            opts.set("max_delay", "0");
        }
        let fail = |stage, e: &ffmpeg::Error| {
            SourceEvent::Error(StreamError::classify(stage, e, cfg.timeout))
        };

        let opened = ffmpeg::format::input_with_interrupt_and_dictionary(&cfg.url, interrupt, opts);
        if self.stopped() {
            return Ok(None);
        }
        let mut ictx = opened.map_err(|e| fail(Stage::Open, &e))?;

        let video = ictx
            .streams()
            .best(Type::Video)
            .ok_or_else(|| SourceEvent::Error(StreamError::Format("відеопотоку немає".into())))?;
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

        loop {
            if self.stopped() {
                return Ok(None);
            }
            deadline.arm(cfg.timeout);
            // Новий пакет на кожне читання: див. витік у Фазі 1.5 (FFmpeg 9.x не звільняє
            // буфер переданого пакета в av_read_frame).
            let mut packet = ffmpeg::Packet::empty();
            let eof = match packet.read(&mut ictx) {
                Ok(()) => false,
                Err(ffmpeg::Error::Eof) => true,
                Err(ffmpeg::Error::InvalidData) => continue,
                Err(_) if self.stopped() => return Ok(None),
                Err(e) => return Err(fail(Stage::Read, &e)),
            };

            if eof {
                if live {
                    return Err(SourceEvent::Error(StreamError::Closed));
                }
                // Забрати кадри, що лишилися в декодері.
                if decoder.send_eof().is_ok() {
                    while decoder.receive_frame(&mut frame).is_ok() {
                        self.deliver(
                            &frame,
                            &hw,
                            &mut sw_frame,
                            &mut converter,
                            time_base,
                            &mut pacer,
                        );
                    }
                }
                if !cfg.repeat {
                    return Ok(Some(SourceEvent::Ended));
                }
                deadline.arm(cfg.timeout);
                ictx.seek(0, ..).map_err(|e| fail(Stage::Read, &e))?;
                decoder.flush();
                pacer = Pacer::default();
                seen_key = false;
                continue;
            }

            if packet.stream() != video_index {
                continue;
            }
            // До першого ключового кадру декодеру нема від чого відштовхнутися.
            if !seen_key {
                if !packet.is_key() {
                    continue;
                }
                seen_key = true;
            }
            if decoder.send_packet(&packet).is_err() {
                self.stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            loop {
                match decoder.receive_frame(&mut frame) {
                    Ok(()) => {
                        self.deliver(
                            &frame,
                            &hw,
                            &mut sw_frame,
                            &mut converter,
                            time_base,
                            &mut pacer,
                        );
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
    ) {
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
                    return;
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
                return;
            }
        };
        if self.config.realtime {
            self.pace(pacer, out.pts);
            if self.stopped() {
                return;
            }
        }
        self.stats.frames.fetch_add(1, Ordering::Relaxed);
        self.slot.publish(out);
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
