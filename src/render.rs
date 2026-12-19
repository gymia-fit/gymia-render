//! Layout (a small CSS-flex subset) and painting of one frame's node list.

use crate::raster::{self, parse_color, with_alpha};
use crate::spec::*;
use crate::text::{self, fonts, Laid};
use resvg::tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, Mask, Paint, Pattern, Pixmap, PixmapPaint, Shader, SpreadMode, Transform,
};
use std::collections::HashMap;

/// Debug switches, read once (env reads take a process-wide lock).
pub struct Dbg {
    pub no_shadow: bool,
    pub no_clip: bool,
    pub slow_img: bool,
    pub prof: bool,
}
pub fn dbg() -> &'static Dbg {
    static D: std::sync::OnceLock<Dbg> = std::sync::OnceLock::new();
    D.get_or_init(|| {
        let on = |k: &str| std::env::var(k).is_ok();
        Dbg { no_shadow: on("GR_NOSHADOW"), no_clip: on("GR_NOCLIP"), slow_img: on("GR_SLOWIMG"), prof: on("GR_PROF") }
    })
}

#[allow(dead_code)] // w/h kept for API consumers.
pub struct Scene<'a> {
    pub defs: &'a HashMap<String, Node>,
    pub w: u32,
    pub h: u32,
    /// Leading layers shared by runs of frames (None: paint every node, e.g. stills).
    pub prefix: Option<crate::prefix::Prefix>,
}

/// A laid-out node: border-box size plus positioned children (relative to its top-left).
pub struct L<'a> {
    pub w: f32,
    pub h: f32,
    pub kind: K<'a>,
}

