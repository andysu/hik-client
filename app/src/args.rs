//! Аргументи командного рядка `hikview`.

use std::time::Duration;

use hikview_core::rtsp::{self, StreamKind};
use hikview_core::time::RecTime;
use hikview_core::trf;

/// Найбільше плиток у сітці.
pub const MAX_SOURCES: usize = 32;

pub const USAGE: &str = "\
hikview: перегляд камер у сітці до 32 плиток

Використання:
  hikview --version   (версія, коміт, платформа і FFmpeg)
  hikview --diagnose  (система, GPU, FFmpeg і шляхи — для звіту про помилку)
  hikview <URL або файл> [<URL або файл>...] [опції]
  hikview [--devices-file PATH]  (без джерел: список пристроїв)
  hikview --host IP [--port 554] [--user USER] [--channels 1-16 | --channel N]
          [--stream sub|main] [опції]

Пароль передається змінною середовища HIK_PASS (у URL вказуйте лише користувача).

З --host назви камер і список каналів береться з реєстратора через ISAPI (HTTP).
Без --channels і --channel показуються всі увімкнені канали (до 32); якщо ISAPI
недоступний — канал 1.

Опції:
  --channels LIST     канали через кому і діапазони: 1-8 або 1,3,5-7 (до 32)
  --channel N         один канал
  --isapi-port N      порт ISAPI (за замовчуванням 80, з --https — 443)
  --https             ISAPI через HTTPS
  --insecure-tls      з --https приймати сертифікат, підписаний самим реєстратором
                      (без перевірки сертифіката)
  --no-isapi          не звертатися до ISAPI
  --hwaccel NAME      апаратне декодування потоків сітки: auto або пристрій FFmpeg (vaapi,
                      videotoolbox, d3d11va...); за помилки — програмне. За замовчуванням
                      програмне
  --main SOURCE       основний потік для єдиного джерела-URL або файлу (для камер
                      реєстратора визначається сам)
  --main-hwaccel NAME апаратне декодування основного потоку розгорнутої плитки
                      (за замовчуванням auto; none — програмне)
  --threads N         потоків програмного декодера на плитку (за замовчуванням 1)
  --transport T       транспорт RTSP: tcp або udp (за замовчуванням tcp)
  --timeout-ms N      таймаут підключення і читання, мс (за замовчуванням 5000)
  --loop              файли відтворювати по колу
  --fullscreen        відкрити на весь екран
  --maximized N       одразу розгорнути плитку N (з 1)
  --archive N         одразу відкрити архів каналу N (потрібен --host)
  --date YYYY-MM-DD   з --archive: доба архіву (за замовчуванням сьогодні)
  --at HH:MM[:SS]     з --archive: з якого часу (за замовчуванням з першого запису доби,
                      для сьогодні — 2 хв тому)
  --seconds N         закрити вікно через N секунд і надрукувати підсумок (для перевірок)
  -h, --help          ця довідка

Клавіші і миша:
  клік, стрілки, 1–9        вибрати плитку
  подвійний клік, Enter     розгорнути вибрану плитку на все вікно і назад; камера
                            реєстратора перемикається на основний потік
                            (з однією плиткою подвійний клік — повний екран)
  перетягнути плитку        поміняти її місцями з плиткою, на яку її відпущено
  Cmd/Ctrl+стрілки          поміняти вибрану плитку з сусідньою (Cmd — macOS)
  Cmd/Ctrl+Z                скасувати останній обмін плиток (до 20 кроків)
  стрілки, 1–9 (розгорнуто) перемкнути камеру
  C                         список камер
  I                         технічна інформація: кодек, роздільність, к/с, бітрейт
  S                         знімок кадру (у теці зображень HikView)
  F, F11                    повний екран
  Esc                       з розгорнутої плитки — до сітки, інакше вийти з повного екрана
  A                         архів вибраної чи розгорнутої камери і назад до живого відео

