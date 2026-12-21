//! HTTP-клієнт хмари Hik-Connect: вхід, оновлення сесії, список пристроїв.

use hikview_core::lang::tr;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use md5::{Digest, Md5};
use reqwest::Method;
use reqwest::blocking::{Client as Http, RequestBuilder};
use serde_json::Value;

use crate::device::{self, Device, mask_tail};
use crate::error::HikConnectError;

/// Глобальна точка входу API; після входу сервер може направити на регіональну.
pub const DEFAULT_BASE_URL: &str = "https://api.hik-connect.com";

/// Домени, на які клієнт погоджується перейти за вказівкою сервера: туди йде пароль.
pub const TRUSTED_DOMAINS: &[&str] = &["hik-connect.com", "hik-connectru.com", "hikvision.com"];

/// Домени серверів потоку і токенів (етап 11.8): інфраструктура ретранслятора спільна
/// з EZVIZ. Туди йде ідентифікатор сесії, не пароль.
pub const STREAM_TRUSTED_DOMAINS: &[&str] = &[
    "hik-connect.com",
    "hik-connectru.com",
    "hikvision.com",
    "ezvizlife.com",
    "ys7.com",
];

/// Пристроїв на сторінку списку.
pub const PAGE_LIMIT: usize = 50;
/// Найбільше сторінок списку за раз (захист від зациклення).
pub const MAX_PAGES: usize = 40;

/// Найбільший розмір відповіді: JSON, а не гігабайти.
const MAX_BODY: u64 = 8 << 20;
/// Перенаправлень на регіональний сервер за один вхід.
const MAX_REDIRECTS: usize = 2;

/// Тип клієнта, з яким працює API (`clientType`), як у мобільного застосунку.
const CLIENT_TYPE: &str = "55";
const CLIENT_VERSION: &str = "7.0.220.1028";

/// Налаштування клієнта.
#[derive(Debug, Clone)]
pub struct Config {
    /// Адреса API без кінцевого `/`.
    pub base_url: String,
    /// Ідентифікатор цієї установки (32 шістнадцяткові цифри). Сервер прив'язує до нього
    /// сесію, тож його треба зберігати між запусками ([`new_feature_code`]).
    pub feature_code: String,
    pub timeout: Duration,
    /// Домени, на які дозволено перехід за `loginArea.apiDomain` (з піддоменами).
    pub trusted_domains: Vec<String>,
    /// Дозволити `http://` у перенаправленні (лише для тестів).
    pub allow_http: bool,
}

impl Config {
    pub fn new(feature_code: impl Into<String>) -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_string(),
            feature_code: feature_code.into(),
            timeout: Duration::from_secs(15),
            trusted_domains: TRUSTED_DOMAINS.iter().map(|s| s.to_string()).collect(),
            allow_http: false,
        }
    }
}

impl Config {
    /// Регіональна адреса API, збережена після попереднього входу. Приймається лише для
    /// довірених доменів, як і перехід за `apiDomain`: туди піде пароль.
    pub fn set_saved_api(&mut self, url: &str) -> Result<(), HikConnectError> {
        self.base_url = trusted_base(self, url)?;
        Ok(())
    }
}

/// Новий ідентифікатор установки: 32 шістнадцяткові цифри.
pub fn new_feature_code() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    (0..2)
        .map(|i| {
            // RandomState має випадковий ключ на кожен виклик.
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(now);
            h.write_u32(std::process::id());
            h.write_usize(i);
            format!("{:016x}", h.finish())
        })
        .collect()
}

/// Сесія акаунта. Ідентифікатори сесії — секрети: `Debug` їх маскує.
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    /// Регіональна адреса API, з якою працює ця сесія.
    pub base_url: String,
    pub session_id: String,
    pub refresh_id: String,
    pub user_id: String,
    /// Кінець дії сесії, секунди Unix, якщо сервер його повідомив.
    pub expires_at: Option<u64>,
}

impl Session {
    /// Рядок для сховища секретів ОС (JSON) з логіном акаунта, якому належить сесія.
    pub fn to_secret(&self, account: &str) -> String {
        serde_json::json!({
            "account": account,
            "base_url": self.base_url,
            "session_id": self.session_id,
            "refresh_id": self.refresh_id,
            "user_id": self.user_id,
            "expires_at": self.expires_at,
        })
        .to_string()
    }

