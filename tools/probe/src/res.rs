//! Ресурси процесу: процесорний час, пам'ять, потоки ОС (Фаза 1.4).
//!
//! Враховується лише цей процес. На macOS частина роботи VideoToolbox може виконуватися
//! в окремому системному процесі (`VTDecoderXPCService`), її тут не видно.

use std::time::Duration;

#[derive(Debug, Clone, Copy, Default)]
pub struct Usage {
    /// Процесорний час усіх потоків процесу (user + system).
    pub cpu: Duration,
    /// Поточна резидентна пам'ять, байт.
    pub rss: Option<u64>,
    /// Пікова резидентна пам'ять за весь час роботи, байт.
    pub peak_rss: Option<u64>,
    /// Кількість потоків ОС у процесі.
    pub threads: Option<u64>,
}

pub fn sample() -> Usage {
    let mut usage = Usage::default();
    rusage(&mut usage);
    platform(&mut usage);
    usage
}

/// Завантаження CPU між двома замірами, % одного ядра (як у `top`).
pub fn cpu_percent(before: &Usage, after: &Usage, wall: Duration) -> f64 {
    if wall.is_zero() {
        return 0.0;
    }
    after.cpu.saturating_sub(before.cpu).as_secs_f64() / wall.as_secs_f64() * 100.0
}

pub fn megabytes(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

#[cfg(unix)]
fn rusage(usage: &mut Usage) {
    // SAFETY: rusage — проста структура з чисел, її повністю заповнює ядро.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) } != 0 {
        return;
    }
    usage.cpu = timeval(ru.ru_utime) + timeval(ru.ru_stime);
    let max = u64::try_from(ru.ru_maxrss).unwrap_or(0);
    // Linux повертає кілобайти, macOS — байти.
    usage.peak_rss = Some(if cfg!(target_os = "macos") {
        max
    } else {
        max * 1024
    });
}

#[cfg(not(unix))]
fn rusage(_: &mut Usage) {}

#[cfg(unix)]
fn timeval(t: libc::timeval) -> Duration {
    Duration::from_secs(u64::try_from(t.tv_sec).unwrap_or(0))
        + Duration::from_micros(u64::try_from(t.tv_usec).unwrap_or(0))
}

#[cfg(target_os = "linux")]
fn platform(usage: &mut Usage) {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        parse_proc_status(&status, usage);
    }
}

#[cfg(target_os = "macos")]
fn platform(usage: &mut Usage) {
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    // SAFETY: proc_taskinfo — проста структура з чисел; ядро записує в неї не більше `size` байт.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let written = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTASKINFO,
            0,
            (&mut info as *mut libc::proc_taskinfo).cast(),
            size,
        )
    };
    if written == size {
        usage.rss = Some(info.pti_resident_size);
        usage.threads = u64::try_from(info.pti_threadnum).ok();
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform(_: &mut Usage) {}

/// Розбір `/proc/self/status`: `VmRSS` (кБ) і `Threads`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_proc_status(status: &str, usage: &mut Usage) {
    for line in status.lines() {
        if let Some(v) = line.strip_prefix("VmRSS:") {
            usage.rss = v
                .trim()
                .strip_suffix("kB")
                .and_then(|n| n.trim().parse::<u64>().ok())
                .map(|kb| kb * 1024);
        } else if let Some(v) = line.strip_prefix("Threads:") {
            usage.threads = v.trim().parse().ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_status() {
        let mut u = Usage::default();
        parse_proc_status(
            "Name:\tprobe\nVmPeak:\t  900 kB\nVmRSS:\t   2048 kB\nThreads:\t7\n",
            &mut u,
        );
        assert_eq!(u.rss, Some(2048 * 1024));
        assert_eq!(u.threads, Some(7));
    }

    #[test]
    fn cpu_percent_of_one_core() {
        let a = Usage::default();
        let b = Usage {
            cpu: Duration::from_millis(500),
            ..Usage::default()
        };
        assert!((cpu_percent(&a, &b, Duration::from_secs(2)) - 25.0).abs() < 1e-9);
        assert_eq!(cpu_percent(&a, &b, Duration::ZERO), 0.0);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn samples_this_process() {
        let u = sample();
        assert!(u.threads.is_some_and(|t| t >= 1));
        assert!(u.rss.is_some_and(|r| r > 0));
        assert!(u.peak_rss.is_some_and(|r| r > 0));
    }
}