В архіві:
  пробіл                    пауза і продовження
  ←, →                      назад, вперед на 10 с (з Shift — на 1 хв)
  , (з Shift)              назад на 1 с (на 10 с), пауза
  . (з Shift)              кадр (ключовий кадр) вперед
  [, ]                      швидкість x0.5, x1
  PageUp, PageDown, Home    попередня, наступна доба, сьогодні
  Z                         масштаб шкали: доба або година
  клік по шкалі             перейти до часу; кнопки над шкалою — доба і масштаб
  Esc, A                    назад до живого відео";

/// Джерело плитки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// URL або шлях без пароля.
    pub source: String,
    /// Підпис плитки.
    pub label: String,
    /// Основний потік тієї самої камери (без пароля), якщо плитка показує субпотік.
    pub main: Option<String>,
    /// Канал реєстратора (для архіву); для файлу чи URL — немає.
    pub channel: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub sources: Vec<Spec>,
    pub hwaccel: Option<String>,
    /// Апаратне декодування основного потоку; `None` — програмне.
    pub main_hwaccel: Option<String>,
    pub threads: usize,
    pub transport: String,
    pub timeout: Duration,
    pub repeat: bool,
    pub fullscreen: bool,
    /// Плитка (з нуля), розгорнута одразу після запуску.
    pub maximized: Option<usize>,
    pub seconds: Option<u64>,
    /// Реєстратор, якщо джерела задано через `--host`.
    pub recorder: Option<Recorder>,
    /// Відкрити архів одразу після запуску.
    pub archive: Option<ArchiveStart>,
}

/// `--archive N [--date D] [--at T]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveStart {
    pub channel: u32,
    /// Початок доби; без нього — сьогодні.
    pub date: Option<RecTime>,
    /// Секунд від початку доби.
    pub at: Option<i64>,
}

/// Реєстратор із `--host`: потрібен, щоб після ISAPI перебудувати джерела.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorder {
    pub host: String,
    pub rtsp_port: u16,
    pub user: Option<String>,
    pub kind: StreamKind,
    /// Канали з `--channel` чи `--channels` (без них — `[1]`).
    pub channels: Vec<u32>,
    /// Канали не задано: список береться з ISAPI.
    pub auto_channels: bool,
    pub isapi: bool,
    pub isapi_port: Option<u16>,
    pub https: bool,
    pub insecure_tls: bool,
}

impl Recorder {
    /// Плитка каналу `n` з підписом.
    pub fn spec(&self, n: u32, label: String) -> Spec {
        let user = self.user.as_deref();
        Spec {
            source: rtsp::live_url(&self.host, self.rtsp_port, user, n, self.kind),
            label,
            main: (self.kind != StreamKind::Main)
                .then(|| rtsp::live_url(&self.host, self.rtsp_port, user, n, StreamKind::Main)),
            channel: Some(n),
        }
    }
}

/// Перевірити `--maximized` проти кількості плиток.
pub fn check_maximized(args: &Args) -> Result<(), String> {
    match args.maximized {
        Some(n) if n >= args.sources.len() => Err(format!(
            "--maximized: плитки {} немає (джерел {})",
            n + 1,
            args.sources.len()
        )),
        _ => Ok(()),
    }
}

/// Параметри перегляду пристрою зі списку: ті самі, що й з `--host`, канали — з ISAPI.
pub fn for_device(d: &hikview_core::devices::Device) -> Result<Args, String> {
    let mut argv = vec![
        "--host".to_string(),
        d.host.clone(),
        "--port".into(),
        d.rtsp_port.to_string(),
        "--user".into(),
        d.user.clone(),
    ];
    if let Some(p) = d.http_port {
        argv.push("--isapi-port".into());
        argv.push(p.to_string());
    }
    if d.https {
        argv.push("--https".into());
    }
    if d.insecure_tls {
        argv.push("--insecure-tls".into());
    }
    match parse(argv)? {
        Parsed::Run(a) => Ok(*a),
        Parsed::Help => Err("неочікувана довідка".into()),
    }
}

/// Параметри без джерел із типовими значеннями (екран пристроїв до вибору пристрою).
pub fn empty() -> Args {
    Args {
        sources: Vec::new(),
        hwaccel: None,
        main_hwaccel: Some("auto".into()),
        threads: 1,
        transport: "tcp".into(),
        timeout: Duration::from_millis(5000),
        repeat: false,
        fullscreen: false,
        maximized: None,
        seconds: None,
        recorder: None,
        archive: None,
    }
}

