//! Файл пристроїв (реєстраторів): формат, шлях, читання, перевірка і запис.
//!
//! Файл — TOML у каталозі налаштувань ОС ([`config_dir`]). Паролів у ньому немає: вони
//! зберігаються в сховищі секретів ОС за ідентифікатором пристрою (Фаза 8.2).
//! Запис іде через тимчасовий файл і перейменування, тож збій посеред запису не псує
//! наявний список.

use std::collections::HashSet;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::lang::tr;
use crate::trf;

/// Поточна версія формату файлу.
/// Версії: 1 — Фаза 8; 2 — розділ `[hikconnect]` і запасна адреса `remote_*` (Фаза 11).
/// Файл версії 1 читається без змін; старіша збірка на файлі версії 2 просить оновитись.
pub const FORMAT_VERSION: u32 = 2;

/// Ім'я файлу пристроїв у каталозі налаштувань.
pub const FILE_NAME: &str = "devices.toml";

/// Порт RTSP за замовчуванням.
pub const DEFAULT_RTSP_PORT: u16 = 554;

/// Найбільша довжина назви пристрою чи каналу, символів.
pub const MAX_NAME: usize = 64;

/// Звідки пристрій потрапив у список.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Додано вручну.
    #[default]
    Local,
    /// Отримано з акаунта Hik-Connect (Фаза 11).
    Hikconnect,
}

/// Користувацькі налаштування каналу: порядок у сітці задає порядок у списку.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelPref {
    /// Номер каналу реєстратора (1…).
    pub number: u32,
    /// Власна назва замість назви з реєстратора.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Не показувати канал у сітці.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}

/// Пристрій (реєстратор або камера) у списку.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    /// Сталий ідентифікатор; за ним зберігається пароль у сховищі секретів.
    pub id: String,
    /// Назва для людини.
    pub name: String,
    /// IP-адреса або ім'я хоста, без схеми і шляху.
    pub host: String,
    /// Порт HTTP(S) для ISAPI; без значення — 80, з HTTPS — 443.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_port: Option<u16>,
    /// Порт RTSP.
    #[serde(default = "default_rtsp_port")]
    pub rtsp_port: u16,
    /// Логін.
    pub user: String,
    /// ISAPI через HTTPS.
    #[serde(default, skip_serializing_if = "is_false")]
    pub https: bool,
    /// З HTTPS: приймати сертифікат, підписаний самим реєстратором.
    #[serde(default, skip_serializing_if = "is_false")]
    pub insecure_tls: bool,
    /// Звідки пристрій.
    #[serde(default)]
    pub source: Source,
    /// Серійний номер (обов'язковий для пристроїв з Hik-Connect).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// Запасна адреса (зовнішня, з Hik-Connect): пробується, якщо `host` недоступний.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_host: Option<String>,
    /// Порт ISAPI запасної адреси; без значення — як для `host`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_http_port: Option<u16>,
    /// Порт RTSP запасної адреси; без значення — як для `host`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_rtsp_port: Option<u16>,
    /// Порядок, назви і приховані канали; порожньо — усі канали з реєстратора як є.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<ChannelPref>,
    /// Пристрій з Hik-Connect: відкривати лише через ретранслятор, не пробуючи адресу
    /// (реєстратор за NAT; Фаза 11.9.4).
    #[serde(default, skip_serializing_if = "is_false")]
    pub relay_only: bool,
}

