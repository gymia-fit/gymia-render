// A 6.5 s, 1080x1920 reel with a 3D dumbbell modelled in Sculta (examples/3d/dumbbell.sculta).
//   gymia-render studio examples/dumbbell-3d.mjs      live preview
//   node examples/dumbbell-3d.mjs && gymia-render examples/dumbbell-3d.json -o dumbbell-3d.mp4
//
// The heads fly in and lock onto the bar, the dumbbell turns, the camera pushes in
// on the 20KG label, then pulls back to an end card. Sounds are in examples/assets.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const W = 1080, H = 1920, FPS = 30, TOTAL_MS = 6500;
const ACCENT = "#8b6cff";

const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const mix = (a, b, t) => a + (b - a) * t;
/** 0..1 progress of `ms` inside [start, start + dur]. */
const at = (ms, start, dur) => clamp((ms - start) / dur);
const easeOut = (t) => 1 - Math.pow(1 - clamp(t), 3);
const easeInOut = (t) => { t = clamp(t); return t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2; };
const backOut = (t) => { const c = 1.6, x = clamp(t) - 1; return 1 + (c + 1) * x ** 3 + c * x ** 2; };

const IMPACT_MS = 1000;
const PUSH_MS = 4300, PULL_MS = 5400;

/** Heads (and their labels) slide in along the bar and spin around it. */
function headParts(ms) {
  const p = clamp(at(ms, 80, IMPACT_MS - 80)) ** 2;
  const dist = mix(2.0, 0, p);
  const spin = mix(-620, 0, easeOut(at(ms, 80, IMPACT_MS - 80)));
  const left = { offset: [-dist, 0, 0], rot: [spin, 0, 0] };
  const right = { offset: [dist, 0, 0], rot: [-spin, 0, 0] };
  return { head_l: left, label_l: left, head_r: right, label_r: right };
}

/** Model camera: turntable, then push in on the right label, then pull back. */
function camera(ms) {
  const turn = easeInOut(at(ms, 600, PUSH_MS - 600));
  const push = easeInOut(at(ms, PUSH_MS, 900));
  const pull = easeInOut(at(ms, PULL_MS, 900));
  // Turntable: one full turn, ending with the right end face toward the camera (rotY -90).
  let rotY = mix(-35, -450, turn);
  let rotX = mix(22, 18, turn);
  let zoom = mix(0.92, 1.0, turn);
  let panY = 0.05 * Math.sin(ms / 520);
  rotY = mix(rotY, -450, push);
  rotX = mix(rotX, 0, push);
  zoom = mix(zoom, 1.55, push);
  panY = mix(panY, 0, push);
  // End card: back off and settle at a three-quarter view.
  rotY = mix(rotY, -450 + 55, pull);
  rotX = mix(rotX, 20, pull);
  zoom = mix(zoom, 0.78, pull);
  panY = mix(panY, 0.0, pull);
  return { rotY, rotX, zoom, pan: [0, panY] };
}

/** Short decaying shake after the heads lock on. */
function shake(ms) {
  const t = (ms - IMPACT_MS) / 1000;
  if (t < 0 || t > 0.45) return { tx: 0, ty: 0 };
  const a = 26 * Math.exp(-t * 11);
  return { tx: a * Math.sin(t * 95), ty: a * 0.6 * Math.cos(t * 120) };
}

const background = {
  t: "rect", x: 0, y: 0, w: W, h: H,
  fill: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 0.3, y1: 1, stops: [[0, "#1c1433"], [0.55, "#0f0c1a"], [1, "#07060c"]] },
};

function glow(ms) {
  const hit = Math.exp(-Math.max(0, ms - IMPACT_MS) / 260) * (ms >= IMPACT_MS ? 1 : 0);
  const size = 1100 + 260 * hit;
  return {
    t: "rect", x: W / 2 - size / 2, y: 900 - size / 2, w: size, h: size,
    opacity: clamp(0.45 + 0.1 * Math.sin(ms / 600) + 0.5 * hit),
    fill: { kind: "radial", cx: size / 2, cy: size / 2, r: size / 2, stops: [[0, "#8b6cff66"], [0.5, "#8b6cff1f"], [1, "#8b6cff00"]] },
  };
}

/** Expanding ring on impact. */
function ring(ms) {
  const p = at(ms, IMPACT_MS, 550);
  if (p <= 0 || p >= 1) return null;
  const s = mix(200, 1200, easeOut(p));
  return {
    t: "rect", x: W / 2 - s / 2, y: 900 - s / 2, w: s, h: s, r: s / 2,
    border: { w: mix(18, 2, p), color: `rgba(185,165,255,${(1 - p).toFixed(3)})` },
  };
}

function floorShadow(ms, cam) {
  const lift = cam.pan[1];
  const w = mix(760, 520, clamp(lift * 4 + 0.2)) * mix(1, 0.6, at(ms, PUSH_MS, 600)) * (ms < PULL_MS ? 1 : mix(0.6, 0.85, at(ms, PULL_MS, 900)));
  return {
    t: "rect", x: W / 2 - w / 2, y: 1360, w, h: 90, r: 45,
    opacity: clamp(at(ms, 200, 800)) * 0.85,
    fill: { kind: "radial", rel: true, cx: 0.5, cy: 0.5, r: 0.5, stops: [[0, "#000000cc"], [1, "#00000000"]] },
  };
}