    /// Сесія зі сховища для акаунта `account`; `None` — запис пошкоджений, порожній або
    /// належить іншому акаунту.
    pub fn from_secret(text: &str, account: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(text).ok()?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        if !s("account").is_some_and(|a| a.trim().eq_ignore_ascii_case(account.trim())) {
            return None;
        }
        let session_id = s("session_id").filter(|x| !x.is_empty())?;
        Some(Self {
            base_url: s("base_url").filter(|x| !x.is_empty())?,
            session_id,
            refresh_id: s("refresh_id").unwrap_or_default(),
            user_id: s("user_id").unwrap_or_default(),
            expires_at: v.get("expires_at").and_then(Value::as_u64),
        })
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("base_url", &self.base_url)
            .field("session_id", &mask_tail(&self.session_id, 0))
            .field("refresh_id", &mask_tail(&self.refresh_id, 0))
            .field("user_id", &mask_tail(&self.user_id, 2))
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Клієнт Hik-Connect.
pub struct Client {
    cfg: Config,
    http: Http,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.cfg.base_url)
            .finish_non_exhaustive()
    }
}

impl Client {
    pub fn new(cfg: Config) -> Result<Self, HikConnectError> {
        if cfg.feature_code.trim().is_empty() {
            return Err(HikConnectError::Invalid("порожній featureCode".into()));
        }
        let http = Http::builder()
            .timeout(cfg.timeout)
            .connect_timeout(cfg.timeout)
            // Перенаправлення HTTP могли б віднести пароль на інший хост; регіональний
            // перехід API робить сам клієнт, з перевіркою домену.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(HikConnectError::from)?;
        Ok(Self { cfg, http })
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// Вхід в акаунт. `code` — код підтвердження, якщо сервер його вимагав
    /// ([`HikConnectError::VerificationRequired`]).
    pub fn login(
        &self,
        account: &str,
        password: &str,
        code: Option<&str>,
    ) -> Result<Session, HikConnectError> {
        let account = account.trim();
        if account.is_empty() || password.is_empty() {
            return Err(HikConnectError::Invalid(
                tr(
                    "потрібні логін і пароль акаунта",
                    "the account login and password are needed",
                )
                .into(),
            ));
        }
        let password_md5 = hex(&Md5::digest(password.as_bytes()));
        let mut form = vec![
            ("account", account.to_string()),
            ("password", password_md5),
            ("featureCode", self.cfg.feature_code.clone()),
        ];
        if let Some(code) = code.map(str::trim).filter(|c| !c.is_empty()) {
            form.push(("authCode", code.to_string()));
        }
        let body = encode_form(&form);

        let mut base = trim_base(&self.cfg.base_url);
        for _ in 0..=MAX_REDIRECTS {
            let url = format!("{base}/v3/users/login/v2");
            let root = self.send(self.request(Method::POST, &url).form_body(&body))?;
            let code = meta_code(&root);
            let domain = root
                .pointer("/loginArea/apiDomain")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|d| !d.is_empty());
            match code {
                Some(200) => {
                    if let Some(d) = domain {
                        base = self.trusted_base(d)?;
                    }
                    return session_from(&root, base);
                }
                // Акаунт обслуговує регіональний сервер: повторити вхід там. У старших
                // версіях API для цього був код 1015 разом з apiDomain.
                Some(1100) | Some(1015) if domain.is_some() => {
                    base = self.trusted_base(domain.unwrap_or_default())?;
                }
                Some(c) => return Err(login_error(c, &root)),
                None => return Err(HikConnectError::Json("немає meta.code".into())),
            }
        }
        Err(HikConnectError::Api {
            code: 1100,
            message: tr(
                "забагато перенаправлень на регіональний сервер",
                "too many redirects to a regional server",
            )
            .into(),
        })
    }

