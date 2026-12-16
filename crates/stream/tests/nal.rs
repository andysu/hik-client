//! Джерело з елементарного потоку H.265 (Фаза 11.9.3): NAL з тестового файла подаються
//! через `NalOpener`, як їх віддає ретранслятор Hik-Connect.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ffmpeg_next as ffmpeg;
use hikview_stream::{
    Frame, FrameSlot, NalInput, NalOpener, NalStream, NalUnit, Source, SourceConfig, SourceEvent,
    StreamError,
};

fn data(name: &str) -> String {
    let p: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "data", name]
        .iter()
        .collect();
    p.to_string_lossy().into_owned()
}

/// NAL з файла MP4 (hvcC): параметри з extradata перед кожним ключовим кадром, як у
/// потоці реєстратора; мітки — PTS у 90 кГц.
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
    // hvcC: 22 байти заголовка (молодші 2 біти байта 21 — довжина префікса − 1), далі
    // масиви NAL параметрів.
    let len_size = usize::from(extra[21] & 3) + 1;
    let mut params = Vec::new();
    let mut pos = 23;
    for _ in 0..extra[22] {
        let n = u16::from_be_bytes([extra[pos + 1], extra[pos + 2]]);
        pos += 3;
        for _ in 0..n {
            let l = usize::from(u16::from_be_bytes([extra[pos], extra[pos + 1]]));
            params.push(extra[pos + 2..pos + 2 + l].to_vec());
            pos += 2 + l;
        }
    }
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
        }
    }
}

struct FakeOpener {
    nals: Vec<NalUnit>,
    at_end: AtEnd,
    refuse: Option<StreamError>,
    opens: AtomicU32,
}

impl NalOpener for FakeOpener {
    fn open(&self) -> Result<Box<dyn NalStream>, StreamError> {
        self.opens.fetch_add(1, Ordering::Relaxed);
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
    })
}

#[test]
fn decodes_elementary_h265_and_reconnects_after_close() {
    let o = opener(AtEnd::Close, None);
    let (mut source, events, slot) = spawn(Arc::clone(&o));
    wait_for(&events, "два робочі сеанси", |e| {
        count(e, |e| *e == SourceEvent::Running) >= 2
    });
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
