//! Stateless particle emitters. Each particle's birth, path, size and colour are
//! closed-form functions of the emitter `time` and a hash of (seed, index), so any
//! frame renders alone: scrubbing, seeking and parallel frame rendering all work.

use crate::raster::parse_color;
use crate::spec::Particles;
use resvg::tiny_skia::{
    Color, FillRule, GradientStop, LineCap, Mask, Paint, PathBuilder, Pixmap, Point, RadialGradient, Rect, SpreadMode, Stroke, Transform,
};

/// Hard cap on live particles per emitter (keeps a typo like rate: 1e6 from hanging a render).
const MAX_LIVE: usize = 20_000;

fn hash(seed: u32, i: u64, k: u32) -> f32 {
    let mut z = (seed as u64) << 40 ^ i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (k as u64).wrapping_mul(0xD1B5_4A32_D192_ED03);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z >> 40) as f32 / (1u64 << 24) as f32
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// One live particle at the emitter's current time.
pub struct Live {
    pub pos: [f32; 2],
    pub vel: [f32; 2],
    pub size: f32,
    pub color: Color,
    pub alpha: f32,
    pub rot: f32,
}

/// Every particle alive at `p.time`, oldest first.
pub fn simulate(p: &Particles) -> Vec<Live> {
    let t = p.time;
    let mut out = Vec::new();
    if t < 0.0 {
        return out;
    }
    let max_life = p.life[0].max(p.life[1]).max(0.001);
    let stops: Vec<Color> = if p.colors.is_empty() { vec![Color::WHITE] } else { p.colors.iter().map(|c| parse_color(c)).collect() };
    let mut push = |i: u64, birth: f32| {
        if out.len() >= MAX_LIVE {
            return;
        }
        let r = |k: u32| hash(p.seed, i, k);
        let life = lerp(p.life[0], p.life[1], r(0)).max(0.001);
        let age = t - birth;
        if age < 0.0 || age >= life {
            return;
        }
        let u = age / life;
        // Spawn point.
        let (sx, sy) = match p.shape.as_deref().unwrap_or("point") {
            "rect" => ((r(1) - 0.5) * p.w, (r(2) - 0.5) * p.h),
            "circle" => {
                let a = r(1) * std::f32::consts::TAU;
                let d = r(2).sqrt() * p.w / 2.0;
                (a.cos() * d, a.sin() * d)
            }
            "line" => {
                let a = p.angle.to_radians() - std::f32::consts::FRAC_PI_2;
                let d = (r(1) - 0.5) * p.w;
                (a.cos() * d, a.sin() * d)
            }
            _ => (0.0, 0.0),
        };
        // Launch velocity.
        let dir = (p.angle + (r(3) - 0.5) * p.spread).to_radians();
        let sp = lerp(p.speed[0], p.speed[1], r(4));
        let v0 = [dir.cos() * sp, dir.sin() * sp];
        let a = p.gravity;
        let k = p.drag.max(0.0);
        let (mut pos, mut vel) = ([0.0f32; 2], [0.0f32; 2]);
        for d in 0..2 {
            if k > 1e-4 {
                let term = a[d] / k;
                let e = (-k * age).exp();
                pos[d] = term * age + (v0[d] - term) * (1.0 - e) / k;
                vel[d] = (v0[d] - term) * e + term;
            } else {
                pos[d] = v0[d] * age + 0.5 * a[d] * age * age;
                vel[d] = v0[d] + a[d] * age;
            }
            pos[d] += p.wind[d] * age;
            vel[d] += p.wind[d];
        }
        if p.turbulence > 0.0 {
            let w = p.turbulence_freq * std::f32::consts::TAU;
            for d in 0..2 {
                let (ph1, ph2) = (r(10 + d as u32) * std::f32::consts::TAU, r(12 + d as u32) * std::f32::consts::TAU);
                // Starts at 0 so particles don't jump at birth.
                let off = ((w * age + ph1).sin() - ph1.sin()) + 0.5 * ((2.3 * w * age + ph2).sin() - ph2.sin());
                pos[d] += p.turbulence * off / 1.5;
                vel[d] += p.turbulence * w * ((w * age + ph1).cos() + 1.15 * (2.3 * w * age + ph2).cos()) / 1.5;
            }
        }
        let size0 = lerp(p.size[0], p.size[1], r(5));
        let size = size0 * lerp(1.0, p.size_end, u);
        let color = {
            let n = stops.len();
            if n == 1 {
                stops[0]
            } else {
                let f = u * (n - 1) as f32;
                let j = (f.floor() as usize).min(n - 2);
                let (c0, c1, s) = (stops[j], stops[j + 1], f - j as f32);
                Color::from_rgba(lerp(c0.red(), c1.red(), s), lerp(c0.green(), c1.green(), s), lerp(c0.blue(), c1.blue(), s), lerp(c0.alpha(), c1.alpha(), s)).unwrap_or(c0)
            }
        };
        let fin = if p.fade_in > 0.0 { (u / p.fade_in).min(1.0) } else { 1.0 };
        let fout = if p.fade_out > 0.0 { ((1.0 - u) / p.fade_out).min(1.0) } else { 1.0 };
        let rot = r(6) * 360.0 + lerp(p.spin[0], p.spin[1], r(7)) * age;
        out.push(Live { pos: [p.x + sx + pos[0], p.y + sy + pos[1]], vel, size, color, alpha: fin * fout, rot });
    };
    // Burst: all born at 0.
    for i in 0..p.burst.min(MAX_LIVE as u32) as u64 {
        push(i | 1 << 62, 0.0);
    }
    // Continuous: particle i is born at i / rate.
    if p.rate > 0.0 {
        let end = p.duration.map(|d| d.min(t)).unwrap_or(t);
        let last = (end * p.rate).floor() as i64;
        let first = (((t - max_life) * p.rate).floor() as i64).max(0).max(last - MAX_LIVE as i64);
        for i in first..=last {
            push(i as u64, i as f32 / p.rate);
        }
    }
    out
}

