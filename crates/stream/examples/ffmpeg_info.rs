//! Перевірка FFmpeg: відкриває файл або RTSP-потік, друкує інформацію про потоки,
//! декодує перші кадри відео і показує час декодування.
//!
//! Запуск:
//!   cargo run -p hikview-stream --example ffmpeg_info -- <файл або rtsp://...> [--frames N] [--threads N]
//!
//! Пароль не пишіть в аргументи: cargo друкує команду запуску разом з ними.
//! Вкажіть у URL лише користувача (`rtsp://admin@IP/...`), а пароль передайте
//! змінною середовища `HIK_PASS`. Пароль у виводі прикладу маскується.

use std::time::{Duration, Instant};

use ffmpeg::media::Type;
use ffmpeg_next as ffmpeg;

struct Args {
    source: String,
    frames: usize,
    threads: usize,
}

fn parse_args() -> Result<Args, String> {
    let mut source = None;
    let mut frames = 100;
    let mut threads = 1;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--frames" => frames = number(it.next(), "--frames")?,
            "--threads" => threads = number(it.next(), "--threads")?,
            _ if source.is_none() => source = Some(arg),
            _ => return Err(format!("зайвий аргумент: {arg}")),
        }
    }
    let source = source.ok_or("вкажіть файл або rtsp:// URL")?;
    Ok(Args {
        source,
        frames,
        threads,
    })
}

fn number(value: Option<String>, name: &str) -> Result<usize, String> {
    value
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("{name} потребує числа"))
}

