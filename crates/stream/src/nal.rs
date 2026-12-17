//! Елементарний потік H.265 як джерело кадрів (Фаза 11.9.3): NAL з мітками часу без
//! контейнера, наприклад з ретранслятора Hik-Connect. Крейт не залежить від
//! постачальника потоку: той реалізує [`NalOpener`] і [`NalStream`].
//!
//! Декодер FFmpeg очікує кадр (access unit) на пакет, тож NAL збираються в кадри за
//! правилами H.265 (розд. 7.4.2.4.4): новий кадр починає NAL параметрів, AUD або
//! префіксний SEI після частини кадру (VCL), а також VCL з
//! `first_slice_segment_in_pic_flag`. Кадр віддається, коли прийшов перший NAL
//! наступного, тож затримка — один кадр.

use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use hikview_core::time::RecTime;

use crate::error::StreamError;

/// NAL H.265 без стартового коду з міткою часу 90 кГц.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NalUnit {
    pub data: Vec<u8>,
    pub ts: u64,
}

/// Відкритий елементарний потік.
pub trait NalStream: Send {
    /// Наступний NAL. `Ok(None)` — до `until` нічого не прийшло, потік живий.
    fn next(&mut self, until: Instant) -> Result<Option<NalUnit>, StreamError>;
}

/// Відрізок архіву для [`NalOpener::open`]: з `from` до `to`, місцевий час пристрою.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NalRange {
    pub from: RecTime,
    pub to: RecTime,
}

/// Відкриває потік; викликається на кожну спробу підключення в окремому потоці, щоб
/// зупинка джерела не чекала на нього (результат після зупинки відкидається).
/// Помилки, які повтор не виправить, мають бути неповторюваними
/// ([`StreamError::is_retryable`]): [`StreamError::Key`], [`StreamError::Refused`] тощо.
pub trait NalOpener: Send + Sync {
    /// Відкрити потік: живий (`None`) або архів з відрізка.
    fn open(&self, range: Option<NalRange>) -> Result<Box<dyn NalStream>, StreamError>;
    /// Опис джерела для журналу, без секретів.
    fn describe(&self) -> String;
}

/// Джерело для [`crate::SourceConfig::nal`].
#[derive(Clone)]
pub struct NalInput(pub Arc<dyn NalOpener>);

impl fmt::Debug for NalInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("NalInput").field(&self.0.describe()).finish()
    }
}

/// Тип NAL H.265.
pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| (b >> 1) & 0x3F)
}

fn is_vcl(t: u8) -> bool {
    t < 32
}

/// Кадр з випадковим доступом (IRAP: BLA, IDR, CRA і зарезервовані 22–23).
fn is_irap(t: u8) -> bool {
    (16..=23).contains(&t)
}

/// NAL, що починає новий кадр, якщо в поточному вже є частина кадру.
fn starts_au(nal: &[u8]) -> bool {
    match nal_type(nal) {
        Some(t) if is_vcl(t) => nal.get(2).is_some_and(|b| b & 0x80 != 0),
        Some(t) => matches!(t, 32..=35 | 39 | 41..=44 | 48..=55),
        None => false,
    }
}

/// Кадр у форматі Annex B (зі стартовими кодами).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessUnit {
    pub data: Vec<u8>,
    /// Мітка першої частини кадру (VCL), 90 кГц.
    pub ts: u64,
    /// Кадр з випадковим доступом, зібраний з початку (з параметрів або першого зрізу):
    /// з нього можна почати декодування.
    pub key: bool,
}

/// Збирання NAL у кадри.
#[derive(Debug, Default)]
pub struct AuAssembler {
    data: Vec<u8>,
    ts: Option<u64>,
    has_vcl: bool,
    key: bool,
    /// Кадр почався з NAL, що відкриває кадр (а не з середини, після втрати чи на старті).
    began: bool,
}

impl AuAssembler {
    /// Додати NAL; повертає попередній кадр, якщо цей NAL почав новий.
    pub fn push(&mut self, nal: &NalUnit) -> Option<AccessUnit> {
        let t = nal_type(&nal.data)?;
        let done = if self.has_vcl && starts_au(&nal.data) {
            self.flush()
        } else {
            None
        };
        if self.data.is_empty() {
            self.began = starts_au(&nal.data);
        }
        if is_vcl(t) {
            if !self.has_vcl {
                self.ts = Some(nal.ts);
            }
            self.has_vcl = true;
            self.key |= is_irap(t);
        }
        self.ts.get_or_insert(nal.ts);
        self.data.extend_from_slice(&[0, 0, 0, 1]);
        self.data.extend_from_slice(&nal.data);
        done
    }

    /// Віддати незавершений кадр, якщо в ньому є частина кадру (VCL).
    pub fn flush(&mut self) -> Option<AccessUnit> {
        let au = self.has_vcl.then(|| AccessUnit {
            data: std::mem::take(&mut self.data),
            ts: self.ts.unwrap_or(0),
            key: self.key && self.began,
        });
        *self = Self::default();
        au
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal(t: u8, first_slice: bool, ts: u64) -> NalUnit {
        NalUnit {
            data: vec![t << 1, 0x01, if first_slice { 0x80 } else { 0x00 }, 0xAB],
            ts,
        }
    }

    #[test]
    fn groups_nals_into_access_units() {
        let mut a = AuAssembler::default();
        let mut out = Vec::new();
        for n in [
            nal(32, false, 0), // VPS
            nal(33, false, 0), // SPS
            nal(34, false, 0), // PPS
            nal(39, false, 0), // префіксний SEI
            nal(19, true, 3600),
            nal(19, false, 3600), // другий зріз того самого кадру
            nal(40, false, 3600), // суфіксний SEI — у тому ж кадрі
            nal(1, true, 7200),
            nal(1, true, 10800),
        ] {
            out.extend(a.push(&n));
        }
        out.extend(a.flush());
        assert_eq!(out.len(), 3);
        assert!(out[0].key && !out[1].key && !out[2].key);
        assert_eq!(
            out.iter().map(|a| a.ts).collect::<Vec<_>>(),
            vec![3600, 7200, 10800]
        );
        // Сім NAL першого кадру, кожен зі стартовим кодом.
        assert_eq!(
            out[0]
                .data
                .windows(4)
                .filter(|w| w == &[0, 0, 0, 1])
                .count(),
            7
        );
        assert!(out[0].data.starts_with(&[0, 0, 0, 1, 32 << 1]));
    }

    #[test]
    fn parameter_sets_start_a_new_unit_and_empty_flush() {
        let mut a = AuAssembler::default();
        assert_eq!(a.push(&nal(1, true, 0)), None);
        // Параметри після частини кадру — новий кадр.
        let done = a.push(&nal(32, false, 3600)).unwrap();
        assert_eq!((done.ts, done.key), (0, false));
        // Лише параметри без зрізу — не кадр.
        assert_eq!(a.flush(), None);
        // Потік почався з середини ключового кадру: не ключовий.
        a.push(&nal(19, false, 0));
        let tail = a.push(&nal(32, false, 3600)).unwrap();
        assert!(!tail.key);
        assert_eq!(
            a.push(&NalUnit {
                data: vec![],
                ts: 0
            }),
            None
        );
    }
}
