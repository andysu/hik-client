//! Опитати реєстратор через ISAPI: пристрій, список каналів, пошук і завантаження записів.
//!
//!   read -rs HIK_PASS && export HIK_PASS
//!   cargo run --release -p hikview-isapi --example isapi_info -- --host IP --user USER
//!
//! Серійний номер маскується; `--show-serial` показує його повністю.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use std::io::Write;

use hikview_isapi::{Client, Config, RecTime, mask_serial};

const USAGE: &str = "\
isapi_info: пристрій і канали реєстратора через ISAPI

Використання:
  isapi_info --host IP --user USER [--port N] [--https [--insecure-tls]]
             [--timeout-ms N] [--show-serial]
             [--search CH (--date YYYY-MM-DD | --from T --to T) [--type NAME]]
             [--download N --out FILE [--max-mb N] [--max-seconds N]
              [--download-range FROM TO]]
  isapi_info --host IP --user USER --events SECONDS
  isapi_info --host IP --user USER --audio

  --audio         для кожного каналу: звук основного і додаткового потоку за
                  налаштуваннями реєстратора

  --events S      слухати потік подій (alertStream) S секунд і друкувати кожну подію:
                  час приходу, канал, тип, стан, час реєстратора, опис; наприкінці —
                  підсумок за типами і станами

  --search CH     відрізки запису каналу CH за добу --date або період --from/--to
                  (час реєстратора, YYYY-MM-DDTHH:MM:SS)
  --type NAME     лише записи типу NAME (metadataDescriptor ISAPI): timing, VMD, alarm, ...
  --download-range FROM TO
                  замінити starttime/endtime у playbackURI відрізка (перевірка, чи
                  віддає реєстратор частину файлу)
  --download N    завантажити відрізок N зі списку пошуку у FILE; зупинитися після
                  --max-mb МБ (за замовчуванням 20) або --max-seconds с (за замовчуванням 120)

Пароль — змінною середовища HIK_PASS.";

