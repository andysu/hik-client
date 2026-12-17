//! Пристрої акаунта у файлі пристроїв: додавання вибраних і оновлення адрес.
//!
//! Пристрій з Hik-Connect у файлі — звичайний запис з `source = "hikconnect"` і серійним
//! номером. Основна адреса — локальна (працює в тій самій мережі), запасна — зовнішня.
//! Повторна синхронізація оновлює лише адреси й порти, які віддав API: назву, логін,
//! HTTPS і налаштування каналів, змінені користувачем, вона не чіпає.

use hikview_core::devices::{self as core, DeviceList, MAX_NAME, Source};

use crate::device::{Address, Device};

/// Підсумок синхронізації.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Ідентифікатори доданих пристроїв.
    pub added: Vec<String>,
    /// Ідентифікатори пристроїв, у яких змінилась адреса чи порти.
    pub updated: Vec<String>,
    /// Ідентифікатори пристроїв з Hik-Connect, яких більше немає в акаунті (лишаються в
    /// списку: видаляє їх користувач).
    pub missing: Vec<String>,
    /// Пристрої, які не додано або не оновлено: немає правильної адреси. Серійні номери
    /// з маскою.
    pub skipped: Vec<String>,
}

/// Логін реєстратора для нових пристроїв: хмара його не віддає.
pub const DEFAULT_USER: &str = "admin";

/// Чи пристрій уже є у файлі (за серійним номером, без урахування регістру).
pub fn find<'a>(list: &'a DeviceList, serial: &str) -> Option<&'a core::Device> {
    list.devices.iter().find(|d| same_serial(d, serial))
}

fn same_serial(d: &core::Device, serial: &str) -> bool {
    d.source == Source::Hikconnect
        && d.serial
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(serial))
}

/// Додати пристрої акаунта з серійними номерами з `add` і оновити адреси всіх уже доданих.
/// `cloud` — повний список акаунта (для `missing`).
pub fn apply(list: &mut DeviceList, cloud: &[Device], add: &[&str]) -> Report {
    let mut report = Report::default();
    for c in cloud {
        let wanted = add.iter().any(|s| s.eq_ignore_ascii_case(&c.serial));
        let local = valid(&c.local);
        let remote = [&c.ddns, &c.net].into_iter().find_map(valid);
        if let Some(i) = list.devices.iter().position(|d| same_serial(d, &c.serial)) {
            let d = &mut list.devices[i];
            let before = d.clone();
            // Без локальної адреси у відповіді (буває, коли пристрій не в мережі) основна
            // лишається як була; зовнішня — запасна.
            match (local, remote) {
                (Some(l), r) => {
                    // Основною була зовнішня (локальної раніше не було): її порти до
                    // локальної не переносяться.
                    if r.is_some_and(|r| r.host.eq_ignore_ascii_case(&d.host)) {
                        d.http_port = None;
                        d.rtsp_port = core::DEFAULT_RTSP_PORT;
                    }
                    set_primary(d, l);
                    set_remote(d, r);
                }
                (None, Some(r)) if r.host.eq_ignore_ascii_case(&d.host) => {
                    set_primary(d, r);
                }
                (None, Some(r)) => set_remote(d, Some(r)),
                (None, None) => {}
            }
            if *d != before {
                if d.check().is_empty() {
                    report.updated.push(d.id.clone());
                } else {
                    *d = before;
                    report.skipped.push(c.masked_serial());
                }
            }
        } else if wanted {
            // Основна — локальна, без неї — зовнішня (запасної тоді немає); без адрес —
            // пристрій додається лише для ретранслятора Hik-Connect.
            let (primary, remote) = match (local, remote) {
                (Some(l), r) => (Some(l), r),
                (None, Some(r)) => (Some(r), None),
                (None, None) => (None, None),
            };
            let id = list.new_id();
            let mut d = core::Device::new(id.clone(), display_name(c), "", DEFAULT_USER);
            d.source = Source::Hikconnect;
            d.serial = Some(c.serial.clone());
            if let Some(p) = primary {
                set_primary(&mut d, p);
            }
            set_remote(&mut d, remote);
            if list.upsert(d).is_ok() {
                report.added.push(id);
            } else {
                report.skipped.push(c.masked_serial());
            }
        }
    }
    report.missing = list
        .devices
        .iter()
        .filter(|d| d.source == Source::Hikconnect)
        .filter(|d| {
            d.serial
                .as_deref()
                .is_none_or(|s| !cloud.iter().any(|c| c.serial.eq_ignore_ascii_case(s)))
        })
        .map(|d| d.id.clone())
        .collect();
    report
}

