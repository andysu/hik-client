//! Апаратне декодування через `hw_device_ctx` FFmpeg (перевірено у Фазі 1.3: VideoToolbox, VA-API).
//!
//! Кадри з апаратного декодера повертаються в системну пам'ять через
//! `av_hwframe_transfer_data`; нульове копіювання в текстуру — пізніша оптимізація.

use std::ffi::{CStr, CString, c_int, c_void};
use std::ptr;

use ffmpeg::ffi::{
    AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX, AVCodecContext, AVHWDeviceType, AVPixelFormat,
    av_buffer_ref, av_buffer_unref, av_frame_unref, av_get_pix_fmt_name, av_hwdevice_ctx_create,
    av_hwdevice_find_type_by_name, av_hwdevice_get_type_name, av_hwdevice_iterate_types,
    av_hwframe_transfer_data, avcodec_default_get_format, avcodec_get_hw_config,
};
use ffmpeg_next as ffmpeg;

/// Порядок вибору для `--hwaccel auto`: спершу системний API поточної ОС.
const AUTO_ORDER: &[&str] = &[
    "videotoolbox",
    "d3d11va",
    "dxva2",
    "vaapi",
    "cuda",
    "qsv",
    "vulkan",
];

/// Типи апаратних пристроїв, з якими зібрано FFmpeg.
pub fn available() -> Vec<String> {
    let mut names = Vec::new();
    let mut t = AVHWDeviceType::AV_HWDEVICE_TYPE_NONE;
    loop {
        // SAFETY: функції лише читають статичні таблиці FFmpeg; ім'я — статичний рядок.
        t = unsafe { av_hwdevice_iterate_types(t) };
        if t == AVHWDeviceType::AV_HWDEVICE_TYPE_NONE {
            break;
        }
        let name = unsafe { CStr::from_ptr(av_hwdevice_get_type_name(t)) };
        names.push(name.to_string_lossy().into_owned());
    }
    names
}

/// Налаштоване апаратне декодування.
pub struct HwDecode {
    pub device: String,
    pix_fmt: AVPixelFormat,
}

impl HwDecode {
    /// Назва апаратного формату кадру (наприклад `videotoolbox_vld`).
    pub fn pix_fmt_name(&self) -> String {
        pix_fmt_name(self.pix_fmt)
    }

    /// Чи кадр лежить у пам'яті GPU (апаратний формат).
    pub fn is_hw_frame(&self, frame: &ffmpeg::frame::Video) -> bool {
        // SAFETY: кадр живий; читаємо лише поле формату.
        unsafe { (*frame.as_ptr()).format == self.pix_fmt as c_int }
    }

    /// Копіює апаратний кадр у системну пам'ять (`dst` перевикористовується).
    pub fn transfer(
        &self,
        src: &ffmpeg::frame::Video,
        dst: &mut ffmpeg::frame::Video,
    ) -> Result<(), ffmpeg::Error> {
        // SAFETY: обидва кадри живі й належать нам; dst звільняється перед копіюванням,
        // тому FFmpeg сам виділить буфери у підтримуваному програмному форматі.
        let ret = unsafe {
            av_frame_unref(dst.as_mut_ptr());
            av_hwframe_transfer_data(dst.as_mut_ptr(), src.as_ptr(), 0)
        };
        if ret < 0 {
            Err(ffmpeg::Error::from(ret))
        } else {
            Ok(())
        }
    }
}

fn pix_fmt_name(fmt: AVPixelFormat) -> String {
    // SAFETY: повертає статичний рядок або null.
    let name = unsafe { av_get_pix_fmt_name(fmt) };
    if name.is_null() {
        format!("{fmt:?}")
    } else {
        unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .into_owned()
    }
}

