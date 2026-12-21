//! Джерело з елементарного потоку H.265 і H.264 (Фази 11.9.3, 11.9.7): NAL з тестового
//! файла подаються через `NalOpener`, як їх віддає ретранслятор Hik-Connect.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ffmpeg_next as ffmpeg;
use hikview_core::time::RecTime;
use hikview_stream::{
    Archive, Control, Frame, FrameSlot, NalCodec, NalInput, NalOpener, NalRange, NalStream,
    NalUnit, Source, SourceConfig, SourceEvent, StreamError,
};

fn data(name: &str) -> String {
    let p: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "data", name]
        .iter()
        .collect();
    p.to_string_lossy().into_owned()
}

/// NAL з файла MP4 (hvcC або avcC): параметри з extradata перед кожним ключовим кадром,
/// як у потоці реєстратора; мітки — PTS у 90 кГц.
fn file_nals(name: &str) -> Vec<NalUnit> {
    hikview_stream::init();
    let mut ictx = ffmpeg::format::input(&data(name)).unwrap();
    let stream = ictx.streams().best(ffmpeg::media::Type::Video).unwrap();
    let index = stream.index();
    let tb = stream.time_base();
    let par = stream.parameters();
    // SAFETY: параметри живі, extradata — буфер довжини extradata_size або null.
    let extra = unsafe {
        let p = par.as_ptr();
        if (*p).extradata.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
        }
    };
    let codec = match par.id() {
        ffmpeg::codec::Id::H264 => NalCodec::H264,
        _ => NalCodec::H265,
    };
    let mut params = Vec::new();
    let take = |pos: &mut usize, params: &mut Vec<Vec<u8>>| {
        let l = usize::from(u16::from_be_bytes([extra[*pos], extra[*pos + 1]]));
        params.push(extra[*pos + 2..*pos + 2 + l].to_vec());
        *pos += 2 + l;
    };
    let len_size = if codec == NalCodec::H264 {
        // avcC: 5 байт заголовка (молодші 2 біти байта 4 — довжина префікса − 1), кількість
        // SPS і SPS, кількість PPS і PPS.
        let mut pos = 6;
        for _ in 0..extra[5] & 0x1F {
            take(&mut pos, &mut params);
        }
        let pps = extra[pos];
        pos += 1;
        for _ in 0..pps {
            take(&mut pos, &mut params);
        }
        usize::from(extra[4] & 3) + 1
    } else {
        // hvcC: 22 байти заголовка (молодші 2 біти байта 21 — довжина префікса − 1), далі
        // масиви NAL параметрів.
        let mut pos = 23;
        for _ in 0..extra[22] {
            let n = u16::from_be_bytes([extra[pos + 1], extra[pos + 2]]);
            pos += 3;
            for _ in 0..n {
                take(&mut pos, &mut params);
            }
        }
        usize::from(extra[21] & 3) + 1
    };
    let mut out = Vec::new();
    for (s, packet) in ictx.packets() {
        if s.index() != index {
            continue;
        }
        let pts = packet.pts().or(packet.dts()).unwrap_or(0);
        let ts =
            u64::try_from(pts * 90_000 * i64::from(tb.numerator()) / i64::from(tb.denominator()))
                .unwrap();
        if packet.is_key() {
            out.extend(params.iter().map(|p| NalUnit {
                data: p.clone(),
                ts,
                codec,
            }));
        }
        let mut d = packet.data().unwrap();
        while d.len() > len_size {
            let l = d[..len_size]
                .iter()
                .fold(0usize, |a, b| (a << 8) | usize::from(*b));
            out.push(NalUnit {
                data: d[len_size..len_size + l].to_vec(),
                ts,
                codec,
            });
            d = &d[len_size + l..];
        }
    }
    out
}

/// Що робить потік, коли NAL закінчилися.
#[derive(Clone, Copy)]
enum AtEnd {
    /// Обрив з'єднання.
    Close,
    /// Мовчання.
    Silent,
    /// Паніка в читанні (помилка програми у воркері, Фаза 12.2).
    Panic,
}

struct FakeStream {
    nals: VecDeque<NalUnit>,
    at_end: AtEnd,
}

