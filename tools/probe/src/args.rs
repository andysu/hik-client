//! Аргументи командного рядка `hikview-probe`.

use std::time::Duration;

use hikview_core::rtsp::{self, StreamKind};
use hikview_core::time::RecTime;

pub const USAGE: &str = "\
hikview-probe: RTSP → декодування → метрики

Використання:
  hikview-probe --version   (версія, коміт, платформа і FFmpeg)
  hikview-probe <URL або файл> [<URL або файл>...] [опції]
  hikview-probe --host IP [--port 554] [--user USER] [--channel 1 | --channels 1-4,7]
                [--stream sub|main] [опції]
  hikview-probe --host IP [--user USER] [--channel 1] --playback ЧАС [--to ЧАС] [опції]

Пароль передається змінною середовища HIK_PASS (у URL вказуйте лише користувача).

Опції:
  --seconds N         тривалість заміру, с (за замовчуванням 10; 0 — без обмеження)
  --frames N          зупинитися після N декодованих кадрів (0 — без обмеження)
  --streams N         паралельних потоків заміру (за замовчуванням — кількість джерел);
                      джерела (URL або канали) розподіляються по колу
  --threads N         потоків декодера (за замовчуванням 1)
  --hwaccel NAME      апаратне декодування: auto або пристрій FFmpeg (videotoolbox,
                      vaapi, d3d11va, cuda...); за помилки — відкат на програмне
  --list-hwaccels     показати апаратні пристрої, з якими зібрано FFmpeg
  --transport T       транспорт RTSP: tcp або udp (за замовчуванням tcp)
  --timeout-ms N      таймаут підключення і читання, мс (за замовчуванням 5000)
  --probesize N       байтів для аналізу потоку (за замовчуванням 65536)
  --analyzeduration N тривалість аналізу потоку, мкс (за замовчуванням 500000)
  --nobuffer          fflags=nobuffer: не буферизувати пакети аналізу потоку (перший
                      ключовий кадр при цьому губиться, перший кадр — на GOP пізніше)
  --playback ЧАС      архів (основний потік, трек N01) з моменту ЧАС у часі реєстратора
                      (YYYY-MM-DDTHH:MM:SS); лише з --host і одним каналом
  --to ЧАС            кінець архіву (за замовчуванням — кінець доби)
  --pause-at N        через N с заміру поставити потік на паузу (RTSP PAUSE)
  --pause-for N       тривалість паузи, с (за замовчуванням 5)
  --interval N        період проміжної статистики, с (за замовчуванням 1; 0 — вимкнути)
  --ffmpeg-log LEVEL  журнал FFmpeg: quiet, error, warning, info, trace (за замовчуванням
                      warning; trace показує і заголовки RTSP, зокрема Authorization)
  -h, --help          ця довідка";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfmpegLog {
    Quiet,
    Error,
    Warning,
    Info,
    /// Рівень `trace`: зокрема рядки відповідей RTSP (`line='…'`).
    Trace,
}

#[derive(Debug, Clone)]
pub struct Args {
    /// URL або шляхи без пароля (пароль додається з HIK_PASS під час відкриття).
    pub sources: Vec<String>,
    /// Кількість паралельних потоків заміру; потік `i` бере `sources[i % sources.len()]`.
    pub streams: usize,
    pub duration: Option<Duration>,
    pub max_frames: Option<u64>,
    pub threads: usize,
    /// Апаратний пристрій FFmpeg або `auto`; `None` — програмне декодування.
    pub hwaccel: Option<String>,
    /// Транспорт RTSP: `tcp` або `udp`.
    pub transport: &'static str,
    pub timeout: Duration,
    pub probesize: u64,
    pub analyzeduration: u64,
    /// Передати FFmpeg `fflags=nobuffer`.
    pub nobuffer: bool,
    pub interval: Option<Duration>,
    pub ffmpeg_log: FfmpegLog,
    /// Джерело — архів: показувати медіачас і стрибки PTS.
    pub playback: bool,
    /// Пауза RTSP: через скільки після початку заміру і на скільки.
    pub pause: Option<(Duration, Duration)>,
}

/// Результат розбору: аргументи або запит довідки.
pub enum Parsed {
    Run(Args),
    Help,
    ListHwaccels,
}

pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Parsed, String> {
    let mut urls = Vec::new();
    let mut host = None;
    let mut channels: Option<Vec<u32>> = None;
    let mut streams: Option<usize> = None;
    let mut port: u16 = 554;
    let mut user = None;
    let mut channel: u32 = 1;
    let mut kind = StreamKind::Sub;
    let mut seconds: u64 = 10;
    let mut frames: u64 = 0;
    let mut threads: usize = 1;
    let mut hwaccel = None;
    let mut transport = "tcp";
    let mut timeout_ms: u64 = 5000;
    let mut probesize: u64 = 65_536;
    let mut analyzeduration: u64 = 500_000;
    let mut interval: u64 = 1;
    let mut nobuffer = false;
    let mut ffmpeg_log = FfmpegLog::Warning;
    let mut playback: Option<RecTime> = None;
    let mut playback_to: Option<RecTime> = None;
    let mut pause_at: Option<u64> = None;
    let mut pause_for: u64 = 5;
    let time = |v: String, name: &str| {
        RecTime::parse(&v).ok_or_else(|| format!("{name}: очікується YYYY-MM-DDTHH:MM:SS"))
    };

    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} потребує значення"));
        match arg.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "--list-hwaccels" => return Ok(Parsed::ListHwaccels),
            "--hwaccel" => hwaccel = Some(value("--hwaccel")?),
            "--host" => host = Some(value("--host")?),
            "--port" => port = number(&value("--port")?, "--port")?,
            "--user" => user = Some(value("--user")?),
            "--channel" => channel = number(&value("--channel")?, "--channel")?,
            "--channels" => channels = Some(channel_list(&value("--channels")?)?),
            "--streams" => streams = Some(number(&value("--streams")?, "--streams")?),
            "--stream" => kind = value("--stream")?.parse()?,
            "--seconds" => seconds = number(&value("--seconds")?, "--seconds")?,
            "--frames" => frames = number(&value("--frames")?, "--frames")?,
            "--threads" => threads = number(&value("--threads")?, "--threads")?,
            "--transport" => {
                transport = match value("--transport")?.as_str() {
                    "tcp" => "tcp",
                    "udp" => "udp",
                    other => return Err(format!("невідомий транспорт: {other}")),
                }
            }
            "--timeout-ms" => timeout_ms = number(&value("--timeout-ms")?, "--timeout-ms")?,
            "--probesize" => probesize = number(&value("--probesize")?, "--probesize")?,
            "--analyzeduration" => {
                analyzeduration = number(&value("--analyzeduration")?, "--analyzeduration")?
            }
            "--nobuffer" => nobuffer = true,
            "--playback" => playback = Some(time(value("--playback")?, "--playback")?),
            "--to" => playback_to = Some(time(value("--to")?, "--to")?),
            "--pause-at" => pause_at = Some(number(&value("--pause-at")?, "--pause-at")?),
            "--pause-for" => pause_for = number(&value("--pause-for")?, "--pause-for")?,
            "--interval" => interval = number(&value("--interval")?, "--interval")?,
            "--ffmpeg-log" => {
                ffmpeg_log = match value("--ffmpeg-log")?.as_str() {
                    "quiet" => FfmpegLog::Quiet,
                    "error" => FfmpegLog::Error,
                    "warning" => FfmpegLog::Warning,
                    "info" => FfmpegLog::Info,
                    "trace" => FfmpegLog::Trace,
                    other => return Err(format!("невідомий рівень журналу FFmpeg: {other}")),
                }
            }
            s if s.starts_with('-') => return Err(format!("невідома опція: {s}")),
            _ => urls.push(arg),
        }
    }

    let sources = match (urls.is_empty(), host) {
        (false, Some(_)) => return Err("вкажіть або URL, або --host, але не обидва".into()),
        (false, None) => {
            if channels.is_some() {
                return Err("--channels працює лише з --host".into());
            }
            urls
        }
        (true, Some(host)) => {
            // Одна двокрапка — це `адреса:порт`, а не IPv6.
            if host.matches(':').count() == 1 {
                return Err("порт вкажіть через --port, а не в --host".into());
            }
            let channels = channels.unwrap_or_else(|| vec![channel]);
            if channels.iter().any(|c| !(1..=999).contains(c)) {
                return Err("канал має бути від 1 до 999".into());
            }
            if let Some(from) = playback {
                if channels.len() != 1 {
                    return Err("--playback працює з одним каналом".into());
                }
                let to = playback_to.unwrap_or_else(|| from.next_day());
                if to <= from {
                    return Err("--to має бути пізніше --playback".into());
                }
                vec![rtsp::playback_url(
                    &host,
                    port,
                    user.as_deref(),
                    channels[0],
                    &from,
                    &to,
                )]
            } else {
                channels
                    .into_iter()
                    .map(|c| rtsp::live_url(&host, port, user.as_deref(), c, kind))
                    .collect()
            }
        }
        (true, None) => return Err("вкажіть URL або --host".into()),
    };
    if (playback.is_some() || playback_to.is_some())
        && sources.iter().all(|s| !s.contains("/Streaming/tracks/"))
    {
        return Err("--playback і --to працюють лише з --host".into());
    }
    if pause_at.is_some() && !sources.iter().any(|s| s.contains("/Streaming/tracks/")) {
        return Err("--pause-at працює лише з --playback".into());
    }
    if pause_at.is_some() && pause_for == 0 {
        return Err("--pause-for має бути більше 0".into());
    }
    if sources
        .iter()
        .any(|s| s.contains("://") && rtsp::mask_url(s) != *s)
    {
        return Err(
            "пароль у URL заборонено: він потрапить в історію shell і вивід; \
             вкажіть лише користувача, а пароль передайте через HIK_PASS"
                .into(),
        );
    }
    let streams = streams.unwrap_or(sources.len());
    if !(1..=MAX_STREAMS).contains(&streams) {
        return Err(format!("--streams має бути від 1 до {MAX_STREAMS}"));
    }
    if threads == 0 {
        return Err("--threads має бути не менше 1".into());
    }
    if timeout_ms == 0 {
        return Err("--timeout-ms має бути більше 0".into());
    }

    let playback = sources.iter().any(|s| s.contains("/Streaming/tracks/"));
    Ok(Parsed::Run(Args {
        sources,
        streams,
        duration: (seconds > 0).then(|| Duration::from_secs(seconds)),
        max_frames: (frames > 0).then_some(frames),
        threads,
        hwaccel,
        transport,
        timeout: Duration::from_millis(timeout_ms),
        probesize,
        analyzeduration,
        nobuffer,
        interval: (interval > 0).then(|| Duration::from_secs(interval)),
        ffmpeg_log,
        playback,
        pause: pause_at.map(|a| (Duration::from_secs(a), Duration::from_secs(pause_for))),
    }))
}

