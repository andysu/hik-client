//! Декодований кадр у форматі, який рендер передає в текстури GPU.
//!
//! Лише два формати: NV12 (вихід апаратних декодерів) і I420 (вихід програмного
//! декодера H.264/H.265; `YUVJ420P` від Hikvision — це I420 з повним діапазоном).
//! Перетворення з інших форматів — у воркері (Фаза 2.1, swscale).

use std::time::Duration;

/// Розкладка пікселів.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Площина Y і одна площина з чергуванням U/V, кольоровість з половинною роздільністю.
    Nv12,
    /// Площини Y, U, V окремо, кольоровість з половинною роздільністю.
    I420,
}

/// Діапазон значень яскравості і кольоровості.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorRange {
    /// Y 16–235, UV 16–240 (типово для відео).
    #[default]
    Limited,
    /// 0–255 (`YUVJ*` від Hikvision).
    Full,
}

/// Матриця перетворення YUV → RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorMatrix {
    /// SD і потоки без позначки кольору.
    Bt601,
    /// HD.
    #[default]
    Bt709,
}

/// Одна площина зображення.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    pub data: Vec<u8>,
    /// Байтів на рядок, не менше корисної ширини (може мати вирівнювання).
    pub stride: usize,
}

/// Розміри площини: корисні байти в рядку і кількість рядків.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneSize {
    pub row_bytes: usize,
    pub rows: usize,
}

impl PixelFormat {
    /// Розміри площин кадру `width` × `height`. Для непарних розмірів кольоровість
    /// округлюється вгору, як у FFmpeg.
    pub fn plane_sizes(self, width: u32, height: u32) -> Vec<PlaneSize> {
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let luma = PlaneSize {
            row_bytes: w,
            rows: h,
        };
        match self {
            Self::Nv12 => vec![
                luma,
                PlaneSize {
                    row_bytes: cw * 2,
                    rows: ch,
                },
            ],
            Self::I420 => {
                let chroma = PlaneSize {
                    row_bytes: cw,
                    rows: ch,
                };
                vec![luma, chroma, chroma]
            }
        }
    }
}

/// Помилка структури кадру.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    #[error("нульовий розмір кадру {0}x{1}")]
    EmptySize(u32, u32),
    #[error("для {format:?} потрібно площин: {expected}, є {actual}")]
    PlaneCount {
        format: PixelFormat,
        expected: usize,
        actual: usize,
    },
    #[error("площина {plane}: stride {stride} менший за ширину рядка {row_bytes}")]
    Stride {
        plane: usize,
        stride: usize,
        row_bytes: usize,
    },
    #[error("площина {plane}: даних {actual} байт, потрібно щонайменше {needed}")]
    Short {
        plane: usize,
        actual: usize,
        needed: usize,
    },
}

/// Декодований кадр.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub planes: Vec<Plane>,
    /// Час кадру в потоці (PTS у секундах від початку потоку), якщо відомий.
    pub pts: Option<Duration>,
    /// Архів: час запису кадру, мс від 1970-01-01 у часі реєстратора
    /// (`RecTime::seconds() * 1000`); для live — `None`.
    pub time_ms: Option<i64>,
    pub key: bool,
    pub range: ColorRange,
    pub matrix: ColorMatrix,
}

impl Frame {
    /// Чорний кадр без вирівнювання рядків (для тестів і заглушок).
    pub fn black(width: u32, height: u32, format: PixelFormat, range: ColorRange) -> Self {
        let y = match range {
            ColorRange::Limited => 16,
            ColorRange::Full => 0,
        };
        let planes = format
            .plane_sizes(width, height)
            .into_iter()
            .enumerate()
            .map(|(i, s)| Plane {
                data: vec![if i == 0 { y } else { 128 }; s.row_bytes * s.rows],
                stride: s.row_bytes,
            })
            .collect();
        Self {
            width,
            height,
            format,
            planes,
            pts: None,
            time_ms: None,
            key: true,
            range,
            matrix: ColorMatrix::default(),
        }
    }

