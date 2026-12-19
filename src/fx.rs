//! Image effects on offscreen layers and whole frames: blend modes, blur, glow, drop
//! shadow, colour adjustments, mattes, and the finishing pass (grade, LUT, bloom,
//! chromatic aberration, vignette, grain). Pixmaps are premultiplied RGBA8.

use crate::raster::{self, parse_color};
use crate::spec::{ChromaKey, Effect, Glow, Post, Shadow};
use anyhow::{anyhow, Context, Result};
use resvg::tiny_skia::{BlendMode, FilterQuality, Pixmap, PixmapPaint, Transform};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

pub fn blend_mode(s: Option<&str>) -> BlendMode {
    match s.unwrap_or("normal") {
        "multiply" => BlendMode::Multiply,
        "screen" => BlendMode::Screen,
        "overlay" => BlendMode::Overlay,
        "darken" => BlendMode::Darken,
        "lighten" => BlendMode::Lighten,
        "colorDodge" | "color-dodge" => BlendMode::ColorDodge,
        "colorBurn" | "color-burn" => BlendMode::ColorBurn,
        "hardLight" | "hard-light" => BlendMode::HardLight,
        "softLight" | "soft-light" => BlendMode::SoftLight,
        "difference" => BlendMode::Difference,
        "exclusion" => BlendMode::Exclusion,
        "hue" => BlendMode::Hue,
        "saturation" => BlendMode::Saturation,
        "color" => BlendMode::Color,
        "luminosity" => BlendMode::Luminosity,
        "add" | "plus" => BlendMode::Plus,
        _ => BlendMode::SourceOver,
    }
}

/// Gaussian blur; big radii blur a downscaled copy (same look, a fraction of the cost).
pub fn blur(pm: &mut Pixmap, sigma: f32) {
    if sigma < 0.3 {
        return;
    }
    let f = if sigma > 24.0 { 4 } else if sigma > 8.0 { 2 } else { 1 };
    if f == 1 {
        return raster::blur_pixmap(pm, sigma);
    }
    let (w, h) = (pm.width(), pm.height());
    let (sw, sh) = (w.div_ceil(f), h.div_ceil(f));
    let Some(mut small) = Pixmap::new(sw, sh) else { return };
    let pp = PixmapPaint { opacity: 1.0, blend_mode: BlendMode::Source, quality: FilterQuality::Bilinear };
    small.draw_pixmap(0, 0, pm.as_ref(), &pp, Transform::from_scale(1.0 / f as f32, 1.0 / f as f32), None);
    raster::blur_pixmap(&mut small, sigma / f as f32);
    pm.fill(resvg::tiny_skia::Color::TRANSPARENT);
    pm.draw_pixmap(0, 0, small.as_ref(), &pp, Transform::from_scale(w as f32 / sw as f32, h as f32 / sh as f32), None);
}

