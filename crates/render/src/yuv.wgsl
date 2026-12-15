// YUV → RGB для кадру плитки (NV12 або I420). Коефіцієнти — у `Params` (див. color.rs).
// `fs_solid` заливає комірку плитки чорним (тло під смугами і порожня плитка).

struct Params {
    // Рядки матриці для R, G, B (xyz), w не використовується.
    row_r: vec4<f32>,
    row_g: vec4<f32>,
    row_b: vec4<f32>,
    // Зсув Y, U, V (xyz).
    offset: vec4<f32>,
    // x: 1 — NV12 (UV в одній текстурі), 0 — I420; y: 1 — ціль sRGB, вихід переводиться в лінійний.
    flags: vec4<u32>,
}

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var tex_y: texture_2d<f32>;
// NV12: площина UV (`Rg8`); I420: площина U.
@group(0) @binding(3) var tex_u: texture_2d<f32>;
// I420: площина V; NV12: не використовується.
@group(0) @binding(4) var tex_v: texture_2d<f32>;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

// Один трикутник, що покриває весь viewport; uv 0–1 у межах viewport.
@vertex
fn vs(@builtin(vertex_index) i: u32) -> VOut {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    var out: VOut;
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    let y = textureSample(tex_y, samp, in.uv).r;
    let uv_nv12 = textureSample(tex_u, samp, in.uv).rg;
    let v_i420 = textureSample(tex_v, samp, in.uv).r;
    var c = vec2<f32>(uv_nv12.r, v_i420);
    if p.flags.x == 1u {
        c = uv_nv12;
    }
    let d = vec3<f32>(y, c) - p.offset.xyz;
    var rgb = clamp(
        vec3<f32>(dot(p.row_r.xyz, d), dot(p.row_g.xyz, d), dot(p.row_b.xyz, d)),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    // Значення після матриці вже в гамі sRGB; ціль sRGB закодує їх ще раз, тож спершу декодуємо.
    if p.flags.y == 1u {
        rgb = srgb_to_linear(rgb);
    }
    return vec4<f32>(rgb, 1.0);
}

@fragment
fn fs_solid() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
}
