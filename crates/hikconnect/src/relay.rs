//! Відео через ретранслятор Hik-Connect (VTM/VTDU): сеанс акаунта, відкриття потоку,
//! розшифровані NAL H.265 і перевірка пристрою (Фази 11.9.1а, 11.9.2).
//!
//! Для реєстратора за NAT відео доступне лише через ретранслятор. [`Relay`] тримає сесію
//! акаунта (оновлює прострочену), кеш ресурсів VTM і запас одноразових токенів VTDU.
//! [`RelayStream`] — один відкритий потік: живий (RTP з H.265) або архів (MPEG-PS); він
//! надсилає keepalive, перевіряє код перевірки на першому зашифрованому наборі параметрів (VPS або SPS) і віддає
//! розшифровані NAL з мітками часу 90 кГц.

use hikview_core::lang::tr;
use hikview_core::trf;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hikview_core::time::RecTime;
use serde_json::{Map, Value};

use crate::records::{self, Record};
use crate::vtm::{self, Conn, LiveUrl, channel, code};
use crate::{Client, HikConnectError, Session, ps, video};

/// Тип клієнта в адресі потоку (як у застосунку Hik-Connect для ПК).
pub const CLIENT_TYPE: u32 = 55;
/// Основний потік і субпотік в адресі потоку.
pub const STREAM_MAIN: u32 = 1;
pub const STREAM_SUB: u32 = 2;
/// Немає запису за цей час (архів).
pub const RESULT_NO_RECORD: u64 = 5402;
/// Пристрій не підключений до ретранслятора.
pub const RESULT_NOT_CONNECTED: u64 = 5404;
/// Токен VTDU недійсний: узяти новий.
pub const RESULT_BAD_TOKEN: u64 = 5406;
/// Порожній канал реєстратора: перевірка переходить до наступного.
pub const RESULT_EMPTY_CHANNEL: u64 = 5456;
/// Скільки зберігати список ресурсів VTM.
pub const RESOURCES_TTL: Duration = Duration::from_secs(600);
/// Період keepalive потоку.
pub const KEEPALIVE_EVERY: Duration = Duration::from_secs(5);
/// Тайм-аут читання сокета потоку: межу [`RelayStream::next_nal`] перевіряємо не рідше.
const READ_SLICE: Duration = Duration::from_millis(200);
/// Записів в одній відповіді пошуку; стільки ж — відповідь неповна, відрізок ділиться.
pub const RECORDS_PAGE: u32 = 100;
/// Код відповіді пошуку записів на відрізок без записів.
pub const RECORDS_NONE: i64 = 2004;
/// Найбільше запитів пошуку на один відрізок.
pub const RECORDS_MAX_QUERIES: usize = 64;
/// Таймаут запиту архіву на сервері (поле 8 `StreamInfoReq`), як у застосунку Hik-Connect.
const PLAYBACK_SERVER_TIMEOUT_S: u32 = 10;

// ---------- ресурси ----------

/// Канал пристрою в ресурсах ретранслятора.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayChannel {
    pub channel: u32,
    /// Назва каналу в Hik-Connect (`resourceName`), може бути порожньою.
    pub name: String,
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
                name: text(r.get("resourceName")).trim().to_owned(),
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

// ---------- помилки ----------

/// Значення кодів відмови з довідника кодів помилок EZVIZ (не перевірено для Hik-Connect).
pub fn result_hint(code: u64) -> &'static str {
    match code {
        5402 => tr(" (немає запису за цей час)", " (no recording at this time)"),
        5404 => tr(
            " (пристрій не підключений до ретранслятора)",
            " (the device is not connected to the relay)",
        ),
        5405 => tr(
            " (ретранслятор не дочекався відповіді пристрою)",
            " (the relay got no answer from the device in time)",
        ),
        5406 => tr(" (токен VTDU недійсний)", " (invalid VTDU token)"),
        5409 => tr(
            " (на пристрої ввімкнено захист приватності)",
            " (privacy mode is on for the device)",
        ),
        5411 => tr(" (немає прав для токена)", " (no rights for the token)"),
        5415 => tr(" (неправильний канал)", " (wrong channel)"),
        5451 => tr(
            " (пристрій не підтримує цей потік)",
            " (the device does not support this stream)",
        ),
        5452 | 5458 => tr(
            " (пристрій не зміг з'єднатися з ретранслятором)",
            " (the device could not connect to the relay)",
        ),
        5454 | 5455 | 5457 => tr(
            " (час з'єднання пристрою з ретранслятором вичерпано)",
            " (the device timed out connecting to the relay)",
        ),
        5456 => tr(
            " (камера каналу недоступна; трапляється на порожніх каналах)",
            " (the channel camera is unavailable; happens on empty channels)",
        ),
        _ => "",
    }
}

/// Помилка відкриття або читання потоку ретранслятора.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RelayError {
    /// Ретранслятор відмовив: код `result` з `StreamInfoRsp`.
    #[error("{}", hikview_core::trf!("ретранслятор відмовив: код {0}{hint}", "the relay refused: code {0}{hint}", .0, hint = result_hint(*.0)))]
    Refused(u64),
    #[error(
        "{}",
        hikview_core::lang::tr(
            "відео зашифроване: потрібен код перевірки пристрою",
            "the video is encrypted: the device verification code is needed"
        )
    )]
    NeedCode,
    #[error(
        "{}",
        hikview_core::lang::tr("код перевірки не підійшов", "the verification code is wrong")
    )]
    WrongCode,
    #[error("{}", hikview_core::trf!("у Hik-Connect немає каналу {0} цього пристрою", "Hik-Connect has no channel {0} for this device", .0))]
    NoChannel(u32),
    #[error(
        "{}",
        hikview_core::lang::tr(
            "Hik-Connect не дав адреси сервера ретранслятора",
            "Hik-Connect gave no relay server address"
        )
    )]
    NoServer,
    #[error(transparent)]
    Api(#[from] HikConnectError),
}

impl RelayError {
    /// Чи варто повторити ту саму дію пізніше. Не варто, коли повтор дасть те саме:
    /// пристрій не підключений до ретранслятора, порожній канал, немає запису, код не
    /// підходить, сесію не оновити (потрібен вхід).
    pub fn retryable(&self) -> bool {
        match self {
            RelayError::Refused(c) => !matches!(
                *c,
                RESULT_NO_RECORD
                    | RESULT_NOT_CONNECTED
                    | RESULT_EMPTY_CHANNEL
                    | 5409
                    | 5411
                    | 5415
                    | 5451
            ),
            RelayError::NeedCode | RelayError::WrongCode | RelayError::NoChannel(_) => false,
            RelayError::NoServer => true,
            RelayError::Api(e) => match e {
                HikConnectError::Network(_) | HikConnectError::Timeout(_) => true,
                HikConnectError::Http(c) => *c >= 500 || *c == 429,
                _ => false,
            },
        }
    }
}

// ---------- перевірка першого набору параметрів ----------

/// Що показав перший набір параметрів потоку (VPS H.265 або SPS H.264).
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

/// Скільки збігів заголовка ([`video::KeyCheck::Likely`]) поспіль вважати перевіркою коду,
/// коли набір параметрів закороткий для перевірки: з чужим кодом — раз на 65 536.
const LIKELY_NEEDED: u8 = 2;

// ---------- потік ----------

/// Мітка часу без переповнення: `bits` — розрядність мітки в потоці (32 для RTP, 33 для
/// PTS MPEG-PS). Нове значення береться найближчим до попереднього по колу мітки, тож
/// перехід через нуль і перестановка кадрів (B-кадри) поряд із ним не збивають шкалу.
/// Від'ємний результат (кадр до першого, на самому початку) обрізається до нуля.
#[derive(Debug, Default, Clone, Copy)]
struct Unwrap {
    last: Option<i128>,
}

