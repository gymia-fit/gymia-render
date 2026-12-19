//! Raster helpers: colours, paints, rounded rects, blurred shadows, cached
//! images (with a mip chain so big downscales do not alias), SVG and emoji.

use crate::spec::{Gradient, Paint as SPaint};
use anyhow::{anyhow, Context, Result};
use resvg::tiny_skia::{
    self as sk, Color, GradientStop, IntSize, LinearGradient, Paint, Path, PathBuilder, Pixmap, Point, RadialGradient, Shader, SpreadMode, Transform,
};
use resvg::usvg;
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

pub fn parse_color(s: &str) -> Color {
    let s = s.trim();
    let hex = |h: &str| u8::from_str_radix(h, 16).unwrap_or(0);
    if let Some(h) = s.strip_prefix('#') {
        let (r, g, b, a) = match h.len() {
            3 => (hex(&h[0..1].repeat(2)), hex(&h[1..2].repeat(2)), hex(&h[2..3].repeat(2)), 255),
            4 => (hex(&h[0..1].repeat(2)), hex(&h[1..2].repeat(2)), hex(&h[2..3].repeat(2)), hex(&h[3..4].repeat(2))),
            6 => (hex(&h[0..2]), hex(&h[2..4]), hex(&h[4..6]), 255),
            8 => (hex(&h[0..2]), hex(&h[2..4]), hex(&h[4..6]), hex(&h[6..8])),
            _ => (0, 0, 0, 255),
        };
        return Color::from_rgba8(r, g, b, a);
    }
    if let Some(inner) = s.strip_prefix("rgba(").or_else(|| s.strip_prefix("rgb(")) {
        let v: Vec<f32> = inner.trim_end_matches(')').split(',').map(|x| x.trim().parse().unwrap_or(0.0)).collect();
        let a = v.get(3).copied().unwrap_or(1.0);
        return Color::from_rgba(v[0] / 255.0, v[1] / 255.0, v[2] / 255.0, a.clamp(0.0, 1.0)).unwrap_or(Color::BLACK);
    }
    match s {
        "white" => Color::WHITE,
        "transparent" => Color::TRANSPARENT,
        _ => Color::BLACK,
    }
}

pub fn with_alpha(mut c: Color, a: f32) -> Color {
    c.apply_opacity(a);
    c
}

pub fn shader(p: &SPaint, opacity: f32) -> Shader<'static> {
    match p {
        SPaint::Color(c) => Shader::SolidColor(with_alpha(parse_color(c), opacity)),
        SPaint::Grad(g) => gradient(g, opacity),
    }
}

fn gradient(g: &Gradient, opacity: f32) -> Shader<'static> {
    let stops: Vec<GradientStop> = g.stops.iter().map(|(p, c)| GradientStop::new(*p, with_alpha(parse_color(c), opacity))).collect();
    let fallback = Shader::SolidColor(g.stops.last().map(|s| with_alpha(parse_color(&s.1), opacity)).unwrap_or(Color::BLACK));
    let sh = if g.kind == "radial" {
        RadialGradient::new(Point::from_xy(g.cx, g.cy), Point::from_xy(g.cx, g.cy), g.r, stops, SpreadMode::Pad, Transform::identity())
    } else {
        LinearGradient::new(Point::from_xy(g.x0, g.y0), Point::from_xy(g.x1, g.y1), stops, SpreadMode::Pad, Transform::identity())
    };
    sh.unwrap_or(fallback)
}