#[inline]
fn luma(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Run `f` on every pixel's straight (un-premultiplied) colour 0..1.
fn per_pixel(pm: &mut Pixmap, mut f: impl FnMut(usize, &mut [f32; 3])) {
    for (i, px) in pm.data_mut().chunks_exact_mut(4).enumerate() {
        let a = px[3];
        if a == 0 {
            continue;
        }
        let af = a as f32 / 255.0;
        let mut c = [px[0] as f32 / 255.0 / af, px[1] as f32 / 255.0 / af, px[2] as f32 / 255.0 / af];
        f(i, &mut c);
        for k in 0..3 {
            px[k] = (c[k].clamp(0.0, 1.0) * af * 255.0 + 0.5) as u8;
        }
    }
}

fn hue_matrix(deg: f32) -> [[f32; 3]; 3] {
    // W3C feColorMatrix hueRotate.
    let (s, c) = deg.to_radians().sin_cos();
    [
        [0.213 + c * 0.787 - s * 0.213, 0.715 - c * 0.715 - s * 0.715, 0.072 - c * 0.072 + s * 0.928],
        [0.213 - c * 0.213 + s * 0.143, 0.715 + c * 0.285 + s * 0.140, 0.072 - c * 0.072 - s * 0.283],
        [0.213 - c * 0.213 - s * 0.787, 0.715 - c * 0.715 + s * 0.715, 0.072 + c * 0.928 + s * 0.072],
    ]
}

fn color_adjust(pm: &mut Pixmap, e: &Effect) {
    if e.brightness.is_none() && e.contrast.is_none() && e.saturate.is_none() && e.hue.is_none() && e.tint.is_none() && e.invert.is_none() {
        return;
    }
    let hm = e.hue.map(hue_matrix);
    let tint = e.tint.as_deref().map(parse_color).map(|c| {
        let l = luma(c.red(), c.green(), c.blue()).max(0.05);
        [c.red() / l, c.green() / l, c.blue() / l]
    });
    let ta = e.tint_amount.unwrap_or(1.0);
    per_pixel(pm, |_, c| {
        if let Some(b) = e.brightness {
            c.iter_mut().for_each(|v| *v *= b);
        }
        if let Some(k) = e.contrast {
            c.iter_mut().for_each(|v| *v = (*v - 0.5) * k + 0.5);
        }
        if let Some(s) = e.saturate {
            let l = luma(c[0], c[1], c[2]);
            c.iter_mut().for_each(|v| *v = l + (*v - l) * s);
        }
        if let Some(m) = hm {
            let o = *c;
            for r in 0..3 {
                c[r] = m[r][0] * o[0] + m[r][1] * o[1] + m[r][2] * o[2];
            }
        }
        if let Some(t) = tint {
            let l = luma(c[0], c[1], c[2]);
            for k in 0..3 {
                c[k] += (t[k] * l - c[k]) * ta;
            }
        }
        if let Some(i) = e.invert {
            c.iter_mut().for_each(|v| *v += (1.0 - 2.0 * *v) * i);
        }
    });
}

/// Add a glow of the bright parts on top of `pm`. `scale` = device px per scene px.
pub fn glow(pm: &mut Pixmap, g: &Glow, scale: f32) {
    let mut src = pm.clone();
    let tint = g.color.as_deref().map(parse_color);
    let th = g.threshold.clamp(0.0, 0.99);
    for px in src.data_mut().chunks_exact_mut(4) {
        let a = px[3];
        if a == 0 {
            continue;
        }
        let l = luma(px[0] as f32, px[1] as f32, px[2] as f32) / 255.0; // premultiplied luma
        let k = ((l - th) / (1.0 - th)).clamp(0.0, 1.0);
        let k = k * k * (3.0 - 2.0 * k);
        if let Some(c) = tint {
            let v = l * k * 255.0;
            px[0] = (c.red() * v) as u8;
            px[1] = (c.green() * v) as u8;
            px[2] = (c.blue() * v) as u8;
            px[3] = (k * a as f32) as u8;
        } else {
            for v in px.iter_mut() {
                *v = (*v as f32 * k) as u8;
            }
        }
    }
    blur(&mut src, g.radius * scale / 2.0);
    let mut left = g.strength.max(0.0);
    while left > 0.001 {
        let pp = PixmapPaint { opacity: left.min(1.0), blend_mode: BlendMode::Plus, quality: FilterQuality::Nearest };
        pm.draw_pixmap(0, 0, src.as_ref(), &pp, Transform::identity(), None);
        left -= 1.0;
    }
}

fn drop_shadow(pm: &mut Pixmap, s: &Shadow, scale: f32) {
    let (w, h) = (pm.width() as usize, pm.height() as usize);
    let mut a: Vec<f32> = pm.data().chunks_exact(4).map(|p| p[3] as f32 / 255.0).collect();
    raster::blur_alpha(&mut a, w, h, s.blur * scale / 2.0);
    let c = parse_color(&s.color).premultiply();
    let Some(mut sh) = Pixmap::new(w as u32, h as u32) else { return };
    for (px, al) in sh.data_mut().chunks_exact_mut(4).zip(a) {
        let al = al.clamp(0.0, 1.0);
        px[0] = (c.red() * al * 255.0) as u8;
        px[1] = (c.green() * al * 255.0) as u8;
        px[2] = (c.blue() * al * 255.0) as u8;
        px[3] = (c.alpha() * al * 255.0) as u8;
    }
    let pp = PixmapPaint::default();
    sh.draw_pixmap(0, 0, pm.as_ref(), &pp, Transform::from_translate(-s.dx * scale, -s.dy * scale), None);
    // `sh` now holds content shifted by -d over the shadow; shift everything back.
    pm.fill(resvg::tiny_skia::Color::TRANSPARENT);
    pm.draw_pixmap(0, 0, sh.as_ref(), &PixmapPaint { blend_mode: BlendMode::Source, ..PixmapPaint::default() }, Transform::from_translate(s.dx * scale, s.dy * scale), None);
}

pub fn apply_effects(pm: &mut Pixmap, effects: &[Effect], scale: f32) {
    for e in effects {
        if let Some(s) = &e.shadow {
            drop_shadow(pm, s, scale);
        }
        if let Some(b) = e.blur {
            blur(pm, b * scale / 2.0);
        }
        color_adjust(pm, e);
        if let Some(g) = &e.glow {
            glow(pm, g, scale);
        }
    }
}

/// Matte coverage 0..1 per pixel from a drawn mask.
pub fn coverage(mask: &Pixmap, mode: Option<&str>, feather: f32) -> Vec<f32> {
    let mode = mode.unwrap_or("alpha");
    let luma_mode = mode.contains("uma");
    let invert = mode.starts_with("invert");
    let mut cov: Vec<f32> = mask
        .data()
        .chunks_exact(4)
        .map(|p| {
            let v = if luma_mode { luma(p[0] as f32, p[1] as f32, p[2] as f32) / 255.0 } else { p[3] as f32 / 255.0 };
            if invert {
                1.0 - v
            } else {
                v
            }
        })
        .collect();
    if feather > 0.3 {
        raster::blur_alpha(&mut cov, mask.width() as usize, mask.height() as usize, feather / 2.0);
    }
    cov
}

pub fn apply_coverage(pm: &mut Pixmap, cov: &[f32]) {
    for (px, &c) in pm.data_mut().chunks_exact_mut(4).zip(cov) {
        let c = c.clamp(0.0, 1.0);
        if c < 1.0 {
            for v in px.iter_mut() {
                *v = (*v as f32 * c + 0.5) as u8;
            }
        }
    }
}

/// Crop (fractions of the source) and chroma-key a video frame.
pub fn video_prep(src: &Pixmap, crop: Option<[f32; 4]>, key: Option<&ChromaKey>) -> Option<Pixmap> {
    let mut pm = match crop {
        Some([x, y, w, h]) => {
            let (sw, sh) = (src.width() as f32, src.height() as f32);
            let r = resvg::tiny_skia::IntRect::from_xywh((x * sw) as i32, (y * sh) as i32, ((w * sw) as u32).max(1), ((h * sh) as u32).max(1))?;
            src.clone_rect(r)?
        }
        None => src.clone(),
    };
    if let Some(k) = key {
        let c = parse_color(&k.color);
        let kc = [c.red(), c.green(), c.blue()];
        let chroma = |r: f32, g: f32, b: f32| (-0.1687 * r - 0.3313 * g + 0.5 * b, 0.5 * r - 0.4187 * g - 0.0813 * b);
        let (kb, kr) = chroma(kc[0], kc[1], kc[2]);
        let dominant = (0..3).max_by(|a, b| kc[*a].total_cmp(&kc[*b])).unwrap_or(1);
        for px in pm.data_mut().chunks_exact_mut(4) {
            let a = px[3] as f32 / 255.0;
            if a == 0.0 {
                continue;
            }
            let (r, g, b) = (px[0] as f32 / 255.0 / a, px[1] as f32 / 255.0 / a, px[2] as f32 / 255.0 / a);
            let (cb, cr) = chroma(r, g, b);
            let d = ((cb - kb).powi(2) + (cr - kr).powi(2)).sqrt() / 0.7;
            let keep = ((d - k.tolerance) / k.softness.max(1e-3)).clamp(0.0, 1.0);
            let mut c = [r, g, b];
            if k.spill {
                let others = (0..3).filter(|i| *i != dominant).map(|i| c[i]).fold(0.0f32, f32::max);
                c[dominant] = c[dominant].min(others);
            }
            let na = a * keep;
            for i in 0..3 {
                px[i] = (c[i].clamp(0.0, 1.0) * na * 255.0 + 0.5) as u8;
            }
            px[3] = (na * 255.0 + 0.5) as u8;
        }
    }
    Some(pm)
}

/// Frosted glass: blur + recolour what is already drawn under `path` (at `t`), clipped to it.
pub fn backdrop(pm: &mut Pixmap, path: &resvg::tiny_skia::Path, t: Transform, e: &Effect, opacity: f32, outer: Option<&resvg::tiny_skia::Mask>) {
    let Some(b) = path.bounds().transform(t) else { return };
    let scale = (t.sx * t.sx + t.ky * t.ky).sqrt();
    let m = (e.blur.unwrap_or(0.0) * scale * 1.5).ceil() as i32;
    let x0 = (b.left().floor() as i32 - m).max(0);
    let y0 = (b.top().floor() as i32 - m).max(0);
    let x1 = (b.right().ceil() as i32 + m).min(pm.width() as i32);
    let y1 = (b.bottom().ceil() as i32 + m).min(pm.height() as i32);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let Some(r) = resvg::tiny_skia::IntRect::from_xywh(x0, y0, (x1 - x0) as u32, (y1 - y0) as u32) else { return };
    let Some(mut tile) = pm.clone_rect(r) else { return };
    apply_effects(&mut tile, std::slice::from_ref(e), scale);
    let Some(mut mask) = resvg::tiny_skia::Mask::new(pm.width(), pm.height()) else { return };
    mask.fill_path(path, resvg::tiny_skia::FillRule::Winding, true, t);
    if let Some(o) = outer {
        for (a, b) in mask.data_mut().iter_mut().zip(o.data()) {
            *a = ((*a as u16 * *b as u16) / 255) as u8;
        }
    }
    let pp = PixmapPaint { opacity, blend_mode: BlendMode::SourceOver, quality: FilterQuality::Nearest };
    pm.draw_pixmap(x0, y0, tile.as_ref(), &pp, Transform::identity(), Some(&mask));
}

// ---- finishing --------------------------------------------------------------------

pub struct Lut {
    n: usize,
    data: Vec<[f32; 3]>,
}

impl Lut {
    pub fn parse(text: &str) -> Result<Lut> {
        let mut n = 0;
        let mut data = Vec::new();
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            if let Some(v) = l.strip_prefix("LUT_3D_SIZE") {
                n = v.trim().parse().context("LUT_3D_SIZE")?;
                continue;
            }
            let mut it = l.split_whitespace().map(|x| x.parse::<f32>());
            if let (Some(Ok(r)), Some(Ok(g)), Some(Ok(b))) = (it.next(), it.next(), it.next()) {
                data.push([r, g, b]);
            }
        }
        if n < 2 || data.len() != n * n * n {
            return Err(anyhow!("not a 3D .cube LUT (size {n}, {} entries)", data.len()));
        }
        Ok(Lut { n, data })
    }

    pub fn sample(&self, c: [f32; 3]) -> [f32; 3] {
        let n = self.n;
        let m = (n - 1) as f32;
        let p = c.map(|v| v.clamp(0.0, 1.0) * m);
        let i0 = p.map(|v| (v.floor() as usize).min(n - 2));
        let f = [p[0] - i0[0] as f32, p[1] - i0[1] as f32, p[2] - i0[2] as f32];
        let at = |r: usize, g: usize, b: usize| self.data[r + g * n + b * n * n];
        let mut out = [0.0; 3];
        for (dr, wr) in [(0, 1.0 - f[0]), (1, f[0])] {
            for (dg, wg) in [(0, 1.0 - f[1]), (1, f[1])] {
                for (db, wb) in [(0, 1.0 - f[2]), (1, f[2])] {
                    let v = at(i0[0] + dr, i0[1] + dg, i0[2] + db);
                    let w = wr * wg * wb;
                    for k in 0..3 {
                        out[k] += v[k] * w;
                    }
                }
            }
        }
        out
    }
}