impl Unwrap {
    fn push(&mut self, v: u64, bits: u32) -> u64 {
        let period = 1i128 << bits;
        let v = i128::from(v) & (period - 1);
        let full = match self.last {
            None => v,
            Some(last) => {
                let mut d = (v - last).rem_euclid(period);
                if d >= period / 2 {
                    d -= period;
                }
                last + d
            }
        };
        self.last = Some(full);
        u64::try_from(full.max(0)).unwrap_or(u64::MAX)
    }
}

/// NAL з потоку ретранслятора: розшифрований, без стартового коду.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nal {
    pub data: Vec<u8>,
    /// Мітка часу, 90 кГц, без переповнення (RTP для живого потоку, PTS для архіву).
    pub ts: u64,
    pub codec: video::Codec,
}

impl Nal {
    pub fn nal_type(&self) -> Option<u8> {
        self.codec.nal_type(&self.data)
    }
}

/// Лічильники потоку.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StreamStats {
    pub packets: u64,
    pub bytes: u64,
    pub nals: u64,
    pub decrypted: u64,
    /// Втрачені пакети RTP і відкинуті через це фрагменти.
    pub rtp_lost: u64,
    pub rtp_dropped: u64,
}

/// Відкритий потік ретранслятора.
pub struct RelayStream<S = TcpStream> {
    conn: Conn<S>,
    ssn: String,
    decryptor: Option<video::Decryptor>,
    /// Кодек за першим набором параметрів; `None` — його ще не було.
    codec: Option<video::Codec>,
    /// Позначка шифрування першого набору параметрів; `None` — його ще не було.
    encrypted: Option<bool>,
    /// Код перевірено на розшифрованому NAL (для незашифрованого потоку — завжди).
    code_checked: bool,
    /// Збігів заголовка поспіль, поки код не перевірено.
    likely: u8,
    depack: video::Depacketizer,
    demux: ps::PsDemuxer,
    splitter: ps::NalSplitter<(bool, u64)>,
    is_ps: Option<bool>,
    rtp_ts: Unwrap,
    pts: Unwrap,
    ps_ts: u64,
    keepalive_every: Duration,
    next_keepalive: Instant,
    queue: VecDeque<Nal>,
    stats: StreamStats,
}

impl RelayStream<TcpStream> {
    /// Відкрити потік за адресою `ysproto://…` (з токеном — не друкувати): з'єднання,
    /// `StreamInfoReq`, перенаправлення VTM → VTDU. Відмова сервера — [`RelayError::Refused`].
    pub fn open(
        url: &str,
        timeout: Duration,
        playback: bool,
        code: Option<&str>,
    ) -> Result<Self, RelayError> {
        let server_timeout = playback.then_some(PLAYBACK_SERVER_TIMEOUT_S);
        let (conn, info, _) = vtm::open_with(url, timeout, server_timeout)?;
        if let Some(r) = info.result.filter(|&r| r != 0) {
            return Err(RelayError::Refused(r));
        }
        conn.get_ref()
            .set_read_timeout(Some(READ_SLICE))
            .map_err(|e| HikConnectError::Network(e.to_string()))?;
        Ok(Self::new(conn, info.stream_ssn.unwrap_or_default(), code))
    }
}

impl<S: Read + Write> RelayStream<S> {
    /// Потік над уже відкритим з'єднанням; `ssn` — сеанс потоку для keepalive.
    pub fn new(conn: Conn<S>, ssn: String, code: Option<&str>) -> Self {
        Self {
            conn,
            ssn,
            decryptor: code
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(|c| video::Decryptor::new(&video::key_from_str(c))),
            codec: None,
            encrypted: None,
            code_checked: false,
            likely: 0,
            depack: video::Depacketizer::new(),
            demux: ps::PsDemuxer::new(),
            splitter: ps::NalSplitter::new(),
            is_ps: None,
            rtp_ts: Unwrap::default(),
            pts: Unwrap::default(),
            ps_ts: 0,
            keepalive_every: KEEPALIVE_EVERY,
            next_keepalive: Instant::now() + KEEPALIVE_EVERY,
            queue: VecDeque::new(),
            stats: StreamStats::default(),
        }
    }

    /// Чи зашифроване відео (за першим набором параметрів); `None` — він ще не прийшов.
    pub fn encrypted(&self) -> Option<bool> {
        self.encrypted
    }

    /// Кодек потоку; `None` — першого набору параметрів ще не було.
    pub fn codec(&self) -> Option<video::Codec> {
        self.codec
    }

    /// Чи перевірено код на розшифрованому відео. Для незашифрованого потоку — так, щойно
    /// прийшов перший набір параметрів. Набір параметрів, коротший за блок AES, нічого не
    /// показує, тоді код перевіряється на наступних зашифрованих NAL.
    pub fn code_checked(&self) -> bool {
        self.code_checked
    }

    /// Чи потік — MPEG-PS (архів); `None` — ще не відомо.
    pub fn is_ps(&self) -> Option<bool> {
        self.is_ps
    }

    pub fn stats(&self) -> StreamStats {
        let mut s = self.stats;
        s.rtp_lost = self.depack.stats.lost;
        s.rtp_dropped = self.depack.stats.dropped;
        s
    }

    /// Наступний NAL. `Ok(None)` — до `until` нічого не прийшло, потік живий: можна
    /// викликати знову. NAL до першого набору параметрів (VPS H.265, SPS H.264)
    /// пропускаються: декодер почне з нього. Зашифроване відео без коду —
    /// [`RelayError::NeedCode`], з чужим кодом — [`RelayError::WrongCode`] на першому NAL,
    /// де є що перевірити (до цього NAL з чужим кодом у чергу не потрапляє).
    pub fn next_nal(&mut self, until: Instant) -> Result<Option<Nal>, RelayError> {
        loop {
            if let Some(n) = self.queue.pop_front() {
                return Ok(Some(n));
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            if !self.ssn.is_empty() && Instant::now() >= self.next_keepalive {
                self.conn.send(
                    &vtm::keepalive_request(&self.ssn),
                    channel::MESSAGE,
                    code::KEEPALIVE_REQ,
                )?;
                self.next_keepalive = Instant::now() + self.keepalive_every;
            }
            let deadline = if self.ssn.is_empty() {
                until
            } else {
                until.min(self.next_keepalive)
            };
            let p = match self.conn.read_until(Some(deadline)) {
                Ok(p) => p,
                Err(HikConnectError::Timeout(_)) => continue,
                Err(e) => return Err(e.into()),
            };
            self.handle(&p)?;
        }
    }

    fn handle(&mut self, p: &vtm::Packet) -> Result<(), RelayError> {
        if !matches!(p.channel, channel::STREAM | channel::PLAYBACK_STREAM) {
            return Ok(());
        }
        self.stats.packets += 1;
        self.stats.bytes += p.body.len() as u64;
        let mut raw: Vec<(Vec<u8>, bool, u64)> = Vec::new();
        if *self.is_ps.get_or_insert_with(|| ps::looks_like_ps(&p.body)) {
            let mut video = Vec::new();
            self.demux.push(&p.body, &mut |pes| {
                if pes.stream_id == ps::VIDEO_ID {
                    video.push(pes);
                }
            });
            for pes in video {
                if let Some(pts) = pes.pts {
                    self.ps_ts = self.pts.push(pts, 33);
                }
                self.splitter.push(
                    &pes.payload,
                    (pes.scrambled, self.ps_ts),
                    &mut |n, (e, t)| {
                        raw.push((n, e, t));
                    },
                );
            }
        } else {
            let Some(r) = video::parse_rtp(&p.body) else {
                return Ok(());
            };
            if r.payload_type != video::PT_VIDEO {
                return Ok(());
            }
            let ts = self.rtp_ts.push(u64::from(r.timestamp), 32);
            self.depack
                .push(r.sequence, r.payload, r.hik_encrypted(), &mut |n, e| {
                    raw.push((n, e, ts));
                });
        }
        for (mut data, flagged, ts) in raw {
            // Кодек: з розбору RTP або (MPEG-PS) за першим набором параметрів.
            let Some(codec) = self
                .codec
                .or_else(|| self.depack.codec())
                .or_else(|| video::detect_codec(&data))
            else {
                continue;
            };
            if self.encrypted.is_none() {
                if codec.nal_type(&data) != Some(codec.first_param_set()) {
                    continue;
                }
                self.codec = Some(codec);
                self.encrypted = Some(flagged);
                self.code_checked = !flagged;
            }
            if flagged {
                let Some(d) = &self.decryptor else {
                    return Err(RelayError::NeedCode);
                };
                if !self.code_checked {
                    match d.check_key(codec, &data) {
                        video::KeyCheck::Valid => self.code_checked = true,
                        video::KeyCheck::Likely => {
                            self.likely += 1;
                            self.code_checked = self.likely >= LIKELY_NEEDED;
                        }
                        video::KeyCheck::Wrong => return Err(RelayError::WrongCode),
                        video::KeyCheck::Unknown => {}
                    }
                }
                d.decrypt_nal(codec, &mut data);
                self.stats.decrypted += 1;
            }
            if data.is_empty() {
                continue;
            }
            self.stats.nals += 1;
            self.queue.push_back(Nal { data, ts, codec });
        }
        Ok(())
    }
}

// ---------- сеанс акаунта ----------

/// Що запитати в ретранслятора.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Живий потік: [`STREAM_MAIN`] або [`STREAM_SUB`].
    Live { stream: u32 },
    /// Архів від `begin` до `end` — місцевий час пристрою `YYYY-MM-DDTHH:MM:SS`.
    /// Ретранслятор віддає основний потік з реальною швидкістю.
    Playback { begin: String, end: String },
}