impl NalStream for FakeStream {
    fn next(&mut self, until: Instant) -> Result<Option<NalUnit>, StreamError> {
        if let Some(n) = self.nals.pop_front() {
            return Ok(Some(n));
        }
        match self.at_end {
            AtEnd::Close => Err(StreamError::Closed),
            AtEnd::Silent => {
                std::thread::sleep(until.saturating_duration_since(Instant::now()));
                Ok(None)
            }
            AtEnd::Panic => panic!("штучна паніка читання"),
        }
    }
}

struct FakeOpener {
    nals: Vec<NalUnit>,
    at_end: AtEnd,
    refuse: Option<StreamError>,
    opens: AtomicU32,
    /// Відрізки, з якими відкривали потік.
    ranges: Mutex<Vec<Option<NalRange>>>,
}

impl NalOpener for FakeOpener {
    fn open(&self, range: Option<NalRange>) -> Result<Box<dyn NalStream>, StreamError> {
        self.opens.fetch_add(1, Ordering::Relaxed);
        self.ranges.lock().unwrap().push(range);
        if let Some(e) = &self.refuse {
            return Err(e.clone());
        }
        Ok(Box::new(FakeStream {
            nals: self.nals.iter().cloned().collect(),
            at_end: self.at_end,
        }))
    }

    fn describe(&self) -> String {
        "тестовий потік".into()
    }
}

type Events = Arc<Mutex<Vec<SourceEvent>>>;

fn spawn(opener: Arc<FakeOpener>) -> (Source, Events, Arc<FrameSlot<Frame>>) {
    let mut cfg = SourceConfig::nal(NalInput(opener));
    cfg.timeout = Duration::from_millis(300);
    cfg.backoff_base = Duration::from_millis(20);
    cfg.backoff_max = Duration::from_millis(100);
    let events: Events = Arc::default();
    let sink = Arc::clone(&events);
    let slot: Arc<FrameSlot<Frame>> = Arc::new(FrameSlot::new());
    let source = Source::spawn(cfg, Arc::clone(&slot), move |e| {
        sink.lock().unwrap().push(e)
    })
    .unwrap();
    (source, events, slot)
}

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

fn opener(at_end: AtEnd, refuse: Option<StreamError>) -> Arc<FakeOpener> {
    Arc::new(FakeOpener {
        nals: file_nals("smpte-64x48-h265.mp4"),
        at_end,
        refuse,
        opens: AtomicU32::new(0),
        ranges: Mutex::default(),
    })
}

/// NAL файла, повторені `times` разів з наростаючими мітками (довший потік).
fn repeated(nals: Vec<NalUnit>, times: u64) -> Vec<NalUnit> {
    let first = nals.iter().map(|n| n.ts).min().unwrap_or(0);
    let last = nals.iter().map(|n| n.ts).max().unwrap_or(0);
    // Тривалість файла — до мітки останнього кадру плюс один кадр (25 к/с).
    let span = last - first + 3600;
    (0..times)
        .flat_map(|k| {
            nals.iter().map(move |n| NalUnit {
                data: n.data.clone(),
                ts: n.ts + k * span,
                codec: n.codec,
            })
        })
        .collect()
}

#[test]
fn decodes_elementary_h265_and_reconnects_after_close() {
    let o = opener(AtEnd::Close, None);
    let (mut source, events, slot) = spawn(Arc::clone(&o));
    wait_for(&events, "два робочі сеанси", |e| {
        count(e, |e| *e == SourceEvent::Running) >= 2
    });
    // Другий сеанс щойно почався: дочекатися його кадрів.
    let deadline = Instant::now() + Duration::from_secs(10);
    while source.stats().frames.load(Ordering::Relaxed) < 10 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    source.stop();
    let e = events.lock().unwrap().clone();
    let opened = e.iter().find_map(|e| match e {
        SourceEvent::Opened(i) => Some(i.clone()),
        _ => None,
    });
    let opened = opened.expect("Opened");
    assert_eq!(
        (opened.width, opened.height, opened.codec.as_str()),
        (64, 48, "hevc")
    );
    assert!(e.iter().any(|e| matches!(
        e,
        SourceEvent::Retrying {
            error: StreamError::Closed,
            ..
        }
    )));
    assert!(o.opens.load(Ordering::Relaxed) >= 2);
    let frames = source.stats().frames.load(Ordering::Relaxed);
    // У файлі 10 кадрів з B-кадрами. Наприкінці сеансу останній кадр лишається в збиранні,
    // а два — у черзі перестановки декодера (на обриві їх не дочитуємо): до 7 за сеанс.
    assert!(frames >= 2 * 5, "кадрів {frames}");
    assert_eq!(source.stats().decode_errors.load(Ordering::Relaxed), 0);
    let f = slot.take().expect("кадр у слоті");
    assert_eq!((f.frame.width, f.frame.height), (64, 48));
}