pub enum K<'a> {
    Box(&'a BoxNode, Vec<(f32, f32, L<'a>)>),
    Text(&'a Text, Laid),
    Image(&'a Image),
    Svg(&'a Svg),
    Rect(&'a Rect),
    Group(&'a Group),
    Video(&'a Video),
    Model(&'a Model),
    Empty,
}

fn margins(n: &Node) -> [f32; 4] {
    match n {
        Node::Box(b) => b.margin,
        Node::Text(t) => t.margin,
        Node::Image(i) => i.margin,
        Node::Svg(s) => s.margin,
        Node::Video(v) => v.margin,
        Node::Model(m) => m.margin,
        _ => [0.0; 4],
    }
}

fn stretchable(n: &Node) -> bool {
    match n {
        Node::Box(b) => b.w.is_none(),
        Node::Text(_) => true,
        _ => false,
    }
}

impl<'a> Scene<'a> {
    pub fn resolve(&self, n: &'a Node) -> &'a Node {
        match n {
            Node::Use { id } => self.defs.get(id).map(|d| self.resolve(d)).unwrap_or(n),
            _ => n,
        }
    }

    pub fn lay(&self, n: &'a Node, avail: Option<f32>, forced_w: Option<f32>) -> L<'a> {
        match self.resolve(n) {
            Node::Box(b) => self.lay_box(b, avail, forced_w),
            Node::Text(t) => {
                let spans: Vec<(String, Option<usize>)> = if t.spans.is_empty() {
                    vec![(t.text.clone().unwrap_or_default(), None)]
                } else {
                    t.spans.iter().enumerate().map(|(i, s)| (s.text.clone(), s.color.as_ref().map(|_| i))).collect()
                };
                let pad_h = t.bg.as_ref().map(|b| b.pad[1]).unwrap_or(0.0);
                let box_w = forced_w.or(t.w);
                let max_w = if t.wrap { box_w.or(avail).map(|w| w - 2.0 * pad_h) } else { None };
                let laid = text::layout(&spans, &t.family, t.weight, t.size, t.lh, t.ls, t.upper, max_w);
                let w = box_w.unwrap_or(laid.width + 2.0 * pad_h);
                L { w, h: laid.height(), kind: K::Text(t, laid) }
            }
            Node::Image(i) => L { w: i.w, h: i.h, kind: K::Image(i) },
            Node::Svg(s) => L { w: s.w, h: s.h, kind: K::Svg(s) },
            Node::Rect(r) => L { w: r.w, h: r.h, kind: K::Rect(r) },
            Node::Group(g) => L { w: 0.0, h: 0.0, kind: K::Group(g) },
            Node::Video(v) => L { w: v.w, h: v.h, kind: K::Video(v) },
            Node::Model(m) => L { w: m.w, h: m.h, kind: K::Model(m) },
            Node::Use { .. } | Node::Camera(_) | Node::Particles(_) | Node::Post(_) | Node::Path(_) | Node::Motion(_) => L { w: 0.0, h: 0.0, kind: K::Empty },
        }
    }

    fn lay_box(&self, b: &'a BoxNode, avail: Option<f32>, forced_w: Option<f32>) -> L<'a> {
        let bw = b.border.as_ref().map(|x| x.w).unwrap_or(0.0);
        let inset_h = b.pad[1] + b.pad[3] + 2.0 * bw;
        let inset_v = b.pad[0] + b.pad[2] + 2.0 * bw;
        let fixed_w = forced_w.or(b.w);
        let content_avail = fixed_w.or(avail).map(|w| (w - inset_h).max(0.0));
        let is_abs = |n: &Node| n.fx().map(|f| f.abs).unwrap_or(false);
        let kids: Vec<&'a Node> = b.children.iter().filter(|c| !is_abs(c)).collect();
        let abs_kids: Vec<&'a Node> = b.children.iter().filter(|c| is_abs(c)).collect();
        let mut laid: Vec<L<'a>> = kids
            .iter()
            .map(|c| {
                let m = margins(c);
                self.lay(c, content_avail.map(|a| a - m[1] - m[3]), None)
            })
            .collect();
        let outer = |l: &L, m: [f32; 4]| (l.w + m[1] + m[3], l.h + m[0] + m[2]);
        let mut placed: Vec<(f32, f32, L<'a>)> = vec![];
        let (content_w, content_h);
        match (b.dir, b.wrap) {
            (Dir::Col, _) => {
                let cw = fixed_w.map(|w| w - inset_h).unwrap_or_else(|| {
                    kids.iter().zip(&laid).map(|(c, l)| outer(l, margins(c)).0).fold(0.0, f32::max)
                });
                if b.align == Align::Stretch {
                    for (i, c) in kids.iter().enumerate() {
                        if stretchable(c) {
                            let m = margins(c);
                            laid[i] = self.lay(c, Some(cw - m[1] - m[3]), Some(cw - m[1] - m[3]));
                        }
                    }
                }
                let n = kids.len();
                let used: f32 = kids.iter().zip(&laid).map(|(c, l)| outer(l, margins(c)).1).sum::<f32>() + b.gap[0] * n.saturating_sub(1) as f32;
                let ch = b.h.map(|h| h - inset_v).unwrap_or(used);
                let mut y = match b.justify {
                    Align::Center => (ch - used) / 2.0,
                    Align::End => ch - used,
                    _ => 0.0,
                };
                for (c, l) in kids.iter().zip(laid) {
                    let m = margins(c);
                    let (ow, oh) = outer(&l, m);
                    let x = match b.align {
                        Align::Center => (cw - ow) / 2.0,
                        Align::End => cw - ow,
                        _ => 0.0,
                    } + m[3];
                    placed.push((x, y + m[0], l));
                    y += oh + b.gap[0];
                }
                content_w = cw;
                content_h = ch;
            }
            (Dir::Row, wrap) => {
                let limit = if wrap { content_avail } else { None };
                // Break into lines.
                let mut lines: Vec<Vec<usize>> = vec![vec![]];
                let mut lw = 0.0f32;
                for (i, (c, l)) in kids.iter().zip(&laid).enumerate() {
                    let ow = outer(l, margins(c)).0;
                    let cur = lines.last_mut().unwrap();
                    if let Some(lim) = limit {
                        if !cur.is_empty() && lw + b.gap[1] + ow > lim + 0.01 {
                            lines.push(vec![i]);
                            lw = ow;
                            continue;
                        }
                    }
                    lw += if cur.is_empty() { ow } else { b.gap[1] + ow };
                    cur.push(i);
                }
                let line_w = |ln: &Vec<usize>| ln.iter().map(|&i| outer(&laid[i], margins(kids[i])).0).sum::<f32>() + b.gap[1] * ln.len().saturating_sub(1) as f32;
                let line_h = |ln: &Vec<usize>| ln.iter().map(|&i| outer(&laid[i], margins(kids[i])).1).fold(0.0, f32::max);
                let cw = fixed_w.map(|w| w - inset_h).unwrap_or_else(|| lines.iter().map(line_w).fold(0.0, f32::max));
                let used_h: f32 = lines.iter().map(line_h).sum::<f32>() + b.gap[0] * lines.len().saturating_sub(1) as f32;
                let ch = b.h.map(|h| h - inset_v).unwrap_or(used_h);
                let mut pos: Vec<(f32, f32)> = vec![(0.0, 0.0); kids.len()];
                let mut y = 0.0;
                for ln in &lines {
                    let w = line_w(ln);
                    let h = line_h(ln);
                    let mut x = match b.justify {
                        Align::Center => (cw - w) / 2.0,
                        Align::End => cw - w,
                        _ => 0.0,
                    };
                    for &i in ln {
                        let m = margins(kids[i]);
                        let (ow, oh) = outer(&laid[i], m);
                        let dy = match b.align {
                            Align::Center => (h - oh) / 2.0,
                            Align::End => h - oh,
                            _ => 0.0,
                        };
                        pos[i] = (x + m[3], y + dy + m[0]);
                        x += ow + b.gap[1];
                    }
                    y += h + b.gap[0];
                }
                for (i, l) in laid.into_iter().enumerate() {
                    placed.push((pos[i].0, pos[i].1, l));
                }
                content_w = cw;
                content_h = ch;
            }
        }
        let ox = b.pad[3] + bw;
        let oy = b.pad[0] + bw;
        for p in &mut placed {
            p.0 += ox;
            p.1 += oy;
        }
        for c in abs_kids {
            let (avail, forced) = match c {
                Node::Box(x) => (x.w, None),
                Node::Text(x) => (x.w, x.w),
                _ => (None, None),
            };
            let l = self.lay(c, avail, forced);
            let (x, y) = match c {
                Node::Box(x) => (x.x - x.anchor[0] * l.w, x.y - x.anchor[1] * l.h),
                Node::Text(x) => (x.x - x.anchor[0] * l.w, x.y - x.anchor[1] * l.h),
                Node::Image(x) => (x.x, x.y),
                Node::Svg(x) => (x.x, x.y),
                Node::Video(x) => (x.x, x.y),
                Node::Model(x) => (x.x, x.y),
                Node::Rect(x) => (x.x, x.y),
                _ => (0.0, 0.0),
            };
            placed.push((x, y, l));
        }
        L { w: content_w + inset_h, h: b.h.unwrap_or(content_h + inset_v), kind: K::Box(b, placed) }
    }
}

// ---- painting ------------------------------------------------------------------

pub struct Ctx<'c> {
    pub pm: &'c mut Pixmap,
    pub mask: Option<Mask>,
    /// The frame's multiplane camera (set by a root `camera` node).
    pub cam: Option<Camera>,
}

/// Distance from the camera to the screen plane, in px. Larger = flatter perspective.
const CAM_DIST: f32 = 1000.0;

/// How the camera sees a layer at `depth`: the transform in scene px, the blur sigma
/// (scene px), and the fog amount 0..1. `None` when the layer is behind the camera.
pub fn camera_view(cam: &Camera, depth: f32, w: f32, h: f32) -> Option<(Transform, f32, f32)> {
    let dist = CAM_DIST + depth - cam.z;
    if dist < 1.0 {
        return None;
    }
    let zoom = cam.zoom.unwrap_or(1.0).max(0.01);
    // Scaled so the layer looks as drawn when the camera is at rest.
    let s = zoom * (CAM_DIST + depth) / dist;
    let k = zoom * CAM_DIST / dist; // screen px per px of camera pan at this depth
    let (cx, cy) = (w / 2.0, h / 2.0);
    let t = Transform::from_translate(cx, cy)
        .pre_concat(Transform::from_rotate(-cam.roll))
        .pre_translate(-cam.x * k, -cam.y * k)
        .pre_scale(s, s)
        .pre_translate(-cx, -cy);
    let blur = cam.aperture * (depth - cam.focus).abs() / 1000.0 * (CAM_DIST / dist).min(4.0);
    let fog = if cam.fog > 0.0 && cam.fog_color.is_some() { 1.0 - (-cam.fog * (depth - cam.fog_start).max(0.0) / 1000.0).exp() } else { 0.0 };
    Some((t, blur.min(60.0), fog.clamp(0.0, 1.0)))
}

/// A group's own transform (CSS order about its origin ox, oy).
pub fn group_t(parent: Transform, g: &Group) -> Transform {
    let fx = &g.fx;
    parent
        .pre_translate(fx.tx, fx.ty)
        .pre_translate(g.ox, g.oy)
        .pre_concat(Transform::from_rotate(fx.rot))
        .pre_scale(fx.scale, fx.scale)
        .pre_translate(-g.ox, -g.oy)
}

/// Fog and light on a premultiplied layer, in place.
fn grade_layer(pm: &mut Pixmap, fog: f32, fog_color: Option<Color>, light: f32, light_color: Option<Color>) {
    let lc = light_color.map(|c| [c.red(), c.green(), c.blue()]).unwrap_or([1.0; 3]);
    let mul = [lc[0] * light, lc[1] * light, lc[2] * light];
    let fc = fog_color.map(|c| [c.red() * 255.0, c.green() * 255.0, c.blue() * 255.0]).unwrap_or([0.0; 3]);
    for px in pm.data_mut().chunks_exact_mut(4) {
        let a = px[3];
        if a == 0 {
            continue;
        }
        let af = a as f32 / 255.0;
        for c in 0..3 {
            let v = px[c] as f32 * mul[c];
            let v = v * (1.0 - fog) + fc[c] * af * fog;
            px[c] = v.round().clamp(0.0, a as f32) as u8;
        }
    }
}

fn node_t(parent: Transform, x: f32, y: f32, w: f32, h: f32, fx: &Fx) -> Transform {
    let (ox, oy) = (fx.origin[0] * w, fx.origin[1] * h);
    parent
        .pre_translate(x + fx.tx, y + fx.ty)
        .pre_translate(ox, oy)
        .pre_concat(Transform::from_rotate(fx.rot))
        .pre_scale(fx.scale, fx.scale)
        .pre_translate(-ox, -oy)
}

fn inflate(l: &L) -> f32 {
    match &l.kind {
        K::Box(b, kids) => {
            let s = b.shadows.iter().map(|s| s.blur * 1.6 + s.spread.abs() + s.dx.abs().max(s.dy.abs())).fold(0.0, f32::max);
            let k = kids.iter().map(|(_, _, c)| inflate(c) + 400.0 * 0.0).fold(0.0, f32::max);
            s.max(k) + 8.0
        }
        K::Text(t, laid) => laid.size * 0.6 + t.shadow.as_ref().map(|s| s.blur * 1.6).unwrap_or(0.0) + t.bg.as_ref().map(|b| b.pad[0].max(b.pad[1])).unwrap_or(0.0),
        K::Rect(r) => r.shadows.iter().map(|s| s.blur * 1.6 + s.spread.abs() + s.dx.abs().max(s.dy.abs())).fold(0.0, f32::max) + 4.0,
        _ => 4.0,
    }
}

impl<'a> Scene<'a> {
    pub fn paint_root(&self, n: &'a Node, ctx: &mut Ctx, parent: Transform, opacity: f32) {
        if !dbg().prof {
            return self.paint_root_inner(n, ctx, parent, opacity);
        }
        let t0 = std::time::Instant::now();
        self.paint_root_inner(n, ctx, parent, opacity);
        prof(&format!("node:{}", node_label(self.resolve(n))), t0);
    }

    fn paint_root_inner(&self, n: &'a Node, ctx: &mut Ctx, parent: Transform, opacity: f32) {
        let n = self.resolve(n);
        match n {
            Node::Camera(c) => {
                ctx.cam = Some(c.clone());
                return;
            }
            Node::Post(_) => return,
            Node::Motion(samples) => return self.paint_motion(samples, ctx, parent),
            Node::Particles(p) => return crate::particles::paint(p, ctx.pm, ctx.mask.as_ref(), parent, opacity),
            _ => {}
        }
        let blend = n.fx().and_then(|f| f.blend.as_deref()).filter(|b| *b != "normal");
        let group = match n {
            Node::Group(g) => Some(g),
            _ => None,
        };
        let special = blend.is_some() || group.is_some_and(|g| g.depth.is_some() || g.light.is_some() || g.light_color.is_some() || !g.effects.is_empty() || g.mask.is_some());
        if special {
            return self.paint_fx(n, group, blend, ctx, parent, opacity);
        }
        self.paint_node(n, ctx, parent, opacity);
    }

    /// Motion blur: draw every sub-frame over the current background and average them.
    fn paint_motion(&self, samples: &'a [Vec<Node>], ctx: &mut Ctx, parent: Transform) {
        if samples.is_empty() {
            return;
        }
        let base = ctx.pm.clone();
        let mut acc = vec![0u32; base.data().len()];
        for nodes in samples {
            let mut pm = base.clone();
            {
                let mut c = Ctx { pm: &mut pm, mask: None, cam: None };
                for n in nodes {
                    self.paint_root(n, &mut c, parent, 1.0);
                }
            }
            for (a, v) in acc.iter_mut().zip(pm.data()) {
                *a += *v as u32;
            }
        }
        let k = samples.len() as u32;
        for (d, a) in ctx.pm.data_mut().iter_mut().zip(acc) {
            *d = ((a + k / 2) / k) as u8;
        }
    }

    /// A node drawn offscreen first: multiplane projection (depth, DOF, fog, light), group
    /// effects, matte, then composited with its blend mode.
    fn paint_fx(&self, n: &'a Node, g: Option<&'a Group>, blend: Option<&str>, ctx: &mut Ctx, parent: Transform, opacity: f32) {
        let device = (parent.sx * parent.sx + parent.ky * parent.ky).sqrt(); // output px per scene px
        let mut t = parent;
        let (mut sigma, mut fog, mut light, mut light_color, mut fog_color) = (0.0, 0.0, 1.0, None, None);
        if let Some(g) = g.filter(|g| g.depth.is_some() || g.light.is_some() || g.light_color.is_some()) {
            let cam = ctx.cam.clone().unwrap_or_default();
            let Some((ct, b, f)) = camera_view(&cam, g.depth.unwrap_or(0.0), self.w as f32, self.h as f32) else { return };
            t = parent.pre_concat(ct);
            sigma = b * device;
            fog = f;
            light = g.light.unwrap_or(1.0);
            light_color = g.light_color.as_deref().map(parse_color);
            fog_color = cam.fog_color.as_deref().map(parse_color);
        }
        let graded = fog > 0.002 || (light - 1.0).abs() > 0.002 || light_color.is_some();
        let has_fx = g.is_some_and(|g| !g.effects.is_empty() || g.mask.is_some());
        if sigma < 0.3 && !graded && !has_fx && blend.is_none() {
            return self.paint_node(n, ctx, t, opacity);
        }
        let Some(mut layer) = Pixmap::new(ctx.pm.width(), ctx.pm.height()) else { return };
        {
            let mut lc = Ctx { pm: &mut layer, mask: None, cam: ctx.cam.clone() };
            self.paint_node(n, &mut lc, t, 1.0);
        }
        raster::blur_pixmap(&mut layer, sigma);
        if let Some(g) = g {
            let scale = (t.sx * t.sx + t.ky * t.ky).sqrt(); // device px per group px
            crate::fx::apply_effects(&mut layer, &g.effects, scale);
            if graded {
                grade_layer(&mut layer, fog, fog_color, light, light_color);
            }
            if let Some(m) = &g.mask {
                let Some(mut mp) = Pixmap::new(ctx.pm.width(), ctx.pm.height()) else { return };
                {
                    let mut mc = Ctx { pm: &mut mp, mask: None, cam: ctx.cam.clone() };
                    self.paint_root(m, &mut mc, group_t(t, g), 1.0);
                }
                let cov = crate::fx::coverage(&mp, g.mask_mode.as_deref(), g.mask_feather * scale);
                crate::fx::apply_coverage(&mut layer, &cov);
            }
        }
        let pp = PixmapPaint { opacity, blend_mode: crate::fx::blend_mode(blend), quality: FilterQuality::Nearest };
        ctx.pm.draw_pixmap(0, 0, layer.as_ref(), &pp, Transform::identity(), ctx.mask.as_ref());
    }

    fn paint_node(&self, n: &'a Node, ctx: &mut Ctx, parent: Transform, opacity: f32) {
        match n {
            Node::Path(p) => return crate::shapes::paint(p, ctx.pm, ctx.mask.as_ref(), parent, opacity),
            Node::Particles(p) => return crate::particles::paint(p, ctx.pm, ctx.mask.as_ref(), parent, opacity),
            _ => {}
        }
        let (avail, forced) = match n {
            Node::Box(b) => (b.w, None),
            Node::Text(t) => (t.w, t.w),
            _ => (None, None),
        };
        let l = self.lay(n, avail, forced);
        let (x, y) = match n {
            Node::Box(b) => (b.x - b.anchor[0] * l.w, b.y - b.anchor[1] * l.h),
            Node::Text(t) => (t.x - t.anchor[0] * l.w, t.y - t.anchor[1] * l.h),
            Node::Rect(r) => (r.x, r.y),
            Node::Image(i) => (i.x, i.y),
            Node::Svg(s) => (s.x, s.y),
            Node::Video(v) => (v.x, v.y),
            Node::Model(m) => (m.x, m.y),
            _ => (0.0, 0.0),
        };
        self.paint(&l, x, y, ctx, parent, opacity);
    }

    fn paint(&self, l: &L<'a>, x: f32, y: f32, ctx: &mut Ctx, parent: Transform, opacity: f32) {
        let fx = match &l.kind {
            K::Box(b, _) => &b.fx,
            K::Text(t, _) => &t.fx,
            K::Image(i) => &i.fx,
            K::Svg(s) => &s.fx,
            K::Rect(r) => &r.fx,
            K::Group(g) => &g.fx,
            K::Video(v) => &v.fx,
            K::Model(m) => &m.fx,
            K::Empty => return,
        };
        let op = opacity * fx.opacity;
        if op <= 0.001 || fx.scale.abs() < 1e-4 {
            return;
        }
        if let K::Group(g) = &l.kind {
            return self.paint_group(g, ctx, group_t(parent, g), op);
        }
        let t = node_t(parent, x, y, l.w, l.h, fx);
        let composite = match &l.kind {
            K::Box(b, _) if b.backdrop.is_some() => false, // the backdrop must see the scene, not an empty layer
            K::Box(b, kids) => !kids.is_empty() && (b.bg.is_some() || b.border.is_some() || kids.len() > 1 || !b.shadows.is_empty()) || kids.iter().any(|k| matches!(k.2.kind, K::Box(..) | K::Text(..))),
            K::Text(t, laid) => t.bg.is_some() || t.shadow.is_some() || laid.lines.len() > 1 || laid.lines.iter().any(|l| l.glyphs.len() > 1),
            _ => false,
        };
        if composite && op < 0.999 {
            // Offscreen layer over the node's device bbox, then composite at `op`.
            let inf = inflate(l);
            let pts = [(-inf, -inf), (l.w + inf, -inf), (-inf, l.h + inf), (l.w + inf, l.h + inf)];
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for (px, py) in pts {
                let mut p = [resvg::tiny_skia::Point::from_xy(px, py)];
                t.map_points(&mut p);
                x0 = x0.min(p[0].x);
                y0 = y0.min(p[0].y);
                x1 = x1.max(p[0].x);
                y1 = y1.max(p[0].y);
            }
            let bx = (x0.floor().max(0.0)) as i32;
            let by = (y0.floor().max(0.0)) as i32;
            let ex = (x1.ceil() as i32).min(ctx.pm.width() as i32);
            let ey = (y1.ceil() as i32).min(ctx.pm.height() as i32);
            if ex <= bx || ey <= by {
                return;
            }
            let Some(mut layer) = Pixmap::new((ex - bx) as u32, (ey - by) as u32) else { return };
            {
                let mut lc = Ctx { pm: &mut layer, mask: None, cam: None };
                self.paint_content(l, &mut lc, t.post_translate(-bx as f32, -by as f32), 1.0);
            }
            let pp = PixmapPaint { opacity: op, blend_mode: BlendMode::SourceOver, quality: FilterQuality::Nearest };
            ctx.pm.draw_pixmap(bx, by, layer.as_ref(), &pp, Transform::identity(), ctx.mask.as_ref());
        } else {
            self.paint_content(l, ctx, t, op);
        }
    }

    fn paint_group(&self, g: &'a Group, ctx: &mut Ctx, t: Transform, op: f32) {
        let mut sub_mask = None;
        if let Some(c) = g.clip.as_ref().filter(|_| !dbg().no_clip) {
            if let Some(path) = raster::rrect(c.x, c.y, c.w, c.h, [c.r; 4]) {
                let mut m = match &ctx.mask {
                    Some(m) => m.clone(),
                    None => {
                        let mut m = Mask::new(ctx.pm.width(), ctx.pm.height()).unwrap();
                        m.data_mut().fill(255);
                        m
                    }
                };
                m.intersect_path(&path, FillRule::Winding, true, t);
                sub_mask = Some(m);
            } else {
                // An empty clip shows nothing (not everything).
                return;
            }
        }
        let composite = op < 0.999 && g.children.len() > 1;
        if composite {
            let Some(mut layer) = Pixmap::new(ctx.pm.width(), ctx.pm.height()) else { return };
            {
                let mut lc = Ctx { pm: &mut layer, mask: sub_mask.clone(), cam: ctx.cam.clone() };
                for c in &g.children {
                    self.paint_root(c, &mut lc, t, 1.0);
                }
            }
            let pp = PixmapPaint { opacity: op, blend_mode: BlendMode::SourceOver, quality: FilterQuality::Nearest };
            ctx.pm.draw_pixmap(0, 0, layer.as_ref(), &pp, Transform::identity(), ctx.mask.as_ref());
            return;
        }
        let saved = if sub_mask.is_some() { Some(std::mem::replace(&mut ctx.mask, sub_mask)) } else { None };
        for c in &g.children {
            self.paint_root(c, ctx, t, op);
        }
        if let Some(m) = saved {
            ctx.mask = m;
        }
    }

    fn paint_content(&self, l: &L<'a>, ctx: &mut Ctx, t: Transform, op: f32) {
        match &l.kind {
            K::Box(b, kids) => {
                if let (Some(bd), Some(path)) = (&b.backdrop, raster::rrect(0.0, 0.0, l.w, l.h, b.r.corners())) {
                    crate::fx::backdrop(ctx.pm, &path, t, bd, op, ctx.mask.as_ref());
                }
                paint_shape(ctx, t, l.w, l.h, &b.r.corners(), b.bg.as_ref(), b.border.as_ref(), &b.shadows, op);
                let saved = if b.clip {
                    let bw = b.border.as_ref().map(|x| x.w).unwrap_or(0.0);
                    raster::rrect(bw, bw, l.w - 2.0 * bw, l.h - 2.0 * bw, b.r.corners().map(|r| (r - bw).max(0.0))).map(|path| {
                        let mut m = match &ctx.mask {
                            Some(m) => m.clone(),
                            None => {
                                let mut m = Mask::new(ctx.pm.width(), ctx.pm.height()).unwrap();
                                m.data_mut().fill(255);
                                m
                            }
                        };
                        m.intersect_path(&path, FillRule::Winding, true, t);
                        std::mem::replace(&mut ctx.mask, Some(m))
                    })
                } else {
                    None
                };
                for (cx, cy, c) in kids {
                    self.paint(c, *cx, *cy, ctx, t, op);
                }
                if let Some(m) = saved {
                    ctx.mask = m;
                }
            }
            K::Video(v) => {
                let prepped = |pm: std::sync::Arc<Pixmap>| -> std::sync::Arc<Pixmap> {
                    if v.key.is_none() && v.crop.is_none() {
                        return pm;
                    }
                    crate::fx::video_prep(&pm, v.crop, v.key.as_ref()).map(std::sync::Arc::new).unwrap_or(pm)
                };
                if let Some(pm) = crate::video::frame(v).map(prepped) {
                    if !blit_scaled(ctx, t, &pm, 0.0, 0.0, v.w, v.h, op) {
                        let st = Transform::from_scale(v.w / pm.width() as f32, v.h / pm.height() as f32);
                        let pat = Pattern::new((*pm).as_ref(), SpreadMode::Pad, FilterQuality::Bicubic, op, st);
                        if let Some(path) = raster::rrect(0.0, 0.0, v.w, v.h, [0.0; 4]) {
                            ctx.pm.fill_path(&path, &Paint { shader: pat, anti_alias: true, ..Default::default() }, FillRule::Winding, t, ctx.mask.as_ref());
                        }
                    }
                }
            }
            K::Rect(r) => paint_shape(ctx, t, l.w, l.h, &r.r.corners(), r.fill.as_ref(), r.border.as_ref(), &r.shadows, op),
            K::Image(i) => paint_image(ctx, t, i, op),
            K::Model(m) => paint_model(ctx, t, m, op),
            K::Svg(s) => paint_svg(ctx, t, s, op),
            K::Text(tx, laid) => paint_text(ctx, t, tx, laid, l.w, op),
            _ => {}
        }
    }
}

fn shadow_key(w: f32, h: f32, r: &[f32; 4], s: &Shadow) -> String {
    format!("box:{w:.1}:{h:.1}:{:?}:{}:{}:{}:{}:{}", r, s.dx, s.dy, s.blur, s.spread, s.color)
}

fn paint_shape(ctx: &mut Ctx, t: Transform, w: f32, h: f32, r: &[f32; 4], fill: Option<&Paint_>, border: Option<&Border>, shadows: &[Shadow], op: f32) {
    let resolved = fill.and_then(|f| rel_grad(f, w, h));
    let fill = resolved.as_ref().or(fill);
    // CSS paints the first shadow on top.
    for s in shadows.iter().rev() {
        if dbg().no_shadow { continue; }
        let color = parse_color(&s.color);
        let grow = |v: f32| (v + s.spread).max(0.0);
        if s.blur <= 0.0 {
            let mut pb = resvg::tiny_skia::PathBuilder::new();
            if let Some(p) = raster::rrect(s.dx - s.spread, s.dy - s.spread, w + 2.0 * s.spread, h + 2.0 * s.spread, r.map(grow)) {
                pb.push_path(&p);
            }
            if let Some(p) = raster::rrect(0.0, 0.0, w, h, *r) {
                pb.push_path(&p);
            }
            if let Some(path) = pb.finish() {
                ctx.pm.fill_path(&path, &raster::paint(Shader::SolidColor(with_alpha(color, op))), FillRule::EvenOdd, t, ctx.mask.as_ref());
            }
            continue;
        }
        let key = shadow_key(w, h, r, s);
        let cached = raster::caches().shadows.read().unwrap().get(&key).cloned();
        let entry = cached.unwrap_or_else(|| {
            let m = (s.blur * 1.5 + s.spread.abs() + s.dx.abs().max(s.dy.abs()) + 2.0).ceil();
            let pw = (w + 2.0 * m).ceil() as u32;
            let ph = (h + 2.0 * m).ceil() as u32;
            let mut pm = raster::blurred(pw, ph, s.blur / 2.0, color, |pm| {
                if let Some(p) = raster::rrect(m + s.dx - s.spread, m + s.dy - s.spread, w + 2.0 * s.spread, h + 2.0 * s.spread, r.map(grow)) {
                    pm.fill_path(&p, &raster::paint(Shader::SolidColor(Color::WHITE)), FillRule::Winding, Transform::identity(), None);
                }
            })
            .unwrap();
            // box-shadow never shows under the box itself
            if let Some(p) = raster::rrect(m, m, w, h, *r) {
                let mut clear = raster::paint(Shader::SolidColor(Color::BLACK));
                clear.blend_mode = BlendMode::Clear;
                pm.fill_path(&p, &clear, FillRule::Winding, Transform::identity(), None);
            }
            let e = std::sync::Arc::new((pm, m));
            raster::caches().shadows.write().unwrap().insert(key, e.clone());
            e
        });
        let (pm, m) = (&entry.0, entry.1);
        let (pw, ph) = (pm.width() as f32, pm.height() as f32);
        // The cut-out interior (box inset by its largest radius) is empty: blit the 4 edge bands only.
        let rin = r.iter().cloned().fold(0.0, f32::max).ceil();
        let banded = w > 2.0 * rin + 4.0 && h > 2.0 * rin + 4.0 && t.kx == 0.0 && t.ky == 0.0 && t.sx > 0.0 && t.sy > 0.0;
        let bands = [
            [-m, -m, pw, m + rin],
            [-m, h - rin, pw, ph - m - h + rin],
            [-m, rin, m + rin, h - 2.0 * rin],
            [w - rin, rin, pw - m - w + rin, h - 2.0 * rin],
        ];
        if banded {
            for [bx, by, bw, bh] in bands {
                if bw > 0.0 && bh > 0.0 {
                    blit_crop(ctx, t, pm, [bx + m, by + m, bw, bh], bx, by, bw, bh, op, true);
                }
            }
        } else if !blit_crop(ctx, t, pm, [0.0, 0.0, pw, ph], -m, -m, pw, ph, op, true) {
            let pp = PixmapPaint { opacity: op, blend_mode: BlendMode::SourceOver, quality: FilterQuality::Bilinear };
            ctx.pm.draw_pixmap(0, 0, pm.as_ref(), &pp, t.pre_translate(-m, -m), ctx.mask.as_ref());
        }
    }
    if let Some(f @ Paint_::Grad(_)) = fill {
        if t.sx == 1.0 && t.sy == 1.0 && t.kx == 0.0 && t.ky == 0.0 && t.tx.fract() == 0.0 && t.ty.fract() == 0.0 && border.is_none() {
            let key = format!("grad:{w}:{h}:{r:?}:{}", serde_json::to_string(&grad_key(f)).unwrap_or_default());
            let cached = raster::caches().shadows.read().unwrap().get(&key).cloned();
            let e = cached.unwrap_or_else(|| {
                let mut pm = Pixmap::new(w.ceil().max(1.0) as u32, h.ceil().max(1.0) as u32).unwrap();
                if let Some(p) = raster::rrect(0.0, 0.0, w, h, *r) {
                    raster::fill_paint(&mut pm, &p, f, 1.0, Transform::identity(), None);
                }
                let e = std::sync::Arc::new((pm, 0.0));
                raster::caches().shadows.write().unwrap().insert(key, e.clone());
                e
            });
            let (pw, ph) = (ctx.pm.width(), ctx.pm.height());
            if op >= 0.999 && ctx.mask.is_none() && t.tx == 0.0 && t.ty == 0.0 && e.0.width() == pw && e.0.height() == ph && e.0.data().chunks_exact(4).all(|p| p[3] == 255) {
                ctx.pm.data_mut().copy_from_slice(e.0.data());
                return;
            }
            let pp = PixmapPaint { opacity: op, blend_mode: BlendMode::SourceOver, quality: FilterQuality::Nearest };
            ctx.pm.draw_pixmap(t.tx as i32, t.ty as i32, e.0.as_ref(), &pp, Transform::identity(), ctx.mask.as_ref());
            return;
        }
    }
    if let Some(f) = fill {
        if let Some(p) = raster::rrect(0.0, 0.0, w, h, *r) {
            raster::fill_paint(ctx.pm, &p, f, op, t, ctx.mask.as_ref());
        }
    }
    if let Some(b) = border {
        if let Some(p) = raster::ring(0.0, 0.0, w, h, *r, b.w) {
            ctx.pm.fill_path(&p, &raster::paint(Shader::SolidColor(with_alpha(parse_color(&b.color), op))), FillRule::EvenOdd, t, ctx.mask.as_ref());
        }
    }
}

type Paint_ = crate::spec::Paint;

/// A box-relative gradient resolved to the box's local px.
fn rel_grad(f: &Paint_, w: f32, h: f32) -> Option<Paint_> {
    match f {
        Paint_::Grad(g) if g.rel => {
            let mut g = g.clone();
            g.rel = false;
            (g.x0, g.x1, g.cx) = (g.x0 * w, g.x1 * w, g.cx * w);
            (g.y0, g.y1, g.cy) = (g.y0 * h, g.y1 * h, g.cy * h);
            g.r *= w.max(h);
            Some(Paint_::Grad(g))
        }
        _ => None,
    }
}

fn grad_key(p: &Paint_) -> Vec<String> {
    match p {
        Paint_::Grad(g) => vec![g.kind.clone(), format!("{},{},{},{},{},{},{}", g.cx, g.cy, g.r, g.x0, g.y0, g.x1, g.y1), format!("{:?}", g.stops)],
        Paint_::Color(c) => vec![c.clone()],
    }
}

/// Rasterise the model at device resolution, then draw it like an image.
fn paint_model(ctx: &mut Ctx, t: Transform, m: &Model, op: f32) {
    let dev = raster::transform_scale(&t).max(0.01);
    let (dw, dh) = ((m.w * dev).ceil().max(1.0) as u32, (m.h * dev).ceil().max(1.0) as u32);
    // Only the part of the model box that lands on the canvas needs shading (an axis-
    // aligned box hanging off the frame, as hero shots often do).
    let visible = (t.kx == 0.0 && t.ky == 0.0 && t.sx > 0.0 && t.sy > 0.0).then(|| {
        let (cw, ch) = (ctx.pm.width() as f32, ctx.pm.height() as f32);
        let to_model = |v: f32, o: f32, s: f32, max: u32| (((v - o) / s) * dev).clamp(0.0, max as f32);
        [
            to_model(0.0, t.tx, t.sx, dw).floor() as u32,
            to_model(0.0, t.ty, t.sy, dh).floor() as u32,
            to_model(cw, t.tx, t.sx, dw).ceil() as u32,
            to_model(ch, t.ty, t.sy, dh).ceil() as u32,
        ]
    });
    let pm = match crate::model::render(m, dw, dh, visible) {
        Ok(pm) => pm,
        Err(e) => {
            eprintln!("warn: model {}: {e:#}", m.src);
            return;
        }
    };
    if blit_scaled(ctx, t, &pm, 0.0, 0.0, m.w, m.h, op) {
        return;
    }
    let st = Transform::from_scale(m.w / pm.width() as f32, m.h / pm.height() as f32);
    let pat = Pattern::new(pm.as_ref(), SpreadMode::Pad, FilterQuality::Bicubic, op, st);
    if let Some(path) = raster::rrect(0.0, 0.0, m.w, m.h, [0.0; 4]) {
        ctx.pm.fill_path(&path, &Paint { shader: pat, anti_alias: true, ..Default::default() }, FillRule::Winding, t, ctx.mask.as_ref());
    }
}

fn paint_image(ctx: &mut Ctx, t: Transform, i: &Image, op: f32) {
    let Ok(base) = raster::image(&i.src, 0) else {
        eprintln!("warn: image {} missing", i.src);
        return;
    };
    if i.r <= 0.0 && t.kx == 0.0 && t.ky == 0.0 && t.sx > 0.0 && t.sy > 0.0 && !dbg().slow_img {
        if blit_scaled(ctx, t, &base, 0.0, 0.0, i.w, i.h, op) {
            return;
        }
    }
    let dev = raster::transform_scale(&t) * (i.w / base.width() as f32);
    let level = raster::mip_level(dev);
    let pm = raster::image(&i.src, level).unwrap_or(base);
    let st = Transform::from_scale(i.w / pm.width() as f32, i.h / pm.height() as f32);
    let quality = if level == 0 && dev > 0.98 && dev < 1.02 { FilterQuality::Bilinear } else { FilterQuality::Bicubic };
    let pat = Pattern::new((*pm).as_ref(), SpreadMode::Pad, quality, op, st);
    let paint = Paint { shader: pat, anti_alias: true, ..Default::default() };
    if let Some(path) = raster::rrect(0.0, 0.0, i.w, i.h, [i.r; 4]) {
        ctx.pm.fill_path(&path, &paint, FillRule::Winding, t, ctx.mask.as_ref());
    }
}

thread_local! {
    static RESIZER: std::cell::RefCell<fast_image_resize::Resizer> = std::cell::RefCell::new(fast_image_resize::Resizer::new());
    /// Reused resample destination (one per worker thread).
    static FIR_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Axis-aligned image: resample only the visible crop straight to device pixels
/// (SIMD Catmull-Rom with proper downscale support), then blit.
pub fn blit_scaled(ctx: &mut Ctx, t: Transform, src: &Pixmap, lx: f32, ly: f32, lw: f32, lh: f32, op: f32) -> bool {
    blit_crop(ctx, t, src, [0.0, 0.0, src.width() as f32, src.height() as f32], lx, ly, lw, lh, op, false)
}

/// Draw source rect `crop` (source px) onto local rect lx,ly,lw,lh under an
/// axis-aligned transform. `smooth` = bilinear (for blurred content).
pub fn blit_crop(ctx: &mut Ctx, t: Transform, src: &Pixmap, crop: [f32; 4], lx: f32, ly: f32, lw: f32, lh: f32, op: f32, smooth: bool) -> bool {
    if t.kx != 0.0 || t.ky != 0.0 || t.sx <= 0.0 || t.sy <= 0.0 {
        return false;
    }
    use fast_image_resize::{images::Image as FImg, images::ImageRef, FilterType, PixelType, ResizeAlg, ResizeOptions};
    let (cw, ch) = (ctx.pm.width() as f32, ctx.pm.height() as f32);
    let (dx0, dy0) = (t.tx + t.sx * lx, t.ty + t.sy * ly);
    let (dx1, dy1) = (dx0 + t.sx * lw, dy0 + t.sy * lh);
    let x0 = (dx0 - 0.001).ceil().max(0.0);
    let y0 = (dy0 - 0.001).ceil().max(0.0);
    let x1 = (dx1 + 0.001).floor().min(cw);
    let y1 = (dy1 + 0.001).floor().min(ch);
    if x1 <= x0 || y1 <= y0 {
        return true;
    }
    let kx = crop[2] as f64 / (t.sx * lw) as f64;
    let ky = crop[3] as f64 / (t.sy * lh) as f64;
    // Same scale and whole-pixel offset: plain blit, no resample.
    let whole = crop == [0.0, 0.0, src.width() as f32, src.height() as f32];
    if whole && (kx - 1.0).abs() < 1e-6 && (ky - 1.0).abs() < 1e-6 && dx0.fract().abs() < 1e-3 && dy0.fract().abs() < 1e-3 {
        let pp = PixmapPaint { opacity: op, blend_mode: BlendMode::SourceOver, quality: FilterQuality::Nearest };
        ctx.pm.draw_pixmap(dx0.round() as i32, dy0.round() as i32, src.as_ref(), &pp, Transform::identity(), ctx.mask.as_ref());
        return true;
    }
    let left = (crop[0] as f64 + (x0 - dx0) as f64 * kx).max(0.0);
    let top = (crop[1] as f64 + (y0 - dy0) as f64 * ky).max(0.0);
    let width = ((x1 - x0) as f64 * kx).min(src.width() as f64 - left);
    let height = ((y1 - y0) as f64 * ky).min(src.height() as f64 - top);
    if width <= 0.0 || height <= 0.0 {
        return true;
    }
    let (dw, dh) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let Ok(sref) = ImageRef::new(src.width(), src.height(), src.data(), PixelType::U8x4) else { return false };
    let mut buf = FIR_BUF.with(|b| std::mem::take(&mut *b.borrow_mut()));
    buf.resize((dw * dh * 4) as usize, 0);
    let Ok(mut dst) = FImg::from_vec_u8(dw, dh, buf, PixelType::U8x4) else { return false };
    let filter = if smooth { FilterType::Bilinear } else { FilterType::CatmullRom };
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(filter)).crop(left, top, width, height).use_alpha(false);
    let ok = RESIZER.with(|r| r.borrow_mut().resize(&sref, &mut dst, &opts).is_ok());
    let v = dst.into_vec();
    if ok {
        blit_over(ctx, x0 as usize, y0 as usize, &v, dw as usize, dh as usize, op);
    }
    FIR_BUF.with(|b| *b.borrow_mut() = v);
    ok
}

#[inline(always)]
fn div255(v: u32) -> u32 {
    (v + 128 + ((v + 128) >> 8)) >> 8
}

/// Premultiplied src-over of device-space pixels at integer x,y (already
/// clipped to the target), through the current clip mask. Replaces tiny-skia's
/// generic pipeline, which was 4x slower for this plain composite.
pub fn blit_over(ctx: &mut Ctx, x: usize, y: usize, src: &[u8], sw: usize, sh: usize, op: f32) {
    let dwid = ctx.pm.width() as usize;
    let o = (op.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let mask = ctx.mask.as_ref().map(|m| m.data());
    let dst = ctx.pm.data_mut();
    for row in 0..sh {
        let s = &src[row * sw * 4..(row + 1) * sw * 4];
        let d0 = ((y + row) * dwid + x) * 4;
        let d = &mut dst[d0..d0 + sw * 4];
        match mask {
            None if o == 255 => {
                for (dp, sp) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
                    let ia = 255 - sp[3] as u32;
                    if ia == 0 {
                        dp.copy_from_slice(sp);
                        continue;
                    }
                    for k in 0..4 {
                        dp[k] = (sp[k] as u32 + div255(dp[k] as u32 * ia)).min(255) as u8;
                    }
                }
            }
            _ => {
                let mrow = mask.map(|m| &m[(y + row) * dwid + x..(y + row) * dwid + x + sw]);
                for (i, (dp, sp)) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)).enumerate() {
                    let c = match mrow { Some(m) => div255(m[i] as u32 * o), None => o };
                    if c == 0 {
                        continue;
                    }
                    if c == 255 && sp[3] == 255 {
                        dp.copy_from_slice(sp);
                        continue;
                    }
                    let ia = 255 - div255(sp[3] as u32 * c);
                    for k in 0..4 {
                        dp[k] = (div255(sp[k] as u32 * c) + div255(dp[k] as u32 * ia)).min(255) as u8;
                    }
                }
            }
        }
    }
}

fn svg_source(s: &Svg) -> Option<String> {
    s.svg.clone().or_else(|| s.src.as_ref().and_then(|p| std::fs::read_to_string(raster::resolve(p)).ok()))
}

fn draw_svg_markup(ctx: &mut Ctx, t: Transform, svg: &str, w: f32, h: f32, op: f32) {
    let s = raster::transform_scale(&t);
    let q = ((s * 10.0).ceil() / 10.0).max(0.1);
    let pw = (w * q).ceil() as u32;
    let ph = (h * q).ceil() as u32;
    match raster::svg_pixmap(svg, pw, ph) {
        Ok(pm) => {
            let pp = PixmapPaint { opacity: op, blend_mode: BlendMode::SourceOver, quality: FilterQuality::Bicubic };
            ctx.pm.draw_pixmap(0, 0, (*pm).as_ref(), &pp, t.pre_scale(w / pw as f32, h / ph as f32), ctx.mask.as_ref());
        }
        Err(e) => eprintln!("warn: svg: {e:#}"),
    }
}

fn paint_svg(ctx: &mut Ctx, t: Transform, s: &Svg, op: f32) {
    if let Some(svg) = svg_source(s) {
        draw_svg_markup(ctx, t, &svg, s.w, s.h, op);
    }
}

fn line_x(align: TextAlign, box_w: f32, line_w: f32) -> f32 {
    match align {
        TextAlign::Left => 0.0,
        TextAlign::Center => (box_w - line_w) / 2.0,
        TextAlign::Right => box_w - line_w,
    }
}

/// Unit index (letter / word / line) of every glyph, plus each unit's centre, for split text.
fn text_units(tx: &Text, laid: &Laid, box_w: f32) -> Option<(Vec<Vec<usize>>, Vec<(f32, f32)>)> {
    let split = tx.split.as_deref()?;
    let f = fonts();
    let mut idx = Vec::new();
    let mut bounds: Vec<(f32, f32, f32)> = Vec::new(); // x0, x1, baseline
    let mut unit: isize = -1;
    for (li, line) in laid.lines.iter().enumerate() {
        let lx = line_x(tx.align, box_w, line.width);
        let bl = laid.baseline(li);
        let mut prev_space = true;
        if split == "line" {
            unit += 1;
        }
        let mut row = Vec::new();
        for g in &line.glyphs {
            let visible = g.emoji.as_deref().is_some_and(|c| !c.trim().is_empty()) || f.outline(g.face, g.gid).is_some();
            match split {
                "word" if visible && prev_space => unit += 1,
                "char" | "letter" if visible => unit += 1,
                _ => {}
            }
            prev_space = !visible;
            let u = unit.max(0) as usize;
            row.push(u);
            if visible {
                let (x0, x1) = (lx + g.x, lx + g.x + g.adv);
                if bounds.len() <= u {
                    bounds.resize(u + 1, (f32::MAX, f32::MIN, bl));
                }
                let b = &mut bounds[u];
                *b = (b.0.min(x0), b.1.max(x1), bl);
            }
        }
        idx.push(row);
    }
    let centres = bounds.iter().map(|b| ((b.0 + b.1) / 2.0, b.2 - laid.size * 0.35)).collect();
    Some((idx, centres))
}

fn glyphs_into(ctx: &mut Ctx, t: Transform, tx: &Text, laid: &Laid, box_w: f32, op: f32, solid: Option<Color>) {
    let f = fonts();
    let base = parse_color(&tx.color);
    let span_colors: Vec<Option<Color>> = tx.spans.iter().map(|s| s.color.as_ref().map(|c| parse_color(c))).collect();
    let units = text_units(tx, laid, box_w);
    for (li, line) in laid.lines.iter().enumerate() {
        let lx = line_x(tx.align, box_w, line.width);
        let bl = laid.baseline(li);
        for (gi, g) in line.glyphs.iter().enumerate() {
            // Per-unit transform about the unit centre.
            let (mut ut, mut uop, mut ucol) = (t, op, None);
            if let Some((idx, centres)) = &units {
                let u = idx[li][gi];
                if let (Some(e), Some(&(cx, cy))) = (tx.each.get(u), centres.get(u)) {
                    if op * e.opacity <= 0.002 || e.scale.abs() < 1e-4 {
                        continue;
                    }
                    ut = t.pre_translate(cx + e.tx, cy + e.ty).pre_concat(Transform::from_rotate(e.rot)).pre_scale(e.scale, e.scale).pre_translate(-cx, -cy);
                    uop = op * e.opacity;
                    ucol = e.color.as_deref().map(parse_color);
                }
            }
            let face = &f.faces[g.face];
            if let Some(cluster) = &g.emoji {
                if solid.is_some() || cluster.trim().is_empty() {
                    continue;
                }
                let (a, d, _) = text::metrics(&face.face);
                let pad = 0.25 * laid.size;
                let asc = a * laid.size + pad;
                let w = g.adv.max(1.0) + 2.0 * pad;
                let h = (a + d) * laid.size + 2.0 * pad;
                let svg = raster::emoji_svg(cluster, laid.size, w, h, asc, pad);
                draw_svg_markup(ctx, ut.pre_translate(lx + g.x - pad, bl - asc), &svg, w, h, uop);
                continue;
            }
            let Some(path) = f.outline(g.face, g.gid) else { continue };
            let s = laid.size / face.upem;
            let local = Transform::from_translate(lx + g.x, bl - g.y_off).pre_scale(s, -s);
            if solid.is_none() && (tx.fill.is_some() || tx.stroke.is_some()) {
                // Glyph in the text block's px so a gradient spans the whole block.
                let Some(gp) = path.as_ref().clone().transform(local) else { continue };
                // Outline first, fill on top (CSS paint-order: stroke), so thick outlines don't eat the letters.
                if let Some(st) = &tx.stroke {
                    let stroke = resvg::tiny_skia::Stroke { width: st.w, line_join: resvg::tiny_skia::LineJoin::Round, ..Default::default() };
                    if let Some(o) = gp.stroke(&stroke, 1.0) {
                        ctx.pm.fill_path(&o, &raster::paint(Shader::SolidColor(with_alpha(parse_color(&st.color), uop))), FillRule::Winding, ut, ctx.mask.as_ref());
                    }
                }
                match (&tx.fill, ucol) {
                    (Some(fill), None) => raster::fill_paint(ctx.pm, &gp, fill, uop, ut, ctx.mask.as_ref()),
                    _ => {
                        let c = ucol.unwrap_or_else(|| g.color.and_then(|i| span_colors.get(i).copied().flatten()).unwrap_or(base));
                        ctx.pm.fill_path(&gp, &raster::paint(Shader::SolidColor(with_alpha(c, uop))), FillRule::Winding, ut, ctx.mask.as_ref());
                    }
                }
                continue;
            }
            let c = solid.or(ucol).unwrap_or_else(|| g.color.and_then(|i| span_colors.get(i).copied().flatten()).unwrap_or(base));
            ctx.pm.fill_path(&path, &raster::paint(Shader::SolidColor(with_alpha(c, uop))), FillRule::Winding, ut.pre_concat(local), ctx.mask.as_ref());
        }
    }
}

fn paint_text(ctx: &mut Ctx, t: Transform, tx: &Text, laid: &Laid, box_w: f32, op: f32) {
    if let Some(bg) = &tx.bg {
        let c = with_alpha(parse_color(&bg.fill), op);
        for (li, line) in laid.lines.iter().enumerate() {
            if line.glyphs.is_empty() {
                continue;
            }
            let lx = line_x(tx.align, box_w, line.width);
            let top = laid.baseline(li) - laid.asc - bg.pad[0];
            if let Some(p) = raster::rrect(lx - bg.pad[1], top, line.width + 2.0 * bg.pad[1], laid.asc + laid.desc + 2.0 * bg.pad[0], [bg.r; 4]) {
                ctx.pm.fill_path(&p, &raster::paint(Shader::SolidColor(c)), FillRule::Winding, t, ctx.mask.as_ref());
            }
        }
    }
    if let Some(sh) = &tx.shadow {
        let key = format!(
            "text:{}:{}:{}:{:?}:{}:{}:{}",
            laid.size,
            box_w,
            tx.weight,
            laid.lines.iter().map(|l| l.glyphs.iter().map(|g| g.gid as u32 * 7 + g.face as u32).sum::<u32>()).collect::<Vec<_>>(),
            sh.blur,
            sh.color,
            laid.lines.len()
        );
        let cached = raster::caches().shadows.read().unwrap().get(&key).cloned();
        let entry = cached.unwrap_or_else(|| {
            let m = (sh.blur * 1.5 + laid.size * 0.3).ceil();
            let pw = (box_w + 2.0 * m).ceil() as u32;
            let ph = (laid.height() + 2.0 * m).ceil() as u32;
            let pm = raster::blurred(pw, ph, sh.blur / 2.0, parse_color(&sh.color), |pm| {
                let mut c = Ctx { pm, mask: None, cam: None };
                glyphs_into(&mut c, Transform::from_translate(m, m), tx, laid, box_w, 1.0, Some(Color::WHITE));
            })
            .unwrap();
            let e = std::sync::Arc::new((pm, m));
            if tx.each.is_empty() {
                // Animated split text changes every frame: keep it out of the cache.
                raster::caches().shadows.write().unwrap().insert(key, e.clone());
            }
            e
        });
        let pp = PixmapPaint { opacity: op, blend_mode: BlendMode::SourceOver, quality: FilterQuality::Bilinear };
        ctx.pm.draw_pixmap(0, 0, entry.0.as_ref(), &pp, t.pre_translate(sh.dx - entry.1, sh.dy - entry.1), ctx.mask.as_ref());
    }
    glyphs_into(ctx, t, tx, laid, box_w, op, None);
}

/// A short name for a node in GR_PROF timings: a group's layer name, else its kind.
fn node_label(n: &Node) -> String {
    match n {
        Node::Group(g) => g.layer.clone().unwrap_or_else(|| "group".into()),
        Node::Box(_) => "box".into(),
        Node::Text(_) => "text".into(),
        Node::Image(_) => "image".into(),
        Node::Svg(_) => "svg".into(),
        Node::Video(_) => "video".into(),
        Node::Model(_) => "model".into(),
        Node::Rect(_) => "rect".into(),
        Node::Path(_) => "path".into(),
        Node::Particles(_) => "particles".into(),
        Node::Post(_) => "post".into(),
        Node::Camera(_) => "camera".into(),
        Node::Motion(_) => "motion".into(),
        Node::Use { .. } => "use".into(),
    }
}

/// Record a timing under `key` when GR_PROF is set.
pub fn prof(key: &str, since: std::time::Instant) {
    if dbg().prof {
        PROF.lock().unwrap().entry(key.to_string()).or_default().push(since.elapsed().as_secs_f64() * 1000.0);
    }
}
pub static PROF: std::sync::LazyLock<std::sync::Mutex<std::collections::BTreeMap<String, Vec<f64>>>> = std::sync::LazyLock::new(Default::default);

/// Frame `idx` drawn at `scale` (0 < scale <= 1) of the spec size, for fast previews.
/// Layout is unchanged; everything is drawn through one scale transform.
pub fn render_frame_scaled(spec: &Spec, scene: &Scene, idx: usize, scale: f32) -> Pixmap {
    render_nodes_scaled(spec, scene, &spec.frames[idx], scale)
}

/// Paint `nodes` (a frame, or part of one) at `scale` on the spec's background.
pub fn render_nodes_scaled(spec: &Spec, scene: &Scene, nodes: &[Node], scale: f32) -> Pixmap {
    let w = ((spec.width as f32 * scale).round() as u32).max(1);
    let h = ((spec.height as f32 * scale).round() as u32).max(1);
    let mut pm = Pixmap::new(w, h).unwrap();
    pm.fill(parse_color(&spec.background));
    let mut ctx = Ctx { pm: &mut pm, mask: None, cam: None };
    let t = Transform::from_scale(w as f32 / spec.width as f32, h as f32 / spec.height as f32);
    for n in nodes {
        scene.paint_root(n, &mut ctx, t, 1.0);
    }
    finish(spec, nodes, &mut pm, 0, scale);
    pm
}

/// Layout problems in one frame: text cut off by the canvas edge, text under the
/// TikTok/Reels/Shorts buttons and caption area (vertical video), and texts overlapping.
pub fn lint(spec: &Spec, scene: &Scene, idx: usize) -> Vec<String> {
    let (w, h) = (spec.width as f32, spec.height as f32);
    let mut boxes: Vec<(String, [f32; 4])> = vec![];
    fn walk<'a>(scene: &Scene<'a>, n: &'a Node, t: Transform, op: f32, out: &mut Vec<(String, [f32; 4])>) {
        let n = scene.resolve(n);
        match n {
            Node::Group(g) => {
                let op = op * g.fx.opacity;
                for c in &g.children {
                    walk(scene, c, group_t(t, g), op, out);
                }
            }
            Node::Motion(ss) => {
                if let Some(nodes) = ss.get(ss.len() / 2) {
                    for c in nodes {
                        walk(scene, c, t, op, out);
                    }
                }
            }
            Node::Text(tx) if op * tx.fx.opacity > 0.05 => {
                let l = scene.lay(n, tx.w, tx.w);
                let (x, y) = (tx.x - tx.anchor[0] * l.w + tx.fx.tx, tx.y - tx.anchor[1] * l.h + tx.fx.ty);
                let mut pts = [(x, y), (x + l.w, y), (x, y + l.h), (x + l.w, y + l.h)].map(|(a, b)| resvg::tiny_skia::Point::from_xy(a, b));
                t.map_points(&mut pts);
                let (x0, y0) = pts.iter().fold((f32::MAX, f32::MAX), |m, p| (m.0.min(p.x), m.1.min(p.y)));
                let (x1, y1) = pts.iter().fold((f32::MIN, f32::MIN), |m, p| (m.0.max(p.x), m.1.max(p.y)));
                let mut label: String = tx.text.clone().unwrap_or_else(|| tx.spans.iter().map(|s| s.text.as_str()).collect());
                if label.chars().count() > 30 {
                    label = label.chars().take(30).collect::<String>() + "...";
                }
                out.push((label, [x0, y0, x1, y1]));
            }
            _ => {}
        }
    }
    for n in &spec.frames[idx] {
        walk(scene, n, Transform::identity(), 1.0, &mut boxes);
    }
    let mut out = vec![];
    let vertical = h > w * 1.4;
    for (label, [x0, y0, x1, y1]) in &boxes {
        if *x0 < -1.0 || *y0 < -1.0 || *x1 > w + 1.0 || *y1 > h + 1.0 {
            out.push(format!("\"{label}\" goes past the edge of the frame ({:.0},{:.0} to {:.0},{:.0} on a {w:.0}x{h:.0} canvas)", x0, y0, x1, y1));
        } else if vertical && (*y1 > h * 0.83 || (*x1 > w * 0.87 && *y1 > h * 0.45)) {
            out.push(format!("\"{label}\" sits where TikTok/Reels/Shorts draw their caption and buttons (keep text above {:.0} px and left of {:.0} px in the lower half)", h * 0.83, w * 0.87));
        }
    }
    for i in 0..boxes.len() {
        for j in i + 1..boxes.len() {
            let (a, b) = (&boxes[i].1, &boxes[j].1);
            let ix = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
            let iy = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
            let small = ((a[2] - a[0]) * (a[3] - a[1])).min((b[2] - b[0]) * (b[3] - b[1])).max(1.0);
            if ix * iy > 0.15 * small {
                out.push(format!("\"{}\" overlaps \"{}\"", boxes[i].0, boxes[j].0));
            }
        }
    }
    out
}

pub fn render_frame(spec: &Spec, scene: &Scene, idx: usize) -> Pixmap {
    let fresh = || {
        let mut pm = Pixmap::new(spec.width, spec.height).unwrap();
        pm.fill(parse_color(&spec.background));
        pm
    };
    let (mut pm, done) = match &scene.prefix {
        Some(p) => p.start(idx, fresh, |pm, k| {
            let mut ctx = Ctx { pm, mask: None, cam: None };
            for n in &spec.frames[idx][..k] {
                scene.paint_root(n, &mut ctx, Transform::identity(), 1.0);
            }
        }),
        None => (fresh(), 0),
    };
    // The camera may sit in the cached prefix: take it from the frame, not from painting.
    let cam = spec.frames[idx].iter().find_map(|n| match n {
        Node::Camera(c) => Some(c.clone()),
        _ => None,
    });
    let mut ctx = Ctx { pm: &mut pm, mask: None, cam };
    let prof = dbg().prof;
    for (i, n) in spec.frames[idx].iter().enumerate().skip(done) {
        let t = std::time::Instant::now();
        scene.paint_root(n, &mut ctx, Transform::identity(), 1.0);
        if prof {
            let kind = match n { Node::Group(_) => "group", Node::Rect(_) => "rect", Node::Box(_) => "box", Node::Text(_) => "text", Node::Image(_) => "image", Node::Svg(_) => "svg", Node::Video(_) => "video", Node::Model(_) => "model", Node::Use { .. } => "use", Node::Camera(_) => "camera", Node::Particles(_) => "particles", Node::Post(_) => "post", Node::Path(_) => "path", Node::Motion(_) => "motion" };
            PROF.lock().unwrap().entry(format!("{i}:{kind}")).or_default().push(t.elapsed().as_secs_f64() * 1000.0);
        }
    }
    finish(spec, &spec.frames[idx], &mut pm, idx as u64, 1.0);
    pm
}

/// The frame's finishing pass: a `post` node in the frame, else `spec.post`.
pub fn finish(spec: &Spec, nodes: &[Node], pm: &mut Pixmap, seed: u64, scale: f32) {
    let find = |ns: &'_ [Node]| {
        ns.iter().rev().find_map(|n| match n {
            Node::Post(p) => Some(p.clone()),
            _ => None,
        })
    };
    let p = find(nodes).or_else(|| {
        nodes.iter().find_map(|n| match n {
            Node::Motion(ss) => ss.first().and_then(|s| find(s)),
            _ => None,
        })
    });
    let p = p.as_ref();
    if let Some(p) = p.or(spec.post.as_ref()) {
        let t0 = std::time::Instant::now();
        crate::fx::post(pm, p, seed, scale);
        prof("post", t0);
    }
}

#[cfg(test)]
mod camera_tests {
    use super::*;

    fn apply(t: Transform, x: f32, y: f32) -> (f32, f32) {
        let mut p = [resvg::tiny_skia::Point::from_xy(x, y)];
        t.map_points(&mut p);
        (p[0].x, p[0].y)
    }

    #[test]
    fn at_rest_layers_look_as_drawn() {
        let cam = Camera::default();
        for depth in [0.0, 500.0, 5000.0] {
            let (t, blur, fog) = camera_view(&cam, depth, 1080.0, 1920.0).unwrap();
            let (x, y) = apply(t, 100.0, 200.0);
            assert!((x - 100.0).abs() < 0.01 && (y - 200.0).abs() < 0.01, "depth {depth}: {x},{y}");
            assert_eq!((blur, fog), (0.0, 0.0));
        }
    }

    #[test]
    fn far_layers_pan_less_and_blur_and_fog_with_distance() {
        let cam = Camera { x: 100.0, aperture: 10.0, fog: 1.0, fog_color: Some("#888".into()), ..Default::default() };
        let near = camera_view(&cam, 0.0, 1000.0, 1000.0).unwrap();
        let far = camera_view(&cam, 4000.0, 1000.0, 1000.0).unwrap();
        let shift = |v: &(Transform, f32, f32)| 500.0 - apply(v.0, 500.0, 500.0).0;
        assert!((shift(&near) - 100.0).abs() < 0.01);
        assert!((shift(&far) - 20.0).abs() < 0.01); // 1000 / (1000 + 4000)
        assert!(far.1 > near.1 && far.2 > near.2);
        assert_eq!(near.1, 0.0); // in focus at depth 0
        // Dolly: past the camera is hidden.
        assert!(camera_view(&Camera { z: 2000.0, ..Default::default() }, 500.0, 10.0, 10.0).is_none());
    }
}

#[cfg(test)]
mod lint_tests {
    use super::*;

    #[test]
    fn flags_cut_off_unsafe_and_overlapping_text() {
        crate::text::load(&crate::default_fonts_dir()).unwrap();
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "width": 1080, "height": 1920, "fps": 30,
            "frames": [[
                { "t": "text", "text": "Way too wide for the frame here", "x": 900, "y": 200, "size": 90 },
                { "t": "text", "text": "Caption zone", "x": 100, "y": 1800, "size": 60 },
                { "t": "group", "tx": 0, "children": [
                    { "t": "text", "text": "Hello", "x": 100, "y": 800, "size": 80 },
                    { "t": "text", "text": "Hello", "x": 110, "y": 810, "size": 80 }
                ] },
                { "t": "text", "text": "Fine", "x": 100, "y": 400, "size": 60 }
            ]]
        }))
        .unwrap();
        let scene = Scene { defs: &spec.defs, w: spec.width, h: spec.height, prefix: None };
        let found = lint(&spec, &scene, 0);
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found.iter().any(|f| f.contains("past the edge")));
        assert!(found.iter().any(|f| f.contains("TikTok")));
        assert!(found.iter().any(|f| f.contains("overlaps")));
    }
}

