//! Синхронний клієнт ISAPI: автентифікація, запити, канали.

use hikview_core::lang::tr;
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::Method;
use reqwest::blocking::{Client as Http, Response};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};

use crate::auth::{self, Scheme};
use crate::xml::{self, DeviceInfo, ResponseStatus};
use crate::{Channel, ChannelKind, IsapiError};

/// Найбільше тіло відповіді XML, яке читаємо в пам'ять.
const MAX_XML: u64 = 8 * 1024 * 1024;

/// Налаштування підключення до реєстратора.
#[derive(Clone)]
pub struct Config {
    pub host: String,
    /// Порт HTTP(S); без нього — 80 або 443.
    pub port: Option<u16>,
    pub https: bool,
    /// Приймати сертифікат, підписаний самим реєстратором. Вимикає перевірку сертифіката.
    pub accept_invalid_certs: bool,
    pub user: String,
    pub password: String,
    /// Таймаут одного запиту (підключення і відповідь).
    pub timeout: Duration,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Без пароля.
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("https", &self.https)
            .field("accept_invalid_certs", &self.accept_invalid_certs)
            .field("user", &self.user)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Config {
    pub fn new(
        host: impl Into<String>,
        user: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            host: host.into(),
            port: None,
            https: false,
            accept_invalid_certs: false,
            user: user.into(),
            password: password.into(),
            timeout: Duration::from_secs(5),
        }
    }
}

/// Стан автентифікації між запитами: вибрана схема і лічильник nonce.
#[derive(Default)]
struct Auth {
    scheme: Option<Scheme>,
    nc: u32,
}

