//! Виявлення сну і пробудження системи (Фаза 12.4).
//!
//! Монотонний годинник (`Instant`) під час сну стоїть на Linux і macOS, а годинник
//! системи йде далі. Якщо між двома перевірками системний час просунувся набагато
//! більше за монотонний, комп'ютер спав: з'єднання з реєстраторами, найімовірніше,
//! мертві, і їх треба відкрити знову, не чекаючи таймаутів. Стрибок годинника
//! (ручне налаштування, NTP) дає таку саму картину — тоді зайве перепідключення
//! нічим не шкодить.
//!
//! На Windows `Instant` (QueryPerformanceCounter), ймовірно, рахує і час сну — там
//! виявлення не спрацює, лишаються звичайні таймаути потоків (не перевірено).

use std::time::{Duration, Instant, SystemTime};

/// Як часто перевіряти.
pub const PERIOD: Duration = Duration::from_secs(5);
/// Розбіжність годинників, з якої вважаємо, що був сон.
pub const THRESHOLD: Duration = Duration::from_secs(30);

pub struct Detector {
    wall: SystemTime,
    mono: Instant,
}

impl Detector {
    pub fn new(wall: SystemTime, mono: Instant) -> Self {
        Self { wall, mono }
    }

    /// Нова перевірка; `Some(тривалість сну)`, якщо системний час випередив монотонний
    /// більше ніж на [`THRESHOLD`]. Стрибок годинника назад сном не вважається.
    pub fn check(&mut self, wall: SystemTime, mono: Instant) -> Option<Duration> {
        let walled = wall.duration_since(self.wall).unwrap_or_default();
        let ran = mono.saturating_duration_since(self.mono);
        self.wall = wall;
        self.mono = mono;
        walled.checked_sub(ran).filter(|gap| *gap > THRESHOLD)
    }
}

/// Фоновий потік перевірок; `woke` отримує тривалість сну і повертає `false`, коли
/// слухати більше нікому (цикл подій закрито).
pub fn spawn(woke: impl Fn(Duration) -> bool + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("hikview-wake".into())
        .spawn(move || {
            let mut d = Detector::new(SystemTime::now(), Instant::now());
            loop {
                std::thread::sleep(PERIOD);
                if let Some(gap) = d.check(SystemTime::now(), Instant::now())
                    && !woke(gap)
                {
                    return;
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("сон і пробудження не відстежуються: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleep_is_a_wall_clock_jump_ahead_of_monotonic() {
        let (w0, m0) = (
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
            Instant::now(),
        );
        let mut d = Detector::new(w0, m0);
        // Звичайна перевірка: обидва годинники пройшли 5 с.
        let s = Duration::from_secs(5);
        assert_eq!(d.check(w0 + s, m0 + s), None);
        // Невелике відставання (навантаження, підлаштування NTP) — не сон.
        assert_eq!(
            d.check(w0 + s * 2 + Duration::from_secs(20), m0 + s * 2),
            None
        );
        // Сон на 10 хв: системний час пройшов 10 хв 5 с, монотонний — 5 с.
        let w = w0 + s * 3 + Duration::from_secs(20) + Duration::from_secs(600);
        let gap = d.check(w, m0 + s * 3).unwrap();
        assert_eq!(gap, Duration::from_secs(600));
        // Годинник переведено назад — не сон.
        assert_eq!(d.check(w - Duration::from_secs(3600), m0 + s * 4), None);
    }
}
