// gymia-render animation helpers. Plain ES module, no dependencies.
//   import { interpolate, spring, ease, splitIn, transition } from "./gymia/anim.mjs";   (studio projects)
//   import { ... } from "../ts/anim.mjs";                                                (repo examples)
// Every helper is a pure function of time (ms), so frames can be computed in any order.

// ---------- numbers ----------
export const clamp = (x, a = 0, b = 1) => Math.min(b, Math.max(a, x));
export const lerp = (a, b, t) => a + (b - a) * t;
/** Map x from [a, b] to [c, d] (clamped). */
export const mapRange = (x, a, b, c = 0, d = 1) => lerp(c, d, clamp((x - a) / (b - a || 1)));
/** 0..1 progress of `ms` through [start, start + dur], eased. */
export const progress = (ms, start, dur, e = ease.linear) => e(clamp((ms - start) / (dur || 1)));

// ---------- easing ----------
const bounceOut = (t) => {
  const n = 7.5625, d = 2.75;
  if (t < 1 / d) return n * t * t;
  if (t < 2 / d) return n * (t -= 1.5 / d) * t + 0.75;
  if (t < 2.5 / d) return n * (t -= 2.25 / d) * t + 0.9375;
  return n * (t -= 2.625 / d) * t + 0.984375;
};
export const ease = {
  linear: (t) => t,
  in: (t) => t * t * t,
  out: (t) => 1 - (1 - t) ** 3,
  inOut: (t) => (t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2),
  quartOut: (t) => 1 - (1 - t) ** 4,
  expoOut: (t) => (t >= 1 ? 1 : 1 - 2 ** (-10 * t)),
  expoInOut: (t) => (t <= 0 ? 0 : t >= 1 ? 1 : t < 0.5 ? 2 ** (20 * t - 10) / 2 : (2 - 2 ** (-20 * t + 10)) / 2),
  backOut: (t) => 1 + 2.70158 * (t - 1) ** 3 + 1.70158 * (t - 1) ** 2,
  backIn: (t) => 2.70158 * t * t * t - 1.70158 * t * t,
  elasticOut: (t) => (t <= 0 ? 0 : t >= 1 ? 1 : 2 ** (-10 * t) * Math.sin((t * 10 - 0.75) * ((2 * Math.PI) / 3)) + 1),
  bounceOut,
  /** CSS cubic-bezier(x1, y1, x2, y2). */
  bezier: (x1, y1, x2, y2) => (x) => {
    const bx = (t) => 3 * x1 * t * (1 - t) ** 2 + 3 * x2 * t * t * (1 - t) + t ** 3;
    const by = (t) => 3 * y1 * t * (1 - t) ** 2 + 3 * y2 * t * t * (1 - t) + t ** 3;
    let lo = 0, hi = 1;
    for (let i = 0; i < 30; i++) { const m = (lo + hi) / 2; if (bx(m) < x) lo = m; else hi = m; }
    return by((lo + hi) / 2);
  },
};

/** Physical spring from `from` to `to`, value at `ms` after it starts. Like Remotion/Framer:
 *  stiffness 100-400, damping 10-30 (lower = more bounce), mass 1. */
export function spring(ms, { from = 0, to = 1, stiffness = 170, damping = 26, mass = 1, velocity = 0 } = {}) {
  if (ms <= 0) return from;
  const t = ms / 1000, w0 = Math.sqrt(stiffness / mass), zeta = damping / (2 * Math.sqrt(stiffness * mass));
  const x0 = from - to, v0 = velocity;
  let x;
  if (zeta < 1) {
    const wd = w0 * Math.sqrt(1 - zeta * zeta);
    x = Math.exp(-zeta * w0 * t) * (x0 * Math.cos(wd * t) + ((v0 + zeta * w0 * x0) / wd) * Math.sin(wd * t));
  } else if (zeta === 1) {
    x = Math.exp(-w0 * t) * (x0 + (v0 + w0 * x0) * t);
  } else {
    const r1 = -w0 * (zeta - Math.sqrt(zeta * zeta - 1)), r2 = -w0 * (zeta + Math.sqrt(zeta * zeta - 1));
    const c2 = (v0 - r1 * x0) / (r2 - r1), c1 = x0 - c2;
    x = c1 * Math.exp(r1 * t) + c2 * Math.exp(r2 * t);
  }
  return to + x;
}

/** Piecewise interpolation: interpolate(ms, [0, 500, 1000], [0, 1, 0.5], { ease }). Numbers or colours. */
export function interpolate(x, input, output, { ease: e = ease.linear, clamp: c = true } = {}) {
  let i = 1;
  while (i < input.length - 1 && x > input[i]) i++;
  let t = (x - input[i - 1]) / (input[i] - input[i - 1] || 1);
  if (c) t = clamp(t);
  t = e(t);
  const a = output[i - 1], b = output[i];
  return typeof a === "string" ? mixColor(a, b, t) : lerp(a, b, t);
}

