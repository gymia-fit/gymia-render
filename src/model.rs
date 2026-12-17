//! 3D models (`.glb` / glTF 2.0) drawn by a small software rasterizer.
//!
//! Perspective camera fitted to the model's bounding sphere, z-buffer, per-pixel
//! studio lighting (key light, sky/ground fill, Fresnel rim, a fake softbox
//! environment for metal reflections), filmic tone mapping and supersampled
//! anti-aliasing. Materials come from the glTF PBR factors (textures are ignored).
//! Every glTF node with a mesh is a "part" that a spec can move, rotate, recolour
//! or hide by name, so parts can be animated separately.

use crate::spec::{Model, PartFx};
use anyhow::{anyhow, Context, Result};
use resvg::tiny_skia::{IntSize, Pixmap};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, RwLock};

type V3 = [f32; 3];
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
struct Material {
    /// Linear RGB.
    base: V3,
    metallic: f32,
    roughness: f32,
    emissive: V3,
}

struct Part {
    name: String,
    pos: Vec<V3>,
    nrm: Vec<V3>,
    tris: Vec<[u32; 3]>,
    mat: Material,
    center: V3,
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
}

pub fn load(src: &str) -> Result<Arc<Mesh>> {
    let path = crate::raster::resolve(src);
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
                let pbr = prim.material().pbr_metallic_roughness();
                let c = pbr.base_color_factor();
                let mat = Material {
                    base: [c[0], c[1], c[2]],
                    metallic: pbr.metallic_factor(),
                    roughness: pbr.roughness_factor(),
                    emissive: prim.material().emissive_factor(),
                };
                let (pos, nrm, tris) = match nrm {
                    Some(n) if n.len() == pos.len() => (pos, n, tris),
                    _ => flat_normals(&pos, &tris),
                };
                let center = bbox_center(&pos);
                parts.push(Part { name: name.clone(), pos, nrm, tris, mat, center });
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

/// Split vertices so each triangle gets its face normal.
fn flat_normals(pos: &[V3], tris: &[[u32; 3]]) -> (Vec<V3>, Vec<V3>, Vec<[u32; 3]>) {
    let mut p = Vec::with_capacity(tris.len() * 3);
    let mut n = Vec::with_capacity(tris.len() * 3);
    let mut t = Vec::with_capacity(tris.len());
    for tri in tris {
        let [a, b, c] = tri.map(|i| pos[i as usize]);
        let fnrm = normalize(cross(sub(b, a), sub(c, a)));
        let base = p.len() as u32;
        p.extend([a, b, c]);
        n.extend([fnrm; 3]);
        t.push([base, base + 1, base + 2]);
    }
    (p, n, t)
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
fn hex_linear(s: &str) -> Option<V3> {
    let c = crate::raster::parse_color(s);
    Some([srgb_to_linear(c.red()), srgb_to_linear(c.green()), srgb_to_linear(c.blue())])
}

/// Filmic curve (ACES fit by Krzysztof Narkowicz) so bright highlights roll off instead of clipping.
fn tonemap(x: f32) -> f32 {
    let x = x * 0.9;
    ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
}

/// Studio environment seen along direction `r` (view space): dark floor, bright
/// ceiling, and two softboxes. `rough` blurs it toward its average.
fn environment(r: V3, rough: f32) -> V3 {
    let y = r[1];
    let t = ((y + 0.25) / 0.85).clamp(0.0, 1.0);
    let t = t * t * (3.0 - 2.0 * t);
    let mut e = lerp3([0.03, 0.03, 0.035], [0.75, 0.77, 0.82], t);
    let softbox = |cx: f32, cy: f32, w: f32, h: f32, i: f32| -> f32 { i * (-((r[0] - cx).powi(2) / w) - ((y - cy).powi(2) / h)).exp() };
    let boxes = softbox(-0.45, 0.45, 0.03, 0.08, 3.0) + softbox(0.6, 0.15, 0.015, 0.15, 1.6);
    e = add(e, [boxes; 3]);
    lerp3(e, [0.32, 0.33, 0.36], (rough * 1.4).clamp(0.0, 1.0))
}

struct Lights {
    key: V3,
    key_color: V3,
    rim: V3,
    rim_strength: f32,
    ambient: f32,
}

fn shade(n: V3, v: V3, m: &Material, l: &Lights) -> V3 {
    let ndv = dot(n, v).max(1e-4);
    let ndl = dot(n, l.key).max(0.0);
    let rough = m.roughness.clamp(0.04, 1.0);
    let f0 = lerp3([0.04; 3], m.base, m.metallic);
    let fres = (1.0 - ndv).powi(5);
    let f = add(f0, mul(sub([1.0; 3], f0), fres));
    // Blinn-Phong with energy-ish normalisation, exponent from roughness.
    let h = normalize(add(l.key, v));
    let p = (2.0 / (rough.powi(4) + 1e-4) - 2.0).clamp(2.0, 4000.0);
    let spec = dot(n, h).max(0.0).powf(p) * (p + 8.0) / (8.0 * std::f32::consts::PI) * ndl;
    let sky = lerp3([0.16, 0.15, 0.18], [0.55, 0.58, 0.66], n[1] * 0.5 + 0.5);
    let ambient = mul(sky, l.ambient);
    let diffuse = mul(hadamard(m.base, add(mul(l.key_color, ndl), ambient)), 1.0 - m.metallic);
    let refl = sub(mul(n, 2.0 * dot(n, v)), v);
    let env = environment(refl, rough);
    let env_weight = if m.metallic > 0.0 { 1.0 } else { 0.35 * (1.0 - rough) };
    let specular = hadamard(f, add(mul(l.key_color, spec), mul(env, env_weight)));
    // Narrow edge light: only surfaces nearly edge-on to the camera pick it up.
    let rim = mul(l.rim, l.rim_strength * (1.0 - ndv).powi(5));
    add(add(add(diffuse, specular), rim), m.emissive)
}

/// Render `m` into a `dev_w` × `dev_h` premultiplied RGBA pixmap.
pub fn render(m: &Model, dev_w: u32, dev_h: u32) -> Result<Pixmap> {
    let mesh = load(&m.src)?;
    let ss = m.aa.clamp(1, 4);
    let (w, h) = (dev_w.max(1) * ss, dev_h.max(1) * ss);
    let (wf, hf) = (w as f32, h as f32);
    let aspect = wf / hf;
    let half_fov = (m.fov.clamp(5.0, 120.0) * 0.5).to_radians();
    let f = 1.0 / half_fov.tan();
    // Fit the bounding sphere in the narrower side of the viewport.
    let fit = (half_fov.tan() * aspect.min(1.0)).atan();
    let dist = mesh.radius / fit.sin();
    let scale = m.zoom.max(0.01);
    let global = euler(m.rot_x, m.rot_y, m.rot_z);
    let lights = Lights {
        key: normalize(m.light.unwrap_or([-0.45, 0.65, 0.65])),
        key_color: [m.key; 3],
        rim: m.rim.as_deref().and_then(hex_linear).unwrap_or([0.6, 0.65, 0.8]),
        rim_strength: m.rim_strength,
        ambient: m.ambient,
    };

    let mut color = vec![[0.0f32; 3]; (w * h) as usize];
    let mut cover = vec![false; (w * h) as usize];
    let mut zbuf = vec![f32::MIN; (w * h) as usize]; // stores 1/depth: larger = closer

    for part in &mesh.parts {
        let pfx: Option<&PartFx> = m.parts.get(&part.name);
        if pfx.is_some_and(|p| p.hidden) {
            continue;
        }
        let local = pfx.map(|p| euler(p.rot[0], p.rot[1], p.rot[2])).unwrap_or(euler(0.0, 0.0, 0.0));
        let offset = pfx.map(|p| p.offset).unwrap_or([0.0; 3]);
        let mut mat = part.mat;
        if let Some(c) = pfx.and_then(|p| p.color.as_deref()).and_then(hex_linear) {
            mat.base = c;
        }
        if let Some(e) = pfx.and_then(|p| p.emissive.as_deref()).and_then(hex_linear) {
            mat.emissive = e;
        }
        let rot = rot_mul(&global, &local);
        // View space: camera at +dist on Z looking toward -Z.
        let vp: Vec<V3> = part
            .pos
            .iter()
            .map(|p| {
                let pl = add(add(rot_apply(&local, sub(*p, part.center)), part.center), offset);
                let g = mul(rot_apply(&global, sub(pl, mesh.center)), scale);
                [g[0] + m.pan[0] * mesh.radius, g[1] + m.pan[1] * mesh.radius, g[2] - dist]
            })
            .collect();
        let vn: Vec<V3> = part.nrm.iter().map(|n| rot_apply(&rot, *n)).collect();
        let near = dist * 0.02;
        let screen: Vec<[f32; 3]> = vp
            .iter()
            .map(|p| {
                let iz = 1.0 / (-p[2]).max(near);
                let x = f * p[0] * iz / aspect;
                let y = f * p[1] * iz;
                [(x * 0.5 + 0.5) * wf, (0.5 - y * 0.5) * hf, iz]
            })
            .collect();

        for t in &part.tris {
            let [a, b, c] = t.map(|i| i as usize);
            if vp[a][2] > -near || vp[b][2] > -near || vp[c][2] > -near {
                continue;
            }
            let (pa, pb, pc) = (screen[a], screen[b], screen[c]);
            let area = (pb[0] - pa[0]) * (pc[1] - pa[1]) - (pb[1] - pa[1]) * (pc[0] - pa[0]);
            // Counter-clockwise in view space becomes clockwise with y pointing down.
            if area >= 0.0 {
                continue;
            }
            let inv_area = 1.0 / area;
            let x0 = pa[0].min(pb[0]).min(pc[0]).floor().max(0.0) as i32;
            let x1 = pa[0].max(pb[0]).max(pc[0]).ceil().min(wf - 1.0) as i32;
            let y0 = pa[1].min(pb[1]).min(pc[1]).floor().max(0.0) as i32;
            let y1 = pa[1].max(pb[1]).max(pc[1]).ceil().min(hf - 1.0) as i32;
            if x1 < x0 || y1 < y0 {
                continue;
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
                    let k = (py as u32 * w + px as u32) as usize;
                    if iz <= zbuf[k] {
                        continue;
                    }
                    zbuf[k] = iz;
                    // Perspective-correct weights.
                    let (q0, q1, q2) = (w0 * pa[2] / iz, w1 * pb[2] / iz, w2 * pc[2] / iz);
                    let n = normalize(add(add(mul(vn[a], q0), mul(vn[b], q1)), mul(vn[c], q2)));
                    let pos = add(add(mul(vp[a], q0), mul(vp[b], q1)), mul(vp[c], q2));
                    let v = normalize(mul(pos, -1.0));
                    let n = if dot(n, v) < 0.0 { mul(n, -1.0) } else { n };
                    color[k] = shade(n, v, &mat, &lights);
                    cover[k] = true;
                }
            }
        }
    }

    // Tone map, encode sRGB and box-downsample the supersampled image.
    let exposure = m.exposure;
    let mut out = vec![0u8; (dev_w * dev_h * 4) as usize];
    let n = (ss * ss) as f32;
    for y in 0..dev_h {
        for x in 0..dev_w {
            let mut acc = [0.0f32; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let k = ((y * ss + sy) * w + (x * ss + sx)) as usize;
                    if cover[k] {
                        let c = color[k];
                        acc[0] += linear_to_srgb(tonemap(c[0] * exposure));
                        acc[1] += linear_to_srgb(tonemap(c[1] * exposure));
                        acc[2] += linear_to_srgb(tonemap(c[2] * exposure));
                        acc[3] += 1.0;
                    }
                }
            }
            let o = ((y * dev_w + x) * 4) as usize;
            // Premultiplied: colour sums already carry coverage.
            out[o] = (acc[0] / n * 255.0 + 0.5) as u8;
            out[o + 1] = (acc[1] / n * 255.0 + 0.5) as u8;
            out[o + 2] = (acc[2] / n * 255.0 + 0.5) as u8;
            out[o + 3] = (acc[3] / n * 255.0 + 0.5) as u8;
        }
    }
    Pixmap::from_vec(out, IntSize::from_wh(dev_w.max(1), dev_h.max(1)).ok_or_else(|| anyhow!("model size"))?).ok_or_else(|| anyhow!("model pixmap"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let (_, n, _) = flat_normals(&[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], &[[0, 1, 2]]);
        assert_eq!(n[0], [0.0, 0.0, 1.0]);
    }
}