/// Підставляє пароль у `scheme://user@host`, якщо в URL його немає.
/// Символи пароля поза безпечним набором кодуються як `%XX`.
fn with_password(url: &str, password: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let rest = &url[scheme_end + 3..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let Some(at) = rest[..authority_end].find('@') else {
        return url.to_string();
    };
    let user = &rest[..at];
    if user.is_empty() || user.contains(':') {
        return url.to_string();
    }
    let mut encoded = String::new();
    for b in password.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("{}{user}:{encoded}{}", &url[..scheme_end + 3], &rest[at..])
}

/// Замінює пароль у `scheme://user:pass@host` на `***`.
fn mask_url(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let rest = &url[scheme_end + 3..];
    let Some(at) = rest.find('@') else {
        return url.to_string();
    };
    let userinfo = &rest[..at];
    match userinfo.find(':') {
        Some(colon) => format!(
            "{}{}:***{}",
            &url[..scheme_end + 3],
            &userinfo[..colon],
            &rest[at..]
        ),
        None => url.to_string(),
    }
}

fn hw_device_types() -> Vec<String> {
    use ffmpeg::ffi::{AVHWDeviceType, av_hwdevice_get_type_name, av_hwdevice_iterate_types};
    let mut names = Vec::new();
    let mut t = AVHWDeviceType::AV_HWDEVICE_TYPE_NONE;
    loop {
        // SAFETY: функції лише читають статичні таблиці FFmpeg; рядок імені статичний.
        t = unsafe { av_hwdevice_iterate_types(t) };
        if t == AVHWDeviceType::AV_HWDEVICE_TYPE_NONE {
            break;
        }
        let name = unsafe { std::ffi::CStr::from_ptr(av_hwdevice_get_type_name(t)) };
        names.push(name.to_string_lossy().into_owned());
    }
    names
}

fn main() {
    if let Err(e) = run() {
        eprintln!("помилка: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = parse_args()?;
    if let Ok(password) = std::env::var("HIK_PASS")
        && !password.is_empty()
    {
        args.source = with_password(&args.source, &password);
    }
    ffmpeg::init()?;

    let v = ffmpeg::codec::version();
    println!("libavcodec {}.{}.{}", v >> 16, (v >> 8) & 0xff, v & 0xff);
    println!("апаратні пристрої FFmpeg: {:?}", hw_device_types());
    println!("джерело: {}", mask_url(&args.source));

    let mut opts = ffmpeg::Dictionary::new();
    if args.source.starts_with("rtsp://") {
        opts.set("rtsp_transport", "tcp");
        opts.set("timeout", "5000000"); // мкс
        opts.set("fflags", "nobuffer");
        opts.set("max_delay", "0");
    }
    let opened = Instant::now();
    let mut ictx = ffmpeg::format::input_with_dictionary(&args.source, opts)?;
    println!("відкрито за {:?}", opened.elapsed());
    println!("контейнер: {}", ictx.format().name());

    for stream in ictx.streams() {
        let params = stream.parameters();
        let codec = ffmpeg::decoder::find(params.id())
            .map(|c| c.name().to_string())
            .unwrap_or_else(|| format!("{:?} (декодера немає)", params.id()));
        let ctx = ffmpeg::codec::context::Context::from_parameters(params)?;
        match ctx.medium() {
            Type::Video => {
                let dec = ctx.decoder().video()?;
                let fps = stream.avg_frame_rate();
                println!(
                    "#{} відео: {codec}, профіль {:?}, {}x{}, {:?}, {}/{} к/с, бітрейт {}",
                    stream.index(),
                    dec.profile(),
                    dec.width(),
                    dec.height(),
                    dec.format(),
                    fps.numerator(),
                    fps.denominator(),
                    dec.bit_rate()
                );
            }
            Type::Audio => {
                let dec = ctx.decoder().audio()?;
                println!(
                    "#{} аудіо: {codec}, {} Гц, каналів {}",
                    stream.index(),
                    dec.rate(),
                    dec.channels()
                );
            }
            other => println!("#{} {other:?}: {codec}", stream.index()),
        }
    }

    let video = ictx
        .streams()
        .best(Type::Video)
        .ok_or("відеопотоку немає")?;
    let video_index = video.index();
    let mut ctx = ffmpeg::codec::context::Context::from_parameters(video.parameters())?;
    if args.threads != 1 {
        ctx.set_threading(ffmpeg::threading::Config {
            kind: ffmpeg::threading::Type::Frame,
            count: args.threads,
        });
    }
    let mut decoder = ctx.decoder().video()?;
    let mut frame = ffmpeg::frame::Video::empty();

    let mut decoded = 0usize;
    let mut keyframes = 0usize;
    let mut errors = 0usize;
    let mut times: Vec<Duration> = Vec::with_capacity(args.frames);
    let mut last = None;
    let started = Instant::now();

    'read: for (stream, packet) in ictx.packets() {
        if stream.index() != video_index {
            continue;
        }
        let t = Instant::now();
        if decoder.send_packet(&packet).is_err() {
            errors += 1;
            continue;
        }
        while decoder.receive_frame(&mut frame).is_ok() {
            times.push(t.elapsed());
            decoded += 1;
            if frame.is_key() {
                keyframes += 1;
            }
            last = Some((frame.width(), frame.height(), frame.format()));
            if decoded >= args.frames {
                break 'read;
            }
        }
    }
    // Кінець файлу: забрати кадри, що лишилися в декодері.
    if decoded < args.frames && decoder.send_eof().is_ok() {
        while decoded < args.frames && decoder.receive_frame(&mut frame).is_ok() {
            decoded += 1;
            if frame.is_key() {
                keyframes += 1;
            }
            last = Some((frame.width(), frame.height(), frame.format()));
        }
    }

    let wall = started.elapsed();
    println!(
        "декодовано кадрів: {decoded}, ключових: {keyframes}, помилок: {errors}, за {wall:?} ({:.1} к/с)",
        decoded as f64 / wall.as_secs_f64().max(f64::EPSILON)
    );
    if !times.is_empty() {
        times.sort();
        let avg = times.iter().sum::<Duration>() / times.len() as u32;
        let p95 = times[(times.len() * 95 / 100).min(times.len() - 1)];
        let max = times[times.len() - 1];
        println!("час декодування кадру: середній {avg:?}, p95 {p95:?}, макс {max:?}");
    }
    if let Some((w, h, format)) = last {
        println!("останній кадр: {w}x{h}, {format:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{mask_url, with_password};

    #[test]
    fn inserts_password_from_env_value() {
        assert_eq!(
            with_password(
                "rtsp://admin@10.0.0.1:554/Streaming/Channels/102",
                "p@ss:w/d"
            ),
            "rtsp://admin:p%40ss%3Aw%2Fd@10.0.0.1:554/Streaming/Channels/102"
        );
        assert_eq!(
            mask_url(&with_password("rtsp://admin@10.0.0.1/x", "secret")),
            "rtsp://admin:***@10.0.0.1/x"
        );
    }

    #[test]
    fn keeps_explicit_password_and_urls_without_user() {
        assert_eq!(
            with_password("rtsp://admin:old@10.0.0.1/x", "new"),
            "rtsp://admin:old@10.0.0.1/x"
        );
        assert_eq!(
            with_password("rtsp://10.0.0.1/x", "new"),
            "rtsp://10.0.0.1/x"
        );
        assert_eq!(with_password("/tmp/a@b.mp4", "new"), "/tmp/a@b.mp4");
    }

    #[test]
    fn masks_password() {
        assert_eq!(
            mask_url("rtsp://admin:secret@10.0.0.1:554/Streaming/Channels/101"),
            "rtsp://admin:***@10.0.0.1:554/Streaming/Channels/101"
        );
    }

    #[test]
    fn keeps_url_without_password() {
        assert_eq!(mask_url("rtsp://10.0.0.1/x"), "rtsp://10.0.0.1/x");
        assert_eq!(mask_url("rtsp://user@10.0.0.1/x"), "rtsp://user@10.0.0.1/x");
        assert_eq!(mask_url("/tmp/a.mp4"), "/tmp/a.mp4");
    }
}