    /// Перевірити, що площин достатньо і їх розміри відповідають роздільності.
    /// Останній рядок площини може бути без вирівнювання до stride.
    pub fn validate(&self) -> Result<(), FrameError> {
        if self.width == 0 || self.height == 0 {
            return Err(FrameError::EmptySize(self.width, self.height));
        }
        let sizes = self.format.plane_sizes(self.width, self.height);
        if self.planes.len() != sizes.len() {
            return Err(FrameError::PlaneCount {
                format: self.format,
                expected: sizes.len(),
                actual: self.planes.len(),
            });
        }
        for (i, (plane, size)) in self.planes.iter().zip(&sizes).enumerate() {
            if plane.stride < size.row_bytes {
                return Err(FrameError::Stride {
                    plane: i,
                    stride: plane.stride,
                    row_bytes: size.row_bytes,
                });
            }
            let needed = plane.stride * (size.rows - 1) + size.row_bytes;
            if plane.data.len() < needed {
                return Err(FrameError::Short {
                    plane: i,
                    actual: plane.data.len(),
                    needed,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes(f: PixelFormat, w: u32, h: u32) -> Vec<(usize, usize)> {
        f.plane_sizes(w, h)
            .into_iter()
            .map(|s| (s.row_bytes, s.rows))
            .collect()
    }

    #[test]
    fn plane_sizes_even_and_odd() {
        assert_eq!(sizes(PixelFormat::Nv12, 640, 360), [(640, 360), (640, 180)]);
        assert_eq!(
            sizes(PixelFormat::I420, 640, 360),
            [(640, 360), (320, 180), (320, 180)]
        );
        assert_eq!(sizes(PixelFormat::Nv12, 641, 361), [(641, 361), (642, 181)]);
        assert_eq!(
            sizes(PixelFormat::I420, 641, 361),
            [(641, 361), (321, 181), (321, 181)]
        );
    }

    #[test]
    fn black_frames_are_valid() {
        for f in [PixelFormat::Nv12, PixelFormat::I420] {
            for (w, h) in [(2560, 1440), (640, 360), (1, 1), (641, 361)] {
                let frame = Frame::black(w, h, f, ColorRange::Full);
                assert_eq!(frame.validate(), Ok(()), "{f:?} {w}x{h}");
            }
        }
        let limited = Frame::black(4, 2, PixelFormat::I420, ColorRange::Limited);
        assert_eq!(limited.planes[0].data[0], 16);
        assert_eq!(limited.planes[1].data[0], 128);
    }

    #[test]
    fn padded_stride_is_valid() {
        let mut f = Frame::black(640, 360, PixelFormat::Nv12, ColorRange::Limited);
        // Вирівнювання рядків до 704 байт; останній рядок без хвоста.
        for (plane, rows) in f.planes.iter_mut().zip([360usize, 180]) {
            plane.stride = 704;
            plane.data = vec![0; 704 * (rows - 1) + 640];
        }
        assert_eq!(f.validate(), Ok(()));
    }

    #[test]
    fn invalid_frames() {
        let ok = Frame::black(640, 360, PixelFormat::I420, ColorRange::Full);

        let mut f = ok.clone();
        f.width = 0;
        assert_eq!(f.validate(), Err(FrameError::EmptySize(0, 360)));

        let mut f = ok.clone();
        f.planes.pop();
        assert!(matches!(
            f.validate(),
            Err(FrameError::PlaneCount {
                expected: 3,
                actual: 2,
                ..
            })
        ));

        let mut f = ok.clone();
        f.planes[1].stride = 100;
        assert!(matches!(
            f.validate(),
            Err(FrameError::Stride { plane: 1, .. })
        ));

        let mut f = ok;
        f.planes[2].data.truncate(10);
        assert!(matches!(
            f.validate(),
            Err(FrameError::Short { plane: 2, .. })
        ));
    }
}
