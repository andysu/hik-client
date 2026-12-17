//! Відео з ретранслятора Hik-Connect (етапи 11.8.3, 11.9.7): RTP → NAL H.265 або H.264 →
//! розшифровка.
//!
//! Ретранслятор віддає RTP: тип 96 — відео (H.265 за RFC 7798: окремі NAL, агрегати AP,
//! фрагменти FU; H.264 за RFC 6184: окремі NAL, STAP-A, FU-A), тип 112 — службові пакети
//! Hikvision. Кодек визначається за першим набором параметрів ([`detect_codec_rtp`]).
//!
//! H.265. Якщо на пристрої ввімкнене
//! шифрування, шифруються не всі NAL: пакет із зашифрованим NAL має розширення
//! заголовка RTP Hikvision (профіль `0x4000`, перший байт даних з бітом `0x80`); так
//! позначені VPS, SPS, ключові кадри і опорні P-кадри, а PPS, SEI і неопорні кадри
//! йдуть відкрито (спостереження 2026-12-16 на DVR). Заголовок NAL відкритий, а перші
//! 4096 байт тіла (цілими блоками по 16) зашифровані AES-128-ECB; ключ — рядок (код перевірки пристрою або ключ, який хмара
//! видає за ним), доповнений нулями або обрізаний до 16 байт. Опис схеми звірено з
//! pyEzvizApi (Apache-2.0); код написано заново.
//!
//! H.264 (спостереження 2026-12-17 на NVR, субпотік): позначка шифрування та сама (SPS,
//! PPS, IDR і частина P-кадрів), ключ і AES ті самі, але пристрій шифрує NAL цілком, разом
//! із заголовком, і ставить перед шифротекстом відкриту копію заголовка: NAL у потоці —
//! `заголовок ‖ AES(заголовок ‖ тіло)`. Тож збирання з RTP стандартне, а розшифровка
//! відкидає перший байт і розшифровує решту ([`Decryptor::decrypt_nal`]).

use aes::Aes128;
use aes::cipher::{Array, BlockCipherDecrypt, KeyInit};

/// Тип RTP із відео.
pub const PT_VIDEO: u8 = 96;
/// Тип службових пакетів Hikvision.
pub const PT_PRIVATE: u8 = 112;
/// Скільки байт тіла NAL зашифровано.
pub const ENCRYPTED_PREFIX: usize = 4096;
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

/// Кодек відео.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

impl Codec {
    /// Назва для журналу й розширення файлу: `h264`, `h265`.
    pub fn name(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::H265 => "h265",
        }
    }

    /// Тип NAL.
    pub fn nal_type(self, nal: &[u8]) -> Option<u8> {
        nal.first().map(|b| match self {
            Codec::H264 => b & 0x1f,
            Codec::H265 => (b >> 1) & 0x3f,
        })
    }

    /// Довжина заголовка NAL.
    pub fn header_len(self) -> usize {
        match self {
            Codec::H264 => 1,
            Codec::H265 => 2,
        }
    }

    /// Тип набору параметрів, з якого починається потік і на якому перевіряється код
    /// перевірки: SPS для H.264, VPS для H.265.
    pub fn first_param_set(self) -> u8 {
        match self {
            Codec::H264 => 7,
            Codec::H265 => 32,
        }
    }
}

/// Кодек за NAL першого набору параметрів: VPS H.265 (`40 01`) або SPS H.264 (тип 7,
/// заборонений біт нульовий). Для інших NAL — `None`. У зашифрованому H.264 перший байт —
/// відкрита копія заголовка, тож розпізнається й він.
pub fn detect_codec(nal: &[u8]) -> Option<Codec> {
    match nal {
        [0x40, 0x01, ..] => Some(Codec::H265),
        [b, ..] if b & 0x9f == 0x07 => Some(Codec::H264),
        _ => None,
    }
}

