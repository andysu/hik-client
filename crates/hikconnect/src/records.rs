//! Список записів архіву з Hik-Connect (`/v3/streaming/v2/records`, Фаза 11.9.5).
//!
//! Хмара віддає записи рядком: base64 від даних, стиснутих zlib (після них бувають нульові
//! байти). Усередині — JSON-масив `{"B": початок, "E": кінець, "Type": тип, "Res", "Res2"}`,
//! час — місцевий час пристрою `YYYY-MM-DDTHH:MM:SS` (перевірено на NVR, 2026-12-17).
//! Відповідь з `isFinished = 0` чи з `size` записами — неповна: відрізок треба ділити.

use hikview_core::time::RecTime;
use serde_json::Value;

/// Запис архіву.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub begin: RecTime,
    pub end: RecTime,
    /// Тип запису (`Type`), як віддає хмара.
    pub kind: Option<i64>,
}

/// Записи з однієї відповіді пошуку.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub records: Vec<Record>,
    /// Хмара позначила відповідь неповною (`isFinished = 0`).
    pub unfinished: bool,
}

/// Розібрати відповідь пошуку. Запис без правильного часу — помилка формату, а не
/// пропуск: інакше шкала мовчки втратила б записи.
pub fn parse(root: &Value) -> Result<Page, String> {
    let unfinished = matches!(root.get("isFinished"), Some(v) if v == 0 || v == false)
        || matches!(
            root.get("data").and_then(|d| d.get("isFinished")),
            Some(v) if v == 0 || v == false
        );
    let unpacked: Value;
    let list: &[Value] = match find(root) {
        None => return Err("у відповіді пошуку немає списку записів".into()),
        Some(Found::Empty) => &[],
        Some(Found::List(a)) => a,
        Some(Found::Packed { text, .. }) => {
            let bytes = unpack(text)?;
            unpacked = serde_json::from_slice(&bytes)
                .map_err(|_| "розпакований список записів — не JSON".to_owned())?;
            match &unpacked {
                Value::Array(a) => a,
                // Об'єкт — список шукається в ньому (вкладене пакування не розбирається).
                v => match find(v) {
                    Some(Found::List(a)) => a,
                    Some(Found::Empty) => &[],
                    _ => return Err("розпакований список записів — не масив".into()),
                },
            }
        }
    };
    let time = |r: &Value, keys: &[&str]| {
        keys.iter()
            .find_map(|k| r.get(*k).and_then(Value::as_str))
            .and_then(RecTime::parse)
    };
    let mut records = Vec::with_capacity(list.len());
    for r in list {
        let (Some(begin), Some(end)) = (
            time(r, &["B", "begin", "startTime"]),
            time(r, &["E", "end", "stopTime"]),
        ) else {
            return Err("запис без правильного часу початку чи кінця".into());
        };
        if end.seconds() > begin.seconds() {
            records.push(Record {
                begin,
                end,
                kind: r.get("Type").and_then(Value::as_i64),
            });
        }
    }
    Ok(Page {
        records,
        unfinished,
    })
}

/// Найбільший розмір розпакованого списку: захист від «стискальної бомби».
pub const MAX_UNPACKED: usize = 16 << 20;

/// Поля відповіді, в яких бувають записи (масивом або стиснутим рядком).
const LIST_KEYS: [&str; 6] = [
    "records",
    "record",
    "files",
    "fileList",
    "videos",
    "videoList",
];

/// Записи у відповіді пошуку.
#[derive(Debug, Clone, PartialEq)]
pub enum Found<'a> {
    /// Масив записів як є.
    List(&'a [Value]),
    /// Стиснутий рядок (base64+zlib) з поля `key`.
    Packed { key: &'static str, text: &'a str },
    /// Записів немає (порожній масив чи порожній рядок).
    Empty,
}

/// Знайти записи у відповіді: у корені, у `data` чи глибше в об'єктах.
pub fn find(root: &Value) -> Option<Found<'_>> {
    let mut stack = vec![root];
    while let Some(v) = stack.pop() {
        let Some(m) = v.as_object() else { continue };
        for key in LIST_KEYS {
            match m.get(key) {
                Some(Value::Null) => return Some(Found::Empty),
                Some(Value::Array(a)) if a.is_empty() => return Some(Found::Empty),
                Some(Value::Array(a)) => return Some(Found::List(a)),
                Some(Value::String(s)) if s.trim().is_empty() => return Some(Found::Empty),
                Some(Value::String(s)) => return Some(Found::Packed { key, text: s }),
                _ => {}
            }
        }
        if let Some(Value::Array(a)) = m.get("data")
            && a.first().is_some_and(Value::is_object)
        {
            return Some(Found::List(a));
        }
        stack.extend(m.values().filter(|v| v.is_object()));
    }
    None
}

/// Розпакувати рядок base64+zlib (або base64 від «сирого» deflate).
pub fn unpack(text: &str) -> Result<Vec<u8>, String> {
    let raw = decode_base64(text).ok_or("рядок записів не є base64")?;
    match miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&raw, MAX_UNPACKED) {
        Ok(v) => Ok(v),
        Err(zlib) => miniz_oxide::inflate::decompress_to_vec_with_limit(&raw, MAX_UNPACKED)
            .map_err(|_| format!("рядок записів не розпаковано (zlib: {:?})", zlib.status)),
    }
}