/// Адреса, якщо вона непорожня і правильна для файлу пристроїв.
fn valid(a: &Address) -> Option<&Address> {
    (!a.is_empty() && core::check_host(&a.host).is_ok()).then_some(a)
}

/// Основна адреса. Порти, яких API не віддав, лишаються як були: основна адреса
/// пристрою не перемикається між локальною і зовнішньою (див. [`apply`]), тож порти
/// належать тому самому виду адреси (наприклад, нова адреса від DHCP).
fn set_primary(d: &mut core::Device, a: &Address) {
    d.host = a.host.clone();
    if a.http_port.is_some() {
        d.http_port = a.http_port;
    }
    if let Some(p) = a.rtsp_port {
        d.rtsp_port = p;
    }
}

/// Запасна адреса; `None` — прибрати. Порти — за тим самим правилом, що й в основної.
fn set_remote(d: &mut core::Device, a: Option<&Address>) {
    let Some(a) = a else {
        d.remote_host = None;
        d.remote_http_port = None;
        d.remote_rtsp_port = None;
        return;
    };
    d.remote_host = Some(a.host.clone());
    if a.http_port.is_some() {
        d.remote_http_port = a.http_port;
    }
    if a.rtsp_port.is_some() {
        d.remote_rtsp_port = a.rtsp_port;
    }
}

