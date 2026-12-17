//! Обгортка над FFmpeg: підключення RTSP, елементарний потік H.265 (ретранслятор),
//! декодування, слот останнього кадру.

pub mod backoff;
pub mod convert;
pub mod error;
pub mod frame;
pub mod hw;
pub mod nal;
pub mod slot;
pub mod source;

pub use backoff::Backoff;
pub use convert::{ConvertError, Converter};
pub use error::{Stage, StreamError};
pub use frame::{ColorMatrix, ColorRange, Frame, FrameError, PixelFormat, Plane};
pub use nal::{NalInput, NalOpener, NalRange, NalStream, NalUnit};
pub use slot::{FrameSlot, Stamped};
pub use source::{
    Archive, Control, Source, SourceConfig, SourceEvent, SourceStats, Speed, StreamInfo,
};

/// Ініціалізувати FFmpeg один раз на процес і залишити в журналі FFmpeg лише помилки
/// (Hikvision на початку кожного потоку дає попередження `PPS id out of range`).
pub fn init() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = ffmpeg_next::init();
        ffmpeg_next::util::log::set_level(ffmpeg_next::util::log::Level::Error);
    });
}
