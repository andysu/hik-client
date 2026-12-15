//! Час реєстратора: дата і час без часового поясу.
//!
//! Hikvision позначає свій місцевий час як `Z` (перевірено на DS-7108NI-Q1), тож час
//! лишається в часі реєстратора і в UTC не перераховується.

use std::fmt;

/// Час реєстратора: `YYYY-MM-DDTHH:MM:SS`, як його передає ISAPI (з `Z` чи без).
///
/// Часовий пояс не перетворюється: Hikvision здебільшого позначає `Z` місцевий час
/// реєстратора, тож значення лишається в часі реєстратора.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

impl RecTime {
    /// Розібрати `YYYY-MM-DDTHH:MM:SS` з необов'язковим `Z` чи зміщенням `±HH:MM`
    /// (зміщення відкидається), або лише дату `YYYY-MM-DD` (00:00:00).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (date, time) = match s.split_once(['T', ' ']) {
            Some((d, t)) => (d, t),
            None => (s, "00:00:00"),
        };
        let time = time.trim_end_matches('Z');
        let time = time.get(..8).unwrap_or(time);
        let d: Vec<&str> = date.split('-').collect();
        let t: Vec<&str> = time.split(':').collect();
        if d.len() != 3 || t.len() != 3 {
            return None;
        }
        let r = Self {
            year: d[0].parse().ok()?,
            month: d[1].parse().ok()?,
            day: d[2].parse().ok()?,
            hour: t[0].parse().ok()?,
            minute: t[1].parse().ok()?,
            second: t[2].parse().ok()?,
        };
        let valid = (1..=12).contains(&r.month)
            && (1..=days_in_month(r.year, r.month)).contains(&r.day)
            && r.hour < 24
            && r.minute < 60
            && r.second < 60;
        valid.then_some(r)
    }

    /// Формат запиту ISAPI: `YYYY-MM-DDTHH:MM:SSZ`.
    pub fn isapi(&self) -> String {
        format!("{self}Z")
    }

    /// Секунди від 1970-01-01T00:00:00 (без часового поясу) — для різниць.
    pub fn seconds(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day) * 86_400
            + i64::from(self.hour) * 3600
            + i64::from(self.minute) * 60
            + i64::from(self.second)
    }

    /// Формат адрес архіву Hikvision (`starttime`, `endtime`): `YYYYMMDDTHHMMSSZ`.
    pub fn compact(&self) -> String {
        format!(
            "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// Час із секунд від 1970-01-01T00:00:00 (обернене до [`RecTime::seconds`]).
    pub fn from_seconds(secs: i64) -> Self {
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        Self {
            year,
            month,
            day,
            hour: (rem / 3600) as u32,
            minute: (rem % 3600 / 60) as u32,
            second: (rem % 60) as u32,
        }
    }

    /// Зсунути на `delta` секунд.
    pub fn add_seconds(&self, delta: i64) -> Self {
        Self::from_seconds(self.seconds() + delta)
    }

    /// Початок доби, 00:00:00.
    pub fn day_start(&self) -> Self {
        Self {
            hour: 0,
            minute: 0,
            second: 0,
            ..*self
        }
    }

    /// Наступна доба, 00:00:00.
    pub fn next_day(&self) -> Self {
        let (mut y, mut m, mut d) = (self.year, self.month, self.day + 1);
        if d > days_in_month(y, m) {
            d = 1;
            m += 1;
            if m > 12 {
                m = 1;
                y += 1;
            }
        }
        Self {
            year: y,
            month: m,
            day: d,
            hour: 0,
            minute: 0,
            second: 0,
        }
    }
}

impl fmt::Display for RecTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// Дні від 1970-01-01 (алгоритм Говарда Гіннанта).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Дата з днів від 1970-01-01 (алгоритм Говарда Гіннанта).
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + i64::from(m <= 2)) as i32, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rec_time() {
        let t = RecTime::parse("2026-12-14T08:00:05Z").unwrap();
        assert_eq!(t.isapi(), "2026-12-14T08:00:05Z");
        assert_eq!(RecTime::parse("2026-12-14 08:00:05").unwrap(), t);
        assert_eq!(RecTime::parse("2026-12-14T08:00:05+02:00").unwrap(), t);
        assert_eq!(
            RecTime::parse("2026-12-14").unwrap().to_string(),
            "2026-12-14T00:00:00"
        );
        assert!(RecTime::parse("2026-02-29").is_none());
        assert!(RecTime::parse("2028-02-29").is_some());
        assert!(RecTime::parse("2026-12-14T24:00:00").is_none());
        assert!(RecTime::parse("x").is_none());
        let a = RecTime::parse("2026-12-31T23:59:00").unwrap();
        let b = a.next_day();
        assert_eq!(b.to_string(), "2027-01-01T00:00:00");
        assert_eq!(b.seconds() - a.seconds(), 60);
        assert_eq!(RecTime::parse("1970-01-02").unwrap().seconds(), 86_400);
        assert_eq!(t.compact(), "20261214T080005Z");
        for s in [
            "1970-01-01T00:00:00",
            "2000-02-29T12:34:56",
            "2026-12-31T23:59:59",
            "1969-12-31T23:59:59",
        ] {
            let r = RecTime::parse(s).unwrap();
            assert_eq!(RecTime::from_seconds(r.seconds()), r, "{s}");
        }
        assert_eq!(a.add_seconds(61).to_string(), "2027-01-01T00:00:01");
        assert_eq!(t.day_start().to_string(), "2026-12-14T00:00:00");
    }
}