pub fn paint(sh: Shader<'static>) -> Paint<'static> {
    Paint { shader: sh, anti_alias: true, ..Default::default() }
}

/// Rounded rect with per-corner radii [tl, tr, br, bl], CSS-clamped.
pub fn rrect(x: f32, y: f32, w: f32, h: f32, r: [f32; 4]) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut r = r.map(|v| v.max(0.0));
    let f = [w / (r[0] + r[1]), h / (r[1] + r[2]), w / (r[2] + r[3]), h / (r[3] + r[0])]
        .into_iter()
        .filter(|v| v.is_finite())
        .fold(1.0f32, f32::min);
    if f < 1.0 {
        r = r.map(|v| v * f);
    }
    if r.iter().all(|v| *v == 0.0) {
        return Some(PathBuilder::from_rect(sk::Rect::from_xywh(x, y, w, h)?));
    }
    const K: f32 = 0.552_284_8;
    let mut pb = PathBuilder::new();
    let [tl, tr, br, bl] = r;
    pb.move_to(x + tl, y);
    pb.line_to(x + w - tr, y);
    pb.cubic_to(x + w - tr + tr * K, y, x + w, y + tr - tr * K, x + w, y + tr);
    pb.line_to(x + w, y + h - br);
    pb.cubic_to(x + w, y + h - br + br * K, x + w - br + br * K, y + h, x + w - br, y + h);
    pb.line_to(x + bl, y + h);
    pb.cubic_to(x + bl - bl * K, y + h, x, y + h - bl + bl * K, x, y + h - bl);
    pb.line_to(x, y + tl);
    pb.cubic_to(x, y + tl - tl * K, x + tl - tl * K, y, x + tl, y);
    pb.close();
    pb.finish()
}

/// Border ring: outer rrect minus inner rrect (even-odd).
pub fn ring(x: f32, y: f32, w: f32, h: f32, r: [f32; 4], bw: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.push_path(&rrect(x, y, w, h, r)?);
    if let Some(inner) = rrect(x + bw, y + bw, w - 2.0 * bw, h - 2.0 * bw, r.map(|v| (v - bw).max(0.0))) {
        pb.push_path(&inner);
    }
    pb.finish()
}

// ---- blur --------------------------------------------------------------------

fn box_sizes(sigma: f32) -> [usize; 3] {
    // Three box blurs approximating a gaussian (W3C filter-effects recipe).
    let d = (sigma * 3.0 * (2.0 * std::f32::consts::PI).sqrt() / 4.0 + 0.5).floor().max(1.0) as usize;
    [d, d, d]
}

fn box_pass(src: &[f32], dst: &mut [f32], w: usize, h: usize, d: usize, horizontal: bool) {
    // Box of width d centred (CSS: for even d the two passes shift left/right; we keep it symmetric).
    let half_l = d / 2;
    let half_r = d - half_l - 1;
    let (n, len, stride_line, stride) = if horizontal { (h, w, w, 1) } else { (w, h, 1, w) };
    let inv = 1.0 / d as f32;
    for line in 0..n {
        let base = line * stride_line;
        let mut acc = 0.0f32;
        // window [i - half_l, i + half_r]
        for k in 0..=half_r.min(len.saturating_sub(1)) {
            acc += src[base + k * stride];
        }
        for i in 0..len {
            dst[base + i * stride] = acc * inv;
            let add = i + half_r + 1;
            if add < len {
                acc += src[base + add * stride];
            }
            if i >= half_l {
                acc -= src[base + (i - half_l) * stride];
            }
        }
    }
}

pub fn blur_alpha(a: &mut Vec<f32>, w: usize, h: usize, sigma: f32) {
    if sigma <= 0.0 {
        return;
    }
    let mut tmp = vec![0.0f32; a.len()];
    for d in box_sizes(sigma) {
        box_pass(a, &mut tmp, w, h, d, true);
        std::mem::swap(a, &mut tmp);
    }
    for d in box_sizes(sigma) {
        box_pass(a, &mut tmp, w, h, d, false);
        std::mem::swap(a, &mut tmp);
    }
}

/// Gaussian-ish blur of a whole premultiplied pixmap, every channel.
pub fn blur_pixmap(pm: &mut Pixmap, sigma: f32) {
    if sigma < 0.3 {
        return;
    }
    let (w, h) = (pm.width() as usize, pm.height() as usize);
    for c in 0..4 {
        let mut ch: Vec<f32> = pm.data().chunks_exact(4).map(|p| p[c] as f32).collect();
        blur_alpha(&mut ch, w, h, sigma);
        for (px, v) in pm.data_mut().chunks_exact_mut(4).zip(ch) {
            px[c] = v.round().clamp(0.0, 255.0) as u8;
        }
    }
    // Keep premultiplied colour <= alpha after rounding.
    for px in pm.data_mut().chunks_exact_mut(4) {
        let a = px[3];
        px[0] = px[0].min(a);
        px[1] = px[1].min(a);
        px[2] = px[2].min(a);
    }
}