impl Device {
    /// Новий пристрій, доданий вручну, з портами за замовчуванням.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        host: impl Into<String>,
        user: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            host: host.into(),
            http_port: None,
            rtsp_port: DEFAULT_RTSP_PORT,
            user: user.into(),
            https: false,
            insecure_tls: false,
            source: Source::Local,
            serial: None,
            remote_host: None,
            remote_http_port: None,
            remote_rtsp_port: None,
            channels: Vec::new(),
            relay_only: false,
        }
    }

    /// Чи відкривати пристрій лише через ретранслятор Hik-Connect: так задано або адреси
    /// немає зовсім.
    pub fn relay_first(&self) -> bool {
        self.source == Source::Hikconnect
            && (self.relay_only || (self.host.is_empty() && self.remote_host.is_none()))
    }

    /// Ця сама адреса, але запасна: `host` і порти замінено на `remote_*`. `None`, якщо
    /// запасної адреси немає.
    pub fn remote(&self) -> Option<Device> {
        let host = self.remote_host.clone()?;
        let mut d = self.clone();
        d.host = host;
        if self.remote_http_port.is_some() {
            d.http_port = self.remote_http_port;
        }
        if let Some(p) = self.remote_rtsp_port {
            d.rtsp_port = p;
        }
        d.remote_host = None;
        d.remote_http_port = None;
        d.remote_rtsp_port = None;
        Some(d)
    }

    /// Прибрати пробіли на краях назви, адреси, логіна, серійного номера і назв каналів.
    pub fn normalize(&mut self) {
        let trim = |s: &mut String| *s = s.trim().to_owned();
        trim(&mut self.name);
        trim(&mut self.host);
        trim(&mut self.user);
        if let Some(s) = &mut self.serial {
            trim(s);
        }
        if let Some(h) = &mut self.remote_host {
            trim(h);
        }
        if self.remote_host.as_deref() == Some("") {
            self.remote_host = None;
        }
        for c in &mut self.channels {
            if let Some(n) = &mut c.name {
                trim(n);
            }
        }
    }

    /// Порт ISAPI з урахуванням значення за замовчуванням.
    pub fn isapi_port(&self) -> u16 {
        self.http_port.unwrap_or(if self.https { 443 } else { 80 })
    }

    /// Перевірка полів; повертає всі знайдені помилки.
    pub fn check(&self) -> Vec<FieldError> {
        let mut out = Vec::new();
        let mut bad = |field: Field, message: &str| {
            out.push(FieldError {
                field,
                message: message.to_owned(),
            })
        };
        if !valid_id(&self.id) {
            bad(
                Field::Id,
                tr(
                    "ідентифікатор: лише латинські літери, цифри, «-» і «_», до 64 символів",
                    "identifier: only Latin letters, digits, “-” and “_”, up to 64 characters",
                ),
            );
        }
        let name = self.name.as_str();
        if name.trim().is_empty() {
            bad(
                Field::Name,
                tr("назва не може бути порожньою", "the name cannot be empty"),
            );
        } else if name.chars().count() > MAX_NAME {
            bad(
                Field::Name,
                tr(
                    "назва довша за 64 символи",
                    "the name is longer than 64 characters",
                ),
            );
        } else if name.chars().any(char::is_control) {
            bad(
                Field::Name,
                tr(
                    "назва містить службові символи",
                    "the name contains control characters",
                ),
            );
        } else if name != name.trim() {
            bad(
                Field::Name,
                tr(
                    "назва з пробілами на початку чи в кінці",
                    "the name has spaces at the start or end",
                ),
            );
        }
        // Пристрій з Hik-Connect може бути без адреси: відео тоді йде через ретранслятор.
        let no_host_ok = self.source == Source::Hikconnect && self.host.is_empty();
        match check_host(&self.host) {
            Ok(()) => {}
            Err(_) if no_host_ok => {}
            Err(m) => bad(Field::Host, m),
        }
        if let Some(h) = &self.remote_host
            && let Err(m) = check_host(h)
        {
            bad(
                Field::RemoteHost,
                &trf!("запасна адреса: {m}", "fallback address: {m}"),
            );
        }
        if self.remote_http_port == Some(0) || self.remote_rtsp_port == Some(0) {
            bad(
                Field::RemoteHost,
                tr(
                    "порт запасної адреси має бути від 1 до 65535",
                    "the fallback address port must be from 1 to 65535",
                ),
            );
        }
        if self.http_port == Some(0) {
            bad(
                Field::HttpPort,
                tr(
                    "порт HTTP має бути від 1 до 65535",
                    "the HTTP port must be from 1 to 65535",
                ),
            );
        }
        if self.rtsp_port == 0 {
            bad(
                Field::RtspPort,
                tr(
                    "порт RTSP має бути від 1 до 65535",
                    "the RTSP port must be from 1 to 65535",
                ),
            );
        }
        if self.user.is_empty() {
            bad(
                Field::User,
                tr("логін не може бути порожнім", "the login cannot be empty"),
            );
        } else if self.user.chars().any(|c| c.is_control() || c == ':') {
            bad(
                Field::User,
                tr(
                    "логін не може містити «:» і службові символи",
                    "the login cannot contain “:” or control characters",
                ),
            );
        } else if self.user != self.user.trim() {
            bad(
                Field::User,
                tr(
                    "логін з пробілами на початку чи в кінці",
                    "the login has spaces at the start or end",
                ),
            );
        }
        if self.insecure_tls && !self.https {
            bad(
                Field::Https,
                tr(
                    "«не перевіряти сертифікат» має сенс лише з HTTPS",
                    "“do not verify the certificate” only makes sense with HTTPS",
                ),
            );
        }
        if self.source == Source::Hikconnect
            && self.serial.as_deref().is_none_or(|s| s.trim().is_empty())
        {
            bad(
                Field::Serial,
                tr(
                    "для пристрою з Hik-Connect потрібен серійний номер",
                    "a Hik-Connect device needs a serial number",
                ),
            );
        }
        let mut numbers = HashSet::new();
        for c in &self.channels {
            if c.number == 0 {
                bad(
                    Field::Channels,
                    tr(
                        "номер каналу має бути від 1",
                        "the channel number must be 1 or more",
                    ),
                );
            } else if !numbers.insert(c.number) {
                bad(
                    Field::Channels,
                    tr(
                        "канал повторюється в списку",
                        "the channel is repeated in the list",
                    ),
                );
            }
            if let Some(n) = &c.name
                && (n.trim().is_empty()
                    || n.chars().count() > MAX_NAME
                    || n.chars().any(char::is_control))
            {
                bad(
                    Field::Channels,
                    tr(
                        "назва каналу порожня, довша за 64 символи або зі службовими символами",
                        "the channel name is empty, longer than 64 characters or has control characters",
                    ),
                );
            }
        }
        out
    }
}

