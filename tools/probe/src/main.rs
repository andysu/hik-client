//! hikview-probe: консольна утиліта замірів RTSP → декодування → метрики (Фаза 1).
//!
//! Приклади:
//!   HIK_PASS=... hikview-probe --host 192.168.1.64 --user viewer --channel 1 --stream sub
//!   hikview-probe rtsp://viewer@192.168.1.64:554/Streaming/Channels/101 --seconds 30
//!   hikview-probe /шлях/до/запису.mp4 --seconds 0

mod args;
mod hw;
mod stats;

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ffmpeg::media::Type;
use ffmpeg_next as ffmpeg;
use hikview_core::rtsp;

use args::{Args, FfmpegLog, Parsed};
use stats::{Counters, Durations, Gop, kbps, rate};

/// Коди завершення: 0 — успіх, 1 — аргументи, 2 — підключення, 3 — помилка під час читання.
const EXIT_USAGE: u8 = 1;
const EXIT_CONNECT: u8 = 2;
const EXIT_STREAM: u8 = 3;

fn main() -> ExitCode {
    let args = match args::parse(std::env::args().skip(1)) {
        Ok(Parsed::Run(args)) => args,
        Ok(Parsed::Help) => {
            println!("{}", args::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::ListHwaccels) => {
            if let Err(e) = ffmpeg::init() {
                eprintln!("помилка: ініціалізація FFmpeg: {e}");
                return ExitCode::from(EXIT_CONNECT);
            }
            println!("апаратні пристрої FFmpeg: {:?}", hw::available());
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("помилка: {e}\n\n{}", args::USAGE);
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure { code, message }) => {
            eprintln!("помилка: {message}");
            ExitCode::from(code)
        }
    }
}

struct Failure {
    code: u8,
    message: String,
}

impl Failure {
    fn new(code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Крайній термін для блокуючих операцій FFmpeg: колбек переривання перевіряє його
/// під час підключення і кожного читання.
struct Deadline {
    base: Instant,
    /// Мілісекунди від `base`; `u64::MAX` — без терміну.
    at_ms: AtomicU64,
}

impl Deadline {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            base: Instant::now(),
            at_ms: AtomicU64::new(u64::MAX),
        })
    }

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

fn set_ffmpeg_log(level: FfmpegLog) {
    use ffmpeg::util::log::{Level, set_level};
    set_level(match level {
        FfmpegLog::Quiet => Level::Quiet,
        FfmpegLog::Error => Level::Error,
        FfmpegLog::Warning => Level::Warning,
        FfmpegLog::Info => Level::Info,
    });
}

fn open_options(args: &Args) -> ffmpeg::Dictionary<'static> {
    let mut opts = ffmpeg::Dictionary::new();
    opts.set("probesize", &args.probesize.to_string());
    opts.set("analyzeduration", &args.analyzeduration.to_string());
    if is_rtsp(&args.source) {
        opts.set("rtsp_transport", args.transport);
        // Таймаут операцій сокета, мкс.
        opts.set("timeout", &args.timeout.as_micros().to_string());
        // Без буфера FFmpeg викидає пакети, прочитані під час аналізу потоку
        // (libavformat/demux.c), разом із першим ключовим кадром.
        if args.nobuffer {
            opts.set("fflags", "nobuffer");
        }
        opts.set("max_delay", "0");
    }
    opts
}

/// Мережеве RTSP-джерело (live або архів), без урахування регістру схеми.
fn is_rtsp(source: &str) -> bool {
    let lower = source.get(..8).unwrap_or(source).to_ascii_lowercase();
    lower.starts_with("rtsp://") || lower.starts_with("rtsps://")
}

