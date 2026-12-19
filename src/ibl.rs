//! Image-based lighting, the way Blender's EEVEE lights a scene from its World:
//! an equirectangular HDR environment (Blender's mapping, so a Poly Haven HDRI
//! looks the same here as in Blender), spherical-harmonics irradiance for diffuse
//! light and roughness-prefiltered reflection maps for specular (EEVEE's sphere
//! probes). Environments are built once and cached.
//!
//! Directions are in the renderer's view space: x right, y up, z toward the camera.
//! That maps to a Blender world whose camera looks down +Y with Z up.

use anyhow::{anyhow, Context, Result};
use rayon::prelude::*;
use std::collections::HashMap;
use std::f32::consts::PI;
use std::sync::{Arc, LazyLock, RwLock};

pub type V3 = [f32; 3];

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn normalize(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    if l > 1e-12 {
        [a[0] / l, a[1] / l, a[2] / l]
    } else {
        [0.0, 1.0, 0.0]
    }
}
fn lerp3(a: V3, b: V3, t: f32) -> V3 {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// View space → Blender world (camera looking +Y, Z up).
fn view_to_blender(d: V3) -> V3 {
    [d[0], -d[2], d[1]]
}
fn blender_to_view(b: V3) -> V3 {
    [b[0], b[2], -b[1]]
}

/// An equirectangular image, row 0 at the top (zenith), Blender's u convention.
#[derive(Clone)]
pub struct Equirect {
    pub w: usize,
    pub h: usize,
    pub px: Vec<V3>,
}

impl Equirect {
    /// View-space direction through the centre of texel (x, y).
    pub fn texel_dir(&self, x: usize, y: usize) -> V3 {
        let u = (x as f32 + 0.5) / self.w as f32;
        let v = 1.0 - (y as f32 + 0.5) / self.h as f32;
        let phi = (0.5 - u) * 2.0 * PI;
        let theta = (v - 0.5) * PI;
        blender_to_view([phi.cos() * theta.cos(), phi.sin() * theta.cos(), theta.sin()])
    }

    /// Solid angle of a texel in row y.
    fn texel_solid_angle(&self, y: usize) -> f32 {
        let theta = (0.5 - (y as f32 + 0.5) / self.h as f32) * PI;
        theta.cos() * (2.0 * PI / self.w as f32) * (PI / self.h as f32)
    }

    /// Bilinear lookup along a view-space direction.
    pub fn sample(&self, d: V3) -> V3 {
        let b = view_to_blender(d);
        let u = -b[1].atan2(b[0]) / (2.0 * PI) + 0.5;
        let v = b[2].atan2(b[0].hypot(b[1])) / PI + 0.5;
        let fx = u * self.w as f32 - 0.5;
        let fy = (1.0 - v) * self.h as f32 - 0.5;
        let x0 = fx.floor();
        let y0 = fy.floor();
        let (tx, ty) = (fx - x0, fy - y0);
        let w = self.w as i64;
        let wrap = |x: i64| x.rem_euclid(w) as usize;
        let clampy = |y: i64| y.clamp(0, self.h as i64 - 1) as usize;
        let (xa, xb) = (wrap(x0 as i64), wrap(x0 as i64 + 1));
        let (ya, yb) = (clampy(y0 as i64), clampy(y0 as i64 + 1));
        let p = |x: usize, y: usize| self.px[y * self.w + x];
        let top = lerp3(p(xa, ya), p(xb, ya), tx);
        let bot = lerp3(p(xa, yb), p(xb, yb), tx);
        lerp3(top, bot, ty)
    }

    /// Halve both sides with a 2x2 box filter.
    fn half(&self) -> Equirect {
        let (w, h) = ((self.w / 2).max(1), (self.h / 2).max(1));
        let mut px = vec![[0.0; 3]; w * h];
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0.0; 3];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let sx = (x * 2 + dx).min(self.w - 1);
                    let sy = (y * 2 + dy).min(self.h - 1);
                    let c = self.px[sy * self.w + sx];
                    for k in 0..3 {
                        acc[k] += c[k] * 0.25;
                    }
                }
                px[y * w + x] = acc;
            }
        }
        Equirect { w, h, px }
    }

    fn shrink_to(&self, w: usize) -> Equirect {
        let mut e = self.clone();
        while e.w > w {
            e = e.half();
        }
        e
    }
}

