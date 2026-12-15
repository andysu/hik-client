//! Рендер wgpu: текстури YUV, шейдер YUV → RGB, розміщення кадру.

pub mod color;
pub mod layout;
mod video;

pub use layout::{MAX_TILES, Rect, fit, grid, grid_dims};
pub use video::VideoRenderer;
