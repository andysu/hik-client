//! Значки замість написів (Фаза 8.9): шрифт Phosphor Fill, колір за змістом дії, підпис —
//! лише в підказці при наведенні.

pub use egui_phosphor::fill as ph;

/// Розмір значка і найменша сторона кнопки.
pub const SIZE: f32 = 18.0;
pub const BUTTON: f32 = 28.0;

/// Зміст дії — від нього колір значка. Кожен колір має одне значення (аудит 8.9.1):
/// решта дій — нейтральні.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Нейтральний: навігація, перемикачі вигляду, скасування, меню.
    Nav,
    /// Зелений: почати чи підтвердити (відтворити, відкрити, зберегти, увійти, додати).
    Go,
    /// Бурштиновий: лише пауза.
    Hold,
    /// Блакитний: архів і медіа (знімок, відео, записи).
    Media,
    /// Червоний: лише видалення.
    Danger,
}

impl Tone {
    #[cfg(test)]
    pub const ALL: [Tone; 5] = [Tone::Nav, Tone::Go, Tone::Hold, Tone::Media, Tone::Danger];

    /// Колір на темному (`dark`) чи світлому тлі.
    pub fn color(self, dark: bool) -> egui::Color32 {
        use egui::Color32 as C;
        if dark {
            match self {
                Tone::Nav => C::from_gray(235),
                Tone::Go => C::from_rgb(0x4a, 0xde, 0x80),
                Tone::Hold => C::from_rgb(0xfb, 0xbf, 0x24),
                Tone::Media => C::from_rgb(0x38, 0xbd, 0xf8),
                // Світліший за 0xf87171 (3,75:1 на наведеній кнопці): тепер ≥ 5,4:1.
                Tone::Danger => C::from_rgb(0xfc, 0xa5, 0xa5),
            }
        } else {
            match self {
                Tone::Nav => C::from_gray(55),
                Tone::Go => C::from_rgb(0x15, 0x80, 0x3d),
                Tone::Hold => C::from_rgb(0xa1, 0x4a, 0x07),
                Tone::Media => C::from_rgb(0x03, 0x69, 0xa1),
                Tone::Danger => C::from_rgb(0xb9, 0x1c, 0x1c),
            }
        }
    }
}

/// Додати шрифт значків до шрифтів `egui`.
pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Fill);
    ctx.set_fonts(fonts);
}

fn widget(ui: &egui::Ui, icon: &str, tone: Tone) -> egui::Button<'static> {
    let text = egui::RichText::new(icon.to_string())
        .size(SIZE)
        .color(tone.color(ui.visuals().dark_mode));
    egui::Button::new(text).min_size(egui::vec2(BUTTON, BUTTON))
}

/// Кнопка-значок; `hint` — підпис у підказці (з клавішею).
pub fn button(ui: &mut egui::Ui, icon: &str, tone: Tone, hint: &str) -> egui::Response {
    let b = widget(ui, icon, tone);
    ui.add(b).on_hover_text(hint)
}

/// Кнопка-значок, яку можна вимкнути; `disabled` — підказка, чому вимкнена.
pub fn button_enabled(
    ui: &mut egui::Ui,
    enabled: bool,
    icon: &str,
    tone: Tone,
    hint: &str,
    disabled: &str,
) -> egui::Response {
    let b = widget(ui, icon, tone);
    ui.add_enabled(enabled, b)
        .on_hover_text(hint)
        .on_disabled_hover_text(disabled)
}

/// Перемикач-значок. Увімкнений — на тлі вибору, значок кольору тексту вибору (колір
/// змісту на синьому тлі читався б погано).
pub fn toggle(ui: &mut egui::Ui, on: bool, icon: &str, tone: Tone, hint: &str) -> egui::Response {
    let b = if on {
        let text = egui::RichText::new(icon.to_string())
            .size(SIZE)
            .color(ui.visuals().selection.stroke.color);
        egui::Button::new(text)
            .min_size(egui::vec2(BUTTON, BUTTON))
            .selected(true)
    } else {
        widget(ui, icon, tone)
    };
    ui.add(b).on_hover_text(hint)
}

