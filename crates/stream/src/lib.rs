//! Обгортка над FFmpeg: підключення RTSP, елементарний потік H.265 (ретранслятор),
//! декодування, слот останнього кадру.

pub mod backoff;
pub mod clip;
pub mod convert;
pub mod error;
pub mod frame;
pub mod hw;
pub mod jpeg;
pub mod nal;
pub mod slot;
pub mod source;
pub mod step;

pub use backoff::Backoff;
pub use convert::{ConvertError, Converter};
pub use error::{Stage, StreamError};
pub use frame::{ColorMatrix, ColorRange, Frame, FrameError, PixelFormat, Plane};
pub use nal::{NalCodec, NalInput, NalOpener, NalRange, NalStream, NalUnit};
pub use slot::{FrameSlot, Stamped};
pub use source::{
    Archive, Control, Source, SourceConfig, SourceEvent, SourceStats, Speed, StreamInfo,
};
pub use step::Step;

/// Ініціалізувати FFmpeg один раз на процес і залишити в журналі FFmpeg лише помилки
/// (Hikvision на початку кожного потоку дає попередження `PPS id out of range`).
pub fn init() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = ffmpeg_next::init();
        ffmpeg_next::util::log::set_level(ffmpeg_next::util::log::Level::Error);
    });
}

/// Версія FFmpeg, з якою працює процес (бібліотеки, завантажені під час запуску),
/// наприклад `9.1`.
pub fn ffmpeg_version() -> String {
    // SAFETY: `av_version_info` повертає вказівник на статичний рядок із завершальним нулем.
    unsafe { std::ffi::CStr::from_ptr(ffmpeg_next::ffi::av_version_info()) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod version_tests {
    #[test]
    fn ffmpeg_version_is_known() {
        let v = super::ffmpeg_version();
        assert!(
            v.chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit() || c == 'n'),
            "{v}"
        );
    }
}
