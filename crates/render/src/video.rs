//! Показ кадрів YUV у плитках: текстури площин, шейдер YUV → RGB, смуги по краях.
//! Усі плитки малюються за один прохід рендера.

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

/// Плитка: власні параметри кольору і текстури останнього кадру.
struct Tile {
    params: wgpu::Buffer,
    textures: Option<Textures>,
}

/// Колір проміжків між плитками, поки застосунок не задав свій ([`VideoRenderer::set_gap`]).
const GAP_COLOR: wgpu::Color = wgpu::Color {
    r: 0.02,
    g: 0.02,
    b: 0.02,
    a: 1.0,
};

/// Рендер відеокадрів у плитки цілі формату, заданого при створенні.
pub struct VideoRenderer {
    pipeline: wgpu::RenderPipeline,
    solid: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// Заглушка 1×1 для третьої площини NV12.
    dummy: wgpu::Texture,
    target_srgb: bool,
    tiles: Vec<Tile>,
    gap: wgpu::Color,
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
        // Заливка комірки: той самий вершинний шейдер, без прив'язок.
        let solid_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("solid"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let solid = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("solid"),
            layout: Some(&solid_layout),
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
                entry_point: Some("fs_solid"),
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
        let dummy = plane_texture(device, wgpu::TextureFormat::R8Unorm, 1, 1);
        Self {
            pipeline,
            solid,
            layout,
            sampler,
            dummy,
            target_srgb: target.is_srgb(),
            gap: GAP_COLOR,
            tiles: Vec::new(),
        }
    }

    /// Роздільність останнього кадру плитки.
    pub fn frame_size(&self, tile: usize) -> Option<(u32, u32)> {
        let t = self.tiles.get(tile)?.textures.as_ref()?;
        Some((t.key.1, t.key.2))
    }

    /// Забрати кадр плитки: вона показуватиметься порожньою. Текстури звільняються.
    pub fn clear(&mut self, tile: usize) {
        if let Some(t) = self.tiles.get_mut(tile) {
            t.textures = None;
        }
    }

    /// Завантажити кадр у текстури плитки `tile` (плитки створюються за потреби).
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        tile: usize,
        frame: &Frame,
    ) -> Result<(), FrameError> {
        frame.validate()?;
        while self.tiles.len() <= tile {
            self.tiles.push(Tile {
                params: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("yuv params"),
                    size: PARAMS_SIZE,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                textures: None,
            });
        }
        let key = (frame.format, frame.width, frame.height);
        if self.tiles[tile]
            .textures
            .as_ref()
            .is_none_or(|t| t.key != key)
        {
            let textures = self.create_textures(device, &self.tiles[tile].params, key);
            self.tiles[tile].textures = Some(textures);
        }
        let t = &self.tiles[tile];
        let textures = t.textures.as_ref().expect("текстури створено вище");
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
        queue.write_buffer(&t.params, 0, &bytes);
        Ok(())
    }

    fn create_textures(
        &self,
        device: &wgpu::Device,
        params: &wgpu::Buffer,
        key: (PixelFormat, u32, u32),
    ) -> Textures {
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
                    resource: params.as_entire_binding(),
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

    /// Колір проміжків між плитками в sRGB (0–255), як його задає тема застосунку. Для
    /// цілі sRGB колір очищення лінійний, тож переводиться; для іншої — як є.
    pub fn set_gap(&mut self, rgb: [u8; 3]) {
        let f = |v: u8| {
            let v = f64::from(v) / 255.0;
            if !self.target_srgb {
                v
            } else if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        self.gap = wgpu::Color {
            r: f(rgb[0]),
            g: f(rgb[1]),
            b: f(rgb[2]),
            a: 1.0,
        };
    }

    /// Очистити ціль кольором проміжків і намалювати плитки за один прохід: комірка
    /// `cells[i]` заливається чорним, у неї вписується останній кадр плитки `i` (якщо є).
    /// Повертає прямокутник кадру кожної комірки.
    pub fn draw(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        cells: &[Rect],
    ) -> Vec<Option<Rect>> {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("video"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(self.gap),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        let viewport = |pass: &mut wgpu::RenderPass, r: Rect| {
            pass.set_viewport(r.x as f32, r.y as f32, r.w as f32, r.h as f32, 0.0, 1.0);
        };
        cells
            .iter()
            .enumerate()
            .map(|(i, &cell)| {
                if cell.w == 0 || cell.h == 0 {
                    return None;
                }
                viewport(&mut pass, cell);
                pass.set_pipeline(&self.solid);
                pass.draw(0..3, 0..1);
                let textures = self.tiles.get(i)?.textures.as_ref()?;
                let fitted = fit(textures.key.1, textures.key.2, cell.w, cell.h);
                if fitted.w == 0 || fitted.h == 0 {
                    return None;
                }
                let rect = Rect {
                    x: cell.x + fitted.x,
                    y: cell.y + fitted.y,
                    ..fitted
                };
                viewport(&mut pass, rect);
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &textures.bind_group, &[]);
                pass.draw(0..3, 0..1);
                Some(rect)
            })
            .collect()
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
