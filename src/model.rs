//! 3D models (`.glb` / glTF 2.0), lit and shaded the way Blender's EEVEE does it,
//! on the CPU, then composited by tiny-skia like any image.
//!
//! Per frame (deferred, like EEVEE):
//! 1. Parts are transformed into view space (model rotation, per-part offsets).
//! 2. Shadow maps: one orthographic depth map per sun. Soft shadows come from the
//!    sun's angular diameter (PCSS), like a Blender sun's `Angle`.
//! 3. G-buffer: z-buffered rasterisation at `aa`x resolution (depth, normal, material).
//! 4. Lighting per sample with a Principled-style BSDF: Lambert diffuse, GGX
//!    specular with Smith height-correlated visibility, Schlick Fresnel (F0 0.04 =
//!    IOR 1.5) and multiscatter energy compensation. World light from an HDRI:
//!    spherical-harmonics irradiance for diffuse and roughness-prefiltered
//!    reflections with the split-sum approximation for specular (EEVEE's light
//!    probes). Screen-space ambient occlusion (EEVEE's horizon scan / AO distance),
//!    with specular occlusion.
//! 5. An optional shadow-catcher floor that keeps only shadow and contact AO.
//! 6. AgX view transform (Blender's default since 4.0), box-filtered to device pixels.
//!
//! Materials come from the glTF PBR factors (textures are ignored). Every glTF node
//! with a mesh is a "part" that a spec can move, rotate, recolour or hide by name.

use crate::ibl::{self, Env};
use crate::material::{GltfTex, MatExt, Procedural, Sample, Surface, Tex, Triplanar};
use crate::spec::{Model, PartFx};
use anyhow::{anyhow, Context, Result};
use rayon::prelude::*;
use resvg::tiny_skia::{IntSize, Pixmap};
use std::collections::HashMap;
use std::f32::consts::PI;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

