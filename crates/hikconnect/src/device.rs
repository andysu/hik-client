//! Пристрої акаунта Hik-Connect і їхні адреси.
//!
//! API неофіційний і структуру відповіді не документовано, тож розбір гнучкий: поля
//! шукаються за кількома відомими назвами, відсутні поля не ламають розбір. Адреси
//! беруться і з окремих словників відповіді, згрупованих за серійним номером
//! (`connectionInfos`, `statusInfos`, `hiddnsInfos`), і з самого запису пристрою.

use hikview_core::lang::tr;
use serde_json::{Map, Value};

/// Порт ISAPI за замовчуванням.
pub const DEFAULT_HTTP_PORT: u16 = 80;
/// Порт RTSP за замовчуванням.
pub const DEFAULT_RTSP_PORT: u16 = 554;

/// Пристрій акаунта.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Device {
    pub serial: String,
    pub name: String,
    /// Тип пристрою як його віддає API (наприклад, модель або категорія).
    pub device_type: String,
    pub version: String,
    /// `Some(true)` — у мережі; `None` — статусу у відповіді немає.
    pub online: Option<bool>,
    /// Адреса в локальній мережі пристрою.
    pub local: Address,
    /// Зовнішня (публічна) адреса, з якої пристрій виходить у хмару.
    pub net: Address,
    /// Доменне ім'я DDNS (HiDDNS), якщо налаштоване.
    pub ddns: Address,
    /// Камери з відповіді, якщо API їх віддав разом з пристроєм.
    pub channels: Vec<Channel>,
}

/// Адреса з портами; порти `None`, якщо API їх не віддав.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    pub http_port: Option<u16>,
    pub rtsp_port: Option<u16>,
}

impl Address {
    pub fn is_empty(&self) -> bool {
        self.host.is_empty()
    }
}

/// Канал (камера) пристрою.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Channel {
    pub number: u32,
    pub name: String,
}

/// Звідки взято адресу для підключення.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Ddns,
    Net,
    Local,
}

impl TargetKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ddns => "DDNS",
            Self::Net => tr("зовнішня адреса", "external address"),
            Self::Local => tr("локальна адреса", "local address"),
        }
    }
}

/// Адреса для прямого підключення по ISAPI і RTSP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub kind: TargetKind,
    pub host: String,
    pub http_port: u16,
    pub rtsp_port: u16,
}

impl Device {
    /// Кандидати для прямого підключення в порядку переваги: DDNS, зовнішня адреса,
    /// локальна. Порти, яких API не віддав, — стандартні (80 і 554); для зовнішньої
    /// адреси це спрацює лише з прокинутими портами.
    pub fn targets(&self) -> Vec<Target> {
        [
            (TargetKind::Ddns, &self.ddns),
            (TargetKind::Net, &self.net),
            (TargetKind::Local, &self.local),
        ]
        .into_iter()
        .filter(|(_, a)| !a.is_empty())
        .map(|(kind, a)| Target {
            kind,
            host: a.host.clone(),
            http_port: a.http_port.unwrap_or(DEFAULT_HTTP_PORT),
            rtsp_port: a.rtsp_port.unwrap_or(DEFAULT_RTSP_PORT),
        })
        .collect()
    }

    /// Серійний номер з маскою: видно лише останні 4 символи.
    pub fn masked_serial(&self) -> String {
        mask_tail(&self.serial, 4)
    }
}

/// Рядок з маскою: видно лише останні `keep` символів.
pub fn mask_tail(s: &str, keep: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let hidden = chars.len().saturating_sub(keep);
    let mut out = "*".repeat(hidden);
    out.extend(&chars[hidden..]);
    out
}

/// Пристрої з однієї сторінки списку ([`Client::device_pages`](crate::Client::device_pages)).
pub fn parse_page(root: &Value) -> Vec<Device> {
    let Some(list) = root.get("deviceInfos").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(Value::as_object)
        .filter_map(|d| parse_device(root, d))
        .collect()
}