/** Start time of item i in a stagger: start + i * each. */
export const stagger = (i, each = 60, start = 0) => start + i * each;

// ---------- colour ----------
const hex = (c) => {
  let h = c.replace("#", "");
  if (h.length <= 4) h = [...h].map((x) => x + x).join("");
  return [0, 2, 4, 6].map((i) => (i < h.length ? parseInt(h.slice(i, i + 2), 16) : 255));
};
/** Mix two #hex colours. */
export function mixColor(a, b, t) {
  const A = hex(a), B = hex(b);
  const m = A.map((v, i) => Math.round(lerp(v, B[i], clamp(t))));
  return "#" + m.map((v) => v.toString(16).padStart(2, "0")).join("");
}

// ---------- randomness ----------
/** Seeded random generator: const r = rng(7); r() -> 0..1. */
export function rng(seed = 1) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const hash = (i, s) => { let h = Math.imul(i ^ (s * 374761393), 668265263); h = Math.imul(h ^ (h >>> 13), 1274126177); return ((h ^ (h >>> 16)) >>> 0) / 4294967296; };
/** Smooth 1D noise 0..1 (wobble, flicker, handheld camera): noise(ms / 1000 * freq, seed). */
export function noise(x, seed = 0) {
  const i = Math.floor(x), f = x - i, s = f * f * (3 - 2 * f);
  return lerp(hash(i, seed), hash(i + 1, seed), s);
}
/** Handheld camera shake offsets {x, y, rot} at `ms`. */
export const shake = (ms, amount = 6, freq = 2, seed = 1) => ({
  x: (noise((ms / 1000) * freq, seed) - 0.5) * 2 * amount,
  y: (noise((ms / 1000) * freq, seed + 7) - 0.5) * 2 * amount,
  rot: (noise((ms / 1000) * freq * 0.7, seed + 13) - 0.5) * amount * 0.15,
});

// ---------- kinetic type ----------
/** `each` array for a split text node: units animate in one after another.
 *  text node: { t: "text", text, split: "char", each: splitIn(ms, text.length, { start: 200 }) } */
export function splitIn(ms, count, { start = 0, each = 40, dur = 500, from = { ty: 40, opacity: 0 }, e = ease.out, order = "forward" } = {}) {
  return Array.from({ length: count }, (_, i) => {
    const k = order === "reverse" ? count - 1 - i : order === "center" ? Math.abs(i - (count - 1) / 2) : order === "random" ? Math.floor(hash(i, 3) * count) : i;
    const p = e(clamp((ms - start - k * each) / dur));
    return {
      tx: (from.tx ?? 0) * (1 - p), ty: (from.ty ?? 0) * (1 - p), rot: (from.rot ?? 0) * (1 - p),
      scale: lerp(from.scale ?? 1, 1, p), opacity: lerp(from.opacity ?? 1, 1, p),
    };
  });
}
/** Same, units leaving. */
export function splitOut(ms, count, { start = 0, each = 30, dur = 400, to = { ty: -30, opacity: 0 }, e = ease.in } = {}) {
  return Array.from({ length: count }, (_, i) => {
    const p = e(clamp((ms - start - i * each) / dur));
    return { tx: (to.tx ?? 0) * p, ty: (to.ty ?? 0) * p, rot: (to.rot ?? 0) * p, scale: lerp(1, to.scale ?? 1, p), opacity: lerp(1, to.opacity ?? 1, p) };
  });
}
/** Count letters / words the way the renderer splits (whitespace is not a unit). */
export const unitCount = (text, split = "char") =>
  split === "word" ? text.trim().split(/\s+/).filter(Boolean).length : split === "line" ? text.split("\n").length : [...text.replace(/\s/g, "")].length;

/** Word-by-word captions with the spoken word highlighted and popped.
 *  words: [{ text, startMs, endMs }] (e.g. from a transcript). Shows the current line of `perLine` words. */
