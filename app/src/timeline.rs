//! Шкала архіву: час ↔ координати, відрізки запису, переходи через прогалини, розкладка
//! панелі. Без egui і стану застосунку, щоб усе перевірялося тестами.

/// Мілісекунд у добі.
pub const DAY_MS: i64 = 86_400_000;
/// Ширина вікна шкали в масштабі «година».
const HOUR_MS: i64 = 3_600_000;

/// Масштаб шкали.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Zoom {
    #[default]
    Day,
    Hour,
}

impl Zoom {
    pub fn toggle(self) -> Self {
        match self {
            Self::Day => Self::Hour,
            Self::Hour => Self::Day,
        }
    }
}

/// Проміжок часу, мс від 1970-01-01 у часі реєстратора; `end` не входить.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: i64,
    pub end: i64,
}

impl Span {
    pub fn len(&self) -> i64 {
        self.end - self.start
    }

    pub fn contains(&self, t: i64) -> bool {
        t >= self.start && t < self.end
    }
}

/// Що видно на шкалі: доба або година навколо позиції в межах доби.
pub fn window(day_start: i64, zoom: Zoom, position: Option<i64>) -> Span {
    match zoom {
        Zoom::Day => Span {
            start: day_start,
            end: day_start + DAY_MS,
        },
        Zoom::Hour => {
            let centre = position.unwrap_or(day_start + DAY_MS / 2);
            let start = (centre - HOUR_MS / 2).clamp(day_start, day_start + DAY_MS - HOUR_MS);
            Span {
                start,
                end: start + HOUR_MS,
            }
        }
    }
}

/// Координата `x` у смузі шкали `[left, left + width)` → час.
pub fn time_at(x: f32, left: f32, width: f32, w: Span) -> i64 {
    let f = ((x - left) / width.max(1.0)).clamp(0.0, 1.0) as f64;
    w.start + (f * w.len() as f64) as i64
}

/// Час → координата в смузі шкали (поза вікном — за краєм смуги).
pub fn x_at(t: i64, left: f32, width: f32, w: Span) -> f32 {
    left + ((t - w.start) as f64 / w.len().max(1) as f64) as f32 * width
}

/// Відрізки пошуку перекриваються (15-хвилинні файли і відрізки подій): об'єднати
/// в упорядковані проміжки без перекриттів. Сусідні з розривом до `join` мс теж
/// зливаються: секундні розриви між файлами на шкалі не видно, а реєстратор їх перескакує.
pub fn merge(mut spans: Vec<Span>, join: i64) -> Vec<Span> {
    spans.retain(|s| s.end > s.start);
    spans.sort_by_key(|s| s.start);
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for s in spans {
        match out.last_mut() {
            Some(last) if s.start <= last.end + join => last.end = last.end.max(s.end),
            _ => out.push(s),
        }
    }
    out
}

/// Куди насправді перейти, якщо `t` у прогалині запису.
///
/// Реєстратор зі старту в прогалині сам починає з наступного запису, але позиція тоді
/// була б часом прогалини (Фаза 7.1). Тому вперед — до початку наступного запису;
/// назад — до останніх `back` мс попереднього запису, щоб перемотка назад не
/// стрибала знову вперед. `None` — запису в цьому напрямку немає.
pub fn snap(t: i64, records: &[Span], forward: bool, back: i64) -> Option<i64> {
    if records.is_empty() || records.iter().any(|s| s.contains(t)) {
        return Some(t);
    }
    if forward {
        records.iter().find(|s| s.start > t).map(|s| s.start)
    } else {
        records
            .iter()
            .rev()
            .find(|s| s.end <= t)
            .map(|s| (s.end - back).max(s.start))
    }
}

/// Позначки шкали: (час, підпис). Доба — кожні 3 год, година — кожні 10 хв.
pub fn ticks(w: Span, day_start: i64) -> Vec<(i64, String)> {
    let step = if w.len() > HOUR_MS {
        3 * HOUR_MS
    } else {
        10 * 60_000
    };
    let first = day_start + (w.start - day_start + step - 1).div_euclid(step) * step;
    (0..)
        .map(|k| first + k * step)
        .take_while(|&t| t <= w.end)
        .map(|t| {
            let m = (t - day_start).div_euclid(60_000);
            (t, format!("{:02}:{:02}", m / 60, m % 60))
        })
        .collect()
}

/// Прямокутник у логічних пікселях.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    #[cfg(test)]
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// Розкладка панелі архіву внизу вікна.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    /// Уся панель (підкладка).
    pub panel: Area,
    pub prev: Area,
    pub date: Area,
    pub next: Area,
    pub today: Area,
    pub zoom: Area,
    /// Перемикання камери, перехід до часу, «Наживо» — праворуч у першому рядку (7.5);
    /// у вузькому вікні (менше [`WIDE`]) їх немає (ширина 0).
    pub cam_prev: Area,
    pub cam_next: Area,
    pub goto: Area,
    pub live: Area,
    /// Рядок стану між кнопками: камера, позиція, швидкість, пошук.
    pub status: Area,
    /// Другий рядок: відтворення, покроковий перегляд, стоп-кадр, збереження відео.
    pub controls: Area,
    /// Смуга відрізків; під нею — підписи позначок.
    pub bar: Area,
    pub labels: Area,
    /// Підказка клавіш.
    pub hint: Area,
}

