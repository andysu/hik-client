//! RTSP-адреси Hikvision і безпечна робота з обліковими даними в URL.

use std::fmt;

use crate::time::RecTime;

/// Тип live-потоку каналу.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    /// Основний потік (номер 1 у шляху Hikvision).
    Main,
    /// Субпотік (номер 2).
    Sub,
}

impl StreamKind {
    fn number(self) -> u32 {
        match self {
            StreamKind::Main => 1,
            StreamKind::Sub => 2,
        }
    }
}

impl fmt::Display for StreamKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            StreamKind::Main => "main",
            StreamKind::Sub => "sub",
        })
    }
}

impl std::str::FromStr for StreamKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "main" | "1" => Ok(StreamKind::Main),
            "sub" | "2" => Ok(StreamKind::Sub),
            _ => Err(format!(
                "невідомий тип потоку `{s}`: очікується main або sub"
            )),
        }
    }
}

/// Шлях live-потоку Hikvision: номер каналу × 100 + номер потоку.
pub fn live_path(channel: u32, kind: StreamKind) -> String {
    format!("/Streaming/Channels/{}", channel * 100 + kind.number())
}

/// Live URL без пароля: `rtsp://user@host:port/Streaming/Channels/N0K`.
/// Пароль додається окремо через [`with_password`], щоб не опинитися в логах і аргументах.
pub fn live_url(
    host: &str,
    port: u16,
    user: Option<&str>,
    channel: u32,
    kind: StreamKind,
) -> String {
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let user = user
        .filter(|u| !u.is_empty())
        .map(|u| format!("{}@", percent_encode(u)))
        .unwrap_or_default();
    format!("rtsp://{user}{host}:{port}{}", live_path(channel, kind))
}

/// Шлях архіву Hikvision: трек `N01` (основний потік) за період у часі реєстратора.
pub fn playback_path(channel: u32, from: &RecTime, to: &RecTime) -> String {
    format!(
        "/Streaming/tracks/{}/?starttime={}&endtime={}",
        channel * 100 + 1,
        from.compact(),
        to.compact()
    )
}

/// Шаблон URL архіву без пароля: `starttime={start}&endtime={end}`; воркер архіву
/// (`hikview_stream::SourceConfig::archive`) підставляє час на кожне відкриття.
pub fn playback_template(host: &str, port: u16, user: Option<&str>, channel: u32) -> String {
    let live = live_url(host, port, user, channel, StreamKind::Main);
    let base = live.split("/Streaming/").next().unwrap_or(&live);
    format!(
        "{base}/Streaming/tracks/{}/?starttime={{start}}&endtime={{end}}",
        channel * 100 + 1
    )
}

/// URL архіву без пароля: `rtsp://user@host:port/Streaming/tracks/N01/?starttime=…&endtime=…`.
pub fn playback_url(
    host: &str,
    port: u16,
    user: Option<&str>,
    channel: u32,
    from: &RecTime,
    to: &RecTime,
) -> String {
    let live = live_url(host, port, user, channel, StreamKind::Main);
    let base = live.split("/Streaming/").next().unwrap_or(&live);
    format!("{base}{}", playback_path(channel, from, to))
}

