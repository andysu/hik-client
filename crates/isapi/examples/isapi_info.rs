//! Опитати реєстратор через ISAPI: пристрій і список каналів.
//!
//!   read -rs HIK_PASS && export HIK_PASS
//!   cargo run --release -p hikview-isapi --example isapi_info -- --host IP --user USER
//!
//! Серійний номер маскується; `--show-serial` показує його повністю.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use hikview_isapi::{Client, Config, mask_serial};

const USAGE: &str = "\
isapi_info: пристрій і канали реєстратора через ISAPI

Використання:
  isapi_info --host IP --user USER [--port N] [--https [--insecure-tls]]
             [--timeout-ms N] [--show-serial]

Пароль — змінною середовища HIK_PASS.";

fn main() -> ExitCode {
    let mut host = None;
    let mut user = None;
    let mut port = None;
    let mut https = false;
    let mut insecure = false;
    let mut timeout = Duration::from_secs(5);
    let mut show_serial = false;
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
    match client.channels() {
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
    }
}