fn main() -> ExitCode {
    let mut host = None;
    let mut user = None;
    let mut port = None;
    let mut https = false;
    let mut insecure = false;
    let mut timeout = Duration::from_secs(5);
    let mut show_serial = false;
    let mut search: Option<u32> = None;
    let mut date = None;
    let mut from = None;
    let mut to = None;
    let mut download: Option<usize> = None;
    let mut kind: Option<String> = None;
    let mut range: Option<(String, String)> = None;
    let mut out_path = None;
    let mut max_mb: u64 = 20;
    let mut max_seconds: u64 = 120;
    let mut events: Option<u64> = None;
    let mut audio = false;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg}: немає значення"));
        let r: Result<(), String> = (|| {
            match arg.as_str() {
                "--host" => host = Some(value()?),
                "--user" => user = Some(value()?),
                "--port" => port = Some(value()?.parse().map_err(|_| "--port: не число")?),
                "--https" => https = true,
                "--insecure-tls" => insecure = true,
                "--timeout-ms" => {
                    timeout = Duration::from_millis(
                        value()?.parse().map_err(|_| "--timeout-ms: не число")?,
                    )
                }
                "--show-serial" => show_serial = true,
                "--search" => search = Some(value()?.parse().map_err(|_| "--search: не число")?),
                "--date" => date = Some(value()?),
                "--from" => from = Some(value()?),
                "--to" => to = Some(value()?),
                "--type" => kind = Some(value()?),
                "--download-range" => range = Some((value()?, value()?)),
                "--download" => {
                    download = Some(value()?.parse().map_err(|_| "--download: не число")?)
                }
                "--out" => out_path = Some(value()?),
                "--max-mb" => max_mb = value()?.parse().map_err(|_| "--max-mb: не число")?,
                "--max-seconds" => {
                    max_seconds = value()?.parse().map_err(|_| "--max-seconds: не число")?
                }
                "--audio" => audio = true,
                "--events" => events = Some(value()?.parse().map_err(|_| "--events: не число")?),
                "-h" | "--help" => return Err(String::new()),
                other => return Err(format!("невідома опція: {other}")),
            }
            Ok(())
        })();
        if let Err(e) = r {
            if e.is_empty() {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            eprintln!("помилка: {e}\n\n{USAGE}");
            return ExitCode::from(1);
        }
    }
    let (Some(host), Some(user)) = (host, user) else {
        eprintln!("помилка: потрібні --host і --user\n\n{USAGE}");
        return ExitCode::from(1);
    };
    let password = std::env::var("HIK_PASS").unwrap_or_default();
    if password.is_empty() {
        // Вхід без пароля — гарантовано невдала спроба, що наближає блокування користувача.
        eprintln!(
            "помилка: HIK_PASS не задано; задайте його: read -rs HIK_PASS && export HIK_PASS"
        );
        return ExitCode::from(1);
    }
    if insecure && !https {
        eprintln!("помилка: --insecure-tls працює лише з --https");
        return ExitCode::from(1);
    }
    if insecure {
        eprintln!("увага: без перевірки сертифіката (--insecure-tls)");
    }
    let mut cfg = Config::new(host, user, password);
    cfg.port = port;
    cfg.https = https;
    cfg.accept_invalid_certs = insecure;
    cfg.timeout = timeout;
    let client = match Client::new(cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("помилка: {e}");
            return ExitCode::from(2);
        }
    };

    if audio {
        return audio_report(&client);
    }
    if let Some(secs) = events {
        return listen(&client, Duration::from_secs(secs));
    }

    let t = Instant::now();
    let info = match client.device_info() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("deviceInfo: помилка: {e}");
            return ExitCode::from(2);
        }
    };
    let none = || "—".to_string();
    println!("адреса: {}", client.base_url());
    println!(
        "автентифікація: {}",
        client.auth_scheme().unwrap_or_else(|| "не потрібна".into())
    );
    println!(
        "deviceInfo за {:.0} мс:",
        t.elapsed().as_secs_f64() * 1000.0
    );
    println!("  назва: {}", info.device_name.clone().unwrap_or_else(none));
    println!("  тип: {}", info.device_type.clone().unwrap_or_else(none));
    println!("  модель: {}", info.model.clone().unwrap_or_else(none));
    println!(
        "  прошивка: {} ({})",
        info.firmware_version.clone().unwrap_or_else(none),
        info.firmware_released_date.clone().unwrap_or_else(none)
    );
    let serial = info.serial_number.clone().unwrap_or_default();
    println!(
        "  серійний номер: {}",
        if show_serial {
            serial
        } else {
            mask_serial(&serial)
        }
    );

    let t = Instant::now();
    let code = match client.channels() {
        Ok(found) => {
            println!(
                "канали за {:.0} мс, джерела: {}",
                t.elapsed().as_secs_f64() * 1000.0,
                found.sources.join(", ")
            );
            for c in &found.channels {
                let online = match c.online {
                    Some(true) => "є сигнал",
                    Some(false) => "немає сигналу",
                    None => "стан невідомий",
                };
                println!(
                    "  {:>3}  {:<8} {:<10} {:<15} {}",
                    c.id,
                    format!("{:?}", c.kind),
                    if c.enabled {
                        "увімкнено"
                    } else {
                        "вимкнено"
                    },
                    online,
                    c.label()
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("канали: помилка: {e}");
            ExitCode::from(3)
        }
    };
    let Some(channel) = search else {
        if download.is_some() || range.is_some() {
            eprintln!("помилка: --download і --download-range потребують --search");
            return ExitCode::from(1);
        }
        return code;
    };
    let period = match (&date, &from, &to) {
        (Some(d), None, None) => RecTime::parse(d).map(|f| (f, f.next_day())),
        (None, Some(f), Some(t)) => RecTime::parse(f).zip(RecTime::parse(t)),
        _ => None,
    };
    let Some((from, to)) = period else {
        eprintln!("помилка: для --search задайте --date YYYY-MM-DD або --from і --to");
        return ExitCode::from(1);
    };
    let t = Instant::now();
    let found = match client.search_kind(channel, from, to, kind.as_deref()) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("пошук: помилка: {e}");
            return ExitCode::from(4);
        }
    };
    // Відрізки різних типів перекриваються: рахувати об'єднання інтервалів.
    let mut spans: Vec<(i64, i64)> = found
        .segments
        .iter()
        .map(|s| {
            (
                s.start.seconds().max(from.seconds()),
                s.end.seconds().min(to.seconds()),
            )
        })
        .filter(|(a, b)| b > a)
        .collect();
    spans.sort_unstable();
    let mut total = 0u64;
    let mut cur: Option<(i64, i64)> = None;
    for (a, b) in spans {
        match cur {
            Some((ca, cb)) if a <= cb => cur = Some((ca, cb.max(b))),
            Some((ca, cb)) => {
                total += (cb - ca) as u64;
                cur = Some((a, b));
            }
            None => cur = Some((a, b)),
        }
    }
    if let Some((ca, cb)) = cur {
        total += (cb - ca) as u64;
    }
    println!(
        "пошук: канал {channel}, {from} … {to}: відрізків {}, сторінок {}, записано (без перекриттів) {} год {} хв, за {:.0} мс{}",
        found.segments.len(),
        found.pages,
        total / 3600,
        total % 3600 / 60,
        t.elapsed().as_secs_f64() * 1000.0,
        if found.without_metadata {
            ", без metadataList (тип запису невідомий)"
        } else {
            ""
        }
    );
    if let Some(e) = &found.incomplete {
        println!("  увага: пошук обірвався, список неповний: {e}");
    }
    for (a, b) in &found.unavailable {
        println!("  список недоступний (deviceError): {a} … {b}");
    }
    for (i, s) in found.segments.iter().enumerate() {
        println!(
            "  {:>4}  {} … {}  {:>6} с  {:<10} трек {}",
            i + 1,
            s.start,
            s.end,
            s.duration().as_secs(),
            s.kind.to_string(),
            s.track
        );
    }
    if let Some(first) = found.segments.first() {
        // Адреса без облікових даних (реєстратор їх туди не пише), лише для довідки.
        println!("  playbackURI першого: {}", first.playback_uri);
    }
    let Some(n) = download else {
        if range.is_some() {
            eprintln!("помилка: --download-range потребує --download N");
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    };
    let (Some(seg), Some(path)) = (
        n.checked_sub(1).and_then(|i| found.segments.get(i)),
        out_path,
    ) else {
        eprintln!("помилка: --download N потребує --out FILE і номера зі списку");
        return ExitCode::from(1);
    };
    let uri = match &range {
        None => seg.playback_uri.clone(),
        Some((a, b)) => match (RecTime::parse(a), RecTime::parse(b)) {
            (Some(a), Some(b)) if b > a => {
                let uri = hikview_isapi::with_range(&seg.playback_uri, &a, &b);
                println!(
                    "діапазон: {a} … {b} ({} с); адреса: {uri}",
                    b.seconds() - a.seconds()
                );
                uri
            }
            _ => {
                eprintln!(
                    "помилка: --download-range FROM TO: YYYY-MM-DDTHH:MM:SS, TO пізніше FROM"
                );
                return ExitCode::from(1);
            }
        },
    };
    let mut file = match std::fs::File::create(&path) {
        Ok(f) => std::io::BufWriter::new(f),
        Err(e) => {
            eprintln!("помилка: {path}: {e}");
            return ExitCode::from(1);
        }
    };
    let limit = max_mb * 1024 * 1024;
    let t = Instant::now();
    let mut next_report = 0u64;
    let result = client.download(&uri, &mut file, Duration::from_secs(max_seconds), |bytes| {
        if bytes >= next_report {
            eprint!("\r  завантажено {:.1} МБ", bytes as f64 / 1_048_576.0);
            next_report = bytes + 1_048_576;
        }
        bytes < limit
    });
    eprintln!();
    let _ = file.flush();
    match result {
        Ok(d) => {
            let secs = t.elapsed().as_secs_f64();
            println!(
                "завантаження ({}): {:.1} МБ за {:.1} с ({:.1} Мбіт/с), Content-Type: {}{}",
                d.method,
                d.bytes as f64 / 1_048_576.0,
                secs,
                d.bytes as f64 * 8.0 / 1e6 / secs.max(0.001),
                if d.content_type.is_empty() {
                    "—"
                } else {
                    &d.content_type
                },
                if d.stopped {
                    ", зупинено за лімітом --max-mb"
                } else {
                    ""
                }
            );
            println!("файл: {path}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            drop(file);
            let _ = std::fs::remove_file(&path);
            eprintln!("завантаження: помилка: {e}");
            ExitCode::from(5)
        }
    }
}

/// Слухати потік подій `duration` і друкувати події (Фаза 9.0).
fn listen(client: &Client, duration: Duration) -> ExitCode {
    use hikview_isapi::StreamItem;
    use std::collections::BTreeMap;
    let t = Instant::now();
    let (mut chunks, mut total) = (0u64, 0u64);
    let mut kinds: BTreeMap<(String, bool), u64> = BTreeMap::new();
    eprintln!("подій: слухаю {} с…", duration.as_secs());
    let r = client.alert_stream(duration, |item| {
        match item {
            StreamItem::Data => chunks += 1,
            StreamItem::Alert(a) => {
                total += 1;
                *kinds.entry((a.kind.clone(), a.active)).or_default() += 1;
                println!(
                    "{:>7.1} с  канал {:>3}  {:<16} {:<8}  {}  {}",
                    t.elapsed().as_secs_f64(),
                    a.channel.map_or("—".into(), |c| c.to_string()),
                    a.kind,
                    if a.active { "active" } else { "inactive" },
                    a.time.as_deref().unwrap_or("—"),
                    a.description.as_deref().unwrap_or("")
                );
            }
        }
        t.elapsed() < duration
    });
    eprintln!(
        "подій: {total} за {:.0} с, шматків без подій {chunks}",
        t.elapsed().as_secs_f64()
    );
    for ((kind, active), n) in &kinds {
        eprintln!(
            "  {kind:<16} {:<8} {n}",
            if *active { "active" } else { "inactive" }
        );
    }
    match r {
        Ok(()) | Err(hikview_isapi::IsapiError::Timeout(_)) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("помилка: {e}");
            ExitCode::from(2)
        }
    }
}

/// Звук кожного каналу (Фаза 10.2).
fn audio_report(client: &Client) -> ExitCode {
    let channels = match client.channels() {
        Ok(c) => c.channels,
        Err(e) => {
            eprintln!("помилка: канали: {e}");
            return ExitCode::from(2);
        }
    };
    let audio = |stream: u32| match client.stream_audio(stream) {
        Ok(Some(a)) => format!(
            "{} {}",
            if a.enabled {
                "увімкнено"
            } else {
                "вимкнено"
            },
            a.codec.as_deref().unwrap_or("?")
        ),
        Ok(None) => "немає".into(),
        Err(e) => format!("помилка: {e}"),
    };
    println!("канал  назва                 звук основного       звук додаткового");
    for ch in channels {
        println!(
            "{:>5}  {:<20}  {:<19}  {}",
            ch.id,
            ch.label(),
            audio(ch.id * 100 + 1),
            audio(ch.id * 100 + 2)
        );
    }
    ExitCode::SUCCESS
}
