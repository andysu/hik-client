//! HTTP-автентифікація ISAPI: Digest (RFC 7616, MD5 і SHA-256, також `-sess`) і Basic.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use md5::Md5;
use sha2::{Digest as _, Sha256};

/// Виклик Digest із заголовка `WWW-Authenticate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Challenge {
    pub realm: String,
    pub nonce: String,
    pub qop: Option<String>,
    pub opaque: Option<String>,
    pub algorithm: Option<String>,
    /// Сервер повідомив, що попередній nonce застарів (пароль при цьому правильний).
    pub stale: bool,
}

/// Схема, яку запропонував сервер.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scheme {
    Digest(Challenge),
    Basic,
}

impl Scheme {
    pub fn name(&self) -> String {
        match self {
            Self::Digest(c) => format!("Digest {}", c.algorithm.as_deref().unwrap_or("MD5")),
            Self::Basic => "Basic".into(),
        }
    }
}

/// Вибрати схему з усіх заголовків `WWW-Authenticate`: Digest SHA-256, потім Digest MD5,
/// потім Basic.
pub fn choose<'a>(headers: impl IntoIterator<Item = &'a str>) -> Option<Scheme> {
    let mut best: Option<(u8, Scheme)> = None;
    for header in headers {
        for scheme in parse_header(header) {
            let rank = match &scheme {
                Scheme::Digest(c) if is_sha256(c) => 3,
                Scheme::Digest(c) if supported(c) => 2,
                Scheme::Digest(_) => continue,
                Scheme::Basic => 1,
            };
            if best.as_ref().is_none_or(|(r, _)| rank > *r) {
                best = Some((rank, scheme));
            }
        }
    }
    best.map(|(_, s)| s)
}

fn algorithm(c: &Challenge) -> String {
    c.algorithm.as_deref().unwrap_or("MD5").to_ascii_uppercase()
}

fn is_sha256(c: &Challenge) -> bool {
    algorithm(c).starts_with("SHA-256")
}

fn supported(c: &Challenge) -> bool {
    // Лише qop=auth-int (хешування тіла) не підтримуємо: відповідь гарантовано відхилять.
    matches!(
        algorithm(c).as_str(),
        "MD5" | "MD5-SESS" | "SHA-256" | "SHA-256-SESS"
    ) && (c.qop.is_none() || qop(c).is_some())
}

/// Розібрати один заголовок. Один заголовок може містити кілька викликів через кому
/// (`Digest realm="a", nonce="b", Basic realm="a"`), тож межу визначає слово схеми.
fn parse_header(header: &str) -> Vec<Scheme> {
    let mut out = Vec::new();
    let mut current: Option<(String, Vec<(String, String)>)> = None;
    for part in split_params(header) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        // Нова схема: перше слово без «=» перед ним.
        let (first, rest) = part.split_once(' ').unwrap_or((part, ""));
        // `nonce = "x"` (пробіли навколо «=» за RFC 7235 допустимі) — параметр, не схема.
        let starts_scheme = !first.contains('=') && !rest.trim_start().starts_with('=');
        let param = if starts_scheme {
            if let Some(done) = current.take() {
                out.extend(finish(done));
            }
            current = Some((first.to_ascii_lowercase(), Vec::new()));
            rest.trim()
        } else {
            part
        };
        if let Some((_, params)) = current.as_mut()
            && let Some((k, v)) = param.split_once('=')
        {
            params.push((
                k.trim().to_ascii_lowercase(),
                v.trim().trim_matches('"').to_string(),
            ));
        }
    }
    if let Some(done) = current {
        out.extend(finish(done));
    }
    out
}

fn finish((scheme, params): (String, Vec<(String, String)>)) -> Option<Scheme> {
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    match scheme.as_str() {
        "basic" => Some(Scheme::Basic),
        "digest" => Some(Scheme::Digest(Challenge {
            realm: get("realm")?,
            nonce: get("nonce")?,
            qop: get("qop"),
            opaque: get("opaque"),
            algorithm: get("algorithm"),
            stale: get("stale").is_some_and(|v| v.eq_ignore_ascii_case("true")),
        })),
        _ => None,
    }
}

