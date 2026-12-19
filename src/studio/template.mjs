// __TITLE__: a new gymia-render scene. Describe what you want in the studio's AI prompt,
// or edit this file: the studio reloads the preview on save.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const W = 1080, H = 1920, FPS = 30, TOTAL_MS = 3000;

const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const easeOut = (t) => 1 - Math.pow(1 - clamp(t), 3);
/** 0..1 progress of `ms` inside [start, start + dur]. */
const at = (ms, start, dur) => clamp((ms - start) / dur);

const background = {
  t: "rect", x: 0, y: 0, w: W, h: H,
  fill: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 0, y1: 1, stops: [[0, "#101828"], [1, "#1d2939"]] },
};

function frame(ms) {
  const p = at(ms, 200, 600);
  return [
    background,
    {
      t: "text", text: "__TITLE__", x: W / 2, y: H / 2, w: 940, anchor: [0.5, 0.5],
      size: 96, weight: 800, color: "#fff", align: "center",
      opacity: p, ty: 40 * (1 - easeOut(p)),
    },
  ];
}

const frames = Array.from({ length: Math.ceil((TOTAL_MS / 1000) * FPS) }, (_, f) => frame((f / FPS) * 1000));
const spec = { width: W, height: H, fps: FPS, background: "#000", frames, audio: [] };
if (process.env.GYMIA_RENDER_STUDIO) {
  // The studio reads the spec from stdout.
  process.stdout.write(JSON.stringify(spec));
} else {
  const out = fileURLToPath(new URL(import.meta.url.replace(/\.mjs$/, ".json")));
  writeFileSync(out, JSON.stringify(spec));
  console.log(`wrote ${out} (${frames.length} frames)`);
}