struct State {
    session: Session,
    /// Сесію оновлено: її треба зберегти.
    changed: bool,
    resources: Option<(Instant, Value)>,
    tokens: Vec<String>,
}

/// Результат [`Relay::records`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordsFound {
    pub records: Vec<Record>,
    /// Список неповний: чому.
    pub incomplete: Option<String>,
}

/// Сеанс ретранслятора для одного акаунта: сесія, кеш ресурсів VTM, запас токенів VTDU.
/// Можна ділити між потоками (`Arc<Relay>`).
pub struct Relay {
    client: Client,
    state: Mutex<State>,
    /// Оновлення сесії — по одному: другий потік бере вже оновлену.
    refreshing: Mutex<()>,
}

impl Relay {
    pub fn new(client: Client, session: Session) -> Self {
        Self {
            client,
            state: Mutex::new(State {
                session,
                changed: false,
                resources: None,
                tokens: Vec::new(),
            }),
            refreshing: Mutex::new(()),
        }
    }

    pub fn into_client(self) -> Client {
        self.client
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Оновлену сесію — один раз, щоб зберегти її замість старої.
    pub fn take_updated_session(&self) -> Option<Session> {
        let mut st = self.state();
        std::mem::take(&mut st.changed).then(|| st.session.clone())
    }

    /// Запит до API з сесією; прострочену сесію оновлює один раз. Сервер відмовив в
    /// оновленні — [`HikConnectError::SessionExpired`] (потрібен новий вхід); мережеві
    /// збої оновлення повертаються як є.
    fn call<T>(
        &self,
        f: impl Fn(&Client, &Session) -> Result<T, HikConnectError>,
    ) -> Result<T, HikConnectError> {
        let used = self.state().session.clone();
        match f(&self.client, &used) {
            Err(HikConnectError::SessionExpired) => {
                let _one = self.refreshing.lock().unwrap_or_else(|e| e.into_inner());
                let current = self.state().session.clone();
                if current.session_id != used.session_id {
                    // Інший потік уже оновив сесію.
                    return f(&self.client, &current);
                }
                let mut s = current;
                self.client.refresh(&mut s)?;
                {
                    let mut st = self.state();
                    st.session = s.clone();
                    st.changed = true;
                }
                f(&self.client, &s)
            }
            r => r,
        }
    }

    /// Канали пристрою в ресурсах ретранслятора (список кешується на [`RESOURCES_TTL`]).
    pub fn channels(&self, serial: &str) -> Result<Vec<RelayChannel>, HikConnectError> {
        let cached = self
            .state()
            .resources
            .as_ref()
            .filter(|(t, _)| t.elapsed() < RESOURCES_TTL)
            .map(|(_, v)| v.clone());
        let res = match cached {
            Some(v) => v,
            None => {
                let v = self.call(|c, s| c.vtm_resources(s))?;
                self.state().resources = Some((Instant::now(), v.clone()));
                v
            }
        };
        Ok(relay_channels(&res, serial))
    }

    /// Забути кеш ресурсів (наприклад, після «каналу немає»).
    pub fn forget_resources(&self) {
        self.state().resources = None;
    }

    /// Записи архіву каналу за відрізок (місцевий час пристрою). Запит — не більше доби;
    /// неповна відповідь (`isFinished = 0` чи `RECORDS_PAGE` записів) ділиться навпіл, до
    /// `RECORDS_MAX_QUERIES` запитів. Записи обрізаються межами відрізка, сортуються.
    /// Ліміт запитів чи помилка після отриманих записів — частковий список з поясненням
    /// у [`RecordsFound::incomplete`]; помилка до перших записів — помилка.
    pub fn records(
        &self,
        serial: &str,
        channel: u32,
        from: RecTime,
        to: RecTime,
    ) -> Result<RecordsFound, HikConnectError> {
        let mut pending = vec![(from.seconds(), to.seconds())];
        let mut out: Vec<Record> = Vec::new();
        let mut incomplete = None;
        let mut queries = 0;
        while let Some((a, b)) = pending.pop() {
            if b <= a {
                continue;
            }
            if b - a > 86_400 {
                pending.extend([(a + 86_400, b), (a, a + 86_400)]);
                continue;
            }
            if queries >= RECORDS_MAX_QUERIES {
                incomplete = Some(trf!(
                    "записів забагато: після {RECORDS_MAX_QUERIES} запитів пошук зупинено",
                    "too many recordings: search stopped after {RECORDS_MAX_QUERIES} requests"
                ));
                break;
            }
            queries += 1;
            let (fa, fb) = (
                RecTime::from_seconds(a).to_string(),
                RecTime::from_seconds(b).to_string(),
            );
            let page = self
                .call(|c, s| c.records(s, serial, channel, &fa, &fb, RECORDS_PAGE))
                .and_then(|root| records::parse(&root).map_err(HikConnectError::Json));
            let page = match page {
                Ok(p) => p,
                // 2004 («设备异常») хмара дає на відрізок без записів (2026-12-17, NVR за
                // NAT: порожні відрізки — 2004, відрізок із записами — список).
                Err(HikConnectError::Api {
                    code: RECORDS_NONE, ..
                }) => continue,
                Err(e) if out.is_empty() => return Err(e),
                Err(e) => {
                    incomplete = Some(e.to_string());
                    break;
                }
            };
            let full = page.unfinished || page.records.len() >= RECORDS_PAGE as usize;
            if full && b - a > 1 {
                let m = a + (b - a) / 2;
                pending.extend([(m, b), (a, m)]);
                continue;
            }
            for mut r in page.records {
                r.begin = RecTime::from_seconds(r.begin.seconds().max(a));
                r.end = RecTime::from_seconds(r.end.seconds().min(b));
                if r.end.seconds() > r.begin.seconds() {
                    out.push(r);
                }
            }
        }
        out.sort_by_key(|r| (r.begin.seconds(), r.end.seconds()));
        out.dedup();
        Ok(RecordsFound {
            records: out,
            incomplete,
        })
    }

    fn token(&self) -> Result<String, HikConnectError> {
        if let Some(t) = self.state().tokens.pop() {
            return Ok(t);
        }
        let (mut fresh, _) = self.call(|c, s| c.vtdu_tokens(s))?;
        let t = fresh
            .pop()
            .ok_or_else(|| HikConnectError::Json("токени VTDU: порожній список".into()))?;
        self.state().tokens.extend(fresh);
        Ok(t)
    }

    /// Адреса потоку каналу (з токеном — не друкувати).
    pub fn url(&self, serial: &str, channel: u32, req: &Request) -> Result<String, RelayError> {
        let ch = self
            .channels(serial)?
            .into_iter()
            .find(|c| c.channel == channel)
            .ok_or(RelayError::NoChannel(channel))?;
        // Сервер каналу: спершу окремий запит (так робить застосунок Hik-Connect),
        // інакше — зі списку ресурсів.
        let server = match self.call(|c, s| c.stream_server_config(s, serial, channel)) {
            Ok(Value::Object(m)) => server_of(&m).or(ch.server),
            Err(HikConnectError::SessionExpired) => {
                return Err(HikConnectError::SessionExpired.into());
            }
            _ => ch.server,
        };
        let (host, port) = server.ok_or(RelayError::NoServer)?;
        let (begin, end) = match req {
            Request::Live { .. } => (String::new(), String::new()),
            Request::Playback { begin, end } => {
                let bad = || {
                    RelayError::Api(HikConnectError::Invalid(
                        tr(
                            "час архіву: очікується YYYY-MM-DDTHH:MM:SS",
                            "archive time: YYYY-MM-DDTHH:MM:SS expected",
                        )
                        .into(),
                    ))
                };
                (
                    vtm::playback_time(begin).ok_or_else(bad)?,
                    vtm::playback_time(end).ok_or_else(bad)?,
                )
            }
        };
        let token = self.token()?;
        let lu = LiveUrl {
            host: &host,
            port,
            serial,
            stream_biz_url: &ch.stream_biz_url,
            vtdu_token: &token,
            channel,
            stream: match req {
                Request::Live { stream } => *stream,
                Request::Playback { .. } => STREAM_MAIN,
            },
            client_type: CLIENT_TYPE,
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
        };
        Ok(match req {
            Request::Live { .. } => vtm::live_url(&lu),
            Request::Playback { .. } => vtm::playback_url(&lu, &begin, &end),
        })
    }

    /// Відкрити потік каналу. Недійсний токен (5406) — одна повторна спроба з новим.
    pub fn open(
        &self,
        serial: &str,
        channel: u32,
        req: &Request,
        code: Option<&str>,
        timeout: Duration,
    ) -> Result<RelayStream, RelayError> {
        let playback = matches!(req, Request::Playback { .. });
        let url = self.url(serial, channel, req)?;
        match RelayStream::open(&url, timeout, playback, code) {
            Err(RelayError::Refused(RESULT_BAD_TOKEN)) => {
                self.state().tokens.clear();
                let url = self.url(serial, channel, req)?;
                RelayStream::open(&url, timeout, playback, code)
            }
            r => r,
        }
    }
}

// ---------- перевірка пристрою ----------

/// Результат перевірки через ретранслятор.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckResult {
    /// Потік відкрито, перший набір параметрів (VPS або SPS) отримано.
    Video { channel: u32, verdict: Verdict },
    /// Ретранслятор відмовив (код `result` з `StreamInfoRsp`).
    Refused { channel: u32, code: u64 },
    /// Потік відкрито, але набір параметрів не прийшов за відведений час.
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
                Verdict::CodeOk => trf!(
                    "відео є (канал {channel}), код перевірки підійшов",
                    "video works (channel {channel}), the verification code is correct"
                ),
                Verdict::CodeWrong => trf!(
                    "відео є (канал {channel}), але код перевірки не підійшов: перевірте код \
                     на наклейці або в налаштуваннях Hik-Connect пристрою",
                    "video works (channel {channel}), but the verification code is wrong: check the code \
                     on the label or in the device’s Hik-Connect settings"
                ),
                Verdict::NeedCode => trf!(
                    "відео є (канал {channel}), але зашифроване: введіть код перевірки пристрою",
                    "video works (channel {channel}), but it is encrypted: enter the device verification code"
                ),
                Verdict::NotEncrypted => {
                    trf!(
                        "відео є (канал {channel}), не зашифроване; код не потрібен",
                        "video works (channel {channel}), not encrypted; no code needed"
                    )
                }
            },
            CheckResult::Refused { channel, code } => trf!(
                "ретранслятор відмовив (канал {channel}): код {code}{}",
                "the relay refused (channel {channel}): code {code}{}",
                result_hint(code)
            ),
            CheckResult::NoVideo { channel } => {
                trf!(
                    "потік відкрито (канал {channel}), але відео не надійшло вчасно",
                    "the stream opened (channel {channel}), but no video arrived in time"
                )
            }
            CheckResult::NoChannels => tr(
                "у Hik-Connect немає каналів цього пристрою для ретранслятора",
                "Hik-Connect has no channels of this device for the relay",
            )
            .into(),
            CheckResult::NoServer => tr(
                "канали є, але Hik-Connect не дав адреси сервера ретранслятора",
                "there are channels, but Hik-Connect gave no relay server address",
            )
            .into(),
        }
    }
}

