//! Аргументи командного рядка `hikview-probe`.

use std::time::Duration;

use hikview_core::rtsp::{self, StreamKind};

pub const USAGE: &str = "\
hikview-probe: RTSP → декодування → метрики

Використання:
  hikview-probe <URL або файл> [опції]
  hikview-probe --host IP [--port 554] [--user USER] [--channel 1] [--stream sub|main] [опції]

Пароль передається змінною середовища HIK_PASS (у URL вказуйте лише користувача).

Опції:
  --seconds N         тривалість заміру, с (за замовчуванням 10; 0 — без обмеження)
  --frames N          зупинитися після N декодованих кадрів (0 — без обмеження)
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
  --interval N        період проміжної статистики, с (за замовчуванням 1; 0 — вимкнути)
  --ffmpeg-log LEVEL  журнал FFmpeg: quiet, error, warning, info (за замовчуванням warning)
  -h, --help          ця довідка";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfmpegLog {
    Quiet,
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone)]
pub struct Args {
    /// URL або шлях без пароля (пароль додається з HIK_PASS під час відкриття).
    pub source: String,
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
}

/// Результат розбору: аргументи або запит довідки.
pub enum Parsed {
    Run(Args),
    Help,
    ListHwaccels,
}

pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Parsed, String> {
    let mut url = None;
    let mut host = None;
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
            "--interval" => interval = number(&value("--interval")?, "--interval")?,
            "--ffmpeg-log" => {
                ffmpeg_log = match value("--ffmpeg-log")?.as_str() {
                    "quiet" => FfmpegLog::Quiet,
                    "error" => FfmpegLog::Error,
                    "warning" => FfmpegLog::Warning,
                    "info" => FfmpegLog::Info,
                    other => return Err(format!("невідомий рівень журналу FFmpeg: {other}")),
                }
            }
            s if s.starts_with('-') => return Err(format!("невідома опція: {s}")),
            _ if url.is_none() => url = Some(arg),
            _ => return Err(format!("зайвий аргумент: {arg}")),
        }
    }

    let source = match (url, host) {
        (Some(_), Some(_)) => return Err("вкажіть або URL, або --host, але не обидва".into()),
        (Some(url), None) => url,
        (None, Some(host)) => {
            // Одна двокрапка — це `адреса:порт`, а не IPv6.
            if host.matches(':').count() == 1 {
                return Err("порт вкажіть через --port, а не в --host".into());
            }
            if !(1..=999).contains(&channel) {
                return Err("--channel має бути від 1 до 999".into());
            }
            rtsp::live_url(&host, port, user.as_deref(), channel, kind)
        }
        (None, None) => return Err("вкажіть URL або --host".into()),
    };
    if source.contains("://") && rtsp::mask_url(&source) != source {
        return Err(
            "пароль у URL заборонено: він потрапить в історію shell і вивід; \
             вкажіть лише користувача, а пароль передайте через HIK_PASS"
                .into(),
        );
    }
    if threads == 0 {
        return Err("--threads має бути не менше 1".into());
    }
    if timeout_ms == 0 {
        return Err("--timeout-ms має бути більше 0".into());
    }

    Ok(Parsed::Run(Args {
        source,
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
    }))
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
            a.source,
            "rtsp://viewer@192.168.1.64:554/Streaming/Channels/301"
        );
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
        assert_eq!(a.source, "rtsp://u@h/x");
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
        assert!(run(&["rtsp://h/x", "--threads", "0"]).is_err());
        assert!(run(&["rtsp://h/x", "--seconds", "abc"]).is_err());
        assert!(run(&["rtsp://h/x", "--bogus"]).is_err());
        assert!(run(&["rtsp://h/x", "--stream", "hd"]).is_err());
        assert!(run(&["rtsp://h/x", "--transport", "http"]).is_err());
        assert!(run(&["--host", "10.0.0.1:8554"]).is_err());
        assert!(run(&["--host", "10.0.0.1", "--channel", "0"]).is_err());
        assert!(run(&["--host", "10.0.0.1", "--channel", "1000"]).is_err());
        assert!(run(&["--host", "fe80::1"]).is_ok());
    }

    #[test]
    fn help_flag() {
        assert!(matches!(parse(["--help".to_string()]), Ok(Parsed::Help)));
    }
}