fn parse_device(root: &Value, d: &Map<String, Value>) -> Option<Device> {
    let serial = string(d, &["deviceSerial", "serial", "subSerial"])?;
    let conn = by_serial(root, &["connectionInfos", "connectionInfo"], &serial);
    let status = by_serial(root, &["statusInfos", "statusInfo"], &serial);
    // У `hiddnsInfos` поле `domain` — адреса хмарного сервера (перевірено 2026-12-16), а не
    // пристрою; звідти беремо лише HTTP-порт для зовнішньої адреси (прокинутий вручну або
    // через UPnP). Порту RTSP там немає.
    let hiddns = by_serial(root, &["hiddnsInfos", "hiddnsInfo"], &serial);
    // DDNS у форматі старших версій API (як у версії на Go): `ddns` у записі пристрою.
    let ddns_info = d.get("ddns").and_then(Value::as_object);
    let wifi = by_serial(root, &["wifiInfos"], &serial);

    // Спершу окремий словник, потім поля самого запису (як у старших версіях API).
    let pick_str = |keys: &[&str]| {
        conn.and_then(|c| string(c, keys))
            .or_else(|| string(d, keys))
    };
    let pick_port = |keys: &[&str]| conn.and_then(|c| port(c, keys)).or_else(|| port(d, keys));

    let local = Address {
        host: pick_str(&["localIp", "localIP"])
            .or_else(|| wifi.and_then(|w| string(w, &["address"])))
            .unwrap_or_default(),
        http_port: pick_port(&["localHttpPort"]),
        rtsp_port: pick_port(&["localRtspPort"]),
    };
    let net = Address {
        host: pick_str(&["netIp", "externalIp", "netIP", "wanIp"]).unwrap_or_default(),
        http_port: pick_port(&["netHttpPort", "externalHttpPort"])
            .or_else(|| hiddns.and_then(|h| port(h, &["mappingHiddnsHttpPort", "hiddnsHttpPort"]))),
        rtsp_port: pick_port(&["netRtspPort", "externalRtspPort"])
            .or_else(|| hiddns.and_then(|h| port(h, &["mappingHiddnsRtspPort"]))),
    };
    let ddns = ddns_info
        .map(|h| Address {
            host: string(h, &["domain", "domainName"])
                .map(|s| ddns_host(&s))
                .unwrap_or_default(),
            http_port: port(h, &["ddnsHttpPort", "httpPort"]),
            rtsp_port: port(h, &["ddnsRtspPort", "rtspPort"]),
        })
        .unwrap_or_default();

    let online = status
        .and_then(|s| number(s, &["globalStatus", "status"]))
        .or_else(|| number(d, &["status", "globalStatus"]))
        .map(|n| n == 1);

    // Камери: у записі пристрою (старші версії API) або окремим списком `cameraInfos`
    // верхнього рівня з `deviceSerial` у кожному записі.
    let mut channels: Vec<Channel> = d
        .get("channelInfos")
        .or_else(|| d.get("cameraInfos"))
        .and_then(Value::as_array)
        .into_iter()
        .chain(root.get("cameraInfos").and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_object)
        .filter(|c| string(c, &["deviceSerial"]).is_none_or(|s| s == serial))
        .filter_map(|c| {
            let number = number(c, &["channelNo"])?;
            Some(Channel {
                number: u32::try_from(number).ok().filter(|&n| n > 0)?,
                name: string(c, &["channelName", "cameraName", "name"]).unwrap_or_default(),
            })
        })
        .collect();
    channels.sort_by_key(|c| c.number);
    channels.dedup_by_key(|c| c.number);

    Some(Device {
        // Без назви — порожньо, а не серійний номер: його показують лише з маскою.
        name: string(d, &["name", "deviceName"]).unwrap_or_default(),
        device_type: string(d, &["deviceType", "deviceSubCategory", "deviceCategory"])
            .unwrap_or_default(),
        version: string(d, &["version"]).unwrap_or_default(),
        serial,
        online,
        local,
        net,
        ddns,
        channels,
    })
}

/// Ім'я DDNS, якщо це доменне ім'я. Коротке ім'я HiDDNS (`www.hik-online.com/<ім'я>`) —
/// це сторінка перенаправлення, а не адреса для RTSP, тож воно не підходить.
fn ddns_host(s: &str) -> String {
    let s = s.trim().trim_end_matches('/');
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .unwrap_or(s);
    if s.contains('.') && !s.contains('/') {
        s.to_string()
    } else {
        String::new()
    }
}

/// Запис для `serial` у словнику верхнього рівня з однією з назв `keys`.
fn by_serial<'a>(root: &'a Value, keys: &[&str], serial: &str) -> Option<&'a Map<String, Value>> {
    keys.iter()
        .filter_map(|k| root.get(*k))
        .find_map(|m| m.get(serial))
        .and_then(Value::as_object)
}

