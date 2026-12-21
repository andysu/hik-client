//! Ретранслятор відео Hik-Connect (VTM/VTDU), етап 11.8 — дослідження.
//!
//! Протокол неофіційний. Опис звірено з бібліотекою pyEzvizApi (Apache-2.0,
//! `pyezvizapi/streaming/cloud/protocol.py`, `bootstrap.py`) і hikcloudstream
//! (Apache-2.0); код написано заново за описом.
//!
//! Обмін по TCP: пакети з 8-байтним заголовком (`0x24`, канал, довжина, номер, код
//! повідомлення) і тілом-protobuf для керування або медіаданими для потоку. Клієнт
//! надсилає `StreamInfoReq` з адресою `ysproto://…/live?…`; сервер VTM відповідає
//! `StreamInfoRsp` або перенаправляє на сервер VTDU (нова адреса і ключ), після чого
//! йдуть пакети каналу потоку. Кожні кілька секунд — `KeepAlive` із сеансом потоку.
//!
//! В адресі є одноразовий токен VTDU: її не можна друкувати чи записувати в журнал.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::error::HikConnectError;

pub const MAGIC: u8 = 0x24;
pub const HEADER_SIZE: usize = 8;

/// Канали пакета.
pub mod channel {
    pub const MESSAGE: u8 = 0x00;
    pub const STREAM: u8 = 0x01;
    pub const PLAYBACK_STREAM: u8 = 0x02;
    pub const ENCRYPTED_MESSAGE: u8 = 0x0A;
    pub const ENCRYPTED_STREAM: u8 = 0x0B;

    pub fn known(c: u8) -> bool {
        matches!(
            c,
            MESSAGE | STREAM | PLAYBACK_STREAM | ENCRYPTED_MESSAGE | ENCRYPTED_STREAM
        )
    }
}

/// Коди повідомлень.
pub mod code {
    pub const KEEPALIVE_REQ: u16 = 0x132;
    pub const KEEPALIVE_RSP: u16 = 0x133;
    pub const STREAMINFO_REQ: u16 = 0x13B;
    pub const STREAMINFO_RSP: u16 = 0x13C;
    pub const STREAMINFO_NOTIFY: u16 = 0x13D;
    pub const ECDH_NOTIFY: u16 = 0x14A;
}

/// Версія клієнта в `StreamInfoReq` (як у мобільного SDK).
pub const CLIENT_VERSION: &str = "v3.6.3.20221124";

/// Пакет VTM/VTDU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub channel: u8,
    pub sequence: u16,
    pub code: u16,
    pub body: Vec<u8>,
}

pub fn encode_packet(
    body: &[u8],
    channel: u8,
    code: u16,
    sequence: u16,
) -> Result<Vec<u8>, HikConnectError> {
    let len = u16::try_from(body.len())
        .map_err(|_| HikConnectError::Invalid("пакет VTM задовгий".into()))?;
    let mut out = Vec::with_capacity(HEADER_SIZE + body.len());
    out.push(MAGIC);
    out.push(channel);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&sequence.to_be_bytes());
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// Заголовок: (канал, довжина тіла, номер, код).
pub fn decode_header(h: &[u8; HEADER_SIZE]) -> Result<(u8, usize, u16, u16), HikConnectError> {
    if h[0] != MAGIC {
        return Err(HikConnectError::Invalid(format!(
            "VTM: немає сигнатури пакета (0x{:02x})",
            h[0]
        )));
    }
    if !channel::known(h[1]) {
        return Err(HikConnectError::Invalid(format!(
            "VTM: невідомий канал 0x{:02x}",
            h[1]
        )));
    }
    Ok((
        h[1],
        usize::from(u16::from_be_bytes([h[2], h[3]])),
        u16::from_be_bytes([h[4], h[5]]),
        u16::from_be_bytes([h[6], h[7]]),
    ))
}

// ---------- protobuf (лише те, що потрібно) ----------

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn put_int(out: &mut Vec<u8>, field: u32, v: u64) {
    put_varint(out, u64::from(field) << 3);
    put_varint(out, v);
}

fn put_bytes(out: &mut Vec<u8>, field: u32, v: &[u8]) {
    put_varint(out, (u64::from(field) << 3) | 2);
    put_varint(out, v.len() as u64);
    out.extend_from_slice(v);
}

