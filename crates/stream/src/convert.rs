//! Кадр FFmpeg → [`Frame`].
//!
//! `YUV420P`/`YUVJ420P` (програмний декодер) і `NV12` (копія апаратного кадру) копіюються
//! без перетворення. Інші формати переводяться в I420 через swscale.

use std::time::Duration;

use ffmpeg::format::Pixel;
use ffmpeg::software::scaling;
use ffmpeg::util::color;
use ffmpeg_next as ffmpeg;

use crate::frame::{ColorMatrix, ColorRange, Frame, FrameError, PixelFormat, Plane};

/// Помилка перетворення кадру.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConvertError {
    #[error("swscale: {0}")]
    Scale(String),
    #[error(transparent)]
    Frame(#[from] FrameError),
}

/// Перетворювач кадрів; тримає контекст swscale між кадрами.
#[derive(Default)]
pub struct Converter {
    scaler: Option<Scaler>,
}

struct Scaler {
    key: (Pixel, u32, u32),
    ctx: scaling::Context,
    out: ffmpeg::frame::Video,
}

impl Converter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Перетворити кадр. `time_base` — одиниця часу потоку, з якого прийшов кадр.
    pub fn convert(
        &mut self,
        src: &ffmpeg::frame::Video,
        time_base: ffmpeg::Rational,
    ) -> Result<Frame, ConvertError> {
        let (width, height) = (src.width(), src.height());
        let pts = src.timestamp().and_then(|t| to_duration(t, time_base));
        // swscale переводить RGB у YUV за BT.601 (`SWS_CS_DEFAULT`), тож для RGB-джерел
        // матриця — BT.601 незалежно від позначки кадру.
        let matrix = if is_rgb(src.format()) {
            ColorMatrix::Bt601
        } else {
            matrix_for(src.color_space(), width, height)
        };
        let key = src.is_key();

        let (format, range, frame) = match src.format() {
            Pixel::YUV420P => (PixelFormat::I420, range_for(src), src),
            Pixel::YUVJ420P => (PixelFormat::I420, ColorRange::Full, src),
            Pixel::NV12 => (PixelFormat::Nv12, range_for(src), src),
            other => {
                // `YUVJ*` swscale вважає повним діапазоном і переводить в обмежений діапазон
                // `YUV420P`; RGB теж дає обмежений. Для інших YUV значення не змінюються,
                // тож діапазон береться з позначки кадру.
                let range = if is_jpeg_format(other) {
                    ColorRange::Limited
                } else {
                    range_for(src)
                };
                (PixelFormat::I420, range, self.scale(src)?)
            }
        };

        let planes = format
            .plane_sizes(width, height)
            .into_iter()
            .enumerate()
            .map(|(i, size)| {
                let stride = frame.stride(i);
                let needed = stride * (size.rows - 1) + size.row_bytes;
                let data = frame.data(i);
                if stride < size.row_bytes {
                    return Err(FrameError::Stride {
                        plane: i,
                        stride,
                        row_bytes: size.row_bytes,
                    });
                }
                if data.len() < needed {
                    return Err(FrameError::Short {
                        plane: i,
                        actual: data.len(),
                        needed,
                    });
                }
                Ok(Plane {
                    data: data[..needed].to_vec(),
                    stride,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        let out = Frame {
            width,
            height,
            format,
            planes,
            pts,
            time_ms: None,
            key,
            range,
            matrix,
        };
        out.validate()?;
        Ok(out)
    }

    fn scale(&mut self, src: &ffmpeg::frame::Video) -> Result<&ffmpeg::frame::Video, ConvertError> {
        let key = (src.format(), src.width(), src.height());
        if self.scaler.as_ref().is_none_or(|s| s.key != key) {
            let ctx = scaling::Context::get(
                key.0,
                key.1,
                key.2,
                Pixel::YUV420P,
                key.1,
                key.2,
                scaling::Flags::BILINEAR,
            )
            .map_err(|e| ConvertError::Scale(e.to_string()))?;
            self.scaler = Some(Scaler {
                key,
                ctx,
                out: ffmpeg::frame::Video::empty(),
            });
        }
        let scaler = self.scaler.as_mut().expect("scaler створено вище");
        scaler
            .ctx
            .run(src, &mut scaler.out)
            .map_err(|e| ConvertError::Scale(e.to_string()))?;
        Ok(&scaler.out)
    }
}

fn is_rgb(p: Pixel) -> bool {
    // SAFETY: повертає статичний опис формату або null.
    let desc = unsafe { ffmpeg::ffi::av_pix_fmt_desc_get(p.into()) };
    !desc.is_null() && unsafe { (*desc).flags } & ffmpeg::ffi::AV_PIX_FMT_FLAG_RGB as u64 != 0
}

fn is_jpeg_format(p: Pixel) -> bool {
    matches!(
        p,
        Pixel::YUVJ420P | Pixel::YUVJ422P | Pixel::YUVJ444P | Pixel::YUVJ440P | Pixel::YUVJ411P
    )
}

fn range_for(src: &ffmpeg::frame::Video) -> ColorRange {
    if src.color_range() == color::Range::JPEG {
        ColorRange::Full
    } else {
        ColorRange::Limited
    }
}

/// Матриця з позначки кольору потоку; без позначки — за роздільністю,
/// як у mpv: HD (ширина від 1280 або висота понад 576) — BT.709, інакше BT.601.
pub fn matrix_for(space: color::Space, width: u32, height: u32) -> ColorMatrix {
    match space {
        color::Space::BT709 => ColorMatrix::Bt709,
        color::Space::BT470BG | color::Space::SMPTE170M | color::Space::FCC => ColorMatrix::Bt601,
        _ if width >= 1280 || height > 576 => ColorMatrix::Bt709,
        _ => ColorMatrix::Bt601,
    }
}

pub(crate) fn to_duration(ts: i64, tb: ffmpeg::Rational) -> Option<Duration> {
    let (num, den) = (i128::from(tb.numerator()), i128::from(tb.denominator()));
    if ts < 0 || num <= 0 || den <= 0 {
        return None;
    }
    let nanos = i128::from(ts) * num * 1_000_000_000 / den;
    u64::try_from(nanos).ok().map(Duration::from_nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(format: Pixel, w: u32, h: u32) -> ffmpeg::frame::Video {
        ffmpeg::init().expect("ffmpeg init");
        let mut f = ffmpeg::frame::Video::new(format, w, h);
        for i in 0..f.planes() {
            let stride = f.stride(i);
            for (n, b) in f.data_mut(i).iter_mut().enumerate() {
                // Значення залежить від площини, рядка і стовпця.
                *b = (i * 50 + n / stride + n % stride) as u8;
            }
        }
        f
    }

    #[test]
    fn copies_i420_with_stride() {
        let src = video(Pixel::YUV420P, 65, 49);
        let out = Converter::new()
            .convert(&src, ffmpeg::Rational::new(1, 90_000))
            .unwrap();
        assert_eq!(out.format, PixelFormat::I420);
        assert_eq!((out.width, out.height), (65, 49));
        assert_eq!(out.range, ColorRange::Limited);
        assert_eq!(out.matrix, ColorMatrix::Bt601);
        for (i, plane) in out.planes.iter().enumerate() {
            let stride = src.stride(i);
            assert_eq!(plane.stride, stride);
            // Перший і останній корисний байт площини збігаються з джерелом.
            let rows = if i == 0 { 49 } else { 25 };
            let row_bytes = if i == 0 { 65 } else { 33 };
            let last = stride * (rows - 1) + row_bytes - 1;
            assert_eq!(plane.data[0], src.data(i)[0]);
            assert_eq!(plane.data[last], src.data(i)[last]);
        }
    }

    #[test]
    fn yuvj_is_full_range_and_nv12_is_kept() {
        let out = Converter::new()
            .convert(&video(Pixel::YUVJ420P, 64, 48), ffmpeg::Rational::new(1, 1))
            .unwrap();
        assert_eq!(
            (out.format, out.range),
            (PixelFormat::I420, ColorRange::Full)
        );

        let out = Converter::new()
            .convert(&video(Pixel::NV12, 2560, 1440), ffmpeg::Rational::new(1, 1))
            .unwrap();
        assert_eq!(out.format, PixelFormat::Nv12);
        assert_eq!(out.planes.len(), 2);
        assert_eq!(out.matrix, ColorMatrix::Bt709);
    }

    #[test]
    fn other_formats_go_through_swscale() {
        let mut conv = Converter::new();
        for (format, range) in [
            (Pixel::YUV422P, ColorRange::Limited),
            (Pixel::YUVJ422P, ColorRange::Limited),
            (Pixel::RGB24, ColorRange::Limited),
        ] {
            let out = conv
                .convert(&video(format, 64, 48), ffmpeg::Rational::new(1, 1))
                .unwrap();
            assert_eq!(out.format, PixelFormat::I420, "{format:?}");
            assert_eq!(out.range, range, "{format:?}");
            assert_eq!(out.validate(), Ok(()));
        }
        // RGB у HD без позначки кольору: swscale перетворює за BT.601.
        let out = conv
            .convert(&video(Pixel::RGB24, 1280, 720), ffmpeg::Rational::new(1, 1))
            .unwrap();
        assert_eq!(out.matrix, ColorMatrix::Bt601);
        let out = conv
            .convert(
                &video(Pixel::YUV422P, 1280, 720),
                ffmpeg::Rational::new(1, 1),
            )
            .unwrap();
        assert_eq!(out.matrix, ColorMatrix::Bt709);
    }

    #[test]
    fn matrix_guess() {
        assert_eq!(
            matrix_for(color::Space::Unspecified, 640, 360),
            ColorMatrix::Bt601
        );
        assert_eq!(
            matrix_for(color::Space::Unspecified, 720, 576),
            ColorMatrix::Bt601
        );
        assert_eq!(
            matrix_for(color::Space::Unspecified, 1280, 720),
            ColorMatrix::Bt709
        );
        assert_eq!(
            matrix_for(color::Space::Unspecified, 2560, 1440),
            ColorMatrix::Bt709
        );
        assert_eq!(
            matrix_for(color::Space::BT709, 640, 360),
            ColorMatrix::Bt709
        );
        assert_eq!(
            matrix_for(color::Space::SMPTE170M, 1920, 1080),
            ColorMatrix::Bt601
        );
    }

    #[test]
    fn pts_to_duration() {
        let tb = ffmpeg::Rational::new(1, 90_000);
        assert_eq!(to_duration(90_000, tb), Some(Duration::from_secs(1)));
        assert_eq!(to_duration(-1, tb), None);
        assert_eq!(to_duration(5, ffmpeg::Rational::new(0, 1)), None);
    }
}