fn format_version() -> u32 {
    FORMAT_VERSION
}

fn default_rtsp_port() -> u16 {
    DEFAULT_RTSP_PORT
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// Межа номерів ідентифікаторів `dN`, що враховуються лічильником (захист від переповнення
/// для вручну вписаних великих номерів).
const ID_LIMIT: u64 = 1 << 48;

fn is_false(v: &bool) -> bool {
    !*v
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Адреса: ім'я хоста, IPv4 або IPv6 (у квадратних дужках чи без), без схеми, порту і шляху.
pub fn check_host(host: &str) -> Result<(), &'static str> {
    if host.is_empty() {
        return Err(tr(
            "адреса не може бути порожньою",
            "the address cannot be empty",
        ));
    }
    if host.contains("://") {
        return Err(tr(
            "адреса без http:// чи rtsp://, лише IP або ім'я",
            "enter only an IP or host name, without http:// or rtsp://",
        ));
    }
    if host.len() > 253 {
        return Err(tr("адреса задовга", "the address is too long"));
    }
    let inner = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
    if let Some(v6) = inner {
        return if v6.parse::<std::net::Ipv6Addr>().is_ok() {
            Ok(())
        } else {
            Err(tr("неправильна адреса IPv6", "invalid IPv6 address"))
        };
    }
    if host.contains('%') {
        return Err(tr(
            "адреса IPv6 із зоною (%) не підтримується",
            "an IPv6 address with a zone (%) is not supported",
        ));
    }
    if host.contains(':') {
        return if host.parse::<std::net::Ipv6Addr>().is_ok() {
            Ok(())
        } else {
            Err(tr(
                "порт задається окремим полем, не через «:»",
                "the port goes in its own field, not after “:”",
            ))
        };
    }
    // Лише цифри і крапки — це IPv4, і вона має бути правильною.
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return if host.parse::<std::net::Ipv4Addr>().is_ok() {
            Ok(())
        } else {
            Err(tr(
                "неправильна адреса IPv4: чотири числа від 0 до 255 через крапку",
                "invalid IPv4 address: four numbers from 0 to 255 separated by dots",
            ))
        };
    }
    let ok = host.split('.').all(|l| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    if ok {
        Ok(())
    } else {
        Err(tr(
            "адреса може містити лише латинські літери, цифри, крапки і дефіси",
            "the address can contain only Latin letters, digits, dots and hyphens",
        ))
    }
}

/// Поле пристрою, до якого належить помилка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Id,
    Name,
    Host,
    HttpPort,
    RtspPort,
    User,
    Https,
    Serial,
    Channels,
    RemoteHost,
    /// Розділ `[hikconnect]` файлу.
    Account,
}

/// Помилка в полі пристрою.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: Field,
    pub message: String,
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Вміст файлу пристроїв.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceList {
    /// Версія формату (у файлі без неї — поточна).
    #[serde(default = "format_version")]
    pub version: u32,
    /// Найбільший виданий номер ідентифікатора `dN`: номери видалених пристроїв не
    /// повторюються, бо за ідентифікатором зберігається пароль.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub last_id: u64,
    /// Акаунт Hik-Connect, з якого додано пристрої (Фаза 11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hikconnect: Option<HikConnectAccount>,
    /// Пристрої в порядку показу.
    #[serde(default, rename = "device")]
    pub devices: Vec<Device>,
}

/// Акаунт Hik-Connect без секретів: пароль і сесія — у сховищі секретів ОС.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HikConnectAccount {
    /// Логін акаунта (e-mail або телефон).
    pub account: String,
    /// Регіональна адреса API, на яку направив сервер при вході.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    /// Ідентифікатор цієї установки (32 шістнадцяткові цифри): сервер прив'язує до нього
    /// вхід, тож він не змінюється між запусками.
    pub feature_code: String,
}

