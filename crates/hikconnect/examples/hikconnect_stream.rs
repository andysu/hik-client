//! Етап 11.8 (дослідження): відео каналів через ретранслятор Hik-Connect (VTM/VTDU) і
//! заміри: час відкриття, кадри, інтервали між кадрами, відставання від міток RTP.
//!
//!   read -rs HIKC_PASS && export HIKC_PASS
//!   cargo run --release -p hikview-hikconnect --example hikconnect_stream -- \
//!       --account LOGIN --device NAME --channels 1-4 --seconds 60 --out-dir /tmp/x
//!
//! Друкує кроки з часом, без токенів, сесій, ключів і повних серійних номерів. Кожен
//! канал — окреме з'єднання в окремому потоці. З `--out-dir` пишуться `chN-sub.h265`
//! (Annex B, розшифровані позначені NAL; ключ — за першим позначеним VPS, код перевірки
//! — змінною HIKC_VERIFY) і `chN-sub.rtp` (пакети з 4-байтною довжиною перед кожним).

use std::io::Write;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hikview_hikconnect::hevc;
use hikview_hikconnect::vtm::{self, LiveUrl, channel, code};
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
  --out-dir DIR     записати chN-<потік>.h265 і .rtp у цю теку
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
    out_dir: Option<String>,
    list: bool,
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
        out_dir: None,
        list: false,
        code: None,
        timeout: Duration::from_secs(15),
    };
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
            "--list" => o.list = true,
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
    // видно з першого VPS (сам ключ не друкується).
    let mut keys: Vec<(&'static str, [u8; 16])> = Vec::new();
    if let Ok(check) = std::env::var("HIKC_VERIFY") {
        let check = check.trim().to_owned();
        match client.encrypt_key(&session, &dev.serial, &check) {
            Ok(k) => {
                println!("[{:>5} мс] ключ розшифровки від хмари отримано", ms(start));
                keys.push(("ключ від хмари", hevc::key_from_str(&k)));
            }
            Err(e) => println!("[{:>5} мс] ключ розшифровки від хмари: {e}", ms(start)),
        }
        keys.push(("код перевірки", hevc::key_from_str(&check)));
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
        let url = vtm::live_url(&LiveUrl {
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
        });
        jobs.push((ch, url));
    }

    let kind = if o.stream == 1 { "main" } else { "sub" };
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
                capture(ch, &url, &keys, out, seconds, timeout, interval, start)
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
    depack: hevc::DepackStats,
    /// Інтервали між кадрами за годинником комп'ютера, мс.
    intervals: Vec<f64>,
    /// Відставання кадру від його мітки RTP відносно найменшого, мс.
    lag: Vec<f64>,
    key: &'static str,
    ended: Option<String>,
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

/// Значення кодів відмови з довідника кодів помилок EZVIZ (не перевірено для Hik-Connect).
fn result_hint(code: u64) -> &'static str {
    match code {
        5402 => " (немає запису за цей час)",
        5404 => " (пристрій не підключений до ретранслятора)",
        5405 => " (ретранслятор не дочекався відповіді пристрою)",
        5406 => " (токен VTDU недійсний)",
        5409 => " (на пристрої ввімкнено захист приватності)",
        5411 => " (немає прав для токена)",
        5415 => " (неправильний канал)",
        5451 => " (пристрій не підтримує цей потік)",
        5452 | 5458 => " (пристрій не зміг з'єднатися з ретранслятором)",
        5454 | 5455 | 5457 => " (час з'єднання пристрою з ретранслятором вичерпано)",
        5456 => " (камера каналу недоступна; трапляється на порожніх каналах)",
        _ => "",
    }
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
    start: Instant,
) -> Result<Stats, String> {
    let mut st = Stats {
        key: "відео без шифрування",
        ..Default::default()
    };
    let t_open = Instant::now();
    let (mut conn, info, redirects) = vtm::open(url, timeout).map_err(|e| format!("VTM: {e}"))?;
    st.open_ms = t_open.elapsed().as_millis();
    st.redirects = redirects;
    if let Some(r) = info.result.filter(|&r| r != 0) {
        return Err(format!(
            "сервер відмовив у потоці: код {r}{}, перенаправлень {redirects}",
            result_hint(r)
        ));
    }
    println!(
        "[{:>5} мс] к{ch}: потік відкрито за {} мс",
        ms(start),
        st.open_ms
    );
    let ssn = info.stream_ssn.clone().unwrap_or_default();
    let mut h265 = match &out {
        Some(p) => {
            Some(std::fs::File::create(p.with_extension("h265")).map_err(|e| format!("{e}"))?)
        }
        None => None,
    };
    let mut raw = match &out {
        Some(p) => {
            Some(std::fs::File::create(p.with_extension("rtp")).map_err(|e| format!("{e}"))?)
        }
        None => None,
    };
    let decryptors: Vec<hevc::Decryptor> =
        keys.iter().map(|(_, k)| hevc::Decryptor::new(k)).collect();
    let mut depack = hevc::Depacketizer::new();
    let mut started = false;
    // Ключ визначається за першим позначеним VPS: None — ще невідомий.
    let mut key: Option<usize> = None;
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
        if let Some(f) = raw.as_mut() {
            write_framed(f, &p.body).map_err(|e| e.to_string())?;
        }
        let Some(r) = hevc::parse_rtp(&p.body) else {
            continue;
        };
        if r.payload_type != hevc::PT_VIDEO {
            continue;
        }
        // Мітка RTP (90 кГц) з урахуванням переповнення 32 біт.
        let (last_ts, wraps) = &mut rtp_wrap;
        if r.timestamp < *last_ts && *last_ts - r.timestamp > u32::MAX / 2 {
            *wraps += 1;
        }
        *last_ts = r.timestamp;
        let media_ms = ((*wraps << 32) + u64::from(r.timestamp)) as f64 / 90.0;
        let mut nals = Vec::new();
        depack.push(r.sequence, r.payload, r.hik_encrypted(), &mut |n, e| {
            nals.push((n, e))
        });
        for (mut nal, flagged) in nals {
            let t = hevc::nal_type(&nal).unwrap_or(0);
            if !started {
                if t != 32 {
                    continue;
                }
                started = true;
            }
            if flagged {
                if key.is_none() && t == 32 {
                    key = decryptors.iter().position(|d| {
                        let mut probe = nal.clone();
                        d.decrypt_nal(&mut probe);
                        hevc::vps_looks_valid(&probe)
                    });
                    st.key = match key {
                        Some(i) => keys[i].0,
                        None => "ключ не підійшов",
                    };
                    println!(
                        "[{:>5} мс] к{ch}: VPS зашифрований, {}",
                        ms(start),
                        match key {
                            Some(i) => format!("підійшов {}", keys[i].0),
                            None if keys.is_empty() => "HIKC_VERIFY не задано".into(),
                            None => "жоден ключ не підійшов".into(),
                        }
                    );
                }
                match key {
                    Some(i) => {
                        decryptors[i].decrypt_nal(&mut nal);
                        st.decrypted += 1;
                    }
                    None => {
                        st.undecryptable += 1;
                        continue;
                    }
                }
            }
            if t < 32 && nal.get(2).is_some_and(|b| b & 0x80 != 0) {
                st.frames += 1;
                if (16..=21).contains(&t) {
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
            if let Some(f) = h265.as_mut() {
                f.write_all(&[0, 0, 0, 1]).map_err(|e| e.to_string())?;
                f.write_all(&nal).map_err(|e| e.to_string())?;
            }
        }
    }
    st.secs = t0.elapsed().as_secs_f64();
    st.depack = depack.stats;
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(result_hint(5404).contains("не підключений"));
        assert_eq!(result_hint(1), "");
    }
}
