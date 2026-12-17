//! Фрагмент запису в MP4: MPEG-PS, як у завантаженні реєстратора (заголовок `IMKH`, PSM,
//! PES), збирається тут із тестових MP4.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use ffmpeg_next as ffmpeg;
use hikview_stream::clip;

fn data(name: &str) -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "data", name]
        .iter()
        .collect()
}

/// Кадри файла в Annex B: (PTS у 90 кГц, ключовий, байти); до ключових — набори параметрів.
fn access_units(name: &str) -> (bool, Vec<(i64, bool, Vec<u8>)>) {
    hikview_stream::init();
    let mut ictx = ffmpeg::format::input(&data(name)).unwrap();
    let stream = ictx.streams().best(ffmpeg::media::Type::Video).unwrap();
    let index = stream.index();
    let tb = stream.time_base();
    let par = stream.parameters();
    let hevc = par.id() == ffmpeg::codec::Id::HEVC;
    // SAFETY: параметри живі, extradata — буфер довжини extradata_size або null.
    let extra = unsafe {
        let p = par.as_ptr();
        std::slice::from_raw_parts((*p).extradata, (*p).extradata_size as usize).to_vec()
    };
    let mut params = Vec::new();
    let take = |pos: &mut usize, params: &mut Vec<u8>| {
        let l = usize::from(u16::from_be_bytes([extra[*pos], extra[*pos + 1]]));
        params.extend_from_slice(&[0, 0, 0, 1]);
        params.extend_from_slice(&extra[*pos + 2..*pos + 2 + l]);
        *pos += 2 + l;
    };
    let len_size = if hevc {
        let mut pos = 23;
        for _ in 0..extra[22] {
            let n = u16::from_be_bytes([extra[pos + 1], extra[pos + 2]]);
            pos += 3;
            for _ in 0..n {
                take(&mut pos, &mut params);
            }
        }
        usize::from(extra[21] & 3) + 1
    } else {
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
    };
    let mut out = Vec::new();
    for (s, packet) in ictx.packets() {
        if s.index() != index {
            continue;
        }
        let body = packet.data().unwrap();
        let mut au = Vec::new();
        if packet.is_key() {
            au.extend_from_slice(&params);
        }
        let mut pos = 0;
        while pos + len_size <= body.len() {
            let l = body[pos..pos + len_size]
                .iter()
                .fold(0usize, |a, &b| (a << 8) | usize::from(b));
            pos += len_size;
            au.extend_from_slice(&[0, 0, 0, 1]);
            au.extend_from_slice(&body[pos..pos + l]);
            pos += l;
        }
        let pts = packet.pts().unwrap() * 90_000 * i64::from(tb.numerator())
            / i64::from(tb.denominator());
        out.push((pts, packet.is_key(), au));
    }
    (hevc, out)
}

fn pts_bytes(pts: i64) -> [u8; 5] {
    let p = pts as u64;
    [
        0x21 | ((p >> 29) & 0x0E) as u8,
        (p >> 22) as u8,
        0x01 | ((p >> 14) & 0xFE) as u8,
        (p >> 7) as u8,
        0x01 | ((p << 1) & 0xFE) as u8,
    ]
}

/// MPEG-PS, як у завантаженні Hikvision: `IMKH`, на кожен кадр — заголовок пакета, перед
/// ключовим кадром — PSM з типом потоку, далі PES до 64 КБ.
fn write_ps(path: &Path, hevc: bool, aus: &[(i64, bool, Vec<u8>)], pts_offset: i64) {
    let mut f = b"IMKH".to_vec();
    f.resize(40, 0);
    for (pts, key, au) in aus {
        f.extend_from_slice(&[0, 0, 1, 0xBA, 0x44, 0, 4, 0, 4, 1, 0x01, 0x89, 0xC3, 0xF8]);
        if *key {
            let stream_type = if hevc { 0x24 } else { 0x1B };
            f.extend_from_slice(&[
                0,
                0,
                1,
                0xBC,
                0,
                14,
                0xE0,
                0xFF,
                0,
                0,
                0,
                4,
                stream_type,
                0xE0,
                0,
                0,
                0,
                0,
                0,
                0,
            ]);
        }
        for (n, chunk) in au.chunks(60_000).enumerate() {
            let header: Vec<u8> = if n == 0 {
                let mut h = vec![0x80, 0x80, 5];
                h.extend_from_slice(&pts_bytes(pts + pts_offset));
                h
            } else {
                vec![0x80, 0, 0]
            };
            let len = (header.len() + chunk.len()) as u16;
            f.extend_from_slice(&[0, 0, 1, 0xE0]);
            f.extend_from_slice(&len.to_be_bytes());
            f.extend_from_slice(&header);
            f.extend_from_slice(chunk);
        }
    }
    std::fs::write(path, f).unwrap();
}