/// Вибирає формат кадру: апаратний, якщо декодер його пропонує, інакше програмний.
/// Бажаний апаратний формат зберігається в `opaque` контексту.
unsafe extern "C" fn get_hw_format(
    ctx: *mut AVCodecContext,
    list: *const AVPixelFormat,
) -> AVPixelFormat {
    // SAFETY: FFmpeg передає живий контекст і список, завершений AV_PIX_FMT_NONE.
    unsafe {
        let wanted = (*ctx).opaque as isize as c_int;
        let mut p = list;
        while *p != AVPixelFormat::AV_PIX_FMT_NONE {
            if *p as c_int == wanted {
                return *p;
            }
            p = p.add(1);
        }
        // Апаратний формат для цього потоку недоступний: FFmpeg вибере програмний.
        avcodec_default_get_format(ctx, list)
    }
}

/// Готує контекст декодера (до його відкриття) до апаратного декодування.
/// `wanted` — назва пристрою FFmpeg або `auto`. Помилка означає відкат на програмне.
pub fn attach(ctx: &mut ffmpeg::codec::context::Context, wanted: &str) -> Result<HwDecode, String> {
    let codec = ffmpeg::decoder::find(ctx.id()).ok_or("декодер не знайдено")?;
    let have = available();
    let candidates: Vec<&str> = if wanted == "auto" {
        AUTO_ORDER
            .iter()
            .copied()
            .filter(|n| have.iter().any(|h| h == n))
            .collect()
    } else {
        vec![wanted]
    };
    if candidates.is_empty() {
        return Err("FFmpeg зібрано без апаратних пристроїв".into());
    }

    let mut reasons = Vec::new();
    for name in candidates {
        match try_device(ctx, codec, name) {
            Ok(hw) => return Ok(hw),
            Err(e) => reasons.push(format!("{name}: {e}")),
        }
    }
    Err(reasons.join("; "))
}

fn try_device(
    ctx: &mut ffmpeg::codec::context::Context,
    codec: ffmpeg::Codec,
    name: &str,
) -> Result<HwDecode, String> {
    let cname = CString::new(name).map_err(|_| "некоректна назва")?;
    // SAFETY: рядок живий під час виклику.
    let device_type = unsafe { av_hwdevice_find_type_by_name(cname.as_ptr()) };
    if device_type == AVHWDeviceType::AV_HWDEVICE_TYPE_NONE {
        return Err(format!("невідомий пристрій (доступні: {:?})", available()));
    }

    let mut pix_fmt = None;
    for i in 0.. {
        // SAFETY: codec — статичний опис кодека FFmpeg; null означає кінець списку.
        let cfg = unsafe { avcodec_get_hw_config(codec.as_ptr(), i) };
        if cfg.is_null() {
            break;
        }
        let cfg = unsafe { &*cfg };
        if cfg.methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as c_int != 0
            && cfg.device_type == device_type
        {
            pix_fmt = Some(cfg.pix_fmt);
            break;
        }
    }
    let pix_fmt =
        pix_fmt.ok_or_else(|| format!("декодер {} не підтримує цей пристрій", codec.name()))?;

    let mut device = ptr::null_mut();
    // SAFETY: створюємо пристрій за замовчуванням; при успіху device — новий AVBufferRef.
    let ret = unsafe {
        av_hwdevice_ctx_create(&mut device, device_type, ptr::null(), ptr::null_mut(), 0)
    };
    if ret < 0 {
        return Err(format!(
            "пристрій не створено: {}",
            ffmpeg::Error::from(ret)
        ));
    }
    // SAFETY: контекст ще не відкрито; він отримує власне посилання на пристрій,
    // наше посилання звільняється. Колбек і opaque живуть разом з контекстом.
    unsafe {
        let raw = ctx.as_mut_ptr();
        (*raw).hw_device_ctx = av_buffer_ref(device);
        av_buffer_unref(&mut device);
        if (*raw).hw_device_ctx.is_null() {
            return Err("не вдалося передати пристрій декодеру".into());
        }
        (*raw).opaque = pix_fmt as c_int as isize as *mut c_void;
        (*raw).get_format = Some(get_hw_format);
    }
    Ok(HwDecode {
        device: name.to_string(),
        pix_fmt,
    })
}