pub(crate) type V3 = [f32; 3];
type M4 = [[f32; 4]; 4];

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn mul(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn hadamard(a: V3, b: V3) -> V3 {
    [a[0] * b[0], a[1] * b[1], a[2] * b[2]]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn normalize(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    if l > 1e-12 {
        mul(a, 1.0 / l)
    } else {
        [0.0, 0.0, 1.0]
    }
}
fn lerp3(a: V3, b: V3, t: f32) -> V3 {
    add(a, mul(sub(b, a), t))
}

/// Row-major 3x3 rotation.
type R3 = [[f32; 3]; 3];

fn rot_apply(r: &R3, v: V3) -> V3 {
    [dot(r[0], v), dot(r[1], v), dot(r[2], v)]
}
fn rot_mul(a: &R3, b: &R3) -> R3 {
    let mut o = [[0.0; 3]; 3];
    for (i, row) in o.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    o
}
/// Rotation from Euler degrees, applied as X(rx) · Y(ry) · Z(rz) (Z first).
fn euler(rx: f32, ry: f32, rz: f32) -> R3 {
    let (sx, cx) = rx.to_radians().sin_cos();
    let (sy, cy) = ry.to_radians().sin_cos();
    let (sz, cz) = rz.to_radians().sin_cos();
    let x = [[1.0, 0.0, 0.0], [0.0, cx, -sx], [0.0, sx, cx]];
    let y = [[cy, 0.0, sy], [0.0, 1.0, 0.0], [-sy, 0.0, cy]];
    let z = [[cz, -sz, 0.0], [sz, cz, 0.0], [0.0, 0.0, 1.0]];
    rot_mul(&rot_mul(&x, &y), &z)
}

fn m4_mul(a: &M4, b: &M4) -> M4 {
    // Column-major (glTF): out[c][r] = sum_k a[k][r] * b[c][k]
    let mut o = [[0.0; 4]; 4];
    for (c, col) in o.iter_mut().enumerate() {
        for (r, cell) in col.iter_mut().enumerate() {
            *cell = (0..4).map(|k| a[k][r] * b[c][k]).sum();
        }
    }
    o
}
fn m4_point(m: &M4, p: V3) -> V3 {
    [0, 1, 2].map(|r| m[0][r] * p[0] + m[1][r] * p[1] + m[2][r] * p[2] + m[3][r])
}
fn m4_dir(m: &M4, d: V3) -> V3 {
    [0, 1, 2].map(|r| m[0][r] * d[0] + m[1][r] * d[1] + m[2][r] * d[2])
}
const IDENTITY: M4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

#[derive(Clone, Copy)]
pub(crate) struct Material {
    /// Linear RGB.
    pub base: V3,
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: V3,
}

struct Part {
    name: String,
    pos: Vec<V3>,
    nrm: Vec<V3>,
    tris: Vec<[u32; 3]>,
    mat: Material,
    center: V3,
    /// TEXCOORD_0, COLOR_0 and TANGENT when the file has them (else empty).
    uv: Vec<[f32; 2]>,
    col: Vec<[f32; 4]>,
    tan: Vec<[f32; 4]>,
    /// Textures and vertex colours from the file.
    ext: Option<Arc<MatExt>>,
}

pub struct Mesh {
    parts: Vec<Part>,
    center: V3,
    radius: f32,
}

static CACHE: LazyLock<RwLock<HashMap<PathBuf, Arc<Mesh>>>> = LazyLock::new(Default::default);

/// Forget loaded models (the files may have changed on disk).
pub fn clear_cache() {
    CACHE.write().unwrap().clear();
    crate::material::clear_cache();
}

pub fn load(src: &str) -> Result<Arc<Mesh>> {
    let path = crate::raster::resolve(src);
    if let Some(m) = CACHE.read().unwrap().get(&path) {
        return Ok(m.clone());
    }
    // One loader at a time: parallel frames that all miss wait for the first load
    // instead of each parsing the same file.
    static LOADING: Mutex<()> = Mutex::new(());
    let _one = LOADING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = CACHE.read().unwrap().get(&path) {
        return Ok(m.clone());
    }
    let mesh = Arc::new(read_gltf(&path).with_context(|| format!("load model {}", path.display()))?);
    CACHE.write().unwrap().insert(path, mesh.clone());
    Ok(mesh)
}

fn read_gltf(path: &std::path::Path) -> Result<Mesh> {
    let gltf = gltf::Gltf::open(path)?;
    let buffers = gltf::import_buffers(&gltf.document, path.parent(), gltf.blob.clone())?;
    let scene = gltf.document.default_scene().or_else(|| gltf.document.scenes().next()).ok_or_else(|| anyhow!("no scene"))?;
    let mut parts = vec![];
    let mut stack: Vec<(gltf::Node, M4)> = scene.nodes().map(|n| (n, IDENTITY)).collect();
    while let Some((node, parent)) = stack.pop() {
        let m = m4_mul(&parent, &node.transform().matrix());
        if let Some(mesh) = node.mesh() {
            let name = node.name().or(mesh.name()).map(str::to_string).unwrap_or_else(|| format!("part{}", parts.len()));
            for prim in mesh.primitives() {
                if prim.mode() != gltf::mesh::Mode::Triangles {
                    continue;
                }
                let reader = prim.reader(|b| buffers.get(b.index()).map(|d| &d.0[..]));
                let Some(positions) = reader.read_positions() else { continue };
                let pos: Vec<V3> = positions.map(|p| m4_point(&m, p)).collect();
                let idx: Vec<u32> = match reader.read_indices() {
                    Some(i) => i.into_u32().collect(),
                    None => (0..pos.len() as u32).collect(),
                };
                let tris: Vec<[u32; 3]> = idx.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
                let nrm: Option<Vec<V3>> = reader.read_normals().map(|ns| ns.map(|n| normalize(m4_dir(&m, n))).collect());
                let n_v = pos.len();
                let uv: Vec<[f32; 2]> = reader.read_tex_coords(0).map(|t| t.into_f32().collect()).filter(|v: &Vec<_>| v.len() == n_v).unwrap_or_default();
                let col: Vec<[f32; 4]> = reader.read_colors(0).map(|c| c.into_rgba_f32().collect()).filter(|v: &Vec<_>| v.len() == n_v).unwrap_or_default();
                let tan: Vec<[f32; 4]> = reader
                    .read_tangents()
                    .map(|t| t.map(|v| { let d = normalize(m4_dir(&m, [v[0], v[1], v[2]])); [d[0], d[1], d[2], v[3]] }).collect())
                    .filter(|v: &Vec<_>| v.len() == n_v)
                    .unwrap_or_default();
                let material = prim.material();
                let pbr = material.pbr_metallic_roughness();
                let c = pbr.base_color_factor();
                let mat = Material {
                    base: [c[0], c[1], c[2]],
                    metallic: pbr.metallic_factor(),
                    roughness: pbr.roughness_factor(),
                    emissive: material.emissive_factor(),
                };
                let mut gt = GltfTex::default();
                if !uv.is_empty() {
                    let tex = |t: gltf::texture::Texture, srgb: bool| -> Option<Arc<Tex>> {
                        match gltf_image(&t, &buffers, path, srgb) {
                            Ok(x) => Some(x),
                            Err(e) => {
                                eprintln!("warn: model {}: texture: {e:#}", path.display());
                                None
                            }
                        }
                    };
                    gt.base = pbr.base_color_texture().and_then(|i| tex(i.texture(), true));
                    gt.mr = pbr.metallic_roughness_texture().and_then(|i| tex(i.texture(), false));
                    gt.emissive = material.emissive_texture().and_then(|i| tex(i.texture(), true));
                    gt.normal = material.normal_texture().and_then(|i| tex(i.texture(), false).map(|t| (t, i.scale())));
                    gt.occlusion = material.occlusion_texture().and_then(|i| tex(i.texture(), false).map(|t| (t, i.strength())));
                }
                let ext = MatExt { gltf: gt, vcolor: !col.is_empty(), ..Default::default() };
                let tan = if tan.is_empty() && ext.gltf.normal.is_some() { gen_tangents(&pos, &uv, &tris) } else { tan };
                let ext = (ext.needs_uv() || ext.vcolor).then(|| Arc::new(ext));
                let (pos, nrm, tris, uv, col, tan) = match nrm {
                    Some(n) if n.len() == n_v => (pos, n, tris, uv, col, tan),
                    _ => {
                        let (p, n, t, src) = flat_normals(&pos, &tris);
                        let gather = |v: &[[f32; 2]]| if v.is_empty() { vec![] } else { src.iter().map(|&i| v[i as usize]).collect() };
                        let gather4 = |v: &[[f32; 4]]| if v.is_empty() { vec![] } else { src.iter().map(|&i| v[i as usize]).collect() };
                        (p, n, t, gather(&uv), gather4(&col), gather4(&tan))
                    }
                };
                let center = bbox_center(&pos);
                parts.push(Part { name: name.clone(), pos, nrm, tris, mat, center, uv, col, tan, ext });
            }
        }
        for c in node.children() {
            stack.push((c, m));
        }
    }
    if parts.is_empty() {
        return Err(anyhow!("the file has no triangle meshes"));
    }
    let all: Vec<V3> = parts.iter().flat_map(|p| p.pos.iter().copied()).collect();
    let center = bbox_center(&all);
    let radius = all.iter().map(|p| dot(sub(*p, center), sub(*p, center)).sqrt()).fold(0.0, f32::max).max(1e-6);
    Ok(Mesh { parts, center, radius })
}

fn bbox_center(pts: &[V3]) -> V3 {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in pts {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    mul(add(lo, hi), 0.5)
}

/// Split vertices so each triangle gets its face normal. Also returns, per new
/// vertex, the source vertex it came from (to carry UVs and colours along).
fn flat_normals(pos: &[V3], tris: &[[u32; 3]]) -> (Vec<V3>, Vec<V3>, Vec<[u32; 3]>, Vec<u32>) {
    let mut p = Vec::with_capacity(tris.len() * 3);
    let mut n = Vec::with_capacity(tris.len() * 3);
    let mut t = Vec::with_capacity(tris.len());
    let mut src = Vec::with_capacity(tris.len() * 3);
    for tri in tris {
        let [a, b, c] = tri.map(|i| pos[i as usize]);
        let fnrm = normalize(cross(sub(b, a), sub(c, a)));
        let base = p.len() as u32;
        p.extend([a, b, c]);
        n.extend([fnrm; 3]);
        src.extend(*tri);
        t.push([base, base + 1, base + 2]);
    }
    (p, n, t, src)
}

/// Per-vertex tangents from UV gradients (accumulated per triangle), for normal maps
/// in files that do not store TANGENT.
fn gen_tangents(pos: &[V3], uv: &[[f32; 2]], tris: &[[u32; 3]]) -> Vec<[f32; 4]> {
    let mut t = vec![[0.0f32; 3]; pos.len()];
    let mut b = vec![[0.0f32; 3]; pos.len()];
    for tri in tris {
        let [i0, i1, i2] = tri.map(|i| i as usize);
        let (e1, e2) = (sub(pos[i1], pos[i0]), sub(pos[i2], pos[i0]));
        let (d1, d2) = ([uv[i1][0] - uv[i0][0], uv[i1][1] - uv[i0][1]], [uv[i2][0] - uv[i0][0], uv[i2][1] - uv[i0][1]]);
        let det = d1[0] * d2[1] - d2[0] * d1[1];
        if det.abs() < 1e-12 {
            continue;
        }
        let r = 1.0 / det;
        let tt = mul(sub(mul(e1, d2[1]), mul(e2, d1[1])), r);
        let bb = mul(sub(mul(e2, d1[0]), mul(e1, d2[0])), r);
        for i in [i0, i1, i2] {
            t[i] = add(t[i], tt);
            b[i] = add(b[i], bb);
        }
    }
    t.iter().zip(&b).map(|(tt, bb)| {
        let tn = normalize(*tt);
        [tn[0], tn[1], tn[2], if dot(cross(tn, normalize(*bb)), [0.0, 0.0, 1.0]) < 0.0 { -1.0 } else { 1.0 }]
    }).collect()
}

/// Decode a glTF texture's image (embedded buffer view, data URI or file next to the model).
fn gltf_image(t: &gltf::texture::Texture, buffers: &[gltf::buffer::Data], path: &std::path::Path, srgb: bool) -> Result<Arc<Tex>> {
    match t.source().source() {
        gltf::image::Source::View { view, .. } => {
            let buf = buffers.get(view.buffer().index()).ok_or_else(|| anyhow!("missing buffer"))?;
            let bytes = &buf.0[view.offset()..view.offset() + view.length()];
            Ok(Arc::new(Tex::decode(bytes, srgb)?))
        }
        gltf::image::Source::Uri { uri, .. } => {
            if uri.starts_with("data:") {
                crate::material::load_file(uri, srgb)
            } else {
                let p = path.parent().unwrap_or(std::path::Path::new(".")).join(uri);
                crate::material::load_file(&p.to_string_lossy(), srgb)
            }
        }
    }
}


fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}
fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// `#rgb` / `#rrggbb` → linear RGB.
fn hex_linear(s: &str) -> V3 {
    let c = crate::raster::parse_color(s);
    [srgb_to_linear(c.red()), srgb_to_linear(c.green()), srgb_to_linear(c.blue())]
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---------------------------------------------------------------- view transforms

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum View {
    AgX,
    Filmic,
    Standard,
}

fn parse_view(s: &str) -> View {
    match s.to_ascii_lowercase().as_str() {
        "standard" | "none" => View::Standard,
        "filmic" | "aces" => View::Filmic,
        _ => View::AgX,
    }
}

/// Blender's AgX view transform (base look), using Benjamin Wrensch's analytical
/// fit of its contrast curve. Linear Rec.709 in, display-encoded sRGB out.
fn agx(c: V3) -> V3 {
    let r = 0.842_479_06 * c[0] + 0.078_433_6 * c[1] + 0.079_223_745 * c[2];
    let g = 0.042_328_242 * c[0] + 0.878_468_6 * c[1] + 0.079_166_13 * c[2];
    let b = 0.042_375_655 * c[0] + 0.078_433_6 * c[1] + 0.879_142_97 * c[2];
    const MIN_EV: f32 = -12.473_93;
    const MAX_EV: f32 = 4.026_069;
    let curve = |v: f32| {
        let x = ((v.max(1e-10).log2()).clamp(MIN_EV, MAX_EV) - MIN_EV) / (MAX_EV - MIN_EV);
        let x2 = x * x;
        let x4 = x2 * x2;
        15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x - 0.00232
    };
    let (r, g, b) = (curve(r), curve(g), curve(b));
    [
        (1.196_879 * r - 0.098_020_88 * g - 0.099_029_74 * b).clamp(0.0, 1.0),
        (-0.052_896_85 * r + 1.151_903_1 * g - 0.098_961_18 * b).clamp(0.0, 1.0),
        (-0.052_971_635 * r - 0.098_043_45 * g + 1.151_073_7 * b).clamp(0.0, 1.0),
    ]
}

/// ACES filmic fit (Krzysztof Narkowicz), then sRGB encoding.
fn filmic(c: V3) -> V3 {
    c.map(|x| {
        let x = x * 0.6;
        linear_to_srgb((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14))
    })
}

fn display(c: V3, view: View) -> V3 {
    match view {
        View::AgX => agx(c),
        View::Filmic => filmic(c),
        View::Standard => c.map(linear_to_srgb),
    }
}

// ---------------------------------------------------------------- BSDF

/// GGX / Trowbridge-Reitz normal distribution, `a` = roughness².
fn ggx_d(nh: f32, a: f32) -> f32 {
    let a2 = a * a;
    let d = nh * nh * (a2 - 1.0) + 1.0;
    a2 / (PI * d * d)
}

/// Smith height-correlated visibility term (G / (4 NoL NoV)).
fn smith_v(nv: f32, nl: f32, a: f32) -> f32 {
    let a2 = a * a;
    let gv = nl * (nv * nv * (1.0 - a2) + a2).sqrt();
    let gl = nv * (nl * nl * (1.0 - a2) + a2).sqrt();
    0.5 / (gv + gl).max(1e-6)
}

/// Split-sum environment BRDF (Karis' analytical fit): specular albedo = F0·A + B.
fn env_brdf(rough: f32, nv: f32) -> (f32, f32) {
    let c0 = [-1.0, -0.0275, -0.572, 0.022];
    let c1 = [1.0, 0.0425, 1.04, -0.04];
    let r: [f32; 4] = std::array::from_fn(|i| rough * c0[i] + c1[i]);
    let a004 = (r[0] * r[0]).min((-9.28 * nv).exp2()) * r[0] + r[1];
    (a004 * -1.04 + r[2], a004 * 1.04 + r[3])
}

// ---------------------------------------------------------------- sampling helpers

pub(crate) const DISK: [[f32; 2]; 16] = [
    [-0.942_016_2, -0.399_062_16],
    [0.945_586_1, -0.768_907_25],
    [-0.094_184_1, -0.929_388_7],
    [0.344_959_38, 0.293_877_6],
    [-0.915_885_8, 0.457_714_32],
    [-0.815_442_3, -0.879_124_64],
    [-0.382_775_43, 0.276_768_45],
    [0.974_844, 0.756_483_8],
    [0.443_233_25, -0.975_115_5],
    [0.537_429_8, -0.473_734_2],
    [-0.264_969_1, -0.418_930_23],
    [0.791_975_1, 0.190_901_88],
    [-0.241_888_4, 0.997_065_07],
    [-0.814_099_55, 0.914_375_9],
    [0.199_841_26, 0.786_413_7],
    [0.143_831_61, -0.141_007_9],
];

/// Interleaved gradient noise: a per-pixel rotation that averages out under supersampling.
fn ign(x: f32, y: f32) -> f32 {
    (52.982_918 * (0.067_110_56 * x + 0.005_837_15 * y).fract()).fract()
}

fn oct_encode(n: V3) -> [i16; 2] {
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    let (mut x, mut y) = (n[0] / l1, n[1] / l1);
    if n[2] < 0.0 {
        let (ox, oy) = (x, y);
        x = (1.0 - oy.abs()) * if ox >= 0.0 { 1.0 } else { -1.0 };
        y = (1.0 - ox.abs()) * if oy >= 0.0 { 1.0 } else { -1.0 };
    }
    [(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]
}

fn oct_decode(e: [i16; 2]) -> V3 {
    let (mut x, mut y) = (e[0] as f32 / 32767.0, e[1] as f32 / 32767.0);
    let z = 1.0 - x.abs() - y.abs();
    if z < 0.0 {
        let (ox, oy) = (x, y);
        x = (1.0 - oy.abs()) * if ox >= 0.0 { 1.0 } else { -1.0 };
        y = (1.0 - ox.abs()) * if oy >= 0.0 { 1.0 } else { -1.0 };
    }
    normalize([x, y, z])
}

/// Two unit vectors perpendicular to `n` and each other.
pub(crate) fn basis(n: V3) -> (V3, V3) {
    let hint = if n[1].abs() < 0.95 { [0.0, 1.0, 0.0] } else { [1.0, 0.0, 0.0] };
    let t = normalize(cross(hint, n));
    (t, cross(n, t))
}

// ---------------------------------------------------------------- scene

pub(crate) struct Scene {
    pub pos: Vec<V3>,
    pub nrm: Vec<V3>,
    pub tris: Vec<[u32; 3]>,
    pub tri_mat: Vec<u8>,
    pub mats: Vec<Material>,
    /// Surface detail per material (textures, procedural surface); None = plain PBR.
    pub mat_ext: Vec<Option<Arc<MatExt>>>,
    /// Object → view rotation per material (its part's), for detail normals.
    pub mat_rot: Vec<R3>,
    /// Per-vertex object-space data, only when some material has detail.
    pub attrs: Option<Attrs>,
    /// View units per object unit.
    pub obj_scale: f32,
}

#[derive(Default)]
pub(crate) struct Attrs {
    pub opos: Vec<V3>,
    pub onrm: Vec<V3>,
    pub uv: Vec<[f32; 2]>,
    pub col: Vec<[f32; 4]>,
    pub tan: Vec<[f32; 4]>,
}

const EMPTY: u8 = u8::MAX;
/// Suns beyond this many still light the model but cast no shadows.
const MAX_SUNS: usize = 8;
const MAX_PARTS: usize = 250;

/// Orthographic depth map seen from a sun.
struct ShadowMap {
    l: V3,
    u: V3,
    v: V3,
    u0: f32,
    v0: f32,
    texel: f32,
    res: usize,
    /// Distance toward the light (larger = nearer the sun); MIN = nothing.
    depth: Vec<f32>,
    max_d: f32,
    tan_half: f32,
}

/// Where a sun's orthographic shadow map sits: basis, origin, size and depth range.
pub(crate) struct ShadowFrame {
    pub u: V3,
    pub v: V3,
    pub u0: f32,
    pub v0: f32,
    pub extent: f32,
    pub min_d: f32,
    pub max_d: f32,
}

pub(crate) fn shadow_frame(l: V3, scene: &Scene) -> Option<ShadowFrame> {
    let (u, v) = basis(l);
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in &scene.pos {
        let q = [dot(*p, u), dot(*p, v), dot(*p, l)];
        for k in 0..3 {
            lo[k] = lo[k].min(q[k]);
            hi[k] = hi[k].max(q[k]);
        }
    }
    let extent = (hi[0] - lo[0]).max(hi[1] - lo[1]) * 1.04;
    if !extent.is_finite() || extent <= 0.0 {
        return None;
    }
    let (u0, v0) = ((lo[0] + hi[0]) * 0.5 - extent * 0.5, (lo[1] + hi[1]) * 0.5 - extent * 0.5);
    Some(ShadowFrame { u, v, u0, v0, extent, min_d: lo[2], max_d: hi[2] })
}

impl ShadowMap {
    fn build(l: V3, tan_half: f32, scene: &Scene, res: usize) -> Option<ShadowMap> {
        let fr = shadow_frame(l, scene)?;
        let (u, v, u0, v0) = (fr.u, fr.v, fr.u0, fr.v0);
        let hi = [0.0, 0.0, fr.max_d];
        let texel = fr.extent / res as f32;
        let proj: Vec<V3> = scene.pos.iter().map(|p| [dot(*p, u), dot(*p, v), dot(*p, l)]).collect();
        let mut depth = vec![f32::MIN; res * res];
        let rf = res as f32;
        for t in &scene.tris {
            let [a, b, c] = t.map(|i| {
                let p = proj[i as usize];
                [(p[0] - u0) / texel, (p[1] - v0) / texel, p[2]]
            });
            let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            if area.abs() < 1e-12 {
                continue;
            }
            let inv = 1.0 / area;
            let x0 = a[0].min(b[0]).min(c[0]).floor().max(0.0) as usize;
            let x1 = a[0].max(b[0]).max(c[0]).ceil().min(rf - 1.0).max(0.0) as usize;
            let y0 = a[1].min(b[1]).min(c[1]).floor().max(0.0) as usize;
            let y1 = a[1].max(b[1]).max(c[1]).ceil().min(rf - 1.0).max(0.0) as usize;
            for py in y0..=y1 {
                let sy = py as f32 + 0.5;
                for px in x0..=x1 {
                    let sx = px as f32 + 0.5;
                    let w0 = ((c[0] - b[0]) * (sy - b[1]) - (c[1] - b[1]) * (sx - b[0])) * inv;
                    let w1 = ((a[0] - c[0]) * (sy - c[1]) - (a[1] - c[1]) * (sx - c[0])) * inv;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                        continue;
                    }
                    let d = w0 * a[2] + w1 * b[2] + w2 * c[2];
                    let k = py * res + px;
                    if d > depth[k] {
                        depth[k] = d;
                    }
                }
            }
        }
        Some(ShadowMap { l, u, v, u0, v0, texel, res, depth, max_d: hi[2], tan_half })
    }

    /// 1 when `p` sees the sun, else 0 (one tap; for fog, where many steps average out).
    fn lit_hard(&self, p: V3) -> f32 {
        let x = (dot(p, self.u) - self.u0) / self.texel;
        let y = (dot(p, self.v) - self.v0) / self.texel;
        let d = dot(p, self.l);
        if d >= self.max_d || self.at(x, y) <= d + self.texel * 1.5 {
            1.0
        } else {
            0.0
        }
    }

    fn at(&self, x: f32, y: f32) -> f32 {
        if x < 0.0 || y < 0.0 {
            return f32::MIN;
        }
        let (xi, yi) = (x as usize, y as usize);
        if xi >= self.res || yi >= self.res {
            return f32::MIN;
        }
        self.depth[yi * self.res + xi]
    }

    /// Fraction of the sun visible from `p` (normal `n`): PCSS soft shadows.
    fn visibility(&self, p: V3, n: V3, noise: f32) -> f32 {
        let p = add(p, mul(n, self.texel * 1.5));
        let x = (dot(p, self.u) - self.u0) / self.texel;
        let y = (dot(p, self.v) - self.v0) / self.texel;
        let d = dot(p, self.l);
        let bias = self.texel * 1.5;
        if d >= self.max_d {
            return 1.0;
        }
        let (s, c) = (noise * 2.0 * PI).sin_cos();
        let rot = |o: [f32; 2], r: f32| (x + (o[0] * c - o[1] * s) * r, y + (o[0] * s + o[1] * c) * r);
        // Blocker search over the widest penumbra any occluder could cast.
        let search = ((self.max_d - d) * self.tan_half / self.texel).clamp(1.5, 48.0);
        let (mut sum, mut n_b) = (0.0, 0);
        for o in DISK {
            let (sx, sy) = rot(o, search);
            let s = self.at(sx, sy);
            if s > d + bias {
                sum += s;
                n_b += 1;
            }
        }
        if n_b == 0 {
            return 1.0;
        }
        let blocker = sum / n_b as f32;
        let radius = ((blocker - d) * self.tan_half / self.texel).clamp(1.0, 48.0);
        let lit = DISK
            .iter()
            .filter(|o| {
                let (sx, sy) = rot(**o, radius);
                self.at(sx, sy) <= d + bias
            })
            .count();
        lit as f32 / DISK.len() as f32
    }
}

struct Sun {
    l: V3,
    e: V3,
    tan_half: f32,
    shadow: Option<ShadowMap>,
}

#[derive(Clone)]
pub(crate) struct PointLight {
    pub p: V3,
    pub e: V3,
    /// Casts shadows (a cube shadow map).
    pub shadow: bool,
    /// Emits only into the hemisphere around this direction (glowing surfaces).
    pub hemi: Option<V3>,
}

/// Omnidirectional shadow map of a point light: six 90° depth maps holding the
/// distance to the nearest surface, looked up with a small PCF kernel.
struct CubeShadow {
    p: V3,
    res: usize,
    /// Per face: distance from the light, MAX = nothing.
    faces: Vec<Vec<f32>>,
    bias: f32,
}

/// Face index and (u, v) in [-1, 1] for direction `d`.
fn cube_face(d: V3) -> (usize, f32, f32) {
    let a = d.map(f32::abs);
    if a[0] >= a[1] && a[0] >= a[2] {
        if d[0] > 0.0 { (0, -d[2] / a[0], -d[1] / a[0]) } else { (1, d[2] / a[0], -d[1] / a[0]) }
    } else if a[1] >= a[2] {
        if d[1] > 0.0 { (2, d[0] / a[1], d[2] / a[1]) } else { (3, d[0] / a[1], -d[2] / a[1]) }
    } else if d[2] > 0.0 {
        (4, d[0] / a[2], -d[1] / a[2])
    } else {
        (5, -d[0] / a[2], -d[1] / a[2])
    }
}

impl CubeShadow {
    fn build(p: V3, scene: &Scene, res: usize, unit: f32) -> CubeShadow {
        let mut faces = vec![vec![f32::MAX; res * res]; 6];
        let rf = res as f32;
        // Rasterise each triangle into every face it touches by sampling its interior
        // densely enough for the face resolution (simple and robust at cube seams).
        for t in &scene.tris {
            let [a, b, c] = t.map(|i| sub(scene.pos[i as usize], p));
            let (la, lb, lc) = (dot(a, a).sqrt(), dot(b, b).sqrt(), dot(c, c).sqrt());
            let near = la.min(lb).min(lc).max(1e-4);
            let edge = dot(sub(b, a), sub(b, a)).sqrt().max(dot(sub(c, a), sub(c, a)).sqrt()).max(dot(sub(c, b), sub(c, b)).sqrt());
            // Angular size in texels: steps across the triangle.
            let n = ((edge / near) * rf * 0.6).ceil().clamp(1.0, 256.0) as usize;
            for i in 0..=n {
                for j in 0..=(n - i) {
                    let (u, v) = (i as f32 / n as f32, j as f32 / n as f32);
                    let q = add(add(mul(a, 1.0 - u - v), mul(b, u)), mul(c, v));
                    let d = dot(q, q).sqrt();
                    let (f, x, y) = cube_face(q);
                    let px = (((x * 0.5 + 0.5) * rf) as usize).min(res - 1);
                    let py = (((y * 0.5 + 0.5) * rf) as usize).min(res - 1);
                    let cell = &mut faces[f][py * res + px];
                    if d < *cell {
                        *cell = d;
                    }
                }
            }
        }
        CubeShadow { p, res, faces, bias: unit * 0.02 }
    }

    /// Fraction of the light reaching `q` (PCF over 3x3 texels).
    fn visibility(&self, q: V3) -> f32 {
        let d = sub(q, self.p);
        let dist = dot(d, d).sqrt();
        let (f, x, y) = cube_face(d);
        let rf = self.res as f32;
        let (cx, cy) = ((x * 0.5 + 0.5) * rf, (y * 0.5 + 0.5) * rf);
        let mut lit = 0;
        for oy in -1..=1 {
            for ox in -1..=1 {
                let px = ((cx + ox as f32) as i64).clamp(0, self.res as i64 - 1) as usize;
                let py = ((cy + oy as f32) as i64).clamp(0, self.res as i64 - 1) as usize;
                if self.faces[f][py * self.res + px] + self.bias * (1.0 + dist) >= dist {
                    lit += 1;
                }
            }
        }
        lit as f32 / 9.0
    }
}

struct Lighting<'a> {
    env: &'a Env,
    env_strength: f32,
    env_rot: (f32, f32),
    suns: Vec<Sun>,
    points: Vec<PointLight>,
    point_shadows: Vec<Option<CubeShadow>>,
    rim: Option<(V3, f32)>,
    unit: f32,
    /// Very soft shadow from straight above: how much sky a floor point sees.
    sky: Option<ShadowMap>,
}

impl Lighting<'_> {
    /// Rotate a view-space direction into the environment's frame (about +Y).
    fn env_dir(&self, d: V3) -> V3 {
        let (s, c) = self.env_rot;
        [d[0] * c - d[2] * s, d[1], d[0] * s + d[2] * c]
    }

    /// Sun visibility at `p` (first `MAX_SUNS` suns), computed once per output pixel.
    fn sun_vis(&self, p: V3, n: V3, noise: f32) -> [f32; MAX_SUNS] {
        let mut out = [1.0; MAX_SUNS];
        for (o, sun) in out.iter_mut().zip(&self.suns) {
            if let Some(sm) = &sun.shadow {
                *o = sm.visibility(p, n, noise);
            }
        }
        out
    }

    fn shade(&self, p: V3, n: V3, m: &Material, ao: f32, vis: &[f32; MAX_SUNS]) -> V3 {
        let v = normalize(mul(p, -1.0));
        let n = if dot(n, v) < 0.0 { mul(n, -1.0) } else { n };
        let nv = dot(n, v).clamp(1e-4, 1.0);
        let rough = m.roughness.clamp(0.02, 1.0);
        let a = rough * rough;
        let f0 = lerp3([0.04; 3], m.base, m.metallic);
        let (ea, eb) = env_brdf(rough, nv);
        let spec_albedo = add(mul(f0, ea), [eb; 3]);
        // Multiscatter GGX: put back the energy single scattering loses on rough surfaces.
        let energy = f0.map(|f| 1.0 + f * (1.0 / (ea + eb).max(1e-3) - 1.0));
        let kd = mul(sub([1.0; 3], spec_albedo), 1.0 - m.metallic);
        let diffuse_albedo = hadamard(m.base, kd);

        // World: SH irradiance for diffuse, prefiltered reflection for specular.
        let irr = mul(self.env.irradiance(self.env_dir(n)), self.env_strength / PI);
        let r = sub(mul(n, 2.0 * dot(n, v)), v);
        let refl = mul(self.env.specular(self.env_dir(r), rough), self.env_strength);
        let spec_occ = ((nv + ao).powf((-16.0 * a - 1.0).exp2()) - 1.0 + ao).clamp(0.0, 1.0);
        let mut c = add(mul(hadamard(diffuse_albedo, irr), ao), mul(hadamard(hadamard(refl, spec_albedo), energy), spec_occ));

        let mut direct = |l: V3, e: V3, a_light: f32, vis: f32| {
            let nl = dot(n, l);
            if nl <= 0.0 || vis <= 0.0 {
                return;
            }
            let h = normalize(add(l, v));
            let nh = dot(n, h).max(0.0);
            let vh = dot(v, h).max(0.0);
            let fres = add(f0, mul(sub([1.0; 3], f0), (1.0 - vh).powi(5)));
            // Area light: widen the lobe and keep its energy (Karis' representative trick).
            let norm = (a / a_light).powi(2);
            let s = ggx_d(nh, a_light) * norm * smith_v(nv, nl, a);
            let spec = hadamard(mul(fres, s), energy);
            let diff = mul(diffuse_albedo, 1.0 / PI);
            c = add(c, mul(hadamard(add(diff, spec), e), nl * vis));
        };
        for (i, sun) in self.suns.iter().enumerate() {
            let v = if i < MAX_SUNS { vis[i] } else { 1.0 };
            direct(sun.l, sun.e, (a + sun.tan_half * 0.5).min(1.0), v);
        }
        for (i, pt) in self.points.iter().enumerate() {
            let d = sub(pt.p, p);
            let d2 = dot(d, d) / (self.unit * self.unit);
            let l = normalize(d);
            let mut k = 1.0 / d2.max(if pt.hemi.is_some() { 0.04 } else { 0.01 });
            if let Some(h) = pt.hemi {
                // Glow lights are small: past where they add under 1% of their power, skip.
                if d2 > 100.0 * (pt.e[0] + pt.e[1] + pt.e[2]) {
                    continue;
                }
                // Cosine emitter: brightest straight out of the glowing surface.
                k *= (-dot(h, l)).max(0.0);
                if k <= 1e-5 {
                    continue;
                }
            }
            let vis = match self.point_shadows.get(i) {
                Some(Some(cs)) if dot(n, l) > 0.0 => cs.visibility(add(p, mul(n, self.unit * 0.01))),
                _ => 1.0,
            };
            direct(l, mul(pt.e, k), a, vis);
        }
        if let Some((rim, strength)) = self.rim {
            c = add(c, mul(rim, strength * (1.0 - nv).powi(5)));
        }
        add(c, m.emissive)
    }

    /// Light the fog adds along the ray `dir` (unit, from the camera) up to distance
    /// `end`, and how much of what lies behind gets through: (transmittance, radiance).
    fn fog_ray(&self, fog: &Fog, dir: V3, end: f32, noise: f32) -> (f32, V3) {
        let len = end - fog.near;
        if len <= 0.0 {
            return (1.0, [0.0; 3]);
        }
        if fog.scatter <= 0.0 && fog.half <= 0.0 {
            let t = (-fog.sigma * len).exp();
            return (t, mul(fog.color, 1.0 - t));
        }
        const STEPS: usize = 24;
        let ds = len / STEPS as f32;
        let (mut t, mut l) = (1.0f32, [0.0f32; 3]);
        // Henyey-Greenstein phase (1 = isotropic): fog glows toward the light.
        // Capped at 4x isotropic so haze toward the light glows without blowing out.
        let phase = |cos: f32| ((1.0 - fog.g * fog.g) / (1.0 + fog.g * fog.g - 2.0 * fog.g * cos).max(1e-4).powf(1.5)).min(4.0);
        let sun_phase: Vec<f32> = self.suns.iter().map(|s| phase(dot(s.l, dir))).collect();
        for i in 0..STEPS {
            let q = mul(dir, fog.near + (i as f32 + noise) * ds);
            let dens = fog.density(q);
            if dens <= 0.0 {
                continue;
            }
            let mut src = fog.color;
            if fog.scatter > 0.0 {
                for (k, sun) in self.suns.iter().enumerate() {
                    let vis = sun.shadow.as_ref().map(|sm| sm.lit_hard(q)).unwrap_or(1.0);
                    src = add(src, mul(sun.e, vis * sun_phase[k] * fog.scatter * 0.1));
                }
            }
            let step_t = (-dens * ds).exp();
            l = add(l, mul(src, t * (1.0 - step_t)));
            t *= step_t;
        }
        (t, l)
    }

    /// Shadow darkness (0 = fully lit) a shadow catcher shows at `p`.
    fn catcher_shadow(&self, p: V3, n: V3, noise: f32) -> f32 {
        let (mut occ, mut total) = (0.0, 0.0);
        // World light the model blocks (what makes Cycles' catcher shadow broad and soft).
        if let Some(sky) = &self.sky {
            let e = self.env.irradiance(self.env_dir(n));
            let w = (e[0] + e[1] + e[2]) * self.env_strength / PI;
            occ += w * (1.0 - sky.visibility(p, n, noise));
            total += w;
        }
        for sun in &self.suns {
            let Some(sm) = &sun.shadow else { continue };
            let w = (sun.e[0] + sun.e[1] + sun.e[2]) * dot(n, sun.l).max(0.0);
            occ += w * (1.0 - sm.visibility(p, n, noise));
            total += w;
        }
        if total > 0.0 {
            occ / total
        } else {
            0.0
        }
    }
}

/// The SSAO sample kernel (shared with the GPU backend).
pub(crate) fn ssao_kernel() -> [V3; 12] {
    Ssao::new_kernel()
}

/// Screen-space ambient occlusion over the G-buffer depth.
struct Ssao<'a> {
    iz: &'a [f32],
    w: usize,
    h: usize,
    f: f32,
    aspect: f32,
    radius: f32,
    strength: f32,
    kernel: [V3; 12],
}