#[test]
fn decodes_elementary_h264_and_reopens_when_codec_changes() {
    let h264 = file_nals("smpte-64x48-h264.mp4");
    assert!(h264.iter().all(|n| n.codec == NalCodec::H264));
    let o = Arc::new(FakeOpener {
        nals: h264.clone(),
        at_end: AtEnd::Close,
        refuse: None,
        opens: AtomicU32::new(0),
        ranges: Mutex::default(),
    });
    let (mut source, events, slot) = spawn(Arc::clone(&o));
    wait_for(&events, "робочий сеанс", |e| {
        count(e, |e| *e == SourceEvent::Running) >= 1
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while source.stats().frames.load(Ordering::Relaxed) < 5 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    source.stop();
    let opened = events.lock().unwrap().iter().find_map(|e| match e {
        SourceEvent::Opened(i) => Some(i.clone()),
        _ => None,
    });
    let opened = opened.expect("Opened");
    assert_eq!(
        (opened.width, opened.height, opened.codec.as_str()),
        (64, 48, "h264")
    );
    assert!(source.stats().frames.load(Ordering::Relaxed) >= 5);
    assert_eq!(source.stats().decode_errors.load(Ordering::Relaxed), 0);
    let f = slot.take().expect("кадр у слоті");
    assert_eq!((f.frame.width, f.frame.height), (64, 48));

    // Кодек змінився посеред сеансу (перемкнули кодування на пристрої): новий сеанс.
    let o = Arc::new(FakeOpener {
        nals: [file_nals("smpte-64x48-h265.mp4"), h264].concat(),
        at_end: AtEnd::Silent,
        refuse: None,
        opens: AtomicU32::new(0),
        ranges: Mutex::default(),
    });
    let (mut source, events, _) = spawn(Arc::clone(&o));
    let changed = |e: &SourceEvent| match e {
        SourceEvent::Retrying {
            error: StreamError::Server(m),
            ..
        } => m.contains("кодек"),
        _ => false,
    };
    wait_for(
        &events,
        "повтор після зміни кодека",
        |e| e.iter().any(changed),
    );
    source.stop();
    // Повтор, а не Failed: помилка повторювана.
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SourceEvent::Failed(_)))
    );
}

#[test]
fn silent_stream_times_out_and_retries() {
    let o = opener(AtEnd::Silent, None);
    let (mut source, events, _) = spawn(Arc::clone(&o));
    wait_for(&events, "повтор після мовчання", |e| {
        e.iter().any(|e| {
            matches!(
                e,
                SourceEvent::Retrying {
                    error: StreamError::Timeout(_),
                    ..
                }
            )
        })
    });
    source.stop();
    assert!(count(&events.lock().unwrap(), |e| *e == SourceEvent::Running) >= 1);
}

#[test]
fn refused_open_fails_without_retry() {
    let o = opener(
        AtEnd::Close,
        Some(StreamError::Key("код перевірки не підійшов".into())),
    );
    let (mut source, events, _) = spawn(Arc::clone(&o));
    wait_for(&events, "Failed", |e| {
        e.iter().any(|e| matches!(e, SourceEvent::Failed(_)))
    });
    source.stop();
    assert_eq!(o.opens.load(Ordering::Relaxed), 1);
    let e = events.lock().unwrap();
    assert!(e.contains(&SourceEvent::Failed(StreamError::Key(
        "код перевірки не підійшов".into()
    ))));
    assert!(!StreamError::Refused("x".into()).is_retryable());
}