/// A prefiltered environment: reflection maps by roughness, plus irradiance.
pub struct Env {
    /// (perceptual roughness, map), increasing roughness. Level 0 is the sharp map.
    levels: Vec<(f32, Equirect)>,
    /// L2 spherical harmonics of the radiance, view space.
    sh: [V3; 9],
}

fn sh_basis(n: V3) -> [f32; 9] {
    let [x, y, z] = n;
    [
        0.282095,
        0.488603 * y,
        0.488603 * z,
        0.488603 * x,
        1.092548 * x * y,
        1.092548 * y * z,
        0.315392 * (3.0 * z * z - 1.0),
        1.092548 * x * z,
        0.546274 * (x * x - y * y),
    ]
}

/// Convolve `src` with a GGX lobe (N = V = R) for one roughness level.
fn prefilter(src: &Equirect, rough: f32, out_w: usize) -> Equirect {
    let (w, h) = (out_w, out_w / 2);
    let a = rough * rough;
    let a2 = a * a;
    // Skip source texels where the lobe has fallen below 0.1% of its peak.
    let r = 0.001f32.sqrt();
    let nh2 = if a2 / r >= 1.0 { 0.0 } else { (1.0 - a2 / r) / (1.0 - a2) };
    let cos_cut = (2.0 * nh2 - 1.0).max(-1.0);
    let dirs: Vec<(V3, V3, f32)> = (0..src.h)
        .flat_map(|y| (0..src.w).map(move |x| (x, y)))
        .map(|(x, y)| (src.texel_dir(x, y), src.px[y * src.w + x], src.texel_solid_angle(y)))
        .collect();
    let out = Equirect { w, h, px: vec![] };
    let px: Vec<V3> = (0..w * h)
        .into_par_iter()
        .map(|i| {
            let n = out.texel_dir(i % w, i / w);
            let mut acc = [0.0f64; 3];
            let mut wsum = 0.0f64;
            for (l, c, sa) in &dirs {
                let nl = dot(n, *l);
                if nl <= cos_cut || nl <= 0.0 {
                    continue;
                }
                // N·H for the half vector of N and L.
                let nh2 = (1.0 + nl) * 0.5;
                let den = nh2 * (a2 - 1.0) + 1.0;
                let d = a2 / (PI * den * den);
                let wgt = (d * nl * sa) as f64;
                for k in 0..3 {
                    acc[k] += c[k] as f64 * wgt;
                }
                wsum += wgt;
            }
            if wsum > 0.0 {
                [(acc[0] / wsum) as f32, (acc[1] / wsum) as f32, (acc[2] / wsum) as f32]
            } else {
                [0.0; 3]
            }
        })
        .collect();
    Equirect { w, h, px }
}

impl Env {
    pub fn from_equirect(base: Equirect) -> Env {
        let sharp = base.shrink_to(1024);
        // Roughness levels and their map widths (rough lobes need few texels).
        let plan: [(f32, usize, usize); 6] = [(0.1, 256, 256), (0.2, 128, 128), (0.35, 64, 128), (0.5, 64, 64), (0.7, 32, 64), (1.0, 32, 64)];
        let mut levels = vec![(0.0, sharp.clone())];
        for (rough, out_w, src_w) in plan {
            let src = sharp.shrink_to(src_w);
            levels.push((rough, prefilter(&src, rough, out_w)));
        }
        let small = sharp.shrink_to(128);
        let mut sh = [[0.0f32; 3]; 9];
        for y in 0..small.h {
            let sa = small.texel_solid_angle(y);
            for x in 0..small.w {
                let c = small.px[y * small.w + x];
                let b = sh_basis(small.texel_dir(x, y));
                for i in 0..9 {
                    for k in 0..3 {
                        sh[i][k] += c[k] * b[i] * sa;
                    }
                }
            }
        }
        Env { levels, sh }
    }

