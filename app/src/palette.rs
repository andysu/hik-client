//! Кольори екрана перегляду для темної і світлої теми (8.7.7): підкладки над відео,
//! текст на них, рамка вибору, шкала часу, проміжки між плитками.
//!
//! Підкладка напівпрозора, тож її фактичне тло залежить від кадру під нею. Контраст
//! перевіряється в найгіршому випадку — над чорним і над білим кадром (тест нижче).

use egui::Color32 as C;

pub struct Palette {
    /// Підкладка під текстом і панелями над відео.
    pub plate: C,
    /// Основний текст на підкладці.
    pub text: C,
    /// Другорядний текст: стан камери, позначки шкали, підказка клавіш.
    pub muted: C,
    /// Стан, що потребує уваги («помилка», «немає сигналу»).
    pub warn: C,
    /// Затінений текст (час, поки виконується крок): навмисно слабкий.
    pub dim: C,
    /// Вуаль над застиглим кадром і над перетягуваною плиткою.
    pub veil: C,
    /// Рамка вибраної плитки, записи на шкалі, штрихування.
    pub accent: C,
    /// Смуга під рамкою вибору: рамку видно на будь-якому кадрі.
    pub under: C,
    /// Тло смуги шкали часу.
    pub bar: C,
    /// Проміжки без списку записів на шкалі (під штрихуванням).
    pub unlisted: C,
    /// Лінія позиції на шкалі.
    pub playhead: C,
    /// Проміжки між плитками (непрозорий).
    pub gap: C,
    /// Рамка плитки з подією, що триває (Фаза 9).
    pub alarm: C,
}

pub const DARK: Palette = Palette {
    plate: C::from_black_alpha(176),
    text: C::WHITE,
    muted: C::from_gray(200),
    warn: C::from_rgb(255, 190, 90),
    dim: C::from_gray(110),
    veil: C::from_black_alpha(140),
    accent: C::from_rgb(90, 160, 255),
    under: C::from_black_alpha(200),
    bar: C::from_gray(55),
    unlisted: C::from_gray(90),
    playhead: C::WHITE,
    // Як раніше на цілі без sRGB (лінійне 0,02, записане як є): майже чорні.
    gap: C::from_gray(5),
    alarm: C::from_rgb(255, 90, 90),
};

pub const LIGHT: Palette = Palette {
    plate: C::from_rgba_premultiplied(200, 200, 200, 200),
    text: C::from_gray(20),
    muted: C::from_gray(60),
    warn: C::from_rgb(124, 45, 18),
    dim: C::from_gray(150),
    veil: C::from_rgba_premultiplied(140, 140, 140, 140),
    accent: C::from_rgb(0, 90, 200),
    under: C::from_rgba_premultiplied(220, 220, 220, 220),
    bar: C::from_gray(205),
    unlisted: C::from_gray(175),
    playhead: C::from_gray(20),
    gap: C::from_gray(215),
    alarm: C::from_rgb(190, 20, 20),
};

/// Палітра теми: `dark` — темна.
pub fn of(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}

/// Палітра поточної теми `egui`.
pub fn of_ctx(ctx: &egui::Context) -> &'static Palette {
    of(ctx.theme() == egui::Theme::Dark)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: C) -> f64 {
        let f = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }

    fn contrast(a: C, b: C) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// Напівпрозорий (передмножений) `fg` поверх непрозорого `bg`.
    fn over(fg: C, bg: C) -> C {
        let a = u16::from(fg.a());
        let mix = |f: u8, b: u8| (u16::from(f) + u16::from(b) * (255 - a) / 255).min(255) as u8;
        C::from_rgb(
            mix(fg.r(), bg.r()),
            mix(fg.g(), bg.g()),
            mix(fg.b(), bg.b()),
        )
    }

    /// Текст на підкладці — щонайменше 4,5:1 над чорним і над білим кадром; рамка вибору
    /// і позиція на шкалі — щонайменше 3:1 до свого тла.
    #[test]
    fn overlay_contrast_on_any_frame() {
        for (name, p) in [("темна", &DARK), ("світла", &LIGHT)] {
            for frame in [C::BLACK, C::WHITE] {
                let bg = over(p.plate, frame);
                for (what, c) in [
                    ("текст", p.text),
                    ("другорядний", p.muted),
                    ("увага", p.warn),
                ] {
                    let r = contrast(c, bg);
                    assert!(r >= 4.5, "{name}: {what} на кадрі {frame:?}: {r:.2}");
                }
                for (what, c) in [("рамка вибору", p.accent), ("рамка події", p.alarm)]
                {
                    let r = contrast(c, over(p.under, frame));
                    assert!(r >= 3.0, "{name}: {what} на кадрі {frame:?}: {r:.2}");
                }
            }
            // Шкала — на непрозорому тлі смуги.
            for (what, c) in [("запис", p.accent), ("позиція", p.playhead)] {
                let r = contrast(c, p.bar);
                assert!(r >= 3.0, "{name}: {what} на смузі: {r:.2}");
            }
            assert_eq!(p.gap.a(), 255, "{name}: проміжки непрозорі");
        }
    }
}
