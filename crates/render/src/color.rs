//! Перетворення YUV → RGB: коефіцієнти для шейдера і еталонний розрахунок на процесорі.
//!
//! Значення текстур нормовані до 0–1 (`t = код / 255`). Шейдер обчислює
//! `rgb = M · (t − offset)`, де `M` уже містить масштаб діапазону.

use hikview_stream::{ColorMatrix, ColorRange};

/// Коефіцієнти перетворення.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YuvToRgb {
    /// Рядки матриці для R, G, B; стовпці — Y, U (Cb), V (Cr).
    pub rows: [[f32; 3]; 3],
    /// Зсув Y, U, V у нормованих значеннях.
    pub offset: [f32; 3],
}

/// Коефіцієнти для діапазону і матриці.
pub fn yuv_to_rgb(range: ColorRange, matrix: ColorMatrix) -> YuvToRgb {
    let (kr, kb) = match matrix {
        ColorMatrix::Bt601 => (0.299_f64, 0.114_f64),
        ColorMatrix::Bt709 => (0.2126, 0.0722),
    };
    let kg = 1.0 - kr - kb;
    // Масштаб від нормованого коду текстури до Y' (0–1) і Cb/Cr (−0,5…0,5).
    let (sy, sc, oy) = match range {
        ColorRange::Limited => (255.0 / 219.0, 255.0 / 224.0, 16.0 / 255.0),
        ColorRange::Full => (1.0, 1.0, 0.0),
    };
    let oc = 128.0 / 255.0;
    let rv = 2.0 * (1.0 - kr);
    let bu = 2.0 * (1.0 - kb);
    let gu = -bu * kb / kg;
    let gv = -rv * kr / kg;
    let rows = [
        [sy, 0.0, sc * rv],
        [sy, sc * gu, sc * gv],
        [sy, sc * bu, 0.0],
    ]
    .map(|row| row.map(|v| v as f32));
    YuvToRgb {
        rows,
        offset: [oy as f32, oc as f32, oc as f32],
    }
}

impl YuvToRgb {
    /// Еталонне перетворення одного пікселя (так само, як шейдер), RGB у 0–1.
    pub fn apply(&self, y: u8, u: u8, v: u8) -> [f32; 3] {
        let t = [y, u, v].map(|c| f32::from(c) / 255.0);
        let d = [0, 1, 2].map(|i| t[i] - self.offset[i]);
        self.rows
            .map(|row| (row[0] * d[0] + row[1] * d[1] + row[2] * d[2]).clamp(0.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3], eps: f32) -> bool {
        a.iter().zip(&b).all(|(x, y)| (x - y).abs() <= eps)
    }

    #[test]
    fn black_and_white() {
        for m in [ColorMatrix::Bt601, ColorMatrix::Bt709] {
            let lim = yuv_to_rgb(ColorRange::Limited, m);
            assert!(close(lim.apply(16, 128, 128), [0.0; 3], 1e-3));
            assert!(close(lim.apply(235, 128, 128), [1.0; 3], 1e-3));
            let full = yuv_to_rgb(ColorRange::Full, m);
            assert!(close(full.apply(0, 128, 128), [0.0; 3], 1e-3));
            assert!(close(full.apply(255, 128, 128), [1.0; 3], 1e-3));
        }
    }

    #[test]
    fn primaries_limited_range() {
        // Коди основних кольорів 75 % і 100 % у стандартах BT.601 і BT.709 (8 біт, обмежений діапазон).
        let bt601 = yuv_to_rgb(ColorRange::Limited, ColorMatrix::Bt601);
        assert!(close(bt601.apply(81, 90, 240), [1.0, 0.0, 0.0], 0.02));
        assert!(close(bt601.apply(145, 54, 34), [0.0, 1.0, 0.0], 0.02));
        assert!(close(bt601.apply(41, 240, 110), [0.0, 0.0, 1.0], 0.02));
        let bt709 = yuv_to_rgb(ColorRange::Limited, ColorMatrix::Bt709);
        assert!(close(bt709.apply(63, 102, 240), [1.0, 0.0, 0.0], 0.02));
        assert!(close(bt709.apply(173, 42, 26), [0.0, 1.0, 0.0], 0.02));
        assert!(close(bt709.apply(32, 240, 118), [0.0, 0.0, 1.0], 0.02));
    }

    #[test]
    fn full_range_red_bt601() {
        // JPEG (повний діапазон, BT.601): червоний — Y 76, Cb 85, Cr 255.
        let full = yuv_to_rgb(ColorRange::Full, ColorMatrix::Bt601);
        assert!(close(full.apply(76, 85, 255), [1.0, 0.0, 0.0], 0.02));
    }
}
