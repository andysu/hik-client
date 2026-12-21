//! Стоп-кадр: кадр [`Frame`] у JPEG кодером `mjpeg` з FFmpeg, без масштабування.

use ffmpeg::format::Pixel;
use ffmpeg::software::scaling;
use ffmpeg_next as ffmpeg;
use hikview_core::lang::tr;
use hikview_core::trf;

use crate::frame::{ColorRange, Frame, PixelFormat};

/// Якість JPEG (`qscale` FFmpeg): 2 — найвища практична, 31 — найнижча.
const QSCALE: i32 = 2;
/// `FF_QP2LAMBDA` з libavutil: множник `qscale` для якості кадру.
const QP2LAMBDA: i32 = 118;

/// Закодувати кадр у JPEG. Кольоровість — повний діапазон (`yuvj420p`), як у JPEG-файлах.
pub fn encode(frame: &Frame) -> Result<Vec<u8>, String> {
    crate::init();
    let (w, h) = (frame.width, frame.height);
    let input = to_yuvj420p(frame)?;

    let codec = ffmpeg::encoder::find(ffmpeg::codec::Id::MJPEG).ok_or(tr(
        "у FFmpeg немає кодера JPEG (mjpeg): потрібна новіша збірка FFmpeg",
        "FFmpeg has no JPEG encoder (mjpeg): a newer FFmpeg build is needed",
    ))?;
    let mut enc = ffmpeg::codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()
        .map_err(|e| trf!("кодер JPEG: {e}", "JPEG encoder: {e}"))?;
    enc.set_width(w);
    enc.set_height(h);
    enc.set_format(Pixel::YUVJ420P);
    enc.set_time_base((1, 25));
    enc.set_flags(ffmpeg::codec::Flags::QSCALE);
    enc.set_global_quality(QSCALE * QP2LAMBDA);
    let mut enc = enc
        .open_as(codec)
        .map_err(|e| trf!("кодер JPEG: {e}", "JPEG encoder: {e}"))?;
    let mut input = input;
    input.set_pts(Some(0));
    // SAFETY: вказівник на кадр, яким володіє `input`; поле `quality` — звичайне ціле.
    unsafe {
        (*input.as_mut_ptr()).quality = QSCALE * QP2LAMBDA;
    }
    enc.send_frame(&input)
        .map_err(|e| trf!("кодування JPEG: {e}", "JPEG encoding: {e}"))?;
    enc.send_eof()
        .map_err(|e| trf!("кодування JPEG: {e}", "JPEG encoding: {e}"))?;
    let mut packet = ffmpeg::Packet::empty();
    enc.receive_packet(&mut packet)
        .map_err(|e| trf!("кодування JPEG: {e}", "JPEG encoding: {e}"))?;
    packet
        .data()
        .map(<[u8]>::to_vec)
        .ok_or_else(|| tr("кодер JPEG не дав даних", "the JPEG encoder gave no data").into())
}

/// Кадр у `yuvj420p` (повний діапазон) того самого розміру.
fn to_yuvj420p(frame: &Frame) -> Result<ffmpeg::frame::Video, String> {
    let (w, h) = (frame.width, frame.height);
    // Площини завжди I420 (NV12 розкладається тут): swscale не знає діапазону NV12 і
    // вважав би його обмеженим. I420 повного діапазону — це вже `yuvj420p`.
    let src_format = match frame.range {
        ColorRange::Full => Pixel::YUVJ420P,
        ColorRange::Limited => Pixel::YUV420P,
    };
    let mut src = ffmpeg::frame::Video::new(src_format, w, h);
    let sizes = frame.format.plane_sizes(w, h);
    if frame.planes.len() != sizes.len() {
        return Err(tr(
            "кадр без потрібних площин",
            "the frame lacks the needed planes",
        )
        .into());
    }
    let short = || {
        tr(
            "площина кадру коротша за розмір",
            "a frame plane is shorter than its size",
        )
        .to_string()
    };
    for (i, (plane, size)) in frame.planes.iter().zip(&sizes).enumerate() {
        for row in 0..size.rows {
            let from = row * plane.stride;
            let line = plane
                .data
                .get(from..from + size.row_bytes)
                .ok_or_else(short)?;
            if frame.format == PixelFormat::Nv12 && i == 1 {
                // UV почергово → окремі U і V.
                for (k, uv) in line.as_chunks::<2>().0.iter().enumerate() {
                    for (n, &value) in uv.iter().enumerate() {
                        let stride = src.stride(1 + n);
                        src.data_mut(1 + n)[row * stride + k] = value;
                    }
                }
            } else {
                let stride = src.stride(i);
                src.data_mut(i)[row * stride..row * stride + size.row_bytes].copy_from_slice(line);
            }
        }
    }
    if src_format == Pixel::YUVJ420P {
        Ok(src)
    } else {
        let mut scaler = scaling::Context::get(
            src_format,
            w,
            h,
            Pixel::YUVJ420P,
            w,
            h,
            scaling::Flags::BICUBIC,
        )
        .map_err(|e| trf!("перетворення кадру: {e}", "frame conversion: {e}"))?;
        let mut out = ffmpeg::frame::Video::empty();
        scaler
            .run(&src, &mut out)
            .map_err(|e| trf!("перетворення кадру: {e}", "frame conversion: {e}"))?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Розміри із заголовка SOF0 JPEG.
    fn jpeg_size(data: &[u8]) -> Option<(u16, u16)> {
        let at = data.windows(2).position(|w| w == [0xFF, 0xC0])?;
        let b = &data[at + 5..at + 9];
        Some((
            u16::from_be_bytes([b[2], b[3]]),
            u16::from_be_bytes([b[0], b[1]]),
        ))
    }

    /// Середня яскравість (Y) кадру.
    fn mean_luma(f: &ffmpeg::frame::Video) -> f64 {
        let (w, h, stride) = (f.width() as usize, f.height() as usize, f.stride(0));
        let data = f.data(0);
        let sum: u64 = (0..h)
            .flat_map(|r| data[r * stride..r * stride + w].iter())
            .map(|&v| u64::from(v))
            .sum();
        sum as f64 / (w * h) as f64
    }

    /// Діапазон джерела враховано (вхід кодера JPEG): Y=200 повного діапазону лишається 200, обмеженого —
    /// розтягується (200 → (200−16)·255/219 ≈ 214) в обох форматах.
    #[test]
    fn keeps_brightness_for_each_format_and_range() {
        for (format, range, want) in [
            (PixelFormat::I420, ColorRange::Full, 200.0),
            (PixelFormat::Nv12, ColorRange::Full, 200.0),
            (PixelFormat::I420, ColorRange::Limited, 214.0),
            (PixelFormat::Nv12, ColorRange::Limited, 214.0),
        ] {
            let mut frame = Frame::black(64, 32, format, range);
            frame.planes[0].data.fill(200);
            crate::init();
            let y = mean_luma(&to_yuvj420p(&frame).unwrap());
            assert!((y - want).abs() < 2.0, "{format:?} {range:?}: {y}");
        }
    }

    #[test]
    fn encodes_each_format_without_scaling() {
        for (format, range) in [
            (PixelFormat::I420, ColorRange::Full),
            (PixelFormat::I420, ColorRange::Limited),
            (PixelFormat::Nv12, ColorRange::Limited),
            (PixelFormat::Nv12, ColorRange::Full),
        ] {
            let frame = Frame::black(66, 38, format, range);
            let jpeg = encode(&frame).expect("JPEG");
            assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "SOI");
            assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9], "EOI");
            assert_eq!(jpeg_size(&jpeg), Some((66, 38)), "{format:?}");
        }
    }
}
