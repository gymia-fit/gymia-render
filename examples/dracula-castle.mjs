// A 9 s, 1080x1920 realistic night shot of Dracula's castle (examples/3d/dracula.sculta)
// in a storm. Built from presets and procedural surfaces, so most of it is one-liners.
//   node examples/dracula-castle.mjs && gymia-render examples/dracula-castle.json -o dracula.mp4
//
//   0.0 s  Slow push-in through rain and mist; moonlight from behind the keep.
//   2.6 s  Lightning behind the castle (left), the stone flashes cold white.
//   4.4 s  Bats cross the moon.
//   5.6 s  Second strike (right); the title fades up.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const W = 1080, H = 1920, FPS = 30, TOTAL_MS = 9000;
const MOON = [800, 300];
const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const mix = (a, b, t) => a + (b - a) * t;
const at = (ms, s, d) => clamp((ms - s) / d);
const ease = (t) => 0.5 - 0.5 * Math.cos(Math.PI * clamp(t));
const rng = (seed) => () => ((seed = (seed * 16807) % 2147483647) - 1) / 2147483646;
const layer = (name, depth, children) => ({ t: "group", layer: name, depth, children });

// ---------- lightning: two strikes behind the castle ----------
const STRIKES = [{ ms: 2600, x: 260 }, { ms: 5600, x: 860 }];
/** Strike brightness 0..1 with the usual double flicker. */
const flashOf = (ms, s) => {
  const t = ms - s.ms;
  if (t < 0 || t > 900) return 0;
  return Math.max(Math.exp(-t / 80), t > 150 && t < 210 ? 0.6 : 0, t > 320 && t < 360 ? 0.35 : 0);
};
/** A branching bolt from inside the clouds down toward the horizon behind the castle. */
function bolt(seed, x0) {
  const r = rng(seed);
  const main = [[x0, 120]];
  for (let i = 1; i <= 16; i++) main.push([main[i - 1][0] + (r() - 0.5) * 70, 120 + i * 52]);
  const branches = [3, 6, 9].map((k) => {
    const pts = [main[k]];
    const dir = r() < 0.5 ? -1 : 1;
    for (let j = 1; j <= 5; j++) pts.push([pts[j - 1][0] + dir * (20 + r() * 30), pts[j - 1][1] + 30 + r() * 25]);
    return pts;
  });
  const d = (pts) => "M " + pts.map((p) => p.map((v) => v.toFixed(1)).join(" ")).join(" L ");
  return { main: d(main), branches: branches.map(d) };
}
const BOLTS = STRIKES.map((s, i) => bolt(7 + i * 12, s.x));
function lightning(ms) {
  return STRIKES.flatMap((s, i) => {
    const t = ms - s.ms;
    if (t < 0 || t > 240) return [];
    const a = t < 50 ? 1 : Math.exp(-(t - 50) / 60);
    const draw = clamp(t / 40);
    return [{
      t: "group", opacity: a, blend: "add", effects: [{ glow: { radius: 28, strength: 1.4, threshold: 0 } }],
      children: [
        { t: "path", d: BOLTS[i].main, stroke: { w: 3.5, color: "#eef2ff", join: "round", cap: "round" }, trim: [0, draw] },
        ...BOLTS[i].branches.map((d) => ({ t: "path", d, stroke: { w: 1.6, color: "#c9d4ff", cap: "round" }, trim: [0, clamp(draw * 1.4 - 0.4)] })),
      ],
    }];
  });
}

// ---------- bats: small and far, crossing the moon ----------
const BAT = ["M0 0 C-6-5-14-14-26-18 C-21-11-22-7-27-4 C-19-6-14-3-10 2 C-6 0-3 3 0 6 C3 3 6 0 10 2 C14-3 19-6 27-4 C22-7 21-11 26-18 C14-14 6-5 0 0Z",
             "M0 0 C-8 2-17 7-27 15 C-20 12-17 15-14 20 C-11 14-6 11 0 8 C6 11 11 14 14 20 C17 15 20 12 27 15 C17 7 8 2 0 0Z"];
const BATS = (() => { const r = rng(42); return Array.from({ length: 14 }, (_, i) => ({ start: 4400 + i * 70 + r() * 150, dur: 2400 + r() * 800, y0: 520 + r() * 160, y1: 120 + r() * 260, size: 0.35 + r() * 0.35, ph: r() * 6 })); })();
const bats = (ms) => BATS.flatMap((b) => {
  const p = at(ms, b.start, b.dur);
  if (p <= 0 || p >= 1) return [];
  return [{ t: "group", tx: mix(420, 1200, p), ty: mix(b.y0, b.y1, p) + Math.sin(p * 9 + b.ph) * 12, scale: b.size,
    children: [{ t: "path", d: BAT[Math.sin(ms / 40 + b.ph) > 0 ? 0 : 1], fill: "#05060b" }] }];
});