/// Перемикач-значок, який можна вимкнути; `disabled` — підказка, чому вимкнений.
pub fn toggle_enabled(
    ui: &mut egui::Ui,
    enabled: bool,
    on: bool,
    icon: &str,
    tone: Tone,
    hint: &str,
    disabled: &str,
) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| toggle(ui, on, icon, tone, hint))
        .inner
        .on_disabled_hover_text(disabled)
}

/// Кнопка-значок у заданому прямокутнику (панель архіву).
pub fn put(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    enabled: bool,
    icon: &str,
    tone: Tone,
    hint: &str,
) -> egui::Response {
    let b = widget(ui, icon, tone);
    ui.add_enabled_ui(enabled, |ui| ui.put(rect, b).on_hover_text(hint))
        .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: egui::Color32) -> f64 {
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

    /// Колір `fg` (передмножений на альфу `a`) поверх непрозорого `bg`.
    fn blend(fg: u8, bg: u8, a: u8) -> u8 {
        (u16::from(fg) + u16::from(bg) * u16::from(255 - a) / 255).min(255) as u8
    }

    fn contrast(a: egui::Color32, b: egui::Color32) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// Значок — графічний елемент керування: щонайменше 3:1 до тла кнопки (WCAG 1.4.11);
    /// тло натиснутої кнопки — мить, його не враховано.
    #[test]
    fn icon_colors_contrast_with_buttons() {
        for dark in [true, false] {
            let v = crate::menu::visuals(dark);
            for bg in [
                v.panel_fill,
                v.widgets.inactive.weak_bg_fill,
                v.widgets.hovered.weak_bg_fill,
            ] {
                for tone in Tone::ALL {
                    let c = contrast(tone.color(dark), bg);
                    assert!(c >= 3.0, "темна={dark} {tone:?} на {bg:?}: {c:.2}");
                }
            }
            // Червоний на темній кнопці не тьмяніший за вимкнений нейтральний значок.
            if dark {
                let bg = v.widgets.inactive.weak_bg_fill;
                let off = Tone::Nav.color(true).gamma_multiply(v.disabled_alpha());
                let off = contrast(
                    egui::Color32::from_rgb(
                        blend(off.r(), bg.r(), off.a()),
                        blend(off.g(), bg.g(), off.a()),
                        blend(off.b(), bg.b(), off.a()),
                    ),
                    bg,
                );
                assert!(contrast(Tone::Danger.color(true), bg) > off);
                // Аудит 8.9.1: червоний ≈5:1 і на звичайній, і на наведеній кнопці.
                for bg in [bg, v.widgets.hovered.weak_bg_fill] {
                    let c = contrast(Tone::Danger.color(true), bg);
                    assert!(c >= 5.0, "червоний на {bg:?}: {c:.2}");
                }
            }
            let c = contrast(v.selection.stroke.color, v.selection.bg_fill);
            assert!(c >= 3.0, "темна={dark} увімкнений перемикач: {c:.2}");
        }
    }

    #[test]
    fn icons_render_from_the_font() {
        let ctx = egui::Context::default();
        install(&ctx);
        // Шрифти завантажуються в першому кадрі.
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        let font = egui::FontId::proportional(SIZE);
        let icons = [
            ph::PLAY,
            ph::PAUSE,
            ph::CAMERA,
            ph::FILM_STRIP,
            ph::LIST,
            ph::TRASH,
        ];
        let missing: Vec<&str> = ctx.fonts_mut(|f| {
            icons
                .into_iter()
                .filter(|i| !f.has_glyph(&font, i.chars().next().unwrap()))
                .collect()
        });
        assert!(missing.is_empty(), "немає гліфів: {missing:?}");
        // Звичайний текст після шрифту значків лишається.
        assert!(ctx.fonts_mut(|f| f.has_glyph(&font, 'ї')));
    }
}