    /// Оновити сесію за `refresh_id`. Після помилки потрібен новий вхід.
    pub fn refresh(&self, session: &mut Session) -> Result<(), HikConnectError> {
        if session.refresh_id.is_empty() {
            return Err(HikConnectError::SessionExpired);
        }
        let body = encode_form(&[
            ("refreshSessionId", session.refresh_id.clone()),
            ("featureCode", self.cfg.feature_code.clone()),
        ]);
        let url = format!("{}/v3/apigateway/login", session.base_url);
        let root = match self.send(self.request(Method::PUT, &url).form_body(&body)) {
            Err(HikConnectError::Http(401)) => return Err(HikConnectError::SessionExpired),
            other => other?,
        };
        if meta_code(&root) != Some(200) {
            return Err(HikConnectError::SessionExpired);
        }
        let info = root
            .get("sessionInfo")
            .or_else(|| root.get("loginSession"))
            .and_then(Value::as_object)
            .ok_or_else(|| HikConnectError::Json("немає sessionInfo".into()))?;
        let id = device::string(info, &["sessionId"])
            .ok_or_else(|| HikConnectError::Json("немає sessionId".into()))?;
        session.session_id = id;
        if let Some(r) = device::string(info, &["refreshSessionId", "rfSessionId"]) {
            session.refresh_id = r;
        }
        session.expires_at = expires(info);
        Ok(())
    }

    /// Пристрої акаунта (усі сторінки).
    pub fn devices(&self, session: &Session) -> Result<Vec<Device>, HikConnectError> {
        let mut seen = std::collections::HashSet::new();
        Ok(self
            .device_pages(session)?
            .iter()
            .flat_map(device::parse_page)
            .filter(|d| seen.insert(d.serial.clone()))
            .collect())
    }

    /// Ресурси ретранслятора відео (етап 11.8): `resourceInfos` (пристрій, канал
    /// `localIndex`, `resourceId`, `streamBizUrl`) і словник `VTM` за `resourceId` (адреса
    /// і порт сервера). Сторінки зведено в одну відповідь.
    pub fn vtm_resources(&self, session: &Session) -> Result<Value, HikConnectError> {
        let mut resources = Vec::new();
        let mut vtm = serde_json::Map::new();
        let mut offset = 0;
        for _ in 0..MAX_PAGES {
            let url = format!(
                "{}/v3/userdevices/v1/resources/pagelist?groupId=-1&limit={PAGE_LIMIT}\
                 &offset={offset}&filter=VTM",
                session.base_url
            );
            let root = match self.send(self.authed(Method::GET, &url, session)) {
                Err(HikConnectError::Http(401)) => return Err(HikConnectError::SessionExpired),
                other => other?,
            };
            check_authed(&root)?;
            let page = root
                .get("resourceInfos")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if let Some(m) = root.get("VTM").and_then(Value::as_object) {
                vtm.extend(m.clone());
            }
            let count = page.len();
            resources.extend(page);
            let has_next = root
                .pointer("/page/hasNext")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !has_next || count == 0 {
                return Ok(serde_json::json!({ "resourceInfos": resources, "VTM": vtm }));
            }
            offset += count;
        }
        Err(HikConnectError::Api {
            code: 0,
            message: format!("більше {MAX_PAGES} сторінок ресурсів"),
        })
    }

    /// Поточний сервер VTM для каналу (`streamServerConfig`).
    pub fn stream_server_config(
        &self,
        session: &Session,
        serial: &str,
        channel: u32,
    ) -> Result<Value, HikConnectError> {
        let url = format!(
            "{}/v3/streaming/vtm/{}/{}",
            session.base_url,
            percent(serial),
            channel
        );
        let root = match self.send(self.authed(Method::GET, &url, session)) {
            Err(HikConnectError::Http(401)) => return Err(HikConnectError::SessionExpired),
            other => other?,
        };
        check_authed(&root)?;
        root.get("streamServerConfig")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or_else(|| HikConnectError::Json("немає streamServerConfig".into()))
    }

