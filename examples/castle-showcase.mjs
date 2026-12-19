// A 12 s, 1080x1920 castle showcase. The castle is modelled in Sculta
// (examples/3d/castle.sculta, 25 parts) and every part is animated here.
//   gymia-render studio examples                       live preview
//   node examples/castle-showcase.mjs && gymia-render examples/castle-showcase.json -o castle.mp4
//
//   0.0 s  The rock rises, walls and towers grow out of it, roofs drop in and land.
//   4.0 s  The sun sets: sky, light colour and shadows follow it; windows light up.
//   7.6 s  Night: stars, moon, the camera pushes in on the gate, fireworks.
//  10.4 s  Pull back to the end card.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const W = 1080, H = 1920, FPS = 30, TOTAL_MS = 12000;
const CX = W / 2;
const VIOLET = "#8b6cff", LILAC = "#c9b8ff";

// ---------- math ----------
const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const mix = (a, b, t) => a + (b - a) * t;
const at = (ms, start, dur) => clamp((ms - start) / dur);
const easeOut = (t) => 1 - Math.pow(1 - clamp(t), 3);
const easeIn = (t) => Math.pow(clamp(t), 3);
const easeInOut = (t) => { t = clamp(t); return t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2; };
const backOut = (t) => { const c = 1.7, x = clamp(t) - 1; return 1 + (c + 1) * x ** 3 + c * x ** 2; };
/** Falls from above and bounces twice on landing (1 = landed). */
const drop = (t) => {
  t = clamp(t);
  if (t < 0.6) return (t / 0.6) ** 2;
  if (t < 0.85) { const u = (t - 0.725) / 0.125; return 1 - 0.12 * (1 - u * u); }
  const u = (t - 0.925) / 0.075; return 1 - 0.03 * (1 - u * u);
};
function rng(seed) {
  return () => {
    seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const hex = (h) => { const n = parseInt(h.slice(1), 16); return [(n >> 16) & 255, (n >> 8) & 255, n & 255]; };
const toHex = (c) => "#" + c.map((v) => Math.round(clamp(v, 0, 255)).toString(16).padStart(2, "0")).join("");
const mixColor = (a, b, t) => { const x = hex(a), y = hex(b); return toHex(x.map((v, i) => mix(v, y[i], clamp(t)))); };
const rgba = (h, a) => { const [r, g, b] = hex(h); return `rgba(${r},${g},${b},${clamp(a).toFixed(3)})`; };
/** Piecewise colour keyframes: [[t, "#hex"], ...] sampled at t. */
const keyColor = (keys, t) => {
  if (t <= keys[0][0]) return keys[0][1];
  for (let i = 1; i < keys.length; i++) if (t <= keys[i][0]) return mixColor(keys[i - 1][1], keys[i][1], (t - keys[i - 1][0]) / (keys[i][0] - keys[i - 1][0]));
  return keys[keys.length - 1][1];
};
const circle = (x, y, r, fill, extra = {}) => ({ t: "rect", x: x - r, y: y - r, w: 2 * r, h: 2 * r, r, fill, ...extra });
const glowDot = (x, y, r, color, a = 1) => circle(x, y, r, { kind: "radial", cx: r, cy: r, r, stops: [[0, rgba(color, a)], [0.4, rgba(color, a * 0.35)], [1, rgba(color, 0)]] });

// ---------- timeline ----------
const DUSK = 4000, NIGHT = 7600, PUSH = 8000, PULL = 10400;
/** 0 = noon, 1 = night. */
const nightness = (ms) => easeInOut(at(ms, DUSK, NIGHT - DUSK));

// ---------- the build ----------
// Offsets are in model units, Y up. Every entry: when it starts and how it arrives.
const RISE = (start, dur, depth) => (ms) => ({ offset: [0, -depth * (1 - easeOut(at(ms, start, dur))), 0], hidden: ms < start });
const DROP = (start, dur, h, spin = 0) => (ms) => {
  const p = drop(at(ms, start, dur));
  return { offset: [0, h * (1 - p), 0], rot: [0, spin * (1 - easeOut(at(ms, start, dur))), 0], hidden: ms < start };
};
const POP = (start, dur, depth) => (ms) => ({ offset: [0, -depth * (1 - backOut(at(ms, start, dur))), 0], hidden: ms < start });

const ROOF_LAND = [2050, 2200, 2350, 2500].map((s) => s + 0.6 * 600);
const BUILD = {
  rock: RISE(0, 900, 9),
  grass: RISE(0, 900, 9),
  road: RISE(0, 900, 9),
  walls: RISE(700, 700, 2.0),
  merlons: DROP(1350, 450, 4),
  tower_fl: DROP(850, 550, 9), tower_fr: DROP(950, 550, 9), tower_bl: DROP(1050, 550, 9), tower_br: DROP(1150, 550, 9),
  keep: RISE(1150, 800, 4.5),
  turrets: RISE(1350, 700, 5),
  gate: RISE(1250, 600, 2.7),
  gate_merlons: DROP(1700, 400, 3),
  door: POP(1750, 400, 1.2),
  roof_fl: DROP(2050, 600, 6, 180), roof_fr: DROP(2200, 600, 6, -180), roof_bl: DROP(2350, 600, 6, 180), roof_br: DROP(2500, 600, 6, -180),
  keep_roof: DROP(2650, 650, 7, 90),
  turret_roofs: DROP(2800, 550, 6),
  windows: RISE(1150, 800, 4.5),
  trunks: POP(2600, 400, 1.6), trees: POP(2600, 400, 1.6),
  poles: POP(3150, 350, 1.2), flags: POP(3200, 350, 1.2),
};
const KEEP_ROOF_LAND = 2650 + 0.6 * 650;
const GROUND = new Set(["rock", "grass", "road"]);

function parts(ms) {
  const out = {};
  // Everything rides up with the rock, so nothing floats before the ground arrives.
  const ground = -9 * (1 - easeOut(at(ms, 0, 900)));
  for (const [name, fn] of Object.entries(BUILD)) {
    const fx = fn(ms);
    if (!GROUND.has(name)) fx.offset[1] += ground;
    out[name] = fx;
  }
  // Windows light up one by one as night falls.
  const glow = easeInOut(at(ms, DUSK + 1600, 1600));
  out.windows.emissive = mixColor("#000000", "#ffb347", glow);
  out.windows.color = mixColor("#1f1a14", "#ffcc80", glow);
  // Leaded glass, each window lit to its own brightness.
  out.windows.surface = "window";
  // Banners flutter.
  const flap = Math.sin(ms / 130) * 6;
  out.flags.rot = [0, flap, 0];
  return out;
}

// ---------- camera + light ----------
function camera(ms) {
  let rotY = mix(-28, 250, easeInOut(at(ms, 0, PUSH)));          // one slow orbit
  let rotX = mix(34, 22, easeInOut(at(ms, 0, 3500)));
  let zoom = mix(1.0, 1.15, easeOut(at(ms, 0, 3500)));
  let pan = [0, 0];
  const push = easeInOut(at(ms, PUSH, 1100));
  rotY = mix(rotY, 360 + 8, push);                               // face the gate
  rotX = mix(rotX, 12, push);
  zoom = mix(zoom, 1.55, push);
  pan = [0, mix(0, -0.2, push)];
  const pull = easeInOut(at(ms, PULL, 1100));
  rotY = mix(rotY, 360 + 35, pull);
  rotX = mix(rotX, 30, pull);
  zoom = mix(zoom, 0.95, pull);
  pan = [0, mix(pan[1], -0.05, pull)];
  return { rotY, rotX, zoom, pan };
}

function lights(ms) {
  const n = nightness(ms);
  // The sun swings low and goes orange, then the moon takes over in cool blue.
  const sunA = mix(0.9, 0.05, n);
  const sunColor = keyColor([[0, "#fff4e0"], [0.55, "#ffa860"], [0.8, "#ff7050"], [1, "#ff7050"]], n);
  const moon = clamp((n - 0.75) / 0.25);
  return [
    { kind: "sun", dir: [mix(0.6, 1.0, n), sunA + 0.15, 0.55], color: sunColor, strength: mix(3.2, 0.0, easeIn(n)), angle: 4, shadow: true },
    { kind: "sun", dir: [-0.6, 0.8, 0.4], color: "#9db4ff", strength: 0.9 * moon, angle: 2, shadow: true },
  ];
}

// ---------- 2D world ----------
const SKY_TOP = [[0, "#4f8fd6"], [0.45, "#3a5ea8"], [0.7, "#4b2f6e"], [1, "#0a0d24"]];
const SKY_MID = [[0, "#8ec2ee"], [0.45, "#f0a26e"], [0.7, "#c2546b"], [1, "#1b1640"]];
const SKY_LOW = [[0, "#d8ecf9"], [0.45, "#ffd08a"], [0.7, "#ff8a5a"], [1, "#2b1d48"]];

function sky(ms) {
  const n = nightness(ms);
  return {
    t: "rect", x: 0, y: 0, w: W, h: H,
    fill: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 0, y1: 1, stops: [[0, keyColor(SKY_TOP, n)], [0.5, keyColor(SKY_MID, n)], [0.78, keyColor(SKY_LOW, n)], [1, keyColor(SKY_TOP, n)]] },
  };
}

function sun(ms) {
  const n = nightness(ms);
  const x = mix(860, 160, n), y = mix(260, 1150, easeIn(n));
  const col = keyColor([[0, "#fff6d8"], [0.5, "#ffc070"], [1, "#ff6a3d"]], n);
  if (n > 0.95) return [];
  return [glowDot(x, y, 360, col, 0.55 * (1 - n * 0.5)), circle(x, y, 70, col, { opacity: 1 - n })];
}

const STARS = (() => { const r = rng(11); return Array.from({ length: 110 }, () => ({ x: r() * W, y: r() * 900, s: 1.5 + r() * 3, ph: r() * 6 })); })();
function nightSky(ms) {
  const n = clamp((nightness(ms) - 0.6) / 0.4);
  if (n <= 0) return [];
  const moon = easeOut(n);
  return [
    ...STARS.map((s) => circle(s.x, s.y, s.s, rgba("#ffffff", n * (0.5 + 0.5 * Math.sin(ms / 300 + s.ph))))),
    glowDot(820, mix(520, 330, moon), 260, "#b9c8ff", 0.35 * n),
    circle(820, mix(520, 330, moon), 64, "#eef1ff", { opacity: n }),
    circle(845, mix(505, 315, moon), 58, keyColor(SKY_TOP, 1), { opacity: n }),
  ];
}

const CLOUDS = [{ y: 420, s: 1.0, v: 22, x: 100 }, { y: 640, s: 0.7, v: 35, x: 700 }, { y: 300, s: 0.55, v: 15, x: 520 }];
function clouds(ms) {
  const a = 1 - clamp(nightness(ms) * 1.4);
  if (a <= 0) return [];
  const tint = keyColor([[0, "#ffffff"], [0.5, "#ffd9c0"], [0.7, "#e09aa8"]], nightness(ms));
  return CLOUDS.map((c) => {
    const x = ((c.x + (ms / 1000) * c.v) % (W + 500)) - 250;
    return {
      t: "group", opacity: 0.8 * a, tx: x, ty: c.y, scale: c.s, origin: [0, 0],
      children: [
        { t: "rect", x: 0, y: 40, w: 300, h: 70, r: 35, fill: tint },
        circle(100, 50, 55, tint), circle(180, 40, 70, tint), circle(240, 65, 45, tint),
      ],
    };
  });
}

// Fireworks: a few bursts over the castle during the push-in.
const BURSTS = (() => {
  const r = rng(5);
  const colors = ["#ff6fa8", "#ffd166", LILAC, "#4fd1ff", "#7dff9a"];
  return [8500, 8900, 9250, 9600, 9950, 10200].map((t, i) => ({
    t, x: 180 + r() * 720, y: 260 + r() * 260, color: colors[i % colors.length],
    sparks: Array.from({ length: 44 }, (_, k) => ({ a: (k / 44) * Math.PI * 2 + r() * 0.1, v: 260 + r() * 120 })),
  }));
})();
function fireworks(ms) {
  const out = [];
  for (const b of BURSTS) {
    const rise = at(ms, b.t - 500, 500);
    if (rise > 0 && rise < 1) out.push(glowDot(b.x, mix(1500, b.y, easeOut(rise)), 16, "#fff2c0", 0.9));
    const t = (ms - b.t) / 1000;
    if (t < 0 || t > 1.3) continue;
    const fade = 1 - t / 1.3;
    if (t < 0.15) out.push(glowDot(b.x, b.y, 220, b.color, 0.6 * (1 - t / 0.15)));
    for (const s of b.sparks) {
      const d = s.v * easeOut(t / 1.3) * 1.1;
      const x = b.x + Math.cos(s.a) * d, y = b.y + Math.sin(s.a) * d + 160 * t * t;
      out.push(glowDot(x, y, 11, b.color, fade));
      const dt = 0.06, d2 = s.v * easeOut(Math.max(0, t - dt) / 1.3) * 1.1;
      out.push(circle(b.x + Math.cos(s.a) * d2, b.y + Math.sin(s.a) * d2 + 160 * (t - dt) ** 2, 3, rgba("#ffffff", fade * 0.7)));
    }
  }
  return out;
}

// Dust puff where each roof lands (screen positions are approximate; the camera is moving).
function landingFlash(ms) {
  const hits = [...ROOF_LAND, KEEP_ROOF_LAND];
  let k = 0;
  for (const h of hits) { const t = (ms - h) / 1000; if (t >= 0 && t < 0.35) k = Math.max(k, Math.exp(-t * 12)); }
  return k > 0.02 ? { t: "rect", x: 0, y: 0, w: W, h: H, fill: rgba("#ffffff", 0.12 * k) } : null;
}
function shake(ms) {
  let a = 0, ph = 0;
  for (const h of [...ROOF_LAND, KEEP_ROOF_LAND]) { const t = (ms - h) / 1000; if (t >= 0 && t < 0.4) { a = Math.max(a, (h === KEEP_ROOF_LAND ? 22 : 10) * Math.exp(-t * 12)); ph = t; } }
  return { tx: a * Math.sin(ph * 90), ty: a * 0.6 * Math.cos(ph * 110) };
}

// ---------- text ----------
function letters(text, ms, start, size, color, exitAt, shadow) {
  return {
    t: "box", dir: "row", align: "end",
    children: [...text].map((ch, i) => {
      const p = at(ms, start + i * 40, 500);
      const out = easeIn(at(ms, exitAt + i * 25, 300));
      return {
        t: "text", text: ch === " " ? "\u00a0" : ch, size, weight: 800, color, shadow,
        opacity: clamp(p * 3) * (1 - out), ty: 90 * (1 - backOut(p)) - 120 * out,
      };
    }),
  };
}
const SHADOW = { dy: 4, blur: 24, color: "#00000088" };

function titles(ms) {
  const out = [];
  const subIn = at(ms, 900, 400), subOut = at(ms, 3500, 300);
  out.push({
    t: "box", x: CX, y: 1660, anchor: [0.5, 0.5], dir: "col", align: "center", gap: [6, 0],
    children: [letters("BUILD A CASTLE", ms, 300, 96, "#ffffff", 3500, SHADOW)],
  });
  out.push({
    t: "text", text: "25 parts, each animated on its own", x: CX, y: 1770, anchor: [0.5, 0.5], size: 40, weight: 600,
    color: "#ffffff", shadow: SHADOW, opacity: subIn * (1 - subOut), ty: 20 * (1 - easeOut(subIn)),
  });
  const dIn = at(ms, DUSK + 300, 500), dOut = at(ms, PUSH - 300, 300);
  if (dIn > 0 && dOut < 1) {
    out.push({
      t: "box", x: CX, y: 1700, anchor: [0.5, 0.5], dir: "col", align: "center", gap: [10, 0],
      children: [
        letters("DAY TO NIGHT", ms, DUSK + 300, 96, "#ffffff", PUSH - 300, SHADOW),
        { t: "text", text: "the sun, sky and every window, in one script", size: 38, weight: 600, color: "#ffe2c4", shadow: SHADOW, opacity: dIn * (1 - dOut) },
      ],
    });
  }
  return out;
}

function topTag(ms) {
  const p = at(ms, 200, 400) * (1 - at(ms, PULL, 300));
  return {
    t: "box", x: CX, y: 170, anchor: [0.5, 0.5], dir: "row", gap: [0, 12], align: "center",
    pad: [12, 24, 12, 24], r: 999, bg: "#0b0913aa", opacity: p,
    children: [
      { t: "rect", w: 14, h: 14, r: 7, fill: VIOLET },
      { t: "text", text: "Modelled in Sculta · rendered by gymia-render", size: 30, weight: 600, color: "#ffffff" },
    ],
  };
}

function endCard(ms) {
  const p = at(ms, PULL + 450, 450);
  if (p <= 0) return [];
  const chip = (text, i) => {
    const q = at(ms, PULL + 750 + i * 110, 300);
    return {
      t: "box", pad: [14, 28, 14, 28], r: 999, bg: "#ffffff1a", border: { w: 2, color: "#ffffff40" },
      opacity: q, ty: 24 * (1 - backOut(q)),
      children: [{ t: "text", text, size: 34, weight: 700, color: "#fff" }],
    };
  };
  return [
    { t: "rect", x: 0, y: 1250, w: W, h: 670, fill: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 0, y1: 1, stops: [[0, "#0a0d2400"], [0.4, "#0a0d24dd"], [1, "#0a0d24"]] }, opacity: p },
    { t: "box", x: CX, y: 1530, anchor: [0.5, 0.5], children: [letters("gymia-render", ms, PULL + 450, 104, "#ffffff", TOTAL_MS + 1000, { dy: 6, blur: 28, color: "#8b6cff88" })] },
    {
      t: "text", text: "Modelled in 60 lines of Sculta", x: CX, y: 1640, anchor: [0.5, 0.5], size: 40, weight: 600,
      color: LILAC, opacity: p, ty: 20 * (1 - easeOut(p)),
    },
    { t: "box", x: CX, y: 1760, anchor: [0.5, 0.5], dir: "row", gap: [0, 16], children: [chip("Rust", 0), chip("glTF", 1), chip("Open source", 2)] },
  ];
}