/// Запуск зі списком пристроїв: без аргументів або лише `--devices-file PATH` і `--seconds N`.
/// Повертає шлях до файлу пристроїв (`None` — каталог налаштувань невідомий) і `--seconds`.
pub fn devices_mode(argv: &[String]) -> Option<(Option<std::path::PathBuf>, Option<u64>)> {
    let mut path = None;
    let mut seconds = None;
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--devices-file" => path = Some(std::path::PathBuf::from(it.next()?)),
            "--seconds" => seconds = Some(it.next()?.parse().ok()?),
            _ => return None,
        }
    }
    Some((path.or_else(hikview_core::devices::default_path), seconds))
}

pub enum Parsed {
    Run(Box<Args>),
    Help,
}

pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Parsed, String> {
    let mut urls = Vec::new();
    let mut main = None;
    let mut host = None;
    let mut port: u16 = 554;
    let mut user = None;
    let mut channels: Option<Vec<u32>> = None;
    let mut channel: Option<u32> = None;
    let mut kind = StreamKind::Sub;
    let mut isapi = true;
    let mut isapi_port = None;
    let mut https = false;
    let mut insecure_tls = false;
    let mut out = empty();
    let mut archive_channel: Option<u32> = None;
    let mut archive_date: Option<RecTime> = None;
    let mut archive_at: Option<i64> = None;

    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} потребує значення"));
        match arg.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "--host" => host = Some(value("--host")?),
            "--port" => port = number(&value("--port")?, "--port")?,
            "--user" => user = Some(value("--user")?),
            "--channel" => channel = Some(number(&value("--channel")?, "--channel")?),
            "--channels" => channels = Some(channel_list(&value("--channels")?)?),
            "--stream" => kind = value("--stream")?.parse()?,
            "--isapi-port" => isapi_port = Some(number(&value("--isapi-port")?, "--isapi-port")?),
            "--https" => https = true,
            "--insecure-tls" => insecure_tls = true,
            "--no-isapi" => isapi = false,
            "--hwaccel" => out.hwaccel = Some(value("--hwaccel")?),
            "--main-hwaccel" => {
                out.main_hwaccel = Some(value("--main-hwaccel")?).filter(|v| v != "none")
            }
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
            "--main" => main = Some(value("--main")?),
            "--loop" => out.repeat = true,
            "--fullscreen" => out.fullscreen = true,
            "--maximized" => {
                let n: usize = number(&value("--maximized")?, "--maximized")?;
                out.maximized = Some(
                    n.checked_sub(1)
                        .ok_or("--maximized: плитки нумеруються з 1")?,
                );
            }
            "--seconds" => out.seconds = Some(number(&value("--seconds")?, "--seconds")?),
            "--archive" => archive_channel = Some(number(&value("--archive")?, "--archive")?),
            "--date" => {
                let v = value("--date")?;
                archive_date = Some(
                    RecTime::parse(&v)
                        .filter(|t| t.seconds() == t.day_start().seconds())
                        .ok_or_else(|| format!("--date: очікується YYYY-MM-DD, отримано {v}"))?,
                );
            }
            "--at" => {
                let v = value("--at")?;
                archive_at =
                    Some(time_of_day(&v).ok_or_else(|| {
                        format!("--at: очікується HH:MM або HH:MM:SS, отримано {v}")
                    })?);
            }
            s if s.starts_with('-') => return Err(format!("невідома опція: {s}")),
            _ => urls.push(arg),
        }
    }

    if main.is_some() && urls.len() != 1 {
        return Err("--main задається для одного джерела (URL або файлу)".into());
    }
    out.sources = match (urls.is_empty(), host) {
        (false, Some(_)) => return Err("вкажіть або URL і файли, або --host, але не обидва".into()),
        (false, None) => {
            if channels.is_some() || channel.is_some() {
                return Err("--channel і --channels працюють лише з --host".into());
            }
            urls.into_iter()
                .map(|source| Spec {
                    label: label_for(&source),
                    main: main.clone().or_else(|| main_of(&source)),
                    source,
                    channel: None,
                })
                .collect()
        }
        (true, Some(host)) => {
            let auto_channels = channels.is_none() && channel.is_none();
            let list = match (channels, channel) {
                (Some(_), Some(_)) => {
                    return Err("вкажіть або --channel, або --channels".into());
                }
                (Some(list), None) => list,
                (None, Some(n)) => vec![n],
                // Без ISAPI або поки його не опитано — канал 1.
                (None, None) => vec![1],
            };
            if list.contains(&0) {
                return Err("номер каналу починається з 1".into());
            }
            let recorder = Recorder {
                host,
                rtsp_port: port,
                user,
                kind,
                channels: list.clone(),
                auto_channels,
                isapi,
                isapi_port,
                https,
                insecure_tls,
            };
            let specs = list
                .into_iter()
                .map(|n| recorder.spec(n, trf!("Канал {n}", "Channel {n}")))
                .collect();
            out.recorder = Some(recorder);
            specs
        }
        (true, None) => return Err("не вказано джерело (URL, файл або --host)".into()),
    };
    if out.sources.len() > MAX_SOURCES {
        return Err(format!(
            "джерел {}, а плиток у сітці не більше {MAX_SOURCES}",
            out.sources.len()
        ));
    }
    if out.timeout.is_zero() {
        return Err("--timeout-ms має бути більше 0".into());
    }
    if out.threads == 0 {
        return Err("--threads має бути більше 0".into());
    }
    if let Some(channel) = archive_channel {
        if out.recorder.is_none() {
            return Err("--archive працює лише з --host".into());
        }
        if channel == 0 {
            return Err("--archive: номер каналу починається з 1".into());
        }
        out.archive = Some(ArchiveStart {
            channel,
            date: archive_date,
            at: archive_at,
        });
    } else if archive_date.is_some() || archive_at.is_some() {
        return Err("--date і --at працюють лише з --archive".into());
    }
    if insecure_tls && !https {
        return Err("--insecure-tls працює лише з --https".into());
    }
    if out.recorder.is_none() && (https || !isapi || isapi_port.is_some()) {
        return Err("опції ISAPI працюють лише з --host".into());
    }
    // Список каналів з ISAPI ще невідомий: перевірка — після опитування.
    if !out
        .recorder
        .as_ref()
        .is_some_and(|r| r.auto_channels && r.isapi)
    {
        check_maximized(&out)?;
    }
    Ok(Parsed::Run(Box::new(out)))
}

