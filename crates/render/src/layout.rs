//! Розміщення кадру у вікні зі збереженням співвідношення сторін і розкладка сітки плиток.

/// Прямокутник у пікселях цілі рендера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Найбільший прямокутник із пропорціями кадру `src`, що вміщується в `dst`, по центру;
/// решта — смуги по краях. Пікселі вважаються квадратними (так у потоках Hikvision).
/// Межі округлюються до цілих пікселів, щоб краї кадру не розмивались.
pub fn fit(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Rect {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Rect {
            x: 0,
            y: 0,
            w: dst_w,
            h: dst_h,
        };
    }
    let (sw, sh, dw, dh) = (
        u64::from(src_w),
        u64::from(src_h),
        u64::from(dst_w),
        u64::from(dst_h),
    );
    // Порівняння пропорцій без дробів: sw/sh > dw/dh ⇔ sw·dh > dw·sh.
    let (w, h) = if sw * dh > dw * sh {
        // Кадр ширший за вікно: смуги зверху і знизу.
        (dw, ((dw * sh + sw / 2) / sw).clamp(1, dh))
    } else {
        // Кадр вужчий: смуги зліва і справа.
        (((dh * sw + sh / 2) / sh).clamp(1, dw), dh)
    };
    Rect {
        x: ((dw - w) / 2) as u32,
        y: ((dh - h) / 2) as u32,
        w: w as u32,
        h: h as u32,
    }
}

/// Найбільше плиток у сітці (реєстратори до 32 каналів).
pub const MAX_TILES: usize = 32;

/// Стовпців і рядків сітки для `n` плиток: 1, 2×2, 3×3 або 4×4 (більше 16 — 4×4).
pub fn grid_dims(n: usize) -> (u32, u32) {
    match n {
        0 | 1 => (1, 1),
        2..=4 => (2, 2),
        5..=9 => (3, 3),
        _ => (4, 4),
    }
}

/// Комірки сітки `cols × rows` у прямокутнику `w × h` з проміжком `gap` між ними, по рядках
/// зліва направо. Межі цілочислові, без розривів: сума ширин комірок і проміжків дорівнює `w`.
/// Якщо проміжки не вміщуються, їх немає.
pub fn grid(cols: u32, rows: u32, w: u32, h: u32, gap: u32) -> Vec<Rect> {
    let cols = cols.max(1);
    let rows = rows.max(1);
    let gap_x = if gap * (cols - 1) < w { gap } else { 0 };
    let gap_y = if gap * (rows - 1) < h { gap } else { 0 };
    // Межі i-ї комірки вздовж осі довжини `len`, поділеної на `n` частин.
    let span = |i: u32, n: u32, len: u32, gap: u32| {
        let avail = u64::from(len - gap * (n - 1));
        let a = (u64::from(i) * avail / u64::from(n)) as u32;
        let b = (u64::from(i + 1) * avail / u64::from(n)) as u32;
        (a + i * gap, b - a)
    };
    let mut cells = Vec::with_capacity((cols * rows) as usize);
    for r in 0..rows {
        let (y, ch) = span(r, rows, h, gap_y);
        for c in 0..cols {
            let (x, cw) = span(c, cols, w, gap_x);
            cells.push(Rect { x, y, w: cw, h: ch });
        }
    }
    cells
}

impl Rect {
    /// Чи точка (у пікселях) всередині прямокутника.
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= f64::from(self.x)
            && y >= f64::from(self.y)
            && x < f64::from(self.x + self.w)
            && y < f64::from(self.y + self.h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: u32, y: u32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn same_aspect_fills() {
        assert_eq!(fit(2560, 1440, 1280, 720), r(0, 0, 1280, 720));
        assert_eq!(fit(640, 360, 1920, 1080), r(0, 0, 1920, 1080));
    }

    #[test]
    fn letterbox_and_pillarbox() {
        // 16:9 у 4:3 — смуги зверху і знизу.
        assert_eq!(fit(1920, 1080, 1024, 768), r(0, 96, 1024, 576));
        // 4:3 у 16:9 — смуги зліва і справа.
        assert_eq!(fit(704, 576, 1920, 1080), r(300, 0, 1320, 1080));
        // Вузьке вікно.
        assert_eq!(fit(2560, 1440, 300, 1000), r(0, 415, 300, 169));
    }

    #[test]
    fn degenerate_sizes() {
        assert_eq!(fit(0, 0, 800, 600), r(0, 0, 800, 600));
        assert_eq!(fit(640, 360, 0, 0), r(0, 0, 0, 0));
        // Дуже витягнутий кадр не дає нульової висоти.
        assert_eq!(fit(10_000, 1, 100, 100).h, 1);
    }

    #[test]
    fn stays_inside_target() {
        for (sw, sh) in [(640, 360), (2560, 1440), (704, 576), (641, 361), (1, 1)] {
            for (dw, dh) in [(1, 1), (333, 777), (1920, 1080), (3840, 1600), (17, 9)] {
                let f = fit(sw, sh, dw, dh);
                assert!(
                    f.x + f.w <= dw && f.y + f.h <= dh,
                    "{sw}x{sh} у {dw}x{dh}: {f:?}"
                );
                assert!(f.w == dw || f.h == dh, "{sw}x{sh} у {dw}x{dh}: {f:?}");
            }
        }
    }

    #[test]
    fn grid_dims_by_count() {
        let dims: Vec<_> = [0, 1, 2, 4, 5, 9, 10, 16, 20]
            .iter()
            .map(|&n| grid_dims(n))
            .collect();
        assert_eq!(
            dims,
            [
                (1, 1),
                (1, 1),
                (2, 2),
                (2, 2),
                (3, 3),
                (3, 3),
                (4, 4),
                (4, 4),
                (4, 4)
            ]
        );
    }

    #[test]
    fn grid_cells_cover_without_overlap() {
        assert_eq!(
            grid(2, 2, 100, 50, 2),
            [
                r(0, 0, 49, 24),
                r(51, 0, 49, 24),
                r(0, 26, 49, 24),
                r(51, 26, 49, 24)
            ]
        );
        for (cols, rows) in [(1, 1), (2, 2), (3, 3), (4, 4)] {
            for (w, h) in [(1920, 1080), (1001, 777), (17, 9), (3, 3), (0, 0)] {
                for gap in [0, 2, 5] {
                    let cells = grid(cols, rows, w, h, gap);
                    assert_eq!(cells.len(), (cols * rows) as usize);
                    // Рядок комірок займає всю ширину, стовпець — усю висоту.
                    let row = &cells[..cols as usize];
                    let last = row[row.len() - 1];
                    assert_eq!(
                        last.x + last.w,
                        w,
                        "{cols}x{rows} у {w}x{h}, проміжок {gap}"
                    );
                    let bottom = cells[cells.len() - 1];
                    assert_eq!(bottom.y + bottom.h, h);
                    for pair in row.windows(2) {
                        assert!(pair[0].x + pair[0].w <= pair[1].x);
                    }
                    // Комірки майже однакові (різниця — до пікселя).
                    let ws: Vec<_> = row.iter().map(|c| c.w).collect();
                    assert!(ws.iter().max().unwrap() - ws.iter().min().unwrap() <= 1);
                }
            }
        }
    }

    #[test]
    fn contains_point() {
        let c = r(10, 20, 30, 40);
        assert!(c.contains(10.0, 20.0));
        assert!(c.contains(39.9, 59.9));
        assert!(!c.contains(40.0, 30.0));
        assert!(!c.contains(9.9, 30.0));
    }
}
