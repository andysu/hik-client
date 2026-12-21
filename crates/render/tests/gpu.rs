//! Рендер кадру в текстуру поза екраном і порівняння пікселів з еталоном на процесорі.
//! Без GPU тести пропускаються з повідомленням.

use hikview_render::color::yuv_to_rgb;
use hikview_render::{Rect, VideoRenderer, grid};
use hikview_stream::{ColorMatrix, ColorRange, Frame, PixelFormat, Plane};

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    // Звільняється після device і queue (поля звільняються в порядку оголошення).
    _one_at_a_time: std::sync::MutexGuard<'static, ()>,
}

/// Тести з GPU — по одному: драйвер AMD на Windows падав (STATUS_ACCESS_VIOLATION), коли
/// кілька тестів одночасно створювали власні пристрої; послідовно все проходить.
static GPU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn gpu() -> Option<Gpu> {
    // Тест, що впав з паніки, не блокує решту.
    let lock = GPU_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .ok()?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
    Some(Gpu {
        device,
        queue,
        _one_at_a_time: lock,
    })
}

/// Кадр одного кольору; `pad` — додаткові байти вирівнювання в кожному рядку.
fn solid(
    format: PixelFormat,
    w: u32,
    h: u32,
    yuv: [u8; 3],
    range: ColorRange,
    pad: usize,
) -> Frame {
    let sizes = format.plane_sizes(w, h);
    let planes = sizes
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let stride = s.row_bytes + pad;
            let mut data = vec![0xEE; stride * (s.rows - 1) + s.row_bytes];
            for r in 0..s.rows {
                for c in 0..s.row_bytes {
                    data[r * stride + c] = match (format, i) {
                        (_, 0) => yuv[0],
                        (PixelFormat::Nv12, _) => yuv[1 + c % 2],
                        (PixelFormat::I420, n) => yuv[n],
                    };
                }
            }
            Plane { data, stride }
        })
        .collect();
    Frame {
        width: w,
        height: h,
        format,
        planes,
        pts: None,
        time_ms: None,
        key: true,
        range,
        matrix: ColorMatrix::Bt601,
    }
}

/// Намалювати кадр у ціль `tw`×`th` і повернути RGBA-пікселі.
fn render(g: &Gpu, frame: &Frame, target: wgpu::TextureFormat, tw: u32, th: u32) -> Vec<u8> {
    let cell = Rect {
        x: 0,
        y: 0,
        w: tw,
        h: th,
    };
    render_tiles(g, &[Some(frame)], &[cell], target, tw, th)
}

/// Намалювати плитки: кадр `frames[i]` (якщо є) у комірці `cells[i]`.
fn render_tiles(
    g: &Gpu,
    frames: &[Option<&Frame>],
    cells: &[Rect],
    target: wgpu::TextureFormat,
    tw: u32,
    th: u32,
) -> Vec<u8> {
    let mut r = VideoRenderer::new(&g.device, target);
    for (i, frame) in frames.iter().enumerate() {
        if let Some(frame) = frame {
            r.upload(&g.device, &g.queue, i, frame)
                .expect("кадр коректний");
        }
    }
    let texture = g.device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: tw,
            height: th,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: target,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let row = tw * 4;
    assert_eq!(
        row % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT,
        0,
        "ширина цілі для зчитування"
    );
    let buffer = g.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row * th),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = g
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    r.draw(&mut enc, &view, cells);
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(th),
            },
        },
        texture.size(),
    );
    g.queue.submit([enc.finish()]);
    buffer.map_async(wgpu::MapMode::Read, .., |r| r.expect("map"));
    g.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    buffer.get_mapped_range(..).expect("mapped").to_vec()
}

fn pixel(px: &[u8], tw: u32, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * tw + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2]]
}

fn expected(yuv: [u8; 3], range: ColorRange) -> [u8; 3] {
    yuv_to_rgb(range, ColorMatrix::Bt601)
        .apply(yuv[0], yuv[1], yuv[2])
        .map(|v| (v * 255.0).round() as u8)
}

fn assert_close(got: [u8; 3], want: [u8; 3], what: &str) {
    let ok = got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 2);
    assert!(ok, "{what}: отримано {got:?}, очікувалось {want:?}");
}

