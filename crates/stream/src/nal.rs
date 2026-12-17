//! Елементарний потік H.265 або H.264 як джерело кадрів (Фази 11.9.3, 11.9.7): NAL з
//! мітками часу без контейнера, наприклад з ретранслятора Hik-Connect. Крейт не залежить
//! від постачальника потоку: той реалізує [`NalOpener`] і [`NalStream`].
//!
//! Декодер FFmpeg очікує кадр (access unit) на пакет, тож NAL збираються в кадри.
//! H.265 (розд. 7.4.2.4.4): новий кадр починає NAL параметрів, AUD або префіксний SEI
//! після частини кадру (VCL), а також VCL з `first_slice_segment_in_pic_flag`. H.264
//! (розд. 7.4.1.2.3): новий кадр починає AUD, SPS, PPS, SEI, типи 14–18 після частини
//! кадру, а також зріз з `first_mb_in_slice = 0`. Кадр віддається, коли прийшов перший NAL
//! наступного, тож затримка — один кадр.

use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use hikview_core::time::RecTime;

use crate::error::StreamError;

/// Кодек елементарного потоку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalCodec {
    H264,
    H265,
}

impl NalCodec {
    /// Тип NAL.
    pub fn nal_type(self, nal: &[u8]) -> Option<u8> {
        nal.first().map(|b| match self {
            NalCodec::H264 => b & 0x1F,
            NalCodec::H265 => (b >> 1) & 0x3F,
        })
    }

    fn is_vcl(self, t: u8) -> bool {
        match self {
            NalCodec::H264 => (1..=5).contains(&t),
            NalCodec::H265 => t < 32,
        }
    }

    /// Кадр з випадковим доступом: H.265 — IRAP (BLA, IDR, CRA і зарезервовані 22–23),
    /// H.264 — IDR.
    fn is_key(self, t: u8) -> bool {
        match self {
            NalCodec::H264 => t == 5,
            NalCodec::H265 => (16..=23).contains(&t),
        }
    }

    /// NAL, що починає новий кадр, якщо в поточному вже є частина кадру.
    fn starts_au(self, nal: &[u8]) -> bool {
        let Some(t) = self.nal_type(nal) else {
            return false;
        };
        match self {
            // Перший зріз кадру: `first_mb_in_slice` = 0, тобто ue(v) з першим бітом 1.
            NalCodec::H264 if self.is_vcl(t) => nal.get(1).is_some_and(|b| b & 0x80 != 0),
            NalCodec::H264 => matches!(t, 6..=9 | 14..=18),
            NalCodec::H265 if self.is_vcl(t) => nal.get(2).is_some_and(|b| b & 0x80 != 0),
            NalCodec::H265 => matches!(t, 32..=35 | 39 | 41..=44 | 48..=55),
        }
    }
}

/// NAL без стартового коду з міткою часу 90 кГц.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NalUnit {
    pub data: Vec<u8>,
    pub ts: u64,
    pub codec: NalCodec,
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
        let c = nal.codec;
        let t = c.nal_type(&nal.data)?;
        let done = if self.has_vcl && c.starts_au(&nal.data) {
            self.flush()
        } else {
            None
        };
        if self.data.is_empty() {
            self.began = c.starts_au(&nal.data);
        }
        if c.is_vcl(t) {
            if !self.has_vcl {
                self.ts = Some(nal.ts);
            }
            self.has_vcl = true;
            self.key |= c.is_key(t);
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
            codec: NalCodec::H265,
        }
    }

    fn nal264(t: u8, first_slice: bool, ts: u64) -> NalUnit {
        NalUnit {
            data: vec![0x60 | t, if first_slice { 0x88 } else { 0x08 }, 0xAB],
            ts,
            codec: NalCodec::H264,
        }
    }

    #[test]
    fn groups_h264_nals_into_access_units() {
        let mut a = AuAssembler::default();
        let mut out = Vec::new();
        for n in [
            nal264(9, false, 0), // AUD
            nal264(7, false, 0), // SPS
            nal264(8, false, 0), // PPS
            nal264(6, false, 0), // SEI
            nal264(5, true, 3600),
            nal264(5, false, 3600), // другий зріз того самого кадру
            nal264(1, true, 7200),
            nal264(6, false, 10800), // SEI після зрізу — новий кадр
            nal264(1, true, 10800),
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
        assert!(out[0].data.starts_with(&[0, 0, 0, 1, 0x69]));
        assert_eq!(
            out[0]
                .data
                .windows(4)
                .filter(|w| w == &[0, 0, 0, 1])
                .count(),
            6
        );
        // Потік почався з середини IDR: кадр не ключовий.
        let mut a = AuAssembler::default();
        a.push(&nal264(5, false, 0));
        assert!(!a.push(&nal264(7, false, 3600)).unwrap().key);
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
                ts: 0,
                codec: NalCodec::H265,
            }),
            None
        );
    }
}