/// Список каналів: `1-8`, `1,3,5-7`. Порядок зберігається, повтори не допускаються.
fn channel_list(s: &str) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (
                number::<u32>(a.trim(), "--channels")?,
                number::<u32>(b.trim(), "--channels")?,
            ),
            None => {
                let n = number(part, "--channels")?;
                (n, n)
            }
        };
        if a > b {
            return Err(format!("--channels: діапазон `{part}` спадає"));
        }
        if b - a >= MAX_SOURCES as u32 {
            return Err(format!(
                "--channels: діапазон `{part}` довший за {MAX_SOURCES}"
            ));
        }
        for n in a..=b {
            if out.contains(&n) {
                return Err(format!("--channels: канал {n} повторюється"));
            }
            out.push(n);
        }
    }
    Ok(out)
}

/// Підпис плитки для URL або файлу: «Канал N» для шляху Hikvision, інакше остання частина
/// шляху або адреса. Логін і пароль з URL у підпис не потрапляють.
fn label_for(source: &str) -> String {
    if let Some(n) = rtsp_channel(source) {
        return trf!("Канал {n}", "Channel {n}");
    }
    let rest = match source.split_once("://") {
        // URL: без схеми, логіна і пароля, без параметрів запиту.
        Some((_, rest)) => {
            let rest = rest.split(['?', '#']).next().unwrap_or(rest);
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = authority.rsplit('@').next().unwrap_or(authority);
            match path.rsplit('/').find(|s| !s.is_empty()) {
                Some(tail) => tail.to_string(),
                None => host.to_string(),
            }
        }
        None => source
            .rsplit(['/', '\\'])
            .find(|s| !s.is_empty())
            .unwrap_or(source)
            .to_string(),
    };
    if rest.is_empty() { source.into() } else { rest }
}

