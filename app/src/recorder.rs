//! Опитування реєстратора через ISAPI перед запуском: модель, назви і список каналів.

use hikview_core::lang::tr;
use hikview_core::trf;
use std::collections::HashMap;

use hikview_isapi::{Channel, Client, Config, IsapiError};

use crate::args::{Args, MAX_SOURCES, Recorder};

/// Опитати реєстратор і оновити джерела. Помилки ISAPI не фатальні: застосунок
/// працює далі з каналами з командного рядка. Повертає помилку deviceInfo (перший запит:
/// недоступний хост, невірний пароль), щоб екран пристроїв міг її показати.
pub fn query(args: &mut Args, password: Option<&str>) -> Result<String, IsapiError> {
    let Some(rec) = args.recorder.clone().filter(|r| r.isapi) else {
        return Ok(String::new());
    };
    let Some(user) = rec.user.clone() else {
        tracing::warn!("ISAPI: не вказано --user, назви і список каналів не отримано");
        return Ok(String::new());
    };
    // Без пароля вхід гарантовано невдалий, а невдалі спроби наближають блокування користувача.
    let Some(password) = password else {
        tracing::warn!("ISAPI: HIK_PASS не задано, назви і список каналів не отримано");
        return Ok(String::new());
    };
    let mut cfg = Config::new(rec.host.clone(), user, password);
    cfg.port = rec.isapi_port;
    cfg.https = rec.https;
    cfg.accept_invalid_certs = rec.insecure_tls;
    cfg.timeout = args.timeout;
    if rec.insecure_tls {
        tracing::warn!("увага: ISAPI без перевірки сертифіката (--insecure-tls)");
    }
    let client = match Client::new(cfg) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("ISAPI недоступний: {e}");
            return Err(e);
        }
    };
    // Спершу deviceInfo: невірний пароль чи недоступний хост — більше запитів не робимо.
    let info = match client.device_info() {
        Ok(info) => info,
        Err(e) => {
            tracing::warn!(
                "ISAPI недоступний ({}): {e}; канали — з командного рядка",
                client.base_url()
            );
            return Err(e);
        }
    };
    tracing::info!(
        "ISAPI: {} {}, прошивка {}, {}",
        info.device_type.as_deref().unwrap_or("пристрій"),
        info.model.as_deref().unwrap_or("модель невідома"),
        info.firmware_version.as_deref().unwrap_or("невідома"),
        client
            .auth_scheme()
            .unwrap_or_else(|| "без автентифікації".into())
    );
    let mut summary = describe(&info);
    match client.channels() {
        Ok(found) => {
            summary.push_str(&trf!(", каналів {}", ", {} channels", found.channels.len()));
            tracing::info!(
                "ISAPI: каналів {} ({})",
                found.channels.len(),
                found.sources.join(", ")
            );
            for line in apply_channels(args, &rec, &found.channels) {
                tracing::info!("{line}");
            }
        }
        Err(e) => {
            tracing::warn!("ISAPI: список каналів не отримано: {e}; канали — з командного рядка")
        }
    }
    Ok(summary)
}

/// Короткий опис пристрою для списку пристроїв: тип, модель, прошивка.
pub fn describe(info: &hikview_isapi::DeviceInfo) -> String {
    trf!(
        "{} {}, прошивка {}",
        "{} {}, firmware {}",
        info.device_type
            .as_deref()
            .unwrap_or(tr("пристрій", "device")),
        info.model
            .as_deref()
            .unwrap_or(tr("модель невідома", "unknown model")),
        info.firmware_version
            .as_deref()
            .unwrap_or(tr("невідома", "unknown")),
    )
}