impl Ssao<'_> {
    fn new_kernel() -> [V3; 12] {
        std::array::from_fn(|i| {
            let t = (i as f32 + 0.5) / 12.0;
            let phi = i as f32 * 2.399_963;
            let cos_t = (1.0 - t).sqrt();
            let sin_t = t.sqrt();
            let scale = 0.15 + 0.85 * ((i + 1) as f32 / 12.0).powi(2);
            [phi.cos() * sin_t * scale, phi.sin() * sin_t * scale, cos_t * scale]
        })
    }

    fn visibility(&self, p: V3, n: V3, noise: f32) -> f32 {
        if self.strength <= 0.0 || self.radius <= 0.0 {
            return 1.0;
        }
        let (t0, b0) = basis(n);
        let (s, c) = (noise * 2.0 * PI).sin_cos();
        let t = add(mul(t0, c), mul(b0, s));
        let b = cross(n, t);
        let (wf, hf) = (self.w as f32, self.h as f32);
        let pz = -p[2];
        let mut occ = 0.0;
        for k in &self.kernel {
            let sp = add(p, mul(add(add(mul(t, k[0]), mul(b, k[1])), mul(n, k[2])), self.radius));
            let sz = -sp[2];
            if sz <= 1e-4 {
                continue;
            }
            let x = (self.f * sp[0] / sz / self.aspect * 0.5 + 0.5) * wf;
            let y = (0.5 - self.f * sp[1] / sz * 0.5) * hf;
            if x < 0.0 || y < 0.0 || x >= wf || y >= hf {
                continue;
            }
            let iz = self.iz[y as usize * self.w + x as usize];
            if iz <= 0.0 {
                continue;
            }
            let scene_z = 1.0 / iz;
            if scene_z < sz - self.radius * 0.03 {
                occ += smoothstep(0.0, 1.0, self.radius / (pz - scene_z).abs().max(1e-6));
            }
        }
        let vis = 1.0 - occ / self.kernel.len() as f32;
        vis.max(0.0).powf(self.strength)
    }
}

