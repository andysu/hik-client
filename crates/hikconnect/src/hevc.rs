//! Відео з ретранслятора Hik-Connect (етап 11.8.3): RTP → NAL H.265 → розшифровка.
//!
//! Ретранслятор віддає RTP: тип 96 — H.265 за RFC 7798 (окремі NAL, агрегати AP,
//! фрагменти FU), тип 112 — службові пакети Hikvision. Якщо на пристрої ввімкнене
//! шифрування, шифруються не всі NAL: пакет із зашифрованим NAL має розширення
//! заголовка RTP Hikvision (профіль `0x4000`, перший байт даних з бітом `0x80`); так
//! позначені VPS, SPS, ключові кадри і опорні P-кадри, а PPS, SEI і неопорні кадри
//! йдуть відкрито (спостереження 2026-12-16 на DVR). Заголовок NAL відкритий, а перші
//! 4096 байт тіла (цілими блоками по 16) зашифровані AES-128-ECB; ключ — рядок (код перевірки пристрою або ключ, який хмара
//! видає за ним), доповнений нулями або обрізаний до 16 байт. Опис схеми звірено з
//! pyEzvizApi (Apache-2.0); код написано заново.

use aes::Aes128;
use aes::cipher::{Array, BlockCipherDecrypt, KeyInit};

/// Тип RTP із відео H.265.
pub const PT_VIDEO: u8 = 96;
/// Тип службових пакетів Hikvision.
pub const PT_PRIVATE: u8 = 112;
/// Скільки байт тіла NAL зашифровано.
pub const ENCRYPTED_PREFIX: usize = 4096;
/// Заголовок NAL H.265.
const NAL_HEADER: usize = 2;
/// Скільки пакетів підряд з номером позаду, після чого вважати, що відправник почав
/// нумерацію заново.
const RESYNC_AFTER: u32 = 32;
/// Найбільший NAL, який збираємо з фрагментів (захист пам'яті).
const MAX_NAL: usize = 8 << 20;

/// Заголовок пакета RTP і його корисне навантаження.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rtp<'a> {
    pub marker: bool,
    pub payload_type: u8,
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    /// Розширення заголовка: профіль і дані.
    pub extension: Option<(u16, &'a [u8])>,
    pub payload: &'a [u8],
}

impl Rtp<'_> {
    /// Позначка Hikvision «NAL у цьому пакеті зашифрований».
    pub fn hik_encrypted(&self) -> bool {
        matches!(self.extension, Some((HIK_EXT_PROFILE, d)) if d.first().is_some_and(|b| b & 0x80 != 0))
    }
}

/// Профіль розширення заголовка RTP, яким Hikvision позначає зашифровані NAL.
pub const HIK_EXT_PROFILE: u16 = 0x4000;

/// Розібрати пакет RTP (версія 2; CSRC, розширення і доповнення пропускаються).
pub fn parse_rtp(p: &[u8]) -> Option<Rtp<'_>> {
    if p.len() < 12 || p[0] >> 6 != 2 {
        return None;
    }
    let mut off = 12 + 4 * usize::from(p[0] & 0x0f);
    let mut end = p.len();
    let mut extension = None;
    if p[0] & 0x10 != 0 {
        let profile = u16::from_be_bytes([*p.get(off)?, *p.get(off + 1)?]);
        let words = usize::from(u16::from_be_bytes([*p.get(off + 2)?, *p.get(off + 3)?]));
        extension = Some((profile, p.get(off + 4..off + 4 + 4 * words)?));
        off += 4 + 4 * words;
    }
    if p[0] & 0x20 != 0 {
        end = end.checked_sub(usize::from(*p.last()?))?;
    }
    if off > end {
        return None;
    }
    Some(Rtp {
        marker: p[1] & 0x80 != 0,
        payload_type: p[1] & 0x7f,
        sequence: u16::from_be_bytes([p[2], p[3]]),
        timestamp: u32::from_be_bytes([p[4], p[5], p[6], p[7]]),
        ssrc: u32::from_be_bytes([p[8], p[9], p[10], p[11]]),
        extension,
        payload: &p[off..end],
    })
}

/// Тип NAL H.265.
pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| (b >> 1) & 0x3f)
}