#[test]
fn archive_reopens_on_seek_and_after_pause() {
    let day = RecTime::parse("2026-12-16").unwrap();
    let at = |s: i64| day.add_seconds(s);
    let o = Arc::new(FakeOpener {
        nals: repeated(file_nals("smpte-64x48-h265.mp4"), 100),
        at_end: AtEnd::Silent,
        refuse: None,
        opens: AtomicU32::new(0),
        ranges: Mutex::default(),
    });
    let mut cfg = SourceConfig::nal(NalInput(Arc::clone(&o) as Arc<dyn NalOpener>));
    cfg.live = false;
    cfg.reconnect = true;
    cfg.archive = Some(Archive {
        start: day,
        end: day.next_day(),
    });
    cfg.archive_from = Some(at(3600));
    cfg.timeout = Duration::from_millis(500);
    let events: Events = Arc::default();
    let sink = Arc::clone(&events);
    let slot: Arc<FrameSlot<Frame>> = Arc::new(FrameSlot::new());
    let mut source = Source::spawn(cfg, Arc::clone(&slot), move |e| {
        sink.lock().unwrap().push(e)
    })
    .unwrap();
    let range = |i: usize| o.ranges.lock().unwrap()[i].expect("відрізок архіву");
    wait_for(&events, "перший кадр", |e| {
        e.contains(&SourceEvent::Running)
    });
    assert_eq!(
        range(0),
        NalRange {
            from: at(3600),
            to: day.next_day()
        }
    );
    let p = source.stats().position().expect("позиція") - at(3600).seconds() * 1000;
    assert!((0..10_000).contains(&p), "позиція +{p} мс від старту");

    // Перемотка — новий запит з нового часу.
    source.send(Control::Seek(at(7200)));
    wait_for(&events, "кадр після перемотки", |e| {
        count(e, |e| *e == SourceEvent::Running) >= 2
    });
    assert_eq!(range(1).from, at(7200));
    // Дочекатися, поки позиція просунеться більше ніж на секунду від цілі перемотки.
    let deadline = Instant::now() + Duration::from_secs(20);
    while source
        .stats()
        .position()
        .is_none_or(|p| p < at(7200).seconds() * 1000 + 1_500)
    {
        assert!(Instant::now() < deadline, "позиція не просувається");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Пауза закриває потік; продовження відкриває з позиції.
    source.send(Control::Pause);
    std::thread::sleep(Duration::from_millis(300));
    let opens = o.opens.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        o.opens.load(Ordering::Relaxed),
        opens,
        "на паузі не відкривати"
    );
    source.send(Control::Resume);
    wait_for(&events, "кадр після паузи", |e| {
        count(e, |e| *e == SourceEvent::Running) >= 3
    });
    let from = range(2).from.seconds() - at(7200).seconds();
    assert!((1..=5).contains(&from), "продовження з +{from} с");
    source.stop();
    assert_eq!(source.stats().decode_errors.load(Ordering::Relaxed), 0);
}

/// Паніка у воркері (Фаза 12.2): джерело не зупиняється, а повідомляє внутрішню помилку
/// і перепідключається, після чого кадри йдуть знову.
#[test]
fn worker_panic_is_reported_and_retried() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let opener = opener(AtEnd::Panic, None);
    let (mut source, events, _slot) = spawn(Arc::clone(&opener));
    wait_for(
        &events,
        "два запуски після паніки",
        |e| count(e, |x| matches!(x, SourceEvent::Running)) >= 2,
    );
    source.stop();
    std::panic::set_hook(previous);
    let e = events.lock().unwrap();
    assert!(
        e.iter().any(|x| matches!(x,
            SourceEvent::Retrying { error: StreamError::Internal(m), .. } if m.contains("штучна паніка"))),
        "{e:?}"
    );
    assert!(
        !e.iter().any(|x| matches!(x, SourceEvent::Failed(_))),
        "{e:?}"
    );
    assert!(opener.opens.load(Ordering::Relaxed) >= 2);
    assert!(source.stats().frames.load(Ordering::Relaxed) > 0);
}
