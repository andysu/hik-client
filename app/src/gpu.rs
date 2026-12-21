//! Вікно, поверхня wgpu, рендер плиток і накладки egui поверх них.

use std::sync::Arc;
use std::time::{Duration, Instant};

use hikview_core::ui_state::Graphics;
use hikview_render::{Rect, VideoRenderer};
use hikview_stream::{Frame, FrameError};
use winit::window::Window;

pub struct Gpu {
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: VideoRenderer,
    egui: egui_wgpu::Renderer,
    adapter: wgpu::AdapterInfo,
    /// Ліміти, з якими відкрито пристрій (ті, що має адаптер).
    limits: wgpu::Limits,
}

/// Рушії wgpu для налаштування.
fn backends(graphics: Graphics) -> wgpu::Backends {
    match graphics {
        Graphics::Auto => wgpu::Backends::default(),
        Graphics::Vulkan => wgpu::Backends::VULKAN,
        Graphics::Dx12 => wgpu::Backends::DX12,
        Graphics::Metal => wgpu::Backends::METAL,
        Graphics::Gl => wgpu::Backends::GL,
    }
}

/// Рушій зі змінної `WGPU_BACKEND`, якщо її задано: тоді налаштування не діє.
fn env_backends() -> bool {
    std::env::var_os("WGPU_BACKEND").is_some_and(|v| !v.is_empty())
}

/// Налаштування, що відповідає рушію, на якому працює запуск.
pub fn graphics_of(backend: wgpu::Backend) -> Graphics {
    match backend {
        wgpu::Backend::Vulkan => Graphics::Vulkan,
        wgpu::Backend::Dx12 => Graphics::Dx12,
        wgpu::Backend::Metal => Graphics::Metal,
        wgpu::Backend::Gl => Graphics::Gl,
        _ => Graphics::Auto,
    }
}

impl Gpu {
    /// `on_lost` викликається (з будь-якого потоку), коли драйвер втратив пристрій GPU:
    /// тоді [`Gpu`] треба створити заново (Фаза 12.5).
    /// `graphics` — рушій з налаштувань (13.D.1); змінна `WGPU_BACKEND` має пріоритет.
    /// Якщо вибраний рушій недоступний — «Авто» із записом у журнал.
    pub fn new(
        window: Arc<Window>,
        graphics: Graphics,
        on_lost: impl Fn(String) + Send + Sync + 'static,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let on_lost: Arc<dyn Fn(String) + Send + Sync> = Arc::new(on_lost);
        // Невдача на будь-якому кроці з вибраним рушієм — повтор з «Авто», щоб вікно
        // відкрилося і вибір можна було змінити в меню. Зі змінною `WGPU_BACKEND`
        // повтор нічого не змінить.
        match Self::open(window.clone(), backends(graphics), on_lost.clone()) {
            Ok(gpu) => Ok(gpu),
            Err(e) if graphics != Graphics::Auto && !env_backends() => {
                tracing::warn!("графіка «{}»: {e}; цей запуск — «Авто»", graphics.label());
                Self::open(window, backends(Graphics::Auto), on_lost)
            }
            Err(e) => Err(e),
        }
    }