fn run(args: &Args) -> Result<(), Failure> {
    ffmpeg::init().map_err(|e| Failure::new(EXIT_CONNECT, format!("ініціалізація FFmpeg: {e}")))?;
    set_ffmpeg_log(args.ffmpeg_log);

    let source = match std::env::var("HIK_PASS") {
        Ok(password) if !password.is_empty() => {
            if is_rtsp(&args.source) && !rtsp::has_user(&args.source) {
                eprintln!(
                    "увага: HIK_PASS задано, але користувача не вказано (--user або user@ в URL); пароль не використовується"
                );
            }
            rtsp::with_password(&args.source, &password)
        }
        _ => args.source.clone(),
    };
    println!("джерело: {}", rtsp::mask_url(&source));

    let started = Instant::now();
    let deadline = Deadline::new();
    deadline.arm(args.timeout);
    let interrupt = {
        let deadline = Arc::clone(&deadline);
        move || deadline.expired()
    };
    let mut ictx =
        ffmpeg::format::input_with_interrupt_and_dictionary(&source, interrupt, open_options(args))
            .map_err(|e| {
                let reason = if deadline.expired() {
                    format!("таймаут {} мс", args.timeout.as_millis())
                } else {
                    e.to_string()
                };
                Failure::new(
                    EXIT_CONNECT,
                    format!(
                        "підключення не вдалося за {:?}: {reason}",
                        started.elapsed()
                    ),
                )
            })?;
    let open_time = started.elapsed();
    println!(
        "відкрито за {open_time:?}, контейнер: {}",
        ictx.format().name()
    );

    let mut audio_streams = Vec::new();
    for stream in ictx.streams() {
        describe_stream(&stream);
        if stream.parameters().medium() == Type::Audio {
            audio_streams.push(stream.index());
        }
    }

    let video = ictx
        .streams()
        .best(Type::Video)
        .ok_or_else(|| Failure::new(EXIT_STREAM, "відеопотоку немає"))?;
    let video_index = video.index();
    let mut ctx = ffmpeg::codec::context::Context::from_parameters(video.parameters())
        .map_err(|e| Failure::new(EXIT_STREAM, format!("параметри відеопотоку: {e}")))?;
    if args.threads > 1 {
        ctx.set_threading(ffmpeg::threading::Config {
            kind: ffmpeg::threading::Type::Frame,
            count: args.threads,
        });
    }
    let hw = match args.hwaccel.as_deref() {
        Some(wanted) => match hw::attach(&mut ctx, wanted) {
            Ok(hw) => Some(hw),
            Err(e) => {
                eprintln!("увага: апаратне декодування недоступне ({e}); програмне декодування");
                None
            }
        },
        None => None,
    };
    let mut decoder = ctx
        .decoder()
        .video()
        .map_err(|e| Failure::new(EXIT_STREAM, format!("декодер: {e}")))?;
    let mut frame = ffmpeg::frame::Video::empty();
    let mut sw_frame = ffmpeg::frame::Video::empty();
    println!(
        "декодер: {}, потоків: {}, декодування: {}",
        decoder
            .codec()
            .map(|c| c.name().to_string())
            .unwrap_or_else(|| "?".into()),
        args.threads,
        hw.as_ref()
            .map(|h| format!("апаратне ({}, {})", h.device, h.pix_fmt_name()))
            .unwrap_or_else(|| "програмне".into())
    );

    let mut total = Counters::default();
    let mut audio_packets = 0u64;
    let mut seen_key = false;
    // Час від старту до першого кадру і момент його появи (для к/с без очікування ключового кадру).
    let mut first_frame: Option<(Duration, Instant)> = None;
    let mut decode_times = Durations::default();
    // Апаратне декодування: копіювання кадрів у пам'ять і кадри, що прийшли програмними.
    let mut transfer_times = Durations::default();
    let mut hw_frames = 0u64;
    let mut sw_fallback_frames = 0u64;
    let mut transfer_errors = 0u64;
    let mut gop = Gop::default();
    let mut last_size = None;
    let measure_started = Instant::now();
    let mut last_report = (Instant::now(), total);
    let mut packet = ffmpeg::Packet::empty();
    let mut end_reason = "досягнуто ліміту часу";
    let mut stream_error = None;

    loop {
        if args
            .duration
            .is_some_and(|d| measure_started.elapsed() >= d)
        {
            break;
        }
        if args.max_frames.is_some_and(|n| total.frames >= n) {
            end_reason = "досягнуто ліміту кадрів";
            break;
        }
        if let Some(interval) = args.interval
            && last_report.0.elapsed() >= interval
        {
            print_interval(measure_started, &last_report, &total);
            last_report = (Instant::now(), total);
        }

        deadline.arm(args.timeout);
        match packet.read(&mut ictx) {
            Ok(()) => {}
            Err(ffmpeg::Error::Eof) => {
                end_reason = "кінець потоку";
                // Live-джерело не має кінця: EOF означає, що реєстратор закрив з'єднання.
                if is_rtsp(&args.source) {
                    stream_error = Some("реєстратор закрив з'єднання (кінець потоку)".to_string());
                }
                break;
            }
            Err(ffmpeg::Error::InvalidData) => {
                total.corrupt_packets += 1;
                continue;
            }
            Err(e) => {
                end_reason = "помилка читання";
                stream_error = Some(if deadline.expired() {
                    format!("немає даних довше {} мс", args.timeout.as_millis())
                } else {
                    e.to_string()
                });
                break;
            }
        }

        let index = packet.stream();
        if index != video_index {
            if audio_streams.contains(&index) {
                audio_packets += 1;
            }
            continue;
        }
        total.packets += 1;
        total.bytes += packet.size() as u64;
        if packet.is_corrupt() {
            total.corrupt_packets += 1;
        }
        // До першого ключового кадру декодеру нема від чого відштовхнутися:
        // такі пакети лише засмічують журнал помилками посилань.
        if !seen_key {
            if packet.is_key() {
                seen_key = true;
            } else {
                total.skipped_before_key += 1;
                continue;
            }
        }

        let t = Instant::now();
        let mut transfer_in_packet = Duration::ZERO;
        if decoder.send_packet(&packet).is_err() {
            total.decode_errors += 1;
            continue;
        }
        let mut produced = false;
        loop {
            match decoder.receive_frame(&mut frame) {
                Ok(()) => {}
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => break,
                Err(ffmpeg::Error::Eof) => break,
                Err(_) => {
                    total.decode_errors += 1;
                    break;
                }
            }
            produced = true;
            total.frames += 1;
            let key = frame.is_key();
            if key {
                total.keyframes += 1;
            }
            gop.frame(key);
            let mut out = &frame;
            if let Some(hw) = &hw {
                if hw.is_hw_frame(&frame) {
                    hw_frames += 1;
                    let tt = Instant::now();
                    match hw.transfer(&frame, &mut sw_frame) {
                        Ok(()) => {
                            let d = tt.elapsed();
                            transfer_times.push(d);
                            transfer_in_packet += d;
                            out = &sw_frame;
                        }
                        Err(_) => transfer_errors += 1,
                    }
                } else {
                    sw_fallback_frames += 1;
                }
            }
            last_size = Some((out.width(), out.height(), out.format()));
            first_frame.get_or_insert_with(|| (started.elapsed(), Instant::now()));
        }
        // Пакети без кадру на виході (затримка декодера) у вибірку не потрапляють;
        // для потоків Hikvision без B-кадрів при 1 потоці декодера кадр виходить з кожного пакета.
        // Копіювання апаратного кадру в пам'ять міряється окремо.
        if produced {
            decode_times.push(t.elapsed().saturating_sub(transfer_in_packet));
        }
    }

    // Наприкінці файлу забрати кадри, що лишилися в декодері.
    if end_reason == "кінець потоку" && decoder.send_eof().is_ok() {
        while decoder.receive_frame(&mut frame).is_ok() {
            total.frames += 1;
            let key = frame.is_key();
            if key {
                total.keyframes += 1;
            }
            gop.frame(key);
        }
    }

    let elapsed = measure_started.elapsed();
    println!();
    println!("підсумок ({end_reason}, {elapsed:.1?}):");
    println!("  підключення: {open_time:?}");
    match first_frame {
        Some((t, _)) => println!("  перший кадр через: {t:?} від старту"),
        None => println!("  перший кадр: не отримано"),
    }
    if let Some((w, h, format)) = last_size {
        println!("  кадр: {w}x{h}, {format:?}");
    }
    println!(
        "  кадрів: {}, {:.1} к/с від першого кадру; ключових: {}{}",
        total.frames,
        first_frame.map_or(0.0, |(_, at)| rate(total.frames, at.elapsed())),
        total.keyframes,
        gop.average()
            .map(|g| format!(", GOP у середньому {g:.1} кадрів"))
            .unwrap_or_default()
    );
    println!(
        "  відеопакетів: {}, {:.0} кбіт/с; пропущено до ключового кадру: {}; аудіопакетів: {audio_packets}",
        total.packets,
        kbps(total.bytes, elapsed),
        total.skipped_before_key
    );
    println!(
        "  помилок: декодування {}, пошкоджених пакетів {}",
        total.decode_errors, total.corrupt_packets
    );
    if let Some(s) = decode_times.summary() {
        println!(
            "  час декодування пакета: середній {:?}, p95 {:?}, макс {:?} ({} вимірів)",
            s.avg, s.p95, s.max, s.count
        );
        if args.threads > 1 {
            println!(
                "  увага: при --threads > 1 декодер працює в окремих потоках, цей час не є вартістю декодування"
            );
        }
    }
    if let Some(hw) = &hw {
        println!(
            "  апаратне декодування ({}): апаратних кадрів {hw_frames}, програмних (відкат декодера) {sw_fallback_frames}, помилок копіювання {transfer_errors}",
            hw.device
        );
        if let Some(s) = transfer_times.summary() {
            println!(
                "  копіювання кадру в пам'ять: середнє {:?}, p95 {:?}, макс {:?}",
                s.avg, s.p95, s.max
            );
        }
        if hw_frames == 0 && total.frames > 0 {
            println!("  увага: декодер не видав жодного апаратного кадру");
        }
    }

    match stream_error {
        Some(e) => Err(Failure::new(EXIT_STREAM, e)),
        None => Ok(()),
    }
}

