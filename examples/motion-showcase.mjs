// A 10 s, 1080x1920 showcase: five scenes joined by four different transitions.
//   gymia-render studio examples                       live preview
//   node examples/motion-showcase.mjs && gymia-render examples/motion-showcase.json -o motion.mp4
//
//   0.0 s  Particles swarm into a ring, the title drops in letter by letter.
//   2.0 s  Iris opens on orbiting planets with trails and a self-drawing curve.
//   4.4 s  Shutter into a live frame counter, progress ring and equalizer.
//   6.6 s  Wipe into the 3D dumbbell: heads lock on, particle burst, shake.
//   8.6 s  Iris closes onto the end card.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const W = 1080, H = 1920, FPS = 30, TOTAL_MS = 10000;
const CX = W / 2;
const VIOLET = "#8b6cff", LILAC = "#c9b8ff", CYAN = "#4fd1ff", PINK = "#ff6fa8", INK = "#07060c";

// ---------- math ----------
const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const mix = (a, b, t) => a + (b - a) * t;
/** 0..1 progress of `ms` inside [start, start + dur]. */
const at = (ms, start, dur) => clamp((ms - start) / dur);
const easeOut = (t) => 1 - Math.pow(1 - clamp(t), 3);
const easeIn = (t) => Math.pow(clamp(t), 3);
const easeInOut = (t) => { t = clamp(t); return t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2; };
const backOut = (t) => { const c = 1.7, x = clamp(t) - 1; return 1 + (c + 1) * x ** 3 + c * x ** 2; };
/** Damped spring settling at 1. */
const spring = (t, k = 9, d = 5) => (t <= 0 ? 0 : 1 - Math.exp(-d * t) * Math.cos(k * t));
/** Deterministic random numbers, so every frame (and every render) agrees. */
function rng(seed) {
  return () => {
    seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const rgba = (hex, a) => {
  const n = parseInt(hex.slice(1), 16);
  return `rgba(${(n >> 16) & 255},${(n >> 8) & 255},${n & 255},${clamp(a).toFixed(3)})`;
};
const circle = (x, y, r, fill, extra = {}) => ({ t: "rect", x: x - r, y: y - r, w: 2 * r, h: 2 * r, r, fill, ...extra });
const glowDot = (x, y, r, color, a = 1) => circle(x, y, r, { kind: "radial", cx: r, cy: r, r, stops: [[0, rgba(color, a)], [0.4, rgba(color, a * 0.35)], [1, rgba(color, 0)]] });

// ---------- timeline ----------
const T1 = 2000, T2 = 4400, T3 = 6600, T4 = 8600; // scene starts
const XF = 450; // transition length

const backdrop = (top, bottom) => ({
  t: "rect", x: 0, y: 0, w: W, h: H,
  fill: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 0.25, y1: 1, stops: [[0, top], [0.6, bottom], [1, INK]] },
});

// ---------- scene 1: swarm + title ----------
const SWARM = (() => {
  const r = rng(7);
  return Array.from({ length: 150 }, (_, i) => ({
    x0: r() * W, y0: r() * H, a: (i / 150) * Math.PI * 2, jitter: r(), size: 3 + r() * 5,
    color: [VIOLET, LILAC, CYAN, PINK][i % 4], delay: r() * 300,
  }));
})();

function swarm(ms) {
  const ringR = 300, cy = 760;
  const spin = ms / 1400;
  return SWARM.map((p) => {
    const gather = easeInOut(at(ms, p.delay, 1000));
    const burst = easeIn(at(ms, 1550 + p.jitter * 150, 500));
    const a = p.a + spin;
    const breathe = ringR + 18 * Math.sin(ms / 180 + p.a * 6) * gather;
    let x = mix(p.x0, CX + Math.cos(a) * breathe, gather);
    let y = mix(p.y0, cy + Math.sin(a) * breathe, gather);
    x += Math.cos(a) * 900 * burst;
    y += Math.sin(a) * 900 * burst;
    return glowDot(x, y, p.size * 3, p.color, 0.9 * (1 - burst * 0.6));
  });
}

function letters(text, ms, start, size, color, exitAt) {
  return {
    t: "box", dir: "row", align: "end",
    children: [...text].map((ch, i) => {
      const p = at(ms, start + i * 45, 700);
      const out = easeIn(at(ms, exitAt + i * 30, 350));
      return {
        t: "text", text: ch === " " ? "\u00a0" : ch, size, weight: 800, color,
        opacity: clamp(p * 4) * (1 - out), ty: 160 * (1 - spring(p * 1.6)) - 260 * out,
        rot: (1 - spring(p * 1.6)) * (i % 2 ? 14 : -14), origin: [0.5, 1],
      };
    }),
  };
}

function scene1(ms) {
  const core = easeOut(at(ms, 700, 600)) * (1 - at(ms, 1550, 300));
  return [
    backdrop("#1a1236", "#0d0a1a"),
    glowDot(CX, 760, 520, VIOLET, 0.35 * core + 0.1),
    ...swarm(ms),
    {
      t: "text", text: "10 s · 300 frames · one script", x: CX, y: 760, anchor: [0.5, 0.5],
      size: 34, weight: 600, color: LILAC, opacity: core, scale: 0.9 + 0.1 * backOut(core),
    },
    {
      t: "box", x: CX, y: 1300, anchor: [0.5, 0.5], dir: "col", align: "center", gap: [8, 0],
      children: [
        letters("MAKE IT", ms, 450, 150, "#ffffff", 1600),
        letters("MOVE", ms, 750, 230, VIOLET, 1650),
      ],
    },
  ];
}

// ---------- scene 2: orbits + self-drawing curve ----------
const PLANETS = [
  { r: 170, speed: 1.9, size: 16, color: CYAN, tilt: 0.42 },
  { r: 250, speed: -1.3, size: 22, color: PINK, tilt: 0.36 },
  { r: 330, speed: 0.9, size: 14, color: LILAC, tilt: 0.48 },
  { r: 410, speed: -0.65, size: 26, color: VIOLET, tilt: 0.3 },
  { r: 470, speed: 0.45, size: 10, color: "#ffd166", tilt: 0.55 },
];

function orbitPos(p, ms, cy, grow) {
  const a = (ms / 1000) * p.speed + p.r;
  return [CX + Math.cos(a) * p.r * grow, cy + Math.sin(a) * p.r * p.tilt * grow];
}

function orbits(ms, local) {
  const cy = 760;
  const grow = easeOut(at(local, 0, 900));
  const out = [];
  for (const p of PLANETS) {
    // Orbit path as a thin ellipse.
    out.push({
      t: "svg", x: 0, y: 0, w: W, h: H, opacity: 0.35 * grow,
      svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${W} ${H}"><ellipse cx="${CX}" cy="${cy}" rx="${p.r * grow}" ry="${p.r * p.tilt * grow}" fill="none" stroke="${p.color}" stroke-width="2" stroke-dasharray="4 10"/></svg>`,
    });
    // Trail: earlier positions, fading out.
    for (let k = 14; k >= 1; k--) {
      const [x, y] = orbitPos(p, ms - k * 28, cy, grow);
      out.push(circle(x, y, p.size * (1 - k / 18), rgba(p.color, 0.5 * (1 - k / 15))));
    }
    const [x, y] = orbitPos(p, ms, cy, grow);
    // Planets behind the sun (upper half) are dimmer.
    const front = Math.sin((ms / 1000) * p.speed + p.r) > 0;
    out.push(glowDot(x, y, p.size * 3.2, p.color, front ? 0.9 : 0.5));
    out.push(circle(x, y, p.size, front ? "#ffffff" : rgba("#ffffff", 0.7)));
  }
  return out;
}

function lissajous(local) {
  const n = 420, A = 380, B = 300, cx = CX, cy = 1360;
  const pts = [];
  for (let i = 0; i <= n; i++) {
    const s = (i / n) * Math.PI * 2;
    pts.push(`${(cx + A * Math.sin(3 * s + Math.PI / 2)).toFixed(1)},${(cy + B * 0.6 * Math.sin(4 * s)).toFixed(1)}`);
  }
  const draw = easeInOut(at(local, 300, 1700));
  const len = 6000;
  return {
    t: "svg", x: 0, y: 0, w: W, h: H,
    rot: Math.sin(local / 900) * 4, origin: [0.5, 1360 / H],
    svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${W} ${H}">
      <defs><linearGradient id="g" x1="0" x2="1"><stop offset="0" stop-color="${CYAN}"/><stop offset="0.5" stop-color="${VIOLET}"/><stop offset="1" stop-color="${PINK}"/></linearGradient></defs>
      <polyline points="${pts.join(" ")}" fill="none" stroke="url(#g)" stroke-width="7" stroke-linecap="round" stroke-linejoin="round"
        pathLength="${len}" stroke-dasharray="${len}" stroke-dashoffset="${(len * (1 - draw)).toFixed(1)}"/>
    </svg>`,
  };
}

function typeOn(text, local, start, cps) {
  const n = Math.floor(clamp((local - start) / 1000) * cps);
  const shown = text.slice(0, n);
  const cursor = Math.floor(local / 260) % 2 === 0 || n < text.length;
  return shown + (cursor ? "|" : "\u00a0");
}

function scene2(ms) {
  const local = ms - T1;
  const pulse = 1 + 0.08 * Math.sin(local / 140);
  return [
    backdrop("#0c1a2e", "#080d18"),
    glowDot(CX, 760, 260 * pulse, "#ffd166", 0.6),
    circle(CX, 760, 54 * pulse, { kind: "radial", cx: 54 * pulse, cy: 54 * pulse, r: 54 * pulse, stops: [[0, "#fff8e0"], [1, "#ffb84d"]] }),
    ...orbits(ms, local),
    lissajous(local),
    {
      t: "text", text: typeOn("Your code draws every frame.", local, 500, 26), x: 90, y: 230,
      size: 56, weight: 800, color: "#ffffff", w: 920,
    },
    {
      t: "text", text: "Orbits, trails and curves are plain math.", x: 90, y: 320, size: 36, weight: 600,
      color: "#9fb7d9", opacity: at(local, 1400, 400), ty: 16 * (1 - easeOut(at(local, 1400, 400))),
    },
  ];
}

// ---------- scene 3: frame counter, progress ring, equalizer ----------
function ringArc(cx, cy, r, frac, color, width) {
  const a = Math.max(0.0001, frac) * Math.PI * 2 - 0.0001;
  const x = cx + r * Math.sin(a), y = cy - r * Math.cos(a);
  const large = a > Math.PI ? 1 : 0;
  return `<path d="M ${cx} ${cy - r} A ${r} ${r} 0 ${large} 1 ${x.toFixed(2)} ${y.toFixed(2)}" fill="none" stroke="${color}" stroke-width="${width}" stroke-linecap="round"/>`;
}

function scene3(ms) {
  const local = ms - T2;
  const frame = Math.min(Math.round((ms / 1000) * FPS), TOTAL_MS / 1000 * FPS);
  const total = (TOTAL_MS / 1000) * FPS;
  const grow = easeOut(at(local, 100, 700));
  const cy = 720, R = 300;
  const bars = 28;
  const eq = Array.from({ length: bars }, (_, i) => {
    const h = 40 + 260 * Math.abs(Math.sin(local / 210 + i * 0.55) * Math.sin(local / 470 + i * 0.21)) * grow;
    const x = 80 + i * ((W - 160) / bars);
    const enter = backOut(at(local, 200 + i * 18, 450));
    return {
      t: "rect", x, y: 1640 - h * enter, w: (W - 160) / bars - 8, h: h * enter, r: 6,
      fill: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 0, y1: 1, stops: [[0, i % 2 ? CYAN : VIOLET], [1, rgba(VIOLET, 0.15)]] },
    };
  });
  return [
    backdrop("#1d0f2b", "#0b0712"),
    {
      t: "svg", x: 0, y: 0, w: W, h: H, scale: 0.8 + 0.2 * backOut(grow), origin: [0.5, cy / H], opacity: clamp(grow * 2),
      svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${W} ${H}">
        <circle cx="${CX}" cy="${cy}" r="${R}" fill="none" stroke="#ffffff14" stroke-width="34"/>
        ${ringArc(CX, cy, R, frame / total, PINK, 34)}
        ${ringArc(CX, cy, R - 60, (ms % 1000) / 1000, CYAN, 10)}
      </svg>`,
    },
    {
      t: "text", text: String(frame).padStart(3, "0"), x: CX, y: cy - 30, anchor: [0.5, 0.5],
      size: 200, weight: 800, color: "#ffffff", opacity: grow, scale: 0.9 + 0.1 * grow,
    },
    {
      t: "text", text: `of ${total} frames`, x: CX, y: cy + 110, anchor: [0.5, 0.5], size: 44, weight: 600, color: LILAC, opacity: grow,
    },
    {
      t: "text", text: "This counter is the frame you're watching.", x: CX, y: 1200, w: 900, anchor: [0.5, 0.5],
      size: 46, weight: 700, color: "#ffffff", align: "center",
      opacity: at(local, 600, 400), ty: 24 * (1 - easeOut(at(local, 600, 400))),
    },
    ...eq,
  ];
}

