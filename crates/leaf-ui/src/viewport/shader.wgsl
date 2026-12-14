struct Globals {
    target_size: vec2<f32>,
    target_is_srgb: u32,
    _pad: u32,
}

struct PageUniform {
    rect_phys: vec4<f32>,
    uv_rect: vec4<f32>,
    dark_bg: vec4<f32>,
    dark_fg: vec4<f32>,
    shader_mode: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

struct SolidUniform {
    rect_phys: vec4<f32>,
    color: vec4<f32>,
}

@group(0) @binding(0)
var<uniform> globals: Globals;

@group(0) @binding(1)
var page_sampler: sampler;

@group(0) @binding(2)
var<uniform> page_u: PageUniform;

@group(0) @binding(3)
var<uniform> solid_u: SolidUniform;

@group(1) @binding(0)
var page_tex: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

fn quad_corner(vid: u32) -> vec2<f32> {
    switch vid {
        case 0u: { return vec2<f32>(0.0, 0.0); }
        case 1u: { return vec2<f32>(1.0, 0.0); }
        case 2u: { return vec2<f32>(0.0, 1.0); }
        case 3u: { return vec2<f32>(1.0, 0.0); }
        case 4u: { return vec2<f32>(1.0, 1.0); }
        default: { return vec2<f32>(0.0, 1.0); }
    }
}

fn srgb_to_linear_ch(c: f32) -> f32 {
    if c <= 0.04045 {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        srgb_to_linear_ch(rgb.r),
        srgb_to_linear_ch(rgb.g),
        srgb_to_linear_ch(rgb.b),
    );
}

// Zathura `recolor-keephue` algorithm (zathura/render.c) ported to WGSL:
// Preserves hue and saturation in HSL space while mapping lightness cleanly
// between dark_bg (#0f0f0f) and dark_fg (#d8d8d8).
fn rgb_to_hsl(rgb: vec3<f32>) -> vec3<f32> {
    let maxc = max(rgb.r, max(rgb.g, rgb.b));
    let minc = min(rgb.r, min(rgb.g, rgb.b));
    let l = (maxc + minc) * 0.5;
    let d = maxc - minc;
    if d < 1e-5 {
        return vec3<f32>(0.0, 0.0, l);
    }
    let s = select(d / (2.0 - maxc - minc), d / (maxc + minc), l < 0.5);
    var h: f32 = 0.0;
    if maxc == rgb.r {
        h = (rgb.g - rgb.b) / d + select(0.0, 6.0, rgb.g < rgb.b);
    } else if maxc == rgb.g {
        h = (rgb.b - rgb.r) / d + 2.0;
    } else {
        h = (rgb.r - rgb.g) / d + 4.0;
    }
    return vec3<f32>(h / 6.0, s, l);
}

fn hue_to_rgb(p: f32, q: f32, t_in: f32) -> f32 {
    var t = t_in;
    if t < 0.0 { t += 1.0; }
    if t > 1.0 { t -= 1.0; }
    if t < 1.0 / 6.0 { return p + (q - p) * 6.0 * t; }
    if t < 0.5 { return q; }
    if t < 2.0 / 3.0 { return p + (q - p) * (2.0 / 3.0 - t) * 6.0; }
    return p;
}

fn hsl_to_rgb(hsl: vec3<f32>) -> vec3<f32> {
    let h = hsl.x;
    let s = hsl.y;
    let l = hsl.z;
    if s < 1e-5 {
        return vec3<f32>(l, l, l);
    }
    let q = select(l + s - l * s, l * (1.0 + s), l < 0.5);
    let p = 2.0 * l - q;
    return vec3<f32>(
        hue_to_rgb(p, q, h + 1.0 / 3.0),
        hue_to_rgb(p, q, h),
        hue_to_rgb(p, q, h - 1.0 / 3.0),
    );
}

fn apply_recolor_keephue(rgb_srgb: vec3<f32>, bg_srgb: vec3<f32>, fg_srgb: vec3<f32>) -> vec3<f32> {
    let hsl = rgb_to_hsl(rgb_srgb);
    let inv_l = 1.0 - hsl.z;
    let recolored = hsl_to_rgb(vec3<f32>(hsl.x, hsl.y, inv_l));
    // Map [0..1] onto [bg .. fg] in perceptual gamma-encoded space, matching
    // Zathura's Cairo ARGB32 channel interpolation with zero white halos.
    return mix(bg_srgb, fg_srgb, clamp(recolored, vec3<f32>(0.0), vec3<f32>(1.0)));
}

@vertex
fn page_vs(@builtin(vertex_index) vid: u32) -> VsOut {
    let corner = quad_corner(vid);
    let px = page_u.rect_phys.xy + corner * page_u.rect_phys.zw;
    let ndc = vec2<f32>(
        (px.x / globals.target_size.x) * 2.0 - 1.0,
        1.0 - (px.y / globals.target_size.y) * 2.0,
    );
    let uv = page_u.uv_rect.xy + corner * page_u.uv_rect.zw;
    return VsOut(vec4<f32>(ndc, 0.0, 1.0), uv);
}

@fragment
fn page_fs(in: VsOut) -> @location(0) vec4<f32> {
    let texel = textureSample(page_tex, page_sampler, in.uv);
    // Un-premultiply safely when alpha < 1.0.
    var rgb = texel.rgb;
    if texel.a > 1e-4 && texel.a < 0.999 {
        rgb = clamp(rgb / texel.a, vec3<f32>(0.0), vec3<f32>(1.0));
    }

    var out_rgb = rgb;
    if page_u.shader_mode == 1u {
        out_rgb = apply_recolor_keephue(rgb, page_u.dark_bg.rgb, page_u.dark_fg.rgb);
    } else if page_u.shader_mode == 2u {
        let sepia_bg = vec3<f32>(0.9569, 0.9255, 0.8471); // #f4ecd8
        let sepia_fg = vec3<f32>(0.2314, 0.1961, 0.1569); // #3b3228
        out_rgb = mix(sepia_fg, sepia_bg, rgb);
    }

    if globals.target_is_srgb == 1u {
        out_rgb = srgb_to_linear(out_rgb);
    }
    return vec4<f32>(out_rgb, 1.0);
}

struct SolidVsOut {
    @builtin(position) pos: vec4<f32>,
}

@vertex
fn solid_vs(@builtin(vertex_index) vid: u32) -> SolidVsOut {
    let corner = quad_corner(vid);
    let px = solid_u.rect_phys.xy + corner * solid_u.rect_phys.zw;
    let ndc = vec2<f32>(
        (px.x / globals.target_size.x) * 2.0 - 1.0,
        1.0 - (px.y / globals.target_size.y) * 2.0,
    );
    return SolidVsOut(vec4<f32>(ndc, 0.0, 1.0));
}

@fragment
fn solid_fs() -> @location(0) vec4<f32> {
    var rgb = solid_u.color.rgb;
    if globals.target_is_srgb == 1u {
        rgb = srgb_to_linear(rgb);
    }
    return vec4<f32>(rgb, solid_u.color.a);
}
