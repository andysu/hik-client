//! Лічильники і статистика заміру.

use std::time::Duration;

/// Лічильники відеопотоку. Проміжні значення рахуються як різниця двох знімків.
#[derive(Debug, Default, Clone, Copy)]
pub struct Counters {
    pub packets: u64,
    pub bytes: u64,
    /// Пакети, пропущені до першого ключового кадру.
    pub skipped_before_key: u64,
    /// Пакети, які демуксер позначив як пошкоджені або не зміг прочитати.
    pub corrupt_packets: u64,
    pub frames: u64,
    pub keyframes: u64,
    pub decode_errors: u64,
}

/// Скільки вимірів зберігається для p95: пам'ять не росте в довгих замірах
/// (близько 160 КБ на потік).
const RESERVOIR: usize = 10_000;

/// Розподіл тривалостей: середнє і максимум точні, p95 — за рівномірною вибіркою
/// не більше [`RESERVOIR`] вимірів (reservoir sampling, алгоритм R).
#[derive(Debug, Default)]
pub struct Durations {
    samples: Vec<Duration>,
    count: u64,
    total: Duration,
    max: Duration,
    rng: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    pub count: u64,
    pub avg: Duration,
    pub p95: Duration,
    pub max: Duration,
}

impl Durations {
    pub fn push(&mut self, d: Duration) {
        self.count += 1;
        self.total += d;
        self.max = self.max.max(d);
        if self.samples.len() < RESERVOIR {
            self.samples.push(d);
        } else {
            // Кожен із `count` вимірів має однаковий шанс лишитися у вибірці.
            let j = self.next_random() % self.count;
            if let Ok(j) = usize::try_from(j)
                && j < RESERVOIR
            {
                self.samples[j] = d;
            }
        }
    }

    /// xorshift64*: детермінований, без залежностей; якості вистачає для вибірки.
    fn next_random(&mut self) -> u64 {
        if self.rng == 0 {
            self.rng = 0x9E37_79B9_7F4A_7C15;
        }
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn summary(&self) -> Option<Summary> {
        if self.count == 0 {
            return None;
        }
        let mut sorted = self.samples.clone();
        sorted.sort_unstable();
        let n = sorted.len();
        // p95 за методом найближчого рангу: найменше значення, не менше ніж 95% вибірки.
        let rank = (n * 95).div_ceil(100).max(1);
        let avg = Duration::from_nanos(
            u64::try_from(self.total.as_nanos() / u128::from(self.count)).unwrap_or(u64::MAX),
        );
        Some(Summary {
            count: self.count,
            avg,
            p95: sorted[rank - 1],
            max: self.max,
        })
    }
}

/// Відстань у кадрах між сусідніми ключовими кадрами.
#[derive(Debug, Default)]
pub struct Gop {
    since_key: Option<u64>,
    lengths: Vec<u64>,
}

impl Gop {
    pub fn frame(&mut self, is_key: bool) {
        match (&mut self.since_key, is_key) {
            (Some(n), true) => {
                self.lengths.push(*n);
                *n = 1;
            }
            (Some(n), false) => *n += 1,
            (None, true) => self.since_key = Some(1),
            (None, false) => {}
        }
    }

    /// Середня довжина GOP за повними інтервалами, якщо їх було хоча б один.
    pub fn average(&self) -> Option<f64> {
        if self.lengths.is_empty() {
            None
        } else {
            Some(self.lengths.iter().sum::<u64>() as f64 / self.lengths.len() as f64)
        }
    }
}

/// Кілобіти за секунду.
pub fn kbps(bytes: u64, elapsed: Duration) -> f64 {
    let secs = elapsed.as_secs_f64();
    if secs <= 0.0 {
        0.0
    } else {
        bytes as f64 * 8.0 / 1000.0 / secs
    }
}

/// Кадри за секунду.
pub fn rate(count: u64, elapsed: Duration) -> f64 {
    let secs = elapsed.as_secs_f64();
    if secs <= 0.0 {
        0.0
    } else {
        count as f64 / secs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn durations_summary() {
        let mut d = Durations::default();
        assert_eq!(d.summary(), None);
        for v in 1..=100 {
            d.push(ms(v));
        }
        let s = d.summary().unwrap();
        assert_eq!(s.count, 100);
        assert_eq!(s.p95, ms(95));
        assert_eq!(s.max, ms(100));
        assert_eq!(s.avg, Duration::from_micros(50_500));
    }

    #[test]
    fn durations_memory_is_bounded() {
        let mut d = Durations::default();
        // 200 000 вимірів 1..=1000 мкс по колу: точне p95 — 950 мкс.
        for i in 0..200_000u64 {
            d.push(Duration::from_micros(i % 1000 + 1));
        }
        assert_eq!(d.samples.len(), RESERVOIR);
        let s = d.summary().unwrap();
        assert_eq!(s.count, 200_000);
        assert_eq!(s.max, Duration::from_micros(1000));
        assert_eq!(s.avg, Duration::from_nanos(500_500));
        let p95 = s.p95.as_micros();
        assert!((930..=970).contains(&p95), "p95 = {p95} мкс");
    }

    #[test]
    fn durations_single_sample() {
        let mut d = Durations::default();
        d.push(ms(7));
        let s = d.summary().unwrap();
        assert_eq!((s.avg, s.p95, s.max), (ms(7), ms(7), ms(7)));
    }

    #[test]
    fn gop_lengths_ignore_frames_before_first_key() {
        let mut g = Gop::default();
        for key in [false, false, true, false, false, false, true, false, true] {
            g.frame(key);
        }
        // Повні інтервали: 4 кадри і 2 кадри.
        assert_eq!(g.average(), Some(3.0));
        let mut g = Gop::default();
        g.frame(true);
        g.frame(false);
        assert_eq!(g.average(), None);
    }

    #[test]
    fn rates() {
        assert_eq!(kbps(125_000, Duration::from_secs(1)), 1000.0);
        assert_eq!(rate(40, Duration::from_secs(2)), 20.0);
        assert_eq!(rate(40, Duration::ZERO), 0.0);
    }
}
