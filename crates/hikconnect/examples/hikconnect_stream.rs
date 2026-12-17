//! Етап 11.8 (дослідження): відео каналів через ретранслятор Hik-Connect (VTM/VTDU) і
//! заміри: час відкриття, кадри, інтервали між кадрами, відставання від міток RTP.
//!
//!   read -rs HIKC_PASS && export HIKC_PASS
//!   cargo run --release -p hikview-hikconnect --example hikconnect_stream -- \
//!       --account LOGIN --device NAME --channels 1-4 --seconds 60 --out-dir /tmp/x
//!
//! Друкує кроки з часом, без токенів, сесій, ключів і повних серійних номерів. Кожен
//! канал — окреме з'єднання в окремому потоці. З `--out-dir` пишуться `chN-sub.h264` або
//! `chN-sub.h265` за кодеком потоку (Annex B, розшифровані позначені NAL; ключ — за першим
//! позначеним набором параметрів, VPS або SPS, код перевірки
//! — змінною HIKC_VERIFY) і `chN-sub.packets` (пакети потоку з 4-байтною довжиною перед кожним).

use std::io::Write;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hikview_hikconnect::ps;
use hikview_hikconnect::records;
use hikview_hikconnect::relay;
use hikview_hikconnect::video;
use hikview_hikconnect::vtm::{self, LiveUrl, Transport, channel, code};
use hikview_hikconnect::{Client, Config, HikConnectError, Value, mask_tail, new_feature_code};

const USAGE: &str = "\
hikconnect_stream: відео каналів через ретранслятор Hik-Connect, заміри (дослідження)

Використання:
  hikconnect_stream --account LOGIN --device NAME [опції]

  --account LOGIN   логін акаунта (e-mail або телефон)
  --device NAME     пристрій: частина назви або серійний номер
  --channels LIST   канали: 1 або 1,3,5 або 1-4 (за замовчуванням 1)
  --stream S        sub або main (за замовчуванням sub)
  --seconds N       тривалість (за замовчуванням 10)
  --interval N      проміжна статистика кожні N с (за замовчуванням 5; 0 — вимкнути)
  --out-dir DIR     записати chN-<потік>.h264 або .h265 (за кодеком) і .packets у цю теку
  --playback FROM   архів замість живого потоку: з місцевого часу пристрою
                    YYYY-MM-DDTHH:MM:SS (потрібен і --to)
  --to TO           кінець відрізка архіву, той самий формат
  --records         спершу знайти записи в цьому відрізку через API хмари і взяти
                    для архіву час першого знайденого запису
  --index-channel N канал для пошуку записів (за замовчуванням перший з --channels;
                    0 — як для одиночних камер у pyEzvizApi)
  --list            лише показати ресурси ретранслятора для пристрою
  --code CODE       код підтвердження входу, якщо сервер його вимагає
  --timeout-ms N    таймаут запитів і з'єднань (за замовчуванням 15000)

Пароль акаунта — HIKC_PASS, ідентифікатор установки — HIKC_FEATURE. Код перевірки
пристрою (шифрування відео) — HIKC_VERIFY: пробуються ключ, який хмара видає за кодом,
і сам код; ключі не друкуються.";

struct Opts {
    account: String,
    device: String,
    channels: Vec<u32>,
    stream: u32,
    seconds: u64,
    interval: u64,
    /// Початок і кінець архіву у вигляді для адреси (`20261216T201500Z`).
    playback: Option<(String, String)>,
    out_dir: Option<String>,
    list: bool,
    records: bool,
    index_channel: Option<u32>,
    /// Відрізок архіву як введено (`YYYY-MM-DDTHH:MM:SS`), для пошуку записів.
    window: Option<(String, String)>,
    code: Option<String>,
    timeout: Duration,
}

