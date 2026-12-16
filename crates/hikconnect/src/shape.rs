//! Структура відповіді JSON без значень: щоб звірити реальну відповідь API з розбором,
//! не розкриваючи адрес, серійних номерів і токенів.

use std::collections::BTreeSet;
use std::fmt::Write;

use serde_json::Value;

/// Дерево ключів з типами значень. Значень немає; ключі, що схожі на дані (серійні
/// номери, ідентифікатори з цифрами), замінено на `<ключ>`. Для масиву — кількість
/// елементів і об'єднана структура елементів.
pub fn shape(value: &Value) -> String {
    let mut serials = BTreeSet::new();
    collect_serials(value, &mut serials);
    let mut out = String::new();
    write_shape(value, &serials, 0, &mut out);
    out
}

fn collect_serials(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                if matches!(k.as_str(), "deviceSerial" | "fullSerial" | "subSerial")
                    && let Some(s) = v.as_str()
                {
                    out.insert(s.to_string());
                }
                collect_serials(v, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| collect_serials(v, out)),
        _ => {}
    }
}

/// Ключ схожий на дані, а не на назву поля.
fn data_like(key: &str, serials: &BTreeSet<String>) -> bool {
    serials.contains(key)
        || key.bytes().filter(u8::is_ascii_digit).count() >= 4
        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "число",
        Value::String(_) => "рядок",
        Value::Array(_) => "масив",
        Value::Object(_) => "об'єкт",
    }
}

fn write_shape(v: &Value, serials: &BTreeSet<String>, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    match v {
        Value::Object(m) => {
            // Ключі-дані згортаються в один `<ключ>` з об'єднаною структурою значень.
            let mut fields: Vec<(String, Value)> = Vec::new();
            let mut data_values: Vec<&Value> = Vec::new();
            for (k, v) in m {
                if data_like(k, serials) {
                    data_values.push(v);
                } else {
                    fields.push((k.clone(), v.clone()));
                }
            }
            if !data_values.is_empty() {
                fields.push((
                    format!("<ключ> ×{}", data_values.len()),
                    merge(data_values.into_iter()),
                ));
            }
            for (k, v) in fields {
                let _ = write!(out, "{pad}{k}: {}", kind(&v));
                if let Value::String(s) = &v {
                    let _ = write!(out, " ({} симв.)", s.chars().count());
                }
                if let Value::Array(a) = &v {
                    let _ = write!(out, " ×{}", a.len());
                }
                out.push('\n');
                match &v {
                    Value::Object(_) => write_shape(&v, serials, depth + 1, out),
                    Value::Array(a) if !a.is_empty() => {
                        write_shape(&merge(a.iter()), serials, depth + 1, out)
                    }
                    _ => {}
                }
            }
        }
        Value::Array(a) if !a.is_empty() => write_shape(&merge(a.iter()), serials, depth, out),
        _ => {}
    }
}

/// Об'єднання кількох значень: для об'єктів — усі ключі, що трапились; інакше — перше.
fn merge<'a>(values: impl Iterator<Item = &'a Value>) -> Value {
    let mut first: Option<Value> = None;
    let mut map = serde_json::Map::new();
    for v in values {
        match v {
            Value::Object(m) => {
                for (k, v) in m {
                    map.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            other => {
                first.get_or_insert_with(|| other.clone());
            }
        }
    }
    if map.is_empty() {
        first.unwrap_or(Value::Null)
    } else {
        Value::Object(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hides_values_and_data_keys() {
        let v = json!({
            "meta": {"code": 200},
            "deviceInfos": [{"deviceSerial": "Q12345678", "name": "Склад"},
                            {"deviceSerial": "XYZ", "version": "V4"}],
            "connectionInfos": {"Q12345678": {"netIp": "203.0.113.9"},
                                "XYZ": {"localIp": "10.0.0.1"}}
        });
        let s = shape(&v);
        for secret in ["Q12345678", "XYZ", "203.0.113", "10.0.0.1", "Склад", "V4"] {
            assert!(!s.contains(secret), "{secret} у\n{s}");
        }
        assert!(s.contains("deviceInfos: масив ×2"));
        assert!(s.contains("<ключ> ×2: об'єкт"));
        assert!(s.contains("netIp: рядок (11 симв.)"));
        assert!(s.contains("localIp: рядок"));
        assert!(s.contains("version: рядок"));
    }
}