    /// Одноразові токени VTDU для запиту потоку. Спершу через сервер API, потім через
    /// сервер авторизації з налаштувань акаунта (лише довірені домени, див.
    /// [`STREAM_TRUSTED_DOMAINS`]). Повертає токени і звідки вони (для журналу).
    pub fn vtdu_tokens(
        &self,
        session: &Session,
    ) -> Result<(Vec<String>, &'static str), HikConnectError> {
        let body = encode_form(&[
            ("sessionId", session.session_id.clone()),
            ("count", "5".into()),
        ]);
        let url = format!("{}/api/user/token/get", session.base_url);
        match self.send(self.authed(Method::POST, &url, session).form_body(&body)) {
            Ok(root) => {
                if matches!(check_authed(&root), Err(HikConnectError::SessionExpired)) {
                    return Err(HikConnectError::SessionExpired);
                }
                let tokens = strings(&root, &["tokenArray", "tokens"]);
                if !tokens.is_empty() {
                    return Ok((tokens, "api"));
                }
            }
            Err(HikConnectError::Http(401)) => return Err(HikConnectError::SessionExpired),
            // Інший збій — спробувати сервер авторизації.
            Err(_) => {}
        }
        let sign = crate::vtm::session_sign(&session.session_id).ok_or_else(|| {
            HikConnectError::Json("у сесії немає підпису для токенів VTDU".into())
        })?;
        let info_url = format!("{}/v3/configurations/system/info", session.base_url);
        let info = match self.send(self.authed(Method::GET, &info_url, session)) {
            Err(HikConnectError::Http(401)) => return Err(HikConnectError::SessionExpired),
            other => other?,
        };
        check_authed(&info)?;
        let auth = info
            .pointer("/systemConfigInfo/authAddr")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("null"))
            .ok_or_else(|| HikConnectError::Json("немає authAddr".into()))?;
        let mut cfg = self.cfg.clone();
        cfg.trusted_domains = STREAM_TRUSTED_DOMAINS.iter().map(|d| (*d).into()).collect();
        let base = trusted_base(&cfg, auth)?;
        let url = format!(
            "{base}/vtdutoken2?ssid={}&sign={}",
            percent(&session.session_id),
            percent(&sign)
        );
        let root = self.send(self.request(Method::GET, &url))?;
        let code = root.get("retcode").and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        });
        let tokens = strings(&root, &["tokens"]);
        if code != Some(0) || tokens.is_empty() {
            return Err(HikConnectError::Api {
                code: code.unwrap_or(0),
                message: tr("токени VTDU не видано", "VTDU tokens were not issued").into(),
            });
        }
        Ok((tokens, "auth"))
    }

    /// Пошук записів на накопичувачі пристрою (`/v3/streaming/v2/records`), відповідь як
    /// є. Час — місцевий час пристрою `YYYY-MM-DDTHH:MM:SS`. Записи бувають у полях
    /// `records`/`files`/… або рядком base64+zlib — розбирає викликач.
    pub fn records(
        &self,
        session: &Session,
        serial: &str,
        channel: u32,
        start: &str,
        stop: &str,
        size: u32,
    ) -> Result<Value, HikConnectError> {
        let url = format!(
            "{}/v3/streaming/v2/records?deviceSerial={}&channelNo={channel}&startTime={}\
             &stopTime={}&size={size}&sortBy=0",
            session.base_url,
            percent(serial),
            percent(start),
            percent(stop)
        );
        let root = match self.send(self.authed(Method::GET, &url, session)) {
            Err(HikConnectError::Http(401)) => return Err(HikConnectError::SessionExpired),
            other => other?,
        };
        check_authed(&root)?;
        Ok(root)
    }

    /// Ключ розшифровки відео пристрою за кодом перевірки (`checkcode`).
    pub fn encrypt_key(
        &self,
        session: &Session,
        serial: &str,
        check_code: &str,
    ) -> Result<String, HikConnectError> {
        let body = encode_form(&[
            ("serial", serial.to_owned()),
            ("checkcode", check_code.to_owned()),
        ]);
        let url = format!("{}/api/device/query/encryptkey", session.base_url);
        let root = match self.send(self.authed(Method::POST, &url, session).form_body(&body)) {
            Err(HikConnectError::Http(401)) => return Err(HikConnectError::SessionExpired),
            other => other?,
        };
        check_authed(&root)?;
        root.get("encryptkey")
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| HikConnectError::Api {
                code: root
                    .get("resultCode")
                    .and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or(v.as_i64()))
                    .unwrap_or(0),
                message: tr(
                    "ключ розшифровки не видано",
                    "the decryption key was not issued",
                )
                .into(),
            })
    }

    /// Відповіді списку пристроїв як є, по сторінці (для звірки структури).
    pub fn device_pages(&self, session: &Session) -> Result<Vec<Value>, HikConnectError> {
        let mut path = "/v3/userdevices/v1/devices/pagelist";
        let mut pages = Vec::new();
        let mut offset = 0;
        let mut seen = std::collections::HashSet::new();
        while pages.len() < MAX_PAGES {
            let url = format!(
                "{}{path}?groupId=-1&limit={PAGE_LIMIT}&offset={offset}\
                 &filter=CONNECTION,STATUS,WIFI,HIDDNS",
                session.base_url
            );
            let root = match self.send(self.authed(Method::GET, &url, session)) {
                // Старша адреса того самого списку (так його запитувала версія на Go).
                Err(HikConnectError::Http(404)) if pages.is_empty() && offset == 0 => {
                    if path.contains("/resources/") {
                        return Err(HikConnectError::Http(404));
                    }
                    path = "/v3/userdevices/v1/resources/pagelist";
                    continue;
                }
                Err(HikConnectError::Http(401)) => return Err(HikConnectError::SessionExpired),
                other => other?,
            };
            check_authed(&root)?;
            let count = root
                .get("deviceInfos")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let has_next = root
                .pointer("/page/hasNext")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // Сервер, що не зважає на offset, віддає ту саму сторінку: зупинитися.
            let new = device::parse_page(&root)
                .into_iter()
                .filter(|d| seen.insert(d.serial.clone()))
                .count();
            if new == 0 && !pages.is_empty() {
                return Ok(pages);
            }
            pages.push(root);
            if !has_next || count == 0 {
                return Ok(pages);
            }
            offset += count;
        }
        Err(HikConnectError::Api {
            code: 0,
            message: format!("більше {} сторінок списку пристроїв", MAX_PAGES),
        })
    }

    fn request(&self, method: Method, url: &str) -> RequestBuilder {
        self.http
            .request(method, url)
            .header("clientType", CLIENT_TYPE)
            .header("clientVersion", CLIENT_VERSION)
            .header("featureCode", &self.cfg.feature_code)
            .header("lang", "en-US")
    }

    fn authed(&self, method: Method, url: &str, session: &Session) -> RequestBuilder {
        let mut r = self
            .request(method, url)
            .header("sessionId", &session.session_id);
        if !session.user_id.is_empty() {
            r = r.header("userId", &session.user_id);
        }
        r
    }

    /// Надіслати запит і розібрати JSON. 401 — кінець сесії; інший код HTTP без
    /// `meta.code` у тілі — [`HikConnectError::Http`].
    fn send(&self, request: RequestBuilder) -> Result<Value, HikConnectError> {
        let response = request.send().map_err(|e| self.timed(e))?;
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        if let Err(e) = response.take(MAX_BODY).read_to_end(&mut bytes) {
            // Помилки читання тіла (і таймаут теж) reqwest загортає в io::Error.
            return Err(
                match e.into_inner().map(|i| i.downcast::<reqwest::Error>()) {
                    Some(Ok(re)) => self.timed(*re),
                    Some(Err(other)) => HikConnectError::Network(other.to_string()),
                    None => HikConnectError::Network(
                        tr(
                            "обрив під час читання відповіді",
                            "connection lost while reading the response",
                        )
                        .into(),
                    ),
                },
            );
        }
        let parsed = serde_json::from_slice::<Value>(&bytes);
        if !(200..300).contains(&status) {
            if status == 401 {
                return Err(HikConnectError::Http(401));
            }
            return match parsed {
                Ok(v) if meta_code(&v).is_some() => Ok(v),
                _ => Err(HikConnectError::Http(status)),
            };
        }
        parsed.map_err(|e| HikConnectError::Json(e.to_string()))
    }

    fn timed(&self, e: reqwest::Error) -> HikConnectError {
        match HikConnectError::from(e) {
            HikConnectError::Timeout(_) => HikConnectError::Timeout(self.cfg.timeout),
            other => other,
        }
    }

    /// Базова адреса з `apiDomain`, якщо домен довірений.
    fn trusted_base(&self, domain: &str) -> Result<String, HikConnectError> {
        trusted_base(&self.cfg, domain)
    }
}