function caption(ms) {
  const inP = at(ms, 1250, 500), subP = at(ms, 1550, 500);
  const out = 1 - at(ms, PUSH_MS - 200, 300);
  if (out <= 0) return [];
  return [
    {
      t: "text", text: "3D in your reels", x: W / 2, y: 1520, anchor: [0.5, 0.5], size: 96, weight: 800,
      opacity: inP * out, ty: 40 * (1 - easeOut(inP)), scale: 0.9 + 0.1 * backOut(inP),
      shadow: { dy: 6, blur: 24, color: "#00000088" },
    },
    {
      t: "text", spans: [{ text: "Modelled with " }, { text: "Sculta", color: "#c9b8ff" }, { text: ". Rendered by " }, { text: "gymia-render", color: "#c9b8ff" }, { text: "." }],
      x: W / 2, y: 1630, w: 900, anchor: [0.5, 0.5], size: 40, weight: 600, color: "#d9d4ea",
      opacity: subP * out, ty: 24 * (1 - easeOut(subP)),
    },
  ];
}

function labelCallout(ms) {
  const p = at(ms, PUSH_MS + 650, 300) * (1 - at(ms, PULL_MS - 150, 200));
  if (p <= 0) return null;
  return {
    t: "box", x: W / 2, y: 1500, anchor: [0.5, 0.5], pad: [16, 30, 16, 30], r: 999,
    bg: "#0b0913cc", border: { w: 2, color: "#8b6cff99" }, opacity: p, ty: 20 * (1 - easeOut(p)),
    children: [{ t: "text", text: "Raised 3D text, one line of Sculta", size: 38, weight: 700, color: "#fff" }],
  };
}

function endCard(ms) {
  const p = at(ms, PULL_MS + 350, 450);
  if (p <= 0) return [];
  const chip = (text, i) => {
    const q = at(ms, PULL_MS + 600 + i * 120, 300);
    return {
      t: "box", pad: [14, 28, 14, 28], r: 999, bg: "#ffffff14", border: { w: 2, color: "#ffffff33" },
      opacity: q, ty: 24 * (1 - easeOut(q)),
      children: [{ t: "text", text, size: 34, weight: 700, color: "#fff" }],
    };
  };
  return [
    {
      t: "text", text: "gymia-render", x: W / 2, y: 1450, anchor: [0.5, 0.5], size: 104, weight: 800,
      opacity: p, scale: 0.85 + 0.15 * backOut(p), shadow: { dy: 6, blur: 28, color: "#8b6cff66" },
    },
    {
      t: "text", text: "github.com/gymia-fit/gymia-render", x: W / 2, y: 1560, anchor: [0.5, 0.5], size: 40, weight: 600,
      color: "#c9b8ff", opacity: p, ty: 20 * (1 - easeOut(p)),
    },
    {
      t: "box", x: W / 2, y: 1680, anchor: [0.5, 0.5], dir: "row", gap: [0, 16],
      children: [chip("Rust", 0), chip("No browser", 1), chip("MIT", 2)],
    },
  ];
}

function topTag(ms) {
  const p = at(ms, 300, 500) * (1 - at(ms, PULL_MS, 300));
  return {
    t: "box", x: W / 2, y: 200, anchor: [0.5, 0.5], dir: "row", gap: [0, 12], align: "center",
    pad: [12, 24, 12, 24], r: 999, bg: "#ffffff10", opacity: p,
    children: [
      { t: "rect", w: 14, h: 14, r: 7, fill: ACCENT },
      { t: "text", text: "Rendered frame by frame, no GPU", size: 32, weight: 600, color: "#e6e1f5" },
    ],
  };
}

function frame(ms) {
  const cam = camera(ms);
  const sh = shake(ms);
  return [
    background,
    glow(ms),
    floorShadow(ms, cam),
    ring(ms),
    {
      t: "group", tx: sh.tx, ty: sh.ty,
      children: [{
        t: "model", src: "3d/dumbbell.glb", x: 0, y: 360, w: W, h: 1080,
        rotX: cam.rotX, rotY: cam.rotY, zoom: cam.zoom, pan: cam.pan,
        rim: ACCENT, rimStrength: 0.6,
        parts: headParts(ms),
      }],
    },
    topTag(ms),
    ...caption(ms),
    labelCallout(ms),
    ...endCard(ms),
  ].filter(Boolean);
}

const audio = [
  { src: "assets/pad.wav", atMs: 0, volume: 0.55 },
  { src: "assets/whoosh.wav", atMs: 350, volume: 0.8 },
  { src: "assets/clank.wav", atMs: IMPACT_MS - 20, volume: 0.9 },
  { src: "assets/whoomp.wav", atMs: IMPACT_MS, volume: 0.7 },
  { src: "assets/whoosh.wav", atMs: PUSH_MS - 150, volume: 0.45 },
  { src: "assets/pop.wav", atMs: PUSH_MS + 650, volume: 0.6 },
  { src: "assets/whoosh.wav", atMs: PULL_MS - 100, volume: 0.4 },
  ...[0, 1, 2].map((i) => ({ src: "assets/pop.wav", atMs: PULL_MS + 600 + i * 120, volume: 0.55 })),
];

const frames = Array.from({ length: Math.ceil((TOTAL_MS / 1000) * FPS) }, (_, f) => frame((f / FPS) * 1000));
const spec = { width: W, height: H, fps: FPS, background: "#000", frames, audio };
if (process.env.GYMIA_RENDER_STUDIO) {
  process.stdout.write(JSON.stringify(spec));
} else {
  const out = fileURLToPath(new URL("./dumbbell-3d.json", import.meta.url));
  writeFileSync(out, JSON.stringify(spec));
  console.log(`wrote ${out} (${frames.length} frames)`);
}
