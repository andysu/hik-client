//! Перевірка пристрою через ретранслятор Hik-Connect (Фаза 11.9.1а).
//!
//! Для реєстратора за NAT перевірка за адресою нічого не показує: відео доступне лише через
//! ретранслятор VTM/VTDU. Перевірка відкриває субпотік першого каналу з відео і дивиться на
//! перший VPS: чи він зашифрований і чи розшифровує його код перевірки пристрою. Пароль
//! реєстратора для цього не потрібен — лише сесія акаунта.

use std::io::{Read, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::vtm::{self, Conn, LiveUrl, channel, code};
use crate::{Client, HikConnectError, Session, hevc, ps};

/// Тип клієнта в адресі потоку (як у застосунку Hik-Connect для ПК).
pub const CLIENT_TYPE: u32 = 55;
/// Основний потік і субпотік в адресі потоку.
pub const STREAM_MAIN: u32 = 1;
pub const STREAM_SUB: u32 = 2;
/// Порожній канал реєстратора: перевірка переходить до наступного.
pub const RESULT_EMPTY_CHANNEL: u64 = 5456;
/// Пристрій не підключений до ретранслятора.
pub const RESULT_NOT_CONNECTED: u64 = 5404;

/// Канал пристрою в ресурсах ретранслятора.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayChannel {
    pub channel: u32,
    pub stream_biz_url: String,
    /// Сервер VTM зі списку ресурсів, якщо є.
    pub server: Option<(String, u16)>,
}

fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Адреса сервера VTM з його опису: зовнішня адреса, домен або внутрішня, і порт.
fn server_of(m: &Map<String, Value>) -> Option<(String, u16)> {
    let host = ["externalIp", "domain", "internalIp"]
        .iter()
        .map(|k| text(m.get(*k)))
        .find(|h| !h.trim().is_empty())?;
    let port = text(m.get("port")).parse().ok().filter(|&p| p != 0)?;
    Some((host, port))
}

/// Канали пристрою з відповіді `Client::vtm_resources`, за зростанням номера. Канал 0 —
/// сам реєстратор, без відео — пропущено.
pub fn relay_channels(res: &Value, serial: &str) -> Vec<RelayChannel> {
    let vtms = res.get("VTM").and_then(Value::as_object);
    let mut out: Vec<RelayChannel> = res
        .get("resourceInfos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| {
            r.get("deviceSerial")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case(serial))
        })
        .filter_map(|r| {
            let channel: u32 = text(r.get("localIndex")).parse().ok()?;
            if channel == 0 {
                return None;
            }
            let id = text(r.get("resourceId"));
            Some(RelayChannel {
                channel,
                stream_biz_url: text(r.get("streamBizUrl")),
                server: vtms
                    .and_then(|m| m.get(&id))
                    .and_then(Value::as_object)
                    .and_then(server_of),
            })
        })
        .collect();
    out.sort_by_key(|c| c.channel);
    out.dedup_by_key(|c| c.channel);
    out
}

/// Що показав перший VPS потоку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Відео зашифроване, код перевірки його розшифровує.
    CodeOk,
    /// Відео зашифроване, код не підходить.
    CodeWrong,
    /// Відео зашифроване, коду немає.
    NeedCode,
    /// Відео не зашифроване: код не потрібен.
    NotEncrypted,
}

/// Перевірити код на першому VPS. `flagged` — позначка шифрування з потоку (розширення
/// RTP або `PES_scrambling_control`).
pub fn classify_vps(nal: &[u8], flagged: bool, code: Option<&str>) -> Verdict {
    if !flagged {
        return Verdict::NotEncrypted;
    }
    let Some(code) = code.map(str::trim).filter(|c| !c.is_empty()) else {
        return Verdict::NeedCode;
    };
    let mut probe = nal.to_vec();
    hevc::Decryptor::new(&hevc::key_from_str(code)).decrypt_nal(&mut probe);
    if hevc::vps_looks_valid(&probe) {
        Verdict::CodeOk
    } else {
        Verdict::CodeWrong
    }
}