/// Кодек за корисним навантаженням RTP: набір параметрів окремим NAL, у будь-якій позиції
/// агрегату (AP H.265, STAP-A H.264) або в першому фрагменті (FU H.265, FU-A H.264).
pub fn detect_codec_rtp(payload: &[u8]) -> Option<Codec> {
    let aggregate = |hl: usize, want: Codec| {
        let mut pos = hl;
        while let Some(l) = payload.get(pos..pos + 2) {
            let len = usize::from(u16::from_be_bytes([l[0], l[1]]));
            let nal = payload.get(pos + 2..pos + 2 + len)?;
            if detect_codec(nal) == Some(want) {
                return Some(want);
            }
            pos += 2 + len;
        }
        None
    };
    match payload {
        // H.265: AP (тип 48) і FU (тип 49) з першим фрагментом VPS (тип 32).
        [b, 0x01, ..] if b & 0xfe == 0x60 => aggregate(2, Codec::H265),
        [b, 0x01, fu, ..] if b & 0xfe == 0x62 => {
            (fu & 0x80 != 0 && fu & 0x3f == 32).then_some(Codec::H265)
        }
        // H.264: STAP-A (тип 24) і FU-A (тип 28) з першим фрагментом SPS (тип 7).
        [b, ..] if b & 0x9f == 24 => aggregate(1, Codec::H264),
        [b, fu, ..] if b & 0x9f == 28 => (fu & 0x80 != 0 && fu & 0x1f == 7).then_some(Codec::H264),
        _ => detect_codec(payload),
    }
}

