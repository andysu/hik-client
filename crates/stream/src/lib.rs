//! Обгортка над FFmpeg: підключення RTSP, декодування, слот останнього кадру.

pub mod backoff;
pub mod error;
pub mod frame;
pub mod slot;

pub use backoff::Backoff;
pub use error::{Stage, StreamError};
pub use frame::{ColorMatrix, ColorRange, Frame, FrameError, PixelFormat, Plane};
pub use slot::{FrameSlot, Stamped};