/// Базова адреса з домену, якщо він у `cfg.trusted_domains`: лише `ім'я[:порт]`.
fn trusted_base(cfg: &Config, domain: &str) -> Result<String, HikConnectError> {
    let domain = domain.trim().trim_end_matches('/');
    let (scheme, rest) = if let Some(r) = domain.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = domain.strip_prefix("http://") {
        if !cfg.allow_http {
            return Err(HikConnectError::UntrustedDomain(
                domain.chars().take(100).collect(),
            ));
        }
        ("http", r)
    } else {
        ("https", domain)
    };
    let untrusted = || HikConnectError::UntrustedDomain(domain.chars().take(100).collect());
    // Лише `ім'я[:порт]` без шляху: будь-який інший символ (`#`, `?`, `\`, `@` тощо)
    // змінив би хост, до якого насправді піде запит, після перевірки.
    let (host, port) = match rest.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    let host_ok = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    let port_ok = port.is_none_or(|p| {
        !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok()
    });
    if !host_ok || !port_ok {
        return Err(untrusted());
    }
    let host = host.to_ascii_lowercase();
    let trusted = cfg.trusted_domains.iter().any(|t| {
        let t = t.to_ascii_lowercase();
        host == t || host.ends_with(&format!(".{t}"))
    });
    if !trusted {
        return Err(untrusted());
    }
    Ok(format!("{scheme}://{rest}"))
}

