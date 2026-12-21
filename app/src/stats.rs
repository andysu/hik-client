//! Показники процесу для довгих тестів (Фаза 12.7): раз на [`period`] у журнал іде
//! рядок «стан: …» з пам'яттю, дескрипторами, потоками ОС і лічильниками потоків
//! камер. `scripts/soak-report.sh` зводить ці рядки в таблицю.

use std::time::Duration;

/// Типовий період запису.
const DEFAULT: Duration = Duration::from_secs(600);

/// Період з `HIKVIEW_STATS` (секунди, не менше 10) — щоб перевірити звіт, не чекаючи
/// 10 хв; інакше [`DEFAULT`].
pub fn period() -> Duration {
    parse_period(std::env::var("HIKVIEW_STATS").ok().as_deref())
}

fn parse_period(v: Option<&str>) -> Duration {
    v.and_then(|s| s.trim().parse::<u64>().ok())
        .map_or(DEFAULT, |s| Duration::from_secs(s.max(10)))
}

/// Показники процесу; `None` — на цій ОС не відомо.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Process {
    pub rss_kb: Option<u64>,
    pub fds: Option<u64>,
    pub threads: Option<u64>,
}

impl Process {
    pub fn read() -> Self {
        let mut p = platform();
        // Відкриті дескриптори — записи в `/dev/fd` (Linux, macOS); сам перелік відкриває
        // один дескриптор, його не рахуємо.
        p.fds = std::fs::read_dir(if cfg!(target_os = "linux") {
            "/proc/self/fd"
        } else {
            "/dev/fd"
        })
        .ok()
        .map(|d| (d.count() as u64).saturating_sub(1));
        p
    }
}

#[cfg(target_os = "linux")]
fn platform() -> Process {
    std::fs::read_to_string("/proc/self/status")
        .map(|t| parse_status(&t))
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn platform() -> Process {
    // SAFETY: `proc_pidinfo` заповнює передану структуру не більше ніж на її розмір.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(
            std::process::id() as libc::c_int,
            libc::PROC_PIDTASKINFO,
            0,
            (&mut info as *mut libc::proc_taskinfo).cast(),
            size,
        )
    };
    if got != size {
        return Process::default();
    }
    Process {
        rss_kb: Some(info.pti_resident_size / 1024),
        fds: None,
        threads: Some(info.pti_threadnum as u64),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform() -> Process {
    Process::default()
}

/// `VmRSS` і `Threads` з `/proc/self/status`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_status(text: &str) -> Process {
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse().ok())
    };
    Process {
        rss_kb: field("VmRSS:"),
        fds: None,
        threads: field("Threads:"),
    }
}

/// Лічильники потоків камер для рядка стану.
pub struct Feeds {
    pub running: usize,
    pub total: usize,
    pub reconnects: u64,
    pub frames: u64,
}

/// Рядок журналу. Формат читає `scripts/soak-report.sh`: міняти разом.
pub fn line(p: &Process, f: &Feeds) -> String {
    let opt = |v: Option<u64>| v.map_or_else(|| "?".into(), |v| v.to_string());
    format!(
        "стан: пам'ять {} МБ, дескрипторів {}, потоків {}, камер працює {} з {}, перепідключень {}, кадрів {}",
        opt(p.rss_kb.map(|k| k / 1024)),
        opt(p.fds),
        opt(p.threads),
        f.running,
        f.total,
        f.reconnects,
        f.frames
    )
}

/// Фоновий таймер: `tick` раз на період; `false` — більше нікому слухати.
pub fn spawn(tick: impl Fn() -> bool + Send + 'static) {
    let period = period();
    let spawned = std::thread::Builder::new()
        .name("hikview-stats".into())
        .spawn(move || {
            loop {
                std::thread::sleep(period);
                if !tick() {
                    return;
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("показники процесу не записуються: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_fields() {
        let t = "Name:\thikview\nVmPeak:\t  900000 kB\nVmRSS:\t  204800 kB\nThreads:\t37\n";
        assert_eq!(
            parse_status(t),
            Process {
                rss_kb: Some(204_800),
                fds: None,
                threads: Some(37)
            }
        );
    }

    #[test]
    fn period_from_env() {
        assert_eq!(parse_period(None), DEFAULT);
        assert_eq!(parse_period(Some("60")), Duration::from_secs(60));
        assert_eq!(parse_period(Some("1")), Duration::from_secs(10));
        assert_eq!(parse_period(Some("x")), DEFAULT);
    }

    #[test]
    fn line_format_for_report_script() {
        let p = Process {
            rss_kb: Some(204_800),
            fds: Some(41),
            threads: None,
        };
        let f = Feeds {
            running: 15,
            total: 16,
            reconnects: 3,
            frames: 1234,
        };
        assert_eq!(
            line(&p, &f),
            "стан: пам'ять 200 МБ, дескрипторів 41, потоків ?, камер працює 15 з 16, перепідключень 3, кадрів 1234"
        );
    }

    #[test]
    fn reads_own_process() {
        let p = Process::read();
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            assert!(p.rss_kb.is_some_and(|k| k > 0), "{p:?}");
            assert!(p.threads.is_some_and(|t| t >= 1), "{p:?}");
            assert!(p.fds.is_some_and(|n| n >= 3), "{p:?}");
        }
    }
}
