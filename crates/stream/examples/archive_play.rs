//! Архів через воркер джерела за сценарієм: старт, пауза, перемотка, x0,5, прогалина.
//! Щосекунди друкує позицію (час запису) і події воркера. Вікна немає: відповідність
//! позиції годиннику на картинці перевіряється в застосунку (Фаза 7.2).
//!
//! Запуск (пароль через HIK_PASS):
//!   cargo run --release -p hikview-stream --example archive_play -- \
//!     --host IP --user USER --channel 1 --from 2026-12-15T17:30:00 [--gap T] [--seconds 60]
//!   `--plain` — без сценарію (лише відтворення).

use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use hikview_core::rtsp;
use hikview_core::time::RecTime;
use hikview_stream::{
    Archive, Control, Frame, FrameSlot, Source, SourceConfig, SourceEvent, Speed,
};

fn main() {
    let mut host = None;
    let mut user = None;
    let mut channel = 1u32;
    let mut from = None;
    let mut gap = None;
    let mut seconds = 60u64;
    let mut hwaccel = None;
    let mut plain = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut v = || args.next().unwrap_or_default();
        match a.as_str() {
            "--host" => host = Some(v()),
            "--user" => user = Some(v()),
            "--channel" => channel = v().parse().unwrap_or(1),
            "--from" => from = RecTime::parse(&v()),
            "--gap" => gap = RecTime::parse(&v()),
            "--seconds" => seconds = v().parse().unwrap_or(60),
            "--hwaccel" => hwaccel = Some(v()),
            "--plain" => plain = true,
            other => {
                eprintln!("невідома опція: {other}");
                std::process::exit(1);
            }
        }
    }
    let (Some(host), Some(from)) = (host, from) else {
        eprintln!(
            "використання: archive_play --host IP [--user USER] [--channel N] --from YYYY-MM-DDTHH:MM:SS [--gap T] [--seconds N] [--hwaccel NAME]"
        );
        std::process::exit(1);
    };
    // Шаблон: воркер підставляє {start} і {end} на кожне відкриття.
    let template = rtsp::live_url(&host, 554, user.as_deref(), channel, rtsp::StreamKind::Main)
        .replace(
            &rtsp::live_path(channel, rtsp::StreamKind::Main),
            &format!(
                "/Streaming/tracks/{}/?starttime={{start}}&endtime={{end}}",
                channel * 100 + 1
            ),
        );
    let url = match std::env::var("HIK_PASS") {
        Ok(p) if !p.is_empty() => rtsp::with_password(&template, &p),
        _ => template,
    };
    println!("джерело: {}", rtsp::mask_url(&url));
    let mut cfg = SourceConfig::archive(
        url,
        Archive {
            start: from,
            end: from.next_day(),
        },
    );
    cfg.hwaccel = hwaccel;

    let slot: Arc<FrameSlot<Frame>> = Arc::new(FrameSlot::new());
    let (tx, events) = mpsc::channel();
    let started = Instant::now();
    let mut source = Source::spawn(cfg, Arc::clone(&slot), move |e| {
        let _ = tx.send((started.elapsed(), e));
    })
    .expect("потік джерела");

    // Сценарій: (секунда від старту, команда, підпис).
    let mut script: Vec<(u64, Control, String)> = vec![
        (6, Control::Pause, "пауза".into()),
        (11, Control::Resume, "продовжити".into()),
        (
            16,
            Control::Seek(from.add_seconds(600)),
            format!("перемотка на {}", from.add_seconds(600)),
        ),
        (22, Control::Speed(Speed::Half), "x0.5".into()),
        (28, Control::Speed(Speed::Normal), "x1".into()),
    ];
    if plain {
        script.clear();
    }
    if let Some(g) = gap {
        let at = g.add_seconds(-10);
        script.push((
            33,
            Control::Seek(at),
            format!("перемотка на {at} (10 с до прогалини)"),
        ));
    }
    let mut next = 0;
    let mut last_print = 0u64;
    let mut seek_sent: Option<(Instant, String)> = None;
    let fmt = |ms: Option<i64>| {
        ms.map(|m| RecTime::from_seconds(m.div_euclid(1000)).to_string())
            .unwrap_or_else(|| "—".into())
    };
    loop {
        let t = started.elapsed();
        if t >= Duration::from_secs(seconds) {
            break;
        }
        while next < script.len() && t.as_secs() >= script[next].0 {
            let (_, command, label) = &script[next];
            println!("[{:5.1} с] команда: {label}", t.as_secs_f64());
            if matches!(command, Control::Seek(_)) {
                seek_sent = Some((Instant::now(), label.clone()));
            }
            source.send(*command);
            next += 1;
        }
        let _ = slot.take();
        match events.recv_timeout(Duration::from_millis(20)) {
            Ok((at, e)) => {
                if matches!(e, SourceEvent::Running)
                    && let Some((sent, label)) = seek_sent.take()
                {
                    println!(
                        "[{:5.1} с] {label}: перший кадр через {:.0} мс",
                        at.as_secs_f64(),
                        sent.elapsed().as_secs_f64() * 1000.0
                    );
                }
                let end = matches!(e, SourceEvent::Ended | SourceEvent::Failed(_));
                println!("[{:5.1} с] подія: {e:?}", at.as_secs_f64());
                if end {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if t.as_secs() > last_print {
            last_print = t.as_secs();
            let s = source.stats();
            println!(
                "[{:5.1} с] позиція {}, кадрів {}{}",
                t.as_secs_f64(),
                fmt(s.position()),
                s.frames.load(std::sync::atomic::Ordering::Relaxed),
                if s.paused.load(std::sync::atomic::Ordering::Relaxed) {
                    ", пауза"
                } else {
                    ""
                }
            );
        }
    }
    source.stop();
    println!(
        "кінець: позиція {}, повторних підключень {}",
        fmt(source.stats().position()),
        source
            .stats()
            .reconnects
            .load(std::sync::atomic::Ordering::Relaxed)
    );
}
