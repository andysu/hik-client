//! Розміщення кадру у вікні зі збереженням співвідношення сторін.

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
}
