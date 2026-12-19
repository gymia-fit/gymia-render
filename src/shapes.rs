//! Native vector paths: SVG path data (arcs included) filled and stroked with tiny-skia,
//! with dashes and trim (draw-on) computed from the outline's length.

use crate::raster;
use crate::spec::PathNode;
use resvg::tiny_skia::{LineCap, LineJoin, Mask, Path, PathBuilder, PathSegment, Pixmap, Point, Stroke, StrokeDash, Transform};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

/// Parse SVG path data (cached: scenes resend the same `d` every frame).
pub fn parse(d: &str) -> Option<Arc<Path>> {
    static CACHE: OnceLock<RwLock<HashMap<String, Option<Arc<Path>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(p) = cache.read().unwrap().get(d) {
        return p.clone();
    }
    let mut pb = PathBuilder::new();
    for seg in svgtypes::SimplifyingPathParser::from(d) {
        let Ok(seg) = seg else { break };
        use svgtypes::SimplePathSegment as S;
        match seg {
            S::MoveTo { x, y } => pb.move_to(x as f32, y as f32),
            S::LineTo { x, y } => pb.line_to(x as f32, y as f32),
            S::Quadratic { x1, y1, x, y } => pb.quad_to(x1 as f32, y1 as f32, x as f32, y as f32),
            S::CurveTo { x1, y1, x2, y2, x, y } => pb.cubic_to(x1 as f32, y1 as f32, x2 as f32, y2 as f32, x as f32, y as f32),
            S::ClosePath => pb.close(),
        }
    }
    let p = pb.finish().map(Arc::new);
    let mut w = cache.write().unwrap();
    if w.len() > 4096 {
        w.clear();
    }
    w.insert(d.to_string(), p.clone());
    p
}

/// Outline length in px (curves flattened).
pub fn length(path: &Path) -> f32 {
    let (mut len, mut cur, mut start) = (0.0, Point::zero(), Point::zero());
    let dist = |a: Point, b: Point| ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt();
    for seg in path.segments() {
        match seg {
            PathSegment::MoveTo(p) => {
                cur = p;
                start = p;
            }
            PathSegment::LineTo(p) => {
                len += dist(cur, p);
                cur = p;
            }
            PathSegment::QuadTo(c, p) => {
                let mut prev = cur;
                for i in 1..=16 {
                    let t = i as f32 / 16.0;
                    let u = 1.0 - t;
                    let q = Point::from_xy(u * u * cur.x + 2.0 * u * t * c.x + t * t * p.x, u * u * cur.y + 2.0 * u * t * c.y + t * t * p.y);
                    len += dist(prev, q);
                    prev = q;
                }
                cur = p;
            }
            PathSegment::CubicTo(c1, c2, p) => {
                let mut prev = cur;
                for i in 1..=24 {
                    let t = i as f32 / 24.0;
                    let u = 1.0 - t;
                    let q = Point::from_xy(
                        u * u * u * cur.x + 3.0 * u * u * t * c1.x + 3.0 * u * t * t * c2.x + t * t * t * p.x,
                        u * u * u * cur.y + 3.0 * u * u * t * c1.y + 3.0 * u * t * t * c2.y + t * t * t * p.y,
                    );
                    len += dist(prev, q);
                    prev = q;
                }
                cur = p;
            }
            PathSegment::Close => {
                len += dist(cur, start);
                cur = start;
            }
        }
    }
    len
}

/// The part of `path` between fractions `a` and `b` of its length, shifted by `offset`
/// (wraps around). None = nothing visible.
pub fn trim(path: &Path, a: f32, b: f32, offset: f32) -> Option<Path> {
    let (a, b) = (a.min(b), a.max(b));
    let span = (b - a).min(1.0);
    if span >= 0.9999 {
        return Some(path.clone());
    }
    if span <= 0.0001 {
        return None;
    }
    let len = length(path);
    if len <= 0.0 {
        return None;
    }
    let start = (a + offset).rem_euclid(1.0) * len;
    let dash = StrokeDash::new(vec![span * len, (1.0 - span) * len], len - start)?;
    path.dash(&dash, 1.0)
}

pub fn paint(n: &PathNode, pm: &mut Pixmap, mask: Option<&Mask>, parent: Transform, opacity: f32) {
    let op = opacity * n.fx.opacity;
    if op <= 0.001 {
        return;
    }
    let Some(path) = parse(&n.d) else { return };
    let b = path.bounds();
    let (px, py) = (b.left() + n.fx.origin[0] * b.width(), b.top() + n.fx.origin[1] * b.height());
    let t = parent
        .pre_translate(n.x + n.fx.tx, n.y + n.fx.ty)
        .pre_translate(px, py)
        .pre_concat(Transform::from_rotate(n.fx.rot))
        .pre_scale(n.fx.scale, n.fx.scale)
        .pre_translate(-px, -py);
    if let Some(f) = &n.fill {
        raster::fill_paint(pm, &path, f, op, t, mask);
    }
    let Some(s) = &n.stroke else { return };
    let mut outline: Path = (*path).clone();
    if let Some(tr) = &n.trim {
        let (a, bb, o) = (tr.first().copied().unwrap_or(0.0), tr.get(1).copied().unwrap_or(1.0), tr.get(2).copied().unwrap_or(0.0));
        match trim(&outline, a, bb, o) {
            Some(p) => outline = p,
            None => return,
        }
    }
    if s.dash.len() >= 2 && s.dash.iter().all(|d| *d >= 0.0) && s.dash.iter().any(|d| *d > 0.0) {
        let mut arr = s.dash.clone();
        if arr.len() % 2 == 1 {
            arr.extend(s.dash.clone());
        }
        if let Some(d) = StrokeDash::new(arr, s.dash_offset).and_then(|d| outline.dash(&d, 1.0)) {
            outline = d;
        }
    }
    let stroke = Stroke {
        width: s.w,
        line_cap: match s.cap.as_deref() {
            Some("round") => LineCap::Round,
            Some("square") => LineCap::Square,
            _ => LineCap::Butt,
        },
        line_join: match s.join.as_deref() {
            Some("round") => LineJoin::Round,
            Some("bevel") => LineJoin::Bevel,
            _ => LineJoin::Miter,
        },
        ..Stroke::default()
    };
    let res = (t.sx * t.sx + t.ky * t.ky).sqrt().max(0.1);
    if let Some(o) = outline.stroke(&stroke, res) {
        raster::fill_paint(pm, &o, &s.color, op, t, mask);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arcs_measures_and_trims() {
        let sq = parse("M0 0 H100 V100 H0 Z").unwrap();
        assert!((length(&sq) - 400.0).abs() < 0.01);
        let circle = parse("M100 50 A50 50 0 1 1 0 50 A50 50 0 1 1 100 50 Z").unwrap();
        assert!((length(&circle) - std::f32::consts::PI * 100.0).abs() < 1.0);
        let half = trim(&sq, 0.0, 0.5, 0.0).unwrap();
        assert!((length(&half) - 200.0).abs() < 0.5);
        assert!(trim(&sq, 0.3, 0.3, 0.0).is_none());
    }
}