impl HikConnectAccount {
    /// Помилки полів (порожньо — усе гаразд).
    pub fn check(&self) -> Vec<String> {
        let mut out = Vec::new();
        let account = self.account.as_str();
        if account.trim().is_empty() {
            out.push(
                tr(
                    "логін акаунта Hik-Connect порожній",
                    "the Hik-Connect account login is empty",
                )
                .to_owned(),
            );
        } else if account.chars().count() > 128 || account.chars().any(char::is_control) {
            out.push(
                tr(
                    "логін акаунта Hik-Connect задовгий або містить службові символи",
                    "the Hik-Connect account login is too long or has control characters",
                )
                .to_owned(),
            );
        }
        if let Some(api) = &self.api
            && !api.starts_with("https://")
        {
            out.push(
                tr(
                    "адреса API Hik-Connect має починатися з https://",
                    "the Hik-Connect API address must start with https://",
                )
                .to_owned(),
            );
        }
        if self.feature_code.len() != 32
            || !self.feature_code.bytes().all(|b| b.is_ascii_hexdigit())
        {
            out.push(
                tr(
                    "ідентифікатор установки Hik-Connect: 32 шістнадцяткові цифри",
                    "Hik-Connect installation id: 32 hexadecimal digits",
                )
                .to_owned(),
            );
        }
        out
    }
}

impl Default for DeviceList {
    fn default() -> Self {
        Self {
            version: FORMAT_VERSION,
            last_id: 0,
            hikconnect: None,
            devices: Vec::new(),
        }
    }
}

impl DeviceList {
    /// Пристрій за ідентифікатором.
    pub fn get(&self, id: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.id.eq_ignore_ascii_case(id))
    }

    /// Новий ідентифікатор виду `dN`, ніколи раніше не виданий цим списком.
    pub fn new_id(&mut self) -> String {
        let highest = self
            .devices
            .iter()
            .filter_map(|d| d.id.strip_prefix('d')?.parse::<u64>().ok())
            .filter(|&n| n < ID_LIMIT)
            .max()
            .unwrap_or(0)
            .max(self.last_id.min(ID_LIMIT));
        let mut n = highest + 1;
        while self
            .devices
            .iter()
            .any(|d| d.id.eq_ignore_ascii_case(&format!("d{n}")))
        {
            n += 1;
        }
        self.last_id = n;
        format!("d{n}")
    }

    /// Додати новий пристрій або замінити наявний з тим самим ідентифікатором.
    /// Пробіли на краях назви, адреси і логіна прибираються.
    pub fn upsert(&mut self, mut device: Device) -> Result<(), Error> {
        device.normalize();
        let errors = device.check();
        if !errors.is_empty() {
            return Err(Error::Invalid {
                device: device.name.clone(),
                errors,
            });
        }
        if let Some(n) = device
            .id
            .strip_prefix('d')
            .and_then(|n| n.parse::<u64>().ok())
            && n < ID_LIMIT
        {
            self.last_id = self.last_id.max(n);
        }
        match self
            .devices
            .iter_mut()
            .find(|d| d.id.eq_ignore_ascii_case(&device.id))
        {
            Some(d) => *d = device,
            None => self.devices.push(device),
        }
        Ok(())
    }

    /// Видалити пристрій; повертає видалений.
    pub fn remove(&mut self, id: &str) -> Option<Device> {
        let i = self
            .devices
            .iter()
            .position(|d| d.id.eq_ignore_ascii_case(id))?;
        Some(self.devices.remove(i))
    }

    /// Перевірка всього списку: поля кожного пристрою і унікальність ідентифікаторів.
    pub fn check(&self) -> Result<(), Error> {
        // Без урахування регістру: сховища секретів (Windows) можуть не розрізняти регістр.
        if let Some(a) = &self.hikconnect {
            let errors: Vec<FieldError> = a
                .check()
                .into_iter()
                .map(|message| FieldError {
                    field: Field::Account,
                    message,
                })
                .collect();
            if !errors.is_empty() {
                return Err(Error::Invalid {
                    device: tr("акаунт Hik-Connect", "Hik-Connect account").to_owned(),
                    errors,
                });
            }
        }
        let mut ids = HashSet::new();
        for d in &self.devices {
            let errors = d.check();
            if !errors.is_empty() {
                return Err(Error::Invalid {
                    device: d.name.clone(),
                    errors,
                });
            }
            if !ids.insert(d.id.to_ascii_lowercase()) {
                return Err(Error::DuplicateId(d.id.clone()));
            }
        }
        Ok(())
    }
}