    /// Prefiltered reflection maps as (roughness, map), sharpest first.
    pub fn levels(&self) -> &[(f32, Equirect)] {
        &self.levels
    }

    /// L2 spherical harmonics of the radiance (view space).
    pub fn sh(&self) -> &[V3; 9] {
        &self.sh
    }

    /// Reflected radiance along `d` for a surface of perceptual roughness `rough`.
    pub fn specular(&self, d: V3, rough: f32) -> V3 {
        let rough = rough.clamp(0.0, 1.0);
        let i = self.levels.iter().position(|(r, _)| *r >= rough).unwrap_or(self.levels.len() - 1);
        if i == 0 {
            return self.levels[0].1.sample(d);
        }
        let (r0, m0) = &self.levels[i - 1];
        let (r1, m1) = &self.levels[i];
        let t = ((rough - r0) / (r1 - r0)).clamp(0.0, 1.0);
        lerp3(m0.sample(d), m1.sample(d), t)
    }

    /// Irradiance arriving at a surface with normal `n` (cosine-convolved SH).
    pub fn irradiance(&self, n: V3) -> V3 {
        const A: [f32; 9] = [PI, 2.0 * PI / 3.0, 2.0 * PI / 3.0, 2.0 * PI / 3.0, PI / 4.0, PI / 4.0, PI / 4.0, PI / 4.0, PI / 4.0];
        let b = sh_basis(n);
        let mut e = [0.0; 3];
        for i in 0..9 {
            for k in 0..3 {
                e[k] += A[i] * self.sh[i][k] * b[i];
            }
        }
        e.map(|v| v.max(0.0))
    }
}

/// One rectangular softbox, in angles around a centre direction.
struct Softbox {
    dir: V3,
    half_w: f32,
    half_h: f32,
    radiance: f32,
}

/// The built-in "studio" HDRI: dark floor, soft grey ceiling, a large key
/// softbox front-left, a tall strip light back-right and a thin back-left kicker.
pub fn studio_radiance(d: V3) -> V3 {
    let y = d[1];
    let horizon = smoothstep(-0.08, 0.12, y);
    let sky = lerp3([0.16, 0.16, 0.17], [0.42, 0.43, 0.46], smoothstep(0.0, 0.9, y));
    let mut c = lerp3([0.025, 0.025, 0.027], sky, horizon);
    let boxes = [
        Softbox { dir: normalize([-0.55, 0.55, 0.62]), half_w: 0.42, half_h: 0.3, radiance: 7.0 },
        Softbox { dir: normalize([0.88, 0.22, -0.42]), half_w: 0.09, half_h: 0.55, radiance: 9.0 },
        Softbox { dir: normalize([-0.86, 0.12, -0.5]), half_w: 0.06, half_h: 0.45, radiance: 4.0 },
    ];
    for b in &boxes {
        let fwd = dot(d, b.dir);
        if fwd <= 0.0 {
            continue;
        }
        let right = normalize([b.dir[2], 0.0, -b.dir[0]]);
        let up = [
            b.dir[1] * right[2] - b.dir[2] * right[1],
            b.dir[2] * right[0] - b.dir[0] * right[2],
            b.dir[0] * right[1] - b.dir[1] * right[0],
        ];
        let ax = dot(d, right).atan2(fwd).abs();
        let ay = dot(d, up).atan2(fwd).abs();
        let edge = 0.035;
        let m = (1.0 - smoothstep(b.half_w - edge, b.half_w + edge, ax)) * (1.0 - smoothstep(b.half_h - edge, b.half_h + edge, ay));
        // Slightly brighter centre, like a real diffuser.
        let hot = 1.0 - 0.25 * (ax / b.half_w).min(1.0).powi(2);
        let v = b.radiance * m * hot;
        c = [c[0] + v, c[1] + v, c[2] + v];
    }
    c
}