/// Читати потік до першого VPS (RTP з H.265 або MPEG-PS). Повертає NAL і позначку
/// шифрування; `None` — VPS не прийшов до `until`. Тайм-аут читання сокета задає той, хто
/// викликає: після нього перевіряється `until`.
pub fn first_vps<S: Read + Write>(
    conn: &mut Conn<S>,
    stream_ssn: &str,
    until: Instant,
) -> Result<Option<(Vec<u8>, bool)>, HikConnectError> {
    let mut depack = hevc::Depacketizer::new();
    let mut demux = ps::PsDemuxer::new();
    let mut splitter: ps::NalSplitter<bool> = ps::NalSplitter::new();
    let mut is_ps: Option<bool> = None;
    let mut next_keepalive = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if !stream_ssn.is_empty() && Instant::now() >= next_keepalive {
            conn.send(
                &vtm::keepalive_request(stream_ssn),
                channel::MESSAGE,
                code::KEEPALIVE_REQ,
            )?;
            next_keepalive += Duration::from_secs(5);
        }
        let p = match conn.read_until(Some(until)) {
            Ok(p) => p,
            Err(HikConnectError::Timeout(_)) => continue,
            Err(e) => return Err(e),
        };
        if !matches!(p.channel, channel::STREAM | channel::PLAYBACK_STREAM) {
            continue;
        }
        let mut nals: Vec<(Vec<u8>, bool)> = Vec::new();
        if *is_ps.get_or_insert_with(|| ps::looks_like_ps(&p.body)) {
            let mut video = Vec::new();
            demux.push(&p.body, &mut |pes| {
                if pes.stream_id == ps::VIDEO_ID {
                    video.push(pes);
                }
            });
            for pes in video {
                splitter.push(&pes.payload, pes.scrambled, &mut |n, e| nals.push((n, e)));
            }
        } else {
            let Some(r) = hevc::parse_rtp(&p.body) else {
                continue;
            };
            if r.payload_type != hevc::PT_VIDEO {
                continue;
            }
            depack.push(r.sequence, r.payload, r.hik_encrypted(), &mut |n, e| {
                nals.push((n, e))
            });
        }
        if let Some(found) = nals
            .into_iter()
            .find(|(n, _)| hevc::nal_type(n) == Some(32))
        {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Результат перевірки через ретранслятор.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckResult {
    /// Потік відкрито, перший VPS отримано.
    Video { channel: u32, verdict: Verdict },
    /// Ретранслятор відмовив (код `result` з `StreamInfoRsp`).
    Refused { channel: u32, code: u64 },
    /// Потік відкрито, але VPS не прийшов за відведений час.
    NoVideo { channel: u32 },
    /// У ресурсах ретранслятора немає каналів цього пристрою.
    NoChannels,
    /// Канали є, але Hik-Connect не дав адреси сервера ретранслятора для жодного.
    NoServer,
}

impl CheckResult {
    /// Чи вдалася перевірка (відео є і його можна показати з наявним кодом).
    pub fn ok(&self) -> bool {
        matches!(
            self,
            CheckResult::Video {
                verdict: Verdict::CodeOk | Verdict::NotEncrypted,
                ..
            }
        )
    }

    /// Опис для користувача.
    pub fn describe(&self) -> String {
        match *self {
            CheckResult::Video { channel, verdict } => match verdict {
                Verdict::CodeOk => format!("відео є (канал {channel}), код перевірки підійшов"),
                Verdict::CodeWrong => format!(
                    "відео є (канал {channel}), але код перевірки не підійшов: перевірте код \
                     на наклейці або в налаштуваннях Hik-Connect пристрою"
                ),
                Verdict::NeedCode => format!(
                    "відео є (канал {channel}), але зашифроване: введіть код перевірки пристрою"
                ),
                Verdict::NotEncrypted => {
                    format!("відео є (канал {channel}), не зашифроване; код не потрібен")
                }
            },
            CheckResult::Refused { channel, code } => {
                format!(
                    "ретранслятор відмовив (канал {channel}): код {code}{}",
                    result_hint(code)
                )
            }
            CheckResult::NoVideo { channel } => {
                format!("потік відкрито (канал {channel}), але відео не надійшло вчасно")
            }
            CheckResult::NoChannels => {
                "у Hik-Connect немає каналів цього пристрою для ретранслятора".into()
            }
            CheckResult::NoServer => {
                "канали є, але Hik-Connect не дав адреси сервера ретранслятора".into()
            }
        }
    }
}

/// Значення кодів відмови з довідника кодів помилок EZVIZ (не перевірено для Hik-Connect).
pub fn result_hint(code: u64) -> &'static str {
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

/// Межі перевірки.
#[derive(Debug, Clone, Copy)]
pub struct CheckOptions {
    /// Очікування з'єднання і відповіді сервера.
    pub timeout: Duration,
    /// Скільки чекати першого VPS після відкриття потоку.
    pub wait: Duration,
    /// Скільки каналів пробувати, якщо попередні порожні (код 5456).
    pub max_channels: usize,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5),
            wait: Duration::from_secs(5),
            max_channels: 4,
        }
    }
}