/// Клієнт одного реєстратора. Запити блокуючі: викликати з фонового потоку.
pub struct Client {
    cfg: Config,
    http: Http,
    base: String,
    auth: Mutex<Auth>,
    /// Реєстратор не приймає `metadataList` у пошуку: наступні пошуки — без нього.
    pub(crate) search_without_metadata: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Без пароля.
        f.debug_struct("Client")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl Client {
    pub fn new(cfg: Config) -> Result<Self, IsapiError> {
        let http = Http::builder()
            .timeout(cfg.timeout)
            .connect_timeout(cfg.timeout)
            // Мертве з'єднання (вимкнений кабель) у довгому потоці подій чи завантаженні:
            // без відповіді на keepalive — помилка читання за ≈30 с.
            .tcp_keepalive(Duration::from_secs(15))
            .tcp_keepalive_interval(Duration::from_secs(5))
            .tcp_keepalive_retries(3)
            // Перенаправлення могли б відправити автентифікацію на інший хост.
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .tls_danger_accept_invalid_certs(cfg.https && cfg.accept_invalid_certs)
            .build()
            .map_err(IsapiError::from)?;
        let scheme = if cfg.https { "https" } else { "http" };
        let host = if cfg.host.contains(':') && !cfg.host.starts_with('[') {
            format!("[{}]", cfg.host)
        } else {
            cfg.host.clone()
        };
        let base = match cfg.port {
            Some(p) => format!("{scheme}://{host}:{p}"),
            None => format!("{scheme}://{host}"),
        };
        Ok(Self {
            cfg,
            http,
            base,
            auth: Mutex::new(Auth::default()),
            search_without_metadata: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Таймаут одного запиту з [`Config`].
    pub fn timeout(&self) -> Duration {
        self.cfg.timeout
    }

    /// Адреса реєстратора без шляху, наприклад `http://IP`.
    pub fn base_url(&self) -> &str {
        &self.base
    }

    /// Схема автентифікації, яку вибрав клієнт після першого запиту.
    pub fn auth_scheme(&self) -> Option<String> {
        self.auth.lock().ok()?.scheme.as_ref().map(Scheme::name)
    }

    fn authorization(&self, method: &Method, uri: &str) -> Option<String> {
        let mut auth = self.auth.lock().ok()?;
        let scheme = auth.scheme.clone()?;
        Some(match scheme {
            Scheme::Basic => auth::basic_header(&self.cfg.user, &self.cfg.password),
            Scheme::Digest(c) => {
                auth.nc += 1;
                auth::digest_header(
                    &c,
                    method.as_str(),
                    uri,
                    &self.cfg.user,
                    &self.cfg.password,
                    auth.nc,
                    &auth::cnonce(),
                )
            }
        })
    }

    fn set_scheme(&self, scheme: Option<Scheme>) {
        if let Ok(mut auth) = self.auth.lock() {
            auth.scheme = scheme;
            auth.nc = 0;
        }
    }

    /// Відмова в автентифікації: забути схему, щоб наступний виклик почав без неї
    /// і зробив не більше однієї невдалої спроби входу.
    fn reject(&self, e: IsapiError) -> IsapiError {
        self.set_scheme(None);
        e
    }

    /// Виконати запит з автентифікацією; помилковий код HTTP стає [`IsapiError`].
    ///
    /// Невірний пароль дає одну невдалу спробу входу на виклик: реєстратори Hikvision
    /// блокують користувача після кількох невдалих спроб поспіль.
    pub fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<(&str, &[u8])>,
    ) -> Result<Response, IsapiError> {
        self.send_inner(method, path, body, None)
    }

    /// Як [`Client::send`], але із загальним таймаутом запиту `timeout` (підключення,
    /// відповідь і читання тіла) замість таймауту з [`Config`]: для завантажень.
    pub fn send_with_timeout(
        &self,
        method: Method,
        path: &str,
        body: Option<(&str, &[u8])>,
        timeout: Duration,
    ) -> Result<Response, IsapiError> {
        self.send_inner(method, path, body, Some(timeout))
    }

    fn send_inner(
        &self,
        method: Method,
        path: &str,
        body: Option<(&str, &[u8])>,
        timeout: Option<Duration>,
    ) -> Result<Response, IsapiError> {
        let url = format!("{}{path}", self.base);
        // Чи схему щойно отримано у відповідь на запит із цього виклику.
        let mut fresh = false;
        for _ in 0..3 {
            let mut request = self.http.request(method.clone(), &url);
            if let Some(t) = timeout {
                request = request.timeout(t);
            }
            if let Some(h) = self.authorization(&method, path) {
                request = request.header(AUTHORIZATION, h);
            }
            if let Some((content_type, bytes)) = body {
                request = request
                    .header(CONTENT_TYPE, content_type)
                    .body(bytes.to_vec());
            }
            let response = request
                .send()
                .map_err(|e| timed(e, timeout.unwrap_or(self.cfg.timeout)))?;
            if response.status().as_u16() != 401 {
                return self.check(path, response);
            }
            let headers: Vec<String> = response
                .headers()
                .get_all(WWW_AUTHENTICATE)
                .iter()
                .filter_map(|v| v.to_str().ok().map(str::to_string))
                .collect();
            let Some(scheme) = auth::choose(headers.iter().map(String::as_str)) else {
                return Err(self.reject(IsapiError::UnsupportedAuth(headers.join("; "))));
            };
            if scheme == Scheme::Basic && !self.cfg.https {
                return Err(self.reject(IsapiError::InsecureBasic));
            }
            let stale = matches!(&scheme, Scheme::Digest(c) if c.stale);
            // Новий виклик відхилив наш пароль: удруге не пробуємо.
            if fresh && !stale {
                return Err(self.reject(IsapiError::Unauthorized));
            }
            self.set_scheme(Some(scheme));
            fresh = true;
        }
        Err(self.reject(IsapiError::Unauthorized))
    }

    /// Успішний код — відповідь як є; інакше помилка з описом від реєстратора.
    fn check(&self, path: &str, response: Response) -> Result<Response, IsapiError> {
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(response);
        }
        let body = read_text(response).unwrap_or_default();
        let rs = ResponseStatus::from_body(&body);
        let message = rs.as_ref().map(ResponseStatus::message).unwrap_or_default();
        let not_supported = rs.as_ref().is_some_and(ResponseStatus::not_supported);
        let path = path.split('?').next().unwrap_or(path).to_string();
        Err(match status {
            301 | 302 | 303 | 307 | 308 => IsapiError::Http {
                status,
                message: tr(
                    "перенаправлення (можливо, реєстратор приймає лише HTTPS: --https)",
                    "redirect (the recorder may accept only HTTPS: --https)",
                )
                .into(),
            },
            404 => IsapiError::NotSupported(path),
            403 | 400 if not_supported => IsapiError::NotSupported(path),
            403 => IsapiError::Forbidden(message),
            _ => IsapiError::Http { status, message },
        })
    }

    /// Запит із відповіддю XML.
    pub fn xml_request<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&str>,
    ) -> Result<T, IsapiError> {
        self.xml_request_timeout(method, path, body, None)
    }

    /// Як [`Client::xml_request`], з іншим таймаутом запиту.
    pub(crate) fn xml_request_timeout<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<T, IsapiError> {
        let body = body.map(|b| ("application/xml", b.as_bytes()));
        let response = self.send_inner(method, path, body, timeout)?;
        let text =
            read_text(response).map_err(|e| timed(e, timeout.unwrap_or(self.cfg.timeout)))?;
        // Частина прошивок повідомляє помилку кодом 200 з `ResponseStatus`: без цієї
        // перевірки вона розібралася б як порожня відповідь.
        if let Some(rs) = ResponseStatus::from_root(&text) {
            return Err(if rs.not_supported() {
                IsapiError::NotSupported(path.split('?').next().unwrap_or(path).to_string())
            } else {
                IsapiError::Http {
                    status: 200,
                    message: rs.message(),
                }
            });
        }
        xml::parse(&text)
    }

    /// `GET` з відповіддю-текстом (XML як є); `ResponseStatus` з помилкою — помилка.
    pub(crate) fn text(&self, path: &str) -> Result<String, IsapiError> {
        let response = self.send(Method::GET, path, None)?;
        let text = read_text(response).map_err(|e| timed(e, self.cfg.timeout))?;
        if let Some(rs) = ResponseStatus::from_root(&text)
            && !rs.ok()
        {
            return Err(if rs.not_supported() {
                IsapiError::NotSupported(path.split('?').next().unwrap_or(path).to_string())
            } else {
                IsapiError::Http {
                    status: 200,
                    message: rs.message(),
                }
            });
        }
        Ok(text)
    }

    fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, IsapiError> {
        self.xml_request(Method::GET, path, None)
    }

    /// `GET /ISAPI/System/deviceInfo`: модель, прошивка, серійний номер.
    pub fn device_info(&self) -> Result<DeviceInfo, IsapiError> {
        self.get("/ISAPI/System/deviceInfo")
    }

    /// Канали реєстратора: аналогові входи DVR і IP-канали, а якщо обидва списки
    /// недоступні — канали з `Streaming/channels`. Відсортовано за номером.
    ///
    /// Помилка автентифікації чи мережі повертається одразу; «не підтримується» і
    /// заборонений доступ до окремого списку — перехід до наступного.
    pub fn channels(&self) -> Result<Channels, IsapiError> {
        let mut found: BTreeMap<u32, Channel> = BTreeMap::new();
        let mut sources = Vec::new();

        match self.get::<xml::VideoInputChannelList>("/ISAPI/System/Video/inputs/channels") {
            Ok(list) => {
                sources.push("System/Video/inputs/channels");
                for c in list.channels {
                    let Some(id) = number(&c.id) else { continue };
                    let enabled = xml::flag(c.video_input_enabled.as_deref())
                        .or(xml::flag(c.enabled.as_deref()))
                        .unwrap_or(true);
                    let online = c
                        .res_desc
                        .as_deref()
                        .map(|r| !r.trim().eq_ignore_ascii_case("NO VIDEO"));
                    found.insert(
                        id,
                        Channel {
                            id,
                            name: xml::text(c.name.as_deref()),
                            kind: ChannelKind::Analog,
                            enabled,
                            online,
                        },
                    );
                }
            }
            Err(e) if skippable(&e) => {}
            Err(e) => return Err(e),
        }

        match self.get::<xml::InputProxyChannelList>("/ISAPI/ContentMgmt/InputProxy/channels") {
            Ok(list) => {
                sources.push("ContentMgmt/InputProxy/channels");
                for c in list.channels {
                    let Some(id) = number(&c.id) else { continue };
                    found.insert(
                        id,
                        Channel {
                            id,
                            name: xml::text(c.name.as_deref()),
                            kind: ChannelKind::Ip,
                            enabled: xml::flag(c.enable.as_deref()).unwrap_or(true),
                            online: None,
                        },
                    );
                }
                // Стан IP-каналів — окремим запитом; без нього стан невідомий.
                if let Ok(status) = self.get::<xml::InputProxyChannelStatusList>(
                    "/ISAPI/ContentMgmt/InputProxy/channels/status",
                ) {
                    for s in status.channels {
                        if let Some(c) = number(&s.id).and_then(|id| found.get_mut(&id))
                            && c.kind == ChannelKind::Ip
                        {
                            c.online = xml::flag(s.online.as_deref());
                        }
                    }
                }
            }
            Err(e) if skippable(&e) => {}
            Err(e) => return Err(e),
        }

        if found.is_empty() {
            let list = self.get::<xml::StreamingChannelList>("/ISAPI/Streaming/channels")?;
            sources.push("Streaming/channels");
            for c in list.channels {
                // Номер потоку: канал × 100 + тип (1 — основний, 2 — субпотік).
                let Some(stream) = number(&c.id) else {
                    continue;
                };
                let (id, kind) = (stream / 100, stream % 100);
                if id == 0 || !(1..=2).contains(&kind) {
                    continue;
                }
                found.entry(id).or_insert(Channel {
                    id,
                    name: xml::text(c.channel_name.as_deref()),
                    kind: ChannelKind::Unknown,
                    enabled: xml::flag(c.enabled.as_deref()).unwrap_or(true),
                    online: None,
                });
            }
        }
        Ok(Channels {
            channels: found.into_values().collect(),
            sources,
        })
    }
}

/// Результат [`Client::channels`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Channels {
    pub channels: Vec<Channel>,
    /// Ендпоінти, які відповіли (для журналу і `docs/hikvision-notes.md`).
    pub sources: Vec<&'static str>,
}