/// Назва для списку: з акаунта (без службових символів, до 64 символів) або серійний
/// номер з маскою.
pub fn display_name(c: &Device) -> String {
    let name: String = c
        .name
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_NAME)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        format!("Hik-Connect {}", c.masked_serial())
            .chars()
            .take(MAX_NAME)
            .collect()
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cloud(serial: &str, name: &str, local: &str, net: &str) -> Device {
        Device {
            serial: serial.into(),
            name: name.into(),
            local: Address {
                host: local.into(),
                ..Address::default()
            },
            net: Address {
                host: net.into(),
                ..Address::default()
            },
            ..Device::default()
        }
    }

    #[test]
    fn adds_selected_with_local_and_remote() {
        let mut list = DeviceList::default();
        list.upsert(core::Device::new("d1", "Ручний", "10.0.0.1", "admin"))
            .unwrap();
        let mut a = cloud("SN-A", "Офіс", "10.0.0.5", "203.0.113.7");
        a.net.http_port = Some(3980);
        let b = cloud("SN-B", "", "", "198.51.100.2");
        let c = cloud("SN-C", "Не вибраний", "10.0.0.6", "");
        let r = apply(&mut list, &[a, b, c], &["sn-a", "SN-B"]);
        assert_eq!(r.added, ["d2", "d3"]);
        assert!(r.updated.is_empty() && r.missing.is_empty() && r.skipped.is_empty());

        let d = list.get("d2").unwrap();
        assert_eq!(d.name, "Офіс");
        assert_eq!(d.source, Source::Hikconnect);
        assert_eq!(d.serial.as_deref(), Some("SN-A"));
        assert_eq!((d.host.as_str(), d.user.as_str()), ("10.0.0.5", "admin"));
        assert_eq!(d.remote_host.as_deref(), Some("203.0.113.7"));
        assert_eq!(d.remote_http_port, Some(3980));
        let remote = d.remote().unwrap();
        assert_eq!(
            (remote.host.as_str(), remote.isapi_port()),
            ("203.0.113.7", 3980)
        );

        // Без локальної адреси основною стає зовнішня; назва — серійний номер з маскою.
        let d = list.get("d3").unwrap();
        assert_eq!(d.host, "198.51.100.2");
        assert_eq!(d.remote_host, None);
        assert_eq!(d.name, "Hik-Connect SN-B");
        assert!(list.check().is_ok());
    }

    #[test]
    fn resync_updates_addresses_keeps_user_fields() {
        let mut list = DeviceList::default();
        apply(
            &mut list,
            &[cloud("SN-A", "Офіс", "10.0.0.5", "203.0.113.7")],
            &["SN-A"],
        );
        {
            let d = &mut list.devices[0];
            d.name = "Мій офіс".into();
            d.user = "operator".into();
            d.rtsp_port = 10554;
        }
        let mut a = cloud("SN-A", "Офіс", "10.0.0.8", "203.0.113.9");
        a.local.rtsp_port = None;
        let r = apply(&mut list, &[a.clone()], &[]);
        assert_eq!(r.updated, ["d1"]);
        let d = &list.devices[0];
        assert_eq!((d.name.as_str(), d.user.as_str()), ("Мій офіс", "operator"));
        assert_eq!((d.host.as_str(), d.rtsp_port), ("10.0.0.8", 10554));
        assert_eq!(d.remote_host.as_deref(), Some("203.0.113.9"));
        // Нічого не змінилось — і звіт порожній; повторний `add` не дублює.
        let r = apply(&mut list, &[a], &["SN-A"]);
        assert!(r.updated.is_empty() && r.added.is_empty());
        assert_eq!(list.devices.len(), 1);
    }

    #[test]
    fn missing_skipped_and_bad_addresses() {
        let mut list = DeviceList::default();
        apply(&mut list, &[cloud("SN-A", "A", "10.0.0.5", "")], &["SN-A"]);
        // Пристрій без прямої адреси додається (працює через ретранслятор за серійним номером).
        let r = apply(&mut list, &[cloud("SN-Z", "Z", "", "")], &["SN-Z"]);
        assert_eq!(r.missing, ["d1"]);
        assert_eq!(r.added, ["d2"]);
        let d2 = list.get("d2").unwrap();
        assert_eq!(d2.host, "");
        assert_eq!(d2.serial.as_deref(), Some("SN-Z"));
        // Без серійного номера пристрій пропускається.
        let r = apply(&mut list, &[cloud("", "NoSerial", "", "")], &[""]);
        assert_eq!(r.skipped, [""]);
        // Неправильна адреса з хмари не замінює правильну.
        let r = apply(&mut list, &[cloud("SN-A", "A", "bad host!", "")], &[]);
        assert!(r.updated.is_empty());
        assert_eq!(list.devices[0].host, "10.0.0.5");
    }

    #[test]
    fn bad_remote_does_not_block_device() {
        let mut list = DeviceList::default();
        let mut a = cloud("SN-A", "A", "10.0.0.5", "");
        a.ddns.host = "my_nvr.example.net".into();
        let r = apply(&mut list, &[a.clone()], &["SN-A"]);
        assert_eq!(r.added, ["d1"]);
        assert_eq!(list.devices[0].remote_host, None);
        a.local.host = "10.0.0.9".into();
        let r = apply(&mut list, &[a], &[]);
        assert_eq!(r.updated, ["d1"]);
        assert_eq!(list.devices[0].host, "10.0.0.9");
    }

    #[test]
    fn primary_stays_local_when_cloud_omits_it() {
        let mut list = DeviceList::default();
        let mut a = cloud("SN-A", "A", "10.0.0.5", "203.0.113.7");
        a.local.http_port = Some(8000);
        a.local.rtsp_port = Some(8554);
        apply(&mut list, &[a], &["SN-A"]);
        // Локальної адреси у відповіді немає: основна і її порти лишаються, зовнішня
        // лишається запасною, локальні порти до неї не переходять.
        let mut b = cloud("SN-A", "A", "", "198.51.100.1");
        b.net.http_port = Some(3980);
        let r = apply(&mut list, &[b], &[]);
        assert_eq!(r.updated, ["d1"]);
        let d = &list.devices[0];
        assert_eq!(
            (d.host.as_str(), d.http_port, d.rtsp_port),
            ("10.0.0.5", Some(8000), 8554)
        );
        assert_eq!(
            (
                d.remote_host.as_deref(),
                d.remote_http_port,
                d.remote_rtsp_port
            ),
            (Some("198.51.100.1"), Some(3980), None)
        );
    }

    #[test]
    fn local_appears_after_external_primary() {
        let mut list = DeviceList::default();
        let mut a = cloud("SN-A", "A", "", "203.0.113.7");
        a.net.http_port = Some(3980);
        apply(&mut list, &[a.clone()], &["SN-A"]);
        assert_eq!(list.devices[0].http_port, Some(3980));
        a.local.host = "10.0.0.5".into();
        apply(&mut list, &[a], &[]);
        let d = &list.devices[0];
        assert_eq!(
            (d.host.as_str(), d.http_port, d.rtsp_port),
            ("10.0.0.5", None, 554)
        );
        assert_eq!(
            (d.remote_host.as_deref(), d.remote_http_port),
            (Some("203.0.113.7"), Some(3980))
        );
    }

    #[test]
    fn names_are_cleaned() {
        let c = cloud("ABCDEFGH1234", "  Склад\u{7}  ", "", "");
        assert_eq!(display_name(&c), "Склад");
        let c = cloud("ABCDEFGH1234", "", "", "");
        assert_eq!(display_name(&c), "Hik-Connect ********1234");
        let long = "ж".repeat(100);
        assert_eq!(
            display_name(&cloud("S", &long, "", "")).chars().count(),
            MAX_NAME
        );
    }
}