/// Render `m` into a `dev_w` × `dev_h` premultiplied RGBA pixmap.
/// One sun, shared by both backends.
pub(crate) struct SunSpec {
    pub l: V3,
    pub e: V3,
    pub tan_half: f32,
    pub shadow: bool,
}

/// Everything a backend needs for one frame: geometry in view space, lights, camera.
pub(crate) struct Prepared {
    pub scene: Scene,
    pub env: Arc<Env>,
    pub ss: usize,
    pub dev_w: usize,
    pub dev_h: usize,
    pub f: f32,
    pub aspect: f32,
    pub dist: f32,
    pub unit: f32,
    pub center: V3,
    pub suns: Vec<SunSpec>,
    pub points: Vec<PointLight>,
    pub env_strength: f32,
    pub env_rot: (f32, f32),
    pub rim: Option<(V3, f32)>,
    pub ao_radius: f32,
    pub ao_strength: f32,
    /// View-space y, opacity, fade size (radii).
    pub floor: Option<(f32, f32, f32)>,
    pub view: View,
    pub exposure: f32,
    /// Sky occlusion for the shadow catcher.
    pub sky: bool,
    /// The part of the output that is on the canvas, `[x0, y0, x1, y1)`; None = all.
    pub visible: Option<[u32; 4]>,
    pub fog: Option<Fog>,
}