/// Обмеження на кількість паралельних потоків заміру.
pub const MAX_STREAMS: usize = 64;

/// Розбір списку каналів: `1-4,7,9`.
fn channel_list(value: &str) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for part in value.split(',') {
        let part = part.trim();
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (u32, u32) = (number(a, "--channels")?, number(b, "--channels")?);
                if a > b || b - a >= MAX_STREAMS as u32 {
                    return Err(format!("--channels: неприпустимий діапазон `{part}`"));
                }
                out.extend(a..=b);
            }
            None => out.push(number(part, "--channels")?),
        }
    }
    if out.len() > MAX_STREAMS {
        return Err(format!("--channels: більше {MAX_STREAMS} каналів"));
    }
    Ok(out)
}

fn number<T: std::str::FromStr>(value: &str, name: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("{name}: `{value}` не є допустимим числом"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Args, String> {
        match parse(args.iter().map(|s| s.to_string()))? {
            Parsed::Run(a) => Ok(a),
            Parsed::Help | Parsed::ListHwaccels => Err("help".into()),
        }
    }

    #[test]
    fn builds_url_from_host_options() {
        let a = run(&[
            "--host",
            "192.168.1.64",
            "--user",
            "viewer",
            "--channel",
            "3",
            "--stream",
            "main",
        ])
        .unwrap();
        assert_eq!(
            a.sources,
            ["rtsp://viewer@192.168.1.64:554/Streaming/Channels/301"]
        );
        assert_eq!(a.streams, 1);
        assert_eq!(a.duration, Some(Duration::from_secs(10)));
        assert_eq!(a.threads, 1);
        assert_eq!(a.transport, "tcp");
        assert_eq!(a.hwaccel, None);
    }

    #[test]
    fn accepts_plain_url_and_limits() {
        let a = run(&[
            "rtsp://u@h/x",
            "--seconds",
            "0",
            "--frames",
            "50",
            "--threads",
            "4",
        ])
        .unwrap();
        assert_eq!(a.sources, ["rtsp://u@h/x"]);
        assert_eq!(a.duration, None);
        assert_eq!(a.max_frames, Some(50));
        assert_eq!(a.threads, 4);
        let a = run(&["rtsp://u@h/x", "--hwaccel", "auto"]).unwrap();
        assert_eq!(a.hwaccel.as_deref(), Some("auto"));
    }

    #[test]
    fn rejects_password_in_url() {
        for url in [
            "rtsp://admin:secret@10.0.0.1/x",
            "rtsp://admin:se/cret@10.0.0.1/x",
        ] {
            let err = run(&[url]).unwrap_err();
            assert!(err.contains("HIK_PASS"));
            assert!(!err.contains("cret"));
        }
    }

    #[test]
    fn rejects_bad_input() {
        assert!(run(&[]).is_err());
        assert!(run(&["rtsp://h/x", "--host", "h"]).is_err());
        let p = run(&[
            "--host",
            "h",
            "--user",
            "u",
            "--channel",
            "2",
            "--playback",
            "2026-12-15T08:00:00",
        ])
        .unwrap();
        assert_eq!(
            p.sources,
            [
                "rtsp://u@h:554/Streaming/tracks/201/?starttime=20261215T080000Z&endtime=20261216T000000Z"
            ]
        );
        assert!(p.playback && p.pause.is_none());
        let p = run(&[
            "--host",
            "h",
            "--playback",
            "2026-12-15T08:00:00",
            "--to",
            "2026-12-15T08:01:00",
            "--pause-at",
            "3",
        ])
        .unwrap();
        assert!(p.sources[0].ends_with("endtime=20261215T080100Z"));
        assert_eq!(
            p.pause,
            Some((Duration::from_secs(3), Duration::from_secs(5)))
        );
        assert!(
            run(&[
                "--host",
                "h",
                "--playback",
                "2026-12-15T08:00:00",
                "--to",
                "2026-12-15T07:00:00"
            ])
            .is_err()
        );
        assert!(
            run(&[
                "--host",
                "h",
                "--channels",
                "1,2",
                "--playback",
                "2026-12-15T08:00:00"
            ])
            .is_err()
        );
        assert!(run(&["rtsp://h/x", "--playback", "2026-12-15T08:00:00"]).is_err());
        assert!(run(&["--host", "h", "--playback", "15.12.2026"]).is_err());
        assert!(run(&["rtsp://h/x", "--threads", "0"]).is_err());
        assert!(run(&["rtsp://h/x", "--seconds", "abc"]).is_err());
        assert!(run(&["rtsp://h/x", "--bogus"]).is_err());
        assert!(run(&["rtsp://h/x", "--stream", "hd"]).is_err());
        assert!(run(&["rtsp://h/x", "--transport", "http"]).is_err());
        assert!(run(&["--host", "10.0.0.1:8554"]).is_err());
        assert!(run(&["--host", "10.0.0.1", "--channel", "0"]).is_err());
        assert!(run(&["--host", "10.0.0.1", "--channel", "1000"]).is_err());
        assert!(run(&["--host", "fe80::1"]).is_ok());
        assert!(run(&["rtsp://h/x", "--streams", "0"]).is_err());
        assert!(run(&["rtsp://h/x", "--streams", "65"]).is_err());
        assert!(run(&["rtsp://h/x", "--channels", "1-2"]).is_err());
        assert!(run(&["--host", "h", "--channels", "3-1"]).is_err());
        assert!(run(&["--host", "h", "--channels", "0-2"]).is_err());
        assert!(run(&["--host", "h", "--channels", "1,x"]).is_err());
        assert!(run(&["rtsp://h/x", "rtsp://a:b@h/y"]).is_err());
    }

    #[test]
    fn several_sources_and_streams() {
        let a = run(&[
            "--host",
            "10.0.0.1",
            "--channels",
            "1-3,5",
            "--stream",
            "sub",
        ])
        .unwrap();
        assert_eq!(a.streams, 4);
        assert_eq!(
            a.sources,
            [
                "rtsp://10.0.0.1:554/Streaming/Channels/102",
                "rtsp://10.0.0.1:554/Streaming/Channels/202",
                "rtsp://10.0.0.1:554/Streaming/Channels/302",
                "rtsp://10.0.0.1:554/Streaming/Channels/502",
            ]
        );
        let a = run(&["rtsp://h/a", "rtsp://h/b", "--streams", "8"]).unwrap();
        assert_eq!(a.sources.len(), 2);
        assert_eq!(a.streams, 8);
    }

    #[test]
    fn help_flag() {
        assert!(matches!(parse(["--help".to_string()]), Ok(Parsed::Help)));
    }
}
