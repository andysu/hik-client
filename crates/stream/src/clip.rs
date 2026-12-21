//! Фрагмент запису реєстратора в MP4 без перекодування.
//!
//! `ContentMgmt/download` віддає відрізок запису цілком: 40-байтний заголовок `IMKH`, далі
//! MPEG-PS з H.264 чи H.265 (Фаза 7.0). Фрагмент вирізається за часом від початку файла:
//! з останнього ключового кадру не пізніше початку фрагмента до його кінця. Відео
//! копіюється як є (звук реєстраторів G.711 у MP4 не кладеться); H.265 позначається `hvc1`,
//! щоб файл відкривав QuickTime.

use hikview_core::lang::tr;
use hikview_core::trf;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use ffmpeg::media::Type;
use ffmpeg_next as ffmpeg;

/// Довжина заголовка Hikvision `IMKH` на початку завантаженого файла.
const IMKH_LEN: usize = 40;

/// Що записано.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipInfo {
    /// Час першого записаного кадру від початку файла (мс): ключовий кадр до `from_ms`.
    pub start_ms: i64,
    /// Тривалість записаного (мс).
    pub duration_ms: i64,
    pub packets: u64,
}

/// Вирізати з `input` (MPEG-PS реєстратора, з `IMKH` чи без) проміжок `from_ms..to_ms`
/// від початку файла і записати в `output` (MP4). `cancel` перериває роботу.
pub fn remux(
    input: &Path,
    output: &Path,
    from_ms: i64,
    to_ms: i64,
    cancel: &AtomicBool,
) -> Result<ClipInfo, String> {
    crate::init();
    let mut opts = ffmpeg::Dictionary::new();
    if has_imkh(input) {
        opts.set("skip_initial_bytes", &IMKH_LEN.to_string());
    }
    let mut ictx = ffmpeg::format::input_with_dictionary(input, opts).map_err(|e| {
        trf!(
            "файл запису не відкривається: {e}",
            "the recording file cannot be opened: {e}"
        )
    })?;
    let video = ictx
        .streams()
        .best(Type::Video)
        .ok_or(tr("у записі немає відео", "the recording has no video"))?;
    let index = video.index();
    let in_tb = video.time_base();
    if in_tb.numerator() <= 0 || in_tb.denominator() <= 0 {
        return Err(tr(
            "неправильний масштаб часу потоку",
            "invalid stream time base",
        )
        .into());
    }
    let codec = video.parameters().id();

    let mut octx = ffmpeg::format::output(output).map_err(|e| {
        trf!(
            "файл MP4 не створюється: {e}",
            "the MP4 file cannot be created: {e}"
        )
    })?;
    {
        let mut ost = octx
            .add_stream(ffmpeg::encoder::find(ffmpeg::codec::Id::None))
            .map_err(|e| format!("MP4: {e}"))?;
        ost.set_parameters(video.parameters());
        // SAFETY: параметри потоку, яким володіє `octx`; тег кодека — звичайне ціле.
        unsafe {
            (*ost.parameters().as_mut_ptr()).codec_tag = if codec == ffmpeg::codec::Id::HEVC {
                u32::from_le_bytes(*b"hvc1")
            } else {
                0
            };
        }
    }
    octx.write_header().map_err(|e| format!("MP4: {e}"))?;
    let out_tb = octx
        .stream(0)
        .ok_or(tr("MP4: вихідний потік відсутній", "MP4: no output stream"))?
        .time_base();

    let ms = |ts: i64| ts * i64::from(in_tb.numerator()) * 1000 / i64::from(in_tb.denominator());
    let mut zero = None;
    let mut gop: Vec<ffmpeg::Packet> = Vec::new();
    let mut base: Option<i64> = None;
    let mut info = ClipInfo {
        start_ms: 0,
        duration_ms: 0,
        packets: 0,
    };
    let mut last_ms = 0;
    let write = |mut p: ffmpeg::Packet,
                 base: &mut Option<i64>,
                 info: &mut ClipInfo,
                 octx: &mut ffmpeg::format::context::Output|
     -> Result<(), String> {
        let ts = p.dts().or(p.pts()).unwrap_or(0);
        let b = *base.get_or_insert(ts);
        p.set_pts(p.pts().map(|t| t - b));
        p.set_dts(p.dts().map(|t| t - b));
        p.set_position(-1);
        p.set_stream(0);
        p.rescale_ts(in_tb, out_tb);
        p.write_interleaved(octx).map_err(|e| format!("MP4: {e}"))?;
        info.packets += 1;
        Ok(())
    };
    for (stream, packet) in ictx.packets() {
        if cancel.load(Ordering::Relaxed) {
            return Err(tr("скасовано", "cancelled").into());
        }
        if stream.index() != index {
            continue;
        }
        let Some(ts) = packet.pts().or(packet.dts()) else {
            continue;
        };
        let zero_ts = *zero.get_or_insert(ts);
        let t = ms(ts - zero_ts);
        let dts_t = packet.dts().map(|d| ms(d - zero_ts));
        if base.is_none() {
            // До початку фрагмента — лише поточний GOP від ключового кадру.
            if packet.is_key() {
                gop.clear();
                info.start_ms = t;
            } else if gop.is_empty() {
                continue;
            }
            gop.push(packet);
            if t >= from_ms {
                for p in gop.drain(..) {
                    write(p, &mut base, &mut info, &mut octx)?;
                }
                last_ms = t;
            }
            continue;
        }
        // Справжній DTS (відмінний від PTS) дає точну межу зупинки; без окремого DTS
        // тримаємо запас 2 с, щоб не обрізати перевпорядковані B-кадри з `pts <= to_ms`.
        if dts_t.is_some_and(|dt| dt > to_ms && dt != t) || t > to_ms + 2_000 {
            break;
        }
        if t > to_ms && !dts_t.is_some_and(|dt| dt < t && dt <= to_ms) {
            continue;
        }
        last_ms = last_ms.max(t);
        write(packet, &mut base, &mut info, &mut octx)?;
    }
    if base.is_none() {
        return Err(tr(
            "у записі немає кадрів у цьому проміжку",
            "the recording has no frames in this range",
        )
        .into());
    }
    octx.write_trailer().map_err(|e| format!("MP4: {e}"))?;
    info.duration_ms = (last_ms - info.start_ms).max(0);
    Ok(info)
}

fn has_imkh(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| &head == b"IMKH")
}
