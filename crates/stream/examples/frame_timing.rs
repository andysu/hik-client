//! Інтервали між кадрами, які джерело кладе в слот: чи приходять кадри рівно, чи пачками.
//!
//! Запуск (пароль через HIK_PASS, у URL лише користувач):
//!   cargo run --release -p hikview-stream --example frame_timing -- \
//!     rtsp://USER@IP:554/Streaming/Channels/101 [--hwaccel vaapi] [--seconds 20]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hikview_core::rtsp;
use hikview_stream::{Frame, FrameSlot, Source, SourceConfig};

fn main() {
    let mut url = None;
    let mut hwaccel = None;
    let mut seconds = 20u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--hwaccel" => hwaccel = args.next(),
            "--seconds" => seconds = args.next().and_then(|v| v.parse().ok()).unwrap_or(20),
            _ => url = Some(a),
        }
    }
    let Some(url) = url else {
        eprintln!("використання: frame_timing <URL або файл> [--hwaccel NAME] [--seconds N]");
        std::process::exit(1);
    };
    let url = match std::env::var("HIK_PASS") {
        Ok(p) if !p.is_empty() => rtsp::with_password(&url, &p),
        _ => url,
    };
    println!("джерело: {}", rtsp::mask_url(&url));

    let times = Arc::new(Mutex::new(Vec::<Instant>::with_capacity(4096)));
    let slot: Arc<FrameSlot<Frame>> = {
        let times = Arc::clone(&times);
        Arc::new(FrameSlot::with_notify(move || {
            times.lock().unwrap().push(Instant::now());
        }))
    };
    let mut cfg = SourceConfig::new(url);
    cfg.hwaccel = hwaccel;
    let mut source =
        Source::spawn(cfg, Arc::clone(&slot), |e| println!("подія: {e:?}")).expect("потік джерела");
    // Споживач забирає кадри, щоб слот не тримав пам'ять.
    let until = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < until && source.is_running() {
        slot.take();
        std::thread::sleep(Duration::from_millis(2));
    }
    source.stop();

    let times = times.lock().unwrap();
    // Перші 2 с відкидаються: на старті декодер обробляє пакети, накопичені під час аналізу потоку.
    let start = times.first().map(|t| *t + Duration::from_secs(2));
    let steady: Vec<Instant> = times
        .iter()
        .copied()
        .filter(|t| start.is_some_and(|s| *t >= s))
        .collect();
    let mut gaps: Vec<f64> = steady
        .windows(2)
        .map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0)
        .collect();
    if gaps.is_empty() {
        println!("кадрів замало: {}", times.len());
        return;
    }
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    gaps.sort_by(f64::total_cmp);
    let pct = |p: f64| gaps[((gaps.len() - 1) as f64 * p) as usize];
    println!(
        "кадрів усього {}, у вимірі {} (без перших 2 с)",
        times.len(),
        steady.len()
    );
    println!(
        "інтервал, мс: середній {mean:.1}, мін {:.1}, p5 {:.1}, медіана {:.1}, p95 {:.1}, макс {:.1}",
        gaps[0],
        pct(0.05),
        pct(0.5),
        pct(0.95),
        gaps[gaps.len() - 1]
    );
    // Межі кошиків, мс: 16,7 — один період оновлення екрана 60 Гц.
    let edges = [5.0, 16.7, 33.3, 66.7, 100.0, f64::INFINITY];
    let mut prev = 0.0;
    let parts: Vec<String> = edges
        .iter()
        .map(|&e| {
            let n = gaps.iter().filter(|g| **g >= prev && **g < e).count();
            let label = if e.is_finite() {
                format!("{prev:.0}–{e:.0}")
            } else {
                format!("≥{prev:.0}")
            };
            prev = e;
            format!(
                "{label}: {n} ({:.0} %)",
                n as f64 * 100.0 / gaps.len() as f64
            )
        })
        .collect();
    println!("розподіл інтервалів, мс: {}", parts.join(", "));
}