fn describe_stream(stream: &ffmpeg::format::stream::Stream<'_>) {
    let params = stream.parameters();
    let codec = ffmpeg::decoder::find(params.id())
        .map(|c| c.name().to_string())
        .unwrap_or_else(|| format!("{:?} (декодера немає)", params.id()));
    let Ok(ctx) = ffmpeg::codec::context::Context::from_parameters(params) else {
        println!("#{}: {codec}", stream.index());
        return;
    };
    match ctx.medium() {
        Type::Video => match ctx.decoder().video() {
            Ok(dec) => {
                let fps = stream.avg_frame_rate();
                println!(
                    "#{} відео: {codec}, профіль {:?}, {}x{}, {:?}, {}/{} к/с, бітрейт у SDP {}",
                    stream.index(),
                    dec.profile(),
                    dec.width(),
                    dec.height(),
                    dec.format(),
                    fps.numerator(),
                    fps.denominator(),
                    dec.bit_rate()
                );
            }
            Err(e) => println!("#{} відео: {codec} ({e})", stream.index()),
        },
        Type::Audio => match ctx.decoder().audio() {
            Ok(dec) => println!(
                "#{} аудіо: {codec}, {} Гц, каналів {}",
                stream.index(),
                dec.rate(),
                dec.channels()
            ),
            Err(e) => println!("#{} аудіо: {codec} ({e})", stream.index()),
        },
        other => println!("#{} {other:?}: {codec}", stream.index()),
    }
}

fn print_interval(start: Instant, last: &(Instant, Counters), now: &Counters) {
    let window = last.0.elapsed();
    let frames = now.frames - last.1.frames;
    let bytes = now.bytes - last.1.bytes;
    println!(
        "[{:6.1} с] кадрів {:6} (+{frames}, {:5.1} к/с), ключових {:4}, {:6.0} кбіт/с, помилок {}",
        start.elapsed().as_secs_f64(),
        now.frames,
        rate(frames, window),
        now.keyframes,
        kbps(bytes, window),
        now.decode_errors + now.corrupt_packets
    );
}