// ---------- the castle ----------
const SURFACES = {
  crag: { surface: "rock", wear: 0.7 }, boulders: { surface: "rock", wear: 0.6 },
  walls: { surface: "masonry", wear: 0.8 }, battlements: { surface: "masonry", wear: 0.6 }, towers: { surface: "masonry", wear: 0.8 },
  keep: { surface: "masonry", wear: 0.8 }, hall: { surface: "masonry", wear: 0.7 }, chapel: { surface: "masonry", wear: 0.7 },
  gate: { surface: "masonry", wear: 0.7 }, bridge: { surface: "masonry", wear: 0.9 }, sills: { surface: "masonry" },
  spires: { surface: "slate" }, keep_spire: { surface: "slate" }, hall_roof: { surface: "slate" }, chapel_spire: { surface: "slate" },
  door: { surface: "wood" }, poles: { surface: "metal" }, trees: { color: "#151a14" },
};
function castle(ms) {
  const t = ease(at(ms, 0, TOTAL_MS));
  const flicker = 0.85 + 0.15 * Math.sin(ms / 90) * Math.sin(ms / 151 + 1);
  // Lightning lights the castle from where its bolt is: behind, to that side.
  const strikes = STRIKES.map((s) => ({ kind: "sun", dir: [(s.x - W / 2) / (W / 2) * 0.8, 0.45, -0.7], color: "#dfe6ff", strength: 5 * flashOf(ms, s), angle: 1 }));
  return {
    t: "model", src: "3d/dracula.glb", x: -200, y: 380, w: W + 400, h: 1700, preset: "storm-night",
    rotX: mix(4, 8, t), rotY: mix(-38, -12, t), zoom: mix(1.3, 1.46, t), pan: [0, -0.36], fov: 28,
    // Moonlight from behind the keep, where the moon is; a weak cold fill from the front.
    lights: [
      { kind: "sun", dir: [0.45, 0.6, -0.65], color: "#b9c6ee", strength: 2.2, angle: 1, shadow: true },
      { kind: "sun", dir: [-0.4, 0.25, 0.9], color: "#4b5884", strength: 0.55, angle: 14, shadow: false },
      ...strikes,
    ],
    parts: { ...SURFACES, windows: { surface: "window", emissive: "#ff9548", glow: 0.45 * flicker }, flags: { color: "#3a0a10", rot: [0, Math.sin(ms / 120) * 10, 0] } },
  };
}

// ---------- frame ----------
function frame(ms) {
  const s = ms / 1000, t = ease(at(ms, 0, TOTAL_MS));
  const f = Math.max(...STRIKES.map((x) => flashOf(ms, x)));
  const title = at(ms, 5900, 1400), sub = at(ms, 6700, 1000);
  return [
    { t: "camera", x: mix(-30, 30, t), y: mix(20, -20, t), z: mix(0, 140, t), focus: 400, aperture: 2, fogColor: "#141a2c", fog: 0.06, fogStart: 300 },
    layer("Sky", 3000, [
      { t: "rect", x: -900, y: -900, w: W + 1800, h: H + 1800,
        fill: { kind: "linear", x0: 0, y0: -900, x1: 0, y1: H + 900, stops: [[0, "#04060d"], [0.42, "#0e1426"], [0.62, "#1c2238"], [0.8, "#0d1020"], [1, "#05060c"]] } },
      { t: "particles", preset: "stars", time: 1, opacity: 0.45 },
      // Moon: a flat-lit disc with a faint halo; drawn before the clouds so they cross it.
      { t: "rect", x: MOON[0] - 260, y: MOON[1] - 260, w: 520, h: 520, fill: { kind: "radial", cx: 260, cy: 260, r: 260, stops: [[0, "rgba(220,215,200,0.22)"], [0.3, "rgba(160,165,185,0.08)"], [1, "rgba(80,90,120,0)"]] } },
      { t: "image", src: "assets/moon.png", x: MOON[0] - 75, y: MOON[1] - 75, w: 150, h: 150 },
      { t: "particles", preset: "clouds", time: s + 30, y: 380, h: 520, opacity: 0.55 },
      // The strike lights the clouds around it, not the whole sky.
      ...STRIKES.filter((x) => flashOf(ms, x) > 0.01).map((x) => ({ t: "rect", x: x.x - 600, y: -300, w: 1200, h: 1500, blend: "screen", opacity: 0.4 * flashOf(ms, x),
        fill: { kind: "radial", cx: 600, cy: 500, r: 700, stops: [[0, "#aab8e8"], [1, "rgba(90,100,140,0)"]] } })),
      ...lightning(ms),
    ]),
    layer("Castle", 400, [castle(ms)]),
    layer("Bats", 900, bats(ms)),
    layer("Mist", 120, [{ t: "particles", preset: "mist", time: s + 20, y: 1720 }]),
    layer("Rain", -300, [{ t: "particles", preset: "rain", time: s + 5, rate: 240, colors: ["rgba(180,192,225,0.2)"] }]),
    { t: "text", text: "DRACULA", family: "cinzel", weight: 700, size: 150, ls: mix(40, 18, ease(title)), x: W / 2, y: 1620, anchor: [0.5, 0.5],
      color: "#9a1b22", opacity: title, shadow: { dy: 4, blur: 24, color: "#000000cc" } },
    { t: "text", text: "TRANSYLVANIA · 1897", family: "cinzel", weight: 500, size: 36, ls: 12, x: W / 2, y: 1735, anchor: [0.5, 0.5], color: "#c9c0bc", opacity: sub * 0.8 },
    { t: "post", preset: "night", exposure: 0.35 * f },
  ];
}

const audio = [
  { src: "assets/pad.wav", atMs: 0, volume: 0.3 }, { src: "assets/pad.wav", atMs: 5000, volume: 0.3 },
  ...STRIKES.flatMap((s) => [{ src: "assets/whoomp.wav", atMs: s.ms + 120, volume: 1 }, { src: "assets/whoomp.wav", atMs: s.ms + 520, volume: 0.5 }]),
  { src: "assets/whoosh.wav", atMs: 4500, volume: 0.35 },
];
const frames = Array.from({ length: Math.ceil((TOTAL_MS / 1000) * FPS) }, (_, i) => frame((i / FPS) * 1000));
const spec = { width: W, height: H, fps: FPS, background: "#000", frames, audio };
if (process.env.GYMIA_RENDER_STUDIO) process.stdout.write(JSON.stringify(spec));
else {
  const out = fileURLToPath(new URL("./dracula-castle.json", import.meta.url));
  writeFileSync(out, JSON.stringify(spec));
  console.log(`wrote ${out} (${frames.length} frames)`);
}