/// Перебудувати джерела за каналами з ISAPI. Повертає рядки для журналу.
pub fn apply_channels(args: &mut Args, rec: &Recorder, channels: &[Channel]) -> Vec<String> {
    let mut log = Vec::new();
    let by_id: HashMap<u32, &Channel> = channels.iter().map(|c| (c.id, c)).collect();
    let ids: Vec<u32> = if rec.auto_channels {
        let enabled: Vec<u32> = channels
            .iter()
            .filter(|c| c.enabled)
            .map(|c| c.id)
            .collect();
        let disabled: Vec<String> = channels
            .iter()
            .filter(|c| !c.enabled)
            .map(|c| c.id.to_string())
            .collect();
        if !disabled.is_empty() {
            log.push(format!(
                "вимкнені на реєстраторі канали пропущено: {}",
                disabled.join(", ")
            ));
        }
        if enabled.is_empty() {
            log.push("на реєстраторі немає увімкнених каналів; показується канал 1".into());
            rec.channels.clone()
        } else {
            if enabled.len() > MAX_SOURCES {
                log.push(format!(
                    "каналів {}, у сітці показано перші {MAX_SOURCES}; решту задайте --channels",
                    enabled.len()
                ));
            }
            enabled.into_iter().take(MAX_SOURCES).collect()
        }
    } else {
        for n in &rec.channels {
            if !by_id.contains_key(n) {
                log.push(format!(
                    "канал {n} у списку каналів реєстратора не знайдено"
                ));
            }
        }
        rec.channels.clone()
    };
    args.sources = ids
        .into_iter()
        .map(|n| {
            let label = by_id
                .get(&n)
                .map_or_else(|| trf!("Канал {n}", "Channel {n}"), |c| c.label());
            rec.spec(n, label)
        })
        .collect();
    log
}

#[cfg(test)]
mod tests {
    use hikview_isapi::ChannelKind;

    use super::*;
    use crate::args::{Parsed, parse};

    fn args(list: &[&str]) -> Args {
        match parse(list.iter().map(|s| s.to_string())).unwrap() {
            Parsed::Run(a) => *a,
            Parsed::Help => unreachable!(),
        }
    }

    fn ch(id: u32, name: Option<&str>, enabled: bool) -> Channel {
        Channel {
            id,
            name: name.map(str::to_string),
            kind: ChannelKind::Ip,
            enabled,
            online: Some(true),
        }
    }

    #[test]
    fn auto_channels_take_enabled_with_names() {
        let mut a = args(&["--host", "h", "--user", "u"]);
        let rec = a.recorder.clone().unwrap();
        let log = apply_channels(
            &mut a,
            &rec,
            &[
                ch(1, Some("Двір"), true),
                ch(2, None, false),
                ch(5, None, true),
            ],
        );
        let labels: Vec<_> = a.sources.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Двір", "Канал 5"]);
        assert_eq!(a.sources[1].source, "rtsp://u@h:554/Streaming/Channels/502");
        assert_eq!(
            a.sources[1].main.as_deref(),
            Some("rtsp://u@h:554/Streaming/Channels/501")
        );
        assert_eq!(log, ["вимкнені на реєстраторі канали пропущено: 2"]);
    }

    #[test]
    fn explicit_channels_get_names_and_stay() {
        let mut a = args(&["--host", "h", "--channels", "2,7"]);
        let rec = a.recorder.clone().unwrap();
        let log = apply_channels(&mut a, &rec, &[ch(2, Some("Ворота"), true)]);
        let labels: Vec<_> = a.sources.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Ворота", "Канал 7"]);
        assert_eq!(log, ["канал 7 у списку каналів реєстратора не знайдено"]);
    }

    #[test]
    fn auto_channels_capped_and_fallback() {
        let mut a = args(&["--host", "h"]);
        let rec = a.recorder.clone().unwrap();
        let many: Vec<_> = (1..=40).map(|i| ch(i, None, true)).collect();
        let log = apply_channels(&mut a, &rec, &many);
        assert_eq!(a.sources.len(), MAX_SOURCES);
        assert_eq!(log.len(), 1);

        let mut a = args(&["--host", "h"]);
        apply_channels(&mut a, &rec, &[ch(1, None, false)]);
        assert_eq!(a.sources.len(), 1);
        assert_eq!(a.sources[0].label, "Канал 1");
    }
}