/// Fog in view space, ready to march.
#[derive(Clone)]
pub(crate) struct Fog {
    /// Linear colour of light the fog scatters from the world (ambient).
    pub color: V3,
    /// Extinction per view unit.
    pub sigma: f32,
    /// Fog starts at this distance from the camera.
    pub near: f32,
    /// Background rays end here (behind the model).
    pub far: f32,
    /// World up in view space, the height reference (view space) and half-height distance.
    pub up: V3,
    pub base: V3,
    pub half: f32,
    pub scatter: f32,
    pub g: f32,
}

impl Fog {
    fn density(&self, q: V3) -> f32 {
        if self.half <= 0.0 {
            return self.sigma;
        }
        let h = dot(sub(q, self.base), self.up).max(0.0);
        self.sigma * (-h / self.half * std::f32::consts::LN_2).exp()
    }
}

impl Prepared {
    /// Uses something only the CPU backend draws.
    pub fn needs_cpu(&self) -> bool {
        self.scene.attrs.is_some() || self.fog.is_some() || self.points.iter().any(|p| p.shadow || p.hemi.is_some())
    }

    /// The part of the output that can hold anything: the screen box of every vertex
    /// (and of the floor disc, when there is one), as `[x0, y0, x1, y1)` output pixels.
    /// Everything outside it renders transparent, so backends only need to shade
    /// inside. `None` = the whole output (a vertex behind the camera, or the box
    /// covers nearly all of it anyway).
    pub fn crop(&self) -> Option<[u32; 4]> {
        // Fog fills the whole box, not just the model's silhouette.
        let b = if self.fog.is_some() { None } else { self.model_box() };
        match (b, self.visible) {
            (b, None) => b,
            (None, Some(v)) => Some(v),
            (Some(b), Some(v)) => {
                let o = [b[0].max(v[0]), b[1].max(v[1]), b[2].min(v[2]), b[3].min(v[3])];
                Some(if o[2] <= o[0] || o[3] <= o[1] { [0, 0, 0, 0] } else { o })
            }
        }
    }

    fn model_box(&self) -> Option<[u32; 4]> {
        let (wf, hf) = (self.dev_w as f32, self.dev_h as f32);
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        let mut add = |p: V3| -> bool {
            let sz = -p[2];
            if sz <= 1e-3 {
                return false;
            }
            let x = (self.f * p[0] / sz / self.aspect * 0.5 + 0.5) * wf;
            let y = (0.5 - self.f * p[1] / sz * 0.5) * hf;
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            true
        };
        for p in &self.scene.pos {
            if !add(*p) {
                return None;
            }
        }
        if let Some((fy, _, size)) = self.floor {
            // The catcher fades out at `size` radii from the centre; bound that disc.
            let r = size * self.unit / (std::f32::consts::PI / 32.0).cos();
            for k in 0..32 {
                let a = k as f32 * std::f32::consts::PI / 16.0;
                if !add([self.center[0] + r * a.cos(), fy, self.center[2] + r * a.sin()]) {
                    return None;
                }
            }
        }
        if x1 < x0 {
            return Some([0, 0, 0, 0]);
        }
        let c = |v: f32, max: usize| v.clamp(0.0, max as f32) as u32;
        let b = [c(x0.floor() - 2.0, self.dev_w), c(y0.floor() - 2.0, self.dev_h), c(x1.ceil() + 2.0, self.dev_w), c(y1.ceil() + 2.0, self.dev_h)];
        let area = (b[2] - b[0]) as f32 * (b[3] - b[1]) as f32;
        (area < 0.9 * wf * hf).then_some(b)
    }
}

/// Render `m` into a `dev_w` × `dev_h` premultiplied RGBA pixmap, on the GPU when
/// one is available (see `crate::gpu`), else on the CPU. Both give the same image.
pub fn render(m: &Model, dev_w: u32, dev_h: u32, visible: Option<[u32; 4]>) -> Result<Pixmap> {
    let t0 = std::time::Instant::now();
    let mut p = prepare(m, dev_w, dev_h)?;
    p.visible = visible;
    crate::render::prof("3d:prepare", t0);
    // The GPU backend draws plain PBR materials; surface detail and the newer lighting
    // features are CPU-only for now, so those frames render there.
    if p.needs_cpu() {
        return render_cpu(&p);
    }
    if let Some(gpu) = crate::gpu::get() {
        let t1 = std::time::Instant::now();
        let mut g = gpu.lock().unwrap_or_else(|e| e.into_inner());
        crate::render::prof("3d:lock-wait", t1);
        let t2 = std::time::Instant::now();
        let r = g.render_model(&p);
        drop(g);
        crate::render::prof("3d:gpu-locked", t2);
        // Wait for the pixels without the lock, so other frames can queue work.
        let r = r.and_then(crate::gpu::Pending::wait);
        match r {
            Ok(pm) => return Ok(pm),
            Err(e) => crate::gpu::disable(&e),
        }
    }
    render_cpu(&p)
}

/// Glowing parts (`glow` > 0) become clusters of small hemispherical point lights, one
/// per patch of their surface, so lit windows throw light on the stone around them.
fn glow_lights(scene: &Scene, glows: &[(usize, f32)], unit: f32) -> Vec<PointLight> {
    let mut out: Vec<(f32, PointLight)> = vec![];
    let cell = unit * 0.12;
    for &(mi, k) in glows {
        let em = scene.mats[mi].emissive;
        if em.iter().all(|v| *v <= 0.0) {
            continue;
        }
        // Accumulate area-weighted centroid and normal per grid cell. Cells are keyed in
        // object space (stable while the camera moves) and kept in a sorted map so the
        // same lights come out every frame.
        let mut cells: std::collections::BTreeMap<(i32, i32, i32), (V3, V3, f32)> = Default::default();
        let ocell = cell / scene.obj_scale;
        for (ti, t) in scene.tris.iter().enumerate() {
            if scene.tri_mat[ti] as usize != mi {
                continue;
            }
            let [a, b, c] = t.map(|i| scene.pos[i as usize]);
            let cr = cross(sub(b, a), sub(c, a));
            let area = dot(cr, cr).sqrt() * 0.5;
            if area <= 0.0 {
                continue;
            }
            let ctr = mul(add(add(a, b), c), 1.0 / 3.0);
            // Object-space key, and the window's own brightness when the mesh tags it
            // (vertex colour red, as `surface: "window"` reads it): dark windows emit less.
            let (key_p, bright) = match &scene.attrs {
                Some(at) => {
                    let [i, j, k] = t.map(|i| i as usize);
                    let o = mul(add(add(at.opos[i], at.opos[j]), at.opos[k]), 1.0 / 3.0);
                    let tagged = at.col[i][0] < 0.999 || at.col[i][1] < 0.999;
                    (mul(o, 1.0 / ocell), if tagged { (at.col[i][0] * 1.3).max(0.06) } else { 1.0 })
                }
                None => (mul(ctr, 1.0 / cell), 1.0),
            };
            let key = (key_p[0].floor() as i32, key_p[1].floor() as i32, key_p[2].floor() as i32);
            let w = area * bright;
            let e = cells.entry(key).or_insert(([0.0; 3], [0.0; 3], 0.0));
            e.0 = add(e.0, mul(ctr, w));
            e.1 = add(e.1, mul(normalize(cr), w));
            e.2 += w;
        }
        for (sum_p, sum_n, area) in cells.into_values() {
            let n = normalize(sum_n);
            let p = add(mul(sum_p, 1.0 / area), mul(n, unit * 0.03));
            // Lambertian emitter: radiant intensity ~ radiance x area / pi, in units of
            // the model radius (the point-light falloff is per radius squared).
            let power = k * area / (unit * unit) * 12.0;
            let e = mul(em, power);
            out.push((power * (em[0] + em[1] + em[2]), PointLight { p, e, shadow: false, hemi: Some(n) }));
        }
    }
    // Stable sort: ties keep the cells' sorted order, so the kept set does not flicker.
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.into_iter().take(MAX_GLOW_LIGHTS).map(|x| x.1).collect()
}