/// Render a silhouette (any colour; alpha is used) into a `w x h` canvas, blur
/// it with `sigma` and tint with `color`.
pub fn blurred(w: u32, h: u32, sigma: f32, color: Color, draw: impl FnOnce(&mut Pixmap)) -> Option<Pixmap> {
    let mut pm = Pixmap::new(w.max(1), h.max(1))?;
    draw(&mut pm);
    let mut a: Vec<f32> = pm.data().chunks_exact(4).map(|p| p[3] as f32 / 255.0).collect();
    blur_alpha(&mut a, w as usize, h as usize, sigma);
    let c = color.premultiply();
    let (r, g, b, ca) = (c.red(), c.green(), c.blue(), c.alpha());
    for (px, al) in pm.data_mut().chunks_exact_mut(4).zip(a) {
        let al = al.clamp(0.0, 1.0);
        px[0] = (r * al * 255.0 + 0.5) as u8;
        px[1] = (g * al * 255.0 + 0.5) as u8;
        px[2] = (b * al * 255.0 + 0.5) as u8;
        px[3] = (ca * al * 255.0 + 0.5) as u8;
    }
    Some(pm)
}

// ---- caches --------------------------------------------------------------------

#[derive(Default)]
pub struct Caches {
    images: RwLock<HashMap<(String, u32), Arc<Pixmap>>>,
    pub shadows: RwLock<HashMap<String, Arc<(Pixmap, f32)>>>,
    svgs: RwLock<HashMap<(u64, u32, u32), Arc<Pixmap>>>,
    trees: RwLock<HashMap<u64, Arc<usvg::Tree>>>,
}

static CACHES: OnceLock<Caches> = OnceLock::new();
/// Base dir for relative asset paths. Replaced when the studio reloads a scene.
static ASSETS: RwLock<Option<PathBuf>> = RwLock::new(None);

pub fn caches() -> &'static Caches {
    CACHES.get_or_init(Caches::default)
}

pub fn set_assets_dir(p: PathBuf) {
    *ASSETS.write().unwrap() = Some(p);
}

/// Drop every decoded image, SVG and shadow (assets may have changed on disk).
pub fn clear_caches() {
    let c = caches();
    c.images.write().unwrap().clear();
    c.shadows.write().unwrap().clear();
    c.svgs.write().unwrap().clear();
    c.trees.write().unwrap().clear();
    crate::model::clear_cache();
    crate::ibl::clear_cache();
}

pub fn resolve(src: &str) -> PathBuf {
    let p = FsPath::new(src);
    if p.is_absolute() {
        return p.to_path_buf();
    }
    ASSETS.read().unwrap().as_ref().map(|a| a.join(p)).unwrap_or_else(|| p.to_path_buf())
}

fn load_image(path: &FsPath) -> Result<Pixmap> {
    let img = image::open(path).with_context(|| format!("open image {}", path.display()))?.to_rgba8();
    to_pixmap(img)
}

fn to_pixmap(img: image::RgbaImage) -> Result<Pixmap> {
    let (w, h) = img.dimensions();
    let mut data = img.into_raw();
    for p in data.chunks_exact_mut(4) {
        let a = p[3] as u16;
        if a < 255 {
            p[0] = ((p[0] as u16 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u16 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u16 * a + 127) / 255) as u8;
        }
    }
    Pixmap::from_vec(data, IntSize::from_wh(w, h).ok_or_else(|| anyhow!("bad size"))?).ok_or_else(|| anyhow!("pixmap"))
}

fn demultiply(pm: &Pixmap) -> image::RgbaImage {
    let mut d = pm.data().to_vec();
    for p in d.chunks_exact_mut(4) {
        let a = p[3] as u16;
        if a > 0 && a < 255 {
            p[0] = ((p[0] as u16 * 255 + a / 2) / a).min(255) as u8;
            p[1] = ((p[1] as u16 * 255 + a / 2) / a).min(255) as u8;
            p[2] = ((p[2] as u16 * 255 + a / 2) / a).min(255) as u8;
        }
    }
    image::RgbaImage::from_raw(pm.width(), pm.height(), d).unwrap()
}