// ---------- scene 4: 3D dumbbell ----------
const IMPACT = T3 + 900;
const SPARKS = (() => {
  const r = rng(42);
  return Array.from({ length: 70 }, () => ({ a: r() * Math.PI * 2, v: 500 + r() * 900, size: 4 + r() * 8, color: r() > 0.5 ? LILAC : "#ffd166" }));
})();

function headParts(ms) {
  const p = clamp(at(ms, T3 + 100, IMPACT - T3 - 100)) ** 2;
  const dist = mix(2.2, 0, p);
  const spin = mix(-700, 0, easeOut(at(ms, T3 + 100, IMPACT - T3 - 100)));
  const left = { offset: [-dist, 0, 0], rot: [spin, 0, 0] };
  const right = { offset: [dist, 0, 0], rot: [-spin, 0, 0] };
  return { head_l: left, label_l: left, head_r: right, label_r: right };
}

function scene4(ms) {
  const local = ms - T3;
  const tImp = (ms - IMPACT) / 1000;
  const shakeA = tImp > 0 && tImp < 0.5 ? 30 * Math.exp(-tImp * 10) : 0;
  const sh = { tx: shakeA * Math.sin(tImp * 90), ty: shakeA * 0.6 * Math.cos(tImp * 115) };
  const turn = easeInOut(at(local, 0, 2000));
  const sparks = tImp > 0 && tImp < 0.9
    ? SPARKS.map((s) => {
        const d = s.v * easeOut(tImp / 0.9);
        return glowDot(CX + Math.cos(s.a) * d, 880 + Math.sin(s.a) * d * 0.7 + 400 * tImp * tImp, s.size * 2.5, s.color, 1 - tImp / 0.9);
      })
    : [];
  const ringP = at(ms, IMPACT, 600);
  const flash = tImp > 0 ? Math.exp(-tImp * 9) : 0;
  const wipe = easeInOut(at(local, 1300, 600));
  return [
    backdrop("#1c1433", "#0f0c1a"),
    glowDot(CX, 880, 700, VIOLET, 0.35 + 0.5 * flash),
    ringP > 0 && ringP < 1 && {
      t: "rect", x: CX - mix(100, 650, easeOut(ringP)), y: 880 - mix(100, 650, easeOut(ringP)),
      w: 2 * mix(100, 650, easeOut(ringP)), h: 2 * mix(100, 650, easeOut(ringP)), r: mix(100, 650, easeOut(ringP)),
      border: { w: mix(20, 2, ringP), color: rgba(LILAC, 1 - ringP) },
    },
    {
      t: "group", tx: sh.tx, ty: sh.ty,
      children: [{
        t: "model", src: "3d/dumbbell.glb", x: 0, y: 380, w: W, h: 1000,
        rotX: mix(26, 16, turn), rotY: mix(-60, 200, turn), zoom: mix(0.8, 0.95, turn),
        floor: { y: 0.8, opacity: 0.8 }, rim: VIOLET, rimStrength: 0.4, aa: 2,
        parts: headParts(ms),
      }],
    },
    ...sparks,
    flash > 0.02 && { t: "rect", x: 0, y: 0, w: W, h: H, fill: rgba("#ffffff", 0.35 * flash) },
    wipe > 0 && {
      // Headline revealed by a growing clip, with a bright leading edge.
      t: "group", clip: { x: 0, y: 1430, w: W * wipe, h: 260 },
      children: [{ t: "text", text: "Real 3D, lit like Blender", x: CX, y: 1520, anchor: [0.5, 0.5], size: 76, weight: 800, color: "#fff" }],
    },
    wipe > 0 && wipe < 1 && { t: "rect", x: W * wipe - 6, y: 1440, w: 12, h: 200, r: 6, fill: LILAC },
    {
      t: "text", text: "glTF in, EEVEE-style lighting, soft shadows", x: CX, y: 1630, anchor: [0.5, 0.5], size: 38, weight: 600,
      color: LILAC, opacity: at(local, 1700, 400), ty: 20 * (1 - easeOut(at(local, 1700, 400))),
    },
  ].filter(Boolean);
}

