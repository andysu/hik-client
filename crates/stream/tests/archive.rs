//! Архівний режим джерела на синтетичному файлі `smpte-64x48-10s-h264.mp4`
//! (64×48, 100 кадрів, 10 к/с, ключовий кадр щосекунди; GStreamer `videotestsrc`, `x264enc`).

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use hikview_core::time::RecTime;
use hikview_stream::{
    Archive, Control, Frame, FrameSlot, Source, SourceConfig, SourceEvent, Speed, Step,
};

fn data() -> String {
    let p: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "tests",
        "data",
        "smpte-64x48-10s-h264.mp4",
    ]
    .iter()
    .collect();
    p.to_string_lossy().into_owned()
}

fn t0() -> RecTime {
    RecTime::parse("2026-12-15T08:00:00").unwrap()
}

fn ms(offset_ms: i64) -> i64 {
    t0().seconds() * 1000 + offset_ms
}

/// Запущене джерело, що збирає час кожного кадру (через колбек слота, без втрат).
struct Run {
    source: Source,
    times: Arc<Mutex<Vec<i64>>>,
    events: mpsc::Receiver<SourceEvent>,
}

fn start(end_offset_s: i64, realtime: bool) -> Run {
    start_at(end_offset_s, realtime, None)
}

fn start_at(end_offset_s: i64, realtime: bool, from: Option<RecTime>) -> Run {
    let mut cfg = SourceConfig::archive(
        data(),
        Archive {
            start: t0(),
            end: t0().add_seconds(end_offset_s),
        },
    );
    cfg.realtime = realtime;
    cfg.archive_from = from;
    let times = Arc::new(Mutex::new(Vec::new()));
    let cell: Arc<OnceLock<Weak<FrameSlot<Frame>>>> = Arc::new(OnceLock::new());
    let slot = {
        let (cell, times) = (Arc::clone(&cell), Arc::clone(&times));
        Arc::new(FrameSlot::with_notify(move || {
            if let Some(slot) = cell.get().and_then(Weak::upgrade)
                && let Some(f) = slot.take()
            {
                times
                    .lock()
                    .unwrap()
                    .push(f.frame.time_ms.expect("час кадру"));
            }
        }))
    };
    let _ = cell.set(Arc::downgrade(&slot));
    let (tx, events) = mpsc::channel();
    let source = Source::spawn(cfg, slot, move |e| {
        let _ = tx.send(e);
    })
    .expect("потік джерела");
    Run {
        source,
        times,
        events,
    }
}