    fn open(
        window: Arc<Window>,
        backends: wgpu::Backends,
        on_lost: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backends;
        let instance = wgpu::Instance::new(desc.with_env());
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))?;
        // Ліміти — ті, що має адаптер, а не типові wgpu: типові вимагають обчислювальних
        // шейдерів, яких немає, наприклад, у відеоадаптера Windows у Parallels Desktop
        // («max_compute_workgroups_per_dimension … allowed 0»). Програма лише малює, тож
        // compute їй не потрібен, а більші за типові ліміти нічого не ламають.
        let limits = adapter.limits();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_limits: limits.clone(),
                ..Default::default()
            }))?;
        // `Destroyed` — пристрій знищено нами (заміна після втрати, вихід): не втрата.
        device.set_device_lost_callback(move |reason, message| {
            if reason != wgpu::DeviceLostReason::Destroyed {
                on_lost(message);
            }
        });
        // Типовий обробник панікує; помилку перевірки краще записати і працювати далі.
        // Повторювана на кожному кадрі помилка не повинна витіснити журнал: перші 10,
        // далі — кожна тисячна.
        let errors = std::sync::atomic::AtomicU64::new(0);
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            let n = errors.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 10 || n.is_multiple_of(1000) {
                tracing::error!("помилка GPU (№{n}): {e}");
            }
        }));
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
        let egui = egui_wgpu::Renderer::new(&device, config.format, Default::default());
        Ok(Self {
            window,
            surface,
            device,
            queue,
            config,
            renderer,
            egui,
            adapter: adapter.get_info(),
            limits,
        })
    }

    /// Рушій, на якому працює цей [`Gpu`].
    pub fn backend(&self) -> wgpu::Backend {
        self.adapter.backend
    }

    pub fn describe(&self) -> String {
        format!(
            "GPU: {} ({:?}), backend {:?}, формат поверхні {:?}, текстура до {}, обчислювальні шейдери: {}",
            self.adapter.name,
            self.adapter.device_type,
            self.adapter.backend,
            self.config.format,
            self.limits.max_texture_dimension_2d,
            if self.limits.max_compute_workgroups_per_dimension > 0 {
                "є"
            } else {
                "немає"
            }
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

    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    pub fn upload(&mut self, tile: usize, frame: &Frame) -> Result<(), FrameError> {
        self.renderer.upload(&self.device, &self.queue, tile, frame)
    }

    /// Колір проміжків між плитками (sRGB), 8.7.7.
    pub fn set_gap(&mut self, rgb: [u8; 3]) {
        self.renderer.set_gap(rgb);
    }

    /// Прибрати кадр плитки (показувати порожньою).
    pub fn clear(&mut self, tile: usize) {
        self.renderer.clear(tile);
    }

    /// Намалювати плитки в комірках `cells` і накладку egui (`overlay`, уже тесельовану).
    /// Повертає час очікування вільного буфера поверхні (vsync), якщо кадр намальовано.
    pub fn draw(&mut self, cells: &[Rect], mut overlay: Overlay) -> Option<Duration> {
        // Зміни текстур egui (атлас шрифтів) застосовуються, навіть якщо кадр не намалюється:
        // наступні кадри покладаються на них.
        for (id, deltas) in &overlay.textures.set {
            for delta in deltas {
                self.egui
                    .update_texture(&self.device, &self.queue, *id, delta);
            }
        }
        let drawn = self.draw_inner(cells, &overlay);
        for id in &overlay.textures.free {
            self.egui.free_texture(id);
        }
        // Зміни застосовано; egui перевіряє це при знищенні.
        overlay.textures.clear();
        drawn
    }

    fn draw_inner(&mut self, cells: &[Rect], overlay: &Overlay) -> Option<Duration> {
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
                tracing::warn!("кадр поверхні недоступний: {other:?}");
                return None;
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        self.renderer.draw(&mut encoder, &view, cells);

        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point: overlay.pixels_per_point,
        };
        let extra = self.egui.update_buffers(
            &self.device,
            &self.queue,
            &mut encoder,
            &overlay.primitives,
            &screen,
        );
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("overlay"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                })
                .forget_lifetime();
            self.egui.render(&mut pass, &overlay.primitives, &screen);
        }
        self.queue
            .submit(extra.into_iter().chain([encoder.finish()]));
        self.window.pre_present_notify();
        self.queue.present(frame);
        if suboptimal {
            self.surface.configure(&self.device, &self.config);
        }
        Some(waited)
    }
}

/// Накладка egui для одного кадру: тесельовані фігури і зміни текстур шрифтів.
pub struct Overlay {
    pub primitives: Vec<egui::ClippedPrimitive>,
    pub textures: egui::TexturesDelta,
    pub pixels_per_point: f32,
}