pub fn paint(p: &Particles, pm: &mut Pixmap, mask: Option<&Mask>, parent: Transform, opacity: f32) {
    let op = opacity * p.fx.opacity;
    if op <= 0.001 {
        return;
    }
    let t = parent
        .pre_translate(p.fx.tx, p.fx.ty)
        .pre_translate(p.x, p.y)
        .pre_concat(Transform::from_rotate(p.fx.rot))
        .pre_scale(p.fx.scale, p.fx.scale)
        .pre_translate(-p.x, -p.y);
    // Each particle blends on its own (fx.blend: "add" makes overlaps glow).
    let blend = crate::fx::blend_mode(p.fx.blend.as_deref());
    let sprite = p.sprite.as_deref().unwrap_or("dot");
    for l in simulate(p) {
        let a = l.alpha * op;
        if a <= 0.002 || l.size <= 0.05 {
            continue;
        }
        let c = Color::from_rgba(l.color.red(), l.color.green(), l.color.blue(), l.color.alpha() * a.min(1.0)).unwrap_or(Color::WHITE);
        let mut paint = Paint { anti_alias: true, blend_mode: blend, ..Paint::default() };
        let r = l.size / 2.0;
        match sprite {
            "square" => {
                let Some(rect) = Rect::from_xywh(-r, -r, l.size, l.size) else { continue };
                paint.set_color(c);
                let tt = t.pre_translate(l.pos[0], l.pos[1]).pre_concat(Transform::from_rotate(l.rot));
                pm.fill_rect(rect, &paint, tt, mask);
            }
            "spark" => {
                let mut pb = PathBuilder::new();
                pb.move_to(l.pos[0], l.pos[1]);
                pb.line_to(l.pos[0] - l.vel[0] * p.streak, l.pos[1] - l.vel[1] * p.streak);
                let Some(path) = pb.finish() else { continue };
                paint.set_color(c);
                let stroke = Stroke { width: l.size, line_cap: LineCap::Round, ..Stroke::default() };
                pm.stroke_path(&path, &paint, &stroke, t, mask);
            }
            "soft" => {
                let Some(path) = PathBuilder::from_circle(l.pos[0], l.pos[1], r) else { continue };
                let mut edge = c;
                edge.set_alpha(0.0);
                let mut mid = c;
                mid.set_alpha(c.alpha() * 0.35);
                let center = Point::from_xy(l.pos[0], l.pos[1]);
                let Some(sh) = RadialGradient::new(center, center, r, vec![GradientStop::new(0.0, c), GradientStop::new(0.35, mid), GradientStop::new(1.0, edge)], SpreadMode::Pad, Transform::identity()) else { continue };
                paint.shader = sh;
                pm.fill_path(&path, &paint, FillRule::Winding, t, mask);
            }
            _ => {
                let Some(path) = PathBuilder::from_circle(l.pos[0], l.pos[1], r) else { continue };
                paint.set_color(c);
                pm.fill_path(&path, &paint, FillRule::Winding, t, mask);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emitter(json: &str) -> Particles {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn same_time_same_particles_and_counts_follow_rate_and_life() {
        let p = emitter(r#"{"time": 3, "rate": 10, "life": [1, 1], "speed": [50, 100], "seed": 7}"#);
        let a = simulate(&p);
        let b = simulate(&p);
        assert_eq!(a.len(), 10); // born in (2, 3]
        assert!(a.iter().zip(&b).all(|(x, y)| x.pos == y.pos));
        let burst = emitter(r#"{"time": 0.5, "burst": 40, "life": [1, 1]}"#);
        assert_eq!(simulate(&burst).len(), 40);
        assert_eq!(simulate(&emitter(r#"{"time": 2, "burst": 40, "life": [1, 1]}"#)).len(), 0);
    }

    #[test]
    fn gravity_and_drag_are_physical() {
        // One particle, no launch speed: falls 0.5 * g * t^2.
        let p = emitter(r#"{"time": 1, "burst": 1, "life": [5, 5], "gravity": [0, 100]}"#);
        let l = &simulate(&p)[0];
        assert!((l.pos[1] - 50.0).abs() < 1e-3 && (l.vel[1] - 100.0).abs() < 1e-3);
        // With drag it approaches terminal velocity g / k.
        let p = emitter(r#"{"time": 20, "burst": 1, "life": [50, 50], "gravity": [0, 100], "drag": 2}"#);
        assert!((simulate(&p)[0].vel[1] - 50.0).abs() < 0.01);
    }
}