fn lut(src: &str) -> Option<Arc<Lut>> {
    static CACHE: OnceLock<RwLock<HashMap<String, Option<Arc<Lut>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(l) = cache.read().unwrap().get(src) {
        return l.clone();
    }
    let l = std::fs::read_to_string(raster::resolve(src)).ok().and_then(|t| match Lut::parse(&t) {
        Ok(l) => Some(Arc::new(l)),
        Err(e) => {
            eprintln!("lut {src}: {e}");
            None
        }
    });
    cache.write().unwrap().insert(src.to_string(), l.clone());
    l
}

fn hash2(x: u32, y: u32, seed: u64) -> f32 {
    let mut z = (x as u64) << 32 ^ y as u64 ^ seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
}

/// The finishing pass on a whole frame. `seed` changes the grain per frame.
pub fn post(pm: &mut Pixmap, p: &Post, seed: u64, scale: f32) {
    let (w, h) = (pm.width() as usize, pm.height() as usize);
    let exp = 2f32.powf(p.exposure);
    let grade = p.exposure != 0.0 || p.contrast.is_some() || p.saturation.is_some() || p.temperature != 0.0 || p.tint != 0.0 || p.lift != 0.0;
    let lut = p.lut.as_deref().and_then(lut);
    let mix = p.lut_mix.unwrap_or(1.0);
    if grade || lut.is_some() {
        let wb = [1.0 + 0.12 * p.temperature, 1.0 - 0.1 * p.tint, 1.0 - 0.12 * p.temperature];
        per_pixel(pm, |_, c| {
            for k in 0..3 {
                c[k] *= exp * wb[k];
                c[k] += p.lift * (1.0 - c[k]);
            }
            if let Some(k) = p.contrast {
                c.iter_mut().for_each(|v| *v = (*v - 0.5) * k + 0.5);
            }
            if let Some(s) = p.saturation {
                let l = luma(c[0], c[1], c[2]);
                c.iter_mut().for_each(|v| *v = l + (*v - l) * s);
            }
            if let Some(l) = &lut {
                let o = l.sample(*c);
                for k in 0..3 {
                    c[k] += (o[k] - c[k]) * mix;
                }
            }
        });
    }
    if let Some(b) = &p.bloom {
        glow(pm, b, scale);
    }
    if p.chroma > 0.0 {
        let src = pm.clone();
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        let r = (cx * cx + cy * cy).sqrt();
        let s = src.data();
        let sample = |x: f32, y: f32, ch: usize| -> u8 {
            let xi = (x.round() as isize).clamp(0, w as isize - 1) as usize;
            let yi = (y.round() as isize).clamp(0, h as isize - 1) as usize;
            s[(yi * w + xi) * 4 + ch]
        };
        let amt = p.chroma * scale;
        for (i, px) in pm.data_mut().chunks_exact_mut(4).enumerate() {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            let (dx, dy) = ((x - cx) / r, (y - cy) / r);
            px[0] = sample(x + dx * amt, y + dy * amt, 0).min(px[3]);
            px[2] = sample(x - dx * amt, y - dy * amt, 2).min(px[3]);
        }
    }
    if p.vignette > 0.0 || p.grain > 0.0 {
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        let r = (cx * cx + cy * cy).sqrt();
        let reach = p.vignette_size.unwrap_or(0.5).clamp(0.01, 1.0);
        let gs = (p.grain_size.unwrap_or(1.5) * scale).max(1.0);
        for (i, px) in pm.data_mut().chunks_exact_mut(4).enumerate() {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            let mut k = 1.0;
            if p.vignette > 0.0 {
                let d = (((x - cx) * (x - cx) + (y - cy) * (y - cy)).sqrt() / r - (1.0 - reach)) / reach;
                let d = d.clamp(0.0, 1.0);
                k -= p.vignette * d * d * (3.0 - 2.0 * d);
            }
            let mut add = 0.0;
            if p.grain > 0.0 {
                let n = hash2((x / gs) as u32, (y / gs) as u32, seed) - 0.5;
                let l = luma(px[0] as f32, px[1] as f32, px[2] as f32) / 255.0;
                add = n * p.grain * 255.0 * (0.35 + 1.3 * l * (1.0 - l)); // strongest in midtones
            }
            let a = px[3] as f32;
            for c in px.iter_mut().take(3) {
                *c = (*c as f32 * k + add).clamp(0.0, a) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use resvg::tiny_skia::Color;

    #[test]
    fn identity_lut_and_grade() {
        let mut cube = String::from("LUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    cube += &format!("{r} {g} {b}\n");
                }
            }
        }
        let l = Lut::parse(&cube).unwrap();
        let o = l.sample([0.25, 0.5, 0.75]);
        assert!((o[0] - 0.25).abs() < 1e-5 && (o[1] - 0.5).abs() < 1e-5 && (o[2] - 0.75).abs() < 1e-5);

        let mut pm = Pixmap::new(4, 4).unwrap();
        pm.fill(Color::from_rgba8(100, 100, 100, 255));
        post(&mut pm, &Post { exposure: 1.0, ..Default::default() }, 0, 1.0);
        assert_eq!(pm.data()[0], 200);
    }

    #[test]
    fn mattes_and_glow() {
        let mut m = Pixmap::new(2, 1).unwrap();
        m.data_mut().copy_from_slice(&[255, 255, 255, 255, 0, 0, 0, 0]);
        assert_eq!(coverage(&m, None, 0.0), vec![1.0, 0.0]);
        assert_eq!(coverage(&m, Some("invert"), 0.0), vec![0.0, 1.0]);
        // Glow brightens around a bright dot.
        let mut pm = Pixmap::new(21, 21).unwrap();
        let i = (10 * 21 + 10) * 4;
        pm.data_mut()[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
        glow(&mut pm, &Glow { radius: 6.0, strength: 1.0, threshold: 0.5, color: None }, 1.0);
        assert!(pm.data()[(10 * 21 + 12) * 4 + 3] > 0);
        assert_eq!(blend_mode(Some("screen")), BlendMode::Screen);
    }
}