/// Image at mip `level` (each level halves the area: width * 2^-(level/2)).
pub fn image(src: &str, level: u32) -> Result<Arc<Pixmap>> {
    let key = (src.to_string(), level);
    if let Some(p) = caches().images.read().unwrap().get(&key) {
        return Ok(p.clone());
    }
    let pm = if level == 0 && src.starts_with("data:") {
        use base64::Engine;
        let b64 = src.split_once(",").map(|x| x.1).unwrap_or("");
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).context("data uri")?;
        to_pixmap(image::load_from_memory(&bytes).context("decode data uri image")?.to_rgba8())?
    } else if level == 0 {
        load_image(&resolve(src))?
    } else {
        let base = image(src, 0)?;
        let f = 2f32.powf(-(level as f32) / 2.0);
        let w = ((base.width() as f32 * f).round() as u32).max(1);
        let h = ((base.height() as f32 * f).round() as u32).max(1);
        let small = image::imageops::resize(&demultiply(&base), w, h, image::imageops::FilterType::Lanczos3);
        to_pixmap(small)?
    };
    let pm = Arc::new(pm);
    caches().images.write().unwrap().insert(key, pm.clone());
    Ok(pm)
}

/// Mip level whose resolution still covers `device_scale` (device px per source px).
pub fn mip_level(device_scale: f32) -> u32 {
    if device_scale >= 0.8 {
        return 0;
    }
    // level L has scale 2^-(L/2); want 2^-(L/2) >= device_scale (stay >= target).
    ((-2.0 * device_scale.log2()).floor().max(0.0) as u32).min(12)
}

pub fn transform_scale(t: &Transform) -> f32 {
    ((t.sx * t.sx + t.ky * t.ky).sqrt() * (t.kx * t.kx + t.sy * t.sy).sqrt()).sqrt()
}

fn hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn usvg_options() -> &'static usvg::Options<'static> {
    static O: OnceLock<usvg::Options<'static>> = OnceLock::new();
    O.get_or_init(|| {
        let mut o = usvg::Options::default();
        let f = crate::text::fonts();
        if let Some(p) = &f.emoji_path {
            o.fontdb_mut().load_font_file(p).ok();
        }
        o
    })
}

pub fn svg_tree(svg: &str) -> Result<Arc<usvg::Tree>> {
    let k = hash(svg);
    if let Some(t) = caches().trees.read().unwrap().get(&k) {
        return Ok(t.clone());
    }
    let t = Arc::new(usvg::Tree::from_str(svg, usvg_options()).context("parse svg")?);
    caches().trees.write().unwrap().insert(k, t.clone());
    Ok(t)
}

/// Rasterise an SVG to exactly `pw x ph` device pixels (cached).
pub fn svg_pixmap(svg: &str, pw: u32, ph: u32) -> Result<Arc<Pixmap>> {
    let key = (hash(svg), pw, ph);
    if let Some(p) = caches().svgs.read().unwrap().get(&key) {
        return Ok(p.clone());
    }
    let tree = svg_tree(svg)?;
    let mut pm = Pixmap::new(pw.max(1), ph.max(1)).ok_or_else(|| anyhow!("svg pixmap"))?;
    let sz = tree.size();
    resvg::render(&tree, Transform::from_scale(pw as f32 / sz.width(), ph as f32 / sz.height()), &mut pm.as_mut());
    let pm = Arc::new(pm);
    caches().svgs.write().unwrap().insert(key, pm.clone());
    Ok(pm)
}

/// One emoji cluster as an SVG `<text>`, so resvg handles COLR/CBDT/sbix.
pub fn emoji_svg(cluster: &str, size: f32, w: f32, h: f32, baseline: f32, x: f32) -> String {
    let fam = crate::text::fonts().emoji_family.clone().unwrap_or_else(|| "Noto Color Emoji".into());
    let esc = cluster.replace('&', "&amp;").replace('<', "&lt;");
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w:.2}" height="{h:.2}" viewBox="0 0 {w:.2} {h:.2}"><text x="{x:.2}" y="{baseline:.2}" font-family="{fam}" font-size="{size:.2}">{esc}</text></svg>"#
    )
}
