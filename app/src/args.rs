//! Аргументи командного рядка `hikview`.

use std::time::Duration;

use hikview_core::rtsp::{self, StreamKind};

pub const USAGE: &str = "\
hikview: перегляд однієї камери

Використання:
  hikview <URL або файл> [опції]
  hikview --host IP [--port 554] [--user USER] [--channel 1] [--stream sub|main] [опції]

Пароль передається змінною середовища HIK_PASS (у URL вказуйте лише користувача).

Опції:
  --hwaccel NAME      апаратне декодування: auto або пристрій FFmpeg (vaapi, videotoolbox,
                      d3d11va...); за помилки — програмне
  --threads N         потоків програмного декодера (за замовчуванням 1)
  --transport T       транспорт RTSP: tcp або udp (за замовчуванням tcp)
  --timeout-ms N      таймаут підключення і читання, мс (за замовчуванням 5000)
  --loop              файл відтворювати по колу
  --fullscreen        відкрити на весь екран
  --seconds N         закрити вікно через N секунд і надрукувати підсумок (для перевірок)
  -h, --help          ця довідка

Клавіші: F або F11, подвійний клік — повний екран; Esc — вийти з повного екрана.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    /// URL або шлях без пароля.
    pub source: String,
    pub hwaccel: Option<String>,
    pub threads: usize,
    pub transport: String,
    pub timeout: Duration,
    pub repeat: bool,
    pub fullscreen: bool,
    pub seconds: Option<u64>,
}

pub enum Parsed {
    Run(Args),
    Help,
}

pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Parsed, String> {
    let mut url = None;
    let mut host = None;
    let mut port: u16 = 554;
    let mut user = None;
    let mut channel: u32 = 1;
    let mut kind = StreamKind::Sub;
    let mut out = Args {
        source: String::new(),
        hwaccel: None,
        threads: 1,
        transport: "tcp".into(),
        timeout: Duration::from_millis(5000),
        repeat: false,
        fullscreen: false,
        seconds: None,
    };

    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} потребує значення"));
        match arg.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "--host" => host = Some(value("--host")?),
            "--port" => port = number(&value("--port")?, "--port")?,
            "--user" => user = Some(value("--user")?),
            "--channel" => channel = number(&value("--channel")?, "--channel")?,
            "--stream" => kind = value("--stream")?.parse()?,
            "--hwaccel" => out.hwaccel = Some(value("--hwaccel")?),
            "--threads" => out.threads = number(&value("--threads")?, "--threads")?,
            "--transport" => {
                out.transport = match value("--transport")?.as_str() {
                    t @ ("tcp" | "udp") => t.to_string(),
                    other => return Err(format!("невідомий транспорт: {other}")),
                }
            }
            "--timeout-ms" => {
                out.timeout =
                    Duration::from_millis(number(&value("--timeout-ms")?, "--timeout-ms")?)
            }
            "--loop" => out.repeat = true,
            "--fullscreen" => out.fullscreen = true,
            "--seconds" => out.seconds = Some(number(&value("--seconds")?, "--seconds")?),
            s if s.starts_with('-') => return Err(format!("невідома опція: {s}")),
            _ if url.is_some() => return Err("вкажіть одне джерело".into()),
            _ => url = Some(arg),
        }
    }

    out.source = match (url, host) {
        (Some(_), Some(_)) => return Err("вкажіть або URL, або --host, але не обидва".into()),
        (Some(url), None) => url,
        (None, Some(host)) => {
            if channel == 0 {
                return Err("номер каналу починається з 1".into());
            }
            rtsp::live_url(&host, port, user.as_deref(), channel, kind)
        }
        (None, None) => return Err("не вказано джерело (URL, файл або --host)".into()),
    };
    if out.timeout.is_zero() {
        return Err("--timeout-ms має бути більше 0".into());
    }
    if out.threads == 0 {
        return Err("--threads має бути більше 0".into());
    }
    Ok(Parsed::Run(out))
}

fn number<T: std::str::FromStr>(s: &str, name: &str) -> Result<T, String> {
    s.parse()
        .map_err(|_| format!("{name}: очікується число, отримано `{s}`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Result<Args, String> {
        match parse(args.iter().map(|s| s.to_string()))? {
            Parsed::Run(a) => Ok(a),
            Parsed::Help => Err("help".into()),
        }
    }

    #[test]
    fn host_builds_live_url() {
        let a = run(&[
            "--host",
            "10.0.0.5",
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
            "rtsp://viewer@10.0.0.5:554/Streaming/Channels/301"
        );
        assert!(!a.repeat && !a.fullscreen && a.hwaccel.is_none());
    }

    #[test]
    fn file_with_options() {
        let a = run(&[
            "clip.mp4",
            "--loop",
            "--hwaccel",
            "vaapi",
            "--seconds",
            "5",
            "--fullscreen",
        ])
        .unwrap();
        assert_eq!(a.source, "clip.mp4");
        assert!(a.repeat && a.fullscreen);
        assert_eq!(a.hwaccel.as_deref(), Some("vaapi"));
        assert_eq!(a.seconds, Some(5));
    }

    #[test]
    fn errors() {
        assert!(run(&[]).is_err());
        assert!(run(&["a.mp4", "b.mp4"]).is_err());
        assert!(run(&["a.mp4", "--host", "h"]).is_err());
        assert!(run(&["--host", "h", "--channel", "0"]).is_err());
        assert!(run(&["--host", "h", "--stream", "hd"]).is_err());
        assert!(run(&["a.mp4", "--transport", "sctp"]).is_err());
        assert!(run(&["a.mp4", "--threads", "0"]).is_err());
        assert!(run(&["a.mp4", "--timeout-ms", "0"]).is_err());
        assert!(run(&["a.mp4", "--bogus"]).is_err());
        assert!(run(&["-h"]).is_err());
    }
}