// ---------- frame ----------
function frame(ms) {
  const cam = camera(ms);
  const sh = shake(ms);
  const n = nightness(ms);
  return [
    sky(ms),
    ...sun(ms),
    ...nightSky(ms),
    ...clouds(ms),
    {
      t: "group", tx: sh.tx, ty: sh.ty,
      children: [{
        t: "model", src: "3d/castle.glb", x: -60, y: 0, w: W + 120, h: H,
        rotX: cam.rotX, rotY: cam.rotY, zoom: cam.zoom, pan: cam.pan,
        lights: lights(ms),
        env: "studio", ambient: mix(1.0, 0.28, n), exposure: mix(1.0, 1.25, n),
        rim: keyColor([[0, "#ffffff"], [0.6, "#ff9a6a"], [1, "#6f7dff"]], n), rimStrength: mix(0.15, 0.45, n),
        parts: parts(ms),
      }],
    },
    ...fireworks(ms),
    landingFlash(ms),
    topTag(ms),
    ...titles(ms),
    ...endCard(ms),
  ].filter(Boolean);
}

// ---------- sound ----------
const audio = [
  { src: "assets/pad.wav", atMs: 0, volume: 0.5 },
  { src: "assets/pad.wav", atMs: 6000, volume: 0.5 },
  { src: "assets/whoomp.wav", atMs: 200, volume: 0.7 },
  { src: "assets/whoosh.wav", atMs: 700, volume: 0.5 },
  ...ROOF_LAND.map((t) => ({ src: "assets/clank.wav", atMs: t - 20, volume: 0.55 })),
  ...[850, 950, 1050, 1150].map((t) => ({ src: "assets/whoomp.wav", atMs: t + 330, volume: 0.45 })),
  { src: "assets/clank.wav", atMs: KEEP_ROOF_LAND - 20, volume: 0.9 },
  { src: "assets/whoomp.wav", atMs: KEEP_ROOF_LAND, volume: 0.8 },
  { src: "assets/pop.wav", atMs: 3200, volume: 0.5 },
  { src: "assets/whoosh.wav", atMs: PUSH - 100, volume: 0.6 },
  ...BURSTS.map((b) => ({ src: "assets/whoomp.wav", atMs: b.t, volume: 0.45 })),
  ...BURSTS.map((b) => ({ src: "assets/pop.wav", atMs: b.t + 80, volume: 0.35 })),
  { src: "assets/whoosh.wav", atMs: PULL - 100, volume: 0.5 },
  ...[0, 1, 2].map((i) => ({ src: "assets/pop.wav", atMs: PULL + 750 + i * 110, volume: 0.5 })),
];

const frames = Array.from({ length: Math.ceil((TOTAL_MS / 1000) * FPS) }, (_, f) => frame((f / FPS) * 1000));
const spec = { width: W, height: H, fps: FPS, background: "#000", frames, audio };
if (process.env.GYMIA_RENDER_STUDIO) {
  process.stdout.write(JSON.stringify(spec));
} else {
  const out = fileURLToPath(new URL("./castle-showcase.json", import.meta.url));
  writeFileSync(out, JSON.stringify(spec));
  console.log(`wrote ${out} (${frames.length} frames)`);
}