/// Тіло форми для запиту.
trait FormBody {
    fn form_body(self, body: &str) -> Self;
}

impl FormBody for RequestBuilder {
    fn form_body(self, body: &str) -> Self {
        self.header("Content-Type", "application/x-www-form-urlencoded")
            .body(body.to_string())
    }
}

fn trim_base(s: &str) -> String {
    s.trim().trim_end_matches('/').to_string()
}

/// `meta.code`; число може прийти й рядком.
fn meta_code(root: &Value) -> Option<i64> {
    let meta = root.get("meta")?.as_object()?;
    device::number(meta, &["code"])
}

fn meta_message(root: &Value) -> String {
    root.pointer("/meta/message")
        .and_then(Value::as_str)
        .map(|s| s.chars().take(200).collect())
        .unwrap_or_default()
}

fn login_error(code: i64, root: &Value) -> HikConnectError {
    match code {
        1013 | 1014 | 1226 => HikConnectError::WrongCredentials,
        1011 | 1015 | 1101 => HikConnectError::CaptchaRequired,
        1012 | 60020 | 60064 => HikConnectError::VerificationRequired,
        6002 => HikConnectError::TerminalBinding,
        _ => HikConnectError::Api {
            code,
            message: meta_message(root),
        },
    }
}

/// Помилка сесії у відповіді на запит з `sessionId`.
fn check_authed(root: &Value) -> Result<(), HikConnectError> {
    match meta_code(root) {
        Some(200) | Some(0) | None => Ok(()),
        Some(401) | Some(10002) => Err(HikConnectError::SessionExpired),
        Some(code) => Err(HikConnectError::Api {
            code,
            message: meta_message(root),
        }),
    }
}

fn session_from(root: &Value, base_url: String) -> Result<Session, HikConnectError> {
    let s = root
        .get("loginSession")
        .and_then(Value::as_object)
        .ok_or_else(|| HikConnectError::Json("немає loginSession".into()))?;
    let session_id = device::string(s, &["sessionId"])
        .ok_or_else(|| HikConnectError::Json("немає sessionId".into()))?;
    let user_id = root
        .get("loginUser")
        .and_then(Value::as_object)
        .and_then(|u| device::string(u, &["userId"]))
        .unwrap_or_default();
    Ok(Session {
        base_url,
        session_id,
        refresh_id: device::string(s, &["rfSessionId", "refreshSessionId"]).unwrap_or_default(),
        user_id,
        expires_at: expires(s),
    })
}

/// `expireTime` у секундах або мілісекундах Unix.
fn expires(s: &serde_json::Map<String, Value>) -> Option<u64> {
    let t = u64::try_from(device::number(s, &["expireTime"])?).ok()?;
    match t {
        0 => None,
        t if t > 1_000_000_000_000 => Some(t / 1000),
        t => Some(t),
    }
}

