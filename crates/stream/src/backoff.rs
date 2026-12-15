//! Пауза перед перепідключенням: експоненційна, з випадковою добавкою і верхньою межею.
//!
//! Випадкова добавка розводить у часі перепідключення багатьох потоків після спільного
//! обриву (перезавантаження реєстратора), щоб вони не впиралися разом у ліміт сесій.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Лічильник пауз між спробами підключення.
#[derive(Debug, Clone)]
pub struct Backoff {
    base: Duration,
    max: Duration,
    attempt: u32,
    rng: u64,
}

impl Backoff {
    /// `base` — пауза першої спроби, `max` — верхня межа. Зерно випадковості — від часу.
    pub fn new(base: Duration, max: Duration) -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        Self::with_seed(base, max, seed)
    }

    /// Те саме з заданим зерном (для тестів і відтворюваності).
    pub fn with_seed(base: Duration, max: Duration, seed: u64) -> Self {
        Self {
            base,
            max: max.max(base),
            attempt: 0,
            // xorshift не працює з нулем.
            rng: seed | 1,
        }
    }

    /// Пауза перед наступною спробою.
    ///
    /// Межа спроби `n` (з нуля) — `min(max, base × 2ⁿ)`; пауза лежить між половиною межі
    /// і самою межею, тож росте з кожною спробою і не буває нульовою.
    pub fn next_delay(&mut self) -> Duration {
        let cap = self.cap(self.attempt);
        self.attempt = self.attempt.saturating_add(1);
        let half = cap / 2;
        let spread = (cap - half).as_nanos() as u64;
        let extra = if spread == 0 {
            0
        } else {
            self.next_random() % (spread + 1)
        };
        half + Duration::from_nanos(extra)
    }

    /// Скинути після успішного підключення (коли пішли кадри).
    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    /// Скільки спроб уже зроблено з останнього скидання.
    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    fn cap(&self, attempt: u32) -> Duration {
        // 2^31 × base переповнило б Duration; межа max досягається значно раніше.
        let factor = 1u32.checked_shl(attempt.min(31)).unwrap_or(u32::MAX);
        self.base
            .checked_mul(factor)
            .map_or(self.max, |d| d.min(self.max))
    }

    fn next_random(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Duration = Duration::from_millis(500);
    const MAX: Duration = Duration::from_secs(30);

    #[test]
    fn grows_within_bounds_and_caps() {
        for seed in [1, 42, u64::MAX] {
            let mut b = Backoff::with_seed(BASE, MAX, seed);
            for n in 0..64u32 {
                let cap = BASE.checked_mul(1 << n.min(20)).unwrap().min(MAX);
                let d = b.next_delay();
                assert!(
                    d >= cap / 2 && d <= cap,
                    "спроба {n}: {d:?} поза [{:?}, {cap:?}]",
                    cap / 2
                );
            }
            assert_eq!(b.attempt(), 64);
        }
    }

    #[test]
    fn reset_starts_over() {
        let mut b = Backoff::with_seed(BASE, MAX, 7);
        for _ in 0..10 {
            b.next_delay();
        }
        b.reset();
        assert_eq!(b.attempt(), 0);
        assert!(b.next_delay() <= BASE);
    }

    #[test]
    fn jitter_spreads_delays() {
        let delays: Vec<_> = (0..20)
            .map(|i| Backoff::with_seed(BASE, MAX, i * 2 + 1).next_delay())
            .collect();
        let distinct = delays
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len();
        assert!(distinct > 10, "паузи майже однакові: {delays:?}");
    }

    #[test]
    fn huge_attempts_do_not_overflow() {
        let mut b = Backoff::with_seed(Duration::from_secs(3600), Duration::from_secs(7200), 3);
        b.attempt = u32::MAX - 1;
        assert!(b.next_delay() <= Duration::from_secs(7200));
        assert!(b.next_delay() <= Duration::from_secs(7200));
        assert_eq!(b.attempt(), u32::MAX);
    }
}