/// Межі перевірки.
#[derive(Debug, Clone, Copy)]
pub struct CheckOptions {
    /// Очікування з'єднання і відповіді сервера.
    pub timeout: Duration,
    /// Скільки чекати першого набору параметрів після відкриття потоку.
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

/// Висновок за початком відео: незашифроване — за першим набором параметрів, зашифроване —
/// коли код перевірено ([`RelayStream::code_checked`]). `None` — до `until` висновку немає.
fn first_param_set_verdict<S: Read + Write>(
    stream: &mut RelayStream<S>,
    until: Instant,
) -> Result<Option<Verdict>, RelayError> {
    loop {
        match stream.next_nal(until) {
            Ok(Some(_)) if stream.encrypted() == Some(false) => {
                return Ok(Some(Verdict::NotEncrypted));
            }
            Ok(Some(_)) if stream.code_checked() => return Ok(Some(Verdict::CodeOk)),
            Ok(Some(_)) => {}
            Ok(None) => return Ok(None),
            Err(RelayError::NeedCode) => return Ok(Some(Verdict::NeedCode)),
            Err(RelayError::WrongCode) => return Ok(Some(Verdict::CodeWrong)),
            Err(e) => return Err(e),
        }
    }
}

/// Перевірити пристрій через ретранслятор: субпотік першого каналу з відео і перший набір
/// параметрів.
/// `code` — код перевірки (ключ шифрування відео), якщо є. Помилка
/// `Api(SessionExpired)` означає, що сесію не вдалося оновити: потрібен новий вхід.
pub fn check(
    relay: &Relay,
    serial: &str,
    code: Option<&str>,
    opts: CheckOptions,
) -> Result<CheckResult, RelayError> {
    let mut last = CheckResult::NoChannels;
    let req = Request::Live { stream: STREAM_SUB };
    for ch in relay
        .channels(serial)?
        .iter()
        .take(opts.max_channels.max(1))
    {
        let mut stream = match relay.open(serial, ch.channel, &req, code, opts.timeout) {
            Ok(s) => s,
            Err(RelayError::NoServer) => {
                if last == CheckResult::NoChannels {
                    last = CheckResult::NoServer;
                }
                continue;
            }
            Err(RelayError::Refused(r)) => {
                last = CheckResult::Refused {
                    channel: ch.channel,
                    code: r,
                };
                if r == RESULT_EMPTY_CHANNEL {
                    continue;
                }
                return Ok(last);
            }
            Err(e) => return Err(e),
        };
        return Ok(
            match first_param_set_verdict(&mut stream, Instant::now() + opts.wait)? {
                Some(verdict) => CheckResult::Video {
                    channel: ch.channel,
                    verdict,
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
    use std::net::TcpListener;

    /// VPS з правильним зарезервованим полем `0xFFFF` і тілом понад 16 байт.
    fn vps() -> Vec<u8> {
        let mut v = vec![0x40, 0x01, 0x0c, 0x01, 0xff, 0xff];
        v.extend((0..40).map(|i| i as u8));
        v
    }

    fn idr() -> Vec<u8> {
        let mut v = vec![0x26, 0x01, 0xAF];
        v.extend((0..60).map(|i| (i * 7 + 1) as u8));
        v
    }

    /// Зашифрувати NAL так, як це робить реєстратор (AES-128-ECB тіла після заголовка).
    fn encrypt(nal: &[u8], code: &str) -> Vec<u8> {
        let mut out = nal.to_vec();
        let cipher = aes::Aes128::new(&Array::from(video::key_from_str(code)));
        let body = &mut out[2..];
        let n = body.len().min(video::ENCRYPTED_PREFIX);
        for chunk in body[..n].as_chunks_mut::<16>().0 {
            let mut block = Array::from(*chunk);
            cipher.encrypt_block(&mut block);
            *chunk = block.into();
        }
        out
    }

    fn rtp(seq: u16, ts: u32, encrypted: bool, nal: &[u8]) -> Vec<u8> {
        let mut p = vec![0x80 | if encrypted { 0x10 } else { 0 }, video::PT_VIDEO];
        p.extend_from_slice(&seq.to_be_bytes());
        p.extend_from_slice(&ts.to_be_bytes());
        p.extend_from_slice(&[0x55, 0x66, 0x77, 0x88]);
        if encrypted {
            p.extend_from_slice(&[0x40, 0x00, 0x00, 0x01, 0x80, 0, 0, 0]);
        }
        p.extend_from_slice(nal);
        p
    }

    #[test]
    fn key_check_by_code() {
        let plain = vps();
        let enc = encrypt(&plain, "ABCDEF");
        let mut back = enc.clone();
        video::Decryptor::new(&video::key_from_str("ABCDEF"))
            .decrypt_nal(video::Codec::H265, &mut back);
        assert_eq!(back, plain);
        let check = |code: &str, codec, nal: &[u8]| {
            video::Decryptor::new(&video::key_from_str(code)).check_key(codec, nal)
        };
        use video::Codec::{H264, H265};
        use video::KeyCheck::{Valid, Wrong};
        assert_eq!(check("ABCDEF", H265, &enc), Valid);
        assert_eq!(check("QWERTY", H265, &enc), Wrong);
        // H.264: SPS з відкритою копією заголовка.
        let sps = encrypt_h264(&sps264(), "ABCDEF");
        assert_eq!(check("ABCDEF", H264, &sps), Valid);
        assert_eq!(check("QWERTY", H264, &sps), Wrong);
    }

    /// SPS H.264 (Main, рівень 3.1) з тілом понад 16 байт.
    fn sps264() -> Vec<u8> {
        let mut v = vec![0x67, 77, 0x40, 31];
        v.extend((0..40).map(|i| (i * 5 + 3) as u8));
        v
    }

    fn idr264() -> Vec<u8> {
        let mut v = vec![0x65, 0x88, 0x84];
        v.extend((0..60).map(|i| (i * 11 + 2) as u8));
        v
    }

    /// Зашифрувати NAL H.264 так, як це робить реєстратор: відкрита копія заголовка і
    /// AES-128-ECB усього NAL разом із заголовком.
    fn encrypt_h264(nal: &[u8], code: &str) -> Vec<u8> {
        let mut body = nal.to_vec();
        let cipher = aes::Aes128::new(&Array::from(video::key_from_str(code)));
        let n = body.len().min(video::ENCRYPTED_PREFIX);
        for chunk in body[..n].as_chunks_mut::<16>().0 {
            let mut block = Array::from(*chunk);
            cipher.encrypt_block(&mut block);
            *chunk = block.into();
        }
        [vec![nal[0]], body].concat()
    }

    #[test]
    fn channels_from_resources() {
        let res = json!({
            "resourceInfos": [
                {"deviceSerial": "SN1", "localIndex": "0", "resourceId": "r0", "streamBizUrl": "b0"},
                {"deviceSerial": "sn1", "localIndex": 3, "resourceId": "r3", "streamBizUrl": "b3"},
                {"deviceSerial": "SN1", "localIndex": "1", "resourceId": "r1", "streamBizUrl": "b1", "resourceName": " Двір "},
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
                    name: "Двір".into(),
                    stream_biz_url: "b1".into(),
                    server: Some(("vtm.example.com".into(), 8554)),
                },
                RelayChannel {
                    channel: 3,
                    name: String::new(),
                    stream_biz_url: "b3".into(),
                    server: None,
                },
            ]
        );
        assert!(relay_channels(&json!({}), "SN1").is_empty());
    }

    #[test]
    fn retryable_errors() {
        assert!(!RelayError::Refused(RESULT_NOT_CONNECTED).retryable());
        assert!(!RelayError::Refused(RESULT_EMPTY_CHANNEL).retryable());
        assert!(!RelayError::Refused(RESULT_NO_RECORD).retryable());
        assert!(RelayError::Refused(5405).retryable());
        assert!(!RelayError::WrongCode.retryable() && !RelayError::NeedCode.retryable());
        assert!(RelayError::Api(HikConnectError::Network("x".into())).retryable());
        assert!(RelayError::Api(HikConnectError::Http(503)).retryable());
        assert!(!RelayError::Api(HikConnectError::Http(403)).retryable());
        assert!(!RelayError::Api(HikConnectError::SessionExpired).retryable());
        assert!(
            RelayError::Refused(RESULT_NOT_CONNECTED)
                .to_string()
                .contains("не підключений")
        );
    }

    #[test]
    fn timestamps_unwrap() {
        let mut u = Unwrap::default();
        let near_end = u64::from(u32::MAX) - 10;
        assert_eq!(u.push(near_end, 32), near_end);
        assert_eq!(u.push(5, 32), (1u64 << 32) + 5);
        // Невеликий крок назад (перестановка кадрів) — не перехід через нуль.
        assert_eq!(u.push(2, 32), (1u64 << 32) + 2);
        let mut p = Unwrap::default();
        assert_eq!(p.push((1 << 33) - 1, 33), (1 << 33) - 1);
        assert_eq!(p.push(0, 33), 1 << 33);
        // B-кадри поряд із переходом через нуль (порядок декодування).
        let n = 1u64 << 33;
        let mut b = Unwrap::default();
        let got: Vec<u64> = [n - 6000, 1500, n - 3000, 4500]
            .iter()
            .map(|&v| b.push(v, 33))
            .collect();
        assert_eq!(got, vec![n - 6000, n + 1500, n - 3000, n + 4500]);
        // Кадр до першого на початку — нуль, без переповнення.
        let mut s = Unwrap::default();
        assert_eq!(
            (s.push(10, 32), s.push(u64::from(u32::MAX) - 5, 32)),
            (10, 0)
        );
    }

    /// Потік у пам'яті: читання з готових байтів (далі — «немає даних»), запис — у вектор.
    struct Mem {
        input: std::io::Cursor<Vec<u8>>,
        output: Vec<u8>,
    }

    impl Read for Mem {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            match self.input.read(b)? {
                0 => {
                    std::thread::sleep(Duration::from_millis(1));
                    Err(std::io::ErrorKind::WouldBlock.into())
                }
                n => Ok(n),
            }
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

    fn mem_stream(list: &[(u8, Vec<u8>)], code: Option<&str>) -> RelayStream<Mem> {
        let mut input = Vec::new();
        for (i, (ch, body)) in list.iter().enumerate() {
            input.extend(vtm::encode_packet(body, *ch, 0, i as u16).unwrap());
        }
        let conn = Conn::new(Mem {
            input: std::io::Cursor::new(input),
            output: Vec::new(),
        });
        RelayStream::new(conn, String::new(), code)
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_millis(100)
    }

    #[test]
    fn stream_decrypts_from_first_vps() {
        let list = [
            (channel::MESSAGE, vec![1, 2, 3]),
            // До першого VPS — пропускається.
            (channel::STREAM, rtp(1, 100, false, &[0x02, 0x01, 0xAA])),
            (
                channel::STREAM,
                rtp(2, 3600, true, &encrypt(&vps(), "ABCDEF")),
            ),
            (
                channel::STREAM,
                rtp(3, 3600, true, &encrypt(&idr(), "ABCDEF")),
            ),
            (channel::STREAM, rtp(4, 7200, false, &[0x02, 0x01, 0xBB])),
        ];
        let mut s = mem_stream(&list, Some("ABCDEF"));
        let a = s.next_nal(soon()).unwrap().unwrap();
        assert_eq!((a.data, a.ts), (vps(), 3600));
        assert_eq!(s.encrypted(), Some(true));
        assert_eq!(s.next_nal(soon()).unwrap().unwrap().data, idr());
        let c = s.next_nal(soon()).unwrap().unwrap();
        assert_eq!((c.data, c.ts), (vec![0x02, 0x01, 0xBB], 7200));
        // Даних більше немає: до межі часу — `None`, потік не закрито.
        assert_eq!(s.next_nal(soon()).unwrap(), None);
        let st = s.stats();
        assert_eq!((st.packets, st.nals, st.decrypted), (4, 3, 2));
        assert_eq!(s.is_ps(), Some(false));
        assert_eq!(s.codec(), Some(video::Codec::H265));
    }

    #[test]
    fn stream_decrypts_h264_from_first_sps() {
        let code = "ABCDEF";
        let idr = encrypt_h264(&idr264(), code);
        // IDR фрагментами FU-A: FU-індикатор (NRI 3, тип 28) і FU-заголовки.
        let (a, b) = idr[1..].split_at(30);
        let list = [
            // До першого SPS — пропускається.
            (channel::STREAM, rtp(1, 100, false, &[0x41, 0x9a, 0xAA])),
            (
                channel::STREAM,
                rtp(2, 3600, true, &encrypt_h264(&sps264(), code)),
            ),
            // PPS коротший за блок: шифротекст відкритий.
            (
                channel::STREAM,
                rtp(
                    3,
                    3600,
                    true,
                    &encrypt_h264(&[0x68, 0xee, 0x3c, 0x80], code),
                ),
            ),
            (
                channel::STREAM,
                rtp(4, 3600, true, &[&[0x7c, 0x85][..], a].concat()),
            ),
            (
                channel::STREAM,
                rtp(5, 3600, false, &[&[0x7c, 0x45][..], b].concat()),
            ),
            (channel::STREAM, rtp(6, 7200, false, &[0x41, 0x9a, 0xBB])),
        ];
        let mut s = mem_stream(&list, Some(code));
        let first = s.next_nal(soon()).unwrap().unwrap();
        assert_eq!((first.data, first.ts), (sps264(), 3600));
        assert_eq!(first.codec, video::Codec::H264);
        assert_eq!(s.codec(), Some(video::Codec::H264));
        assert_eq!(s.encrypted(), Some(true));
        assert_eq!(
            s.next_nal(soon()).unwrap().unwrap().data,
            vec![0x68, 0xee, 0x3c, 0x80]
        );
        let i = s.next_nal(soon()).unwrap().unwrap();
        assert_eq!((i.nal_type(), i.data), (Some(5), idr264()));
        assert_eq!(
            s.next_nal(soon()).unwrap().unwrap().data,
            vec![0x41, 0x9a, 0xBB]
        );
        assert_eq!(s.stats().decrypted, 3);
        // Чужий код і без коду — на першому SPS.
        let list = [(
            channel::STREAM,
            rtp(1, 0, true, &encrypt_h264(&sps264(), code)),
        )];
        assert_eq!(
            mem_stream(&list, Some("QWERTY")).next_nal(soon()),
            Err(RelayError::WrongCode)
        );
        assert_eq!(
            mem_stream(&list, None).next_nal(soon()),
            Err(RelayError::NeedCode)
        );
        assert!(mem_stream(&list, Some(code)).next_nal(soon()).is_ok());
        // Без шифрування.
        let list = [(channel::STREAM, rtp(1, 0, false, &sps264()))];
        let mut s = mem_stream(&list, None);
        assert_eq!(s.next_nal(soon()).unwrap().unwrap().data, sps264());
        assert_eq!(s.encrypted(), Some(false));
    }

    #[test]
    fn stream_rejects_wrong_or_missing_code() {
        let list = [(channel::STREAM, rtp(1, 0, true, &encrypt(&vps(), "ABCDEF")))];
        let mut s = mem_stream(&list, Some("QWERTY"));
        assert_eq!(s.next_nal(soon()), Err(RelayError::WrongCode));
        let mut s = mem_stream(&list, None);
        assert_eq!(s.next_nal(soon()), Err(RelayError::NeedCode));
        // Без шифрування код не потрібен.
        let list = [(channel::STREAM, rtp(1, 0, false, &vps()))];
        let mut s = mem_stream(&list, None);
        assert_eq!(s.next_nal(soon()).unwrap().unwrap().data, vps());
        assert_eq!(s.encrypted(), Some(false));
    }

    #[test]
    fn short_sps_defers_code_check_to_next_encrypted_nals() {
        let code = "ABCDEF";
        // SPS без VUI: шифротекст коротший за блок, тобто відкритий.
        let short_sps = [
            0x67, 77, 0x40, 30, 0x95, 0xa8, 0x2d, 0x0f, 0x69, 0xb8, 0x08, 0x08,
        ];
        let p = |seq, nal: &[u8], enc| (channel::STREAM, rtp(seq, 0, enc, nal));
        let list = [
            p(1, &encrypt_h264(&short_sps, code), true),
            p(2, &encrypt_h264(&idr264(), code), true),
            p(3, &encrypt_h264(&idr264(), code), true),
        ];
        // Чужий код: SPS пройшов, але перший довгий NAL — помилка, у черзі лише SPS.
        let mut s = mem_stream(&list, Some("QWERTY"));
        assert_eq!(
            s.next_nal(soon()).unwrap().unwrap().data,
            short_sps.to_vec()
        );
        assert!(!s.code_checked());
        assert_eq!(s.next_nal(soon()), Err(RelayError::WrongCode));
        assert_eq!(
            first_param_set_verdict(&mut mem_stream(&list, Some("QWERTY")), soon()),
            Ok(Some(Verdict::CodeWrong))
        );
        // Правильний код: перевірено після двох збігів заголовка.
        let mut s = mem_stream(&list, Some(code));
        assert_eq!(
            s.next_nal(soon()).unwrap().unwrap().data,
            short_sps.to_vec()
        );
        assert_eq!(s.next_nal(soon()).unwrap().unwrap().data, idr264());
        assert!(!s.code_checked());
        assert_eq!(s.next_nal(soon()).unwrap().unwrap().data, idr264());
        assert!(s.code_checked());
        assert_eq!(
            first_param_set_verdict(&mut mem_stream(&list, Some(code)), soon()),
            Ok(Some(Verdict::CodeOk))
        );
        // Лише короткий SPS — висновку немає (не «код підійшов»).
        let list = [p(1, &encrypt_h264(&short_sps, code), true)];
        assert_eq!(
            first_param_set_verdict(&mut mem_stream(&list, Some("QWERTY")), soon()),
            Ok(None)
        );
    }

    #[test]
    fn stream_sends_keepalive() {
        let mut s = mem_stream(&[], None);
        s.ssn = "s1".into();
        s.keepalive_every = Duration::from_millis(10);
        s.next_keepalive = Instant::now();
        let r = s.next_nal(Instant::now() + Duration::from_millis(50));
        assert_eq!(r, Ok(None));
        let out = &s.conn.get_ref().output;
        let h: [u8; vtm::HEADER_SIZE] = out[..vtm::HEADER_SIZE].try_into().unwrap();
        let (ch, _, _, c) = vtm::decode_header(&h).unwrap();
        assert_eq!((ch, c), (channel::MESSAGE, code::KEEPALIVE_REQ));
        let one = vtm::HEADER_SIZE + vtm::keepalive_request("s1").len();
        assert!(out.len() >= 2 * one, "кілька keepalive за 50 мс");
    }

    /// PES відео з PTS і, за потреби, позначкою шифрування.
    fn pes(payload: &[u8], pts: u64, scrambled: bool) -> Vec<u8> {
        let mut v = vec![0, 0, 1, ps::VIDEO_ID];
        let len = u16::try_from(payload.len() + 8).unwrap();
        v.extend_from_slice(&len.to_be_bytes());
        v.push(if scrambled { 0x90 } else { 0x80 });
        v.extend_from_slice(&[0x80, 5]);
        v.push(0x21 | ((((pts >> 30) & 0x07) as u8) << 1));
        v.push((pts >> 22) as u8);
        v.push(0x01 | (((pts >> 14) as u8) & 0xFE));
        v.push((pts >> 7) as u8);
        v.push(0x01 | (((pts << 1) as u8) & 0xFE));
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn stream_from_mpeg_ps_with_pts() {
        let pack = [0, 0, 1, 0xBA, 0x44, 0, 4, 0, 4, 1, 0, 0, 3, 0xF8];
        let with = |p: Vec<u8>| [pack.to_vec(), p].concat();
        let start = [0u8, 0, 0, 1];
        let enc = encrypt(&vps(), "ABCDEF");
        let list = [
            (
                channel::STREAM,
                with(pes(&[&start[..], &enc].concat(), 9000, true)),
            ),
            (
                channel::STREAM,
                with(pes(
                    &[&start[..], &[0x02, 0x01, 0xAA]].concat(),
                    12600,
                    false,
                )),
            ),
            (
                channel::STREAM,
                with(pes(
                    &[&start[..], &[0x02, 0x01, 0xBB]].concat(),
                    16200,
                    false,
                )),
            ),
        ];
        let mut s = mem_stream(&list, Some("ABCDEF"));
        let a = s.next_nal(soon()).unwrap().unwrap();
        assert_eq!((a.data, a.ts), (vps(), 9000));
        let b = s.next_nal(soon()).unwrap().unwrap();
        assert_eq!((b.data, b.ts), (vec![0x02, 0x01, 0xAA], 12600));
        assert_eq!(s.is_ps(), Some(true));
        assert_eq!(s.encrypted(), Some(true));
        assert_eq!(s.codec(), Some(video::Codec::H265));

        // H.264 у MPEG-PS: та сама схема, що й у RTP (вживу не перевірено: архів
        // ретранслятор віддає з основного потоку, а він на пристроях — H.265).
        let list = [
            (
                channel::STREAM,
                with(pes(
                    &[&start[..], &encrypt_h264(&sps264(), "ABCDEF")].concat(),
                    9000,
                    true,
                )),
            ),
            (
                channel::STREAM,
                with(pes(
                    &[&start[..], &encrypt_h264(&idr264(), "ABCDEF")].concat(),
                    9000,
                    true,
                )),
            ),
            (
                channel::STREAM,
                with(pes(
                    &[&start[..], &[0x41, 0x9a, 0xBB]].concat(),
                    12600,
                    false,
                )),
            ),
        ];
        let mut s = mem_stream(&list, Some("ABCDEF"));
        assert_eq!(s.next_nal(soon()).unwrap().unwrap().data, sps264());
        assert_eq!(s.next_nal(soon()).unwrap().unwrap().data, idr264());
        assert_eq!(s.codec(), Some(video::Codec::H264));
    }

    /// Тестовий сервер VTM: приймає `StreamInfoReq`, відповідає `rsp`, надсилає `media` і
    /// ще трохи тримає з'єднання. Повертає тіло запиту.
    fn server(
        rsp: vtm::StreamInfo,
        media: Vec<Vec<u8>>,
    ) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (tcp, _) = l.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut c = Conn::new(tcp);
            let req = c.read().unwrap();
            assert_eq!(req.code, code::STREAMINFO_REQ);
            c.send(
                &vtm::encode_stream_info(&rsp),
                channel::MESSAGE,
                code::STREAMINFO_RSP,
            )
            .unwrap();
            for m in &media {
                c.send(m, channel::STREAM, 0).unwrap();
            }
            std::thread::sleep(Duration::from_millis(300));
            req.body
        });
        (port, h)
    }

    #[test]
    fn open_follows_redirect_and_reads_video() {
        let (vtdu, h2) = server(
            vtm::StreamInfo {
                result: Some(0),
                stream_ssn: Some("ssn".into()),
                ..Default::default()
            },
            vec![rtp(1, 90, false, &vps())],
        );
        let (vtm_port, h1) = server(
            vtm::StreamInfo {
                result: Some(1),
                stream_url: Some(format!("ysproto://127.0.0.1:{vtdu}/live?dev=SN1")),
                vtm_stream_key: Some("k".into()),
                ..Default::default()
            },
            vec![],
        );
        let url = format!("ysproto://127.0.0.1:{vtm_port}/live?dev=SN1&chn=1");
        let mut s = RelayStream::open(&url, Duration::from_secs(2), false, None).unwrap();
        let n = s
            .next_nal(Instant::now() + Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(n.data, vps());
        // Другий запит несе ключ перенаправлення (поле 2).
        let second = h2.join().unwrap();
        let fields = vtm::read_fields(&second).unwrap();
        assert!(fields.iter().any(|(f, _)| *f == 2));
        h1.join().unwrap();
    }

    #[test]
    fn open_reports_refusal() {
        let (port, h) = server(
            vtm::StreamInfo {
                result: Some(RESULT_NOT_CONNECTED),
                ..Default::default()
            },
            vec![],
        );
        let url = format!("ysproto://127.0.0.1:{port}/live?dev=SN1");
        let r = RelayStream::open(&url, Duration::from_secs(2), false, None);
        assert_eq!(r.err(), Some(RelayError::Refused(RESULT_NOT_CONNECTED)));
        h.join().unwrap();
    }

    #[test]
    fn first_param_set_verdicts() {
        let list = [(channel::STREAM, rtp(1, 0, true, &encrypt(&vps(), "ABCDEF")))];
        let mut s = mem_stream(&list, Some("ABCDEF"));
        assert_eq!(
            first_param_set_verdict(&mut s, soon()),
            Ok(Some(Verdict::CodeOk))
        );
        let mut s = mem_stream(&list, Some("QWERTY"));
        assert_eq!(
            first_param_set_verdict(&mut s, soon()),
            Ok(Some(Verdict::CodeWrong))
        );
        let mut s = mem_stream(&list, None);
        assert_eq!(
            first_param_set_verdict(&mut s, soon()),
            Ok(Some(Verdict::NeedCode))
        );
        let mut s = mem_stream(&[], None);
        assert_eq!(first_param_set_verdict(&mut s, soon()), Ok(None));
    }

    /// Штучний API Hik-Connect: перший запит ресурсів — 401 (сесія прострочена), далі
    /// відповіді з ресурсами, токенами і сервером VTM `vtm_port`. Повертає адресу і
    /// журнал запитів (метод і шлях).
    fn api(vtm_port: u16) -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader};
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let log = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
        let log2 = log.clone();
        std::thread::spawn(move || {
            for tcp in l.incoming() {
                let Ok(tcp) = tcp else { break };
                let mut r = BufReader::new(tcp.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let mut len = 0;
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                let req: Vec<&str> = line.split_whitespace().take(2).collect();
                let req = req.join(" ");
                let first = !log2
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|l: &String| l.contains("pagelist"));
                log2.lock().unwrap().push(req.clone());
                let (status, json) = if req.contains("pagelist") && first {
                    (401, json!({}))
                } else if req.contains("pagelist") {
                    (
                        200,
                        json!({"meta": {"code": 200}, "page": {"hasNext": false},
                            "resourceInfos": [{"deviceSerial": "SN1", "localIndex": "1",
                                "resourceId": "r1", "streamBizUrl": "biz=1"}],
                            "VTM": {}}),
                    )
                } else if req.starts_with("PUT /v3/apigateway/login") {
                    (
                        200,
                        json!({"meta": {"code": 200},
                            "sessionInfo": {"sessionId": "s2", "refreshSessionId": "r2"}}),
                    )
                } else if req.contains("/api/user/token/get") {
                    (
                        200,
                        json!({"meta": {"code": 200}, "tokenArray": ["t1", "t2", "t3"]}),
                    )
                } else if req.contains("/v3/streaming/vtm/SN1/1") {
                    (
                        200,
                        json!({"meta": {"code": 200},
                            "streamServerConfig": {"externalIp": "127.0.0.1", "port": vtm_port}}),
                    )
                } else if req.contains("/v3/streaming/v2/records") {
                    // Відрізок довший за годину — «неповна відповідь»; коротший — один
                    // запис 10 хв від початку відрізка.
                    let q = req.replace("%3A", ":");
                    let arg = |k: &str| {
                        let v = q.split(&format!("{k}=")).nth(1).unwrap_or("");
                        RecTime::parse(v.split('&').next().unwrap_or("")).unwrap()
                    };
                    let (a, b) = (arg("startTime"), arg("stopTime"));
                    let day = RecTime::parse("2026-12-16").unwrap();
                    if a.seconds() - day.seconds() >= 7200 {
                        // Порожній відрізок: хмара відповідає 2004.
                        (200, json!({"meta": {"code": 2004, "message": "设备异常"}}))
                    } else if b.seconds() - a.seconds() > 3600 {
                        (
                            200,
                            json!({"meta": {"code": 200}, "isFinished": 0, "records": ""}),
                        )
                    } else {
                        let e = a.add_seconds(600).to_string();
                        (
                            200,
                            json!({"meta": {"code": 200}, "isFinished": 1,
                                "records": [{"B": a.to_string(), "E": e, "Type": 1}]}),
                        )
                    }
                } else {
                    (404, json!({}))
                };
                let body = json.to_string();
                let mut w = tcp;
                write!(
                    w,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (base, log)
    }

    #[test]
    fn records_split_unfinished_windows() {
        let (base, log) = api(1);
        let session = Session {
            base_url: base,
            session_id: "s1".into(),
            refresh_id: "r1".into(),
            user_id: "u".into(),
            expires_at: None,
        };
        let relay = Relay::new(
            Client::new(crate::Config::new("0".repeat(32))).unwrap(),
            session,
        );
        let day = RecTime::parse("2026-12-16").unwrap();
        let got = relay
            .records("SN1", 1, day, day.add_seconds(3 * 3600))
            .unwrap();
        assert_eq!(got.incomplete, None);
        let got = got.records;
        // 3 год → 1,5 год → чотири по 45 хв: по запису 10 хв на кожен, крім останнього
        // (2004 — записів немає).
        let begins: Vec<i64> = got
            .iter()
            .map(|r| r.begin.seconds() - day.seconds())
            .collect();
        assert_eq!(begins, vec![0, 2700, 5400]);
        assert!(
            got.iter()
                .all(|r| r.end.seconds() - r.begin.seconds() == 600)
        );
        let n = log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("records"))
            .count();
        assert_eq!(n, 7);
    }

    #[test]
    fn relay_refreshes_session_caches_and_checks() {
        let (vtm_port, h) = server(
            vtm::StreamInfo {
                result: Some(0),
                stream_ssn: Some("ssn".into()),
                ..Default::default()
            },
            vec![rtp(1, 90, true, &encrypt(&vps(), "ABCDEF"))],
        );
        let (base, log) = api(vtm_port);
        let mut cfg = crate::Config::new("0".repeat(32));
        cfg.timeout = Duration::from_secs(5);
        let session = Session {
            base_url: base,
            session_id: "s1".into(),
            refresh_id: "r1".into(),
            user_id: "u".into(),
            expires_at: None,
        };
        let relay = Relay::new(Client::new(cfg).unwrap(), session);
        let r = check(&relay, "SN1", Some("ABCDEF"), CheckOptions::default()).unwrap();
        assert_eq!(
            r,
            CheckResult::Video {
                channel: 1,
                verdict: Verdict::CodeOk
            }
        );
        h.join().unwrap();
        // Сесію оновлено один раз; віддається для збереження один раз.
        assert_eq!(relay.take_updated_session().unwrap().session_id, "s2");
        assert!(relay.take_updated_session().is_none());
        // Ще дві адреси: ресурси з кешу, токени з запасу.
        let live = Request::Live {
            stream: STREAM_MAIN,
        };
        let url = relay.url("SN1", 1, &live).unwrap();
        assert!(url.starts_with(&format!("ysproto://127.0.0.1:{vtm_port}/live?")));
        relay.url("SN1", 1, &live).unwrap();
        assert_eq!(relay.url("SN1", 2, &live), Err(RelayError::NoChannel(2)));
        let archive = Request::Playback {
            begin: "2026-12-16 10:00:00".into(),
            end: "2026-12-16T10:05:00".into(),
        };
        let url = relay.url("SN1", 1, &archive).unwrap();
        assert!(url.contains("/playback?") && url.contains("20261216T100000Z"));
        let bad = Request::Playback {
            begin: "вчора".into(),
            end: "2026-12-16T10:05:00".into(),
        };
        assert!(matches!(
            relay.url("SN1", 1, &bad),
            Err(RelayError::Api(HikConnectError::Invalid(_)))
        ));
        let log = log.lock().unwrap().clone();
        let count = |p: &str| log.iter().filter(|l| l.contains(p)).count();
        assert_eq!(count("pagelist"), 2, "{log:?}");
        assert_eq!(count("apigateway/login"), 1, "{log:?}");
        assert_eq!(
            count("token/get"),
            2,
            "три токени на чотири адреси: {log:?}"
        );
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