/// Кадри MP4: (час, мс від нуля; ключовий).
fn mp4_frames(path: &Path) -> (ffmpeg::codec::Id, u32, Vec<(i64, bool)>) {
    let mut ictx = ffmpeg::format::input(&path).unwrap();
    let stream = ictx.streams().best(ffmpeg::media::Type::Video).unwrap();
    let index = stream.index();
    let tb = stream.time_base();
    let par = stream.parameters();
    // SAFETY: параметри живі.
    let tag = unsafe { (*par.as_ptr()).codec_tag };
    let id = par.id();
    let frames = ictx
        .packets()
        .filter(|(s, _)| s.index() == index)
        .map(|(_, p)| {
            (
                p.pts().unwrap() * i64::from(tb.numerator()) * 1000 / i64::from(tb.denominator()),
                p.is_key(),
            )
        })
        .collect();
    (id, tag, frames)
}

/// Окрема тека кожного тесту: тести йдуть паралельно.
fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("hikview-clip-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn cuts_from_previous_key_frame_to_end_of_range() {
    // 10 с H.264, 10 к/с, ключовий щосекунди; PTS у файлі не з нуля, як у реєстратора.
    let (hevc, aus) = access_units("smpte-64x48-10s-h264.mp4");
    let d = dir("cut");
    let ps = d.join("rec.ps");
    let mp4 = d.join("cut.mp4");
    write_ps(&ps, hevc, &aus, 900_000);
    let info = clip::remux(&ps, &mp4, 3_500, 6_200, &AtomicBool::new(false)).unwrap();
    assert_eq!(
        info.start_ms, 3_000,
        "з ключового кадру до початку фрагмента"
    );
    assert_eq!(info.duration_ms, 3_200);
    let (id, tag, frames) = mp4_frames(&mp4);
    assert_eq!(id, ffmpeg::codec::Id::H264);
    assert_ne!(tag, u32::from_le_bytes(*b"hvc1"));
    assert_eq!(frames.len(), 33, "3,0…6,2 с по 10 к/с");
    assert_eq!(frames[0], (0, true));
    assert_eq!(frames.last().unwrap().0, 3_200);
    assert_eq!(info.packets, 33);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn hevc_gets_hvc1_tag_and_whole_short_file() {
    let (hevc, aus) = access_units("smpte-64x48-h265.mp4");
    assert!(hevc);
    let d = dir("hevc");
    let ps = d.join("rec.ps");
    let mp4 = d.join("all.mp4");
    write_ps(&ps, hevc, &aus, 0);
    // Проміжок ширший за файл: увесь файл.
    let info = clip::remux(&ps, &mp4, -90_000, 90_000, &AtomicBool::new(false)).unwrap();
    let (id, tag, frames) = mp4_frames(&mp4);
    assert_eq!(id, ffmpeg::codec::Id::HEVC);
    assert_eq!(tag, u32::from_le_bytes(*b"hvc1"));
    assert_eq!(frames.len(), aus.len());
    assert_eq!(info.packets as usize, aus.len());
    assert!(frames[0].1);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn cancel_and_empty_range_are_errors() {
    let (hevc, aus) = access_units("smpte-64x48-10s-h264.mp4");
    let d = dir("err");
    let ps = d.join("rec.ps");
    write_ps(&ps, hevc, &aus, 0);
    assert!(clip::remux(&ps, &d.join("a.mp4"), 0, 1_000, &AtomicBool::new(true)).is_err());
    assert!(
        clip::remux(
            &ps,
            &d.join("b.mp4"),
            60_000,
            61_000,
            &AtomicBool::new(false)
        )
        .is_err()
    );
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn keeps_reordered_frames_at_end_of_range() {
    let (hevc, aus) = access_units("smpte-64x48-10s-h264.mp4");
    assert!(!hevc && aus.len() >= 5);
    // Перевпорядкування PTS (як при B-кадрах): 0, 300, 100, 200, 400 мс.
    let reordered = vec![
        (0, true, aus[0].2.clone()),
        (27_000, false, aus[1].2.clone()),
        (9_000, false, aus[2].2.clone()),
        (18_000, false, aus[3].2.clone()),
        (36_000, false, aus[4].2.clone()),
    ];
    let d = dir("bframes");
    let ps = d.join("rec.ps");
    let mp4 = d.join("out.mp4");
    write_ps(&ps, false, &reordered, 0);
    let _info = clip::remux(&ps, &mp4, 0, 200, &AtomicBool::new(false)).unwrap();
    let (_, _, frames) = mp4_frames(&mp4);
    let mut pts: Vec<i64> = frames.iter().map(|(t, _)| *t).collect();
    pts.sort_unstable();
    assert!(pts.contains(&0), "ключовий кадр 0 мс: {pts:?}");
    assert!(pts.contains(&100), "перевпорядкований кадр 100 мс: {pts:?}");
    assert!(pts.contains(&200), "перевпорядкований кадр 200 мс: {pts:?}");
    std::fs::remove_dir_all(&d).unwrap();
}