/// A part's surface detail: the file's textures plus the spec's `surface` / `texture`.
fn part_ext(part: &Part, pfx: Option<&PartFx>) -> Option<Arc<MatExt>> {
    let Some(p) = pfx.filter(|p| p.surface.is_some() || p.texture.is_some()) else { return part.ext.clone() };
    let mut ext = MatExt { vcolor: part.ext.as_ref().is_some_and(|e| e.vcolor), ..Default::default() };
    if let Some(e) = &part.ext {
        ext.gltf = GltfTex { base: e.gltf.base.clone(), mr: e.gltf.mr.clone(), normal: e.gltf.normal.clone(), emissive: e.gltf.emissive.clone(), occlusion: e.gltf.occlusion.clone() };
    }
    if let Some(name) = &p.surface {
        match Surface::parse(name) {
            Some(kind) => ext.proc_ = Some(Procedural { kind, scale: p.surface_scale.unwrap_or(1.0), bump: p.bump.unwrap_or(1.0), wear: p.wear.unwrap_or(0.5) }),
            None => warn_once(&format!("unknown surface \"{name}\" (masonry, rock, slate, wood, metal, ground, window)")),
        }
    }
    if let Some(src) = &p.texture {
        let load = |s: &str, srgb: bool| match crate::material::load_file(s, srgb) {
            Ok(t) => Some(t),
            Err(e) => {
                warn_once(&format!("texture {s}: {e:#}"));
                None
            }
        };
        if let Some(albedo) = load(src, true) {
            ext.tri = Some(Triplanar {
                albedo,
                normal: p.normal_map.as_deref().and_then(|s| load(s, false)),
                rough: p.rough_map.as_deref().and_then(|s| load(s, false)),
                size: p.tex_size.unwrap_or(1.0),
            });
        }
    }
    Some(Arc::new(ext))
}

fn warn_once(msg: &str) {
    static SEEN: LazyLock<Mutex<std::collections::HashSet<String>>> = LazyLock::new(Default::default);
    if SEEN.lock().unwrap().insert(msg.to_string()) {
        eprintln!("warn: {msg}");
    }
}

fn prepare(m: &Model, dev_w: u32, dev_h: u32) -> Result<Prepared> {
    let mesh = load(&m.src)?;
    let env = ibl::load(m.env.as_deref().unwrap_or("studio"))?;
    let ss = m.aa.clamp(1, 4) as usize;
    let (dev_w, dev_h) = (dev_w.max(1) as usize, dev_h.max(1) as usize);
    let aspect = dev_w as f32 / dev_h as f32;
    let half_fov = (m.fov.clamp(5.0, 120.0) * 0.5).to_radians();
    let f = 1.0 / half_fov.tan();
    // Fit the bounding sphere in the narrower side of the viewport.
    let fit = (half_fov.tan() * aspect.min(1.0)).atan();
    let dist = mesh.radius / fit.sin();
    let scale = m.zoom.max(0.01);
    let unit = mesh.radius * scale;
    let global = euler(m.rot_x, m.rot_y, m.rot_z);
    let center = [m.pan[0] * mesh.radius, m.pan[1] * mesh.radius, -dist];

    // Parts into view space.
    let mut scene = Scene { pos: vec![], nrm: vec![], tris: vec![], tri_mat: vec![], mats: vec![], mat_ext: vec![], mat_rot: vec![], attrs: None, obj_scale: scale };
    let exts: Vec<Option<Arc<MatExt>>> = mesh.parts.iter().map(|part| part_ext(part, m.parts.get(&part.name))).collect();
    let detail = exts.iter().any(Option::is_some);
    let mut attrs = Attrs::default();
    let mut glows: Vec<(usize, f32)> = vec![];
    for (pi, part) in mesh.parts.iter().enumerate() {
        let pfx: Option<&PartFx> = m.parts.get(&part.name);
        if pfx.is_some_and(|p| p.hidden) || scene.mats.len() >= MAX_PARTS {
            continue;
        }
        let local = pfx.map(|p| euler(p.rot[0], p.rot[1], p.rot[2])).unwrap_or(euler(0.0, 0.0, 0.0));
        let offset = pfx.map(|p| p.offset).unwrap_or([0.0; 3]);
        let mut mat = part.mat;
        if let Some(p) = pfx {
            if let Some(c) = &p.color {
                mat.base = hex_linear(c);
            }
            if let Some(e) = &p.emissive {
                mat.emissive = hex_linear(e);
            }
            if let Some(r) = p.roughness {
                mat.roughness = r;
            }
            if let Some(mt) = p.metallic {
                mat.metallic = mt;
            }
        }
        let rot = rot_mul(&global, &local);
        let base = scene.pos.len() as u32;
        let mi = scene.mats.len() as u8;
        if let Some(g) = pfx.and_then(|p| p.glow).filter(|g| *g > 0.0) {
            glows.push((mi as usize, g));
        }
        scene.mats.push(mat);
        scene.mat_ext.push(exts[pi].clone());
        scene.mat_rot.push(rot);
        if detail {
            let n = part.pos.len();
            attrs.opos.extend(&part.pos);
            attrs.onrm.extend(&part.nrm);
            attrs.uv.extend(if part.uv.len() == n { part.uv.clone() } else { vec![[0.0; 2]; n] });
            attrs.col.extend(if part.col.len() == n { part.col.clone() } else { vec![[1.0; 4]; n] });
            attrs.tan.extend(if part.tan.len() == n { part.tan.clone() } else { vec![[0.0; 4]; n] });
        }
        for p in &part.pos {
            let pl = add(add(rot_apply(&local, sub(*p, part.center)), part.center), offset);
            scene.pos.push(add(mul(rot_apply(&global, sub(pl, mesh.center)), scale), center));
        }
        scene.nrm.extend(part.nrm.iter().map(|n| rot_apply(&rot, *n)));
        for t in &part.tris {
            scene.tris.push(t.map(|i| i + base));
            scene.tri_mat.push(mi);
        }
    }

    if detail {
        scene.attrs = Some(attrs);
    }
    let glow_lights = glow_lights(&scene, &glows, unit);

    // Lights.
    let default_sun = crate::spec::Light {
        kind: "sun".into(),
        dir: Some(m.light.unwrap_or([-0.45, 0.75, 0.5])),
        pos: None,
        color: None,
        strength: m.key,
        angle: 8.0,
        shadow: true,
    };
    let lights = m.lights.clone().unwrap_or_else(|| vec![default_sun]);
    let mut suns = vec![];
    let mut points = vec![];
    for l in &lights {
        let e = mul(l.color.as_deref().map(hex_linear).unwrap_or([1.0; 3]), l.strength);
        // A light at zero strength (a lightning flash between strikes) adds nothing:
        // skip its shadow map and its shading.
        if l.strength <= 0.0 {
            continue;
        }
        if l.kind == "point" {
            let p = l.pos.unwrap_or([-1.5, 2.0, 2.0]);
            points.push(PointLight { p: add(center, mul(p, unit)), e, shadow: l.shadow && m.shadows, hemi: None });
        } else {
            let dir = normalize(l.dir.unwrap_or([-0.45, 0.75, 0.5]));
            let tan_half = (l.angle.clamp(0.0, 90.0) * 0.5).to_radians().tan();
            let shadow = l.shadow && m.shadows && suns.len() < MAX_SUNS;
            suns.push(SunSpec { l: dir, e, tan_half, shadow });
        }
    }
    points.extend(glow_lights);
    let rot_r = m.env_rot.to_radians();
    Ok(Prepared {
        scene,
        env,
        ss,
        dev_w,
        dev_h,
        f,
        aspect,
        dist,
        unit,
        center,
        suns,
        points,
        env_strength: m.ambient,
        env_rot: (rot_r.sin(), rot_r.cos()),
        rim: m.rim.as_deref().map(|c| (hex_linear(c), m.rim_strength)),
        ao_radius: m.ao_distance * unit,
        ao_strength: m.ao,
        floor: m.floor.as_ref().map(|fl| (center[1] - fl.y * unit, fl.opacity, fl.size)),
        view: parse_view(&m.view),
        exposure: m.exposure,
        sky: m.floor.is_some() && m.shadows,
        visible: None,
        fog: m.fog.as_ref().filter(|f| f.density > 0.0).map(|fg| Fog {
            color: hex_linear(&fg.color),
            sigma: fg.density / unit,
            near: (dist - unit + fg.start * unit).max(0.0),
            far: dist + unit * 1.5,
            up: rot_apply(&global, [0.0, 1.0, 0.0]),
            base: sub(center, mul(rot_apply(&global, [0.0, 1.0, 0.0]), unit)),
            half: fg.height * unit,
            scatter: fg.scatter.max(0.0),
            g: fg.anisotropy.clamp(-0.9, 0.9),
        }),
    })
}

/// Shadow-map resolution for suns, and for the shadow catcher's sky occlusion.
pub(crate) const SUN_MAP: usize = 1536;
/// Cube shadow face resolution for point lights.
const CUBE_MAP: usize = 384;
/// Most lights a glowing part is split into.
const MAX_GLOW_LIGHTS: usize = 48;
pub(crate) const SKY_MAP: usize = 160;
/// The sky occluder: a wide cone (about 100°) standing in for the upper hemisphere.
pub(crate) const SKY_TAN_HALF: f32 = 1.2;

