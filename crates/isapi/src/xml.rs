//! Відповіді ISAPI у XML і їх розбір у типи крейта.
//!
//! Реєстратори різних моделей і прошивок пропускають частину полів, тому майже всі
//! поля необов'язкові, а невідомі ігноруються.

use serde::Deserialize;

use crate::IsapiError;

pub(crate) fn parse<'de, T: Deserialize<'de>>(text: &'de str) -> Result<T, IsapiError> {
    quick_xml::de::from_str(text).map_err(|e| IsapiError::Xml(e.to_string()))
}

/// `ResponseStatus`: опис помилки, який реєстратор повертає разом із кодом HTTP.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResponseStatus {
    pub status_string: Option<String>,
    pub sub_status_code: Option<String>,
}

impl ResponseStatus {
    /// Розібрати, якщо тіло — `ResponseStatus`.
    pub fn from_body(body: &str) -> Option<Self> {
        if !body.contains("ResponseStatus") {
            return None;
        }
        parse(body).ok()
    }

    /// Успіх: `subStatusCode` `ok` (чи `statusString` `OK` без нього).
    pub fn ok(&self) -> bool {
        match &self.sub_status_code {
            Some(c) => c.trim().eq_ignore_ascii_case("ok"),
            None => self
                .status_string
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("ok")),
        }
    }

    /// «subStatusCode (statusString)» або те, що є.
    /// Розібрати, лише якщо `ResponseStatus` — кореневий елемент (після оголошення XML
    /// і коментарів).
    pub fn from_root(body: &str) -> Option<Self> {
        let mut rest = body.trim_start_matches('\u{feff}').trim_start();
        while rest.starts_with("<?") || rest.starts_with("<!--") {
            let end = if rest.starts_with("<?") { "?>" } else { "-->" };
            rest = rest[rest.find(end)? + end.len()..].trim_start();
        }
        if rest.starts_with("<ResponseStatus") {
            Self::from_body(body)
        } else {
            None
        }
    }

    pub fn message(&self) -> String {
        match (
            self.sub_status_code.as_deref(),
            self.status_string.as_deref(),
        ) {
            (Some(sub), Some(s)) if !s.is_empty() => format!("{sub} ({s})"),
            (Some(sub), _) => sub.to_string(),
            (None, Some(s)) => s.to_string(),
            (None, None) => String::new(),
        }
    }

    pub fn not_supported(&self) -> bool {
        self.sub_status_code
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("notSupport"))
    }
}

/// `GET /ISAPI/System/deviceInfo`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub device_name: Option<String>,
    pub model: Option<String>,
    pub serial_number: Option<String>,
    pub firmware_version: Option<String>,
    pub firmware_released_date: Option<String>,
    pub device_type: Option<String>,
}

/// `GET /ISAPI/System/Video/inputs/channels`: аналогові входи DVR.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct VideoInputChannelList {
    #[serde(rename = "VideoInputChannel", default)]
    pub channels: Vec<VideoInputChannel>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VideoInputChannel {
    pub id: String,
    pub name: Option<String>,
    pub video_input_enabled: Option<String>,
    pub enabled: Option<String>,
    /// Роздільність сигналу або «NO VIDEO», якщо камери на вході немає.
    pub res_desc: Option<String>,
}

/// `GET /ISAPI/ContentMgmt/InputProxy/channels`: IP-канали NVR і гібридного DVR.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct InputProxyChannelList {
    #[serde(rename = "InputProxyChannel", default)]
    pub channels: Vec<InputProxyChannel>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InputProxyChannel {
    pub id: String,
    pub name: Option<String>,
    pub enable: Option<String>,
}

/// `GET /ISAPI/ContentMgmt/InputProxy/channels/status`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct InputProxyChannelStatusList {
    #[serde(rename = "InputProxyChannelStatus", default)]
    pub channels: Vec<InputProxyChannelStatus>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InputProxyChannelStatus {
    pub id: String,
    pub online: Option<String>,
}

/// `GET /ISAPI/Streaming/channels`: запасний спосіб отримати канали.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct StreamingChannelList {
    #[serde(rename = "StreamingChannel", default)]
    pub channels: Vec<StreamingChannel>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StreamingChannel {
    pub id: String,
    pub channel_name: Option<String>,
    pub enabled: Option<String>,
}