/// Рядки з першого знайденого масиву `keys`.
fn strings(root: &Value, keys: &[&str]) -> Vec<String> {
    keys.iter()
        .find_map(|k| root.get(*k).and_then(Value::as_array))
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `application/x-www-form-urlencoded`.
fn encode_form(fields: &[(&str, String)]) -> String {
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", percent(k), percent(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn percent(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn client() -> Client {
        Client::new(Config::new("0123456789abcdef0123456789abcdef")).unwrap()
    }

    #[test]
    fn feature_code_is_32_hex_and_differs() {
        let a = new_feature_code();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(a, new_feature_code());
    }

    #[test]
    fn form_encoding() {
        assert_eq!(
            encode_form(&[("account", "a+b@x.ua".into()), ("n", "a b".into())]),
            "account=a%2Bb%40x.ua&n=a+b"
        );
    }

    #[test]
    fn trusted_domains_only() {
        let c = client();
        assert_eq!(
            c.trusted_base("apiieu.hik-connect.com").unwrap(),
            "https://apiieu.hik-connect.com"
        );
        assert_eq!(
            c.trusted_base("https://api.hik-connect.com:443/").unwrap(),
            "https://api.hik-connect.com:443"
        );
        for bad in [
            "evil.example.com",
            "hik-connect.com.evil.net",
            "evilhik-connect.com",
            "http://api.hik-connect.com",
            "user@api.hik-connect.com",
            "evil.example#.hik-connect.com",
            "evil.example?.hik-connect.com",
            "evil.example\\.hik-connect.com",
            "evil.example/.hik-connect.com",
            "api.hik-connect.com:443x",
            "api.hik-connect.com:",
            "api.hik-connect.com:99999",
            "",
        ] {
            assert!(
                matches!(
                    c.trusted_base(bad),
                    Err(HikConnectError::UntrustedDomain(_))
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn saved_api_must_be_trusted() {
        let mut cfg = Config::new("0123456789abcdef0123456789abcdef");
        cfg.set_saved_api("https://apiieu.hik-connect.com").unwrap();
        assert_eq!(cfg.base_url, "https://apiieu.hik-connect.com");
        assert!(cfg.set_saved_api("https://evil.example").is_err());
        assert_eq!(cfg.base_url, "https://apiieu.hik-connect.com");
    }

    #[test]
    fn login_codes() {
        let r = json!({});
        assert_eq!(login_error(1013, &r), HikConnectError::WrongCredentials);
        assert_eq!(login_error(1015, &r), HikConnectError::CaptchaRequired);
        assert_eq!(
            login_error(60020, &r),
            HikConnectError::VerificationRequired
        );
        assert_eq!(login_error(6002, &r), HikConnectError::TerminalBinding);
        assert_eq!(
            login_error(9, &json!({"meta": {"code": 9, "message": "m"}})),
            HikConnectError::Api {
                code: 9,
                message: "m".into()
            }
        );
    }

    #[test]
    fn session_debug_hides_ids() {
        let s = Session {
            base_url: "https://x".into(),
            session_id: "secret-session".into(),
            refresh_id: "secret-refresh".into(),
            user_id: "user-1234".into(),
            expires_at: None,
        };
        let text = format!("{s:?}");
        assert!(!text.contains("secret"));
        assert!(!text.contains("user-12"));
    }

    #[test]
    fn session_secret_round_trip() {
        let s = Session {
            base_url: "https://apiieu.hik-connect.com".into(),
            session_id: "a".into(),
            refresh_id: "b".into(),
            user_id: "c".into(),
            expires_at: Some(5),
        };
        let text = s.to_secret("User@example.com");
        assert_eq!(Session::from_secret(&text, "user@example.com"), Some(s));
        assert_eq!(Session::from_secret(&text, "other@example.com"), None);
        assert_eq!(Session::from_secret("{}", "user@example.com"), None);
        assert_eq!(Session::from_secret("x", "user@example.com"), None);
    }

    #[test]
    fn expire_time_units() {
        let m = |v: Value| v.as_object().unwrap().clone();
        assert_eq!(
            expires(&m(json!({"expireTime": 1_700_000_000}))),
            Some(1_700_000_000)
        );
        assert_eq!(
            expires(&m(json!({"expireTime": 1_700_000_000_123u64}))),
            Some(1_700_000_000)
        );
        assert_eq!(expires(&m(json!({}))), None);
    }
}