export function captions(words, ms, { x = 540, y = 1500, w = 1000, size = 68, color = "#ffffff", highlight = "#ffd54a", perLine = 4, weight = 800, stroke = { w: 10, color: "#000000" } } = {}) {
  if (!words.length) return [];
  let cur = words.findIndex((wd) => ms >= wd.startMs && ms < wd.endMs);
  if (cur < 0) cur = words.findIndex((wd) => wd.startMs > ms) - 1;
  if (cur < 0) return [];
  const first = Math.floor(cur / perLine) * perLine;
  const line = words.slice(first, first + perLine);
  if (ms > line[line.length - 1].endMs + 400) return [];
  const text = line.map((wd) => wd.text).join(" ");
  const each = line.map((wd, i) => {
    const p = clamp((ms - wd.startMs) / 120);
    const active = first + i === cur;
    return { scale: active ? lerp(1.0, 1.12, Math.sin(Math.PI * p)) + 0.04 : 1, ty: active ? -6 : 0, color: active ? highlight : undefined, opacity: ms >= wd.startMs - 60 ? 1 : 0.85 };
  });
  return [{ t: "text", text, x, y, w, anchor: [0.5, 0.5], align: "center", size, weight, color, split: "word", each, stroke, upper: true }];
}

// ---------- audio ----------
/** Read `gymia-render analyze song.mp3` output once: const music = audioData(json). */
export function audioData(json) {
  const fps = json.fps;
  return {
    bpm: json.bpm,
    beatsMs: json.beatsMs,
    /** { rms, bands[8], bass, beat } at ms; `beat` is 1 on a beat and decays to 0 over `decayMs`. */
    at(ms, decayMs = 250) {
      const f = clamp(Math.round((ms / 1000) * fps), 0, json.rms.length - 1);
      let last = -Infinity;
      for (const b of json.beatsMs) { if (b <= ms) last = b; else break; }
      const bands = json.bands[f] || [0, 0, 0, 0, 0, 0, 0, 0];
      return { rms: json.rms[f] || 0, bands, bass: (bands[0] + bands[1]) / 2, beat: Math.exp(-(ms - last) / (decayMs / 3)) };
    },
  };
}

// ---------- shapes ----------
const NUM = /-?\d*\.?\d+(?:e-?\d+)?/gi;
/** Morph between two SVG paths with the same commands (e.g. both made by the same function). */
export function morph(dA, dB, t) {
  const a = dA.match(NUM) || [], b = dB.match(NUM) || [];
  if (a.length !== b.length) return t < 0.5 ? dA : dB;
  let i = 0;
  return dA.replace(NUM, () => { const v = lerp(+a[i], +b[i], t); i++; return (Math.round(v * 100) / 100).toString(); });
}
/** Closed polygon path through points [[x, y], ...]; give two shapes the same point count to morph them. */
export const polygon = (pts) => "M" + pts.map((p) => p.map((v) => Math.round(v * 100) / 100).join(" ")).join(" L") + " Z";
/** n points on a regular shape (star when inner < 1) centred at cx, cy: morph circles ↔ stars ↔ polygons. */
export function shapePoints(n, cx, cy, r, { inner = 1, sides = n, rot = -90 } = {}) {
  return Array.from({ length: n }, (_, i) => {
    const a = ((rot + (360 * i) / n) * Math.PI) / 180;
    const rr = sides < n ? r * (Math.cos(Math.PI / sides) / Math.cos(((((a * 180) / Math.PI - rot) % (360 / sides)) - 180 / sides) * Math.PI / 180)) : i % 2 && inner < 1 ? r * inner : r;
    return [cx + Math.cos(a) * rr, cy + Math.sin(a) * rr];
  });
}

// ---------- transitions ----------
/** Transition between two node lists `a` (outgoing) and `b` (incoming) at progress p (0..1).
 *  kinds: crossfade, wipe, slide, push, zoom, whip, iris, glitch, blur. Returns a node list. */
