//! Джерело кадрів на синтетичних файлах `tests/data` (таблиця кольорових смуг
//! 64×48, 10 кадрів, 10 к/с, ключовий кадр кожні 5 кадрів; зроблено GStreamer `videotestsrc`).

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hikview_stream::{
    ColorRange, Frame, FrameSlot, PixelFormat, Source, SourceConfig, SourceEvent, StreamError,
};

fn data(name: &str) -> String {
    let p: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "data", name]
        .iter()
        .collect();
    p.to_string_lossy().into_owned()
}

/// Запустити джерело і зібрати кадри та події до завершення. Слот опитується щомілісекунди,
/// тож при темпі 10 к/с жоден кадр не губиться.
fn run(config: SourceConfig) -> (Vec<Frame>, Vec<SourceEvent>) {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let slot: Arc<FrameSlot<Frame>> = Arc::new(FrameSlot::new());
    let (tx, rx) = mpsc::channel();
    let mut source = Source::spawn(config, Arc::clone(&slot), move |e| {
        let _ = tx.send(e);
    })
    .expect("потік джерела");
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(f) = slot.take() {
            frames.lock().unwrap().push(f.frame.clone());
        }
        match rx.recv_timeout(Duration::from_millis(1)) {
            Ok(e) => {
                let end = matches!(e, SourceEvent::Ended | SourceEvent::Failed(_));
                events.push(e);
                if end {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        assert!(Instant::now() < deadline, "джерело не завершилося");
    }
    source.stop();
    if let Some(f) = slot.take() {
        frames.lock().unwrap().push(f.frame.clone());
    }
    let frames = std::mem::take(&mut *frames.lock().unwrap());
    (frames, events)
}

fn check_file(name: &str, codec: &str) {
    let mut cfg = SourceConfig::new(data(name));
    // Темп 10 к/с, щоб споживач у тесті встигав забирати кожен кадр.
    assert!(
        cfg.realtime,
        "файл відтворюється в темпі запису за замовчуванням"
    );
    cfg.realtime = true;
    let started = Instant::now();
    let (frames, events) = run(cfg);
    let elapsed = started.elapsed();

    assert_eq!(events[0], SourceEvent::Connecting { attempt: 1 });
    match &events[1] {
        SourceEvent::Opened(info) => {
            assert_eq!((info.width, info.height), (64, 48));
            assert_eq!(info.codec, codec);
            assert_eq!(info.hw_device, None);
        }
        other => panic!("друга подія {other:?}"),
    }
    assert_eq!(events[2], SourceEvent::Running);
    assert_eq!(events.last(), Some(&SourceEvent::Ended));
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!(frames.len(), 10, "{name}: кадрів");
    // 10 кадрів по 0,1 с: від першого до останнього 0,9 с.
    assert!(
        elapsed >= Duration::from_millis(850),
        "{name}: темп {elapsed:?}"
    );
    for (i, f) in frames.iter().enumerate() {
        assert_eq!(f.validate(), Ok(()));
        assert_eq!(f.format, PixelFormat::I420);
        assert_eq!(f.range, ColorRange::Limited);
        assert_eq!(f.key, i % 5 == 0, "{name}: ключовий кадр {i}");
    }
    let pts: Vec<_> = frames.iter().map(|f| f.pts.unwrap()).collect();
    assert!(
        pts.windows(2).all(|w| w[1] > w[0]),
        "{name}: час кадрів росте"
    );
    // Верхній лівий кут таблиці смуг `videotestsrc` — біла смуга: Y = 235 в обмеженому діапазоні.
    let y = frames[0].planes[0].data[0];
    assert!((230..=235).contains(&y), "{name}: Y білої смуги {y}");
}

#[test]
fn decodes_h264_file() {
    check_file("smpte-64x48-h264.mp4", "h264");
}

#[test]
fn decodes_h265_file() {
    check_file("smpte-64x48-h265.mp4", "hevc");
}

#[test]
fn repeat_and_stop() {
    let slot: Arc<FrameSlot<Frame>> = Arc::new(FrameSlot::new());
    let (tx, rx) = mpsc::channel();
    let mut cfg = SourceConfig::new(data("smpte-64x48-h264.mp4"));
    cfg.realtime = false;
    cfg.repeat = true;
    let mut source = Source::spawn(cfg, Arc::clone(&slot), move |e| {
        let _ = tx.send(e);
    })
    .unwrap();
    // Без темпу файл прокручується по колу, поки не наберемо кадрів на кілька проходів.
    let deadline = Instant::now() + Duration::from_secs(20);
    while source
        .stats()
        .frames
        .load(std::sync::atomic::Ordering::Relaxed)
        < 35
    {
        assert!(
            source.is_running(),
            "джерело зупинилося: {:?}",
            rx.try_iter().collect::<Vec<_>>()
        );
        assert!(Instant::now() < deadline, "мало кадрів");
        std::thread::sleep(Duration::from_millis(5));
    }
    let t = Instant::now();
    source.stop();
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "зупинка {:?}",
        t.elapsed()
    );
    assert!(!source.is_running());
    let events: Vec<_> = rx.try_iter().collect();
    assert!(matches!(events[1], SourceEvent::Opened(_)), "{events:?}");
    assert!(!events.contains(&SourceEvent::Ended), "{events:?}");
}

#[test]
fn missing_file_is_an_error() {
    let (frames, events) = run(SourceConfig::new(data("немає.mp4")));
    assert!(frames.is_empty());
    assert_eq!(
        events,
        [
            SourceEvent::Connecting { attempt: 1 },
            SourceEvent::Failed(StreamError::NotFound)
        ]
    );
}
