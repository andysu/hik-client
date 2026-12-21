//! Перепідключення воркера. Обрив імітує файл, поданий як живе джерело: кінець файлу
//! для живого джерела означає закрите з'єднання.

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hikview_stream::{Frame, FrameSlot, Source, SourceConfig, SourceEvent, StreamError};

fn data(name: &str) -> String {
    let p: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "data", name]
        .iter()
        .collect();
    p.to_string_lossy().into_owned()
}

type Events = Arc<Mutex<Vec<SourceEvent>>>;

fn spawn(cfg: SourceConfig) -> (Source, Events) {
    let events: Events = Arc::default();
    let sink = Arc::clone(&events);
    let slot: Arc<FrameSlot<Frame>> = Arc::new(FrameSlot::new());
    let source = Source::spawn(cfg, slot, move |e| sink.lock().unwrap().push(e)).unwrap();
    (source, events)
}

/// Чекати, поки події задовольнять умову (не довше 20 с).
fn wait_for(events: &Events, what: &str, cond: impl Fn(&[SourceEvent]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !cond(&events.lock().unwrap()) {
        assert!(
            Instant::now() < deadline,
            "не дочекалися: {what}; події: {:?}",
            events.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn count(events: &[SourceEvent], f: impl Fn(&SourceEvent) -> bool) -> usize {
    events.iter().filter(|e| f(e)).count()
}

#[test]
fn reconnects_after_stream_closes() {
    let mut cfg = SourceConfig::new(data("smpte-64x48-h264.mp4"));
    cfg.live = true;
    cfg.reconnect = true;
    cfg.realtime = false;
    cfg.backoff_base = Duration::from_millis(20);
    cfg.backoff_max = Duration::from_millis(100);
    let (mut source, events) = spawn(cfg);
    // Чекаємо на кадри третього сеансу, а не на його відкриття: інакше зупинка може
    // прийти раніше за перший кадр.
    wait_for(&events, "три робочі сеанси", |e| {
        count(e, |e| *e == SourceEvent::Running) >= 3
    });
    source.stop();

    let events = events.lock().unwrap();
    let retries: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            SourceEvent::Retrying { error, attempt, .. } => Some((error.clone(), *attempt)),
            _ => None,
        })
        .collect();
    assert!(retries.len() >= 2, "{events:?}");
    // Кожен сеанс дав кадри, тож лічильник спроб скидався: спроба завжди перша.
    for (error, attempt) in &retries {
        assert_eq!((error, *attempt), (&StreamError::Closed, 1));
    }
    assert!(count(&events, |e| *e == SourceEvent::Running) >= 3);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, SourceEvent::Failed(_) | SourceEvent::Ended))
    );
    let stats = source.stats();
    // Живе джерело при обриві не дочитує кадри із затримки декодера, тож сеанс дає не всі
    // 10 кадрів файлу; кадри мають іти в кожному сеансі.
    let opened = count(&events, |e| matches!(e, SourceEvent::Opened(_))) as u64;
    assert!(stats.frames.load(std::sync::atomic::Ordering::Relaxed) >= opened);
    assert!(stats.reconnects.load(std::sync::atomic::Ordering::Relaxed) >= 2);
}

