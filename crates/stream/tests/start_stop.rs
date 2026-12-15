//! Багаторазовий запуск і зупинка воркера: без зависань і росту пам'яті.
//! Окремий тестовий файл, щоб інші тести не впливали на RSS процесу.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hikview_stream::{Frame, FrameSlot, Source, SourceConfig};

#[cfg(target_os = "linux")]
fn rss_mb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap()
        / 1024
}

#[test]
fn start_stop_200_times() {
    let path: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "tests",
        "data",
        "smpte-64x48-h265.mp4",
    ]
    .iter()
    .collect();
    let run = |i: u64| {
        let mut cfg = SourceConfig::new(path.to_string_lossy());
        cfg.realtime = false;
        cfg.repeat = true;
        let slot: Arc<FrameSlot<Frame>> = Arc::new(FrameSlot::new());
        let mut source = Source::spawn(cfg, slot, |_| {}).unwrap();
        // Зупинка на різних етапах: під час відкриття, декодування, повтору файлу.
        std::thread::sleep(Duration::from_millis(i % 7));
        let t = Instant::now();
        source.stop();
        assert!(
            t.elapsed() < Duration::from_secs(1),
            "зупинка {i}: {:?}",
            t.elapsed()
        );
        assert!(!source.is_running());
    };
    // Розігрів: перші запуски ініціалізують FFmpeg і алокатор.
    for i in 0..20 {
        run(i);
    }
    #[cfg(target_os = "linux")]
    let before = rss_mb();
    for i in 0..200 {
        run(i);
    }
    #[cfg(target_os = "linux")]
    {
        let after = rss_mb();
        assert!(after <= before + 20, "RSS {before} → {after} МБ");
        eprintln!("RSS {before} → {after} МБ");
    }
}
