// A 3 s, 1080x1920 title card.
//   gymia-render studio examples/title-card.mjs      live preview, reloads on save
//   node examples/title-card.mjs && gymia-render examples/title-card.json -o title-card.mp4
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const W = 1080, H = 1920, FPS = 30, TOTAL_MS = 3000;

const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const easeOut = (t) => 1 - Math.pow(1 - clamp(t), 3);
/** Overshooting spring-ish ease for pop-ins. */
const backOut = (t) => { const c = 1.7; const x = clamp(t) - 1; return 1 + (c + 1) * x * x * x + c * x * x; };
/** 0..1 progress of `ms` inside [start, start + dur]. */
const at = (ms, start, dur) => clamp((ms - start) / dur);

const background = {
  t: "rect", x: 0, y: 0, w: W, h: H,
  fill: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 1, y1: 1, stops: [[0, "#1b1035"], [0.55, "#3a1c71"], [1, "#d76d77"]] },
};

const glow = (ms) => ({
  t: "rect", x: W / 2 - 500, y: 520, w: 1000, h: 1000,
  opacity: 0.55 + 0.15 * Math.sin(ms / 400),
  fill: { kind: "radial", cx: 500, cy: 500, r: 500, stops: [[0, "#ffaf7b88"], [1, "#ffaf7b00"]] },
});

const chip = (label, ms, delay) => {
  const p = at(ms, delay, 400);
  return {
    t: "box", pad: [18, 34, 18, 34], r: 999, bg: "#ffffff22", border: { w: 2, color: "#ffffff55" },
    opacity: p, ty: 40 * (1 - easeOut(p)),
    children: [{ t: "text", text: label, size: 40, weight: 700, color: "#fff" }],
  };
};

function frame(ms) {
  const title = at(ms, 150, 700);
  const sub = at(ms, 650, 500);
  return [
    background,
    glow(ms),
    {
      t: "text", text: "Render video\nwithout a browser", x: W / 2, y: 760, w: 940, anchor: [0.5, 0.5],
      size: 104, weight: 800, lh: 1.05, color: "#fff", align: "center",
      scale: 0.6 + 0.4 * backOut(title), opacity: clamp(title * 2),
      shadow: { dy: 8, blur: 30, color: "#00000066" },
    },
    {
      t: "text", text: "JSON scene in, MP4 out", x: W / 2, y: 1010, anchor: [0.5, 0.5],
      size: 48, weight: 600, color: "#ffd9c2", opacity: sub, ty: 30 * (1 - easeOut(sub)),
    },
    {
      t: "box", x: W / 2, y: 1200, anchor: [0.5, 0], dir: "row", gap: [0, 20], wrap: true, w: 900, justify: "center",
      children: [chip("Rust", ms, 1100), chip("Parallel frames", ms, 1250), chip("ffmpeg", ms, 1400)],
    },
  ];
}

const frames = Array.from({ length: Math.ceil((TOTAL_MS / 1000) * FPS) }, (_, f) => frame((f / FPS) * 1000));
// Sound: a low hit as the title lands, a pop for each chip (files in examples/assets).
const audio = [
  { src: "assets/whoomp.wav", atMs: 150, volume: 0.9 },
  ...[1100, 1250, 1400].map((atMs) => ({ src: "assets/pop.wav", atMs, volume: 0.7 })),
];
const spec = { width: W, height: H, fps: FPS, background: "#000", frames, audio };
if (process.env.GYMIA_RENDER_STUDIO) {
  // The studio reads the spec from stdout.
  process.stdout.write(JSON.stringify(spec));
} else {
  const out = fileURLToPath(new URL("./title-card.json", import.meta.url));
  writeFileSync(out, JSON.stringify(spec));
  console.log(`wrote ${out} (${frames.length} frames)`);
}
