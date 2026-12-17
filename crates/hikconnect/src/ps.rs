//! MPEG-PS з ретранслятора Hik-Connect (так приходить архів реєстратора): розбір на PES,
//! відео H.265 у вигляді NAL з позначкою шифрування.
//!
//! Hikvision позначає зашифровані PES полем `PES_scrambling_control` (біти 5–4 першого
//! байта заголовка PES не нульові). NAL вважається зашифрованим, якщо такий PES містив
//! його стартовий код; розшифровка — та сама, що й для RTP ([`crate::video::Decryptor`]).

/// Ідентифікатор PES відео.
pub const VIDEO_ID: u8 = 0xE0;
/// Найбільший розмір буфера між викликами: більше — потік не схожий на PS.
const MAX_BUFFER: usize = 4 << 20;
/// Найбільший NAL; довший — відкинути (пошкоджений потік).
const MAX_NAL: usize = 8 << 20;

/// Один пакет PES.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pes {
    pub stream_id: u8,
    pub scrambled: bool,
    /// PTS, 90 кГц.
    pub pts: Option<u64>,
    pub payload: Vec<u8>,
}

/// Лічильники розбору.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PsStats {
    pub packs: u64,
    pub pes: u64,
    /// Байтів пропущено в пошуках стартового коду.
    pub skipped: u64,
}

/// Розбір MPEG-PS частинами довільного розміру.
#[derive(Default)]
pub struct PsDemuxer {
    buf: Vec<u8>,
    pub stats: PsStats,
}

fn pts_of(h: &[u8]) -> Option<u64> {
    let b = h.get(..5)?;
    Some(
        (u64::from(b[0] >> 1) & 7) << 30
            | u64::from(b[1]) << 22
            | u64::from(b[2] >> 1) << 15
            | u64::from(b[3]) << 7
            | u64::from(b[4] >> 1),
    )
}

impl PsDemuxer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Додати байти; кожен повний PES передається в `out`.
    pub fn push(&mut self, data: &[u8], out: &mut impl FnMut(Pes)) {
        self.buf.extend_from_slice(data);
        let mut pos = 0;
        loop {
            let rest = &self.buf[pos..];
            let Some(at) = rest.windows(3).position(|w| w == [0, 0, 1]) else {
                // Залишити хвіст: стартовий код може продовжитися наступною частиною.
                let keep = rest.len().min(2);
                self.stats.skipped += (rest.len() - keep) as u64;
                pos += rest.len() - keep;
                break;
            };
            self.stats.skipped += at as u64;
            pos += at;
            let p = &self.buf[pos..];
            let Some(&id) = p.get(3) else { break };
            let need = match id {
                0xBA => {
                    // Заголовок пакета MPEG-2: 14 байт плюс заповнення.
                    let Some(&b) = p.get(13) else { break };
                    14 + usize::from(b & 7)
                }
                0xB9 => 4,
                0xBB..=0xFF => {
                    let Some(l) = p.get(4..6) else { break };
                    6 + usize::from(u16::from_be_bytes([l[0], l[1]]))
                }
                _ => {
                    // Не початок пакета PS: шукати далі.
                    self.stats.skipped += 3;
                    pos += 3;
                    continue;
                }
            };
            if p.len() < need {
                break;
            }
            match id {
                0xBA => self.stats.packs += 1,
                0xC0..=0xEF | 0xBD => {
                    self.stats.pes += 1;
                    let body = &p[6..need];
                    // Заголовок PES MPEG-2: прапорці (2 байти), довжина, поля.
                    if body.len() >= 3 && body[0] & 0xC0 == 0x80 {
                        let hl = usize::from(body[2]);
                        if 3 + hl <= body.len() {
                            out(Pes {
                                stream_id: id,
                                scrambled: body[0] & 0x30 != 0,
                                pts: if body[1] & 0x80 != 0 {
                                    pts_of(&body[3..3 + hl])
                                } else {
                                    None
                                },
                                payload: body[3 + hl..].to_vec(),
                            });
                        }
                    }
                }
                _ => {}
            }
            pos += need;
        }
        self.buf.drain(..pos);
        if self.buf.len() > MAX_BUFFER {
            self.stats.skipped += self.buf.len() as u64;
            self.buf.clear();
        }
    }
}