export function transition(kind, p, a, b, { w = 1080, h = 1920, dir = "left", e = ease.inOut } = {}) {
  const q = e(clamp(p));
  const g = (children, extra = {}) => ({ t: "group", children, ...extra });
  const sx = dir === "left" ? -1 : dir === "right" ? 1 : 0, sy = dir === "up" ? -1 : dir === "down" ? 1 : 0;
  switch (kind) {
    case "wipe": {
      const x = sx ? (sx < 0 ? w * (1 - q) : 0) : 0, y = sy ? (sy < 0 ? h * (1 - q) : 0) : 0;
      const ww = sx ? w * q : w, hh = sy ? h * q : h;
      return [g(a), g(b, { mask: { t: "rect", x, y, w: ww, h: hh, fill: "#fff" }, maskFeather: 40 })];
    }
    case "slide":
      return [g(a), g(b, { tx: -sx * w * (1 - q), ty: -sy * h * (1 - q) })];
    case "push":
      return [g(a, { tx: sx * w * q, ty: sy * h * q }), g(b, { tx: -sx * w * (1 - q), ty: -sy * h * (1 - q) })];
    case "zoom":
      return [
        g(a, { ox: w / 2, oy: h / 2, scale: 1 + q * 0.6, opacity: 1 - q, effects: [{ blur: 30 * q }] }),
        g(b, { ox: w / 2, oy: h / 2, scale: 0.7 + 0.3 * q, opacity: q, effects: [{ blur: 30 * (1 - q) }] }),
      ];
    case "whip": {
      const blur = 60 * Math.sin(Math.PI * q);
      return q < 0.5
        ? [g(a, { tx: sx * w * q * 1.2, effects: [{ blur }] })]
        : [g(b, { tx: -sx * w * (1 - q) * 1.2, effects: [{ blur }] })];
    }
    case "iris": {
      const r = Math.hypot(w, h) / 2 * q;
      const d = `M ${w / 2 - r} ${h / 2} A ${r} ${r} 0 1 0 ${w / 2 + r} ${h / 2} A ${r} ${r} 0 1 0 ${w / 2 - r} ${h / 2} Z`;
      return [g(a), g(b, { mask: { t: "path", d, fill: "#fff" }, maskFeather: 8 })];
    }
    case "glitch": {
      const on = q < 0.5 ? a : b, k = Math.sin(Math.PI * q);
      const r = rng(Math.floor(q * 24) + 1);
      const slices = Array.from({ length: 6 }, (_, i) => {
        const y = r() * h, hh = 20 + r() * 140;
        return g(on, { clip: { x: 0, y, w, h: hh }, tx: (r() - 0.5) * 160 * k });
      });
      return [g(on, { effects: [{ hue: 60 * k * (r() - 0.5) }] }), ...slices];
    }
    case "blur":
      return [g(a, { opacity: 1 - q, effects: [{ blur: 40 * q }] }), g(b, { opacity: q, effects: [{ blur: 40 * (1 - q) }] })];
    default:
      return [g(a), g(b, { opacity: q })];
  }
}

// ---------- motion blur ----------
/** Build frames with motion blur: frameFn(ms) is called `samples` times per output frame across
 *  the shutter (0.5 = 180° film shutter). Spread the result into the spec: { ...spec, ...motionBlurFrames(...) } */
export function motionBlurFrames(frameFn, { fps = 30, totalMs, samples = 8, shutter = 0.5 }) {
  const n = Math.ceil((totalMs / 1000) * fps), frames = [];
  for (let f = 0; f < n; f++) {
    for (let s = 0; s < samples; s++) {
      const off = samples > 1 ? (s / (samples - 1) - 0.5) * shutter : 0;
      frames.push(frameFn(((f + off) / fps) * 1000));
    }
  }
  return { frames, motionBlur: { samples } };
}

// ---------- presets ----------
/** Lower third: accent bar wipes in, title and subtitle rise in, then it all leaves at outMs. */
export function lowerThird(ms, { title, subtitle = "", x = 80, y = 1500, accent = "#8b6cff", inMs = 0, outMs = Infinity, font = "" } = {}) {
  const pin = progress(ms, inMs, 500, ease.expoOut), pout = progress(ms, outMs, 400, ease.in);
  if (pin <= 0 || pout >= 1) return [];
  const o = 1 - pout;
  return [
    { t: "rect", x, y, w: 10, h: 150 * pin, r: 5, fill: accent, opacity: o },
    { t: "text", text: title, family: font, x: x + 36, y, size: 64, weight: 800, color: "#fff", opacity: o, split: "char", each: splitIn(ms, unitCount(title), { start: inMs + 100, each: 18, dur: 380 }) },
    { t: "text", text: subtitle, family: font, x: x + 36, y: y + 84, size: 38, weight: 500, color: "#ffffffb0", opacity: o * progress(ms, inMs + 300, 400, ease.out) },
  ];
}
/** Number counting up to `value` between startMs and startMs + dur. */
export const countUp = (ms, value, { startMs = 0, dur = 1200, decimals = 0 } = {}) =>
  (value * ease.expoOut(clamp((ms - startMs) / dur))).toFixed(decimals);
/** Thin progress bar along the bottom (for the whole video). */
export const progressBar = (ms, totalMs, { w = 1080, h = 1920, color = "#ffffff", height = 8 } = {}) =>
  ({ t: "rect", x: 0, y: h - height, w: w * clamp(ms / totalMs), h: height, fill: color });
/** A stroke that draws itself on: path node with trim animated 0 -> 1. */
export const drawOn = (ms, d, { startMs = 0, dur = 900, w = 8, color = "#fff", e = ease.inOut } = {}) =>
  ({ t: "path", d, stroke: { w, color, cap: "round", join: "round" }, trim: [0, e(clamp((ms - startMs) / dur))] });
