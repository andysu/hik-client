//! Покроковий перегляд архіву: кадр і ключовий кадр вперед чи назад на паузі.
//!
//! Воркер тримає стиснені пакети останніх [`CACHE_SPAN_MS`] (не більше [`CACHE_BYTES`]),
//! починаючи з ключового кадру. Крок назад у їхніх межах — повторне декодування з
//! найближчого ключового кадру без мережі, тож кадр точний; далі назад — перемотка.

use std::collections::VecDeque;

/// Скільки останніх мілісекунд запису тримати для кроку назад.
pub const CACHE_SPAN_MS: i64 = 30_000;
/// Межа обсягу стиснених пакетів у кеші (основний потік 1440p — ~15 МБ за 30 с).
pub const CACHE_BYTES: usize = 64 << 20;

/// Крок перегляду на паузі.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    FrameBack,
    FrameForward,
    KeyBack,
    KeyForward,
}

impl Step {
    pub fn back(self) -> bool {
        matches!(self, Step::FrameBack | Step::KeyBack)
    }
}

/// Пакет у кеші з часом (одиниці потоку) і ознакою ключового кадру.
struct Item<P> {
    packet: P,
    pts: Option<i64>,
    key: bool,
    size: usize,
}

/// Пакети від ключового кадру до останнього прочитаного. Обрізається лише цілими GOP.
pub(crate) struct Cache<P> {
    items: VecDeque<Item<P>>,
    bytes: usize,
    /// [`CACHE_SPAN_MS`] в одиницях часу потоку.
    span: i64,
}

impl<P> Cache<P> {
    /// `span` — тривалість кешу в одиницях часу потоку.
    pub fn new(span: i64) -> Self {
        Self {
            items: VecDeque::new(),
            bytes: 0,
            span: span.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn get(&self, i: usize) -> &P {
        &self.items[i].packet
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.bytes = 0;
    }

    /// Додати прочитаний пакет. Кеш починається з ключового кадру; на кожному новому
    /// ключовому кадрі найстаріші GOP відкидаються, поки кеш довший за межу.
    pub fn push(&mut self, packet: P, pts: Option<i64>, key: bool, size: usize) {
        if self.items.is_empty() && !key {
            return;
        }
        if key {
            self.trim(pts);
        }
        self.bytes += size;
        self.items.push_back(Item {
            packet,
            pts,
            key,
            size,
        });
    }

    fn trim(&mut self, newest: Option<i64>) {
        loop {
            let Some(next_key) = self.items.iter().skip(1).position(|i| i.key).map(|p| p + 1)
            else {
                return;
            };
            let too_long = match (self.items.front().and_then(|i| i.pts), newest) {
                (Some(first), Some(newest)) => newest - first > self.span,
                _ => false,
            };
            if !too_long && self.bytes <= CACHE_BYTES {
                return;
            }
            for item in self.items.drain(..next_key) {
                self.bytes -= item.size;
            }
        }
    }

    /// Останній ключовий кадр з часом, меншим за `pts` (для кроку назад).
    pub fn key_before(&self, pts: i64) -> Option<usize> {
        self.items
            .iter()
            .rposition(|i| i.key && i.pts.is_some_and(|p| p < pts))
    }

    /// Останній ключовий кадр з часом не пізніше `pts` (декодування вперед з показаного).
    pub fn key_at(&self, pts: i64) -> Option<usize> {
        self.items
            .iter()
            .rposition(|i| i.key && i.pts.is_some_and(|p| p <= pts))
    }

    /// Тривалість GOP за двома останніми ключовими кадрами, в одиницях потоку.
    pub fn gop(&self) -> Option<i64> {
        let mut keys = self
            .items
            .iter()
            .rev()
            .filter(|i| i.key)
            .filter_map(|i| i.pts);
        let last = keys.next()?;
        let prev = keys.next()?;
        Some(last - prev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GOP із `n` кадрів з кроком 100, ключовий кожен `n`-й.
    fn filled(frames: i64, gop: i64, span: i64) -> Cache<i64> {
        let mut c = Cache::new(span);
        for f in 0..frames {
            c.push(f, Some(f * 100), f % gop == 0, 10);
        }
        c
    }

    #[test]
    fn starts_with_key_and_trims_whole_gops() {
        let mut c = Cache::new(1000);
        c.push(0, Some(0), false, 1);
        assert_eq!(c.len(), 0, "до ключового кадру нічого не тримаємо");
        let c = filled(35, 10, 1000);
        // Пакети 0..35, ключові 0, 10, 20, 30; межа 1000 → від 20 (3000 − 2000 ≤ 1000).
        assert_eq!(*c.get(0), 20);
        assert_eq!(c.len(), 15);
        assert_eq!(c.gop(), Some(1000));
    }

    #[test]
    fn keys_for_steps() {
        let c = filled(25, 10, 100_000);
        // Показано кадр 15 (pts 1500): назад — ключовий 10, вперед — теж 10.
        assert_eq!(c.key_before(1500), Some(10));
        assert_eq!(c.key_at(1500), Some(10));
        // Показано ключовий 10: назад — попередній GOP (0), вперед — він сам.
        assert_eq!(c.key_before(1000), Some(0));
        assert_eq!(c.key_at(1000), Some(10));
        // Перший кадр кешу: назад у кеші нічого.
        assert_eq!(c.key_before(0), None);
    }

    #[test]
    fn byte_limit_keeps_last_gop() {
        let mut c = Cache::new(i64::MAX);
        for f in 0..4 {
            c.push(f, Some(f), true, CACHE_BYTES / 2);
        }
        // Перед четвертим ключовим кадром обсяг понад межу: найстаріший GOP відкинуто.
        assert_eq!(*c.get(0), 1);
        assert_eq!(c.len(), 3);
    }
}