// ---------- scene 5: end card ----------
function scene5(ms) {
  const local = ms - T4;
  const p = at(local, 0, 600);
  const chip = (text, i) => {
    const q = at(local, 700 + i * 110, 350);
    return {
      t: "box", pad: [14, 28, 14, 28], r: 999, bg: "#ffffff14", border: { w: 2, color: "#ffffff33" },
      opacity: q, ty: 30 * (1 - backOut(q)),
      children: [{ t: "text", text, size: 34, weight: 700, color: "#fff" }],
    };
  };
  const rays = Array.from({ length: 12 }, (_, i) => {
    const a = (i / 12) * 360 + local / 40;
    return { t: "rect", x: CX - 3, y: 860 - 600, w: 6, h: 600, r: 3, rot: a, origin: [0.5, 1], fill: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 0, y1: 1, stops: [[0, rgba(VIOLET, 0)], [1, rgba(VIOLET, 0.25 * p)]] } };
  });
  return [
    backdrop("#140f26", "#09070f"),
    ...rays,
    glowDot(CX, 860, 500, VIOLET, 0.5 * p),
    {
      t: "box", x: CX, y: 860, anchor: [0.5, 0.5], w: 260, h: 260, r: 64, scale: 0.6 + 0.4 * backOut(p), rot: (1 - spring(p * 1.4)) * -25,
      bg: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 1, y1: 1, stops: [[0, "#a58dff"], [1, "#5b3fd6"]] },
      shadows: [{ dy: 20, blur: 60, color: "#5b3fd688" }], opacity: clamp(p * 3), justify: "center", align: "center",
      children: [{ t: "svg", w: 130, h: 130, svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><path d="M34 22 L80 50 L34 78 Z" fill="#fff" stroke="#fff" stroke-width="8" stroke-linejoin="round"/></svg>` }],
    },
    {
      t: "box", x: CX, y: 1160, anchor: [0.5, 0.5], children: [letters("gymia-render", ms, T4 + 450, 110, "#ffffff", TOTAL_MS + 1000)],
    },
    {
      t: "text", text: "github.com/gymia-fit/gymia-render", x: CX, y: 1290, anchor: [0.5, 0.5], size: 40, weight: 600,
      color: LILAC, opacity: at(local, 900, 400),
    },
    {
      t: "box", x: CX, y: 1420, anchor: [0.5, 0.5], dir: "row", gap: [0, 16],
      children: [chip("Rust", 0), chip("Open source", 1), chip("No browser", 2)],
    },
  ];
}

// ---------- transitions ----------
const iris = (cx, cy, r, children) => ({ t: "group", clip: { x: cx - r, y: cy - r, w: 2 * r, h: 2 * r, r }, children });

function shutter(next, p) {
  // Six bands close in, staggered; each shows its slice of the next scene.
  const n = 6, bh = H / n;
  return Array.from({ length: n }, (_, i) => {
    const q = easeInOut(clamp(p * 1.6 - i * 0.12));
    const h = bh * q;
    return { t: "group", clip: { x: 0, y: i * bh + (bh - h) / 2, w: W, h }, children: next };
  });
}

function frame(ms) {
  // Scene 1 -> 2: iris opens from the ring's centre.
  if (ms < T1 - XF / 2) return scene1(ms);
  if (ms < T1 + XF / 2) {
    const p = easeInOut(at(ms, T1 - XF / 2, XF));
    return [...scene1(ms), iris(CX, 760, mix(0, 1500, p), scene2(ms)), circle(CX, 760, mix(0, 1500, p), "#00000000", { border: { w: 6 * (1 - p), color: LILAC } })];
  }
  // Scene 2 -> 3: shutter bands.
  if (ms < T2 - XF / 2) return scene2(ms);
  if (ms < T2 + XF / 2) return [...scene2(ms), ...shutter(scene3(ms), at(ms, T2 - XF / 2, XF))];
  // Scene 3 -> 4: slide-wipe with a bright edge.
  if (ms < T3 - XF / 2) return scene3(ms);
  if (ms < T3 + XF / 2) {
    const p = easeInOut(at(ms, T3 - XF / 2, XF));
    const edge = W * (1 - p);
    return [
      { t: "group", tx: -W * 0.25 * p, children: scene3(ms) },
      { t: "group", clip: { x: edge, y: 0, w: W - edge, h: H }, children: scene4(ms) },
      { t: "rect", x: edge - 10, y: 0, w: 20, h: H, fill: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 1, y1: 0, stops: [[0, rgba(CYAN, 0)], [0.5, CYAN], [1, rgba(CYAN, 0)]] } },
    ];
  }
  // Scene 4 -> 5: iris closes on the model, revealing the end card around it.
  if (ms < T4 - XF / 2) return scene4(ms);
  if (ms < T4 + XF / 2) {
    const p = easeInOut(at(ms, T4 - XF / 2, XF));
    return [...scene5(ms), iris(CX, 860, mix(1500, 0, p), scene4(ms))];
  }
  return scene5(ms);
}

// ---------- sound ----------
const audio = [
  { src: "assets/pad.wav", atMs: 0, volume: 0.5 },
  { src: "assets/pad.wav", atMs: 5000, volume: 0.45 },
  ...[..."MAKE IT"].map((_, i) => ({ src: "assets/pop.wav", atMs: 450 + i * 45 + 120, volume: 0.25 })),
  { src: "assets/whoomp.wav", atMs: 760, volume: 0.6 },
  { src: "assets/whoosh.wav", atMs: 1550, volume: 0.6 },
  { src: "assets/whoosh.wav", atMs: T1 - XF / 2, volume: 0.7 },
  { src: "assets/whoosh.wav", atMs: T2 - XF / 2, volume: 0.6 },
  { src: "assets/pop.wav", atMs: T2 + 150, volume: 0.5 },
  { src: "assets/whoosh.wav", atMs: T3 - XF / 2, volume: 0.7 },
  { src: "assets/clank.wav", atMs: IMPACT - 20, volume: 0.9 },
  { src: "assets/whoomp.wav", atMs: IMPACT, volume: 0.8 },
  { src: "assets/whoosh.wav", atMs: T4 - XF / 2, volume: 0.6 },
  { src: "assets/whoomp.wav", atMs: T4 + 300, volume: 0.5 },
  ...[0, 1, 2].map((i) => ({ src: "assets/pop.wav", atMs: T4 + 700 + i * 110, volume: 0.5 })),
];

const frames = Array.from({ length: Math.ceil((TOTAL_MS / 1000) * FPS) }, (_, f) => frame((f / FPS) * 1000));
const spec = { width: W, height: H, fps: FPS, background: "#000", frames, audio };
if (process.env.GYMIA_RENDER_STUDIO) {
  process.stdout.write(JSON.stringify(spec));
} else {
  const out = fileURLToPath(new URL("./motion-showcase.json", import.meta.url));
  writeFileSync(out, JSON.stringify(spec));
  console.log(`wrote ${out} (${frames.length} frames)`);
}
