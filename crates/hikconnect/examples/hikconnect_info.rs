//! Увійти в акаунт Hik-Connect і показати його пристрої з адресами.
//!
//!   read -rs HIKC_PASS && export HIKC_PASS
//!   cargo run --release -p hikview-hikconnect --example hikconnect_info -- --account LOGIN
//!
//! Серійні номери маскуються. `--shape` показує лише структуру відповіді списку (назви
//! полів і типи, без значень): її можна надіслати для звірки розбору.

use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hikview_hikconnect::{
    Client, Config, DEFAULT_HTTP_PORT, DEFAULT_RTSP_PORT, HikConnectError, TargetKind,
    new_feature_code, parse_devices, shape,
};

const USAGE: &str = "\
hikconnect_info: пристрої акаунта Hik-Connect і їхні адреси

Використання:
  hikconnect_info --account LOGIN [--code CODE] [--shape] [--base URL] [--timeout-ms N]

  --account LOGIN  логін акаунта (e-mail або телефон)
  --code CODE      код підтвердження, якщо сервер його вимагає
  --shape          показати структуру відповіді списку пристроїв без значень
  --base URL       адреса API (за замовчуванням https://api.hik-connect.com)

Пароль акаунта — змінною середовища HIKC_PASS. Ідентифікатор установки (featureCode) —
змінною HIKC_FEATURE; якщо її немає, створюється новий і друкується, щоб зберегти:
сервер прив'язує вхід до цього ідентифікатора.";

fn main() -> ExitCode {
    let mut account = None;
    let mut code = None;
    let mut show_shape = false;
    let mut base = None;
    let mut timeout = Duration::from_secs(15);
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg}: немає значення"));
        let r: Result<(), String> = (|| {
            match arg.as_str() {
                "--account" => account = Some(value()?),
                "--code" => code = Some(value()?),
                "--shape" => show_shape = true,
                "--base" => base = Some(value()?),
                "--timeout-ms" => {
                    timeout = Duration::from_millis(
                        value()?.parse().map_err(|_| "--timeout-ms: не число")?,
                    )
                }
                "-h" | "--help" => {
                    println!("{USAGE}");
                    std::process::exit(0);
                }
                other => return Err(format!("невідома опція: {other}")),
            }
            Ok(())
        })();
        if let Err(e) = r {
            eprintln!("помилка: {e}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    }
    let Some(account) = account else {
        eprintln!("помилка: потрібен --account\n\n{USAGE}");
        return ExitCode::FAILURE;
    };
    let Ok(password) = std::env::var("HIKC_PASS") else {
        eprintln!(
            "помилка: пароль акаунта — змінною HIKC_PASS (read -rs HIKC_PASS && export HIKC_PASS)"
        );
        return ExitCode::FAILURE;
    };
    let feature = match std::env::var("HIKC_FEATURE") {
        Ok(f) if !f.trim().is_empty() => f.trim().to_string(),
        _ => {
            let f = new_feature_code();
            println!(
                "новий ідентифікатор установки; для наступних запусків: export HIKC_FEATURE={f}"
            );
            f
        }
    };

    let mut cfg = Config::new(feature);
    if let Some(b) = base {
        cfg.base_url = b;
    }
    cfg.timeout = timeout;
    let client = match Client::new(cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("помилка: {e}");
            return ExitCode::FAILURE;
        }
    };

    let t = Instant::now();
    let session = match client.login(&account, &password, code.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("вхід: помилка: {e}");
            if e == HikConnectError::VerificationRequired {
                eprintln!("повторіть з --code CODE (код прийде SMS або e-mail)");
            }
            return ExitCode::FAILURE;
        }
    };
    println!(
        "вхід за {} мс, сервер: {}",
        t.elapsed().as_millis(),
        session.base_url
    );
    match session.expires_at {
        Some(exp) => {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            println!(
                "сесія дійсна ще {} хв, оновлення сесії: {}",
                exp.saturating_sub(now) / 60,
                if session.refresh_id.is_empty() {
                    "немає"
                } else {
                    "є"
                }
            );
        }
        None => println!("термін сесії сервер не повідомив"),
    }

    let t = Instant::now();
    let pages = match client.device_pages(&session) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("список пристроїв: помилка: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "список за {} мс, сторінок {}",
        t.elapsed().as_millis(),
        pages.len()
    );
    if show_shape {
        for (i, page) in pages.iter().enumerate() {
            println!("--- структура сторінки {} ---\n{}", i + 1, shape(page));
        }
    }

    let devices: Vec<_> = pages.iter().flat_map(parse_devices).collect();
    println!("пристроїв: {}", devices.len());
    for d in &devices {
        let online = match d.online {
            Some(true) => "у мережі",
            Some(false) => "не в мережі",
            None => "статус невідомий",
        };
        println!(
            "\n{}  [{}]  {}  {}  {online}",
            if d.name.is_empty() {
                "(без назви)"
            } else {
                &d.name
            },
            d.masked_serial(),
            if d.device_type.is_empty() {
                "—"
            } else {
                &d.device_type
            },
            d.version
        );
        let targets = d.targets();
        if targets.is_empty() {
            println!("  адрес немає: пряме підключення неможливе");
        }
        for (i, t) in targets.iter().enumerate() {
            let from_api = |api: Option<u16>, default: u16| match api {
                Some(_) => String::new(),
                None => format!(" (стандартний {default})"),
            };
            let a = match t.kind {
                TargetKind::Ddns => &d.ddns,
                TargetKind::Net => &d.net,
                TargetKind::Local => &d.local,
            };
            println!(
                "  {}. {}: {}  ISAPI {}{}  RTSP {}{}",
                i + 1,
                t.kind.label(),
                t.host,
                t.http_port,
                from_api(a.http_port, DEFAULT_HTTP_PORT),
                t.rtsp_port,
                from_api(a.rtsp_port, DEFAULT_RTSP_PORT),
            );
        }
        if !d.channels.is_empty() {
            let names: Vec<String> = d
                .channels
                .iter()
                .map(|c| format!("{} {}", c.number, c.name))
                .collect();
            println!("  камери: {}", names.join(", "));
        }
    }
    ExitCode::SUCCESS
}