/// Тип NAL H.265.
pub fn nal_type(nal: &[u8]) -> Option<u8> {
    Codec::H265.nal_type(nal)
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

/// Збирання NAL з корисного навантаження RTP: H.265 (RFC 7798, без DONL) або H.264
/// (RFC 6184, режими single NAL і non-interleaved).
#[derive(Debug, Default)]
pub struct Depacketizer {
    /// Кодек; `None` — визначається за першим пакетом з набором параметрів, пакети до
    /// нього пропускаються.
    codec: Option<Codec>,
    last_seq: Option<u16>,
    /// Пакетів підряд із номером «з минулого»: після [`RESYNC_AFTER`] — нова нумерація.
    behind: u32,
    /// Незібраний FU і позначка шифрування з його першого пакета.
    fu: Option<(Vec<u8>, bool)>,
    pub stats: DepackStats,
}

impl Depacketizer {
    /// Кодек визначиться за потоком.
    pub fn new() -> Self {
        Self::default()
    }

    /// Кодек відомий заздалегідь.
    pub fn with_codec(codec: Codec) -> Self {
        Self {
            codec: Some(codec),
            ..Self::default()
        }
    }

    /// Кодек потоку; `None` — набору параметрів ще не було.
    pub fn codec(&self) -> Option<Codec> {
        self.codec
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
        let codec = match self.codec {
            Some(c) => c,
            None => match detect_codec_rtp(payload) {
                Some(c) => *self.codec.insert(c),
                None => return,
            },
        };
        let hl = codec.header_len();
        let Some(t) = codec.nal_type(payload) else {
            self.stats.malformed += 1;
            return;
        };
        if payload.len() < hl {
            self.stats.malformed += 1;
            return;
        }
        // Позначка шифрування стосується всіх NAL агрегату (у записах ретранслятора
        // агрегатів не траплялось).
        match (codec, t) {
            (Codec::H265, 48) | (Codec::H264, 24) => self.aggregate(codec, payload, encrypted, out),
            (Codec::H265, 49) | (Codec::H264, 28) => self.fragment(codec, payload, encrypted, out),
            // H.265: PACI і зарезервовані типи; H.264: STAP-B, MTAP, FU-B (лише для
            // перемежованого режиму, якого ретранслятор не використовує) і зарезервовані.
            (Codec::H265, 50..=63) | (Codec::H264, 0 | 25..=31) => {}
            _ => {
                self.stats.nals += 1;
                out(payload.to_vec(), encrypted);
            }
        }
    }

    fn aggregate(
        &mut self,
        codec: Codec,
        payload: &[u8],
        encrypted: bool,
        out: &mut impl FnMut(Vec<u8>, bool),
    ) {
        let hl = codec.header_len();
        let mut pos = hl;
        while pos + 2 <= payload.len() {
            let len = usize::from(u16::from_be_bytes([payload[pos], payload[pos + 1]]));
            pos += 2;
            let Some(nal) = payload.get(pos..pos + len).filter(|n| n.len() >= hl) else {
                self.stats.malformed += 1;
                return;
            };
            self.stats.nals += 1;
            out(nal.to_vec(), encrypted);
            pos += len;
        }
    }

    fn fragment(
        &mut self,
        codec: Codec,
        payload: &[u8],
        encrypted: bool,
        out: &mut impl FnMut(Vec<u8>, bool),
    ) {
        let hl = codec.header_len();
        let Some(&fu) = payload.get(hl) else {
            self.stats.malformed += 1;
            return;
        };
        let (start, end) = (fu & 0x80 != 0, fu & 0x40 != 0);
        let data = &payload[hl + 1..];
        if start {
            if self.fu.take().is_some() {
                self.stats.dropped += 1;
            }
            let mut nal = Vec::with_capacity(data.len() * 8 + hl);
            match codec {
                Codec::H265 => {
                    nal.push((payload[0] & 0x81) | ((fu & 0x3f) << 1));
                    nal.push(payload[1]);
                }
                // Заголовок: F і NRI з FU-індикатора, тип з FU-заголовка.
                Codec::H264 => nal.push((payload[0] & 0xe0) | (fu & 0x1f)),
            }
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

/// Висновок про ключ за одним позначеним NAL ([`Decryptor::check_key`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCheck {
    /// Набір параметрів розшифровано правильно: ключ той.
    Valid,
    /// Розшифрований заголовок збігся з відкритою копією (H.264): ключ, імовірно, той;
    /// з чужим ключем так буває раз на 256.
    Likely,
    /// Ключ не той.
    Wrong,
    /// Перевірити нема на чому.
    Unknown,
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

    /// Розшифрувати позначений NAL. H.265: тіло після заголовка, на місці. H.264: перший
    /// байт (відкрита копія заголовка) відкидається, решта — шифротекст NAL разом із
    /// заголовком. В обох випадках — до [`ENCRYPTED_PREFIX`] байт цілими блоками; хвіст
    /// коротший за блок лишається як є.
    pub fn decrypt_nal(&self, codec: Codec, nal: &mut Vec<u8>) {
        match codec {
            Codec::H265 => {
                if let Some(body) = nal.get_mut(Codec::H265.header_len()..) {
                    self.decrypt_prefix(body);
                }
            }
            Codec::H264 => {
                if !nal.is_empty() {
                    nal.remove(0);
                    self.decrypt_prefix(nal);
                }
            }
        }
    }

    /// Що позначений NAL каже про ключ. Набір параметрів (VPS H.265, SPS H.264) дає
    /// певну відповідь; інший NAL H.264 — лише збіг заголовка з відкритою копією
    /// ([`KeyCheck::Likely`]). NAL, де шифротекст коротший за блок, нічого не каже: у ньому
    /// нічого не зашифровано, і «розшифровує» його будь-який ключ.
    pub fn check_key(&self, codec: Codec, nal: &[u8]) -> KeyCheck {
        if nal.len() < codec.header_len() + 16 {
            return KeyCheck::Unknown;
        }
        let mut probe = nal.to_vec();
        self.decrypt_nal(codec, &mut probe);
        let verdict = |ok: bool| if ok { KeyCheck::Valid } else { KeyCheck::Wrong };
        match codec {
            Codec::H265 if codec.nal_type(nal) == Some(32) => verdict(vps_looks_valid(&probe)),
            Codec::H265 => KeyCheck::Unknown,
            Codec::H264 if nal[0] & 0x1f == 7 => verdict(sps_looks_valid(&probe, nal[0])),
            Codec::H264 if probe.first() == Some(&nal[0]) => KeyCheck::Likely,
            Codec::H264 => KeyCheck::Wrong,
        }
    }

    fn decrypt_prefix(&self, data: &mut [u8]) {
        let n = data.len().min(ENCRYPTED_PREFIX);
        for chunk in data[..n].as_chunks_mut::<16>().0 {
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

/// Чи схожий розшифрований NAL на правильний SPS H.264 з відкритим заголовком `header`:
/// заголовок збігається, профіль і рівень з відомих, зарезервовані біти нульові. З чужим
/// ключем це виходить приблизно раз на мільйон.
pub fn sps_looks_valid(nal: &[u8], header: u8) -> bool {
    let [h, profile, flags, level, ..] = nal else {
        return false;
    };
    *h == header
        && h & 0x9f == 0x07
        && matches!(
            profile,
            44 | 66 | 77 | 83 | 86 | 88 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 244
        )
        && flags & 0x03 == 0
        && matches!(level, 9..=13 | 20..=22 | 30..=32 | 40..=42 | 50..=52 | 60..=62)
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
        let mut d = Depacketizer::with_codec(Codec::H265);
        let mut nals = Vec::new();
        let mut out = |n: Vec<u8>, e: bool| nals.push((n, e));
        d.push(10, &[0x62, 0x01, 0x80 | 1, 1], false, &mut out);
        d.push(12, &[0x62, 0x01, 0x40 | 1, 2], false, &mut out);
        // Повтор і запізнілий — пропущено.
        d.push(12, &[0x02, 0x01], false, &mut out);
        d.push(11, &[0x02, 0x01], false, &mut out);
        // Номер переходить через 65535.
        let mut d2 = Depacketizer::with_codec(Codec::H265);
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
        let mut d = Depacketizer::with_codec(Codec::H265);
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
        Decryptor::new(&key).decrypt_nal(Codec::H265, &mut cipher_nal);
        assert_eq!(cipher_nal, nal);
        // Коротке тіло (менше блока) не змінюється.
        let mut short = vec![0x44, 0x01, 1, 2, 3];
        Decryptor::new(&key).decrypt_nal(Codec::H265, &mut short);
        assert_eq!(short, vec![0x44, 0x01, 1, 2, 3]);
        Decryptor::new(&key).decrypt_nal(Codec::H265, &mut vec![0x40]);
        Decryptor::new(&key).decrypt_nal(Codec::H264, &mut Vec::new());
    }

    /// NAL H.264 так, як його віддає пристрій із шифруванням: відкрита копія заголовка і
    /// шифротекст NAL разом із заголовком.
    fn hik_h264(nal: &[u8], key: &[u8; 16]) -> Vec<u8> {
        let enc = Aes128::new(&Array::from(*key));
        let mut body = nal.to_vec();
        let n = body.len().min(ENCRYPTED_PREFIX);
        for c in body[..n].as_chunks_mut::<16>().0 {
            let mut b = Array::from(*c);
            enc.encrypt_block(&mut b);
            *c = b.into();
        }
        let mut out = vec![nal[0]];
        out.extend_from_slice(&body);
        out
    }

    fn h264_sps() -> Vec<u8> {
        // Main, рівень 3.1, далі довільні біти (досить на два блоки).
        let mut sps = vec![0x67, 77, 0x40, 31];
        sps.extend((0..36u8).map(|i| i.wrapping_mul(37)));
        sps
    }

    #[test]
    fn codec_detection() {
        assert_eq!(detect_codec(&[0x40, 0x01, 0x0c]), Some(Codec::H265));
        assert_eq!(detect_codec(&[0x67, 0x4d]), Some(Codec::H264));
        assert_eq!(detect_codec(&[0x27, 0x42]), Some(Codec::H264));
        // Зрізи, PPS, H.265 IDR і FU — не набори параметрів.
        for nal in [
            &[0x02, 0x01][..],
            &[0x26, 0x01],
            &[0x68, 1],
            &[0x65, 0x88],
            &[0x62],
        ] {
            assert_eq!(detect_codec(nal), None, "{nal:02x?}");
        }
        assert_eq!(detect_codec(&[]), None);
        assert_eq!(
            detect_codec_rtp(&[0x60, 0x01, 0, 3, 0x40, 0x01, 0x0c]),
            Some(Codec::H265)
        );
        assert_eq!(
            detect_codec_rtp(&[0x78, 0, 4, 0x67, 77, 0, 31]),
            Some(Codec::H264)
        );
        assert_eq!(detect_codec_rtp(&[0x7c, 0x85, 1]), None);
        // Набір параметрів не першим в агрегаті і в першому фрагменті.
        assert_eq!(
            detect_codec_rtp(&[0x60, 0x01, 0, 2, 0x46, 0x01, 0, 3, 0x40, 0x01, 0x0c]),
            Some(Codec::H265)
        );
        assert_eq!(
            detect_codec_rtp(&[0x78, 0, 2, 0x09, 0xf0, 0, 4, 0x67, 77, 0, 31]),
            Some(Codec::H264)
        );
        assert_eq!(
            detect_codec_rtp(&[0x62, 0x01, 0x80 | 32, 1]),
            Some(Codec::H265)
        );
        assert_eq!(detect_codec_rtp(&[0x62, 0x01, 32, 1]), None);
        assert_eq!(detect_codec_rtp(&[0x7c, 0x87, 77]), Some(Codec::H264));
        // Обрізаний агрегат — без паніки.
        assert_eq!(detect_codec_rtp(&[0x78, 0, 9, 0x67]), None);
        assert_eq!(detect_codec_rtp(&[0x60, 0x01, 0]), None);
        assert_eq!(Codec::H264.nal_type(&[0x65]), Some(5));
        assert_eq!(Codec::H265.nal_type(&[0x26, 0x01]), Some(19));
        assert_eq!((Codec::H264.name(), Codec::H265.name()), ("h264", "h265"));
    }

    #[test]
    fn depacketizes_h264_single_stap_a_and_fu_a() {
        let mut d = Depacketizer::new();
        let mut nals = Vec::new();
        let mut out = |n: Vec<u8>, e: bool| nals.push((n, e));
        // До першого SPS — пропускається.
        d.push(1, &[0x41, 0x9a, 1], false, &mut out);
        assert_eq!(d.codec(), None);
        // STAP-A: SPS і PPS.
        d.push(
            2,
            &[0x78, 0, 4, 0x67, 77, 0, 31, 0, 2, 0x68, 0xee],
            false,
            &mut out,
        );
        assert_eq!(d.codec(), Some(Codec::H264));
        // FU-A: IDR (NRI 3), три частини.
        d.push(3, &[0x7c, 0x80 | 5, 0x88, 1], true, &mut out);
        d.push(4, &[0x7c, 5, 2], false, &mut out);
        d.push(5, &[0x7c, 0x40 | 5, 3], false, &mut out);
        // Окремий P-зріз; FU-B і MTAP — пропускаються.
        d.push(6, &[0x41, 0x9a, 7], false, &mut out);
        d.push(7, &[0x5d, 0x85, 0, 0, 1], false, &mut out);
        d.push(8, &[0x5a, 1, 2, 3], false, &mut out);
        assert_eq!(
            nals,
            vec![
                (vec![0x67, 77, 0, 31], false),
                (vec![0x68, 0xee], false),
                (vec![0x65, 0x88, 1, 2, 3], true),
                (vec![0x41, 0x9a, 7], false),
            ]
        );
        assert_eq!((d.stats.nals, d.stats.malformed), (4, 0));
        // Обрізаний STAP-A і FU-A без заголовка — помилка розбору, без паніки.
        d.push(9, &[0x78, 0, 9, 1], false, &mut |_, _| {});
        d.push(10, &[0x7c], false, &mut |_, _| {});
        assert_eq!(d.stats.malformed, 2);
    }

    #[test]
    fn decrypts_h264_whole_nal_after_header_copy() {
        let key = key_from_str("ABCDEF");
        let dec = Decryptor::new(&key);
        let sps = h264_sps();
        let wire = hik_h264(&sps, &key);
        assert_eq!(wire[0], 0x67);
        assert_ne!(&wire[1..], &sps[..]);
        let mut back = wire.clone();
        dec.decrypt_nal(Codec::H264, &mut back);
        assert_eq!(back, sps);
        let other = Decryptor::new(&key_from_str("QWERTY"));
        assert_eq!(dec.check_key(Codec::H264, &wire), KeyCheck::Valid);
        assert_eq!(other.check_key(Codec::H264, &wire), KeyCheck::Wrong);
        // Короткий SPS (шифротекст менший за блок) нічого не каже про ключ.
        let short = hik_h264(&[0x67, 77, 0x40, 31, 1, 2, 3, 4, 5, 6], &key);
        assert_eq!(other.check_key(Codec::H264, &short), KeyCheck::Unknown);

        // Великий IDR фрагментами FU-A: зібраний NAL розшифровується в початковий.
        let mut idr = vec![0x65, 0x88];
        idr.extend((0..6000u32).map(|i| (i % 249) as u8));
        let wire = hik_h264(&idr, &key);
        let mut d = Depacketizer::with_codec(Codec::H264);
        let mut got = Vec::new();
        let parts: Vec<&[u8]> = wire[1..].chunks(1400).collect();
        for (i, part) in parts.iter().enumerate() {
            let mut fu = 5u8;
            if i == 0 {
                fu |= 0x80;
            }
            if i + 1 == parts.len() {
                fu |= 0x40;
            }
            let mut p = vec![0x7c, fu];
            p.extend_from_slice(part);
            d.push(i as u16, &p, i == 0, &mut |n, e| got.push((n, e)));
        }
        assert_eq!(got.len(), 1);
        let (mut nal, flagged) = got.pop().unwrap();
        assert!(flagged);
        assert_eq!(nal, wire);
        assert_eq!(dec.check_key(Codec::H264, &nal), KeyCheck::Likely);
        assert_eq!(other.check_key(Codec::H264, &nal), KeyCheck::Wrong);
        dec.decrypt_nal(Codec::H264, &mut nal);
        assert_eq!(nal, idr);
        // Короткий NAL (PPS) — шифротекст коротший за блок, тобто відкритий.
        let mut pps = vec![0x68, 0x68, 0xee, 0x3c, 0x80];
        dec.decrypt_nal(Codec::H264, &mut pps);
        assert_eq!(pps, vec![0x68, 0xee, 0x3c, 0x80]);
    }

    #[test]
    fn sps_check() {
        let sps = h264_sps();
        assert!(sps_looks_valid(&sps, 0x67));
        // Заголовок не збігається з відкритою копією; не SPS; невідомий профіль, рівень,
        // зарезервовані біти; закороткий.
        assert!(!sps_looks_valid(&sps, 0x27));
        assert!(!sps_looks_valid(&[0x68, 77, 0x40, 31], 0x68));
        assert!(!sps_looks_valid(&[0x67, 99, 0x40, 31], 0x67));
        assert!(!sps_looks_valid(&[0x67, 77, 0x40, 33], 0x67));
        assert!(!sps_looks_valid(&[0x67, 77, 0x41, 31], 0x67));
        assert!(!sps_looks_valid(&[0x67, 77, 0x40], 0x67));
    }

    #[test]
    fn vps_check() {
        assert!(vps_looks_valid(&[0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 1]));
        assert!(!vps_looks_valid(&[0x40, 0x01, 0x7b, 0x40, 0x52, 0x7a]));
        assert!(!vps_looks_valid(&[0x42, 0x01, 0x0c, 0x01, 0xff, 0xff]));
    }
}
