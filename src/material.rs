//! Surface detail for 3D models: glTF textures, image textures projected without UVs
//! (triplanar) and procedural solid materials (`surface: "masonry"`, ...).
//!
//! Everything here is evaluated per shaded sample by the CPU backend. Inputs are the
//! sample's object-space position and normal (so detail sticks to a part when it moves),
//! its UV / vertex colour when the mesh has them, and the pixel footprint in object
//! units, which picks texture mip levels and drops noise octaves finer than a pixel
//! (the procedural equivalent of mipmapping).

use crate::model::V3;
use anyhow::{anyhow, Context, Result};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, RwLock};

// ---------------------------------------------------------------- textures

/// An RGBA8 texture with a full mip chain (box-filtered).
pub(crate) struct Tex {
    mips: Vec<Mip>,
    /// Colour data (base colour, emissive): decode sRGB to linear when sampling.
    pub srgb: bool,
}

struct Mip {
    w: usize,
    h: usize,
    px: Vec<[u8; 4]>,
}

static SRGB_LUT: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
});

impl Tex {
    pub fn from_rgba8(w: usize, h: usize, px: Vec<[u8; 4]>, srgb: bool) -> Tex {
        let mut mips = vec![Mip { w, h, px }];
        while let Some(last) = mips.last().filter(|m| m.w > 1 || m.h > 1) {
            let (nw, nh) = ((last.w / 2).max(1), (last.h / 2).max(1));
            let mut out = Vec::with_capacity(nw * nh);
            for y in 0..nh {
                for x in 0..nw {
                    let mut acc = [0u32; 4];
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let sx = (x * 2 + dx).min(last.w - 1);
                        let sy = (y * 2 + dy).min(last.h - 1);
                        let p = last.px[sy * last.w + sx];
                        for k in 0..4 {
                            acc[k] += p[k] as u32;
                        }
                    }
                    out.push(acc.map(|v| ((v + 2) / 4) as u8));
                }
            }
            mips.push(Mip { w: nw, h: nh, px: out });
        }
        Tex { mips, srgb }
    }

    pub fn decode(bytes: &[u8], srgb: bool) -> Result<Tex> {
        let img = image::load_from_memory(bytes).context("decode texture")?.to_rgba8();
        let (w, h) = (img.width() as usize, img.height() as usize);
        let px = img.pixels().map(|p| p.0).collect();
        Ok(Tex::from_rgba8(w, h, px, srgb))
    }

    pub fn width(&self) -> f32 {
        self.mips[0].w as f32
    }
    pub fn height(&self) -> f32 {
        self.mips[0].h as f32
    }

    fn texel(&self, m: &Mip, x: i64, y: i64) -> [f32; 4] {
        let xi = x.rem_euclid(m.w as i64) as usize;
        let yi = y.rem_euclid(m.h as i64) as usize;
        let p = m.px[yi * m.w + xi];
        if self.srgb {
            [SRGB_LUT[p[0] as usize], SRGB_LUT[p[1] as usize], SRGB_LUT[p[2] as usize], p[3] as f32 / 255.0]
        } else {
            p.map(|v| v as f32 / 255.0)
        }
    }

    fn bilinear(&self, level: usize, u: f32, v: f32) -> [f32; 4] {
        let m = &self.mips[level];
        let (x, y) = (u * m.w as f32 - 0.5, v * m.h as f32 - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let a = self.texel(m, x0, y0);
        let b = self.texel(m, x0 + 1, y0);
        let c = self.texel(m, x0, y0 + 1);
        let d = self.texel(m, x0 + 1, y0 + 1);
        std::array::from_fn(|k| (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy)
    }

    /// Trilinear sample at `uv` (repeat wrap). `lod` = log2 of texels per pixel.
    pub fn sample(&self, uv: [f32; 2], lod: f32) -> [f32; 4] {
        let max = (self.mips.len() - 1) as f32;
        let l = lod.clamp(0.0, max);
        let l0 = l.floor() as usize;
        let t = l - l0 as f32;
        let a = self.bilinear(l0, uv[0], uv[1]);
        if t < 0.01 || l0 + 1 >= self.mips.len() {
            return a;
        }
        let b = self.bilinear(l0 + 1, uv[0], uv[1]);
        std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
    }
}

static FILES: LazyLock<RwLock<HashMap<(PathBuf, bool), Arc<Tex>>>> = LazyLock::new(Default::default);

/// A texture file (or `data:` URI), decoded once per process.
pub(crate) fn load_file(src: &str, srgb: bool) -> Result<Arc<Tex>> {
    let path = crate::raster::resolve(src);
    let key = (path.clone(), srgb);
    if let Some(t) = FILES.read().unwrap().get(&key) {
        return Ok(t.clone());
    }
    let bytes = if let Some(rest) = src.strip_prefix("data:") {
        use base64::Engine;
        let b64 = rest.split_once(',').map(|x| x.1).ok_or_else(|| anyhow!("bad data uri"))?;
        base64::engine::general_purpose::STANDARD.decode(b64.trim())?
    } else {
        std::fs::read(&path).with_context(|| format!("read texture {}", path.display()))?
    };
    let t = Arc::new(Tex::decode(&bytes, srgb)?);
    FILES.write().unwrap().insert(key, t.clone());
    Ok(t)
}

pub(crate) fn clear_cache() {
    FILES.write().unwrap().clear();
}

// ---------------------------------------------------------------- material extensions

/// glTF texture set of one primitive.
#[derive(Default)]
pub(crate) struct GltfTex {
    pub base: Option<Arc<Tex>>,
    /// G = roughness, B = metallic (glTF packing).
    pub mr: Option<Arc<Tex>>,
    pub normal: Option<(Arc<Tex>, f32)>,
    pub emissive: Option<Arc<Tex>>,
    pub occlusion: Option<(Arc<Tex>, f32)>,
}

/// An image projected onto a part along the three object axes (no UVs needed).
pub(crate) struct Triplanar {
    pub albedo: Arc<Tex>,
    pub normal: Option<Arc<Tex>>,
    pub rough: Option<Arc<Tex>>,
    /// Object units per texture repeat.
    pub size: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Surface {
    Masonry,
    Rock,
    Slate,
    Wood,
    Metal,
    Ground,
    /// Leaded glass lit from inside: per-window brightness, lead lattice, glassy sheen.
    Window,
}

impl Surface {
    pub fn parse(s: &str) -> Option<Surface> {
        Some(match s.to_ascii_lowercase().as_str() {
            "masonry" | "stone" | "brick" | "bricks" | "stonework" => Surface::Masonry,
            "rock" | "cliff" | "rocks" => Surface::Rock,
            "slate" | "tiles" | "roof" | "shingles" => Surface::Slate,
            "wood" | "planks" => Surface::Wood,
            "metal" | "iron" | "rust" => Surface::Metal,
            "ground" | "dirt" | "earth" | "grass" => Surface::Ground,
            "window" | "windows" | "glass" | "leaded" => Surface::Window,
            _ => return None,
        })
    }
    /// Feature size in object units at `scale` 1 (a block, a tile, a plank).
    fn base_size(self) -> f32 {
        match self {
            Surface::Masonry => 0.42,
            Surface::Rock => 1.6,
            Surface::Slate => 0.22,
            Surface::Wood => 0.18,
            Surface::Metal => 0.8,
            Surface::Ground => 1.0,
            Surface::Window => 0.06,
        }
    }
}

pub(crate) struct Procedural {
    pub kind: Surface,
    /// Multiplies the feature size.
    pub scale: f32,
    /// Bump strength (1 = default relief).
    pub bump: f32,
    /// Weathering: grime, streaks, moss (0..1).
    pub wear: f32,
}

#[derive(Default)]
pub(crate) struct MatExt {
    pub gltf: GltfTex,
    pub tri: Option<Triplanar>,
    pub proc_: Option<Procedural>,
    /// The mesh carries vertex colours (multiplied into the base colour).
    pub vcolor: bool,
}

impl MatExt {
    pub fn needs_uv(&self) -> bool {
        let g = &self.gltf;
        g.base.is_some() || g.mr.is_some() || g.normal.is_some() || g.emissive.is_some() || g.occlusion.is_some()
    }
}

/// Per-sample inputs.
pub(crate) struct Sample {
    pub opos: V3,
    pub onrm: V3,
    pub uv: [f32; 2],
    /// log2(uv units per pixel) for this triangle (UV textures pick lod from it).
    pub uv_lod: f32,
    pub col: [f32; 4],
    /// Object-space tangent (xyz) and bitangent sign (w); zero when absent.
    pub tan: [f32; 4],
    /// Pixel footprint in object units.
    pub foot: f32,
}

/// What the surface detail changes at one sample.
pub(crate) struct Eval {
    pub base: V3,
    pub roughness: f32,
    pub metallic: f32,
    pub emissive: V3,
    pub ao: f32,
    /// Perturbed object-space normal.
    pub onrm: V3,
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn normalize(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    if l > 1e-12 {
        [a[0] / l, a[1] / l, a[2] / l]
    } else {
        [0.0, 0.0, 1.0]
    }
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

impl MatExt {
    pub fn eval(&self, s: &Sample, base: V3, roughness: f32, metallic: f32, emissive: V3) -> Eval {
        let mut e = Eval { base, roughness, metallic, emissive, ao: 1.0, onrm: s.onrm };
        if self.vcolor {
            for k in 0..3 {
                e.base[k] *= s.col[k];
            }
        }
        let g = &self.gltf;
        if self.needs_uv() {
            let lod_for = |t: &Tex| s.uv_lod + 0.5 * (t.width() * t.height()).log2();
            if let Some(t) = &g.base {
                let c = t.sample(s.uv, lod_for(t));
                for k in 0..3 {
                    e.base[k] *= c[k];
                }
            }
            if let Some(t) = &g.mr {
                let c = t.sample(s.uv, lod_for(t));
                e.roughness *= c[1];
                e.metallic *= c[2];
            }
            if let Some(t) = &g.emissive {
                let c = t.sample(s.uv, lod_for(t));
                for k in 0..3 {
                    e.emissive[k] *= c[k];
                }
            }
            if let Some((t, strength)) = &g.occlusion {
                let c = t.sample(s.uv, lod_for(t));
                e.ao *= 1.0 + strength * (c[0] - 1.0);
            }
            if let Some((t, scale)) = &g.normal {
                if dot([s.tan[0], s.tan[1], s.tan[2]], [s.tan[0], s.tan[1], s.tan[2]]) > 1e-8 {
                    let c = t.sample(s.uv, lod_for(t));
                    let (x, y, z) = ((c[0] * 2.0 - 1.0) * scale, (c[1] * 2.0 - 1.0) * scale, c[2] * 2.0 - 1.0);
                    let n = s.onrm;
                    let tg = normalize([s.tan[0], s.tan[1], s.tan[2]]);
                    let bt = cross(n, tg);
                    let sign = if s.tan[3] < 0.0 { -1.0 } else { 1.0 };
                    e.onrm = normalize(std::array::from_fn(|k| tg[k] * x + bt[k] * y * sign + n[k] * z.max(0.05)));
                }
            }
        }
        if let Some(t) = &self.tri {
            triplanar(t, s, &mut e);
        }
        if let Some(p) = &self.proc_ {
            procedural(p, s, &mut e);
        }
        e.roughness = e.roughness.clamp(0.02, 1.0);
        e.metallic = e.metallic.clamp(0.0, 1.0);
        e
    }
}

/// Sharpened triplanar weights: each face uses (almost) one projection.
fn tri_weights(n: V3) -> V3 {
    let w = n.map(|v| v.abs().powi(8));
    let s = (w[0] + w[1] + w[2]).max(1e-6);
    w.map(|v| v / s)
}

fn triplanar(t: &Triplanar, s: &Sample, e: &mut Eval) {
    let w = tri_weights(s.onrm);
    let inv = 1.0 / t.size.max(1e-4);
    let p = s.opos;
    let uvs = [[p[1] * inv, -p[2] * inv], [p[0] * inv, -p[2] * inv], [p[0] * inv, -p[1] * inv]];
    let lod_for = |tex: &Tex| (s.foot * inv * tex.width()).max(1e-6).log2();
    let mut alb = [0.0f32; 3];
    let mut rough = 0.0;
    let mut bump = [0.0f32; 3];
    for axis in 0..3 {
        if w[axis] < 0.01 {
            continue;
        }
        let c = t.albedo.sample(uvs[axis], lod_for(&t.albedo));
        for k in 0..3 {
            alb[k] += c[k] * w[axis];
        }
        if let Some(r) = &t.rough {
            rough += r.sample(uvs[axis], lod_for(r))[1] * w[axis];
        }
        if let Some(nt) = &t.normal {
            let c = nt.sample(uvs[axis], lod_for(nt));
            let (x, y) = (c[0] * 2.0 - 1.0, c[1] * 2.0 - 1.0);
            // Tangent frame of each projection plane (u, v axes in object space).
            let (ua, va): (V3, V3) = match axis {
                0 => ([0.0, 1.0, 0.0], [0.0, 0.0, -1.0]),
                1 => ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0]),
                _ => ([1.0, 0.0, 0.0], [0.0, -1.0, 0.0]),
            };
            for k in 0..3 {
                bump[k] += (ua[k] * x - va[k] * y) * w[axis];
            }
        }
    }
    for k in 0..3 {
        e.base[k] *= alb[k];
    }
    if t.rough.is_some() {
        e.roughness *= rough.max(0.05) * 2.0;
    }
    if t.normal.is_some() {
        e.onrm = perturb(s.onrm, bump, 1.0);
    }
}

/// Tilt `n` by the tangential part of `g` (a height gradient), `k` = strength.
fn perturb(n: V3, g: V3, k: f32) -> V3 {
    let gn = dot(g, n);
    normalize(std::array::from_fn(|i| n[i] - k * (g[i] - gn * n[i])))
}

// ---------------------------------------------------------------- noise

fn hash3(x: i32, y: i32, z: i32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ (z as u32).wrapping_mul(0xcb1a_b31f);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^ (h >> 15)
}
/// A repeatable random number in [0, 1) for an integer cell.
pub(crate) fn rand3(x: i32, y: i32, z: i32) -> f32 {
    (hash3(x, y, z) >> 8) as f32 / 16_777_216.0
}

fn grad(h: u32, x: f32, y: f32, z: f32) -> f32 {
    match h & 15 {
        0 => x + y,
        1 => -x + y,
        2 => x - y,
        3 => -x - y,
        4 => x + z,
        5 => -x + z,
        6 => x - z,
        7 => -x - z,
        8 => y + z,
        9 => -y + z,
        10 => y - z,
        11 => -y - z,
        12 => x + y,
        13 => -x + y,
        14 => -y + z,
        _ => -y - z,
    }
}

/// Improved Perlin gradient noise, about -1..1.
pub(crate) fn perlin(p: V3) -> f32 {
    let f = p.map(f32::floor);
    let (xi, yi, zi) = (f[0] as i32, f[1] as i32, f[2] as i32);
    let (x, y, z) = (p[0] - f[0], p[1] - f[1], p[2] - f[2]);
    let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (u, v, w) = (fade(x), fade(y), fade(z));
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let g = |dx: i32, dy: i32, dz: i32| grad(hash3(xi + dx, yi + dy, zi + dz), x - dx as f32, y - dy as f32, z - dz as f32);
    lerp(
        lerp(lerp(g(0, 0, 0), g(1, 0, 0), u), lerp(g(0, 1, 0), g(1, 1, 0), u), v),
        lerp(lerp(g(0, 0, 1), g(1, 0, 1), u), lerp(g(0, 1, 1), g(1, 1, 1), u), v),
        w,
    )
}

/// Fractal noise with octaves finer than `foot` (object units per pixel) faded out:
/// detail below a pixel would only alias.
pub(crate) fn fbm(p: V3, freq: f32, octaves: u32, foot: f32) -> f32 {
    let (mut sum, mut amp, mut f, mut norm) = (0.0, 0.5, freq, 0.0);
    for i in 0..octaves {
        // A feature of wavelength 1/f needs about 2 pixels to show.
        let keep = (1.0 - (2.0 * foot * f - 0.5)).clamp(0.0, 1.0);
        if keep <= 0.0 {
            break;
        }
        let o = i as f32 * 17.13;
        sum += amp * keep * perlin([p[0] * f + o, p[1] * f - o, p[2] * f + o * 0.5]);
        norm += amp;
        amp *= 0.5;
        f *= 2.03;
    }
    if norm > 0.0 {
        sum / norm * 1.4
    } else {
        0.0
    }
}

/// Gradient of `fbm` by central differences (for bump mapping).
fn fbm_grad(p: V3, freq: f32, octaves: u32, foot: f32, h: f32) -> V3 {
    let d = |o: V3| fbm([p[0] + o[0], p[1] + o[1], p[2] + o[2]], freq, octaves, foot);
    [
        (d([h, 0.0, 0.0]) - d([-h, 0.0, 0.0])) / (2.0 * h),
        (d([0.0, h, 0.0]) - d([0.0, -h, 0.0])) / (2.0 * h),
        (d([0.0, 0.0, h]) - d([0.0, 0.0, -h])) / (2.0 * h),
    ]
}

fn mix3(a: V3, b: V3, t: f32) -> V3 {
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
}
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---------------------------------------------------------------- procedural surfaces

/// Running-bond block pattern on a plane: (block id, distance to the nearest joint in
/// block units, direction to push the normal out of the joint in plane coords).
fn bond(u: f32, v: f32, bw: f32, bh: f32) -> ((i32, i32), f32, [f32; 2]) {
    let row = (v / bh).floor();
    let shift = if (row as i32).rem_euclid(2) == 1 { 0.5 * bw } else { 0.0 };
    // Rows drift sideways a little so joints do not line up into columns.
    let jitter = (rand3(row as i32, 7, 3) - 0.5) * 0.3 * bw;
    let uu = u + shift + jitter;
    let col = (uu / bw).floor();
    let fu = uu / bw - col; // 0..1 across the block
    let fv = v / bh - row;
    let du = fu.min(1.0 - fu) * bw;
    let dv = fv.min(1.0 - fv) * bh;
    let dir = if du < dv { [if fu < 0.5 { 1.0 } else { -1.0 }, 0.0] } else { [0.0, if fv < 0.5 { 1.0 } else { -1.0 }] };
    ((col as i32, row as i32), du.min(dv), dir)
}

fn procedural(p: &Procedural, s: &Sample, e: &mut Eval) {
    let size = p.kind.base_size() * p.scale.max(0.05);
    let o = s.opos;
    let n = s.onrm;
    let foot = s.foot;
    let wear = p.wear;
    match p.kind {
        Surface::Masonry | Surface::Slate => {
            let slate = p.kind == Surface::Slate;
            // Pick the projection plane from the dominant normal axis (Z is up in
            // Sculta; glTF is Y-up, so object "up" is +Y here).
            let up = n[1].abs();
            let (u, v, axes) = if up > 0.75 {
                (o[0], o[2], ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]))
            } else if n[0].abs() > n[2].abs() {
                (o[2], o[1], ([0.0, 0.0, 1.0], [0.0, 1.0, 0.0]))
            } else {
                (o[0], o[1], ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]))
            };
            let (bw, bh) = if slate { (size * 0.75, size * 0.5) } else { (size * 1.6, size * 0.75) };
            let (id, dist, dir) = bond(u, v, bw, bh);
            let joint = if slate { size * 0.03 } else { size * 0.07 };
            // Coverage of the joint in this pixel: when joints get thinner than a pixel,
            // fade them to their average darkening instead of aliasing.
            let aa = foot.max(1e-5);
            let in_joint = 1.0 - smoothstep(joint - aa * 0.5, joint + aa * 0.5, dist);
            let r1 = rand3(id.0, id.1, 11);
            let r2 = rand3(id.0, id.1, 29);
            let tone = 0.72 + 0.5 * r1;
            let warm = (r2 - 0.5) * 0.12;
            let mut c: V3 = [tone * (1.0 + warm), tone, tone * (1.0 - warm)];
            // Stone grain.
            let g = fbm(o, 6.0 / size, 4, foot);
            c = c.map(|v| v * (1.0 + 0.18 * g));
            if slate {
                // Each tile's lower edge laps over the next row: a shadow line and a lip.
                let fv = (v / bh).fract();
                let lip = smoothstep(0.0, 0.18, fv);
                c = c.map(|x| x * (0.55 + 0.45 * lip));
            }
            let mortar: V3 = if slate { [0.25, 0.25, 0.27] } else { [0.4, 0.38, 0.35] };
            let joint_k = in_joint * if slate { 0.8 } else { 1.0 };
            c = mix3(c, mortar, joint_k * if slate { 1.0 } else { 0.8 });
            // Weathering: darker toward the bottom of each block and vertical grime streaks.
            if wear > 0.0 {
                let streak = fbm([o[0] * 2.0, o[1] * 0.25, o[2] * 2.0], 3.0 / size, 3, foot).max(0.0);
                let moss = smoothstep(0.35, 0.75, fbm(o, 0.7 / size, 3, foot) + n[1] * 0.4) * wear;
                c = c.map(|x| x * (1.0 - 0.35 * wear * streak));
                c = mix3(c, [0.16, 0.2, 0.1], moss * 0.6);
            }
            for k in 0..3 {
                e.base[k] *= c[k];
            }
            e.roughness = (e.roughness * (0.9 + 0.2 * r2) + in_joint * 0.15).min(1.0);
            // Relief: blocks bevel into the joint, plus fine grain.
            let bevel = (1.0 - smoothstep(0.0, joint * 2.5, dist)) * (1.0 - in_joint * 0.5);
            let edge: V3 = std::array::from_fn(|k| (axes.0[k] * dir[0] + axes.1[k] * dir[1]) * bevel * 0.9);
            let fine = fbm_grad(o, 6.0 / size, 3, foot, size * 0.05);
            let gsum: V3 = std::array::from_fn(|k| edge[k] + fine[k] * size * 0.06);
            e.onrm = perturb(e.onrm, gsum, p.bump);
            e.ao *= 1.0 - 0.65 * in_joint;
        }
        Surface::Rock => {
            let f = 1.0 / size;
            let h = fbm(o, f, 6, foot);
            // Strata: layered bands, slightly wavy.
            let band = (o[1] * f * 5.0 + 0.8 * fbm(o, f * 0.5, 2, foot)).sin() * 0.5 + 0.5;
            let mut c = mix3([0.5, 0.48, 0.45], [0.36, 0.34, 0.33], band);
            c = c.map(|x| x * (0.8 + 0.35 * h));
            if wear > 0.0 {
                let lichen = smoothstep(0.45, 0.7, fbm(o, f * 3.0, 3, foot)) * wear;
                c = mix3(c, [0.42, 0.44, 0.3], lichen * 0.6);
                let moss = smoothstep(0.2, 0.6, n[1] + 0.4 * fbm(o, f * 1.3, 3, foot)) * wear;
                c = mix3(c, [0.13, 0.17, 0.09], moss * 0.7);
            }
            for k in 0..3 {
                e.base[k] *= c[k];
            }
            e.roughness = (e.roughness * (0.85 + 0.3 * h.abs())).min(1.0);
            let g = fbm_grad(o, f, 6, foot, size * 0.02);
            e.onrm = perturb(e.onrm, g.map(|v| v * size * 0.5), p.bump);
            e.ao *= 0.8 + 0.2 * (h * 0.5 + 0.5);
        }
        Surface::Wood => {
            let f = 1.0 / size;
            let plank = (o[0] * f).floor();
            let r = rand3(plank as i32, 3, 5);
            let ring = ((o[2] * f * 9.0 + 4.0 * fbm(o, f * 0.4, 2, foot)) * 3.1).sin() * 0.5 + 0.5;
            let grain = fbm([o[0] * 0.3, o[1] * 0.3, o[2] * 6.0], f, 4, foot);
            let c = mix3([0.42, 0.27, 0.15], [0.3, 0.18, 0.09], ring * 0.6 + 0.2 * grain + 0.2 * r);
            for k in 0..3 {
                e.base[k] *= c[k] * 1.8;
            }
            let fu = (o[0] * f).fract();
            let gap = 1.0 - smoothstep(0.0, 0.04, fu.min(1.0 - fu));
            e.base = e.base.map(|x| x * (1.0 - 0.6 * gap));
            let g = fbm_grad([o[0] * 0.3, o[1] * 0.3, o[2] * 6.0], f, 3, foot, size * 0.03);
            e.onrm = perturb(e.onrm, g.map(|v| v * size * 0.05), p.bump);
        }
        Surface::Metal => {
            let f = 1.0 / size;
            let rust = smoothstep(0.1, 0.5, fbm(o, f, 5, foot) + 0.5 * wear - 0.2);
            e.base = mix3(e.base, [0.32, 0.14, 0.06], rust);
            e.metallic *= 1.0 - rust;
            e.roughness = e.roughness * (1.0 - rust) + 0.85 * rust;
            let g = fbm_grad(o, f * 4.0, 3, foot, size * 0.02);
            e.onrm = perturb(e.onrm, g.map(|v| v * size * 0.02 * (0.3 + rust)), p.bump);
        }
        Surface::Window => {
            // How brightly this window is lit. A model can tag each window with its own
            // vertex colour (red = brightness), which keeps one window one brightness.
            // Untagged glass falls back to a coarse grid (wider than tall, since windows
            // are), so about one window in four is dark and the rest vary.
            let tagged = s.col[0] < 0.999 || s.col[1] < 0.999 || s.col[2] < 0.999;
            let lit = if tagged {
                s.col[0] * 1.3
            } else {
                let sc = p.scale.max(0.05);
                let r = rand3((o[0] / (0.35 * sc)).floor() as i32, (o[1] / (1.4 * sc)).floor() as i32, (o[2] / (0.35 * sc)).floor() as i32);
                if r < 0.25 { 0.04 } else { 0.45 + 0.75 * ((r - 0.25) / 0.75) }
            };
            // Diamond lead lattice on the glass plane.
            let (u, v) = if n[0].abs() > n[2].abs() { (o[2], o[1]) } else { (o[0], o[1]) };
            let d = size;
            let (a, b) = ((u + v) / d, (u - v) / d);
            let line = |x: f32| {
                let f = x - x.floor();
                f.min(1.0 - f)
            };
            let lw = 0.07;
            let aa = (foot / d).max(1e-4);
            let lead = (1.0 - smoothstep(lw - aa, lw + aa, line(a))).max(1.0 - smoothstep(lw - aa, lw + aa, line(b)));
            // Warm light is uneven behind old glass: a soft blotch per pane.
            let blotch = 0.8 + 0.35 * fbm(o, 1.0 / (d * 3.0), 3, foot);
            // Unlit windows must still read as glass, not holes: a faint ember of light
            // deep inside, a pale lead lattice and a glossy pane that mirrors the sky.
            let lit = lit.max(0.06);
            let k = lit * blotch * (1.0 - 0.92 * lead);
            e.emissive = e.emissive.map(|x| x * k);
            let tint = 0.5 + 0.5 * rand3(o[0].to_bits() as i32 >> 18, 3, 9); // old glass varies
            e.base = mix3([0.08 * tint, 0.1 * tint, 0.12 * tint], [0.34, 0.33, 0.31], lead);
            e.roughness = 0.05 + 0.5 * lead + 0.06 * (blotch - 0.8);
            e.metallic = 0.65 * lead;
        }
        Surface::Ground => {
            let f = 1.0 / size;
            let h = fbm(o, f, 5, foot);
            let grass = smoothstep(0.3, 0.8, n[1] + 0.3 * h) * (1.0 - wear * 0.4);
            let c = mix3([0.3, 0.25, 0.19], [0.18, 0.24, 0.11], grass).map(|x| x * (0.8 + 0.3 * h));
            for k in 0..3 {
                e.base[k] *= c[k] * 1.6;
            }
            let g = fbm_grad(o, f * 2.0, 4, foot, size * 0.02);
            e.onrm = perturb(e.onrm, g.map(|v| v * size * 0.1), p.bump);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mips_average_and_sampling_wraps() {
        let px = vec![[255, 0, 0, 255], [0, 0, 255, 255], [0, 0, 255, 255], [255, 0, 0, 255]];
        let t = Tex::from_rgba8(2, 2, px, false);
        assert_eq!(t.mips.len(), 2);
        let top = t.sample([0.3, 0.7], 5.0);
        assert!((top[0] - 0.5).abs() < 0.01 && (top[2] - 0.5).abs() < 0.01, "{top:?}");
        // Repeat wrap: u and u + 1 sample the same texel.
        let a = t.sample([0.25, 0.25], 0.0);
        let b = t.sample([1.25, -0.75], 0.0);
        assert!((0..4).all(|k| (a[k] - b[k]).abs() < 1e-5));
    }

    #[test]
    fn fbm_fades_subpixel_octaves() {
        // A footprint far larger than the base wavelength leaves no detail.
        assert_eq!(fbm([0.3, 1.7, 2.2], 1.0, 6, 100.0), 0.0);
        let v = fbm([0.3, 1.7, 2.2], 1.0, 6, 0.0001);
        assert!(v.abs() <= 1.5, "{v}");
    }

    #[test]
    fn procedural_surfaces_stay_in_range() {
        for kind in [Surface::Masonry, Surface::Rock, Surface::Slate, Surface::Wood, Surface::Metal, Surface::Ground, Surface::Window] {
            let ext = MatExt { proc_: Some(Procedural { kind, scale: 1.0, bump: 1.0, wear: 0.7 }), ..Default::default() };
            for i in 0..50 {
                let f = i as f32 * 0.137;
                let s = Sample { opos: [f, f * 0.7, -f * 1.3], onrm: normalize([0.3, 0.5, 0.8]), uv: [0.0; 2], uv_lod: 0.0, col: [1.0; 4], tan: [0.0; 4], foot: 0.002 };
                let e = ext.eval(&s, [0.5; 3], 0.6, 0.2, [0.0; 3]);
                assert!(e.base.iter().all(|v| v.is_finite() && *v >= 0.0 && *v < 2.0), "{kind:?} {:?}", e.base);
                assert!((dot(e.onrm, e.onrm) - 1.0).abs() < 1e-3);
                assert!(e.onrm.iter().all(|v| v.is_finite()));
                assert!((0.0..=1.0).contains(&e.ao));
            }
        }
    }

    #[test]
    fn surface_names_parse() {
        assert_eq!(Surface::parse("Stone"), Some(Surface::Masonry));
        assert_eq!(Surface::parse("roof"), Some(Surface::Slate));
        assert_eq!(Surface::parse("velvet"), None);
    }
}

#[cfg(test)]
mod window_probe {
    use super::*;
    #[test]
    fn window_brightness_varies_between_windows() {
        let ext = MatExt { proc_: Some(Procedural { kind: Surface::Window, scale: 1.0, bump: 1.0, wear: 0.5 }), ..Default::default() };
        let mut ks = vec![];
        for i in 0..40 {
            let o = [i as f32 * 0.9 - 18.0, 3.0 + (i % 5) as f32 * 1.1, -2.0];
            let s = Sample { opos: o, onrm: [0.0, 0.0, 1.0], uv: [0.0; 2], uv_lod: 0.0, col: [1.0; 4], tan: [0.0; 4], foot: 0.01 };
            ks.push(ext.eval(&s, [0.5; 3], 0.5, 0.0, [1.0; 3]).emissive[0]);
        }
        let dark = ks.iter().filter(|k| **k < 0.1).count();
        assert!(dark >= 4 && dark <= 20, "dark windows {dark}: {ks:?}");
    }
}