pub fn studio_equirect(w: usize) -> Equirect {
    let h = w / 2;
    let mut e = Equirect { w, h, px: vec![] };
    e.px = (0..w * h).into_par_iter().map(|i| studio_radiance(e.texel_dir(i % w, i / w))).collect();
    e
}

static CACHE: LazyLock<RwLock<HashMap<String, Arc<Env>>>> = LazyLock::new(Default::default);

/// `"studio"` (built in), `"#rrggbb"` (uniform colour, like a plain World colour)
/// or a path to a Radiance `.hdr` equirectangular image.
pub fn load(spec: &str) -> Result<Arc<Env>> {
    let key = if spec.is_empty() { "studio" } else { spec };
    let path = if key == "studio" || key.starts_with('#') { None } else { Some(crate::raster::resolve(key)) };
    let cache_key = path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| key.to_string());
    if let Some(e) = CACHE.read().unwrap().get(&cache_key) {
        return Ok(e.clone());
    }
    // One builder at a time (prefiltering is expensive): parallel frames that all
    // miss wait for the first build instead of each repeating it.
    static BUILDING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = BUILDING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = CACHE.read().unwrap().get(&cache_key) {
        return Ok(e.clone());
    }
    let base = if key == "studio" {
        studio_equirect(1024)
    } else if key.starts_with('#') {
        let c = crate::raster::parse_color(key);
        let lin = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        Equirect { w: 8, h: 4, px: vec![[lin(c.red()), lin(c.green()), lin(c.blue())]; 32] }
    } else {
        let p = path.unwrap();
        let img = image::open(&p).with_context(|| format!("open environment {}", p.display()))?.to_rgb32f();
        let (w, h) = (img.width() as usize, img.height() as usize);
        if w != h * 2 {
            return Err(anyhow!("environment {} is {w}x{h}; expected a 2:1 equirectangular image", p.display()));
        }
        Equirect { w, h, px: img.pixels().map(|p| p.0).collect() }
    };
    let env = Arc::new(Env::from_equirect(base));
    CACHE.write().unwrap().insert(cache_key, env.clone());
    Ok(env)
}

pub fn clear_cache() {
    CACHE.write().unwrap().clear();
}

/// Write the built-in studio environment as a Radiance `.hdr`, e.g. to light a
/// Blender scene identically.
pub fn write_studio_hdr(path: &std::path::Path) -> Result<()> {
    let e = studio_equirect(2048);
    let flat: Vec<f32> = e.px.iter().flat_map(|p| *p).collect();
    let img = image::Rgb32FImage::from_raw(e.w as u32, e.h as u32, flat).ok_or_else(|| anyhow!("hdr buffer"))?;
    img.save(path).with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equirect_round_trip() {
        let e = Equirect { w: 64, h: 32, px: vec![[0.0; 3]; 64 * 32] };
        for (x, y) in [(0, 0), (10, 5), (31, 16), (63, 31)] {
            let d = e.texel_dir(x, y);
            let b = view_to_blender(d);
            let u = -b[1].atan2(b[0]) / (2.0 * PI) + 0.5;
            let v = b[2].atan2(b[0].hypot(b[1])) / PI + 0.5;
            assert!(((u * 64.0 - 0.5) - x as f32).abs() < 1e-3, "{x} {u}");
            assert!((((1.0 - v) * 32.0 - 0.5) - y as f32).abs() < 1e-3, "{y} {v}");
        }
        // Up in view space is +Z in Blender, i.e. the top row.
        let up = e.texel_dir(0, 0);
        assert!(up[1] > 0.99);
    }

    #[test]
    fn uniform_environment_irradiance_is_pi_times_radiance() {
        let env = Env::from_equirect(Equirect { w: 64, h: 32, px: vec![[0.5; 3]; 64 * 32] });
        for n in [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], normalize([0.3, -0.5, 0.8])] {
            let e = env.irradiance(n);
            assert!((e[0] - 0.5 * PI).abs() < 0.03, "{e:?}");
        }
        let s = env.specular([0.0, 0.0, 1.0], 0.6);
        assert!((s[0] - 0.5).abs() < 0.01, "{s:?}");
    }
}