fn render_cpu(pr: &Prepared) -> Result<Pixmap> {
    let scene = &pr.scene;
    let (ss, dev_w, dev_h, f, aspect, dist, unit, center) = (pr.ss, pr.dev_w, pr.dev_h, pr.f, pr.aspect, pr.dist, pr.unit, pr.center);
    let (w, h) = (dev_w * ss, dev_h * ss);
    let (wf, hf) = (w as f32, h as f32);
    let t_sh = std::time::Instant::now();
    let suns = pr
        .suns
        .iter()
        .map(|s| Sun { l: s.l, e: s.e, tan_half: s.tan_half, shadow: if s.shadow { ShadowMap::build(s.l, s.tan_half, scene, SUN_MAP) } else { None } })
        .collect();
    let lighting = Lighting {
        env: &pr.env,
        env_strength: pr.env_strength,
        env_rot: pr.env_rot,
        suns,
        points: pr.points.clone(),
        point_shadows: pr.points.iter().map(|pt| pt.shadow.then(|| CubeShadow::build(pt.p, scene, CUBE_MAP, unit))).collect(),
        rim: pr.rim,
        unit,
        sky: if pr.sky { ShadowMap::build([0.0, 1.0, 0.0], SKY_TAN_HALF, scene, SKY_MAP) } else { None },
    };
    crate::render::prof("3d:cpu-shadowmaps", t_sh);
    let t_gb = std::time::Instant::now();
    // 3. G-buffer.
    let n = w * h;
    let mut iz_buf = vec![0.0f32; n]; // 1/depth: larger = closer; 0 = empty
    let mut nrm_buf = vec![[0i16; 2]; n];
    let mut mat_buf = vec![EMPTY; n];
    let near = dist * 0.02;
    let screen: Vec<[f32; 3]> = scene
        .pos
        .iter()
        .map(|p| {
            let iz = 1.0 / (-p[2]).max(near);
            let x = f * p[0] * iz / aspect;
            let y = f * p[1] * iz;
            [(x * 0.5 + 0.5) * wf, (0.5 - y * 0.5) * hf, iz]
        })
        .collect();
    // Rasterise only around what will be shaded (plus a margin that SSAO samples read).
    let (gx0, gy0, gx1, gy1) = match pr.visible {
        Some(v) => {
            let m: u32 = 32;
            (
                (v[0].saturating_sub(m) as usize * ss) as f32,
                (v[1].saturating_sub(m) as usize * ss) as f32,
                (((v[2] + m) as usize).min(dev_w) * ss) as f32 - 1.0,
                (((v[3] + m) as usize).min(dev_h) * ss) as f32 - 1.0,
            )
        }
        None => (0.0, 0.0, wf - 1.0, hf - 1.0),
    };
    // Surface detail needs, per sample, which triangle it hit and where (barycentrics),
    // and per triangle how much UV space a device pixel covers (texture mip level).
    let detail = scene.attrs.is_some();
    let mut tri_buf = if detail { vec![u32::MAX; n] } else { vec![] };
    let mut bary_buf = if detail { vec![[0.0f32; 2]; n] } else { vec![] };
    let mut tri_lod = if detail { vec![0.0f32; scene.tris.len()] } else { vec![] };
    for (ti, t) in scene.tris.iter().enumerate() {
        let [a, b, c] = t.map(|i| i as usize);
        if scene.pos[a][2] > -near || scene.pos[b][2] > -near || scene.pos[c][2] > -near {
            continue;
        }
        let (pa, pb, pc) = (screen[a], screen[b], screen[c]);
        let area = (pb[0] - pa[0]) * (pc[1] - pa[1]) - (pb[1] - pa[1]) * (pc[0] - pa[0]);
        // Counter-clockwise in view space becomes clockwise with y pointing down.
        if area >= 0.0 {
            continue;
        }
        let inv_area = 1.0 / area;
        let x0 = pa[0].min(pb[0]).min(pc[0]).floor().max(gx0) as i32;
        let x1 = pa[0].max(pb[0]).max(pc[0]).ceil().min(gx1) as i32;
        let y0 = pa[1].min(pb[1]).min(pc[1]).floor().max(gy0) as i32;
        let y1 = pa[1].max(pb[1]).max(pc[1]).ceil().min(gy1) as i32;
        if x1 < x0 || y1 < y0 {
            continue;
        }
        let (na, nb, nc) = (scene.nrm[a], scene.nrm[b], scene.nrm[c]);
        let mi = scene.tri_mat[ti];
        if let Some(at) = &scene.attrs {
            let (ua, ub, uc) = (at.uv[a], at.uv[b], at.uv[c]);
            let uv_area = ((ub[0] - ua[0]) * (uc[1] - ua[1]) - (ub[1] - ua[1]) * (uc[0] - ua[0])).abs() * 0.5;
            let px_area = (area.abs() * 0.5 / (ss * ss) as f32).max(1e-6);
            tri_lod[ti] = 0.5 * (uv_area.max(1e-12) / px_area).log2();
        }
        for py in y0..=y1 {
            let sy = py as f32 + 0.5;
            for px in x0..=x1 {
                let sx = px as f32 + 0.5;
                let w0 = ((pc[0] - pb[0]) * (sy - pb[1]) - (pc[1] - pb[1]) * (sx - pb[0])) * inv_area;
                let w1 = ((pa[0] - pc[0]) * (sy - pc[1]) - (pa[1] - pc[1]) * (sx - pc[0])) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let iz = w0 * pa[2] + w1 * pb[2] + w2 * pc[2];
                let k = py as usize * w + px as usize;
                if iz <= iz_buf[k] {
                    continue;
                }
                iz_buf[k] = iz;
                // Perspective-correct normal.
                let (q0, q1, q2) = (w0 * pa[2] / iz, w1 * pb[2] / iz, w2 * pc[2] / iz);
                nrm_buf[k] = oct_encode(normalize(add(add(mul(na, q0), mul(nb, q1)), mul(nc, q2))));
                mat_buf[k] = mi;
                if detail {
                    tri_buf[k] = ti as u32;
                    bary_buf[k] = [q0, q1];
                }
            }
        }
    }

    crate::render::prof("3d:cpu-gbuffer", t_gb);
    let t_sd = std::time::Instant::now();
    // 4-6. Light every sample, view-transform, downsample.
    let ssao = Ssao {
        iz: &iz_buf,
        w,
        h,
        f,
        aspect,
        radius: pr.ao_radius,
        strength: pr.ao_strength,
        kernel: Ssao::new_kernel(),
    };
    // The material at G-buffer sample `k` (view-space point `p`, geometric normal `nn`),
    // with its detail applied: (material, shading normal, extra occlusion).
    let foot_k = 2.0 * ss as f32 / (f * hf) / scene.obj_scale;
    let surface = |k: usize, p: V3, nn: V3| -> (Material, V3, f32) {
        let mi = mat_buf[k] as usize;
        let m = scene.mats[mi];
        let (Some(at), Some(ext)) = (&scene.attrs, &scene.mat_ext[mi]) else { return (m, nn, 1.0) };
        let ti = tri_buf[k];
        if ti == u32::MAX {
            return (m, nn, 1.0);
        }
        let [ia, ib, ic] = scene.tris[ti as usize].map(|i| i as usize);
        let [q0, q1] = bary_buf[k];
        let q2 = 1.0 - q0 - q1;
        let i3 = |v: &[V3]| add(add(mul(v[ia], q0), mul(v[ib], q1)), mul(v[ic], q2));
        let i2 = |v: &[[f32; 2]]| [v[ia][0] * q0 + v[ib][0] * q1 + v[ic][0] * q2, v[ia][1] * q0 + v[ib][1] * q1 + v[ic][1] * q2];
        let i4 = |v: &[[f32; 4]]| std::array::from_fn(|j| v[ia][j] * q0 + v[ib][j] * q1 + v[ic][j] * q2);
        let sample = Sample { opos: i3(&at.opos), onrm: normalize(i3(&at.onrm)), uv: i2(&at.uv), uv_lod: tri_lod[ti as usize], col: i4(&at.col), tan: i4(&at.tan), foot: -p[2] * foot_k };
        let e = ext.eval(&sample, m.base, m.roughness, m.metallic, m.emissive);
        let mut n = normalize(rot_apply(&scene.mat_rot[mi], e.onrm));
        // Keep the detail normal on the visible side of the geometric one.
        if dot(n, nn) < 0.05 {
            n = nn;
        }
        (Material { base: e.base, metallic: e.metallic, roughness: e.roughness, emissive: e.emissive }, n, e.ao)
    };
    let floor = pr.floor;
    let view = pr.view;
    let exposure = pr.exposure;
    let inv_n = 1.0 / (ss * ss) as f32;
    let mut out = vec![0u8; dev_w * dev_h * 4];
    // Outside the model's screen box every pixel stays transparent: skip it.
    let [cx0, cy0, cx1, cy1] = pr.crop().map(|c| c.map(|v| v as usize)).unwrap_or([0, 0, dev_w, dev_h]);
    out.par_chunks_mut(dev_w * 4).enumerate().for_each(|(y, row)| {
        if y < cy0 || y >= cy1 {
            return;
        }
        for x in cx0..cx1 {
            let mut acc = [0.0f32; 4];
            // Shadows, AO and the floor are low-frequency: evaluate them once per
            // output pixel (at its first sample of each kind) and reuse.
            let mut cached: Option<(f32, [f32; MAX_SUNS])> = None;
            let mut floor_alpha: Option<f32> = None;
            let mut fog_hit: Option<(f32, V3)> = None;
            let mut fog_bg: Option<(f32, V3)> = None;
            // Interior pixels (every sample on one material with nearly the same normal)
            // are shaded once: lighting barely varies inside a pixel, so supersampling
            // only pays at silhouettes, creases and material edges.
            if let Some((k, nn)) = uniform_pixel(&mat_buf, &nrm_buf, &iz_buf, x, y, ss, w) {
                // The shadow-catcher floor can cover part of a pixel in front of the model.
                let floor_in_front = floor.is_some_and(|(fy, _, _)| {
                    fy < 0.0
                        && (0..ss * ss).any(|s| {
                            let (gx, gy) = (x * ss + s % ss, y * ss + s / ss);
                            let ry = (1.0 - (gy as f32 + 0.5) / hf * 2.0) / f;
                            let kk = gy * w + gx;
                            ry < 0.0 && fy / ry < 1.0 / iz_buf[kk]
                        })
                });
                if !floor_in_front {
                    let (gx, gy) = (k % w, k / w);
                    let noise = ign(gx as f32, gy as f32);
                    let ndc_x = (gx as f32 + 0.5) / wf * 2.0 - 1.0;
                    let ndc_y = 1.0 - (gy as f32 + 0.5) / hf * 2.0;
                    let p = mul([ndc_x * aspect / f, ndc_y / f, -1.0], 1.0 / iz_buf[k]);
                    let ao = ssao.visibility(p, nn, noise);
                    let vis = lighting.sun_vis(p, nn, noise);
                    let (mat, sn, ao2) = surface(k, p, nn);
                    let mut c = lighting.shade(p, sn, &mat, ao * ao2, &vis);
                    if let Some(fg) = &pr.fog {
                        let (t, l) = lighting.fog_ray(fg, normalize(p), dot(p, p).sqrt(), noise);
                        c = add(mul(c, t), l);
                    }
                    let d = display(mul(c, exposure), view);
                    let o = x * 4;
                    row[o] = (d[0] * 255.0 + 0.5) as u8;
                    row[o + 1] = (d[1] * 255.0 + 0.5) as u8;
                    row[o + 2] = (d[2] * 255.0 + 0.5) as u8;
                    row[o + 3] = 255;
                    continue;
                }
            }
            for sy in 0..ss {
                for sx in 0..ss {
                    let (gx, gy) = (x * ss + sx, y * ss + sy);
                    let k = gy * w + gx;
                    let noise = ign(gx as f32, gy as f32);
                    let ndc_x = (gx as f32 + 0.5) / wf * 2.0 - 1.0;
                    let ndc_y = 1.0 - (gy as f32 + 0.5) / hf * 2.0;
                    let ray = [ndc_x * aspect / f, ndc_y / f, -1.0];
                    let model_z = if mat_buf[k] != EMPTY { 1.0 / iz_buf[k] } else { f32::MAX };
                    // Floor hit, if it is in front of the model.
                    let floor_hit = floor.and_then(|(fy, opacity, size)| {
                        if ray[1] >= 0.0 || fy >= 0.0 {
                            return None;
                        }
                        let t = fy / ray[1];
                        (t < model_z).then_some((mul(ray, t), (opacity, size)))
                    });
                    if let Some((p, (opacity, size))) = floor_hit {
                        let a = *floor_alpha.get_or_insert_with(|| {
                            let rf = ((p[0] - center[0]).powi(2) + (p[2] - center[2]).powi(2)).sqrt() / unit;
                            let fade = 1.0 - smoothstep(size * 0.5, size, rf);
                            if fade <= 0.0 {
                                return 0.0;
                            }
                            let up = [0.0, 1.0, 0.0];
                            let shadow = lighting.catcher_shadow(p, up, noise);
                            let ao = if rf < 2.5 { ssao.visibility(p, up, noise) } else { 1.0 };
                            let dark = 1.0 - (1.0 - shadow) * ao;
                            (opacity * fade * dark).clamp(0.0, 1.0)
                        });
                        acc[3] += a;
                    } else if mat_buf[k] != EMPTY {
                        let p = mul(ray, model_z);
                        let nn = oct_decode(nrm_buf[k]);
                        let (ao, vis) = *cached.get_or_insert_with(|| (ssao.visibility(p, nn, noise), lighting.sun_vis(p, nn, noise)));
                        let (mat, sn, ao2) = surface(k, p, nn);
                        let mut c = lighting.shade(p, sn, &mat, ao * ao2, &vis);
                        if let Some(fg) = &pr.fog {
                            let (t, l) = *fog_hit.get_or_insert_with(|| lighting.fog_ray(fg, normalize(p), dot(p, p).sqrt(), noise));
                            c = add(mul(c, t), l);
                        }
                        let d = display(mul(c, exposure), view);
                        acc[0] += d[0];
                        acc[1] += d[1];
                        acc[2] += d[2];
                        acc[3] += 1.0;
                    } else if let Some(fg) = &pr.fog {
                        // Empty sample: the fog itself, over whatever is behind the model.
                        let (t, l) = *fog_bg.get_or_insert_with(|| lighting.fog_ray(fg, normalize(ray), fg.far, noise));
                        let a = (1.0 - t) * edge_fade(x, y, dev_w, dev_h);
                        if a > 1e-4 {
                            let d = display(mul(l, exposure / (1.0 - t).max(1e-4)), view);
                            acc[0] += d[0] * a;
                            acc[1] += d[1] * a;
                            acc[2] += d[2] * a;
                            acc[3] += a;
                        }
                    }
                }
            }
            let o = x * 4;
            // Premultiplied: colour sums already carry coverage; catcher pixels are black.
            row[o] = (acc[0] * inv_n * 255.0 + 0.5) as u8;
            row[o + 1] = (acc[1] * inv_n * 255.0 + 0.5) as u8;
            row[o + 2] = (acc[2] * inv_n * 255.0 + 0.5) as u8;
            row[o + 3] = (acc[3] * inv_n * 255.0 + 0.5).min(255.0) as u8;
        }
    });
    crate::render::prof("3d:cpu-shade", t_sd);
    Pixmap::from_vec(out, IntSize::from_wh(dev_w as u32, dev_h as u32).ok_or_else(|| anyhow!("model size"))?).ok_or_else(|| anyhow!("model pixmap"))
}