/// Лічильники збирання.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DepackStats {
    pub nals: u64,
    /// Втрачені пакети за номерами RTP.
    pub lost: u64,
    /// Фрагментовані NAL, відкинуті через втрату або порушення порядку.
    pub dropped: u64,
    /// Пакети, які не вдалося розібрати.
    pub malformed: u64,
}

/// Збирання NAL H.265 з корисного навантаження RTP (RFC 7798, без DONL).
#[derive(Debug, Default)]
pub struct Depacketizer {
    last_seq: Option<u16>,
    /// Пакетів підряд із номером «з минулого»: після [`RESYNC_AFTER`] — нова нумерація.
    behind: u32,
    /// Незібраний FU і позначка шифрування з його першого пакета.
    fu: Option<(Vec<u8>, bool)>,
    pub stats: DepackStats,
}

impl Depacketizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Додати пакет; повні NAL (без стартового коду) з позначкою шифрування пакета, з
    /// якого NAL почався, передаються в `out`.
    pub fn push(
        &mut self,
        seq: u16,
        payload: &[u8],
        encrypted: bool,
        out: &mut impl FnMut(Vec<u8>, bool),
    ) {
        if let Some(last) = self.last_seq {
            let gap = seq.wrapping_sub(last);
            if gap == 0 {
                return;
            }
            if gap > 0x8000 {
                // Запізнілий пакет — пропустити; багато підряд — нумерація почалася
                // заново: прийняти цей номер як новий початок.
                self.behind += 1;
                if self.behind < RESYNC_AFTER {
                    return;
                }
                if self.fu.take().is_some() {
                    self.stats.dropped += 1;
                }
            } else if gap != 1 {
                self.stats.lost += u64::from(gap - 1);
                if self.fu.take().is_some() {
                    self.stats.dropped += 1;
                }
            }
        }
        self.last_seq = Some(seq);
        self.behind = 0;
        let Some(t) = nal_type(payload) else {
            self.stats.malformed += 1;
            return;
        };
        if payload.len() < NAL_HEADER {
            self.stats.malformed += 1;
            return;
        }
        match t {
            // Позначка шифрування стосується всіх NAL агрегату (у записах ретранслятора
            // агрегатів не траплялось).
            48 => self.aggregate(payload, encrypted, out),
            49 => self.fragment(payload, encrypted, out),
            // PACI і зарезервовані типи не несуть кадрів, які ми показуємо.
            50..=63 => {}
            _ => {
                self.stats.nals += 1;
                out(payload.to_vec(), encrypted);
            }
        }
    }

    fn aggregate(&mut self, payload: &[u8], encrypted: bool, out: &mut impl FnMut(Vec<u8>, bool)) {
        let mut pos = NAL_HEADER;
        while pos + 2 <= payload.len() {
            let len = usize::from(u16::from_be_bytes([payload[pos], payload[pos + 1]]));
            pos += 2;
            let Some(nal) = payload
                .get(pos..pos + len)
                .filter(|n| n.len() >= NAL_HEADER)
            else {
                self.stats.malformed += 1;
                return;
            };
            self.stats.nals += 1;
            out(nal.to_vec(), encrypted);
            pos += len;
        }
    }

    fn fragment(&mut self, payload: &[u8], encrypted: bool, out: &mut impl FnMut(Vec<u8>, bool)) {
        let Some(&fu) = payload.get(NAL_HEADER) else {
            self.stats.malformed += 1;
            return;
        };
        let (start, end, t) = (fu & 0x80 != 0, fu & 0x40 != 0, fu & 0x3f);
        let data = &payload[NAL_HEADER + 1..];
        if start {
            if self.fu.take().is_some() {
                self.stats.dropped += 1;
            }
            let mut nal = Vec::with_capacity(data.len() * 8 + NAL_HEADER);
            nal.push((payload[0] & 0x81) | (t << 1));
            nal.push(payload[1]);
            nal.extend_from_slice(data);
            self.fu = Some((nal, encrypted));
        } else if let Some((nal, _)) = self.fu.as_mut() {
            if nal.len() + data.len() > MAX_NAL {
                self.fu = None;
                self.stats.dropped += 1;
                return;
            }
            nal.extend_from_slice(data);
        } else {
            // Середина або кінець без початку (почали посеред кадру).
            return;
        }
        if end && let Some((nal, enc)) = self.fu.take() {
            self.stats.nals += 1;
            out(nal, enc);
        }
    }
}

