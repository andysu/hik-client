//! Сітка: вибір плитки (стрілки, плитка під курсором, сторінки), розкладки, порядок
//! показу камер і камери без галки (8.4.1).

use std::ops::Range;

use hikview_core::ui_state::Layout;
use hikview_render::Rect;

/// Готові розкладки: кількість камер, стовпці, рядки. Інші кількості — «Авто».
pub const PRESETS: [(u32, u32, u32); 10] = [
    (1, 1, 1),
    (4, 2, 2),
    (6, 3, 2),
    (8, 4, 2),
    (9, 3, 3),
    (10, 5, 2),
    (12, 4, 3),
    (16, 4, 4),
    (20, 5, 4),
    (25, 5, 5),
];

/// Пропорції відео, від яких рахується «Авто» (камери реєстраторів — 16:9).
pub const VIDEO_ASPECT: f64 = 16.0 / 9.0;

/// Стовпці і рядки для `n` камер у вікні `w × h`: найбільша сумарна площа відео з
/// пропорціями `aspect`, вписаного в клітинки; за рівності — менше порожніх клітинок,
/// потім більше стовпців (вікна зазвичай ширші, ніж вищі).
pub fn auto_dims(n: usize, w: f64, h: f64, aspect: f64) -> (u32, u32) {
    let n = n.max(1);
    let (w, h) = if w > 0.0 && h > 0.0 {
        (w, h)
    } else {
        (16.0, 9.0)
    };
    let mut best: Option<(f64, usize, usize, usize)> = None;
    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        // Зайвий стовпець, коли рядків стільки ж: ці клітинки лишаться порожніми.
        if cols > 1 && n.div_ceil(cols - 1) == rows {
            continue;
        }
        let (cw, ch) = (w / cols as f64, h / rows as f64);
        let vw = cw.min(ch * aspect);
        let area = n as f64 * vw * (vw / aspect);
        let empty = cols * rows - n;
        let better = match best {
            None => true,
            Some((a, e, c, _)) => {
                let eps = a.max(area) * 1e-9;
                area > a + eps
                    || ((area - a).abs() <= eps && (empty < e || (empty == e && cols > c)))
            }
        };
        if better {
            best = Some((area, empty, cols, rows));
        }
    }
    let (_, _, cols, rows) = best.expect("n ≥ 1");
    (cols as u32, rows as u32)
}

/// Стовпці і рядки розкладки для `n` показаних камер у вікні `w × h`.
pub fn dims(layout: Layout, n: usize, w: f64, h: f64) -> (u32, u32) {
    match layout {
        Layout::Grid { cols, rows } => (cols.max(1), rows.max(1)),
        Layout::Auto => auto_dims(n, w, h, VIDEO_ASPECT),
    }
}

/// Порядок показу і вибір камер. Індекси плиток (події кадрів, текстури) не змінюються:
/// перетягування міняє місцями позиції в `order`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct View {
    /// Усі плитки в порядку показу.
    order: Vec<usize>,
    /// Плитка без галки: не показується, потік не запущено.
    off: Vec<bool>,
}

impl View {
    pub fn new(n: usize) -> Self {
        Self {
            order: (0..n).collect(),
            off: vec![false; n],
        }
    }

    /// Порядок зі збереженого вигляду пристрою. `channels` — канал кожної плитки; плитки
    /// з каналом із `order` — у його порядку, решта (нові канали, джерела без каналу) — за
    /// ними у своєму порядку. Канали з `off` — без галки.
    pub fn from_saved(channels: &[Option<u32>], order: &[u32], off: &[u32]) -> Self {
        let rank = |c: Option<u32>| {
            c.and_then(|c| order.iter().position(|&o| o == c))
                .unwrap_or(usize::MAX)
        };
        let mut tiles: Vec<usize> = (0..channels.len()).collect();
        // Стабільне сортування: без рангу — у початковому порядку.
        tiles.sort_by_key(|&i| rank(channels[i]));
        Self {
            order: tiles,
            off: channels
                .iter()
                .map(|c| c.is_some_and(|c| off.contains(&c)))
                .collect(),
        }
    }

