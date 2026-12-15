//! Один потік заміру: підключення, читання, декодування, лічильники.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ffmpeg::media::Type;
use ffmpeg_next as ffmpeg;

use crate::args::Args;
use crate::stats::{Counters, Durations, Gop, Summary, rate};
use hikview_stream::hw;

/// Коди завершення: 0 — успіх, 1 — аргументи, 2 — підключення, 3 — помилка під час читання.
pub const EXIT_USAGE: u8 = 1;
pub const EXIT_CONNECT: u8 = 2;
pub const EXIT_STREAM: u8 = 3;

pub struct Failure {
    pub code: u8,
    pub message: String,
}

impl Failure {
    pub fn new(code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Стан потоку заміру, який читає головний потік для проміжної статистики.
#[derive(Default)]
pub struct Live {
    pub counters: Mutex<Counters>,
    /// Підключено і декодер готовий: почався замір.
    pub measuring: AtomicBool,
    /// Отримано перший кадр.
    pub decoding: AtomicBool,
    /// Потік заміру завершився (успішно чи з помилкою).
    pub done: AtomicBool,
}

impl Live {
    pub fn counters(&self) -> Counters {
        *self.counters.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct HwReport {
    pub device: String,
    pub hw_frames: u64,
    pub sw_fallback_frames: u64,
    pub transfer_errors: u64,
    pub transfer: Option<Summary>,
}

/// Медіачас архіву: PTS відеопакетів проти стінного часу.
pub struct MediaReport {
    /// Медіачас від першого до останнього відеопакета, с.
    pub media: f64,
    /// Стінний час між ними.
    pub wall: Duration,
    /// Найбільший стрибок PTS уперед між сусідніми пакетами, с.
    pub max_jump: f64,
    /// Стрибків PTS назад.
    pub back_jumps: u64,
    /// Абсолютний час початку з RTCP (мкс від 1970-01-01), якщо реєстратор його передав.
    pub realtime_start: Option<i64>,
    pub pause: Option<PauseReport>,
}

/// Результат RTSP PAUSE / PLAY.
pub struct PauseReport {
    pub pause: Result<(), String>,
    pub play: Result<(), String>,
    pub paused_for: Duration,
    /// PTS останнього пакета до паузи і першого після, с.
    pub pts_before: Option<f64>,
    pub pts_after: Option<f64>,
    /// Від PLAY до першого відеопакета.
    pub first_packet: Option<Duration>,
}

/// Підсумок одного потоку заміру.
pub struct Report {
    pub open_time: Duration,
    /// Від старту потоку заміру до першого кадру.
    pub first_frame: Option<Duration>,
    /// Кадрів за секунду від першого кадру до кінця.
    pub fps: f64,
    /// Тривалість заміру (від готовності декодера).
    pub elapsed: Duration,
    pub last_size: Option<(u32, u32, ffmpeg::format::Pixel)>,
    pub total: Counters,
    pub gop: Option<f64>,
    pub audio_packets: u64,
    pub decode: Option<Summary>,
    pub hw: Option<HwReport>,
    pub end_reason: &'static str,
    /// Помилка, через яку замір зупинився раніше ліміту.
    pub error: Option<String>,
    /// Лише для архіву (`--playback`).
    pub media: Option<MediaReport>,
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

fn open_options(args: &Args, source: &str) -> ffmpeg::Dictionary<'static> {
    let mut opts = ffmpeg::Dictionary::new();
    opts.set("probesize", &args.probesize.to_string());
    opts.set("analyzeduration", &args.analyzeduration.to_string());
    if is_rtsp(source) {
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
pub fn is_rtsp(source: &str) -> bool {
    let lower = source.get(..8).unwrap_or(source).to_ascii_lowercase();
    lower.starts_with("rtsp://") || lower.starts_with("rtsps://")
}

/// Замір одного джерела. `source` — уже з паролем; у вивід потрапляє лише маскований.
/// `prefix` додається до рядків виводу (порожній для одного потоку);
/// `verbose` — докладний опис потоків і декодера.
pub fn measure(
    source: &str,
    args: &Args,
    prefix: &str,
    verbose: bool,
    live: &Live,
) -> Result<Report, Failure> {
    let started = Instant::now();
    let deadline = Deadline::new();
    deadline.arm(args.timeout);
    let interrupt = {
        let deadline = Arc::clone(&deadline);
        move || deadline.expired()
    };
    let mut ictx = ffmpeg::format::input_with_interrupt_and_dictionary(
        source,
        interrupt,
        open_options(args, source),
    )
    .map_err(|e| {
        let reason = if deadline.expired() {
            format!("таймаут {} мс", args.timeout.as_millis())
        } else if e == ffmpeg::Error::InvalidData && is_rtsp(source) {
            // Так FFmpeg повідомляє про розрив з'єднання реєстратором, зокрема при
            // невірному або відсутньому паролі (DS-7108NI-Q1).
            format!("{e} (реєстратор розірвав з'єднання: перевірте логін і пароль HIK_PASS)")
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
    if verbose {
        println!(
            "{prefix}відкрито за {open_time:?}, контейнер: {}",
            ictx.format().name()
        );
    }

    let mut audio_streams = Vec::new();
    for stream in ictx.streams() {
        if verbose {
            describe_stream(&stream);
        }
        if stream.parameters().medium() == Type::Audio {
            audio_streams.push(stream.index());
        }
    }

    let video = ictx
        .streams()
        .best(Type::Video)
        .ok_or_else(|| Failure::new(EXIT_STREAM, "відеопотоку немає"))?;
    let video_index = video.index();
    let time_base = f64::from(video.time_base());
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
                eprintln!(
                    "{prefix}увага: апаратне декодування недоступне ({e}); програмне декодування"
                );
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
    let mode = hw
        .as_ref()
        .map(|h| format!("апаратне ({}, {})", h.device, h.pix_fmt_name()))
        .unwrap_or_else(|| "програмне".into());
    if verbose {
        println!(
            "{prefix}декодер: {}, потоків: {}, декодування: {mode}",
            decoder
                .codec()
                .map(|c| c.name().to_string())
                .unwrap_or_else(|| "?".into()),
            args.threads,
        );
    } else {
        println!(
            "{prefix}відкрито за {open_time:.0?}, {}x{}, декодування: {mode}",
            decoder.width(),
            decoder.height()
        );
    }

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
    live.measuring.store(true, Ordering::Relaxed);
    let mut end_reason = "досягнуто ліміту часу";
    let mut error = None;
    // Медіачас: перший і останній PTS (с) і стінний час першого відеопакета.
    let mut first_pts: Option<(f64, Instant)> = None;
    let mut last_pts: Option<(f64, Instant)> = None;
    // Медіачас і стінний час частин, що вже закінчились (до паузи): після PLAY FFmpeg
    // скидає відлік PTS (rtsp_read_play), тож частини рахуються окремо, без самої паузи.
    let mut media_done = 0f64;
    let mut wall_done = Duration::ZERO;
    let mut max_jump = 0f64;
    let mut back_jumps = 0u64;
    let mut pause: Option<PauseReport> = None;
    let mut resumed_at: Option<Instant> = None;

    loop {
        *live.counters.lock().unwrap_or_else(|e| e.into_inner()) = total;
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
        if let Some((at, duration)) = args.pause
            && pause.is_none()
            && measure_started.elapsed() >= at
        {
            // Крайній термін — на кожну команду: інакше під час довгої паузи спливає термін
            // попереднього читання, і FFmpeg не відправляє PLAY.
            deadline.arm(args.timeout);
            let paused = ictx.pause().map_err(|e| e.to_string());
            println!(
                "{prefix}[{:.1} с] RTSP PAUSE: {}",
                measure_started.elapsed().as_secs_f64(),
                match &paused {
                    Ok(()) => "прийнято".to_string(),
                    Err(e) => format!("помилка: {e}"),
                }
            );
            std::thread::sleep(duration);
            deadline.arm(args.timeout);
            let played = ictx.play().map_err(|e| e.to_string());
            println!(
                "{prefix}[{:.1} с] RTSP PLAY: {}",
                measure_started.elapsed().as_secs_f64(),
                match &played {
                    Ok(()) => "прийнято".to_string(),
                    Err(e) => format!("помилка: {e}"),
                }
            );
            resumed_at = Some(Instant::now());
            pause = Some(PauseReport {
                pause: paused,
                play: played,
                paused_for: duration,
                pts_before: last_pts.map(|(p, _)| p),
                pts_after: None,
                first_packet: None,
            });
            if let (Some((a, wa)), Some((b, wb))) = (first_pts, last_pts) {
                media_done += b - a;
                wall_done += wb - wa;
            }
            first_pts = None;
            last_pts = None;
        }

        deadline.arm(args.timeout);
        // Новий пакет на кожне читання: av_read_frame у FFmpeg 9.x (libavcodec < 64) не звільняє
        // буфер переданого пакета, а лише обнуляє вказівник на нього (ff_read_packet,
        // FF_API_INIT_PACKET), тож повторне використання одного пакета губить буфер на кожному
        // читанні. Старий пакет звільняє Drop (av_packet_unref).
        let mut packet = ffmpeg::Packet::empty();
        match packet.read(&mut ictx) {
            Ok(()) => {}
            Err(ffmpeg::Error::Eof) => {
                end_reason = "кінець потоку";
                // Live-джерело не має кінця: EOF означає, що реєстратор закрив з'єднання.
                // Архів закінчується на `endtime` — це не помилка.
                if args.playback {
                    end_reason = "кінець архіву";
                } else if is_rtsp(source) {
                    error = Some("реєстратор закрив з'єднання (кінець потоку)".to_string());
                }
                break;
            }
            Err(ffmpeg::Error::InvalidData) => {
                total.corrupt_packets += 1;
                continue;
            }
            Err(e) => {
                end_reason = "помилка читання";
                error = Some(if deadline.expired() {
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
        if args.playback
            && let Some(pts) = packet.pts()
        {
            let pts = pts as f64 * time_base;
            let now = Instant::now();
            if let Some((prev, _)) = last_pts {
                let jump = pts - prev;
                if jump < 0.0 {
                    back_jumps += 1;
                }
                if jump > max_jump {
                    max_jump = jump;
                }
                if (jump > 1.0 || jump < -1.0) && verbose {
                    println!(
                        "{prefix}[{:.1} с] стрибок PTS {jump:+.2} с (медіачас {:.1} с)",
                        measure_started.elapsed().as_secs_f64(),
                        pts - first_pts.map_or(pts, |(f, _)| f)
                    );
                }
            }
            if first_pts.is_none() {
                first_pts = Some((pts, now));
            }
            last_pts = Some((pts, now));
            if let (Some(p), Some(at)) = (pause.as_mut(), resumed_at.take()) {
                p.pts_after = Some(pts);
                p.first_packet = Some(at.elapsed());
            }
        }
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
            if first_frame.is_none() {
                first_frame = Some((started.elapsed(), Instant::now()));
                live.decoding.store(true, Ordering::Relaxed);
            }
        }
        // Пакети без кадру на виході (затримка декодера) у вибірку не потрапляють;
        // для потоків Hikvision без B-кадрів при 1 потоці декодера кадр виходить з кожного пакета.
        // Копіювання апаратного кадру в пам'ять міряється окремо.
        if produced {
            decode_times.push(t.elapsed().saturating_sub(transfer_in_packet));
        }
    }

    // Наприкінці файлу забрати кадри, що лишилися в декодері.
    if matches!(end_reason, "кінець потоку" | "кінець архіву") && decoder.send_eof().is_ok()
    {
        while decoder.receive_frame(&mut frame).is_ok() {
            total.frames += 1;
            let key = frame.is_key();
            if key {
                total.keyframes += 1;
            }
            gop.frame(key);
            if let Some(hw) = &hw {
                if hw.is_hw_frame(&frame) {
                    hw_frames += 1;
                } else {
                    sw_fallback_frames += 1;
                }
            }
        }
    }
    *live.counters.lock().unwrap_or_else(|e| e.into_inner()) = total;

    // Абсолютний час із першого RTCP SR (FFmpeg rtsp, `start_time_realtime`).
    // SAFETY: вказівник на живий AVFormatContext, поле лише читається.
    let realtime = unsafe { (*ictx.as_ptr()).start_time_realtime };
    let media = args.playback.then(|| MediaReport {
        media: media_done
            + match (first_pts, last_pts) {
                (Some((a, _)), Some((b, _))) => b - a,
                _ => 0.0,
            },
        wall: wall_done
            + match (first_pts, last_pts) {
                (Some((_, a)), Some((_, b))) => b - a,
                _ => Duration::ZERO,
            },
        max_jump,
        back_jumps,
        realtime_start: (realtime != ffmpeg::ffi::AV_NOPTS_VALUE && realtime > 0)
            .then_some(realtime),
        pause,
    });

    Ok(Report {
        open_time,
        first_frame: first_frame.map(|(t, _)| t),
        fps: first_frame.map_or(0.0, |(_, at)| rate(total.frames, at.elapsed())),
        elapsed: measure_started.elapsed(),
        last_size,
        total,
        gop: gop.average(),
        audio_packets,
        decode: decode_times.summary(),
        hw: hw.map(|h| HwReport {
            device: h.device,
            hw_frames,
            sw_fallback_frames,
            transfer_errors,
            transfer: transfer_times.summary(),
        }),
        end_reason,
        error,
        media,
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_rtsp_scheme() {
        assert!(is_rtsp("rtsp://h/x"));
        assert!(is_rtsp("RTSP://h/x"));
        assert!(is_rtsp("rtsps://h/x"));
        assert!(!is_rtsp("/tmp/rtsp.mp4"));
        assert!(!is_rtsp("http://h/x"));
        assert!(!is_rtsp("rts"));
    }
}