/// Значення поля protobuf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Field {
    Int(u64),
    Bytes(Vec<u8>),
}

fn read_varint(data: &[u8], pos: &mut usize) -> Result<u64, HikConnectError> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let Some(&b) = data.get(*pos) else { break };
        *pos += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    Err(HikConnectError::Invalid(
        "protobuf: пошкоджене число".into(),
    ))
}

/// Поля повідомлення protobuf у порядку появи (типи 0 і 2; інші — помилка).
pub fn read_fields(data: &[u8]) -> Result<Vec<(u32, Field)>, HikConnectError> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let key = read_varint(data, &mut pos)?;
        let field = u32::try_from(key >> 3)
            .map_err(|_| HikConnectError::Invalid("protobuf: номер поля".into()))?;
        match key & 7 {
            0 => out.push((field, Field::Int(read_varint(data, &mut pos)?))),
            2 => {
                let len = usize::try_from(read_varint(data, &mut pos)?).unwrap_or(usize::MAX);
                let end = pos
                    .checked_add(len)
                    .filter(|&e| e <= data.len())
                    .ok_or_else(|| HikConnectError::Invalid("protobuf: довжина поля".into()))?;
                out.push((field, Field::Bytes(data[pos..end].to_vec())));
                pos = end;
            }
            t => {
                return Err(HikConnectError::Invalid(format!(
                    "protobuf: тип поля {t} не підтримано"
                )));
            }
        }
    }
    Ok(out)
}

fn last_int(f: &[(u32, Field)], n: u32) -> Option<u64> {
    f.iter().rev().find_map(|(k, v)| match v {
        Field::Int(i) if *k == n => Some(*i),
        _ => None,
    })
}

fn last_str(f: &[(u32, Field)], n: u32) -> Option<String> {
    f.iter().rev().find_map(|(k, v)| match v {
        Field::Bytes(b) if *k == n => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    })
}

/// `StreamInfoReq`: адреса потоку, ключ перенаправлення (якщо був), версія клієнта.
pub fn stream_info_request(url: &str, vtm_stream_key: Option<&str>) -> Vec<u8> {
    stream_info_request_with(url, vtm_stream_key, None)
}

/// `StreamInfoReq` з таймаутом запиту на сервері (поле 8, секунди) — його надсилає
/// застосунок для архіву.
pub fn stream_info_request_with(
    url: &str,
    vtm_stream_key: Option<&str>,
    server_timeout_s: Option<u32>,
) -> Vec<u8> {
    let mut out = Vec::new();
    put_bytes(&mut out, 1, url.as_bytes());
    if let Some(k) = vtm_stream_key {
        put_bytes(&mut out, 2, k.as_bytes());
    }
    put_bytes(&mut out, 3, CLIENT_VERSION.as_bytes());
    put_int(&mut out, 4, 0);
    put_bytes(&mut out, 6, CLIENT_VERSION.as_bytes());
    if let Some(t) = server_timeout_s {
        put_int(&mut out, 8, u64::from(t));
    }
    out
}

/// `StreamKeepAliveReq` із сеансом потоку.
pub fn keepalive_request(stream_ssn: &str) -> Vec<u8> {
    let mut out = Vec::new();
    put_bytes(&mut out, 1, stream_ssn.as_bytes());
    out
}

/// Відомі поля `StreamInfoRsp`. Сеанс і ключі — секрети, у Debug їх немає.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct StreamInfo {
    /// 0 — успіх; інше — помилка або перенаправлення (тоді є `stream_url` і ключ).
    pub result: Option<u64>,
    pub data_key: Option<u64>,
    pub stream_head: Option<String>,
    pub stream_ssn: Option<String>,
    pub vtm_stream_key: Option<String>,
    pub stream_url: Option<String>,
    pub aes_md5: Option<String>,
    pub peer_public_key: Option<String>,
}

impl std::fmt::Debug for StreamInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamInfo")
            .field("result", &self.result)
            .field("data_key", &self.data_key)
            .field("stream_head", &self.stream_head.as_ref().map(String::len))
            .field("stream_ssn", &self.stream_ssn.is_some())
            .field("redirect", &self.stream_url.is_some())
            .field("aes_md5", &self.aes_md5.is_some())
            .field("peer_public_key", &self.peer_public_key.is_some())
            .finish()
    }
}