/// «true»/«false» у будь-якому регістрі; інше — невідомо.
pub(crate) fn flag(v: Option<&str>) -> Option<bool> {
    match v?.trim() {
        s if s.eq_ignore_ascii_case("true") => Some(true),
        s if s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

/// Порожній рядок і пробіли — відсутнє значення.
pub(crate) fn text(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: &str = r#"version="2.0" xmlns="http://www.hikvision.com/ver20/XMLSchema""#;

    #[test]
    fn device_info() {
        let body = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<DeviceInfo {NS}>
<deviceName>Network Video Recorder</deviceName>
<deviceID>00000000-0000-0000-0000-000000000000</deviceID>
<model>DS-0000NI-TEST</model>
<serialNumber>TEST0000000000000000</serialNumber>
<macAddress>00:00:00:00:00:00</macAddress>
<firmwareVersion>V4.0.0</firmwareVersion>
<firmwareReleasedDate>build 200101</firmwareReleasedDate>
<deviceType>NVR</deviceType>
<telecontrolID>255</telecontrolID>
</DeviceInfo>"#
        );
        let d: DeviceInfo = parse(&body).unwrap();
        assert_eq!(d.model.as_deref(), Some("DS-0000NI-TEST"));
        assert_eq!(d.firmware_version.as_deref(), Some("V4.0.0"));
        assert_eq!(d.device_type.as_deref(), Some("NVR"));
    }

    #[test]
    fn response_status() {
        let body = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<ResponseStatus {NS}>
<requestURL>/ISAPI/System/Video/inputs/channels</requestURL>
<statusCode>4</statusCode>
<statusString>Invalid Operation</statusString>
<subStatusCode>notSupport</subStatusCode>
</ResponseStatus>"#
        );
        let s = ResponseStatus::from_body(&body).unwrap();
        assert!(s.not_supported());
        assert_eq!(s.message(), "notSupport (Invalid Operation)");
        assert!(ResponseStatus::from_body("<html>404</html>").is_none());
        assert!(ResponseStatus::from_root(&body).is_some());
        // ResponseStatus усередині іншого елемента — не помилка.
        assert!(
            ResponseStatus::from_root(&format!("<DeviceInfo {NS}>{body}</DeviceInfo>")).is_none()
        );
    }

    #[test]
    fn video_inputs() {
        let body = format!(
            r#"<VideoInputChannelList {NS}>
<VideoInputChannel {NS}>
<id>1</id><inputPort>1</inputPort><videoInputEnabled>true</videoInputEnabled>
<name>Ворота</name><videoFormat>PAL</videoFormat><resDesc>1920*1080P25</resDesc>
</VideoInputChannel>
<VideoInputChannel {NS}>
<id>2</id><inputPort>2</inputPort><videoInputEnabled>true</videoInputEnabled>
<name>Camera 02</name><resDesc>NO VIDEO</resDesc>
</VideoInputChannel>
</VideoInputChannelList>"#
        );
        let l: VideoInputChannelList = parse(&body).unwrap();
        assert_eq!(l.channels.len(), 2);
        assert_eq!(l.channels[0].name.as_deref(), Some("Ворота"));
        assert_eq!(l.channels[1].res_desc.as_deref(), Some("NO VIDEO"));
        assert_eq!(
            flag(l.channels[0].video_input_enabled.as_deref()),
            Some(true)
        );
    }

    #[test]
    fn input_proxy_and_status() {
        let body = format!(
            r#"<InputProxyChannelList {NS}>
<InputProxyChannel {NS}>
<id>1</id><name>Двір</name>
<sourceInputPortDescriptor><proxyProtocol>HIKVISION</proxyProtocol>
<addressingFormatType>ipaddress</addressingFormatType><ipAddress>0.0.0.0</ipAddress>
<managePortNo>8000</managePortNo><srcInputPort>1</srcInputPort><userName>user</userName>
</sourceInputPortDescriptor><enableAnr>false</enableAnr>
</InputProxyChannel>
</InputProxyChannelList>"#
        );
        let l: InputProxyChannelList = parse(&body).unwrap();
        assert_eq!(l.channels.len(), 1);
        assert_eq!(l.channels[0].id, "1");
        assert_eq!(l.channels[0].name.as_deref(), Some("Двір"));

        let body = format!(
            r#"<InputProxyChannelStatusList {NS}>
<InputProxyChannelStatus {NS}><id>1</id><online>true</online><chanDetectResult>connect</chanDetectResult></InputProxyChannelStatus>
<InputProxyChannelStatus {NS}><id>2</id><online>false</online></InputProxyChannelStatus>
</InputProxyChannelStatusList>"#
        );
        let s: InputProxyChannelStatusList = parse(&body).unwrap();
        assert_eq!(flag(s.channels[1].online.as_deref()), Some(false));
    }

    #[test]
    fn empty_lists_and_bad_xml() {
        let l: InputProxyChannelList = parse(&format!(
            "<InputProxyChannelList {NS}></InputProxyChannelList>"
        ))
        .unwrap();
        assert!(l.channels.is_empty());
        assert!(matches!(
            parse::<DeviceInfo>("<DeviceInfo><model>x</DeviceInfo>"),
            Err(IsapiError::Xml(_))
        ));
    }

    #[test]
    fn streaming_channels() {
        let body = format!(
            r#"<StreamingChannelList {NS}>
<StreamingChannel {NS}><id>101</id><channelName>Camera 01</channelName><enabled>true</enabled></StreamingChannel>
<StreamingChannel {NS}><id>102</id><channelName>Camera 01</channelName><enabled>true</enabled></StreamingChannel>
</StreamingChannelList>"#
        );
        let l: StreamingChannelList = parse(&body).unwrap();
        assert_eq!(l.channels.len(), 2);
        assert_eq!(l.channels[1].id, "102");
    }

    #[test]
    fn flags_and_text() {
        assert_eq!(flag(Some("TRUE")), Some(true));
        assert_eq!(flag(Some(" false ")), Some(false));
        assert_eq!(flag(Some("1")), None);
        assert_eq!(text(Some("  ")), None);
        assert_eq!(text(Some(" a ")).as_deref(), Some("a"));
    }
}