/// Непорожній рядок з першого знайденого поля; числа теж приймаються.
pub(crate) fn string(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match obj.get(*k)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

/// Ціле число з першого знайденого поля; рядки з числом теж приймаються.
pub(crate) fn number(obj: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|k| match obj.get(*k)? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

/// Порт 1–65535 з першого знайденого поля; 0 і відсутній порт — `None`.
fn port(obj: &Map<String, Value>, keys: &[&str]) -> Option<u16> {
    keys.iter().find_map(|k| {
        let n = number(obj, &[k])?;
        u16::try_from(n).ok().filter(|&p| p > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_with_side_maps() {
        let root = json!({
            "deviceInfos": [
                {"deviceSerial": "SN000A", "name": "Офіс", "deviceType": "DS-TEST-NVR",
                 "version": "V1.0"},
                {"deviceSerial": "SN000B", "name": "Склад",
                 "channelInfos": [{"channelNo": 1, "channelName": "Двір"},
                                  {"channelNo": 0, "channelName": "зайвий"}]},
                {"name": "без серійного номера"}
            ],
            "connectionInfos": {
                "SN000A": {"localIp": "10.0.0.5", "netIp": "203.0.113.7",
                           "netRtspPort": "10554", "netHttpPort": 8080, "localRtspPort": 0}
            },
            "statusInfos": {"SN000A": {"globalStatus": 1}, "SN000B": {"globalStatus": 0}},
            "hiddnsInfos": {"SN000B": {"domain": "cloud.example.net", "mappingHiddnsHttpPort": 0,
                                       "hiddnsHttpPort": 3980},
                            "SN000A": {"mappingHiddnsHttpPort": 0, "hiddnsHttpPort": 1234}},
            "cameraInfos": [{"deviceSerial": "SN000A", "channelNo": 2, "cameraName": "Вхід"},
                            {"deviceSerial": "SN000A", "channelNo": 1, "cameraName": "Каса"},
                            {"deviceSerial": "SN000X", "channelNo": 1, "cameraName": "чужа"}]
        });
        let devices = parse_page(&root);
        assert_eq!(devices.len(), 2);
        let a = &devices[0];
        assert_eq!(a.name, "Офіс");
        assert_eq!(a.device_type, "DS-TEST-NVR");
        assert_eq!(a.online, Some(true));
        assert_eq!(a.local.host, "10.0.0.5");
        assert_eq!(
            a.channels
                .iter()
                .map(|c| (c.number, c.name.as_str()))
                .collect::<Vec<_>>(),
            [(1, "Каса"), (2, "Вхід")]
        );
        assert_eq!(a.local.rtsp_port, None);
        assert_eq!(
            a.net,
            Address {
                host: "203.0.113.7".into(),
                http_port: Some(8080),
                rtsp_port: Some(10554)
            }
        );
        assert!(a.ddns.is_empty());
        assert_eq!(
            a.targets()
                .iter()
                .map(|t| (t.kind, t.http_port, t.rtsp_port))
                .collect::<Vec<_>>(),
            [(TargetKind::Net, 8080, 10554), (TargetKind::Local, 80, 554)]
        );

        let b = &devices[1];
        assert_eq!(b.online, Some(false));
        // Домен з hiddnsInfos — сервер хмари, не адреса пристрою.
        assert!(b.ddns.is_empty());
        assert_eq!(b.net.http_port, Some(3980));
        assert!(b.targets().is_empty());
        assert_eq!(
            b.channels,
            [Channel {
                number: 1,
                name: "Двір".into()
            }]
        );
    }

    #[test]
    fn flat_fields_of_older_api() {
        let root = json!({"deviceInfos": [{
            "deviceSerial": "SN000C", "status": 1, "localIp": "10.0.0.9",
            "externalIp": "198.51.100.2", "externalRtspPort": 554,
            "ddns": {"domain": "https://cam.example.org/", "ddnsHttpPort": 81}
        }]});
        let d = &parse_page(&root)[0];
        assert_eq!(d.name, "");
        assert_eq!(d.online, Some(true));
        assert_eq!(d.net.host, "198.51.100.2");
        assert_eq!(d.ddns.host, "cam.example.org");
        assert_eq!(d.ddns.http_port, Some(81));
    }

    #[test]
    fn empty_or_unexpected_shapes() {
        assert!(parse_page(&json!({})).is_empty());
        assert!(parse_page(&json!({"deviceInfos": "x"})).is_empty());
        let d = &parse_page(&json!({"deviceInfos": [{"deviceSerial": 12345}]}))[0];
        assert_eq!(d.serial, "12345");
        assert_eq!(d.online, None);
        assert!(d.targets().is_empty());
        // Коротке ім'я HiDDNS і сторінка перенаправлення — не адреси.
        assert_eq!(ddns_host("sklad"), "");
        assert_eq!(ddns_host("www.hik-online.com/sklad"), "");
    }

    #[test]
    fn masks() {
        assert_eq!(mask_tail("ABCDEFGH", 4), "****EFGH");
        assert_eq!(mask_tail("AB", 4), "AB");
    }
}