const PAD: f32 = 8.0;
const ROW: f32 = 28.0;
const BAR: f32 = 22.0;
const LABELS: f32 = 16.0;
const HINT: f32 = 16.0;
/// Ширина вікна, з якої в першому рядку є перемикання камери, перехід до часу і «Наживо».
pub const WIDE: f32 = 560.0;
/// Ширина поля «перейти до часу».
const GOTO: f32 = 76.0;

/// Розкладка для вікна `width`×`height` логічних пікселів.
pub fn layout(width: f32, height: f32) -> Layout {
    let panel_h = PAD + ROW + 4.0 + ROW + 6.0 + BAR + LABELS + HINT + PAD;
    let panel = Area {
        x: 0.0,
        y: (height - panel_h).max(0.0),
        w: width,
        h: panel_h.min(height),
    };
    let row_y = panel.y + PAD;
    let button = |x: f32, w: f32| Area {
        x,
        y: row_y,
        w,
        h: ROW,
    };
    // Кнопки — значки 28×28 (Фаза 8.9).
    let prev = button(PAD, 28.0);
    let date = button(prev.x + prev.w + 4.0, 92.0);
    let next = button(date.x + date.w + 4.0, 28.0);
    let today = button(next.x + next.w + 8.0, 28.0);
    let zoom = button((width - PAD - 28.0).max(today.x + today.w + 8.0), 28.0);
    let (cam_prev, cam_next, goto, live) = if width >= WIDE {
        let live = button(zoom.x - 8.0 - 28.0, 28.0);
        let goto = button(live.x - 8.0 - GOTO, GOTO);
        let cam_next = button(goto.x - 8.0 - 28.0, 28.0);
        let cam_prev = button(cam_next.x - 4.0 - 28.0, 28.0);
        (cam_prev, cam_next, goto, live)
    } else {
        let none = button(zoom.x, 0.0);
        (none, none, none, none)
    };
    let status_x = today.x + today.w + 12.0;
    let status = button(status_x, (cam_prev.x - 12.0 - status_x).max(0.0));
    let controls = Area {
        x: PAD,
        y: row_y + ROW + 4.0,
        w: (width - 2.0 * PAD).max(1.0),
        h: ROW,
    };
    let bar = Area {
        x: PAD,
        y: controls.y + ROW + 6.0,
        w: (width - 2.0 * PAD).max(1.0),
        h: BAR,
    };
    let labels = Area {
        y: bar.y + BAR,
        h: LABELS,
        ..bar
    };
    let hint = Area {
        y: labels.y + LABELS,
        h: HINT,
        ..bar
    };
    Layout {
        panel,
        prev,
        date,
        next,
        today,
        zoom,
        cam_prev,
        cam_next,
        goto,
        live,
        status,
        controls,
        bar,
        labels,
        hint,
    }
}