/// Розрізання елементарного потоку H.265 (Annex B) на NAL, частинами. Кожен NAL виходить
/// з міткою `T` того PES, у якому був його стартовий код (позначка шифрування, PTS).
pub struct NalSplitter<T: Copy> {
    cur: Vec<u8>,
    /// Мітка поточного NAL; `None` — стартового коду ще не було.
    tag: Option<T>,
    /// Звідки продовжити пошук стартового коду в `cur`.
    scan: usize,
    pub dropped: u64,
}

impl<T: Copy> Default for NalSplitter<T> {
    fn default() -> Self {
        Self {
            cur: Vec::new(),
            tag: None,
            scan: 0,
            dropped: 0,
        }
    }
}

impl<T: Copy> NalSplitter<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Додати корисне навантаження PES з його міткою; готові NAL (без стартового коду) — в
    /// `out`. NAL виходить, коли видно наступний стартовий код, тож останній — у `flush`.
    pub fn push(&mut self, data: &[u8], tag: T, out: &mut impl FnMut(Vec<u8>, T)) {
        self.cur.extend_from_slice(data);
        loop {
            let from = self.scan;
            let Some(at) = self.cur[from..].windows(3).position(|w| w == [0, 0, 1]) else {
                self.scan = self.cur.len().saturating_sub(2);
                break;
            };
            let at = from + at;
            // Четвертий нуль перед `00 00 01` належить стартовому коду.
            let end = if at > 0 && self.cur[at - 1] == 0 {
                at - 1
            } else {
                at
            };
            if let Some(t) = self.tag
                && end > 0
            {
                out(self.cur[..end].to_vec(), t);
            }
            self.cur.drain(..at + 3);
            self.tag = Some(tag);
            self.scan = 0;
        }
        if self.cur.len() > MAX_NAL {
            self.dropped += 1;
            self.cur.clear();
            self.tag = None;
            self.scan = 0;
        }
    }

    /// Віддати останній NAL (кінець потоку).
    pub fn flush(&mut self, out: &mut impl FnMut(Vec<u8>, T)) {
        if let Some(t) = self.tag.take()
            && !self.cur.is_empty()
        {
            out(std::mem::take(&mut self.cur), t);
        }
        self.cur.clear();
        self.scan = 0;
    }
}

