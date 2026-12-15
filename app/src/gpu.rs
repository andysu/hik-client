//! Вікно, поверхня wgpu і рендер кадру.

use std::sync::Arc;
use std::time::{Duration, Instant};

use hikview_render::VideoRenderer;
use hikview_stream::{Frame, FrameError};
use winit::window::Window;

pub struct Gpu {
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: VideoRenderer,
    adapter: wgpu::AdapterInfo,
}

impl Gpu {
    pub fn new(window: Arc<Window>) -> Result<Self, Box<dyn std::error::Error>> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("поверхня несумісна з адаптером")?;
        // Шейдер видає значення вже в гамі sRGB, тож ціль без автоматичного кодування sRGB
        // зберігає точність; якщо такої немає, шейдер декодує гаму сам.
        let plain = config.format.remove_srgb_suffix();
        if surface.get_capabilities(&adapter).formats.contains(&plain) {
            config.format = plain;
        }
        surface.configure(&device, &config);
        let renderer = VideoRenderer::new(&device, config.format);
        Ok(Self {
            window,
            surface,
            device,
            queue,
            config,
            renderer,
            adapter: adapter.get_info(),
        })
    }

    pub fn describe(&self) -> String {
        format!(
            "GPU: {} ({:?}), backend {:?}, формат поверхні {:?}",
            self.adapter.name, self.adapter.device_type, self.adapter.backend, self.config.format
        )
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }

    pub fn upload(&mut self, frame: &Frame) -> Result<(), FrameError> {
        self.renderer.upload(&self.device, &self.queue, frame)
    }

    /// Намалювати кадр. Повертає час очікування вільного буфера поверхні (vsync), якщо
    /// кадр намальовано.
    pub fn draw(&mut self) -> Option<Duration> {
        let wait_started = Instant::now();
        let acquired = self.surface.get_current_texture();
        let waited = wait_started.elapsed();
        let (frame, suboptimal) = match acquired {
            wgpu::CurrentSurfaceTexture::Success(frame) => (frame, false),
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => (frame, true),
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return None;
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                // Поверхня змінилася (монітор, сон): переналаштувати і намалювати знову.
                self.surface.configure(&self.device, &self.config);
                self.window.request_redraw();
                return None;
            }
            other => {
                eprintln!("кадр поверхні недоступний: {other:?}");
                return None;
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.renderer
            .draw(&mut encoder, &view, (self.config.width, self.config.height));
        self.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        self.queue.present(frame);
        if suboptimal {
            self.surface.configure(&self.device, &self.config);
        }
        Some(waited)
    }
}