/// Base64 (стандартний і URL-безпечний алфавіт, з `=` чи без, пробіли й переноси
/// пропускаються).
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    let mut padding = false;
    for b in text.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                padding = true;
                continue;
            }
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        // Після `=` даних бути не може.
        if padding {
            return None;
        }
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    // Залишок 6 біт — неповний символ: такого base64 не буває.
    (bits < 6).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Base64 для тестів.
    fn encode(data: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in data.chunks(3) {
            let n = c
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
            for i in 0..4 {
                if i <= c.len() {
                    s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    }

    #[test]
    fn base64_variants() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", b"\xff\xfe\x00\x01"] {
            let e = encode(data);
            assert_eq!(decode_base64(&e).as_deref(), Some(data), "{e}");
            // Без `=` і з переносами рядків.
            let bare = e.trim_end_matches('=');
            assert_eq!(decode_base64(bare).as_deref(), Some(data));
            let wrapped: String = e.chars().flat_map(|c| [c, '\n']).collect();
            assert_eq!(decode_base64(&wrapped).as_deref(), Some(data));
        }
        assert_eq!(decode_base64("-_8").as_deref(), Some(&[0xfb, 0xff][..]));
        assert_eq!(decode_base64("ab$c"), None);
        assert_eq!(decode_base64("Zg==Zg"), None);
        assert_eq!(decode_base64("Z"), None);
    }

    #[test]
    fn unpacks_zlib_and_raw_deflate() {
        let text = br#"[{"startTime":"2026-01-01T00:00:00","stopTime":"2026-01-01T00:01:00"}]"#;
        let zlib = miniz_oxide::deflate::compress_to_vec_zlib(text, 6);
        assert_eq!(unpack(&encode(&zlib)).unwrap(), text);
        // Після стиснутих даних бувають нульові байти (буфер застосунку).
        let mut padded = zlib.clone();
        padded.extend([0u8; 31]);
        assert_eq!(unpack(&encode(&padded)).unwrap(), text);
        let raw = miniz_oxide::deflate::compress_to_vec(text, 6);
        assert_eq!(unpack(&encode(&raw)).unwrap(), text);
        assert!(unpack("not base64!").unwrap_err().contains("base64"));
        assert!(
            unpack(&encode(b"plain text"))
                .unwrap_err()
                .contains("не розпаковано")
        );
    }

    #[test]
    fn oversized_output_is_refused() {
        let zeros = vec![0u8; MAX_UNPACKED + 1];
        let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&zeros, 6);
        assert!(unpack(&encode(&zlib)).is_err());
    }

    #[test]
    fn parses_packed_records() {
        let text =
            br#"[{"B":"2026-12-16T08:40:06","E":"2026-12-16T08:47:56","Res":"","Res2":"","Type":1},
            {"B":"2026-12-16T09:00:00","E":"2026-12-16T09:00:00","Type":1}]"#;
        let zlib = miniz_oxide::deflate::compress_to_vec_zlib(text, 6);
        let root = json!({"isFinished": 1, "label": null, "meta": {"code": 200}, "records": encode(&zlib)});
        let page = parse(&root).unwrap();
        assert!(!page.unfinished);
        // Нульової тривалості запис відкидається.
        assert_eq!(
            page.records,
            vec![Record {
                begin: RecTime::parse("2026-12-16T08:40:06").unwrap(),
                end: RecTime::parse("2026-12-16T08:47:56").unwrap(),
                kind: Some(1),
            }]
        );
        assert!(
            parse(&json!({"isFinished": 0, "records": ""}))
                .unwrap()
                .unfinished
        );
        assert!(parse(&json!({"records": [{"B": "вчора"}]})).is_err());
        assert!(parse(&json!({"meta": {"code": 200}})).is_err());
        assert!(parse(&json!({"records": null})).unwrap().records.is_empty());
        let inner = br#"{"files": [{"B": "2026-12-16T01:00:00", "E": "2026-12-16T01:01:00"}]}"#;
        let zlib = miniz_oxide::deflate::compress_to_vec_zlib(inner, 6);
        let page = parse(&json!({"records": encode(&zlib)})).unwrap();
        assert_eq!(page.records.len(), 1);
    }

    #[test]
    fn finds_records_in_any_shape() {
        let list = json!({"data": {"records": [{"a": 1}]}});
        assert!(matches!(find(&list), Some(Found::List(a)) if a.len() == 1));
        let packed = json!({"meta": {"code": 200}, "records": "eJw="});
        assert_eq!(
            find(&packed),
            Some(Found::Packed {
                key: "records",
                text: "eJw="
            })
        );
        assert_eq!(find(&json!({"files": []})), Some(Found::Empty));
        assert_eq!(
            find(&json!({"data": {"fileList": " "}})),
            Some(Found::Empty)
        );
        assert_eq!(find(&json!({"meta": {"code": 200}})), None);
        assert!(matches!(
            find(&json!({"data": [{"b": 2}]})),
            Some(Found::List(_))
        ));
    }
}
