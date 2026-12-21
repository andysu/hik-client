//! Діагностика (Фаза 12.6): відомості про систему, GPU і FFmpeg одним текстом — для
//! звіту про помилку. Без паролів, адрес і назв пристроїв.

/// Рядки «назва: значення». `gpu` — опис адаптера відкритого вікна; без вікна
/// (`hikview --diagnose`) перелічуються адаптери, які бачить wgpu.
pub fn lines(gpu: Option<String>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |k: &str, v: String| out.push((k.to_string(), v));
    add("Версія", crate::version_line());
    add("ОС", os());
    if let Some(s) = std::env::var("XDG_SESSION_TYPE")
        .ok()
        .filter(|s| !s.is_empty())
    {
        add("Сеанс", s);
    }
    add(
        "Потоків процесора",
        std::thread::available_parallelism().map_or_else(|_| "невідомо".into(), |n| n.to_string()),
    );
    match gpu {
        Some(g) => add("GPU", g),
        None => {
            let list = adapters();
            if list.is_empty() {
                add("GPU", "адаптерів не знайдено".into());
            }
            for a in list {
                add("GPU", a);
            }
        }
    }
    let hw = hikview_stream::hw::available();
    add(
        "Апаратне декодування FFmpeg",
        if hw.is_empty() {
            "немає".into()
        } else {
            hw.join(", ")
        },
    );
    let missing: Vec<&str> = hikview_stream::ffmpeg_components()
        .into_iter()
        .filter(|(_, ok)| !ok)
        .map(|(n, _)| n)
        .collect();
    add(
        "Складові FFmpeg",
        if missing.is_empty() {
            "усі потрібні є".into()
        } else {
            format!("бракує: {}", missing.join(", "))
        },
    );
    let path = |p: Option<std::path::PathBuf>| {
        p.map_or_else(|| "невідомо".into(), |p| p.display().to_string())
    };
    let devices = hikview_core::devices::default_path();
    add(
        "Стан вікна",
        path(devices.as_deref().map(hikview_core::ui_state::path_near)),
    );
    add("Список пристроїв", path(devices));
    add("Журнал", path(crate::log::dir()));
    out
}

/// Текст для буфера обміну і для `--diagnose`.
pub fn text(gpu: Option<String>) -> String {
    let mut s = String::from("HikView — діагностика\n");
    for (k, v) in lines(gpu) {
        s.push_str(&format!("{k}: {v}\n"));
    }
    s
}

fn adapters() -> Vec<String> {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()))
        .into_iter()
        .map(|a| {
            let i = a.get_info();
            format!(
                "{} ({:?}), backend {:?}, драйвер {} {}",
                i.name, i.device_type, i.backend, i.driver, i.driver_info
            )
        })
        .collect()
}

/// Назва і версія ОС.
fn os() -> String {
    let base = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);
    let pretty = if cfg!(target_os = "macos") {
        std::process::Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|v| format!("macOS {}", v.trim()))
    } else {
        std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|t| os_release_name(&t))
    };
    let kernel = kernel();
    [pretty, Some(base), kernel]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ")
}

/// `PRETTY_NAME` з `/etc/os-release`.
fn os_release_name(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|v| v.trim().trim_matches('"').to_string())
        .filter(|v| !v.is_empty())
}

#[cfg(unix)]
fn kernel() -> Option<String> {
    // SAFETY: `uname` заповнює передану структуру рядками із завершальним нулем.
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return None;
    }
    let field = |f: &[libc::c_char]| {
        let bytes: Vec<u8> = f
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Some(format!("ядро {} {}", field(&u.sysname), field(&u.release)))
}

#[cfg(not(unix))]
fn kernel() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_pretty_name() {
        let t = "NAME=\"Fedora Linux\"\nPRETTY_NAME=\"Fedora Linux 45 (Workstation Edition)\"\nID=fedora\n";
        assert_eq!(
            os_release_name(t).as_deref(),
            Some("Fedora Linux 45 (Workstation Edition)")
        );
        assert_eq!(os_release_name("ID=x\n"), None);
    }

    #[test]
    fn report_has_no_secrets_and_lists_components() {
        let t = text(Some("GPU: тест".into()));
        for k in [
            "Версія:",
            "ОС:",
            "GPU: GPU: тест",
            "Складові FFmpeg:",
            "Журнал:",
        ] {
            assert!(t.contains(k), "{k}\n{t}");
        }
        assert!(!t.contains("://"), "{t}");
        assert!(t.contains("усі потрібні є"), "{t}");
    }
}