#[test]
fn backoff_grows_on_refused_connection_and_stop_interrupts_it() {
    // Вільний порт, на якому ніхто не слухає: підключення відхиляється.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut cfg = SourceConfig::new(format!("rtsp://127.0.0.1:{port}/Streaming/Channels/102"));
    cfg.timeout = Duration::from_secs(2);
    cfg.backoff_base = Duration::from_millis(40);
    cfg.backoff_max = Duration::from_millis(160);
    assert!(cfg.live && cfg.reconnect);
    let (mut source, events) = spawn(cfg);
    wait_for(&events, "чотири повтори", |e| {
        count(e, |e| matches!(e, SourceEvent::Retrying { .. })) >= 4
    });

    {
        let events = events.lock().unwrap();
        let retries: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                SourceEvent::Retrying {
                    error,
                    attempt,
                    delay,
                } => Some((error.clone(), *attempt, *delay)),
                _ => None,
            })
            .collect();
        for (i, (error, attempt, delay)) in retries.iter().take(4).enumerate() {
            // Windows повторює спробу з'єднання із закритим портом, тож FFmpeg за `timeout`
            // повідомляє таймаут (ETIMEDOUT), а не відмову; обидві помилки повторюються.
            let refused = matches!(error, StreamError::Network(_))
                || (cfg!(windows) && matches!(error, StreamError::Timeout(_)));
            assert!(refused, "{error:?}");
            assert_eq!(*attempt, i as u32 + 1);
            // Межа спроби n: min(160, 40·2ⁿ⁻¹) мс; пауза — від половини межі до межі.
            let cap = Duration::from_millis((40u64 << i).min(160));
            assert!(
                *delay >= cap / 2 && *delay <= cap,
                "спроба {attempt}: {delay:?}"
            );
        }
        let connecting: Vec<u32> = events
            .iter()
            .filter_map(|e| match e {
                SourceEvent::Connecting { attempt } => Some(*attempt),
                _ => None,
            })
            .collect();
        assert_eq!(&connecting[..4], [1, 2, 3, 4]);
    }

    let t = Instant::now();
    source.stop();
    assert!(
        t.elapsed() < Duration::from_millis(500),
        "зупинка {:?}",
        t.elapsed()
    );
}

#[test]
fn no_retry_for_errors_retry_cannot_fix() {
    let mut cfg = SourceConfig::new(data("немає.mp4"));
    cfg.live = true;
    cfg.reconnect = true;
    let (mut source, events) = spawn(cfg);
    wait_for(&events, "Failed", |e| {
        e.iter().any(|e| matches!(e, SourceEvent::Failed(_)))
    });
    std::thread::sleep(Duration::from_millis(100));
    assert!(!source.is_running());
    source.stop();
    assert_eq!(
        *events.lock().unwrap(),
        [
            SourceEvent::Connecting { attempt: 1 },
            SourceEvent::Failed(StreamError::NotFound)
        ]
    );
}

#[test]
fn watchdog_reconnects_when_no_frames() {
    // Нульовий watchdog спрацьовує одразу після відкриття, ще до першого кадру.
    let mut cfg = SourceConfig::new(data("smpte-64x48-h264.mp4"));
    cfg.live = true;
    cfg.reconnect = true;
    cfg.watchdog = Duration::ZERO;
    cfg.backoff_base = Duration::from_millis(10);
    cfg.backoff_max = Duration::from_millis(20);
    let (mut source, events) = spawn(cfg);
    wait_for(&events, "два повтори", |e| {
        count(e, |e| matches!(e, SourceEvent::Retrying { .. })) >= 2
    });
    source.stop();
    let events = events.lock().unwrap();
    assert!(
        events.iter().all(|e| !matches!(
            e,
            SourceEvent::Retrying { error, .. } if *error != StreamError::NoFrames(Duration::ZERO)
        )),
        "{events:?}"
    );
    assert!(!events.contains(&SourceEvent::Running), "{events:?}");
}

#[test]
fn not_found_is_retried_after_a_working_session() {
    // Копія файлу, яку тест прибирає і повертає: «канал зник і з'явився знову».
    let dir = std::env::temp_dir().join(format!("hikview-worker-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("ch.mp4");
    std::fs::copy(data("smpte-64x48-h264.mp4"), &file).unwrap();

    let mut cfg = SourceConfig::new(file.to_string_lossy());
    cfg.live = true;
    cfg.reconnect = true;
    cfg.realtime = false;
    cfg.backoff_base = Duration::from_millis(20);
    cfg.backoff_max = Duration::from_millis(40);
    let (mut source, events) = spawn(cfg);
    wait_for(&events, "перший кадр", |e| {
        e.contains(&SourceEvent::Running)
    });
    std::fs::remove_file(&file).unwrap();
    wait_for(&events, "повтор після NotFound", |e| {
        e.iter().any(|e| {
            matches!(
                e,
                SourceEvent::Retrying {
                    error: StreamError::NotFound,
                    ..
                }
            )
        })
    });
    let before = count(&events.lock().unwrap(), |e| *e == SourceEvent::Running);
    std::fs::copy(data("smpte-64x48-h264.mp4"), &file).unwrap();
    wait_for(&events, "відновлення", |e| {
        count(e, |e| *e == SourceEvent::Running) > before
    });
    source.stop();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SourceEvent::Failed(_))),
        "{:?}",
        events.lock().unwrap()
    );
}