fn parse() -> Result<Opts, String> {
    let mut o = Opts {
        account: String::new(),
        device: String::new(),
        channels: vec![1],
        stream: 2,
        seconds: 10,
        interval: 5,
        playback: None,
        out_dir: None,
        list: false,
        records: false,
        index_channel: None,
        window: None,
        code: None,
        timeout: Duration::from_secs(15),
    };
    let (mut from, mut to) = (None, None);
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg}: немає значення"));
        match arg.as_str() {
            "--account" => o.account = value()?,
            "--device" => o.device = value()?,
            "--channel" | "--channels" => o.channels = parse_channels(&value()?)?,
            "--stream" => {
                o.stream = match value()?.as_str() {
                    "main" => 1,
                    "sub" => 2,
                    _ => return Err("--stream: main або sub".into()),
                }
            }
            "--seconds" => o.seconds = value()?.parse().map_err(|_| "--seconds: не число")?,
            "--interval" => o.interval = value()?.parse().map_err(|_| "--interval: не число")?,
            "--out-dir" => o.out_dir = Some(value()?),
            "--playback" => from = Some(value()?),
            "--to" => to = Some(value()?),
            "--list" => o.list = true,
            "--records" => o.records = true,
            "--index-channel" => {
                let v = it.next().ok_or("--index-channel без значення")?;
                o.index_channel = Some(v.parse().map_err(|_| "--index-channel: число")?);
            }
            "--code" => o.code = Some(value()?),
            "--timeout-ms" => {
                o.timeout =
                    Duration::from_millis(value()?.parse().map_err(|_| "--timeout-ms: не число")?)
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("невідома опція: {other}")),
        }
    }
    o.playback = match (from, to) {
        (None, None) => None,
        (Some(f), Some(t)) => {
            let bad = |x: &str| format!("неправильний час «{x}», потрібно YYYY-MM-DDTHH:MM:SS");
            let (b, e) = (
                vtm::playback_time(&f).ok_or_else(|| bad(&f))?,
                vtm::playback_time(&t).ok_or_else(|| bad(&t))?,
            );
            // Однаковий формат фіксованої довжини: рядки порівнюються як час.
            if e <= b {
                return Err("--to має бути пізніше за --playback".into());
            }
            o.window = Some((f.trim().replace(' ', "T"), t.trim().replace(' ', "T")));
            Some((b, e))
        }
        _ => return Err("--playback і --to задаються разом".into()),
    };
    if o.account.is_empty() || o.device.is_empty() {
        return Err("потрібні --account і --device".into());
    }
    Ok(o)
}

/// `1`, `1,3,5`, `1-4` або їх поєднання; канали від 1, не більше 64.
fn parse_channels(s: &str) -> Result<Vec<u32>, String> {
    let bad = || format!("--channels: неправильний список «{s}»");
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => (part, part),
        };
        let (a, b): (u32, u32) = (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?);
        if a == 0 || b < a || b - a >= 64 {
            return Err(bad());
        }
        for c in a..=b {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    if out.is_empty() || out.len() > 64 {
        return Err(bad());
    }
    Ok(out)
}