/// Тіло `StreamInfoRsp` для тестових серверів.
#[cfg(test)]
pub(crate) fn encode_stream_info(info: &StreamInfo) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(r) = info.result {
        put_int(&mut out, 1, r);
    }
    for (field, v) in [
        (4, &info.stream_ssn),
        (5, &info.vtm_stream_key),
        (7, &info.stream_url),
    ] {
        if let Some(v) = v {
            put_bytes(&mut out, field, v.as_bytes());
        }
    }
    out
}

pub fn parse_stream_info(body: &[u8]) -> Result<StreamInfo, HikConnectError> {
    let f = read_fields(body)?;
    Ok(StreamInfo {
        result: last_int(&f, 1),
        data_key: last_int(&f, 2),
        stream_head: last_str(&f, 3),
        stream_ssn: last_str(&f, 4),
        vtm_stream_key: last_str(&f, 5),
        stream_url: last_str(&f, 7),
        aes_md5: last_str(&f, 9),
        peer_public_key: last_str(&f, 11),
    })
}

// ---------- адреса ysproto ----------

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let hex = |c: u8| char::from(c).to_digit(16);
                match (hex(b[i + 1]), hex(b[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(b));
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Параметри з `streamBizUrl` (рядок запиту, можливо з `?` або повною адресою).
fn biz_params(stream_biz_url: &str) -> Vec<(String, String)> {
    let q = match stream_biz_url.split_once('?') {
        Some((_, q)) => q,
        None if stream_biz_url.contains('=') => stream_biz_url,
        None => "",
    };
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (pct_decode(k), pct_decode(v)),
            None => (pct_decode(p), String::new()),
        })
        .collect()
}

/// Параметри запиту живого потоку.
pub struct LiveUrl<'a> {
    pub host: &'a str,
    pub port: u16,
    pub serial: &'a str,
    pub stream_biz_url: &'a str,
    pub vtdu_token: &'a str,
    pub channel: u32,
    /// 1 — основний потік, 2 — субпотік.
    pub stream: u32,
    pub client_type: u32,
    pub timestamp_ms: u64,
}

/// Адреса `ysproto://host:port/live?…` для `StreamInfoReq`. Містить токен — не друкувати.
pub fn live_url(p: &LiveUrl<'_>) -> String {
    build_url(p, "live", &[])
}

/// Адреса архіву `ysproto://host:port/playback?…`: як живий потік без `vip`, плюс
/// `begin`/`end` — місцевий час пристрою у вигляді `20261216T201500Z` (літера `Z` тут
/// не означає UTC), `serial`, `etp=1` і `rnd` (молодші 31 біт мітки часу). Містить токен — не друкувати.
pub fn playback_url(p: &LiveUrl<'_>, begin: &str, end: &str) -> String {
    let rnd = (p.timestamp_ms & 0x7FFF_FFFF).to_string();
    build_url(
        p,
        "playback",
        &[
            ("begin", begin),
            ("end", end),
            ("serial", p.serial),
            ("etp", "1"),
            ("rnd", &rnd),
        ],
    )
}