    /// Порядок і камери без галки для збереження: канали плиток (без каналу — пропускаються).
    /// Канали з попереднього збереження (`prev_order`, `prev_off`), яких зараз немає серед
    /// плиток (реєстратор тимчасово віддав неповний список), лишаються: у порядку — у кінці,
    /// без галки — як були.
    pub fn saved(
        &self,
        channels: &[Option<u32>],
        prev_order: &[u32],
        prev_off: &[u32],
    ) -> (Vec<u32>, Vec<u32>) {
        let present = |c: &u32| channels.contains(&Some(*c));
        let mut order: Vec<u32> = self
            .order
            .iter()
            .filter_map(|&i| channels.get(i).copied().flatten())
            .collect();
        order.extend(prev_order.iter().filter(|c| !present(c)));
        let mut off: Vec<u32> = (0..self.off.len())
            .filter(|&i| self.off[i])
            .filter_map(|i| channels.get(i).copied().flatten())
            .collect();
        off.extend(prev_off.iter().filter(|c| !present(c)));
        (order, off)
    }

    /// Усі плитки в порядку показу (і без галки).
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    pub fn is_on(&self, i: usize) -> bool {
        self.off.get(i).is_some_and(|off| !off)
    }

    pub fn set_on(&mut self, i: usize, on: bool) {
        if let Some(off) = self.off.get_mut(i) {
            *off = !on;
        }
    }

    /// Показані плитки (з галкою) у порядку показу.
    pub fn shown(&self) -> Vec<usize> {
        self.order
            .iter()
            .copied()
            .filter(|&i| self.is_on(i))
            .collect()
    }

    /// Позиція показаної плитки серед показаних.
    pub fn position(&self, i: usize) -> Option<usize> {
        self.shown().iter().position(|&t| t == i)
    }

    /// Поміняти місцями плитки `a` і `b`.
    pub fn swap(&mut self, a: usize, b: usize) {
        let pa = self.order.iter().position(|&t| t == a);
        let pb = self.order.iter().position(|&t| t == b);
        if let (Some(pa), Some(pb)) = (pa, pb) {
            self.order.swap(pa, pb);
        }
    }
}

/// Скільки останніх обмінів плиток можна скасувати.
pub const UNDO_LIMIT: usize = 20;

/// Історія обмінів плиток для скасування (Cmd/Ctrl+Z): пари індексів плиток.
/// Обмін — сам собі обернений, тож скасування — той самий обмін ще раз.
#[derive(Debug, Default)]
pub struct SwapHistory(Vec<(usize, usize)>);

impl SwapHistory {
    /// Запам'ятати обмін; найстаріший відкидається понад [`UNDO_LIMIT`].
    pub fn push(&mut self, a: usize, b: usize) {
        if self.0.len() == UNDO_LIMIT {
            self.0.remove(0);
        }
        self.0.push((a, b));
    }