/// Час доби з поля «перейти до часу»: `ГГ:ХХ` чи `ГГ:ХХ:СС` (також `ГГ.ХХ`, `ГГХХ`),
/// мс від початку доби.
pub fn parse_clock(text: &str) -> Option<i64> {
    let t = text.trim();
    let parts: Vec<&str> = if t.contains([':', '.']) {
        t.split([':', '.']).collect()
    } else if t.len() == 4 || t.len() == 6 {
        // `1430`, `143005`
        (0..t.len())
            .step_by(2)
            .map(|i| t.get(i..i + 2).unwrap_or(""))
            .collect()
    } else if t.len() <= 2 {
        vec![t]
    } else {
        return None;
    };
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut n = [0i64; 3];
    for (i, p) in parts.iter().enumerate() {
        if p.is_empty() || p.len() > 2 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        n[i] = p.parse().ok()?;
    }
    let [h, m, sec] = n;
    (h < 24 && m < 60 && sec < 60).then_some(((h * 60 + m) * 60 + sec) * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: i64 = 1_000 * DAY_MS;

    fn sp(a: i64, b: i64) -> Span {
        Span { start: a, end: b }
    }

    #[test]
    fn hour_window_follows_position_inside_the_day() {
        assert_eq!(window(D, Zoom::Day, None), sp(D, D + DAY_MS));
        let h = window(D, Zoom::Hour, Some(D + 10 * HOUR_MS));
        assert_eq!(
            h,
            sp(
                D + 10 * HOUR_MS - HOUR_MS / 2,
                D + 10 * HOUR_MS + HOUR_MS / 2
            )
        );
        assert_eq!(window(D, Zoom::Hour, Some(D + 60_000)).start, D);
        assert_eq!(window(D, Zoom::Hour, Some(D + DAY_MS - 1)).end, D + DAY_MS);
        assert_eq!(Zoom::Day.toggle(), Zoom::Hour);
    }

    #[test]
    fn x_and_time_round_trip() {
        let w = sp(D, D + DAY_MS);
        assert_eq!(time_at(100.0, 100.0, 960.0, w), D);
        assert_eq!(time_at(580.0, 100.0, 960.0, w), D + DAY_MS / 2);
        // За межами смуги — край доби.
        assert_eq!(time_at(5000.0, 100.0, 960.0, w), D + DAY_MS);
        assert!((x_at(D + DAY_MS / 4, 100.0, 960.0, w) - 340.0).abs() < 0.01);
    }

    #[test]
    fn overlapping_segments_merge() {
        let got = merge(
            vec![
                sp(50, 60),
                sp(0, 10),
                sp(5, 20),
                sp(21, 30),
                sp(40, 40),
                sp(100, 90),
            ],
            1,
        );
        assert_eq!(got, vec![sp(0, 30), sp(50, 60)]);
        assert_eq!(
            merge(vec![sp(0, 10), sp(12, 20)], 1),
            vec![sp(0, 10), sp(12, 20)]
        );
    }

    #[test]
    fn snap_out_of_gaps() {
        let r = [sp(100, 200), sp(300, 400)];
        assert_eq!(snap(150, &r, true, 10), Some(150));
        assert_eq!(snap(250, &r, true, 10), Some(300));
        assert_eq!(snap(50, &r, true, 10), Some(100));
        assert_eq!(snap(450, &r, true, 10), None);
        assert_eq!(snap(250, &r, false, 10), Some(190));
        assert_eq!(snap(50, &r, false, 10), None);
        assert_eq!(snap(450, &r, false, 1000), Some(300));
        // Список ще не отримано — без змін.
        assert_eq!(snap(250, &[], true, 10), Some(250));
    }

    #[test]
    fn ticks_every_three_hours_or_ten_minutes() {
        let day = ticks(window(D, Zoom::Day, None), D);
        let labels: Vec<_> = day.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(
            labels,
            [
                "00:00", "03:00", "06:00", "09:00", "12:00", "15:00", "18:00", "21:00", "24:00"
            ]
        );
        let hour = ticks(
            sp(D + 10 * HOUR_MS + 5 * 60_000, D + 11 * HOUR_MS + 5 * 60_000),
            D,
        );
        assert_eq!(hour.first().map(|(_, l)| l.as_str()), Some("10:10"));
        assert_eq!(hour.last().map(|(_, l)| l.as_str()), Some("11:00"));
        assert_eq!(hour.len(), 6);
    }

    #[test]
    fn layout_fits_and_controls_do_not_overlap() {
        for (w, h) in [
            (1280.0, 720.0),
            (800.0, 600.0),
            (640.0, 360.0),
            (320.0, 240.0),
        ] {
            let l = layout(w, h);
            assert!(l.panel.y >= 0.0 && l.panel.y + l.panel.h <= h + 0.01);
            assert!(l.bar.x + l.bar.w <= w);
            for (a, b) in [
                (l.prev, l.date),
                (l.date, l.next),
                (l.next, l.today),
                (l.today, l.zoom),
            ] {
                assert!(a.x + a.w <= b.x, "{w}: {a:?} {b:?}");
            }
            if w >= WIDE {
                for (a, b) in [
                    (l.today, l.status),
                    (l.status, l.cam_prev),
                    (l.cam_prev, l.cam_next),
                    (l.cam_next, l.goto),
                    (l.goto, l.live),
                    (l.live, l.zoom),
                ] {
                    assert!(a.x + a.w <= b.x, "{w}: {a:?} {b:?}");
                }
                assert!(l.status.w >= 150.0, "{w}: рядок стану {}", l.status.w);
            } else {
                assert_eq!(l.goto.w, 0.0);
            }
            assert!(l.controls.y >= l.prev.y + l.prev.h && l.controls.y + l.controls.h <= l.bar.y);
            assert!(l.bar.contains(l.bar.x + 1.0, l.bar.y + 1.0));
            assert!(!l.bar.contains(l.bar.x + 1.0, l.labels.y + 1.0));
        }
    }

    #[test]
    fn clock_field() {
        assert_eq!(parse_clock("14:30"), Some((14 * 3600 + 30 * 60) * 1000));
        assert_eq!(
            parse_clock(" 7:05:09 "),
            Some((7 * 3600 + 5 * 60 + 9) * 1000)
        );
        assert_eq!(parse_clock("1430"), parse_clock("14:30"));
        assert_eq!(parse_clock("143005"), parse_clock("14:30:05"));
        assert_eq!(parse_clock("9"), Some(9 * 3600 * 1000));
        assert_eq!(parse_clock("14.30"), parse_clock("14:30"));
        for bad in [
            "", "24:00", "12:60", "12:00:60", "ab", "1:2:3:4", "123", "12::",
        ] {
            assert_eq!(parse_clock(bad), None, "{bad}");
        }
    }
}