#[test]
fn colors_match_cpu_reference() {
    let Some(g) = gpu() else {
        eprintln!("GPU немає: тест пропущено");
        return;
    };
    // Червоний, зелений, синій 100 % і сірий (BT.601, обмежений діапазон), повний діапазон.
    let cases = [
        ([81, 90, 240], ColorRange::Limited),
        ([145, 54, 34], ColorRange::Limited),
        ([41, 240, 110], ColorRange::Limited),
        ([126, 128, 128], ColorRange::Limited),
        ([76, 85, 255], ColorRange::Full),
        ([200, 100, 160], ColorRange::Full),
    ];
    for format in [PixelFormat::I420, PixelFormat::Nv12] {
        for (w, h, pad) in [(64, 64, 0), (65, 49, 0), (64, 64, 32)] {
            for (yuv, range) in cases {
                let frame = solid(format, w, h, yuv, range, pad);
                let px = render(&g, &frame, wgpu::TextureFormat::Rgba8Unorm, 64, 64);
                let what = format!("{format:?} {w}x{h} pad {pad} {yuv:?} {range:?}");
                assert_close(pixel(&px, 64, 32, 32), expected(yuv, range), &what);
            }
        }
    }
}

#[test]
fn srgb_target_gives_same_bytes() {
    let Some(g) = gpu() else {
        eprintln!("GPU немає: тест пропущено");
        return;
    };
    for yuv in [[81, 90, 240], [126, 128, 128], [60, 140, 120]] {
        let frame = solid(PixelFormat::I420, 64, 64, yuv, ColorRange::Limited, 0);
        let lin = render(&g, &frame, wgpu::TextureFormat::Rgba8Unorm, 64, 64);
        let srgb = render(&g, &frame, wgpu::TextureFormat::Rgba8UnormSrgb, 64, 64);
        assert_close(
            pixel(&srgb, 64, 32, 32),
            pixel(&lin, 64, 32, 32),
            &format!("sRGB {yuv:?}"),
        );
    }
}

#[test]
fn letterbox_is_black() {
    let Some(g) = gpu() else {
        eprintln!("GPU немає: тест пропущено");
        return;
    };
    // Кадр 64×64 у цілі 128×64: смуги по 32 пікселі зліва і справа.
    let yuv = [235, 128, 128];
    let frame = solid(PixelFormat::I420, 64, 64, yuv, ColorRange::Limited, 0);
    let px = render(&g, &frame, wgpu::TextureFormat::Rgba8Unorm, 128, 64);
    assert_eq!(pixel(&px, 128, 5, 32), [0, 0, 0]);
    assert_eq!(pixel(&px, 128, 122, 32), [0, 0, 0]);
    assert_close(pixel(&px, 128, 64, 32), [255, 255, 255], "центр");
    assert_close(pixel(&px, 128, 33, 32), [255, 255, 255], "лівий край кадру");
}

#[test]
fn grid_tiles_have_own_frames_and_colors() {
    let Some(g) = gpu() else {
        eprintln!("GPU немає: тест пропущено");
        return;
    };
    // 2×2 у 128×64 з проміжком 2: комірки 63×31.
    let cells = grid(2, 2, 128, 64, 2);
    assert_eq!(
        cells[1],
        Rect {
            x: 65,
            y: 0,
            w: 63,
            h: 31
        }
    );
    // Однаковий YUV, різний діапазон: різні кольори доводять, що параметри в кожної плитки свої.
    let yuv = [81, 90, 240];
    let a = solid(PixelFormat::I420, 32, 16, yuv, ColorRange::Limited, 0);
    let b = solid(PixelFormat::Nv12, 32, 16, yuv, ColorRange::Full, 0);
    let c = solid(
        PixelFormat::I420,
        16,
        16,
        [235, 128, 128],
        ColorRange::Limited,
        0,
    );
    let px = render_tiles(
        &g,
        &[Some(&a), Some(&b), None, Some(&c)],
        &cells,
        wgpu::TextureFormat::Rgba8Unorm,
        128,
        64,
    );
    let centre = |r: Rect| (r.x + r.w / 2, r.y + r.h / 2);
    let at = |r: Rect| {
        let (x, y) = centre(r);
        pixel(&px, 128, x, y)
    };
    assert_close(at(cells[0]), expected(yuv, ColorRange::Limited), "плитка 0");
    assert_close(at(cells[1]), expected(yuv, ColorRange::Full), "плитка 1");
    assert_eq!(at(cells[2]), [0, 0, 0], "порожня плитка — чорна");
    assert_close(at(cells[3]), [255, 255, 255], "плитка 3");
    // Проміжок між плитками — колір тла (0,02 лінійно ≈ 5).
    assert_close(pixel(&px, 128, 64, 10), [5, 5, 5], "проміжок");
    // Квадратний кадр у комірці 63×31 (x 65..128): смуги по 16 пікселів зліва і справа
    // чорні, а не колір тла.
    assert_eq!(pixel(&px, 128, 70, 48), [0, 0, 0], "смуга в комірці 3");
    assert_eq!(pixel(&px, 128, 124, 48), [0, 0, 0], "смуга в комірці 3");
}