/// Помилки, після яких варто спробувати інший ендпоінт.
fn skippable(e: &IsapiError) -> bool {
    matches!(
        e,
        IsapiError::NotSupported(_)
            | IsapiError::Forbidden(_)
            | IsapiError::Http { .. }
            | IsapiError::Xml(_)
    )
}

/// Помилка reqwest; таймаут — з тривалістю, яку задав викликач.
pub(crate) fn timed(e: reqwest::Error, timeout: Duration) -> IsapiError {
    match IsapiError::from(e) {
        IsapiError::Timeout(_) => IsapiError::Timeout(timeout),
        other => other,
    }
}

fn number(s: &str) -> Option<u32> {
    s.trim().parse().ok().filter(|&n| n > 0)
}

pub(crate) fn read_text(response: Response) -> Result<String, reqwest::Error> {
    // Обмеження розміру: реєстратор не має віддати гігабайти замість XML.
    let mut bytes = Vec::new();
    match response.take(MAX_XML).read_to_end(&mut bytes) {
        Ok(_) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) => match e
            .into_inner()
            .map(|inner| inner.downcast::<reqwest::Error>())
        {
            Some(Ok(re)) => Err(*re),
            // Інші помилки читання тіла reqwest віддає як свої; сюди не потрапляємо,
            // але повертаємо те, що встигли прочитати.
            _ => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        },
    }
}