/// Помилка читання чи запису файлу пристроїв.
#[derive(Debug)]
pub enum Error {
    /// Не вдалося прочитати чи записати файл.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Файл не є правильним TOML, має невідомі поля чи типи або неправильні пристрої.
    Parse { path: PathBuf, message: String },
    /// Файл записано новішою версією застосунку.
    Newer { path: PathBuf, version: u32 },
    /// Пристрій з неправильними полями.
    Invalid {
        device: String,
        errors: Vec<FieldError>,
    },
    /// Два пристрої з однаковим ідентифікатором.
    DuplicateId(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { path, source } => f.write_str(&trf!("файл пристроїв {}: {source}", "device file {}: {source}", path.display())),
            Error::Parse { path, message } => {
                f.write_str(&trf!("файл пристроїв {} пошкоджено: {message}", "device file {} is damaged: {message}", path.display()))
            }
            Error::Newer { path, version } => f.write_str(&trf!("файл пристроїв {} має версію формату {version}, новішу за підтримувану ({FORMAT_VERSION}): оновіть застосунок", "device file {} has format version {version}, newer than supported ({FORMAT_VERSION}): update the program", path.display())),
            Error::Invalid { device, errors } => {
                let list: Vec<String> = errors.iter().map(ToString::to_string).collect();
                f.write_str(&trf!("пристрій «{device}»: {}", "device “{device}”: {}", list.join("; ")))
            }
            Error::DuplicateId(id) => f.write_str(&trf!("ідентифікатор пристрою «{id}» повторюється", "device identifier “{id}” is repeated")),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Каталог налаштувань застосунку для поточної ОС; `None`, якщо домашній каталог невідомий.
pub fn config_dir() -> Option<PathBuf> {
    config_dir_from(|k| std::env::var_os(k))
}

/// [`config_dir`] з явним джерелом змінних середовища (для тестів).
pub fn config_dir_from(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    let nonempty = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(target_os = "macos") {
        Some(nonempty("HOME")?.join("Library/Application Support/HikView"))
    } else if cfg!(windows) {
        Some(nonempty("APPDATA")?.join("HikView"))
    } else {
        // XDG: відносний шлях ігнорується.
        let base = nonempty("XDG_CONFIG_HOME")
            .filter(|p| p.is_absolute())
            .or_else(|| Some(nonempty("HOME")?.join(".config")))?;
        Some(base.join("hikview"))
    }
}

/// Шлях до файлу пристроїв за замовчуванням.
pub fn default_path() -> Option<PathBuf> {
    Some(config_dir()?.join(FILE_NAME))
}

/// Прочитати файл пристроїв. Немає файлу — порожній список.
pub fn load(path: &Path) -> Result<DeviceList, Error> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(DeviceList::default()),
        Err(source) => {
            return Err(Error::Io {
                path: path.to_owned(),
                source,
            });
        }
    };
    parse(path, &text)
}

/// Розібрати вміст файлу пристроїв (`path` — для повідомлень).
pub fn parse(path: &Path, text: &str) -> Result<DeviceList, Error> {
    let parse_err = |e: toml::de::Error| Error::Parse {
        path: path.to_owned(),
        message: e.to_string().trim().to_owned(),
    };
    // Спершу версія: новіший формат може мати поля, яких ця версія не знає.
    #[derive(Deserialize)]
    struct Head {
        #[serde(default)]
        version: Option<u32>,
    }
    let head: Head = toml::from_str(text).map_err(parse_err)?;
    let version = head.version.unwrap_or(FORMAT_VERSION);
    if version > FORMAT_VERSION {
        return Err(Error::Newer {
            path: path.to_owned(),
            version,
        });
    }
    // Версія 1 від 2 відрізняється лише відсутністю нових полів, міграція не потрібна.
    let mut list: DeviceList = toml::from_str(text).map_err(parse_err)?;
    list.version = FORMAT_VERSION;
    list.check().map_err(|e| Error::Parse {
        path: path.to_owned(),
        message: e.to_string(),
    })?;
    Ok(list)
}

/// Записати файл пристроїв: тимчасовий файл у тому самому каталозі, `fsync`, перейменування.
pub fn save(path: &Path, list: &DeviceList) -> Result<(), Error> {
    list.check()?;
    let mut out = list.clone();
    out.version = FORMAT_VERSION;
    let text = toml::to_string_pretty(&out).map_err(|e| Error::Parse {
        path: path.to_owned(),
        message: e.to_string(),
    })?;
    write_atomic(
        path,
        "# Пристрої HikView. Паролів у цьому файлі немає.\n",
        &text,
    )
    .map_err(|(path, source)| Error::Io { path, source })
}