/// Ключ AES із рядка: байти UTF-8, доповнені нулями або обрізані до 16.
pub fn key_from_str(s: &str) -> [u8; 16] {
    let mut k = [0u8; 16];
    let b = s.as_bytes();
    let n = b.len().min(16);
    k[..n].copy_from_slice(&b[..n]);
    k
}

/// Розшифровка тіл NAL.
pub struct Decryptor {
    cipher: Aes128,
}

impl Decryptor {
    pub fn new(key: &[u8; 16]) -> Self {
        Self {
            cipher: Aes128::new(&Array::from(*key)),
        }
    }

    /// Розшифрувати NAL на місці: тіло після заголовка, до [`ENCRYPTED_PREFIX`] байт
    /// цілими блоками; хвіст коротший за блок лишається як є.
    pub fn decrypt_nal(&self, nal: &mut [u8]) {
        let Some(body) = nal.get_mut(NAL_HEADER..) else {
            return;
        };
        let n = body.len().min(ENCRYPTED_PREFIX);
        for chunk in body[..n].as_chunks_mut::<16>().0 {
            let mut block = Array::from(*chunk);
            self.cipher.decrypt_block(&mut block);
            *chunk = block.into();
        }
    }
}

/// Чи схожий NAL на правильний VPS: після 2 байт полів іде зарезервоване `0xFFFF`.
/// Для перевірки ключа: зашифрований VPS цього майже ніколи не має.
pub fn vps_looks_valid(nal: &[u8]) -> bool {
    nal_type(nal) == Some(32) && nal.get(4..6) == Some(&[0xff, 0xff][..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockCipherEncrypt;

    fn rtp(seq: u16, pt: u8, ext: bool, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![
            0x80 | if ext { 0x10 } else { 0 },
            pt,
            0,
            0,
            0,
            0,
            0,
            1,
            0x55,
            0x66,
            0x77,
            0x88,
        ];
        p[2..4].copy_from_slice(&seq.to_be_bytes());
        if ext {
            p.extend_from_slice(&[0x40, 0x00, 0x00, 0x01, 1, 2, 3, 4]);
        }
        p.extend_from_slice(payload);
        p
    }

    #[test]
    fn rtp_header_with_extension_and_padding() {
        let p = rtp(7, PT_VIDEO, true, &[0x02, 0x01, 9]);
        let r = parse_rtp(&p).unwrap();
        assert_eq!((r.sequence, r.payload_type, r.ssrc), (7, 96, 0x5566_7788));
        assert_eq!(r.payload, &[0x02, 0x01, 9]);
        assert_eq!(r.extension, Some((HIK_EXT_PROFILE, &[1, 2, 3, 4][..])));
        assert!(!r.hik_encrypted());
        let mut flagged = p.clone();
        flagged[16] = 0x80;
        assert!(parse_rtp(&flagged).unwrap().hik_encrypted());
        flagged[12] = 0x10;
        assert!(!parse_rtp(&flagged).unwrap().hik_encrypted());
        let mut padded = rtp(1, PT_VIDEO, false, &[0x02, 0x01, 9, 0, 2]);
        padded[0] |= 0x20;
        assert_eq!(parse_rtp(&padded).unwrap().payload, &[0x02, 0x01, 9]);
        // Обрізане розширення, завелике доповнення, не версія 2.
        assert!(parse_rtp(&rtp(1, 96, true, &[])[..14]).is_none());
        let mut bad = rtp(1, 96, false, &[1]);
        bad[0] |= 0x20;
        *bad.last_mut().unwrap() = 200;
        assert!(parse_rtp(&bad).is_none());
        assert!(parse_rtp(&[0x40; 12]).is_none());
    }

    #[test]
    fn depacketizes_single_aggregate_and_fragments() {
        let mut d = Depacketizer::new();
        let mut nals = Vec::new();
        let mut out = |n: Vec<u8>, e: bool| nals.push((n, e));
        d.push(1, &[0x40, 0x01, 0x0c], false, &mut out);
        // AP із двох NAL.
        d.push(
            2,
            &[0x60, 0x01, 0, 3, 0x42, 0x01, 7, 0, 2, 0x44, 0x01],
            false,
            &mut out,
        );
        // FU: IDR (тип 19), три частини.
        d.push(3, &[0x62, 0x01, 0x80 | 19, 1, 2], true, &mut out);
        d.push(4, &[0x62, 0x01, 19, 3], false, &mut out);
        d.push(5, &[0x62, 0x01, 0x40 | 19, 4], false, &mut out);
        assert_eq!(
            nals,
            vec![
                (vec![0x40, 0x01, 0x0c], false),
                (vec![0x42, 0x01, 7], false),
                (vec![0x44, 0x01], false),
                (vec![19 << 1, 0x01, 1, 2, 3, 4], true),
            ]
        );
        assert_eq!(
            d.stats,
            DepackStats {
                nals: 4,
                ..Default::default()
            }
        );
    }

    #[test]
    fn loss_drops_partial_fragment() {
        let mut d = Depacketizer::new();
        let mut nals = Vec::new();
        let mut out = |n: Vec<u8>, e: bool| nals.push((n, e));
        d.push(10, &[0x62, 0x01, 0x80 | 1, 1], false, &mut out);
        d.push(12, &[0x62, 0x01, 0x40 | 1, 2], false, &mut out);
        // Повтор і запізнілий — пропущено.
        d.push(12, &[0x02, 0x01], false, &mut out);
        d.push(11, &[0x02, 0x01], false, &mut out);
        // Номер переходить через 65535.
        let mut d2 = Depacketizer::new();
        d2.push(65535, &[0x02, 0x01], false, &mut out);
        d2.push(0, &[0x02, 0x01, 5], false, &mut out);
        // Обрізаний AP і FU без заголовка — помилка розбору, без паніки.
        d.push(13, &[0x60, 0x01, 0, 9, 1], false, &mut out);
        d.push(14, &[0x62, 0x01], false, &mut out);
        d.push(15, &[0x40], false, &mut out);
        assert_eq!(
            nals,
            vec![(vec![0x02, 0x01], false), (vec![0x02, 0x01, 5], false)]
        );
        assert_eq!((d.stats.lost, d.stats.dropped), (1, 1));
        assert_eq!(d2.stats.lost, 0);
        assert_eq!(d.stats.malformed, 3);
    }

    #[test]
    fn resyncs_after_numbering_restart() {
        let mut d = Depacketizer::new();
        let mut n = 0;
        let mut out = |_: Vec<u8>, _: bool| n += 1;
        d.push(40_000, &[0x02, 0x01], false, &mut out);
        for i in 0..RESYNC_AFTER as u16 {
            d.push(30_000 + i, &[0x02, 0x01], false, &mut out);
        }
        d.push(30_000 + RESYNC_AFTER as u16, &[0x02, 0x01], false, &mut out);
        // Перший NAL, потім лише той, що прийнято як новий початок, і наступний.
        assert_eq!(n, 3);
    }

    #[test]
    fn decrypts_prefix_blocks_only() {
        let key = key_from_str("ABCDEF");
        assert_eq!(&key[..7], b"ABCDEF\0");
        assert_eq!(key_from_str("0123456789abcdefXYZ"), *b"0123456789abcdef");
        let plain: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let mut nal = vec![0x40, 0x01];
        nal.extend_from_slice(&plain);
        let enc = Aes128::new(&Array::from(key));
        let mut cipher_nal = nal.clone();
        for c in cipher_nal[2..2 + ENCRYPTED_PREFIX].as_chunks_mut::<16>().0 {
            let mut b = Array::from(*c);
            enc.encrypt_block(&mut b);
            *c = b.into();
        }
        assert_ne!(cipher_nal, nal);
        Decryptor::new(&key).decrypt_nal(&mut cipher_nal);
        assert_eq!(cipher_nal, nal);
        // Коротке тіло (менше блока) не змінюється.
        let mut short = vec![0x44, 0x01, 1, 2, 3];
        Decryptor::new(&key).decrypt_nal(&mut short);
        assert_eq!(short, vec![0x44, 0x01, 1, 2, 3]);
        Decryptor::new(&key).decrypt_nal(&mut [0x40]);
    }

    #[test]
    fn vps_check() {
        assert!(vps_looks_valid(&[0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 1]));
        assert!(!vps_looks_valid(&[0x40, 0x01, 0x7b, 0x40, 0x52, 0x7a]));
        assert!(!vps_looks_valid(&[0x42, 0x01, 0x0c, 0x01, 0xff, 0xff]));
    }
}