    /// Останній обмін, який ще не скасовано.
    pub fn pop(&mut self) -> Option<(usize, usize)> {
        self.0.pop()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// Кількість сторінок для `n` плиток по `per_page` на сторінці (принаймні одна).
pub fn pages(n: usize, per_page: usize) -> usize {
    n.div_ceil(per_page.max(1)).max(1)
}

/// Сторінка, на якій плитка `i`.
pub fn page_of(i: usize, per_page: usize) -> usize {
    i / per_page.max(1)
}

/// Плитки сторінки `page` серед `n`.
pub fn page_range(page: usize, n: usize, per_page: usize) -> Range<usize> {
    let per_page = per_page.max(1);
    let start = (page * per_page).min(n);
    start..(start + per_page).min(n)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// Наступна вибрана плитка після стрілки `dir` у сітці з `cols` стовпців і `n` плиток.
/// На краю і на порожній комірці вибір не змінюється.
pub fn step(selected: usize, n: usize, cols: usize, dir: Dir) -> usize {
    let cols = cols.max(1);
    let next = match dir {
        Dir::Left if !selected.is_multiple_of(cols) => selected - 1,
        Dir::Right if selected % cols + 1 < cols => selected + 1,
        Dir::Up if selected >= cols => selected - cols,
        Dir::Down => selected + cols,
        _ => selected,
    };
    if next < n { next } else { selected }
}

/// Плитка під точкою (у пікселях) серед перших `n` комірок.
pub fn hit(cells: &[Rect], n: usize, x: f64, y: f64) -> Option<usize> {
    cells.iter().take(n).position(|c| c.contains(x, y))
}

#[cfg(test)]
mod tests {

    #[test]
    fn swap_history_undo_and_limit() {
        let mut v = View::new(4);
        let mut h = SwapHistory::default();
        v.swap(0, 3);
        h.push(0, 3);
        v.swap(1, 2);
        h.push(1, 2);
        assert_eq!(v.order(), &[3, 2, 1, 0]);
        // Скасування — у зворотному порядку, до початкового стану.
        let (a, b) = h.pop().unwrap();
        v.swap(a, b);
        assert_eq!(v.order(), &[3, 1, 2, 0]);
        let (a, b) = h.pop().unwrap();
        v.swap(a, b);
        assert_eq!(v.order(), &[0, 1, 2, 3]);
        assert_eq!(h.pop(), None);
        // Понад межу найстаріші відкидаються.
        for k in 0..UNDO_LIMIT + 5 {
            h.push(k, k + 1);
        }
        let mut n = 0;
        let mut last = None;
        while let Some(p) = h.pop() {
            last = Some(p);
            n += 1;
        }
        assert_eq!(n, UNDO_LIMIT);
        assert_eq!(last, Some((5, 6)));
        h.push(1, 2);
        h.clear();
        assert_eq!(h.pop(), None);
    }

    use super::*;
    use hikview_render::grid;

    #[test]
    fn auto_fills_the_window() {
        let wide = |n| auto_dims(n, 1920.0, 1080.0, VIDEO_ASPECT);
        assert_eq!(wide(0), (1, 1));
        assert_eq!(wide(1), (1, 1));
        // Дві камери в широкому вікні — поруч.
        assert_eq!(wide(2), (2, 1));
        assert_eq!(wide(3), (2, 2));
        assert_eq!(wide(4), (2, 2));
        assert_eq!(wide(5), (3, 2));
        assert_eq!(wide(6), (3, 2));
        assert_eq!(wide(8), (3, 3));
        assert_eq!(wide(9), (3, 3));
        assert_eq!(wide(12), (4, 3));
        assert_eq!(wide(14), (4, 4));
        assert_eq!(wide(16), (4, 4));
        assert_eq!(wide(18), (5, 4));
        assert_eq!(wide(22), (5, 5));
        assert_eq!(wide(25), (5, 5));
        // Високе вікно — камери одна під одною; дуже широке — в один ряд.
        assert_eq!(auto_dims(2, 800.0, 1200.0, VIDEO_ASPECT), (1, 2));
        assert_eq!(auto_dims(3, 3840.0, 720.0, VIDEO_ASPECT), (3, 1));
        // Широке вікно 21:9: 6 камер — 3×2, без порожніх клітинок.
        assert_eq!(auto_dims(6, 2560.0, 1080.0, VIDEO_ASPECT), (3, 2));
        // Розмір вікна невідомий — як 16:9.
        assert_eq!(auto_dims(4, 0.0, 0.0, VIDEO_ASPECT), (2, 2));
        // Жодного зайвого стовпця чи рядка: усі клітинки рядка не можуть бути порожніми.
        for n in 1..=32 {
            for (w, h) in [(1920.0, 1080.0), (1080.0, 1920.0), (1280.0, 1024.0)] {
                let (c, r) = auto_dims(n, w, h, VIDEO_ASPECT);
                assert!((c * r) as usize >= n, "{n}: {c}×{r}");
                assert!(
                    ((c * (r - 1)) as usize) < n,
                    "{n} у {w}×{h}: зайвий рядок {c}×{r}"
                );
                assert!(
                    ((r * (c - 1)) as usize) < n || c == 1,
                    "{n}: зайвий стовпець {c}×{r}"
                );
            }
        }
    }

    #[test]
    fn presets_and_layout_dims() {
        for (n, c, r) in PRESETS {
            assert_eq!(c * r, n);
            assert_eq!(
                dims(Layout::Grid { cols: c, rows: r }, 3, 1920.0, 1080.0),
                (c, r)
            );
        }
        assert_eq!(dims(Layout::Auto, 6, 1920.0, 1080.0), (3, 2));
    }

    #[test]
    fn view_order_swap_and_checkboxes() {
        let mut v = View::new(4);
        assert_eq!(v.shown(), [0, 1, 2, 3]);
        v.swap(0, 3);
        assert_eq!(v.order(), [3, 1, 2, 0]);
        v.set_on(1, false);
        assert!(!v.is_on(1) && v.is_on(3) && !v.is_on(9));
        assert_eq!(v.shown(), [3, 2, 0]);
        assert_eq!(v.position(0), Some(2));
        assert_eq!(v.position(1), None);
        // Обмін з плиткою без галки теж міняє позиції: після галки вона стане на нове місце.
        v.swap(1, 2);
        assert_eq!(v.order(), [3, 2, 1, 0]);
        v.set_on(1, true);
        assert_eq!(v.shown(), [3, 2, 1, 0]);
        // Невідома плитка — без змін.
        v.swap(0, 7);
        assert_eq!(v.order(), [3, 2, 1, 0]);
    }

    #[test]
    fn view_saved_by_channel() {
        // Плитки: канали 1, 2, 3, 5 і файл без каналу.
        let ch = [Some(1), Some(2), Some(3), Some(5), None];
        // Збережено: 3, 1, 4 (каналу 4 вже немає), 2; без галки — 2 і 4.
        let v = View::from_saved(&ch, &[3, 1, 4, 2], &[2, 4]);
        // Канал 5 новий — у кінці з галкою, перед ним нічого не губиться; файл — останній.
        assert_eq!(v.order(), [2, 0, 1, 3, 4]);
        assert_eq!(v.shown(), [2, 0, 3, 4]);
        // Канал 4 зник (неповний список від реєстратора): його місце в порядку і відсутня
        // галка лишаються для наступного відкриття.
        assert_eq!(
            v.saved(&ch, &[3, 1, 4, 2], &[2, 4]),
            (vec![3, 1, 2, 5, 4], vec![2, 4])
        );
        assert_eq!(v.saved(&ch, &[], &[]), (vec![3, 1, 2, 5], vec![2]));
        // Порожній збережений вигляд — звичайний порядок.
        assert_eq!(View::from_saved(&ch, &[], &[]), View::new(5));
    }

    #[test]
    fn arrows_stay_inside_the_grid() {
        // 3×3, сім плиток: 0 1 2 / 3 4 5 / 6 . .
        let n = 7;
        assert_eq!(step(0, n, 3, Dir::Left), 0);
        assert_eq!(step(0, n, 3, Dir::Up), 0);
        assert_eq!(step(0, n, 3, Dir::Right), 1);
        assert_eq!(step(2, n, 3, Dir::Right), 2);
        assert_eq!(step(2, n, 3, Dir::Down), 5);
        // Під плиткою 5 порожньо: вибір лишається.
        assert_eq!(step(5, n, 3, Dir::Down), 5);
        assert_eq!(step(3, n, 3, Dir::Down), 6);
        assert_eq!(step(6, n, 3, Dir::Right), 6);
        assert_eq!(step(6, n, 3, Dir::Up), 3);
        assert_eq!(step(4, n, 3, Dir::Left), 3);
        // Одна плитка.
        for d in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
            assert_eq!(step(0, 1, 1, d), 0);
        }
    }

    #[test]
    fn pages_cover_all_tiles() {
        assert_eq!(pages(5, 4), 2);
        assert_eq!(pages(4, 4), 1);
        assert_eq!(pages(0, 4), 1);
        assert_eq!(pages(16, 1), 16);
        assert_eq!(page_of(4, 4), 1);
        assert_eq!(page_of(3, 4), 0);
        assert_eq!(page_range(0, 5, 4), 0..4);
        assert_eq!(page_range(1, 5, 4), 4..5);
        // Сторінка за межами — порожня.
        assert_eq!(page_range(3, 5, 4), 5..5);
        assert_eq!(page_range(0, 5, 9), 0..5);
    }

    #[test]
    fn hit_finds_tile_and_skips_gaps() {
        let cells = grid(2, 2, 100, 50, 2);
        assert_eq!(hit(&cells, 4, 10.0, 10.0), Some(0));
        assert_eq!(hit(&cells, 4, 60.0, 40.0), Some(3));
        // Проміжок.
        assert_eq!(hit(&cells, 4, 50.0, 10.0), None);
        // Порожня комірка (плиток лише три).
        assert_eq!(hit(&cells, 3, 60.0, 40.0), None);
    }
}