/// Перевірити пристрій через ретранслятор: субпотік першого каналу з відео і перший VPS.
/// `code` — код перевірки (ключ шифрування відео), якщо є.
pub fn check(
    client: &Client,
    session: &Session,
    serial: &str,
    code: Option<&str>,
    opts: CheckOptions,
) -> Result<CheckResult, HikConnectError> {
    let res = client.vtm_resources(session)?;
    let channels = relay_channels(&res, serial);
    let mut tokens: Vec<String> = Vec::new();
    let mut last = CheckResult::NoChannels;
    for ch in channels.iter().take(opts.max_channels.max(1)) {
        let server = match client.stream_server_config(session, serial, ch.channel) {
            Ok(Value::Object(m)) => server_of(&m).or_else(|| ch.server.clone()),
            Err(HikConnectError::SessionExpired) => return Err(HikConnectError::SessionExpired),
            _ => ch.server.clone(),
        };
        let Some((host, port)) = server else {
            if last == CheckResult::NoChannels {
                last = CheckResult::NoServer;
            }
            continue;
        };
        if tokens.is_empty() {
            tokens = client.vtdu_tokens(session)?.0;
        }
        let Some(token) = tokens.pop() else {
            return Err(HikConnectError::Json("токени VTDU: порожній список".into()));
        };
        let url = vtm::live_url(&LiveUrl {
            host: &host,
            port,
            serial,
            stream_biz_url: &ch.stream_biz_url,
            vtdu_token: &token,
            channel: ch.channel,
            stream: STREAM_SUB,
            client_type: CLIENT_TYPE,
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
        });
        let (mut conn, info, _) = vtm::open(&url, opts.timeout)?;
        if let Some(r) = info.result.filter(|&r| r != 0) {
            last = CheckResult::Refused {
                channel: ch.channel,
                code: r,
            };
            if r == RESULT_EMPTY_CHANNEL {
                continue;
            }
            return Ok(last);
        }
        conn.get_mut()
            .set_read_timeout(Some(Duration::from_millis(500)))
            .map_err(|e| HikConnectError::Network(e.to_string()))?;
        let ssn = info.stream_ssn.clone().unwrap_or_default();
        return Ok(
            match first_vps(&mut conn, &ssn, Instant::now() + opts.wait)? {
                Some((nal, flagged)) => CheckResult::Video {
                    channel: ch.channel,
                    verdict: classify_vps(&nal, flagged, code),
                },
                None => CheckResult::NoVideo {
                    channel: ch.channel,
                },
            },
        );
    }
    Ok(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{Array, BlockCipherEncrypt, KeyInit};
    use serde_json::json;

    /// VPS з правильним зарезервованим полем `0xFFFF` і тілом понад 16 байт.
    fn vps() -> Vec<u8> {
        let mut v = vec![0x40, 0x01, 0x0c, 0x01, 0xff, 0xff];
        v.extend((0..40).map(|i| i as u8));
        v
    }

    /// Зашифрувати NAL так, як це робить реєстратор (AES-128-ECB тіла після заголовка).
    fn encrypt(nal: &[u8], code: &str) -> Vec<u8> {
        let mut out = nal.to_vec();
        let cipher = aes::Aes128::new(&Array::from(hevc::key_from_str(code)));
        let body = &mut out[2..];
        let n = body.len().min(4096);
        for chunk in body[..n].as_chunks_mut::<16>().0 {
            let mut block = Array::from(*chunk);
            cipher.encrypt_block(&mut block);
            *chunk = block.into();
        }
        out
    }

    #[test]
    fn verdict_by_code() {
        let plain = vps();
        let enc = encrypt(&plain, "ABCDEF");
        // Перевірка самого тесту: розшифровка правильним кодом відновлює VPS.
        let mut back = enc.clone();
        hevc::Decryptor::new(&hevc::key_from_str("ABCDEF")).decrypt_nal(&mut back);
        assert_eq!(back, plain);
        assert_eq!(classify_vps(&enc, true, Some(" ABCDEF ")), Verdict::CodeOk);
        assert_eq!(classify_vps(&enc, true, Some("QWERTY")), Verdict::CodeWrong);
        assert_eq!(classify_vps(&enc, true, None), Verdict::NeedCode);
        assert_eq!(classify_vps(&enc, true, Some("  ")), Verdict::NeedCode);
        assert_eq!(
            classify_vps(&plain, false, Some("x")),
            Verdict::NotEncrypted
        );
    }

    #[test]
    fn channels_from_resources() {
        let res = json!({
            "resourceInfos": [
                {"deviceSerial": "SN1", "localIndex": "0", "resourceId": "r0", "streamBizUrl": "b0"},
                {"deviceSerial": "sn1", "localIndex": 3, "resourceId": "r3", "streamBizUrl": "b3"},
                {"deviceSerial": "SN1", "localIndex": "1", "resourceId": "r1", "streamBizUrl": "b1"},
                {"deviceSerial": "SN2", "localIndex": "2", "resourceId": "r2", "streamBizUrl": "b2"}
            ],
            "VTM": {
                "r1": {"externalIp": "", "domain": "vtm.example.com", "port": 8554},
                "r3": {"externalIp": "203.0.113.9", "port": "0"}
            }
        });
        let ch = relay_channels(&res, "SN1");
        assert_eq!(
            ch,
            vec![
                RelayChannel {
                    channel: 1,
                    stream_biz_url: "b1".into(),
                    server: Some(("vtm.example.com".into(), 8554)),
                },
                RelayChannel {
                    channel: 3,
                    stream_biz_url: "b3".into(),
                    server: None,
                },
            ]
        );
        assert!(relay_channels(&json!({}), "SN1").is_empty());
    }

    /// Потік у пам'яті: читання з готових байтів, запис — у вектор.
    struct Mem {
        input: std::io::Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for Mem {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(b)
        }
    }

    impl Write for Mem {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.output.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn conn(packets: &[(u8, Vec<u8>)]) -> Conn<Mem> {
        let mut input = Vec::new();
        for (i, (ch, body)) in packets.iter().enumerate() {
            input.extend(vtm::encode_packet(body, *ch, 0, i as u16).unwrap());
        }
        Conn::new(Mem {
            input: std::io::Cursor::new(input),
            output: Vec::new(),
        })
    }

    fn rtp(seq: u16, encrypted: bool, nal: &[u8]) -> Vec<u8> {
        let mut p = vec![0x80 | if encrypted { 0x10 } else { 0 }, hevc::PT_VIDEO];
        p.extend_from_slice(&seq.to_be_bytes());
        p.extend_from_slice(&[0, 0, 0, 1, 0x55, 0x66, 0x77, 0x88]);
        if encrypted {
            p.extend_from_slice(&[0x40, 0x00, 0x00, 0x01, 0x80, 0, 0, 0]);
        }
        p.extend_from_slice(nal);
        p
    }

    #[test]
    fn first_vps_from_rtp_skips_other_packets() {
        let enc = encrypt(&vps(), "ABCDEF");
        let far = Instant::now() + Duration::from_secs(5);
        let mut c = conn(&[
            (channel::MESSAGE, vec![1, 2, 3]),
            (channel::STREAM, rtp(1, false, &[0x02, 0x01, 0xAA])),
            (channel::STREAM, rtp(2, true, &enc)),
        ]);
        let (nal, flagged) = first_vps(&mut c, "", far).unwrap().unwrap();
        assert!(flagged);
        assert_eq!(classify_vps(&nal, flagged, Some("ABCDEF")), Verdict::CodeOk);
        // Потік закрився без VPS — помилка мережі, не «немає відео».
        let mut c = conn(&[(channel::STREAM, rtp(1, false, &[0x02, 0x01, 0xAA]))]);
        assert!(matches!(
            first_vps(&mut c, "", far),
            Err(HikConnectError::Network(_))
        ));
        // Час вичерпано до першого пакета.
        let mut c = conn(&[(channel::STREAM, rtp(1, false, &vps()))]);
        assert_eq!(first_vps(&mut c, "", Instant::now()).unwrap(), None);
    }

    #[test]
    fn first_vps_from_mpeg_ps() {
        let plain = vps();
        // Пакет PS (заголовок 14 байт) і PES відео з VPS, потім PES зі стартовим кодом
        // наступного NAL: VPS виходить, коли видно наступний стартовий код.
        let pack = [0, 0, 1, 0xBA, 0x44, 0, 4, 0, 4, 1, 0, 0, 3, 0xF8];
        let pes = |payload: &[u8]| {
            let mut v = vec![0, 0, 1, 0xE0];
            let len = (payload.len() + 3) as u16;
            v.extend_from_slice(&len.to_be_bytes());
            v.extend_from_slice(&[0x80, 0x00, 0x00]);
            v.extend_from_slice(payload);
            v
        };
        let mut first = pack.to_vec();
        first.extend(pes(&[[0u8, 0, 0, 1].as_slice(), &plain].concat()));
        let mut second = pack.to_vec();
        second.extend(pes(&[0, 0, 0, 1, 0x42, 0x01, 0xAA]));
        let mut c = conn(&[(channel::STREAM, first), (channel::STREAM, second)]);
        let far = Instant::now() + Duration::from_secs(5);
        let (nal, flagged) = first_vps(&mut c, "", far).unwrap().unwrap();
        assert_eq!((nal, flagged), (plain, false));
    }

    #[test]
    fn describe_results() {
        let ok = CheckResult::Video {
            channel: 1,
            verdict: Verdict::CodeOk,
        };
        assert!(ok.ok() && ok.describe().contains("підійшов"));
        let wrong = CheckResult::Video {
            channel: 1,
            verdict: Verdict::CodeWrong,
        };
        assert!(!wrong.ok() && wrong.describe().contains("не підійшов"));
        let refused = CheckResult::Refused {
            channel: 2,
            code: RESULT_NOT_CONNECTED,
        };
        assert!(!refused.ok() && refused.describe().contains("не підключений"));
        assert!(CheckResult::NoChannels.describe().contains("немає каналів"));
        assert!(CheckResult::NoServer.describe().contains("сервера"));
        assert_eq!(result_hint(1), "");
    }
}