impl Run {
    /// Дочекатися `Ended` (або `Failed`) і повернути час кадрів.
    fn finish(mut self, limit: Duration) -> Vec<i64> {
        let deadline = Instant::now() + limit;
        loop {
            match self.events.recv_timeout(Duration::from_millis(10)) {
                Ok(SourceEvent::Ended) => break,
                Ok(SourceEvent::Failed(e)) => panic!("помилка джерела: {e}"),
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            assert!(Instant::now() < deadline, "джерело не завершилося");
        }
        self.source.stop();
        std::mem::take(&mut *self.times.lock().unwrap())
    }

    fn frames(&self) -> usize {
        self.times.lock().unwrap().len()
    }
}

#[test]
fn time_of_frames_and_end_of_file() {
    let times = start(60, false).finish(Duration::from_secs(20));
    assert_eq!(times.len(), 100);
    assert_eq!(times[0], ms(0));
    assert_eq!(times[99], ms(9900));
    assert!(times.windows(2).all(|w| w[1] - w[0] == 100));
}

#[test]
fn starts_from_given_time() {
    let times = start_at(60, false, Some(t0().add_seconds(6))).finish(Duration::from_secs(20));
    assert_eq!(times.first(), Some(&ms(6000)));
    assert_eq!(times.len(), 40);
}

#[test]
fn stops_at_end_of_period() {
    let times = start(5, false).finish(Duration::from_secs(20));
    assert_eq!(times.first(), Some(&ms(0)));
    assert_eq!(times.last(), Some(&ms(4900)));
}

#[test]
fn seek_skips_to_exact_time() {
    let run = start(60, true);
    // Ключовий кадр — щосекунди; показ має початися рівно з 7 с.
    run.source.send(Control::Seek(t0().add_seconds(7)));
    let times = run.finish(Duration::from_secs(10));
    let after: Vec<_> = times.iter().filter(|&&t| t >= ms(7000)).collect();
    assert_eq!(after.first(), Some(&&ms(7000)));
    assert_eq!(times.last(), Some(&ms(9900)));
    // До перемотки встиг показатися щонайбільше перший кадр.
    assert!(times.len() <= 31, "{}", times.len());
}

#[test]
fn pause_and_resume() {
    let run = start(60, true);
    std::thread::sleep(Duration::from_millis(500));
    run.source.send(Control::Pause);
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        run.source
            .stats()
            .paused
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    let paused_at = run.frames();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(run.frames(), paused_at, "на паузі кадри не йдуть");
    let position = run.source.stats().position().unwrap();
    run.source.send(Control::Resume);
    std::thread::sleep(Duration::from_millis(300));
    assert!(run.frames() > paused_at, "після паузи кадри йдуть");
    // Продовжує з того ж місця, а не з урахуванням часу паузи.
    let times = run.times.lock().unwrap().clone();
    assert_eq!(times[paused_at], position + 100);
    run.source.send(Control::Seek(t0().add_seconds(9)));
    run.finish(Duration::from_secs(10));
}

#[test]
fn half_speed_doubles_time() {
    // Остання секунда файлу: x1 — ~1 с, x0,5 — ~2 с.
    let measure = |speed| {
        let run = start(60, true);
        run.source.send(Control::Speed(speed));
        run.source.send(Control::Seek(t0().add_seconds(8)));
        let started = Instant::now();
        let times = run.finish(Duration::from_secs(10));
        assert_eq!(times.iter().filter(|&&t| t >= ms(8000)).count(), 20);
        started.elapsed()
    };
    let normal = measure(Speed::Normal);
    let half = measure(Speed::Half);
    assert!(normal < Duration::from_millis(2600), "{normal:?}");
    assert!(half > Duration::from_millis(3200), "{half:?}");
}

#[test]
fn speed_set_during_pause_applies_after_resume() {
    let run = start(60, true);
    run.source.send(Control::Seek(t0().add_seconds(8)));
    std::thread::sleep(Duration::from_millis(200));
    run.source.send(Control::Pause);
    std::thread::sleep(Duration::from_millis(200));
    run.source.send(Control::Speed(Speed::Half));
    let resumed = Instant::now();
    run.source.send(Control::Resume);
    run.finish(Duration::from_secs(10));
    // Лишалося ≈1,8 с запису: x1 — ≈1,8 с, x0,5 — ≈3,6 с.
    assert!(
        resumed.elapsed() > Duration::from_millis(2800),
        "{:?}",
        resumed.elapsed()
    );
}

#[test]
fn seek_during_retry_wait_reconnects_at_once() {
    // Порт 1 закритий: кожен сеанс — «немає зв'язку», далі пауза перед повтором.
    let mut cfg = SourceConfig::archive(
        "rtsp://127.0.0.1:1/Streaming/tracks/101/?starttime={start}&endtime={end}",
        Archive {
            start: t0(),
            end: t0().add_seconds(3600),
        },
    );
    cfg.backoff_base = Duration::from_secs(4);
    cfg.backoff_max = Duration::from_secs(8);
    let (tx, events) = mpsc::channel();
    let mut source = Source::spawn(cfg, Arc::new(FrameSlot::new()), move |e| {
        let _ = tx.send(e);
    })
    .expect("потік джерела");
    let next = |want: fn(&SourceEvent) -> bool| loop {
        match events.recv_timeout(Duration::from_secs(10)) {
            Ok(e) if want(&e) => return e,
            Ok(_) => {}
            Err(e) => panic!("подію не отримано: {e}"),
        }
    };
    let SourceEvent::Retrying { delay, .. } = next(|e| matches!(e, SourceEvent::Retrying { .. }))
    else {
        unreachable!()
    };
    assert!(delay >= Duration::from_secs(2), "{delay:?}");
    let sent = Instant::now();
    source.send(Control::Seek(t0().add_seconds(600)));
    next(|e| matches!(e, SourceEvent::Connecting { .. }));
    // Без обробки команд між сеансами повтор був би лише через `delay` (2–4 с).
    assert!(
        sent.elapsed() < Duration::from_millis(500),
        "{:?}",
        sent.elapsed()
    );
    source.stop();
}

/// Крок на паузі: дочекатися нового кадру і повернути його час.
fn step(run: &Run, s: Step) -> i64 {
    let before = run.frames();
    run.source.send(Control::Step(s));
    let deadline = Instant::now() + Duration::from_secs(5);
    while run.frames() == before {
        assert!(Instant::now() < deadline, "крок {s:?} не дав кадру");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    let times = run.times.lock().unwrap();
    assert_eq!(times.len(), before + 1, "крок {s:?} дав рівно один кадр");
    *times.last().unwrap()
}

#[test]
fn steps_by_frame_and_key_frame_on_pause() {
    let run = start(60, true);
    run.source.send(Control::Seek(t0().add_seconds(5)));
    std::thread::sleep(Duration::from_millis(450));
    run.source.send(Control::Pause);
    std::thread::sleep(Duration::from_millis(200));
    let p = *run.times.lock().unwrap().last().unwrap();
    assert!(p > ms(5000) && p % 1000 != 0, "позиція {p}");
    assert_eq!(step(&run, Step::FrameForward), p + 100);
    // Завершений крок видно застосунку (кнопки кроку знову доступні).
    assert_eq!(
        run.source
            .stats()
            .steps
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(step(&run, Step::FrameBack), p);
    assert_eq!(step(&run, Step::FrameBack), p - 100);
    // Ключовий кадр щосекунди: назад — початок поточної секунди, вперед — наступна.
    let key = (p - 100) / 1000 * 1000;
    assert_eq!(step(&run, Step::KeyBack), key);
    assert_eq!(step(&run, Step::KeyForward), key + 1000);
    assert_eq!(step(&run, Step::KeyBack), key);
    // Ключовий 5 с — перший у кеші (перемотка його очистила): далі назад — перемоткою.
    assert_eq!(key, ms(5000));
    assert_eq!(step(&run, Step::KeyBack), ms(4000));
    assert!(
        run.source
            .stats()
            .paused
            .load(std::sync::atomic::Ordering::Relaxed),
        "після кроку — пауза"
    );
    // Продовження — з кадру після показаного.
    let before = run.frames();
    run.source.send(Control::Resume);
    std::thread::sleep(Duration::from_millis(350));
    let times = run.times.lock().unwrap().clone();
    assert!(times.len() > before + 1);
    assert_eq!(times[before], ms(4100));
    run.source.send(Control::Seek(t0().add_seconds(9)));
    run.finish(Duration::from_secs(10));
}

/// Пауза і крок однією пачкою (крок під час відтворення): крок не губиться.
#[test]
fn step_while_playing_pauses_and_steps() {
    let run = start(60, true);
    run.source.send(Control::Seek(t0().add_seconds(5)));
    std::thread::sleep(Duration::from_millis(450));
    let before = run.frames();
    run.source.send(Control::Pause);
    run.source.send(Control::Step(Step::KeyBack));
    let deadline = Instant::now() + Duration::from_secs(5);
    while *run.times.lock().unwrap().last().unwrap() != ms(5000) {
        assert!(Instant::now() < deadline, "ключовий кадр 5 с не показано");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(run.frames() > before);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        *run.times.lock().unwrap().last().unwrap(),
        ms(5000),
        "після кроку — пауза"
    );
    run.source.send(Control::Seek(t0().add_seconds(9)));
    run.source.send(Control::Resume);
    run.finish(Duration::from_secs(10));
}

/// Крок назад за межі кешу (перевідкриття з паузою після кадру), одразу перемотка:
/// після неї відтворення йде, а не стає на паузу.
#[test]
fn seek_after_step_reopen_keeps_playing() {
    let run = start(60, true);
    run.source.send(Control::Seek(t0().add_seconds(5)));
    std::thread::sleep(Duration::from_millis(250));
    run.source.send(Control::Pause);
    run.source.send(Control::Step(Step::KeyBack));
    run.source.send(Control::Step(Step::KeyBack));
    run.source.send(Control::Seek(t0().add_seconds(7)));
    let deadline = Instant::now() + Duration::from_secs(5);
    while run
        .times
        .lock()
        .unwrap()
        .last()
        .is_none_or(|&t| t < ms(7000))
    {
        assert!(Instant::now() < deadline, "перемотка на 7 с не відбулась");
        std::thread::sleep(Duration::from_millis(10));
    }
    let n = run.frames();
    std::thread::sleep(Duration::from_millis(600));
    assert!(run.frames() > n + 2, "після перемотки відтворення стоїть");
    assert!(
        !run.source
            .stats()
            .paused
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    run.finish(Duration::from_secs(10));
}
