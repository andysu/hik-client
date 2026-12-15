//! Показ одного кадру YUV: текстури площин, шейдер YUV → RGB, смуги по краях.

use hikview_stream::{Frame, FrameError, PixelFormat};

use crate::color::yuv_to_rgb;
use crate::layout::{Rect, fit};

const PARAMS_SIZE: u64 = 80;

/// Текстури площин під формат і роздільність кадру; перестворюються лише при їх зміні.
struct Textures {
    key: (PixelFormat, u32, u32),
    planes: Vec<wgpu::Texture>,
    bind_group: wgpu::BindGroup,
}

/// Рендер відеокадру в ціль формату, заданого при створенні.
pub struct VideoRenderer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    /// Заглушка 1×1 для третьої площини NV12.
    dummy: wgpu::Texture,
    target_srgb: bool,
    textures: Option<Textures>,
}

impl VideoRenderer {
    /// `target` — формат цілі рендера (поверхні вікна або текстури).
    pub fn new(device: &wgpu::Device, target: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("yuv"),
            source: wgpu::ShaderSource::Wgsl(include_str!("yuv.wgsl").into()),
        });
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("yuv"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(PARAMS_SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture_entry(2),
                texture_entry(3),
                texture_entry(4),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("yuv"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("yuv"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("yuv"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("yuv params"),
            size: PARAMS_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy = plane_texture(device, wgpu::TextureFormat::R8Unorm, 1, 1);
        Self {
            pipeline,
            layout,
            sampler,
            params,
            dummy,
            target_srgb: target.is_srgb(),
            textures: None,
        }
    }

    /// Роздільність останнього завантаженого кадру.
    pub fn frame_size(&self) -> Option<(u32, u32)> {
        self.textures.as_ref().map(|t| (t.key.1, t.key.2))
    }

    /// Завантажити кадр у текстури.
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &Frame,
    ) -> Result<(), FrameError> {
        frame.validate()?;
        let key = (frame.format, frame.width, frame.height);
        if self.textures.as_ref().is_none_or(|t| t.key != key) {
            self.textures = Some(self.create_textures(device, key));
        }
        let textures = self.textures.as_ref().expect("текстури створено вище");
        let sizes = frame.format.plane_sizes(frame.width, frame.height);
        for ((plane, size), texture) in frame.planes.iter().zip(&sizes).zip(&textures.planes) {
            let extent = texture.size();
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &plane.data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(plane.stride as u32),
                    rows_per_image: Some(size.rows as u32),
                },
                extent,
            );
        }

        let c = yuv_to_rgb(frame.range, frame.matrix);
        let mut bytes = Vec::with_capacity(PARAMS_SIZE as usize);
        for row in c.rows.iter().chain([&c.offset]) {
            for v in row.iter().chain([&0.0]) {
                bytes.extend_from_slice(&v.to_ne_bytes());
            }
        }
        let flags = [
            u32::from(frame.format == PixelFormat::Nv12),
            u32::from(self.target_srgb),
            0,
            0,
        ];
        for f in flags {
            bytes.extend_from_slice(&f.to_ne_bytes());
        }
        queue.write_buffer(&self.params, 0, &bytes);
        Ok(())
    }

    fn create_textures(&self, device: &wgpu::Device, key: (PixelFormat, u32, u32)) -> Textures {
        let (format, w, h) = key;
        let sizes = format.plane_sizes(w, h);
        let planes: Vec<wgpu::Texture> = match format {
            PixelFormat::Nv12 => vec![
                plane_texture(device, wgpu::TextureFormat::R8Unorm, w, h),
                // UV: два байти на піксель кольоровості.
                plane_texture(
                    device,
                    wgpu::TextureFormat::Rg8Unorm,
                    (sizes[1].row_bytes / 2) as u32,
                    sizes[1].rows as u32,
                ),
            ],
            PixelFormat::I420 => sizes
                .iter()
                .map(|s| {
                    plane_texture(
                        device,
                        wgpu::TextureFormat::R8Unorm,
                        s.row_bytes as u32,
                        s.rows as u32,
                    )
                })
                .collect(),
        };
        // Виді площин і заглушки: для NV12 views[2] — заглушка, для I420 — площина V.
        let views: Vec<wgpu::TextureView> = planes
            .iter()
            .chain(std::iter::once(&self.dummy))
            .map(|t| t.create_view(&wgpu::TextureViewDescriptor::default()))
            .collect();
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("yuv"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&views[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&views[1]),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&views[2]),
                },
            ],
        });
        Textures {
            key,
            planes,
            bind_group,
        }
    }

    /// Очистити ціль чорним і намалювати останній кадр (якщо є) зі збереженням пропорцій.
    /// Повертає прямокутник кадру.
    pub fn draw(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        target_size: (u32, u32),
    ) -> Option<Rect> {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("video"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        let textures = self.textures.as_ref()?;
        let rect = fit(textures.key.1, textures.key.2, target_size.0, target_size.1);
        if rect.w == 0 || rect.h == 0 {
            return None;
        }
        pass.set_viewport(
            rect.x as f32,
            rect.y as f32,
            rect.w as f32,
            rect.h as f32,
            0.0,
            1.0,
        );
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &textures.bind_group, &[]);
        pass.draw(0..3, 0..1);
        Some(rect)
    }
}

fn plane_texture(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("yuv plane"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}