fn main() -> ExitCode {
    let o = match parse() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("помилка: {e}\n\n{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match run(&o) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("помилка: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Назви каналів бувають «camera N@СЕРІЙНИЙ»: частину після `@` замаскувати.
fn mask_name(name: &str) -> String {
    match name.split_once('@') {
        Some((a, b)) => format!("{a}@{}", mask_tail(b, 4)),
        None => name.to_owned(),
    }
}

fn ms(t: Instant) -> u128 {
    t.elapsed().as_millis()
}

fn run(o: &Opts) -> Result<(), String> {
    let password = std::env::var("HIKC_PASS").map_err(|_| "пароль акаунта — змінною HIKC_PASS")?;
    let feature = match std::env::var("HIKC_FEATURE") {
        Ok(f) if !f.trim().is_empty() => f.trim().to_owned(),
        _ => {
            let f = new_feature_code();
            println!(
                "новий ідентифікатор установки; для наступних запусків: export HIKC_FEATURE={f}"
            );
            f
        }
    };
    let mut cfg = Config::new(feature);
    cfg.timeout = o.timeout;
    let client = Client::new(cfg).map_err(|e| e.to_string())?;
    let start = Instant::now();

    let session = client
        .login(&o.account, &password, o.code.as_deref())
        .map_err(|e| {
            if e == HikConnectError::VerificationRequired {
                format!("вхід: {e}; повторіть з --code CODE")
            } else {
                format!("вхід: {e}")
            }
        })?;
    println!("[{:>5} мс] вхід, сервер {}", ms(start), session.base_url);

    let devices = client
        .devices(&session)
        .map_err(|e| format!("список: {e}"))?;
    let want = o.device.to_lowercase();
    let matches: Vec<_> = devices
        .iter()
        .filter(|d| {
            d.serial.eq_ignore_ascii_case(&o.device) || d.name.to_lowercase().contains(&want)
        })
        .collect();
    // Точний збіг назви чи серійного номера важливіший за частковий.
    let exact: Vec<_> = matches
        .iter()
        .copied()
        .filter(|d| d.serial.eq_ignore_ascii_case(&o.device) || d.name.to_lowercase() == want)
        .collect();
    let matches = if exact.len() == 1 { exact } else { matches };
    let dev = match matches.as_slice() {
        [d] => *d,
        [] => return Err(format!("пристрій «{}» не знайдено", o.device)),
        many => {
            return Err(format!(
                "«{}» підходить до кількох пристроїв: {}",
                o.device,
                many.iter()
                    .map(|d| format!("{} [{}]", d.name, d.masked_serial()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    };
    println!(
        "[{:>5} мс] пристрій {} [{}], {}, {}",
        ms(start),
        dev.name,
        dev.masked_serial(),
        dev.device_type,
        match dev.online {
            Some(true) => "у мережі",
            Some(false) => "не в мережі",
            None => "стан невідомий",
        }
    );

    // Кандидати ключа: ключ від хмари за кодом перевірки і сам код. Котрий підходить,
    // видно з першого VPS або SPS (сам ключ не друкується).
    let mut keys: Vec<(&'static str, [u8; 16])> = Vec::new();
    if let Ok(check) = std::env::var("HIKC_VERIFY") {
        let check = check.trim().to_owned();
        match client.encrypt_key(&session, &dev.serial, &check) {
            Ok(k) => {
                println!("[{:>5} мс] ключ розшифровки від хмари отримано", ms(start));
                keys.push(("ключ від хмари", video::key_from_str(&k)));
            }
            Err(e) => println!("[{:>5} мс] ключ розшифровки від хмари: {e}", ms(start)),
        }
        keys.push(("код перевірки", video::key_from_str(&check)));
    }

    let res = client
        .vtm_resources(&session)
        .map_err(|e| format!("ресурси ретранслятора: {e}"))?;
    let infos: Vec<&Value> = res
        .get("resourceInfos")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|r| {
                    r.get("deviceSerial")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.eq_ignore_ascii_case(&dev.serial))
                })
                .collect()
        })
        .unwrap_or_default();
    let vtms = res.get("VTM").and_then(Value::as_object);
    println!(
        "[{:>5} мс] ресурсів ретранслятора для пристрою: {} (усього серверів VTM: {})",
        ms(start),
        infos.len(),
        vtms.map_or(0, |m| m.len())
    );
    let text = |v: Option<&Value>| match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    for r in &infos {
        let id = text(r.get("resourceId"));
        let biz = text(r.get("streamBizUrl"));
        let has_vtm = vtms.is_some_and(|m| m.contains_key(&id));
        println!(
            "  канал {:>3}  назва «{}»  streamBizUrl: {} симв.  сервер VTM: {}",
            text(r.get("localIndex")),
            // Назви на кшталт «camera 11@СЕРІЙНИЙ»: серійний номер замаскувати.
            mask_name(&text(r.get("resourceName"))),
            biz.len(),
            if has_vtm { "є" } else { "немає" }
        );
    }
    if o.list {
        return Ok(());
    }
    let mut o_playback = o.playback.clone();
    if o.records {
        let (from, to) = o
            .window
            .as_ref()
            .ok_or("--records потребує --playback і --to")?;
        let ch = o.index_channel.unwrap_or(o.channels[0]);
        match client.records(&session, &dev.serial, ch, from, to, 100) {
            Ok(root) => {
                let found = report_records(&root);
                println!(
                    "[{:>5} мс] к{ch}: записів у відрізку: {}",
                    ms(start),
                    found.len()
                );
                if let Some((b, e)) = found.first() {
                    // Відрізок архіву — перетин першого запису з введеним відрізком.
                    let (wb, we) = o.playback.clone().unwrap_or_default();
                    let b = if *b > wb { b.clone() } else { wb };
                    let e = if *e < we { e.clone() } else { we };
                    if b < e {
                        println!(
                            "[{:>5} мс] архів беру за першим записом: {b} … {e}",
                            ms(start)
                        );
                        o_playback = Some((b, e));
                    }
                }
            }
            Err(e) => println!("[{:>5} мс] к{ch}: пошук записів: {e}", ms(start)),
        }
    }

    // Для кожного каналу: сервер, токен VTDU, адреса потоку.
    let mut tokens: Vec<String> = Vec::new();
    let mut jobs = Vec::new();
    for &ch in &o.channels {
        let resource = infos
            .iter()
            .find(|r| text(r.get("localIndex")) == ch.to_string())
            .ok_or_else(|| format!("немає ресурсу для каналу {ch}"))?;
        let resource_id = text(resource.get("resourceId"));
        let biz = text(resource.get("streamBizUrl"));
        let mut server = vtms
            .and_then(|m| m.get(&resource_id))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        match client.stream_server_config(&session, &dev.serial, ch) {
            Ok(Value::Object(m)) => server.extend(m),
            Ok(_) => {}
            Err(e) => println!(
                "[{:>5} мс] к{ch}: /v3/streaming/vtm: {e}; сервер зі списку ресурсів",
                ms(start)
            ),
        }
        let host = ["externalIp", "domain", "internalIp"]
            .iter()
            .map(|k| text(server.get(*k)))
            .find(|h| !h.trim().is_empty())
            .ok_or_else(|| format!("к{ch}: немає адреси сервера VTM"))?;
        let port: u16 = text(server.get("port"))
            .parse()
            .map_err(|_| format!("к{ch}: немає порту сервера VTM"))?;
        if tokens.is_empty() {
            let (t, from) = client
                .vtdu_tokens(&session)
                .map_err(|e| format!("токени VTDU: {e}"))?;
            println!(
                "[{:>5} мс] токенів VTDU: {} (через {from})",
                ms(start),
                t.len()
            );
            tokens = t;
            if tokens.is_empty() {
                return Err("токени VTDU: порожній список".into());
            }
        }
        let token = tokens.remove(0);
        println!("[{:>5} мс] к{ch}: сервер VTM {host}:{port}", ms(start));
        let lu = LiveUrl {
            host: &host,
            port,
            serial: &dev.serial,
            stream_biz_url: &biz,
            vtdu_token: &token,
            channel: ch,
            stream: o.stream,
            client_type: 55,
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
        };
        let url = match &o_playback {
            Some((b, e)) => vtm::playback_url(&lu, b, e),
            None => vtm::live_url(&lu),
        };
        jobs.push((ch, url));
    }

    let kind = match (o.stream, o.playback.is_some()) {
        (1, false) => "main",
        (_, false) => "sub",
        (1, true) => "archive-main",
        (_, true) => "archive-sub",
    };
    let playback = o.playback.is_some();
    let keys = std::sync::Arc::new(keys);
    let handles: Vec<_> = jobs
        .into_iter()
        .map(|(ch, url)| {
            let keys = keys.clone();
            let out = o
                .out_dir
                .as_ref()
                .map(|d| std::path::Path::new(d).join(format!("ch{ch}-{kind}")));
            let (seconds, timeout, interval) = (o.seconds, o.timeout, o.interval);
            std::thread::spawn(move || {
                capture(
                    ch, &url, &keys, out, seconds, timeout, interval, playback, start,
                )
            })
        })
        .collect();
    let mut all = Vec::new();
    for (h, &ch) in handles.into_iter().zip(&o.channels) {
        match h.join() {
            Ok(Ok(s)) => all.push((ch, s)),
            Ok(Err(e)) => println!("к{ch}: помилка: {e}"),
            Err(_) => println!("к{ch}: потік завершився аварійно"),
        }
    }

    println!("\nпідсумок ({} потік):", kind);
    for (ch, s) in &all {
        s.print(*ch);
    }
    let ok = all.iter().filter(|(_, s)| s.frames > 0).count();
    println!(
        "  каналів з відео: {ok} з {}; разом {:.0} кбіт/с",
        o.channels.len(),
        all.iter().map(|(_, s)| s.kbps()).sum::<f64>()
    );
    Ok(())
}

/// Підсумок одного каналу.
#[derive(Default)]
struct Stats {
    open_ms: u128,
    redirects: usize,
    first_frame_ms: Option<u128>,
    secs: f64,
    packets: u64,
    bytes: u64,
    frames: u64,
    keyframes: u64,
    decrypted: u64,
    /// Позначені зашифрованими, але ключ ще невідомий — пропущено.
    undecryptable: u64,
    depack: video::DepackStats,
    /// Інтервали між кадрами за годинником комп'ютера, мс.
    intervals: Vec<f64>,
    /// Відставання кадру від його мітки RTP відносно найменшого, мс.
    lag: Vec<f64>,
    key: &'static str,
    ended: Option<String>,
    /// Вміст першого пакета потоку (RTP, MPEG-PS…).
    transport: Option<&'static str>,
    /// Пакетів на каналі архіву (0x02).
    playback_packets: u64,
    /// Медіачас першого і останнього кадру за мітками RTP, мс.
    media_first: Option<f64>,
    media_last: Option<f64>,
}

impl Stats {
    fn kbps(&self) -> f64 {
        self.bytes as f64 * 8.0 / 1000.0 / self.secs.max(0.001)
    }

    fn print(&self, ch: u32) {
        println!(
            "  к{ch}: відкрито за {} мс (перенаправлень {}), перший кадр через {} мс; {}",
            self.open_ms,
            self.redirects,
            self.first_frame_ms.map_or("—".into(), |v| v.to_string()),
            self.key
        );
        println!(
            "      кадрів {} ({:.1} к/с), ключових {}, {:.0} кбіт/с; розшифровано NAL {}, \
             пропущено без ключа {}; RTP: втрачено {}, незібраних {}, пошкоджених {}",
            self.frames,
            self.frames as f64 / self.secs.max(0.001),
            self.keyframes,
            self.kbps(),
            self.decrypted,
            self.undecryptable,
            self.depack.lost,
            self.depack.dropped,
            self.depack.malformed
        );
        let mut iv = self.intervals.clone();
        let mut lag = self.lag.clone();
        println!(
            "      інтервал між кадрами, мс: медіана {}, p95 {}, макс {}; пауз понад 1 с: {}",
            pct(&mut iv, 0.5),
            pct(&mut iv, 0.95),
            pct(&mut iv, 1.0),
            self.intervals.iter().filter(|&&v| v > 1000.0).count()
        );
        println!(
            "      відставання від міток RTP, мс: медіана {}, p95 {}, макс {}, наприкінці {}",
            pct(&mut lag, 0.5),
            pct(&mut lag, 0.95),
            pct(&mut lag, 1.0),
            self.lag.last().map_or("—".into(), |v| format!("{v:.0}"))
        );
        println!(
            "      пакетів {} (з них на каналі архіву {}), вміст: {}; медіачас кадрів {:.1} с \
             за {:.1} с",
            self.packets,
            self.playback_packets,
            self.transport.unwrap_or("—"),
            match (self.media_first, self.media_last) {
                (Some(a), Some(b)) => (b - a) / 1000.0,
                _ => 0.0,
            },
            self.secs
        );
        if let Some(e) = &self.ended {
            println!("      потік перервано: {e}");
        }
    }
}

fn pct(v: &mut [f64], q: f64) -> String {
    if v.is_empty() {
        return "—".into();
    }
    v.sort_by(f64::total_cmp);
    let i = ((v.len() - 1) as f64 * q).round() as usize;
    format!("{:.0}", v[i])
}

/// Розібрати відповідь пошуку записів: друкує структуру (назви полів і типи) і перші
/// записи (лише час і назви полів); повертає відрізки у вигляді для `playback_url`.
fn report_records(root: &Value) -> Vec<(String, String)> {
    let kind = |v: &Value| match v {
        Value::Null => "null".to_owned(),
        Value::Bool(_) => "логічне".to_owned(),
        Value::Number(_) => "число".to_owned(),
        Value::String(s) => format!("рядок ({} симв.)", s.chars().count()),
        Value::Array(a) => format!("масив ×{}", a.len()),
        Value::Object(_) => "об'єкт".to_owned(),
    };
    if let Some(m) = root.as_object() {
        let keys: Vec<String> = m.iter().map(|(k, v)| format!("{k}: {}", kind(v))).collect();
        println!("  відповідь: {}", keys.join(", "));
    }
    // Розпакований стиснутий рядок живе до кінця функції.
    let unpacked: Value;
    let list: &[Value] = match records::find(root) {
        None => {
            println!("  записів у відповіді не знайдено");
            return Vec::new();
        }
        Some(records::Found::Empty) => return Vec::new(),
        Some(records::Found::List(a)) => a,
        Some(records::Found::Packed { key, text }) => {
            println!("  поле {key}: стиснутий рядок {} симв.", text.len());
            let bytes = match records::unpack(text) {
                Ok(b) => b,
                Err(e) => {
                    println!("  {e}");
                    return Vec::new();
                }
            };
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(v) => {
                    println!(
                        "  розпаковано {} байтів, JSON; структура без значень:\n{}",
                        bytes.len(),
                        hikview_hikconnect::shape(&v)
                    );
                    unpacked = v;
                }
                Err(_) => {
                    // Не JSON: лише розмір і перші байти (заголовок формату).
                    let head: Vec<String> =
                        bytes.iter().take(16).map(|b| format!("{b:02x}")).collect();
                    println!(
                        "  розпаковано {} байтів, не JSON; перші байти: {}",
                        bytes.len(),
                        head.join(" ")
                    );
                    return Vec::new();
                }
            }
            match &unpacked {
                Value::Array(a) => a,
                v => match records::find(v) {
                    Some(records::Found::List(a)) => a,
                    _ => return Vec::new(),
                },
            }
        }
    };
    let time = |r: &Value, keys: &[&str]| {
        keys.iter().find_map(|k| match r.get(*k) {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => None,
        })
    };
    let native = |t: &str| {
        vtm::playback_time(t).or_else(|| {
            let ok = t.len() == 16 && t.ends_with('Z') && t.as_bytes()[8] == b'T';
            ok.then(|| t.to_owned())
        })
    };
    let mut out = Vec::new();
    for (i, r) in list.iter().enumerate() {
        let b = time(r, &["B", "begin", "startTime", "beginTime"]).unwrap_or_default();
        let e = time(r, &["E", "end", "stopTime", "endTime"]).unwrap_or_default();
        if i < 5 {
            let fields: Vec<&str> = r
                .as_object()
                .map(|m| m.keys().map(String::as_str).collect())
                .unwrap_or_default();
            println!("  запис {}: {b} … {e}  поля: {}", i + 1, fields.join(", "));
        }
        if let (Some(b), Some(e)) = (native(&b), native(&e)) {
            out.push((b, e));
        }
    }
    if list.len() > 5 {
        println!("  … ще {}", list.len() - 5);
    }
    out
}

/// Записати пакет із довжиною (4 байти, big-endian): межі пакетів зберігаються.
fn write_framed(f: &mut std::fs::File, body: &[u8]) -> std::io::Result<()> {
    f.write_all(&(body.len() as u32).to_be_bytes())?;
    f.write_all(body)
}

#[allow(clippy::too_many_arguments)]
fn capture(
    ch: u32,
    url: &str,
    keys: &[(&'static str, [u8; 16])],
    out: Option<std::path::PathBuf>,
    seconds: u64,
    timeout: Duration,
    interval: u64,
    playback: bool,
    start: Instant,
) -> Result<Stats, String> {
    let mut st = Stats {
        key: "відео без шифрування",
        ..Default::default()
    };
    let t_open = Instant::now();
    let (mut conn, info, redirects) =
        vtm::open_with(url, timeout, playback.then_some(10)).map_err(|e| format!("VTM: {e}"))?;
    st.open_ms = t_open.elapsed().as_millis();
    st.redirects = redirects;
    if let Some(r) = info.result.filter(|&r| r != 0) {
        return Err(format!(
            "сервер відмовив у потоці: код {r}{}, перенаправлень {redirects}",
            relay::result_hint(r)
        ));
    }
    println!(
        "[{:>5} мс] к{ch}: потік відкрито за {} мс",
        ms(start),
        st.open_ms
    );
    let ssn = info.stream_ssn.clone().unwrap_or_default();
    // Файл елементарного потоку створюється, коли стане відомий кодек.
    let mut es: Option<std::fs::File> = None;
    let mut codec: Option<video::Codec> = None;
    let mut raw = match &out {
        Some(p) => {
            Some(std::fs::File::create(p.with_extension("packets")).map_err(|e| format!("{e}"))?)
        }
        None => None,
    };
    let decryptors: Vec<video::Decryptor> =
        keys.iter().map(|(_, k)| video::Decryptor::new(k)).collect();
    let mut depack = video::Depacketizer::new();
    // Архів реєстратора приходить як MPEG-PS.
    let mut demux = ps::PsDemuxer::new();
    let mut splitter: ps::NalSplitter<(bool, f64)> = ps::NalSplitter::new();
    let mut ps_media = 0.0f64;
    let mut started = false;
    // Ключ визначається за першим позначеним набором параметрів: None — ще невідомий.
    let mut key: Option<usize> = None;
    // Ключ уже вибрано або визнано, що жоден не підходить.
    let mut key_decided = false;
    conn.get_mut()
        .set_read_timeout(Some(Duration::from_millis(500)))
        .map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let until = t0
        .checked_add(Duration::from_secs(seconds))
        .ok_or("--seconds: завелике значення")?;
    let mut next_keepalive = t0 + Duration::from_secs(5);
    let mut next_report = t0 + Duration::from_secs(interval.max(1));
    let mut last_frame: Option<Instant> = None;
    // Найменше (прихід − мітка RTP): відставання рахується від нього.
    let mut base: Option<f64> = None;
    let mut rtp_wrap = (0u32, 0u64);
    let mut frames_at_report = 0u64;
    while Instant::now() < until {
        if interval > 0 && Instant::now() >= next_report {
            next_report += Duration::from_secs(interval);
            println!(
                "[{:>5} мс] к{ch}: кадрів {} (+{}), {:.0} кбіт/с, відставання {} мс",
                ms(start),
                st.frames,
                st.frames - frames_at_report,
                st.bytes as f64 * 8.0 / 1000.0 / t0.elapsed().as_secs_f64(),
                st.lag.last().map_or("—".into(), |v| format!("{v:.0}"))
            );
            frames_at_report = st.frames;
        }
        if !ssn.is_empty() && Instant::now() >= next_keepalive {
            if let Err(e) = conn.send(
                &vtm::keepalive_request(&ssn),
                channel::MESSAGE,
                code::KEEPALIVE_REQ,
            ) {
                st.ended = Some(format!("keepalive: {e}"));
                break;
            }
            next_keepalive += Duration::from_secs(5);
        }
        let p = match conn.read() {
            Ok(p) => p,
            Err(HikConnectError::Timeout(_)) => continue,
            Err(e) => {
                st.ended = Some(format!("{e} на {:.1} с", t0.elapsed().as_secs_f64()));
                break;
            }
        };
        if !matches!(p.channel, channel::STREAM | channel::PLAYBACK_STREAM) {
            continue;
        }
        let now = Instant::now();
        st.packets += 1;
        st.bytes += p.body.len() as u64;
        if p.channel == channel::PLAYBACK_STREAM {
            st.playback_packets += 1;
        }
        // Вміст визначається за першим пакетом, який вдалося розпізнати; MPEG-PS — за
        // будь-яким стартовим кодом PS (пакет, PSM, PES), не лише за заголовком пакета.
        if st.transport.is_none() {
            st.transport = if ps::looks_like_ps(&p.body) {
                Some("MPEG-PS")
            } else {
                match vtm::detect_transport(&p.body) {
                    Transport::Rtp => Some("RTP"),
                    Transport::MpegPs => Some("MPEG-PS"),
                    Transport::MpegTs => Some("MPEG-TS"),
                    Transport::Unknown => None,
                }
            };
        }
        if let Some(f) = raw.as_mut() {
            write_framed(f, &p.body).map_err(|e| e.to_string())?;
        }
        // NAL, позначка шифрування і медіачас (мс).
        let mut nals: Vec<(Vec<u8>, bool, f64)> = Vec::new();
        if st.transport == Some("MPEG-PS") {
            let mut video = Vec::new();
            demux.push(&p.body, &mut |pes| {
                if pes.stream_id == ps::VIDEO_ID {
                    video.push(pes);
                }
            });
            for pes in video {
                if let Some(pts) = pes.pts {
                    ps_media = pts as f64 / 90.0;
                }
                // Мітка — PES зі стартовим кодом NAL: позначка шифрування і його PTS.
                splitter.push(&pes.payload, (pes.scrambled, ps_media), &mut |n, (e, m)| {
                    nals.push((n, e, m))
                });
            }
        } else {
            let Some(r) = video::parse_rtp(&p.body) else {
                continue;
            };
            if r.payload_type != video::PT_VIDEO {
                continue;
            }
            // Мітка RTP (90 кГц) з урахуванням переповнення 32 біт.
            let (last_ts, wraps) = &mut rtp_wrap;
            if r.timestamp < *last_ts && *last_ts - r.timestamp > u32::MAX / 2 {
                *wraps += 1;
            }
            *last_ts = r.timestamp;
            let media_ms = ((*wraps << 32) + u64::from(r.timestamp)) as f64 / 90.0;
            depack.push(r.sequence, r.payload, r.hik_encrypted(), &mut |n, e| {
                nals.push((n, e, media_ms))
            });
        }
        for (mut nal, flagged, media_ms) in nals {
            // Кодек: з розбору RTP або (MPEG-PS) за першим набором параметрів.
            let Some(c) = codec
                .or_else(|| depack.codec())
                .or_else(|| video::detect_codec(&nal))
            else {
                continue;
            };
            let t = c.nal_type(&nal).unwrap_or(0);
            let param_set = t == c.first_param_set();
            if !started {
                if !param_set {
                    continue;
                }
                started = true;
                codec = Some(c);
                println!("[{:>5} мс] к{ch}: кодек {}", ms(start), c.name());
                if let Some(p) = &out {
                    es = Some(
                        std::fs::File::create(p.with_extension(c.name()))
                            .map_err(|e| format!("{e}"))?,
                    );
                }
            }
            if flagged {
                // Ключ — за першим позначеним NAL, на якому є що перевірити: набір
                // параметрів довший за блок AES або (H.264) інший NAL — за збігом заголовка
                // з відкритою копією (з чужим ключем так буває раз на 256).
                if !key_decided {
                    let checks: Vec<video::KeyCheck> =
                        decryptors.iter().map(|d| d.check_key(c, &nal)).collect();
                    if keys.is_empty() || checks.iter().any(|k| *k != video::KeyCheck::Unknown) {
                        key_decided = true;
                        key = checks.iter().position(|k| {
                            matches!(k, video::KeyCheck::Valid | video::KeyCheck::Likely)
                        });
                        st.key = match key {
                            Some(i) => keys[i].0,
                            None => "ключ не підійшов",
                        };
                        println!(
                            "[{:>5} мс] к{ch}: відео {} зашифроване, {}",
                            ms(start),
                            c.name(),
                            match key {
                                Some(i) => format!("підійшов {}", keys[i].0),
                                None if keys.is_empty() => "HIKC_VERIFY не задано".into(),
                                None => "жоден ключ не підійшов".into(),
                            }
                        );
                    }
                }
                // Поки ключ не вибрано, NAL короткий: шифротексту в ньому немає, і
                // «розшифровка» будь-яким ключем лише прибирає копію заголовка H.264.
                match key.or((!key_decided).then_some(0)) {
                    Some(i) => {
                        decryptors[i].decrypt_nal(c, &mut nal);
                        st.decrypted += 1;
                    }
                    None => {
                        st.undecryptable += 1;
                        continue;
                    }
                }
            }
            if let Some(key_frame) = frame_start(c, &nal) {
                st.frames += 1;
                st.media_first.get_or_insert(media_ms);
                st.media_last = Some(media_ms);
                if key_frame {
                    st.keyframes += 1;
                }
                st.first_frame_ms
                    .get_or_insert(t_open.elapsed().as_millis());
                if let Some(prev) = last_frame {
                    st.intervals.push((now - prev).as_secs_f64() * 1000.0);
                }
                last_frame = Some(now);
                let offset = t0.elapsed().as_secs_f64() * 1000.0 - media_ms;
                let b = *base.get_or_insert(offset);
                if offset < b {
                    // Новий мінімум: попередні відставання зсуваються.
                    let d = b - offset;
                    st.lag.iter_mut().for_each(|v| *v += d);
                    base = Some(offset);
                }
                st.lag.push(offset - base.unwrap_or(offset));
            }
            if let Some(f) = es.as_mut() {
                f.write_all(&[0, 0, 0, 1]).map_err(|e| e.to_string())?;
                f.write_all(&nal).map_err(|e| e.to_string())?;
            }
        }
    }
    // Останній NAL архіву (MPEG-PS) виходить лише тут: дописати його і врахувати кадр
    // (без інтервалів і відставання — його час приходу вже невідомий).
    let mut last = Vec::new();
    splitter.flush(&mut |n, (e, _)| last.push((n, e)));
    for (mut nal, flagged) in last {
        let Some(c) = codec.filter(|_| started) else {
            break;
        };
        if flagged {
            let Some(i) = key else {
                st.undecryptable += 1;
                break;
            };
            decryptors[i].decrypt_nal(c, &mut nal);
            st.decrypted += 1;
        }
        if let Some(key_frame) = frame_start(c, &nal) {
            st.frames += 1;
            if key_frame {
                st.keyframes += 1;
            }
        }
        if let Some(f) = es.as_mut() {
            f.write_all(&[0, 0, 0, 1]).map_err(|e| e.to_string())?;
            f.write_all(&nal).map_err(|e| e.to_string())?;
        }
    }
    st.secs = t0.elapsed().as_secs_f64();
    st.depack = depack.stats;
    Ok(st)
}

/// Перший зріз кадру: `Some(true)` — ключового (IRAP H.265 без зарезервованих, IDR H.264),
/// `Some(false)` — іншого; `None` — не перший зріз.
fn frame_start(c: video::Codec, nal: &[u8]) -> Option<bool> {
    let t = c.nal_type(nal)?;
    match c {
        video::Codec::H265 if t < 32 && nal.get(2).is_some_and(|b| b & 0x80 != 0) => {
            Some((16..=21).contains(&t))
        }
        video::Codec::H264 if (1..=5).contains(&t) && nal.get(1).is_some_and(|b| b & 0x80 != 0) => {
            Some(t == 5)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_starts() {
        use video::Codec::{H264, H265};
        assert_eq!(frame_start(H265, &[19 << 1, 1, 0x80]), Some(true));
        assert_eq!(frame_start(H265, &[1 << 1, 1, 0x80]), Some(false));
        assert_eq!(frame_start(H265, &[1 << 1, 1, 0x00]), None);
        assert_eq!(frame_start(H265, &[32 << 1, 1, 0x80]), None);
        assert_eq!(frame_start(H264, &[0x65, 0x88]), Some(true));
        assert_eq!(frame_start(H264, &[0x41, 0x9a]), Some(false));
        assert_eq!(frame_start(H264, &[0x41, 0x1a]), None);
        assert_eq!(frame_start(H264, &[0x67, 0x80]), None);
    }

    #[test]
    fn channel_lists() {
        assert_eq!(parse_channels("1").unwrap(), vec![1]);
        assert_eq!(parse_channels("1,3, 2-4").unwrap(), vec![1, 3, 2, 4]);
        for bad in ["", "0", "3-1", "a", "1-100", "1,,x"] {
            assert!(parse_channels(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn percentiles_and_names() {
        let mut v = vec![5.0, 1.0, 3.0];
        assert_eq!(pct(&mut v, 0.5), "3");
        assert_eq!(pct(&mut v, 1.0), "5");
        assert_eq!(pct(&mut [], 0.5), "—");
        assert_eq!(mask_name("camera 11@ABCDEFGH"), "camera 11@****EFGH");
        assert_eq!(mask_name("01"), "01");
        assert!(relay::result_hint(5404).contains("не підключений"));
        assert_eq!(relay::result_hint(1), "");
        let root: Value = serde_json::json!({
            "meta": {"code": 200},
            "data": {"records": [
                {"begin": "2026-12-16T20:00:00", "end": "2026-12-16T20:10:00"},
                {"startTime": 1, "stopTime": 2}
            ]}
        });
        assert_eq!(
            report_records(&root),
            vec![("20261216T200000Z".into(), "20261216T201000Z".into())]
        );
        assert!(report_records(&serde_json::json!({"records": "eJw="})).is_empty());
        // Стиснутий рядок: zlib від `[{"begin":…,"end":…}]` у base64.
        let text = br#"[{"begin":"2026-12-16T21:00:00","end":"2026-12-16T21:05:00"}]"#;
        let zlib = miniz_oxide::deflate::compress_to_vec_zlib(text, 6);
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut bits = String::new();
        for b in &zlib {
            bits.push_str(&format!("{b:08b}"));
        }
        let packed: String = bits
            .as_bytes()
            .chunks(6)
            .map(|c| {
                let mut v = 0usize;
                for i in 0..6 {
                    v = v << 1 | usize::from(c.get(i) == Some(&b'1'));
                }
                A[v] as char
            })
            .collect();
        assert_eq!(
            report_records(&serde_json::json!({"data": {"records": packed}})),
            vec![("20261216T210000Z".into(), "20261216T210500Z".into())]
        );
    }
}