/// Місцевий час `YYYY-MM-DDTHH:MM:SS` (або з пробілом) у вигляді `YYYYMMDDTHHMMSSZ`
/// для `playback_url`. `None` — неправильний формат.
pub fn playback_time(local: &str) -> Option<String> {
    let b = local.trim().as_bytes();
    let ok = b.len() == 19
        && b.iter().enumerate().all(|(i, &c)| match i {
            4 | 7 => c == b'-',
            10 => c == b'T' || c == b' ',
            13 | 16 => c == b':',
            _ => c.is_ascii_digit(),
        });
    if !ok {
        return None;
    }
    let s = std::str::from_utf8(b).ok()?;
    let n = |r: std::ops::Range<usize>| s[r].parse::<u32>().ok();
    let (mo, d, h, mi, se) = (n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    Some(format!(
        "{}{}{}T{}{}{}Z",
        &s[0..4],
        &s[5..7],
        &s[8..10],
        &s[11..13],
        &s[14..16],
        &s[17..19]
    ))
}

fn build_url(p: &LiveUrl<'_>, path: &str, extra: &[(&str, &str)]) -> String {
    let mut params = biz_params(p.stream_biz_url);
    if path != "live" {
        params.retain(|(k, _)| k != "vip");
    }
    let mut set = |k: &str, v: String| match params.iter_mut().find(|(n, _)| n == k) {
        Some(e) => e.1 = v,
        None => params.push((k.to_owned(), v)),
    };
    set("dev", p.serial.to_owned());
    set("chn", p.channel.to_string());
    set("stream", p.stream.to_string());
    set("cln", p.client_type.to_string());
    set("isp", "0".into());
    set("auth", "1".into());
    set("ssn", p.vtdu_token.to_owned());
    if path == "live" {
        set("vip", "0".into());
    }
    set("timestamp", p.timestamp_ms.to_string());
    for (k, v) in extra {
        set(k, (*v).to_owned());
    }
    let host = if p.host.contains(':') && !p.host.starts_with('[') {
        format!("[{}]", p.host)
    } else {
        p.host.to_owned()
    };
    let query = params
        .iter()
        .map(|(k, v)| format!("{}={}", pct_encode(k), pct_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("ysproto://{host}:{}/{path}?{query}", p.port)
}

/// Хост і порт з адреси `ysproto://`.
pub fn url_host_port(url: &str) -> Result<(String, u16), HikConnectError> {
    let bad = || HikConnectError::Invalid("VTM: неправильна адреса потоку".into());
    let rest = url.strip_prefix("ysproto://").ok_or_else(bad)?;
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    let (host, port) = if let Some(r) = authority.strip_prefix('[') {
        let (h, p) = r.split_once("]:").ok_or_else(bad)?;
        (h, p)
    } else {
        authority.rsplit_once(':').ok_or_else(bad)?
    };
    let port = port.parse::<u16>().map_err(|_| bad())?;
    if host.is_empty() || port == 0 {
        return Err(bad());
    }
    Ok((host.to_owned(), port))
}

// ---------- вміст потоку ----------

/// Що всередині пакетів каналу потоку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    MpegPs,
    MpegTs,
    Rtp,
    Unknown,
}

pub fn detect_transport(data: &[u8]) -> Transport {
    if data.starts_with(&[0, 0, 1, 0xBA]) {
        Transport::MpegPs
    } else if data.first() == Some(&0x47) {
        Transport::MpegTs
    } else if data.first().is_some_and(|b| b >> 6 == 2) {
        Transport::Rtp
    } else {
        Transport::Unknown
    }
}

// ---------- підпис сесії для токенів VTDU ----------

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Підпис `s` із тіла JWT сесії: потрібен серверу токенів VTDU.
pub fn session_sign(session_id: &str) -> Option<String> {
    let payload = session_id.split('.').nth(1)?;
    let claims: serde_json::Value = serde_json::from_slice(&b64url_decode(payload)?).ok()?;
    claims
        .get("s")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

// ---------- з'єднання ----------

/// З'єднання з сервером VTM/VTDU.
///
/// Читання буферизоване: після тайм-ауту прочитана частина пакета не губиться, і
/// [`Conn::read`] можна викликати знову.
pub struct Conn<S> {
    io: S,
    seq: u16,
    buf: Vec<u8>,
}

impl<S: Read + Write> Conn<S> {
    pub fn new(io: S) -> Self {
        Self {
            io,
            seq: 0,
            buf: Vec::new(),
        }
    }

    pub fn send(&mut self, body: &[u8], channel: u8, code: u16) -> Result<(), HikConnectError> {
        let pkt = encode_packet(body, channel, code, self.seq)?;
        self.seq = self.seq.wrapping_add(1);
        self.io.write_all(&pkt).map_err(io_err)
    }

    /// Наступний пакет. Тайм-аут читання сокета повертається як
    /// [`HikConnectError::Timeout`]; уже прочитані байти лишаються в буфері.
    pub fn read(&mut self) -> Result<Packet, HikConnectError> {
        self.read_until(None)
    }

    /// Як [`Conn::read`], але не довше `until`: сервер, що надсилає пакет по байту, не
    /// затримає виклик. Після межі — [`HikConnectError::Timeout`], прочитане лишається в
    /// буфері. Межа перевіряється після кожного читання сокета, тож тайм-аут сокета має
    /// бути коротким.
    pub fn read_until(&mut self, until: Option<Instant>) -> Result<Packet, HikConnectError> {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            if self.buf.len() >= HEADER_SIZE {
                let h: [u8; HEADER_SIZE] = self.buf[..HEADER_SIZE].try_into().unwrap_or_default();
                let (channel, len, sequence, code) = decode_header(&h)?;
                if self.buf.len() >= HEADER_SIZE + len {
                    let body = self.buf[HEADER_SIZE..HEADER_SIZE + len].to_vec();
                    self.buf.drain(..HEADER_SIZE + len);
                    return Ok(Packet {
                        channel,
                        sequence,
                        code,
                        body,
                    });
                }
            }
            if until.is_some_and(|u| Instant::now() >= u) {
                return Err(HikConnectError::Timeout(Duration::ZERO));
            }
            match self.io.read(&mut chunk) {
                Ok(0) => {
                    return Err(HikConnectError::Network(
                        hikview_core::lang::tr(
                            "сервер закрив з'єднання",
                            "the server closed the connection",
                        )
                        .into(),
                    ));
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(io_err(e)),
            }
        }
    }

    pub fn get_mut(&mut self) -> &mut S {
        &mut self.io
    }

    pub fn get_ref(&self) -> &S {
        &self.io
    }
}

fn io_err(e: std::io::Error) -> HikConnectError {
    match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            HikConnectError::Timeout(Duration::ZERO)
        }
        std::io::ErrorKind::UnexpectedEof => HikConnectError::Network(
            hikview_core::lang::tr(
                "сервер закрив з'єднання",
                "the server closed the connection",
            )
            .into(),
        ),
        _ => HikConnectError::Network(e.to_string()),
    }
}

/// Перенаправлень VTM → VTDU за один запуск.
pub const MAX_REDIRECTS: usize = 3;
/// Керуючих пакетів до відповіді `StreamInfoRsp`.
const MAX_CONTROL: usize = 20;

/// Відкрити потік: з'єднання, `StreamInfoReq`, перенаправлення. Повертає з'єднання,
/// з якого далі йдуть пакети потоку, відповідь сервера і кількість перенаправлень.
pub fn open(
    url: &str,
    timeout: Duration,
) -> Result<(Conn<TcpStream>, StreamInfo, usize), HikConnectError> {
    open_with(url, timeout, None)
}

/// Як `open`, але з таймаутом запиту на сервері (поле 8 `StreamInfoReq`); для архіву
/// застосунок надсилає 10 с.
pub fn open_with(
    url: &str,
    timeout: Duration,
    server_timeout_s: Option<u32>,
) -> Result<(Conn<TcpStream>, StreamInfo, usize), HikConnectError> {
    let mut url = url.to_owned();
    let mut key: Option<String> = None;
    let mut redirects = 0;
    loop {
        let (host, port) = url_host_port(&url)?;
        let addr = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| HikConnectError::Network(format!("VTM: адреса сервера: {e}")))?
            .next()
            .ok_or_else(|| HikConnectError::Network("VTM: адреса сервера не знайдена".into()))?;
        let tcp = TcpStream::connect_timeout(&addr, timeout).map_err(io_err)?;
        tcp.set_read_timeout(Some(timeout)).map_err(io_err)?;
        tcp.set_write_timeout(Some(timeout)).map_err(io_err)?;
        let _ = tcp.set_nodelay(true);
        let mut conn = Conn::new(tcp);
        conn.send(
            &stream_info_request_with(&url, key.as_deref(), server_timeout_s),
            channel::MESSAGE,
            code::STREAMINFO_REQ,
        )?;
        let mut info = None;
        for _ in 0..MAX_CONTROL {
            let p = conn.read()?;
            if p.code == code::STREAMINFO_RSP {
                info = Some(parse_stream_info(&p.body)?);
                break;
            }
        }
        let info = info
            .ok_or_else(|| HikConnectError::Network("VTM: немає відповіді StreamInfoRsp".into()))?;
        let redirect = info.result.is_some_and(|r| r != 0)
            && info.stream_url.is_some()
            && info.vtm_stream_key.is_some();
        if redirect && redirects < MAX_REDIRECTS {
            url = info.stream_url.clone().unwrap_or_default();
            key = info.vtm_stream_key.clone();
            redirects += 1;
            continue;
        }
        return Ok((conn, info, redirects));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Сервер, що надсилає великий пакет по байту: заголовок, потім нулі без кінця.
    struct Drip(usize);

    impl Read for Drip {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            let header = [MAGIC, channel::STREAM, 0xff, 0xff, 0, 0, 0, 0];
            std::thread::sleep(Duration::from_millis(1));
            b[0] = header.get(self.0).copied().unwrap_or(0);
            self.0 += 1;
            Ok(1)
        }
    }

    impl Write for Drip {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn read_until_stops_slow_sender() {
        let mut c = Conn::new(Drip(0));
        let t = Instant::now();
        let r = c.read_until(Some(t + Duration::from_millis(50)));
        assert!(matches!(r, Err(HikConnectError::Timeout(_))));
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn packet_round_trip() {
        let p = encode_packet(b"abc", channel::STREAM, code::KEEPALIVE_REQ, 7).unwrap();
        assert_eq!(&p[..HEADER_SIZE], &[0x24, 0x01, 0, 3, 0, 7, 0x01, 0x32]);
        let h: [u8; 8] = p[..8].try_into().unwrap();
        assert_eq!(
            decode_header(&h).unwrap(),
            (channel::STREAM, 3, 7, code::KEEPALIVE_REQ)
        );
        let mut bad = h;
        bad[0] = 0x25;
        assert!(decode_header(&bad).is_err());
        bad = h;
        bad[1] = 0x07;
        assert!(decode_header(&bad).is_err());
        assert!(encode_packet(&vec![0; 70_000], 0, 0, 0).is_err());
    }

    #[test]
    fn protobuf_request_and_response() {
        let req = stream_info_request("ysproto://h:1/live", Some("k"));
        let f = read_fields(&req).unwrap();
        assert_eq!(f[0], (1, Field::Bytes(b"ysproto://h:1/live".to_vec())));
        assert_eq!(f[1], (2, Field::Bytes(b"k".to_vec())));
        assert_eq!(f[3], (4, Field::Int(0)));
        assert_eq!(read_fields(&keepalive_request("s")).unwrap()[0].0, 1);

        let mut rsp = Vec::new();
        put_int(&mut rsp, 1, 300);
        put_bytes(&mut rsp, 4, b"ssn");
        put_bytes(&mut rsp, 5, b"key");
        put_bytes(&mut rsp, 7, b"ysproto://v:2/live");
        let i = parse_stream_info(&rsp).unwrap();
        assert_eq!(i.result, Some(300));
        assert_eq!(i.stream_ssn.as_deref(), Some("ssn"));
        assert_eq!(i.vtm_stream_key.as_deref(), Some("key"));
        assert_eq!(i.stream_url.as_deref(), Some("ysproto://v:2/live"));
        // Debug не показує сеанс і ключі.
        let dbg = format!("{i:?}");
        assert!(!dbg.contains("ssn\"") && !dbg.contains("key\""), "{dbg}");
        // Обрізане поле — помилка, а не паніка.
        assert!(read_fields(&[0x0a, 0x05, 1]).is_err());
        assert!(read_fields(&[0x08]).is_err());
        assert!(read_fields(&[0x0d, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn live_url_keeps_biz_params_and_overrides() {
        let u = live_url(&LiveUrl {
            host: "203.0.113.9",
            port: 8554,
            serial: "SN1",
            stream_biz_url: "ysproto://x/live?biz=4&chn=9&q=a%20b",
            vtdu_token: "t/1",
            channel: 2,
            stream: 2,
            client_type: 55,
            timestamp_ms: 5,
        });
        assert_eq!(
            u,
            "ysproto://203.0.113.9:8554/live?biz=4&chn=2&q=a+b&dev=SN1&stream=2&cln=55\
             &isp=0&auth=1&ssn=t%2F1&vip=0&timestamp=5"
        );
        assert_eq!(url_host_port(&u).unwrap(), ("203.0.113.9".into(), 8554));
        assert_eq!(
            url_host_port("ysproto://[2001:db8::1]:8554/live").unwrap(),
            ("2001:db8::1".into(), 8554)
        );
        assert!(url_host_port("http://h:1/").is_err());
        assert!(url_host_port("ysproto://h/live").is_err());
    }

    #[test]
    fn playback_url_and_time() {
        let p = LiveUrl {
            host: "203.0.113.9",
            port: 8554,
            serial: "SN1",
            stream_biz_url: "biz=4&vip=1",
            vtdu_token: "t",
            channel: 3,
            stream: 1,
            client_type: 55,
            timestamp_ms: 0x1_0000_0005,
        };
        assert_eq!(
            playback_url(&p, "20261216T200000Z", "20261216T200100Z"),
            "ysproto://203.0.113.9:8554/playback?biz=4&dev=SN1&chn=3&stream=1&cln=55&isp=0\
             &auth=1&ssn=t&timestamp=4294967301&begin=20261216T200000Z&end=20261216T200100Z\
             &serial=SN1&etp=1&rnd=5"
        );
        assert_eq!(
            playback_time("2026-12-16T20:15:07").as_deref(),
            Some("20261216T201507Z")
        );
        assert_eq!(
            playback_time(" 2026-12-16 20:15:07 ").as_deref(),
            Some("20261216T201507Z")
        );
        for bad in [
            "2026-12-16",
            "2026-13-16T20:15:07",
            "2026-12-16T24:00:00",
            "x",
        ] {
            assert_eq!(playback_time(bad), None, "{bad}");
        }
        let r = read_fields(&stream_info_request_with("u", None, Some(10))).unwrap();
        assert_eq!(last_int(&r, 8), Some(10));
        assert_eq!(
            last_int(&read_fields(&stream_info_request("u", None)).unwrap(), 8),
            None
        );
    }

    #[test]
    fn transport_and_sign() {
        assert_eq!(detect_transport(&[0, 0, 1, 0xBA, 0]), Transport::MpegPs);
        assert_eq!(detect_transport(&[0x47, 0]), Transport::MpegTs);
        assert_eq!(detect_transport(&[0x80, 0x60]), Transport::Rtp);
        assert_eq!(detect_transport(&[]), Transport::Unknown);
        // {"s":"abc"} без доповнення.
        let jwt = "x.eyJzIjoiYWJjIn0.y";
        assert_eq!(session_sign(jwt).as_deref(), Some("abc"));
        assert_eq!(session_sign("x.eyJhIjoxfQ.y"), None);
        assert_eq!(session_sign("nojwt"), None);
    }

    /// Читач, що віддає дані частинами і між ними — тайм-аут.
    struct Choppy(Vec<Result<Vec<u8>, std::io::ErrorKind>>);

    impl Read for Choppy {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            match self.0.remove(0) {
                Ok(d) => {
                    buf[..d.len()].copy_from_slice(&d);
                    Ok(d.len())
                }
                Err(k) => Err(k.into()),
            }
        }
    }

    impl Write for Choppy {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn timeout_mid_packet_keeps_data() {
        let p = encode_packet(b"hello", channel::STREAM, 0, 3).unwrap();
        let mut c = Conn::new(Choppy(vec![
            Ok(p[..3].to_vec()),
            Err(std::io::ErrorKind::WouldBlock),
            Ok(p[3..10].to_vec()),
            Err(std::io::ErrorKind::TimedOut),
            Ok(p[10..].to_vec()),
        ]));
        assert!(matches!(c.read(), Err(HikConnectError::Timeout(_))));
        assert!(matches!(c.read(), Err(HikConnectError::Timeout(_))));
        assert_eq!(c.read().unwrap().body, b"hello");
        assert!(matches!(c.read(), Err(HikConnectError::Network(_))));
    }

    #[test]
    fn conn_reads_and_writes_packets() {
        let mut wire = encode_packet(b"hi", channel::STREAM, 0, 1).unwrap();
        wire.extend(encode_packet(b"", channel::MESSAGE, code::KEEPALIVE_RSP, 2).unwrap());
        let mut c = Conn::new(std::io::Cursor::new(wire));
        let p = c.read().unwrap();
        assert_eq!(
            (p.channel, p.body.as_slice()),
            (channel::STREAM, &b"hi"[..])
        );
        assert_eq!(c.read().unwrap().code, code::KEEPALIVE_RSP);
        assert!(matches!(c.read(), Err(HikConnectError::Network(_))));
    }
}