/// Розбити за комами поза лапками.
fn split_params(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash(c: &Challenge, data: &str) -> String {
    if is_sha256(c) {
        hex(&Sha256::digest(data.as_bytes()))
    } else {
        hex(&Md5::digest(data.as_bytes()))
    }
}

/// Вибрати `auth` зі списку qop; `auth-int` не підтримуємо (тіло запиту не хешуємо).
fn qop(c: &Challenge) -> Option<&'static str> {
    let list = c.qop.as_deref()?;
    list.split(',')
        .any(|q| q.trim().eq_ignore_ascii_case("auth"))
        .then_some("auth")
}

/// Заголовок `Authorization` для Digest.
pub fn digest_header(
    c: &Challenge,
    method: &str,
    uri: &str,
    user: &str,
    password: &str,
    nc: u32,
    cnonce: &str,
) -> String {
    let mut ha1 = hash(c, &format!("{user}:{}:{password}", c.realm));
    if algorithm(c).ends_with("-SESS") {
        ha1 = hash(c, &format!("{ha1}:{}:{cnonce}", c.nonce));
    }
    let ha2 = hash(c, &format!("{method}:{uri}"));
    let nc = format!("{nc:08x}");
    let qop = qop(c);
    let response = match qop {
        Some(q) => hash(c, &format!("{ha1}:{}:{nc}:{cnonce}:{q}:{ha2}", c.nonce)),
        None => hash(c, &format!("{ha1}:{}:{ha2}", c.nonce)),
    };
    let mut h = format!(
        r#"Digest username="{}", realm="{}", nonce="{}", uri="{}", response="{response}""#,
        quote(user),
        quote(&c.realm),
        quote(&c.nonce),
        quote(uri)
    );
    if let Some(a) = &c.algorithm {
        h.push_str(&format!(", algorithm={a}"));
    }
    if let Some(o) = &c.opaque {
        h.push_str(&format!(r#", opaque="{}""#, quote(o)));
    }
    if let Some(q) = qop {
        h.push_str(&format!(r#", qop={q}, nc={nc}, cnonce="{cnonce}""#));
    }
    h
}

/// Екранувати лапки і зворотну риску в значенні в лапках.
fn quote(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Заголовок `Authorization` для Basic.
pub fn basic_header(user: &str, password: &str) -> String {
    format!("Basic {}", base64(format!("{user}:{password}").as_bytes()))
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Випадкові 64 біти для cnonce і searchID. Криптостійкість тут не потрібна: значення
/// лише мають не повторюватися.
pub fn random_u64() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    h.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    h.finish()
}

/// Новий cnonce: 16 шістнадцяткових цифр.
pub fn cnonce() -> String {
    format!("{:016x}", random_u64())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Приклад із RFC 7616, розділ 3.9.1.
    fn rfc(algorithm: &str) -> Challenge {
        Challenge {
            realm: "http-auth@example.org".into(),
            nonce: "7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v".into(),
            qop: Some("auth, auth-int".into()),
            opaque: Some("FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS".into()),
            algorithm: Some(algorithm.into()),
            stale: false,
        }
    }

    const CNONCE_MD5: &str = "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ";
    const CNONCE_SHA: &str = "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ";

    fn response(header: &str) -> &str {
        header
            .split("response=\"")
            .nth(1)
            .and_then(|r| r.split('"').next())
            .unwrap()
    }

    #[test]
    fn rfc7616_md5() {
        let h = digest_header(
            &rfc("MD5"),
            "GET",
            "/dir/index.html",
            "Mufasa",
            "Circle of Life",
            1,
            CNONCE_MD5,
        );
        assert_eq!(response(&h), "8ca523f5e9506fed4657c9700eebdbec");
        assert!(h.contains("qop=auth, nc=00000001"), "{h}");
        assert!(h.contains("algorithm=MD5"), "{h}");
    }

    #[test]
    fn rfc7616_sha256() {
        let h = digest_header(
            &rfc("SHA-256"),
            "GET",
            "/dir/index.html",
            "Mufasa",
            "Circle of Life",
            1,
            CNONCE_SHA,
        );
        assert_eq!(
            response(&h),
            "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1"
        );
    }

    /// RFC 2617, розділ 3.5: MD5 без algorithm, qop=auth.
    #[test]
    fn rfc2617_md5_without_algorithm() {
        let c = Challenge {
            realm: "testrealm@host.com".into(),
            nonce: "dcd98b7102dd2f0e8b11d0f600bfb0c093".into(),
            qop: Some("auth,auth-int".into()),
            opaque: Some("5ccc069c403ebaf9f0171e9517f40e41".into()),
            algorithm: None,
            stale: false,
        };
        let h = digest_header(
            &c,
            "GET",
            "/dir/index.html",
            "Mufasa",
            "Circle Of Life",
            1,
            "0a4f113b",
        );
        assert_eq!(response(&h), "6629fae49393a05397450978507c4ef1");
        assert!(!h.contains("algorithm"), "{h}");
    }

    #[test]
    fn parses_hikvision_style_headers() {
        let h = r#"Digest qop="auth", realm="IP Camera(C1234)", nonce="4e6a5a4d4e7a5a6c4e4459314f444e6d4d6d4d324e6a493d", stale="FALSE""#;
        let Some(Scheme::Digest(c)) = choose([h]) else {
            panic!("немає Digest");
        };
        assert_eq!(c.realm, "IP Camera(C1234)");
        assert_eq!(c.qop.as_deref(), Some("auth"));
        assert!(!c.stale);
        assert_eq!(c.algorithm, None);
    }

    #[test]
    fn prefers_sha256_then_md5_then_basic() {
        let md5 = r#"Digest realm="r", nonce="n1", qop="auth", algorithm=MD5"#;
        let sha = r#"Digest realm="r", nonce="n2", qop="auth", algorithm=SHA-256"#;
        let basic = r#"Basic realm="r""#;
        let pick = |hs: &[&str]| choose(hs.iter().copied()).map(|s| s.name());
        assert_eq!(pick(&[basic, md5, sha]).as_deref(), Some("Digest SHA-256"));
        assert_eq!(pick(&[basic, md5]).as_deref(), Some("Digest MD5"));
        assert_eq!(pick(&[basic]).as_deref(), Some("Basic"));
        // Кілька схем в одному заголовку.
        let one = format!("{basic}, {md5}");
        assert_eq!(pick(&[&one]).as_deref(), Some("Digest MD5"));
        // Невідомий алгоритм не вибираємо.
        assert_eq!(
            pick(&[r#"Digest realm="r", nonce="n", algorithm=SHA-512-256"#]),
            None
        );
        // Без nonce виклик неповний.
        assert_eq!(pick(&[r#"Digest realm="r""#]), None);
    }

    #[test]
    fn spaces_around_equals_and_auth_int_only() {
        let Some(Scheme::Digest(c)) = choose([r#"Digest realm="r", nonce = "abc", qop="auth""#])
        else {
            panic!("пробіли навколо «=»");
        };
        assert_eq!(c.nonce, "abc");
        assert_eq!(
            choose([r#"Digest realm="r", nonce="n", qop="auth-int""#]),
            None
        );
    }

    #[test]
    fn stale_flag() {
        let Some(Scheme::Digest(c)) = choose([r#"Digest realm="r", nonce="n", stale=true"#]) else {
            panic!();
        };
        assert!(c.stale);
    }

    #[test]
    fn basic_and_base64() {
        // RFC 7617, розділ 2.
        assert_eq!(
            basic_header("Aladdin", "open sesame"),
            "Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="
        );
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
    }

    #[test]
    fn cnonce_varies() {
        assert_ne!(cnonce(), cnonce());
        assert_eq!(cnonce().len(), 16);
    }
}