/// Замінити файл атомарно: тимчасовий файл поруч, `sync`, перейменування. Символьне
/// посилання лишається посиланням (пишемо в його ціль); права наявного файлу
/// зберігаються, новий файл на Unix — лише для власника. Помилка — з шляхом.
pub(crate) fn write_atomic(
    path: &Path,
    header: &str,
    text: &str,
) -> Result<(), (PathBuf, std::io::Error)> {
    let resolved;
    let path = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            resolved = std::fs::canonicalize(path).map_err(|e| (path.to_owned(), e))?;
            resolved.as_path()
        }
        _ => path,
    };
    let io = |e| (path.to_owned(), e);
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(io)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| FILE_NAME.to_owned());
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.tmp-{}-{seq}", std::process::id()));
    let old_permissions = std::fs::metadata(path).ok().map(|m| m.permissions());
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut f = options.open(&tmp)?;
        if let Some(p) = &old_permissions {
            f.set_permissions(p.clone())?;
        }
        f.write_all(header.as_bytes())?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    // Каталог теж, щоб перейменування пережило збій живлення (на Windows не потрібно).
    // Файл уже замінено, тож помилка тут не означає, що зміни не збережено.
    #[cfg(unix)]
    if result.is_ok() {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str) -> Device {
        Device::new(id, "Офіс", "nvr.local", "admin")
    }

    /// Окремий тимчасовий каталог на тест.
    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hikview-devices-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn round_trip_keeps_all_fields() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("sub/devices.toml");
        let mut list = DeviceList::default();
        let mut a = device("d1");
        a.http_port = Some(8080);
        a.rtsp_port = 10554;
        a.https = true;
        a.insecure_tls = true;
        a.channels = vec![
            ChannelPref {
                number: 3,
                name: Some("Склад".into()),
                hidden: false,
            },
            ChannelPref {
                number: 1,
                name: None,
                hidden: true,
            },
        ];
        let mut b = Device::new("d2", "Дача \"2\"", "[fe80::1]", "viewer");
        b.source = Source::Hikconnect;
        b.serial = Some("SER123".into());
        b.remote_host = Some("203.0.113.4".into());
        b.remote_http_port = Some(3980);
        b.remote_rtsp_port = Some(10554);
        b.relay_only = true;
        list.hikconnect = Some(HikConnectAccount {
            account: "user@example.org".into(),
            api: Some("https://apiieu.example.org".into()),
            feature_code: "00112233445566778899aabbccddeeff".into(),
        });
        list.upsert(a).unwrap();
        list.upsert(b).unwrap();
        save(&path, &list).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# Пристрої HikView"));
        assert!(!text.to_lowercase().contains("pass"));
        assert_eq!(load(&path).unwrap(), list);
        // Тимчасових файлів не лишилося.
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("devices.toml")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remote_address_and_account_checks() {
        let mut d = device("d1");
        assert_eq!(d.remote(), None);
        d.http_port = Some(81);
        d.remote_host = Some("203.0.113.4".into());
        d.remote_rtsp_port = Some(10554);
        let r = d.remote().unwrap();
        assert_eq!(
            (r.host.as_str(), r.isapi_port(), r.rtsp_port),
            ("203.0.113.4", 81, 10554)
        );
        assert_eq!(r.remote_host, None);
        d.remote_host = Some("http://x".into());
        assert!(d.check().iter().any(|e| e.field == Field::RemoteHost));
        d.remote_host = Some(" ".into());
        d.normalize();
        assert_eq!(d.remote_host, None);

        let mut list = DeviceList {
            hikconnect: Some(HikConnectAccount {
                account: "a".into(),
                api: Some("http://plain".into()),
                feature_code: "xyz".into(),
            }),
            ..DeviceList::default()
        };
        match list.check() {
            Err(Error::Invalid { errors, .. }) => assert_eq!(errors.len(), 2),
            other => panic!("{other:?}"),
        }
        list.hikconnect = None;
        assert!(list.check().is_ok());
    }

    #[test]
    fn missing_file_is_empty_list() {
        let dir = temp_dir("missing");
        assert_eq!(
            load(&dir.join("devices.toml")).unwrap(),
            DeviceList::default()
        );
    }

    #[test]
    fn defaults_for_minimal_device() {
        let list = parse(
            Path::new("t"),
            "[[device]]\nid = \"d1\"\nname = \"N\"\nhost = \"10.0.0.2\"\nuser = \"u\"\n",
        )
        .unwrap();
        let d = &list.devices[0];
        assert_eq!(list.version, FORMAT_VERSION);
        assert_eq!(d.rtsp_port, 554);
        assert_eq!(d.isapi_port(), 80);
        assert_eq!(d.source, Source::Local);
        let mut h = d.clone();
        h.https = true;
        assert_eq!(h.isapi_port(), 443);
    }

    #[test]
    fn rejects_newer_version_and_broken_files() {
        let p = Path::new("x.toml");
        assert!(matches!(
            parse(p, "version = 3\n"),
            Err(Error::Newer { version: 3, .. })
        ));
        assert!(matches!(parse(p, "version = \n"), Err(Error::Parse { .. })));
        assert!(matches!(
            parse(p, "version = 1\n[[device]]\nid = \"d1\"\n"),
            Err(Error::Parse { .. })
        ));
        let dup = "[[device]]\nid=\"d1\"\nname=\"a\"\nhost=\"h\"\nuser=\"u\"\n[[device]]\nid=\"d1\"\nname=\"b\"\nhost=\"h\"\nuser=\"u\"\n";
        assert!(
            matches!(parse(p, dup), Err(Error::Parse { message, .. }) if message.contains("повторюється"))
        );
        let case = dup.replace("id=\"d1\"\nname=\"b\"", "id=\"D1\"\nname=\"b\"");
        assert!(matches!(parse(p, &case), Err(Error::Parse { .. })));
        // Невідомі поля і таблиці — помилка, а не мовчазна втрата даних.
        let typo = "[[device]]\nid=\"d1\"\nname=\"a\"\nhost=\"h\"\nuser=\"u\"\nrtsp-port=10554\n";
        assert!(matches!(parse(p, typo), Err(Error::Parse { .. })));
        let table = "[[devices]]\nid=\"d1\"\nname=\"a\"\nhost=\"h\"\nuser=\"u\"\n";
        assert!(matches!(parse(p, table), Err(Error::Parse { .. })));
        let password =
            "[[device]]\nid=\"d1\"\nname=\"a\"\nhost=\"h\"\nuser=\"u\"\npassword=\"x\"\n";
        assert!(matches!(parse(p, password), Err(Error::Parse { .. })));
        let spaced = "[[device]]\nid=\"d1\"\nname=\"a\"\nhost=\"h\"\nuser=\" u\"\n";
        let msg = parse(p, spaced).unwrap_err().to_string();
        assert!(msg.contains("x.toml") && msg.contains("пробілами"), "{msg}");
        let msg = parse(p, "version = 3\n").unwrap_err().to_string();
        // Файл першої версії читається.
        assert_eq!(parse(p, "version = 1\n").unwrap().version, FORMAT_VERSION);
        assert!(msg.contains("оновіть застосунок"), "{msg}");
    }

    #[test]
    fn hikconnect_device_may_have_no_address() {
        let mut d = device("d1");
        d.host = String::new();
        assert!(d.check().iter().any(|e| e.field == Field::Host));
        d.source = Source::Hikconnect;
        d.serial = Some("SN1".into());
        assert!(d.check().is_empty());
        d.host = "http://x".into();
        assert!(d.check().iter().any(|e| e.field == Field::Host));
    }

    #[test]
    fn check_reports_bad_fields() {
        let fields = |d: &Device| d.check().into_iter().map(|e| e.field).collect::<Vec<_>>();
        assert!(device("d1").check().is_empty());
        for host in [
            "",
            "http://nvr",
            "nvr:80",
            "bad host",
            "-x.local",
            "[::zz]",
            "192.168.1.300",
            "999.999.999.999",
            "10.0.0",
            "fe80::1%eth0",
        ] {
            let mut d = device("d1");
            d.host = host.into();
            assert_eq!(fields(&d), vec![Field::Host], "{host}");
        }
        for host in ["192.168.0.1", "nvr-1.example.com", "fe80::1", "[fe80::1]"] {
            let mut d = device("d1");
            d.host = host.into();
            assert!(d.check().is_empty(), "{host}");
        }
        let mut d = device("d 1");
        d.name = "  ".into();
        d.user = "a:b".into();
        d.rtsp_port = 0;
        d.http_port = Some(0);
        d.insecure_tls = true;
        d.source = Source::Hikconnect;
        d.channels = vec![
            ChannelPref {
                number: 0,
                name: None,
                hidden: false,
            },
            ChannelPref {
                number: 2,
                name: Some(String::new()),
                hidden: false,
            },
            ChannelPref {
                number: 2,
                name: None,
                hidden: false,
            },
        ];
        assert_eq!(
            fields(&d),
            vec![
                Field::Id,
                Field::Name,
                Field::HttpPort,
                Field::RtspPort,
                Field::User,
                Field::Https,
                Field::Serial,
                Field::Channels,
                Field::Channels,
                Field::Channels
            ]
        );
        let mut long = device("d1");
        long.name = "я".repeat(65);
        assert_eq!(fields(&long), vec![Field::Name]);
    }

    #[test]
    fn upsert_remove_and_new_id() {
        let mut list = DeviceList::default();
        assert_eq!(list.new_id(), "d1");
        list.upsert(device("d1")).unwrap();
        list.upsert(device("d7")).unwrap();
        list.upsert(device("custom")).unwrap();
        assert_eq!(list.new_id(), "d8");
        let mut changed = device("d1");
        changed.name = "Нова назва".into();
        list.upsert(changed).unwrap();
        assert_eq!(list.devices.len(), 3);
        assert_eq!(list.get("d1").unwrap().name, "Нова назва");
        assert!(matches!(
            list.upsert(Device::new("d9", "", "h", "u")),
            Err(Error::Invalid { .. })
        ));
        assert_eq!(list.remove("d7").unwrap().id, "d7");
        assert!(list.remove("d7").is_none());
        assert_eq!(
            list.devices
                .iter()
                .map(|d| d.id.as_str())
                .collect::<Vec<_>>(),
            ["d1", "custom"]
        );
        // Номер видаленого пристрою не повторюється, зокрема після збереження і читання.
        assert_eq!(list.new_id(), "d9");
        let mut reloaded = parse(Path::new("t"), &toml::to_string(&list).unwrap()).unwrap();
        assert_eq!(reloaded.new_id(), "d10");
        // Ідентифікатор іншого регістру замінює наявний пристрій, а не додає другий.
        list.upsert(Device::new("D1", "Регістр", "h", "u")).unwrap();
        assert_eq!(list.devices.len(), 2);
        // Великий вручну вписаний номер не переповнює лічильник.
        list.upsert(Device::new("d18446744073709551615", "Великий", "h", "u"))
            .unwrap();
        assert!(list.new_id().starts_with('d'));
        // Пробіли на краях прибираються під час додавання.
        list.upsert(Device::new("d20", "  Дача ", " 10.0.0.9 ", " admin "))
            .unwrap();
        let d = list.get("d20").unwrap();
        assert_eq!(
            (d.name.as_str(), d.host.as_str(), d.user.as_str()),
            ("Дача", "10.0.0.9", "admin")
        );
    }

    #[test]
    fn save_refuses_invalid_list_and_keeps_old_file() {
        let dir = temp_dir("invalid");
        let path = dir.join("devices.toml");
        let mut list = DeviceList::default();
        list.upsert(device("d1")).unwrap();
        save(&path, &list).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let mut bad = list.clone();
        bad.devices.push(device("d1"));
        assert!(matches!(save(&path, &bad), Err(Error::DuplicateId(_))));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn save_keeps_symlink_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("symlink");
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.toml");
        let link = dir.join("devices.toml");
        let mut list = DeviceList::default();
        list.upsert(device("d1")).unwrap();
        save(&target, &list).unwrap();
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        list.upsert(device("d2")).unwrap();
        save(&link, &list).unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(load(&target).unwrap(), list);
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn concurrent_saves_do_not_clash() {
        let dir = temp_dir("concurrent");
        let path = dir.join("devices.toml");
        let mut list = DeviceList::default();
        list.upsert(device("d1")).unwrap();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..20 {
                        save(&path, &list).unwrap();
                    }
                });
            }
        });
        assert_eq!(load(&path).unwrap(), list);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn config_dir_per_os() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| std::ffi::OsString::from(v))
            }
        };
        let home = config_dir_from(env(&[
            ("HOME", "/home/u"),
            ("APPDATA", "C:\\Users\\u\\AppData\\Roaming"),
        ]));
        if cfg!(target_os = "macos") {
            assert_eq!(
                home,
                Some(PathBuf::from("/home/u/Library/Application Support/HikView"))
            );
        } else if cfg!(windows) {
            assert_eq!(
                home,
                Some(PathBuf::from("C:\\Users\\u\\AppData\\Roaming").join("HikView"))
            );
        } else {
            assert_eq!(home, Some(PathBuf::from("/home/u/.config/hikview")));
            let xdg = config_dir_from(env(&[("HOME", "/home/u"), ("XDG_CONFIG_HOME", "/cfg")]));
            assert_eq!(xdg, Some(PathBuf::from("/cfg/hikview")));
            let relative = config_dir_from(env(&[("HOME", "/home/u"), ("XDG_CONFIG_HOME", "cfg")]));
            assert_eq!(relative, Some(PathBuf::from("/home/u/.config/hikview")));
            assert_eq!(config_dir_from(env(&[])), None);
        }
    }
}