/// Кодує все, крім безпечних символів URL (`A-Z a-z 0-9 - . _ ~`), як `%XX`.
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Межі частини `user[:password]` в URL виду `scheme://user[:password]@host/...`.
///
/// Користувачі часто вводять пароль без кодування, тому пароль може містити `/`, `?`, `#`
/// і `@`. Якщо після імені користувача (без цих символів) стоїть `:`, а далі в URL є `@`,
/// усе до останнього `@` вважається обліковими даними. Для URL з `@` у шляху це дає
/// хибне спрацювання, але в безпечний бік: зайве маскування або відмова.
fn userinfo_range(url: &str) -> Option<(usize, usize)> {
    let start = url.find("://")? + 3;
    let rest = &url[start..];
    if let Some(colon) = rest.find(':') {
        let user = &rest[..colon];
        if !user.contains(['/', '?', '#', '@'])
            && let Some(at) = rest.rfind('@')
            && at > colon
        {
            return Some((start, start + at));
        }
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let at = rest[..authority_end].rfind('@')?;
    Some((start, start + at))
}

/// Чи вказано в URL користувача (з паролем або без).
pub fn has_user(url: &str) -> bool {
    userinfo_range(url).is_some_and(|(start, end)| end > start)
}

/// Підставляє пароль у `scheme://user@host/...`, якщо в URL є користувач без пароля.
/// Пароль кодується як `%XX` (FFmpeg розкодовує облікові дані перед автентифікацією).
/// URL без користувача або з уже вказаним паролем повертається без змін.
pub fn with_password(url: &str, password: &str) -> String {
    let Some((start, end)) = userinfo_range(url) else {
        return url.to_string();
    };
    let user = &url[start..end];
    if user.is_empty() || user.contains(':') {
        return url.to_string();
    }
    format!(
        "{}:{}{}",
        &url[..end],
        percent_encode(password),
        &url[end..]
    )
}

/// Замінює пароль в URL на `***` для виводу в консоль і журнали.
pub fn mask_url(url: &str) -> String {
    let Some((start, end)) = userinfo_range(url) else {
        return url.to_string();
    };
    match url[start..end].find(':') {
        Some(colon) => format!("{}:***{}", &url[..start + colon], &url[end..]),
        None => url.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback() {
        let from = RecTime::parse("2026-12-15T08:00:00").unwrap();
        let to = from.add_seconds(600);
        assert_eq!(
            playback_url("10.0.0.1", 554, Some("admin"), 3, &from, &to),
            "rtsp://admin@10.0.0.1:554/Streaming/tracks/301/?starttime=20261215T080000Z&endtime=20261215T081000Z"
        );
        assert_eq!(
            playback_url("fe80::1", 554, None, 1, &from, &to),
            "rtsp://[fe80::1]:554/Streaming/tracks/101/?starttime=20261215T080000Z&endtime=20261215T081000Z"
        );
        assert_eq!(
            playback_template("10.0.0.1", 554, Some("admin"), 12),
            "rtsp://admin@10.0.0.1:554/Streaming/tracks/1201/?starttime={start}&endtime={end}"
        );
    }

    #[test]
    fn hikvision_live_paths() {
        assert_eq!(live_path(1, StreamKind::Main), "/Streaming/Channels/101");
        assert_eq!(live_path(1, StreamKind::Sub), "/Streaming/Channels/102");
        assert_eq!(live_path(12, StreamKind::Sub), "/Streaming/Channels/1202");
    }

    #[test]
    fn builds_live_url_without_password() {
        assert_eq!(
            live_url("192.168.1.64", 554, Some("viewer"), 2, StreamKind::Main),
            "rtsp://viewer@192.168.1.64:554/Streaming/Channels/201"
        );
        assert_eq!(
            live_url("10.0.0.1", 8554, None, 1, StreamKind::Sub),
            "rtsp://10.0.0.1:8554/Streaming/Channels/102"
        );
        assert_eq!(
            live_url("fe80::1", 554, Some("a b"), 1, StreamKind::Sub),
            "rtsp://a%20b@[fe80::1]:554/Streaming/Channels/102"
        );
    }

    #[test]
    fn parses_stream_kind() {
        assert_eq!("main".parse::<StreamKind>(), Ok(StreamKind::Main));
        assert_eq!("2".parse::<StreamKind>(), Ok(StreamKind::Sub));
        assert!("hd".parse::<StreamKind>().is_err());
    }

    #[test]
    fn inserts_encoded_password() {
        assert_eq!(
            with_password(
                "rtsp://admin@10.0.0.1:554/Streaming/Channels/102",
                "p@ss:w/d"
            ),
            "rtsp://admin:p%40ss%3Aw%2Fd@10.0.0.1:554/Streaming/Channels/102"
        );
    }

    #[test]
    fn keeps_url_when_password_not_applicable() {
        assert_eq!(
            with_password("rtsp://admin:old@10.0.0.1/x", "new"),
            "rtsp://admin:old@10.0.0.1/x"
        );
        assert_eq!(
            with_password("rtsp://10.0.0.1/x", "new"),
            "rtsp://10.0.0.1/x"
        );
        assert_eq!(with_password("/tmp/a@b.mp4", "new"), "/tmp/a@b.mp4");
        assert_eq!(
            with_password("rtsp://10.0.0.1/path@x", "new"),
            "rtsp://10.0.0.1/path@x"
        );
    }

    #[test]
    fn masks_password() {
        assert_eq!(
            mask_url("rtsp://admin:secret@10.0.0.1:554/Streaming/Channels/101"),
            "rtsp://admin:***@10.0.0.1:554/Streaming/Channels/101"
        );
        assert_eq!(
            mask_url(&with_password("rtsp://admin@10.0.0.1/x", "p@ss")),
            "rtsp://admin:***@10.0.0.1/x"
        );
        assert_eq!(mask_url("rtsp://user@10.0.0.1/x"), "rtsp://user@10.0.0.1/x");
        assert_eq!(mask_url("/tmp/a.mp4"), "/tmp/a.mp4");
    }

    #[test]
    fn masks_unencoded_password_with_reserved_chars() {
        for pass in ["se/cret", "se?cret", "se#cret", "se@cret", "a:b/c"] {
            let url = format!("rtsp://admin:{pass}@10.0.0.1:554/Streaming/Channels/101");
            assert_eq!(
                mask_url(&url),
                "rtsp://admin:***@10.0.0.1:554/Streaming/Channels/101",
                "{pass}"
            );
        }
    }

    #[test]
    fn detects_user() {
        assert!(has_user("rtsp://admin@10.0.0.1/x"));
        assert!(has_user("rtsp://admin:p@10.0.0.1/x"));
        assert!(!has_user("rtsp://10.0.0.1/x"));
        assert!(!has_user("/tmp/a.mp4"));
    }
}