/// Чи схоже тіло пакета на початок пакета MPEG-PS (пакет, PSM, PES тощо).
pub fn looks_like_ps(data: &[u8]) -> bool {
    data.len() >= 4 && data[..3] == [0, 0, 1] && data[3] >= 0xB9
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pes(id: u8, scrambled: bool, pts: Option<u64>, payload: &[u8]) -> Vec<u8> {
        let mut h = vec![if scrambled { 0xA0 } else { 0x80 }, 0, 0];
        if let Some(p) = pts {
            h[1] = 0x80;
            h.extend_from_slice(&[
                0x21 | ((p >> 29) as u8 & 0x0E),
                (p >> 22) as u8,
                (p >> 14) as u8 | 1,
                (p >> 7) as u8,
                (p << 1) as u8 | 1,
            ]);
        }
        h[2] = (h.len() - 3) as u8;
        let len = (h.len() + payload.len()) as u16;
        let mut v = vec![0, 0, 1, id];
        v.extend_from_slice(&len.to_be_bytes());
        v.extend_from_slice(&h);
        v.extend_from_slice(payload);
        v
    }

    fn pack() -> Vec<u8> {
        let mut v = vec![0, 0, 1, 0xBA, 0x44, 0, 4, 0, 4, 1, 1, 0x89, 0xC3, 0xF9];
        v.push(0xFF); // одне байт заповнення: останні три біти 0xF9 = 1
        v
    }

    #[test]
    fn demuxes_pes_in_any_chunks() {
        let mut ps = pack();
        ps.extend(pes(
            0xE0,
            true,
            Some(0x1_2345_6789),
            &[0, 0, 0, 1, 0x40, 1, 9],
        ));
        ps.extend(pes(0xBD, false, None, &[7; 10]));
        ps.extend(pes(0xE0, false, None, &[5, 6]));
        ps.extend([0xAB, 0xCD]); // сміття між пакетами
        ps.extend(pack());
        for chunk in [1, 3, 7, ps.len()] {
            let mut d = PsDemuxer::new();
            let mut got = Vec::new();
            for c in ps.chunks(chunk) {
                d.push(c, &mut |p| got.push(p));
            }
            assert_eq!(got.len(), 3, "частини по {chunk}");
            assert_eq!(got[0].stream_id, VIDEO_ID);
            assert!(got[0].scrambled);
            assert_eq!(got[0].pts, Some(0x1_2345_6789));
            assert_eq!(got[0].payload, [0, 0, 0, 1, 0x40, 1, 9]);
            assert_eq!((got[1].stream_id, got[1].scrambled), (0xBD, false));
            assert_eq!(got[2].payload, [5, 6]);
            assert_eq!(d.stats.packs, 2);
            assert_eq!(d.stats.skipped, 2);
        }
    }

    #[test]
    fn splits_nals_across_payloads_with_flags() {
        let mut s = NalSplitter::new();
        let mut got = Vec::new();
        let mut out = |n: Vec<u8>, f: bool| got.push((n, f));
        // VPS (зашифрований PES), потім кадр, стартовий код якого розірвано між PES.
        s.push(&[0, 0, 0, 1, 0x40, 1, 0xAA, 0, 0], true, &mut out);
        s.push(&[0, 1, 0x26, 1, 0xBB], false, &mut out);
        s.push(&[0xCC, 0, 0, 1, 0x02, 1, 0x00, 0x00], false, &mut out);
        s.flush(&mut out);
        assert_eq!(
            got,
            vec![
                (vec![0x40, 1, 0xAA], true),
                (vec![0x26, 1, 0xBB, 0xCC], false),
                (vec![0x02, 1, 0, 0], false),
            ]
        );
    }

    #[test]
    fn tag_comes_from_pes_with_start_code() {
        let mut s = NalSplitter::new();
        let mut got = Vec::new();
        s.push(&[0, 0, 1, 0x26, 1, 0xAA], 0u64, &mut |n, t| {
            got.push((n, t))
        });
        s.push(&[0xBB, 0, 0, 1, 0x02, 1, 0xCC], 3600, &mut |n, t| {
            got.push((n, t))
        });
        s.flush(&mut |n, t| got.push((n, t)));
        assert_eq!(
            got,
            vec![(vec![0x26, 1, 0xAA, 0xBB], 0), (vec![0x02, 1, 0xCC], 3600)]
        );
        assert!(looks_like_ps(&[0, 0, 1, 0xBA]) && looks_like_ps(&[0, 0, 1, 0xE0, 0]));
        assert!(!looks_like_ps(&[0x80, 0x60, 0, 1]) && !looks_like_ps(&[0, 0, 1, 0x40]));
    }

    #[test]
    fn leading_garbage_and_oversized_nal() {
        let mut s = NalSplitter::new();
        let mut got = Vec::new();
        s.push(&[9, 9, 0, 0, 1, 0x40, 1], false, &mut |n, f| {
            got.push((n, f))
        });
        s.flush(&mut |n, f| got.push((n, f)));
        assert_eq!(got, vec![(vec![0x40, 1], false)]);
        let mut s = NalSplitter::new();
        s.push(&[0, 0, 1], false, &mut |_, _: bool| {});
        s.push(&vec![1; MAX_NAL + 1], false, &mut |_, _: bool| {});
        assert_eq!(s.dropped, 1);
    }
}
