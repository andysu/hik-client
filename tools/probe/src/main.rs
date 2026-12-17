//! hikview-probe: консольна утиліта замірів RTSP → декодування → метрики (Фаза 1).
//!
//! Приклади:
//!   HIK_PASS=... hikview-probe --host 192.168.1.64 --user viewer --channel 1 --stream sub
//!   HIK_PASS=... hikview-probe --host 192.168.1.64 --user viewer --channels 1-4 --streams 8
//!   hikview-probe rtsp://viewer@192.168.1.64:554/Streaming/Channels/101 --seconds 30
//!   hikview-probe /шлях/до/запису.mp4 --seconds 0

mod args;
mod res;
mod stats;
mod worker;

use hikview_core::time::RecTime;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use ffmpeg_next as ffmpeg;
use hikview_core::rtsp;
use hikview_stream::hw;

use args::{Args, FfmpegLog, Parsed};
use stats::{Counters, kbps, rate};
use worker::{EXIT_CONNECT, EXIT_STREAM, EXIT_USAGE, Failure, Live, Report};

/// Період, з яким головний потік перевіряє потоки заміру.
const TICK: Duration = Duration::from_millis(100);
/// Період заміру ресурсів процесу.
const SAMPLE: Duration = Duration::from_secs(1);

fn main() -> ExitCode {
    if matches!(std::env::args().nth(1).as_deref(), Some("--version" | "-V")) {
        println!(
            "{}, FFmpeg {}",
            hikview_core::version::describe("hikview-probe"),
            hikview_stream::ffmpeg_version()
        );
        return ExitCode::SUCCESS;
    }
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

fn set_ffmpeg_log(level: FfmpegLog) {
    use ffmpeg::util::log::{Level, set_level};
    set_level(match level {
        FfmpegLog::Quiet => Level::Quiet,
        FfmpegLog::Error => Level::Error,
        FfmpegLog::Warning => Level::Warning,
        FfmpegLog::Info => Level::Info,
        FfmpegLog::Trace => Level::Trace,
    });
}

/// Короткий підпис джерела для багатопотокового виводу: шлях без адреси і облікових даних.
fn label(source: &str) -> String {
    match source.split_once("://") {
        Some((_, rest)) => rest
            .find('/')
            .map(|i| rest[i..].to_string())
            .unwrap_or_else(|| rtsp::mask_url(source)),
        None => source.rsplit('/').next().unwrap_or(source).to_string(),
    }
}

fn run(args: &Args) -> Result<(), Failure> {
    ffmpeg::init().map_err(|e| Failure::new(EXIT_CONNECT, format!("ініціалізація FFmpeg: {e}")))?;
    set_ffmpeg_log(args.ffmpeg_log);

    let password = std::env::var("HIK_PASS").ok().filter(|p| !p.is_empty());
    if password.is_some()
        && args
            .sources
            .iter()
            .any(|s| worker::is_rtsp(s) && !rtsp::has_user(s))
    {
        eprintln!(
            "увага: HIK_PASS задано, але користувача не вказано (--user або user@ в URL); пароль не використовується"
        );
    }
    if password.is_none()
        && args
            .sources
            .iter()
            .any(|s| worker::is_rtsp(s) && rtsp::has_user(s))
    {
        eprintln!(
            "увага: HIK_PASS не задано, підключення без пароля; задайте його: read -rs HIK_PASS && export HIK_PASS"
        );
    }
    let single = args.streams == 1;
    if args.streams < args.sources.len() {
        eprintln!(
            "увага: --streams {} менше за кількість джерел ({}), використано лише перші {}",
            args.streams,
            args.sources.len(),
            args.streams
        );
    }
    if single {
        println!("джерело: {}", rtsp::mask_url(&args.sources[0]));
    } else {
        println!(
            "потоків заміру: {}, джерела по колу: {}",
            args.streams,
            args.sources
                .iter()
                .map(|s| rtsp::mask_url(s))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    // Запуск потоків заміру.
    let lives: Vec<Arc<Live>> = (0..args.streams).map(|_| Arc::default()).collect();
    let labels: Vec<String> = (0..args.streams)
        .map(|i| label(&args.sources[i % args.sources.len()]))
        .collect();
    let usage_start = res::sample();
    let run_started = Instant::now();
    let mut handles = Vec::with_capacity(args.streams);
    for (i, live) in lives.iter().enumerate() {
        let plain = &args.sources[i % args.sources.len()];
        let source = match &password {
            Some(p) => rtsp::with_password(plain, p),
            None => plain.clone(),
        };
        let live = Arc::clone(live);
        let args = args.clone();
        let prefix = if single {
            String::new()
        } else {
            format!("[{}] {}: ", i + 1, labels[i])
        };
        let handle = thread::Builder::new()
            .name(format!("probe-{}", i + 1))
            .spawn(move || {
                // `done` ставиться і при паніці в заміри, інакше головний потік чекав би вічно.
                let _done = DoneOnDrop(Arc::clone(&live));
                worker::measure(&source, &args, &prefix, single, &live)
            })
            .map_err(|e| Failure::new(EXIT_STREAM, format!("потік заміру не запущено: {e}")))?;
        handles.push(handle);
    }

    // Проміжна статистика і ресурси процесу.
    let mut monitor = Monitor::new(usage_start);
    let mut interval_start: Option<Instant> = None;
    let mut last_report = (Instant::now(), Counters::default(), usage_start);
    loop {
        thread::sleep(TICK);
        let all_done = lives.iter().all(|l| l.done.load(Ordering::Relaxed));
        monitor.tick(&lives);
        if interval_start.is_none() && lives.iter().any(|l| l.measuring.load(Ordering::Relaxed)) {
            let now = Instant::now();
            interval_start = Some(now);
            last_report = (now, sum(&lives), res::sample());
        }
        if let (Some(start), Some(interval)) = (interval_start, args.interval)
            && !all_done
            && last_report.0.elapsed() >= interval
        {
            let now = (Instant::now(), sum(&lives), res::sample());
            let streams = if single {
                None
            } else {
                let active = lives
                    .iter()
                    .filter(|l| {
                        l.measuring.load(Ordering::Relaxed) && !l.done.load(Ordering::Relaxed)
                    })
                    .count();
                Some((active, args.streams))
            };
            print_interval(start, &last_report, &now, streams);
            last_report = now;
        }
        if all_done {
            break;
        }
    }
    let usage_end = res::sample();
    let end_at = Instant::now();
    let wall = end_at - run_started;

    let results: Vec<Result<Report, Failure>> = handles
        .into_iter()
        .map(|h| {
            h.join().unwrap_or_else(|_| {
                Err(Failure::new(
                    EXIT_STREAM,
                    "потік заміру аварійно завершився",
                ))
            })
        })
        .collect();

    if single {
        // Якщо не вдалося навіть підключитися, підсумку і ресурсів немає: лише помилка.
        if let Ok(report) = &results[0] {
            println!();
            print_report(report, args);
            monitor.print(&usage_end, end_at, wall);
        }
    } else {
        println!();
        print_reports(&results, &labels, args);
        monitor.print(&usage_end, end_at, wall);
    }

    // Код завершення: перша помилка (підключення або потоку).
    let failed: Vec<(u8, String)> = results
        .into_iter()
        .filter_map(|r| match r {
            Err(f) => Some((f.code, f.message)),
            Ok(Report { error: Some(e), .. }) => Some((EXIT_STREAM, e)),
            Ok(_) => None,
        })
        .collect();
    match failed.first() {
        None => Ok(()),
        Some((code, message)) if single => Err(Failure::new(*code, message.clone())),
        Some((code, _)) => Err(Failure::new(
            *code,
            format!(
                "{} з {} потоків завершились з помилкою",
                failed.len(),
                args.streams
            ),
        )),
    }
}

fn sum(lives: &[Arc<Live>]) -> Counters {
    lives.iter().fold(Counters::default(), |mut acc, l| {
        let c = l.counters();
        acc.packets += c.packets;
        acc.bytes += c.bytes;
        acc.skipped_before_key += c.skipped_before_key;
        acc.corrupt_packets += c.corrupt_packets;
        acc.frames += c.frames;
        acc.keyframes += c.keyframes;
        acc.decode_errors += c.decode_errors;
        acc
    })
}

/// Позначає потік заміру завершеним при виході з нього, зокрема через паніку.
struct DoneOnDrop(Arc<Live>);

impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        self.0.done.store(true, Ordering::Relaxed);
    }
}

/// Ресурси процесу за весь запуск і в усталеному режимі: від моменту, коли декодують
/// усі потоки, до завершення першого з них.
struct Monitor {
    start: res::Usage,
    /// Початок усталеного режиму: момент, ресурси і скільки потоків уже завершилось тоді
    /// (ті, що не підключились).
    steady: Option<(Instant, res::Usage, usize)>,
    /// Кінець усталеного режиму: перший потік, що декодував, завершився.
    steady_end: Option<(Instant, res::Usage)>,
    max_threads: u64,
}

impl Monitor {
    fn new(start: res::Usage) -> Self {
        Self {
            start,
            steady: None,
            steady_end: None,
            max_threads: start.threads.unwrap_or(0),
        }
    }

    fn tick(&mut self, lives: &[Arc<Live>]) {
        let done = lives
            .iter()
            .filter(|l| l.done.load(Ordering::Relaxed))
            .count();
        match self.steady {
            None if lives.iter().any(|l| l.decoding.load(Ordering::Relaxed))
                && lives.iter().all(|l| {
                    l.decoding.load(Ordering::Relaxed) || l.done.load(Ordering::Relaxed)
                }) =>
            {
                self.steady = Some((Instant::now(), res::sample(), done));
            }
            Some((_, _, done_at_start)) if self.steady_end.is_none() && done > done_at_start => {
                self.steady_end = Some((Instant::now(), res::sample()));
            }
            _ => {}
        }
        // Потоки ОС рахуються на кожному такті: короткі запуски теж мають показати максимум.
        let now = res::sample();
        self.max_threads = self.max_threads.max(now.threads.unwrap_or(0));
    }

    fn print(&self, end: &res::Usage, end_at: Instant, wall: Duration) {
        let cores = thread::available_parallelism().map_or(0, |n| n.get());
        let (steady_end_at, steady_end) = self
            .steady_end
            .as_ref()
            .map_or((end_at, end), |(at, usage)| (*at, usage));
        let (cpu, window) = match &self.steady {
            Some((at, usage, _)) if steady_end_at.duration_since(*at) >= SAMPLE => {
                let span = steady_end_at.duration_since(*at);
                (
                    res::cpu_percent(usage, steady_end, span),
                    format!("усталений режим {:.0} с", span.as_secs_f64()),
                )
            }
            _ => (
                res::cpu_percent(&self.start, end, wall),
                format!("весь запуск {:.0} с", wall.as_secs_f64()),
            ),
        };
        println!(
            "  процес: CPU {cpu:.1}% одного ядра ({window}; логічних ядер {cores}), процесорного часу {:.1?}",
            end.cpu.saturating_sub(self.start.cpu)
        );
        println!(
            "  пам'ять: RSS наприкінці {}, пік {}; потоків ОС {} (макс {})",
            megabytes(end.rss),
            megabytes(end.peak_rss),
            end.threads.map_or("?".into(), |t| t.to_string()),
            self.max_threads.max(end.threads.unwrap_or(0))
        );
    }
}

fn megabytes(bytes: Option<u64>) -> String {
    bytes.map_or("?".into(), |b| format!("{:.0} МБ", res::megabytes(b)))
}

/// Проміжний рядок: кадри, бітрейт, помилки, ресурси процесу.
/// `streams` — (активних, усього) для багатопотокового режиму.
fn print_interval(
    start: Instant,
    last: &(Instant, Counters, res::Usage),
    now: &(Instant, Counters, res::Usage),
    streams: Option<(usize, usize)>,
) {
    let window = now.0 - last.0;
    let frames = now.1.frames - last.1.frames;
    let bytes = now.1.bytes - last.1.bytes;
    let head = match streams {
        Some((active, total)) => format!("активних {active}/{total}, "),
        None => String::new(),
    };
    let keys = match streams {
        Some(_) => String::new(),
        None => format!(", ключових {:4}", now.1.keyframes),
    };
    println!(
        "[{:6.1} с] {head}кадрів {:6} (+{frames}, {:5.1} к/с){keys}, {:6.0} кбіт/с, помилок {} | CPU {:5.1}%, RSS {}, потоків ОС {}",
        (now.0 - start).as_secs_f64(),
        now.1.frames,
        rate(frames, window),
        kbps(bytes, window),
        now.1.decode_errors + now.1.corrupt_packets,
        res::cpu_percent(&last.2, &now.2, window),
        megabytes(now.2.rss),
        now.2.threads.map_or("?".into(), |t| t.to_string()),
    );
}

/// Докладний підсумок одного потоку.
fn print_report(r: &Report, args: &Args) {
    println!("підсумок ({}, {:.1?}):", r.end_reason, r.elapsed);
    println!("  підключення: {:?}", r.open_time);
    match r.first_frame {
        Some(t) => println!("  перший кадр через: {t:?} від старту"),
        None => println!("  перший кадр: не отримано"),
    }
    if let Some((w, h, format)) = r.last_size {
        println!("  кадр: {w}x{h}, {format:?}");
    }
    println!(
        "  кадрів: {}, {:.1} к/с від першого кадру; ключових: {}{}",
        r.total.frames,
        r.fps,
        r.total.keyframes,
        r.gop
            .map(|g| format!(", GOP у середньому {g:.1} кадрів"))
            .unwrap_or_default()
    );
    println!(
        "  відеопакетів: {}, {:.0} кбіт/с; пропущено до ключового кадру: {}; аудіопакетів: {}",
        r.total.packets,
        kbps(r.total.bytes, r.elapsed),
        r.total.skipped_before_key,
        r.audio_packets
    );
    println!(
        "  помилок: декодування {}, пошкоджених пакетів {}",
        r.total.decode_errors, r.total.corrupt_packets
    );
    if let Some(s) = &r.decode {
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
    if let Some(m) = &r.media {
        let wall = m.wall.as_secs_f64();
        println!(
            "  архів: медіачас {:.1} с за {:.1} с стінного часу (темп x{:.2}); найбільший стрибок PTS {:.2} с, назад {}",
            m.media,
            wall,
            if wall > 0.0 { m.media / wall } else { 0.0 },
            m.max_jump,
            m.back_jumps
        );
        match m.realtime_start {
            Some(us) => println!(
                "  абсолютний час початку з RTCP: {} (як передав реєстратор, без поясу)",
                RecTime::from_seconds(us.div_euclid(1_000_000))
            ),
            None => println!("  абсолютний час з RTCP: немає"),
        }
        if let Some(p) = &m.pause {
            let res = |r: &Result<(), String>| match r {
                Ok(()) => "прийнято".to_string(),
                Err(e) => format!("помилка: {e}"),
            };
            println!(
                "  пауза {:.0} с: PAUSE {}, PLAY {}; PTS до {}, після {} (різниця {}); перший пакет після PLAY через {}",
                p.paused_for.as_secs_f64(),
                res(&p.pause),
                res(&p.play),
                p.pts_before.map_or("—".into(), |v| format!("{v:.2}")),
                p.pts_after.map_or("—".into(), |v| format!("{v:.2}")),
                match (p.pts_before, p.pts_after) {
                    (Some(a), Some(b)) => format!("{:+.2} с", b - a),
                    _ => "—".into(),
                },
                p.first_packet.map_or("—".into(), |d| format!("{d:.0?}"))
            );
        }
    }
    if let Some(hw) = &r.hw {
        println!(
            "  апаратне декодування ({}): апаратних кадрів {}, програмних (відкат декодера) {}, помилок копіювання {}",
            hw.device, hw.hw_frames, hw.sw_fallback_frames, hw.transfer_errors
        );
        if let Some(s) = &hw.transfer {
            println!(
                "  копіювання кадру в пам'ять: середнє {:?}, p95 {:?}, макс {:?}",
                s.avg, s.p95, s.max
            );
        }
        if hw.hw_frames == 0 && r.total.frames > 0 {
            println!("  увага: декодер не видав жодного апаратного кадру");
        }
    }
}

/// Підсумок кількох потоків: рядок на потік і разом.
fn print_reports(results: &[Result<Report, Failure>], labels: &[String], args: &Args) {
    println!("підсумок по потоках:");
    let mut total = Counters::default();
    let mut fps = 0.0;
    let mut bitrate = 0.0;
    let mut ok = 0;
    let (mut hw_frames, mut hw_streams) = (0u64, 0usize);
    for (i, (result, label)) in results.iter().zip(labels).enumerate() {
        match result {
            Ok(r) => {
                ok += 1;
                total.frames += r.total.frames;
                total.decode_errors += r.total.decode_errors;
                total.corrupt_packets += r.total.corrupt_packets;
                fps += r.fps;
                bitrate += kbps(r.total.bytes, r.elapsed);
                if let Some(hw) = &r.hw {
                    hw_streams += 1;
                    hw_frames += hw.hw_frames;
                }
                let decode = r
                    .decode
                    .as_ref()
                    .map(|s| format!(", декодування {:.1?}/{:.1?} (сер./p95)", s.avg, s.p95))
                    .unwrap_or_default();
                let size = r
                    .last_size
                    .map(|(w, h, _)| format!(", {w}x{h}"))
                    .unwrap_or_default();
                println!(
                    "  [{}] {label}: кадрів {}, {:.1} к/с, перший кадр {}{size}{decode}, помилок {}{}",
                    i + 1,
                    r.total.frames,
                    r.fps,
                    r.first_frame
                        .map_or("—".into(), |t| format!("{:.2} с", t.as_secs_f64())),
                    r.total.decode_errors + r.total.corrupt_packets,
                    r.error
                        .as_ref()
                        .map(|e| format!(" — {e}"))
                        .unwrap_or_default()
                );
            }
            Err(f) => println!("  [{}] {label}: {}", i + 1, f.message),
        }
    }
    println!(
        "  разом: потоків {} (працювало {ok}), кадрів {}, {:.1} к/с, {:.0} кбіт/с, помилок {}",
        args.streams,
        total.frames,
        fps,
        bitrate,
        total.decode_errors + total.corrupt_packets
    );
    if args.hwaccel.is_some() {
        println!(
            "  апаратне декодування: у {hw_streams} з {ok} потоків, апаратних кадрів {hw_frames} з {}",
            total.frames
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_labels() {
        assert_eq!(
            label("rtsp://u:p@10.0.0.1:554/Streaming/Channels/102"),
            "/Streaming/Channels/102"
        );
        assert_eq!(label("rtsp://10.0.0.1"), "rtsp://10.0.0.1");
        assert_eq!(label("/tmp/a/test.mp4"), "test.mp4");
    }
}
