//! Рендер wgpu: текстури YUV, шейдер YUV → RGB, розміщення кадру.

pub mod color;
pub mod layout;
mod video;

pub use layout::{Rect, fit};
pub use video::VideoRenderer;