/// Адреса основного потоку для RTSP-адреси субпотоку Hikvision
/// (`/Streaming/Channels/102` → `…/101`); для інших адрес і файлів — `None`.
fn main_of(source: &str) -> Option<String> {
    if !source.get(..7)?.eq_ignore_ascii_case("rtsp://") {
        return None;
    }
    let path_end = source.find(['?', '#']).unwrap_or(source.len());
    let (path, tail) = source.split_at(path_end);
    let start = path.to_ascii_lowercase().rfind("/streaming/channels/")? + 20;
    let digits = &path[start..];
    if digits.len() < 3 || !digits.bytes().all(|b| b.is_ascii_digit()) || digits.ends_with('1') {
        return None;
    }
    Some(format!(
        "{}{}1{tail}",
        &path[..start],
        &digits[..digits.len() - 1]
    ))
}

/// Номер каналу з шляху `/Streaming/Channels/NNN` (101 → 1, 1202 → 12).
fn rtsp_channel(source: &str) -> Option<u32> {
    let lower = source.to_ascii_lowercase();
    let at = lower.find("/streaming/channels/")? + "/streaming/channels/".len();
    let digits: String = lower[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let id: u32 = digits.parse().ok()?;
    (id >= 100).then_some(id / 100)
}

/// `HH:MM` або `HH:MM:SS` → секунд від початку доби.
fn time_of_day(s: &str) -> Option<i64> {
    let parts: Vec<&str> = s.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let n: Vec<i64> = parts
        .iter()
        .map(|p| (p.len() == 2).then(|| p.parse().ok()).flatten())
        .collect::<Option<_>>()?;
    let (h, m, sec) = (n[0], n[1], n.get(2).copied().unwrap_or(0));
    (h < 24 && m < 60 && sec < 60).then_some(h * 3600 + m * 60 + sec)
}

fn number<T: std::str::FromStr>(s: &str, name: &str) -> Result<T, String> {
    s.parse()
        .map_err(|_| format!("{name}: очікується число, отримано `{s}`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_mode_only_without_sources() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(devices_mode(&v(&[])).is_some());
        let (p, s) =
            devices_mode(&v(&["--devices-file", "/tmp/d.toml", "--seconds", "5"])).unwrap();
        assert_eq!(p, Some(std::path::PathBuf::from("/tmp/d.toml")));
        assert_eq!(s, Some(5));
        assert!(devices_mode(&v(&["--host", "h"])).is_none());
        assert!(devices_mode(&v(&["--devices-file"])).is_none());
        assert!(devices_mode(&v(&["file.mp4"])).is_none());
    }

    #[test]
    fn device_becomes_recorder_args() {
        let mut d = hikview_core::devices::Device::new("d1", "Офіс", "nvr.local", "admin");
        d.rtsp_port = 10554;
        d.http_port = Some(8443);
        d.https = true;
        d.insecure_tls = true;
        let a = for_device(&d).unwrap();
        let r = a.recorder.unwrap();
        assert_eq!((r.host.as_str(), r.rtsp_port), ("nvr.local", 10554));
        assert_eq!(r.user.as_deref(), Some("admin"));
        assert_eq!(r.isapi_port, Some(8443));
        assert!(r.https && r.insecure_tls && r.auto_channels);
        assert!(!a.sources[0].source.contains("admin:"));
        let v6 = hikview_core::devices::Device::new("d2", "V6", "[fe80::1]", "u");
        assert!(
            for_device(&v6).unwrap().sources[0]
                .source
                .contains("[fe80::1]")
        );
    }

    fn run(args: &[&str]) -> Result<Args, String> {
        match parse(args.iter().map(|s| s.to_string()))? {
            Parsed::Run(a) => Ok(*a),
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
            a.sources,
            [Spec {
                source: "rtsp://viewer@10.0.0.5:554/Streaming/Channels/301".into(),
                label: "Канал 3".into(),
                main: None,
                channel: Some(3),
            }]
        );
        assert_eq!(a.main_hwaccel.as_deref(), Some("auto"));
        assert!(!a.repeat && !a.fullscreen && a.hwaccel.is_none());
        let r = a.recorder.unwrap();
        assert!(!r.auto_channels && r.isapi && !r.https);
        assert_eq!(r.channels, [3]);
    }

    #[test]
    fn isapi_options() {
        let a = run(&["--host", "h"]).unwrap();
        assert!(a.recorder.as_ref().unwrap().auto_channels);
        // Без ISAPI --maximized перевіряється одразу, з ISAPI — після опитування.
        assert!(run(&["--host", "h", "--maximized", "3"]).is_ok());
        assert!(run(&["--host", "h", "--no-isapi", "--maximized", "3"]).is_err());
        let a = run(&[
            "--host",
            "h",
            "--https",
            "--insecure-tls",
            "--isapi-port",
            "8443",
        ])
        .unwrap();
        let r = a.recorder.unwrap();
        assert!(r.https && r.insecure_tls);
        assert_eq!(r.isapi_port, Some(8443));
        assert!(run(&["--host", "h", "--insecure-tls"]).is_err());
        assert!(run(&["a.mp4", "--no-isapi"]).is_err());
    }

    #[test]
    fn channels_list() {
        let a = run(&["--host", "h", "--channels", "1,3,5-7"]).unwrap();
        let urls: Vec<_> = a.sources.iter().map(|s| s.source.as_str()).collect();
        assert_eq!(
            urls,
            [
                "rtsp://h:554/Streaming/Channels/102",
                "rtsp://h:554/Streaming/Channels/302",
                "rtsp://h:554/Streaming/Channels/502",
                "rtsp://h:554/Streaming/Channels/602",
                "rtsp://h:554/Streaming/Channels/702",
            ]
        );
        assert_eq!(a.sources[4].label, "Канал 7");
        assert_eq!(
            run(&["--host", "h", "--channels", "1-16"])
                .unwrap()
                .sources
                .len(),
            16
        );
        // Субпотік знає адресу основного потоку тієї самої камери.
        assert_eq!(
            a.sources[0].main.as_deref(),
            Some("rtsp://h:554/Streaming/Channels/101")
        );
        // Без --channel і --channels — канал 1.
        assert_eq!(run(&["--host", "h"]).unwrap().sources[0].label, "Канал 1");
    }

    #[test]
    fn files_with_options() {
        let a = run(&[
            "clips/a.mp4",
            "rtsp://u@h:554/Streaming/Channels/1202",
            "--loop",
            "--hwaccel",
            "vaapi",
            "--seconds",
            "5",
            "--fullscreen",
        ])
        .unwrap();
        let labels: Vec<_> = a.sources.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["a.mp4", "Канал 12"]);
        // Логін і пароль з URL у підпис не потрапляють.
        assert_eq!(
            label_for("rtsp://admin:secret@10.0.0.5:554"),
            "10.0.0.5:554"
        );
        assert_eq!(label_for("rtsp://admin:secret@cam/live/main?x=1"), "main");
        assert_eq!(label_for("rtsp://u:p@h:554/"), "h:554");
        assert_eq!(a.sources[0].source, "clips/a.mp4");
        assert!(a.repeat && a.fullscreen);
        assert_eq!(a.hwaccel.as_deref(), Some("vaapi"));
        assert_eq!(a.seconds, Some(5));
    }

    #[test]
    fn errors() {
        assert!(run(&[]).is_err());
        assert!(run(&["a.mp4", "--host", "h"]).is_err());
        assert!(run(&["a.mp4", "--channels", "1-4"]).is_err());
        assert!(run(&["--host", "h", "--channel", "0"]).is_err());
        assert!(run(&["--host", "h", "--channels", "0-3"]).is_err());
        assert!(run(&["--host", "h", "--channels", "4-1"]).is_err());
        assert!(run(&["--host", "h", "--channels", "1-33"]).is_err());
        assert!(run(&["--host", "h", "--channels", "1,1"]).is_err());
        assert!(run(&["--host", "h", "--channels", "1-9,10-33"]).is_err());
        assert!(run(&["--host", "h", "--channels", "x"]).is_err());
        assert!(run(&["--host", "h", "--channel", "2", "--channels", "1-4"]).is_err());
        assert!(run(&["--host", "h", "--stream", "hd"]).is_err());
        assert!(run(&["a.mp4", "--transport", "sctp"]).is_err());
        assert!(run(&["a.mp4", "--threads", "0"]).is_err());
        assert!(run(&["a.mp4", "--timeout-ms", "0"]).is_err());
        assert!(run(&["a.mp4", "--bogus"]).is_err());
        let many: Vec<String> = (0..33).map(|i| format!("{i}.mp4")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(run(&many).is_err());
        assert!(run(&["-h"]).is_err());
    }

    #[test]
    fn main_stream_of_url() {
        assert_eq!(
            main_of("rtsp://u@h:554/Streaming/Channels/1202").as_deref(),
            Some("rtsp://u@h:554/Streaming/Channels/1201")
        );
        assert_eq!(
            main_of("RTSP://h/streaming/channels/103?transportmode=unicast").as_deref(),
            Some("RTSP://h/streaming/channels/101?transportmode=unicast")
        );
        assert_eq!(main_of("rtsp://h/Streaming/Channels/101"), None);
        assert_eq!(main_of("rtsp://h/live/sub"), None);
        assert_eq!(main_of("a.mp4"), None);
        assert_eq!(main_of("rtsp://h/Streaming/Channels/12"), None);
        // Позиційний URL субпотоку теж отримує основний потік.
        let a = run(&[
            "rtsp://u@h:554/Streaming/Channels/502",
            "--main-hwaccel",
            "none",
        ])
        .unwrap();
        assert_eq!(
            a.sources[0].main.as_deref(),
            Some("rtsp://u@h:554/Streaming/Channels/501")
        );
        assert_eq!(a.main_hwaccel, None);
        // Явний основний потік для одного джерела.
        let a = run(&["sub.mp4", "--main", "main.mp4"]).unwrap();
        assert_eq!(a.sources[0].main.as_deref(), Some("main.mp4"));
        assert!(run(&["a.mp4", "b.mp4", "--main", "m.mp4"]).is_err());
        assert!(run(&["--host", "h", "--main", "m.mp4"]).is_err());
        assert_eq!(
            run(&["a.mp4", "--maximized", "1"]).unwrap().maximized,
            Some(0)
        );
        assert!(run(&["a.mp4", "--maximized", "0"]).is_err());
        assert!(run(&["a.mp4", "b.mp4", "--maximized", "3"]).is_err());
    }

    #[test]
    fn archive_options() {
        let a = run(&[
            "--host",
            "h",
            "--archive",
            "2",
            "--date",
            "2026-12-14",
            "--at",
            "07:05",
        ])
        .unwrap();
        assert_eq!(
            a.archive,
            Some(ArchiveStart {
                channel: 2,
                date: RecTime::parse("2026-12-14"),
                at: Some(7 * 3600 + 5 * 60),
            })
        );
        let a = run(&["--host", "h", "--archive", "1"]).unwrap();
        assert_eq!(a.archive.unwrap().date, None);
        assert!(run(&["a.mp4", "--archive", "1"]).is_err());
        assert!(run(&["--host", "h", "--date", "2026-12-14"]).is_err());
        assert!(run(&["--host", "h", "--archive", "0"]).is_err());
        assert!(
            run(&[
                "--host",
                "h",
                "--archive",
                "1",
                "--date",
                "2026-12-14T08:00:00"
            ])
            .is_err()
        );
        assert!(run(&["--host", "h", "--archive", "1", "--at", "24:00"]).is_err());
        assert!(run(&["--host", "h", "--archive", "1", "--at", "7:5"]).is_err());
        assert_eq!(time_of_day("23:59:59"), Some(86399));
    }
}