/// Background fog fades out near the edges of the model's box so the box never shows.
fn edge_fade(x: usize, y: usize, w: usize, h: usize) -> f32 {
    let m = 0.08 * w.min(h) as f32;
    let d = (x as f32 + 0.5).min(w as f32 - x as f32 - 0.5).min(y as f32 + 0.5).min(h as f32 - y as f32 - 0.5);
    smoothstep(0.0, m, d)
}

/// When all `ss`×`ss` samples of output pixel (x, y) hit the same material with normals
/// within about 4° and no depth break, the sample to shade it with.
fn uniform_pixel(mat: &[u8], nrm: &[[i16; 2]], iz: &[f32], x: usize, y: usize, ss: usize, w: usize) -> Option<(usize, V3)> {
    if ss == 1 {
        return None;
    }
    let k0 = y * ss * w + x * ss;
    let m0 = mat[k0];
    if m0 == EMPTY {
        return None;
    }
    let n0 = oct_decode(nrm[k0]);
    let (z0, mut zmin, mut zmax) = (iz[k0], iz[k0], iz[k0]);
    for sy in 0..ss {
        for sx in 0..ss {
            let k = (y * ss + sy) * w + x * ss + sx;
            if mat[k] != m0 || (nrm[k] != nrm[k0] && dot(oct_decode(nrm[k]), n0) < 0.9975) {
                return None;
            }
            zmin = zmin.min(iz[k]);
            zmax = zmax.max(iz[k]);
        }
    }
    // A depth jump inside the pixel is an occlusion edge even on one material.
    if (zmax - zmin) > z0 * 0.01 {
        return None;
    }
    // The first sample: where the per-sample path also evaluates shadows and AO.
    Some((k0, n0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_pixel_detects_edges() {
        let up = oct_encode([0.0, 0.0, 1.0]);
        // 2x2 samples, one output pixel.
        let mat = vec![0u8; 4];
        let nrm = vec![up; 4];
        let iz = vec![1.0f32; 4];
        assert!(uniform_pixel(&mat, &nrm, &iz, 0, 0, 2, 2).is_some());
        let mut mat2 = mat.clone();
        mat2[3] = 1;
        assert!(uniform_pixel(&mat2, &nrm, &iz, 0, 0, 2, 2).is_none(), "material edge");
        let mut nrm2 = nrm.clone();
        nrm2[1] = oct_encode(normalize([1.0, 0.0, 1.0]));
        assert!(uniform_pixel(&mat, &nrm2, &iz, 0, 0, 2, 2).is_none(), "crease");
        let mut iz2 = iz.clone();
        iz2[2] = 0.5;
        assert!(uniform_pixel(&mat, &nrm, &iz2, 0, 0, 2, 2).is_none(), "depth break");
        let mut mat3 = mat.clone();
        mat3[0] = EMPTY;
        assert!(uniform_pixel(&mat3, &nrm, &iz, 0, 0, 2, 2).is_none(), "coverage edge");
    }

    #[test]
    fn euler_identity_and_quarter_turn() {
        let r = euler(0.0, 0.0, 0.0);
        assert_eq!(rot_apply(&r, [1.0, 2.0, 3.0]), [1.0, 2.0, 3.0]);
        let y90 = euler(0.0, 90.0, 0.0);
        let v = rot_apply(&y90, [1.0, 0.0, 0.0]);
        assert!((v[0]).abs() < 1e-6 && (v[2] + 1.0).abs() < 1e-6, "{v:?}");
    }

    #[test]
    fn srgb_round_trip() {
        for c in [0.0, 0.02, 0.2, 0.5, 0.9, 1.0] {
            assert!((linear_to_srgb(srgb_to_linear(c)) - c).abs() < 1e-4);
        }
    }

    #[test]
    fn flat_normals_face_outward_for_ccw() {
        let (_, n, _, src) = flat_normals(&[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], &[[0, 1, 2]]);
        assert_eq!(src, vec![0, 1, 2]);
        assert_eq!(n[0], [0.0, 0.0, 1.0]);
    }

    #[test]
    fn octahedral_normals_round_trip() {
        for n in [[0.0, 0.0, 1.0], [0.0, 0.0, -1.0], normalize([0.3, -0.7, -0.2]), normalize([-1.0, 1.0, 0.5])] {
            let d = oct_decode(oct_encode(n));
            assert!(dot(d, n) > 0.9999, "{n:?} -> {d:?}");
        }
    }

    #[test]
    fn agx_is_monotonic_and_maps_middle_grey_near_half() {
        let mut last = -1.0;
        for i in 0..=40 {
            let v = agx([i as f32 / 10.0; 3])[0];
            assert!(v >= last - 1e-5, "AgX not monotonic at {i}");
            last = v;
        }
        let grey = agx([0.18; 3])[0];
        assert!((0.4..0.6).contains(&grey), "{grey}");
    }

    #[test]
    fn env_brdf_white_furnace_bounded() {
        for r in [0.05, 0.3, 0.7, 1.0] {
            for nv in [0.1, 0.5, 1.0] {
                let (a, b) = env_brdf(r, nv);
                assert!(a + b <= 1.05 && a + b > 0.2, "{r} {nv}: {a} {b}");
            }
        }
    }
}
