// __TITLE__: a new gymia-render scene. Describe what you want in the studio's AI prompt,
// or edit this file: the studio reloads the preview on save.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
// Easing, springs, split-text staggers, transitions, captions, audio, presets: see gymia/anim.mjs.
import { splitIn, unitCount, progress, ease } from "./gymia/anim.mjs";

const W = 1080, H = 1920, FPS = 30, TOTAL_MS = 3000;
const TITLE = "__TITLE__";

const background = {
  t: "rect", x: 0, y: 0, w: W, h: H,
  fill: { kind: "linear", rel: true, x0: 0, y0: 0, x1: 0, y1: 1, stops: [[0, "#101828"], [1, "#1d2939"]] },
};

function frame(ms) {
  return [
    { t: "group", layer: "Background", children: [background] },
    {
      t: "group", layer: "Title", children: [{
        t: "text", text: TITLE, x: W / 2, y: H / 2, w: 940, anchor: [0.5, 0.5],
        size: 96, weight: 800, color: "#fff", align: "center",
        split: "char", each: splitIn(ms, unitCount(TITLE), { start: 200, each: 35, dur: 600, e: ease.backOut }),
      }],
    },
  ];
}

const frames = Array.from({ length: Math.ceil((TOTAL_MS / 1000) * FPS) }, (_, f) => frame((f / FPS) * 1000));
const post = { contrast: 1.05, vignette: 0.25, grain: 0.03 }; // finishing grade
const spec = { post, width: W, height: H, fps: FPS, background: "#000", frames, audio: [] };
if (process.env.GYMIA_RENDER_STUDIO) {
  // The studio reads the spec from stdout.
  process.stdout.write(JSON.stringify(spec));
} else {
  const out = fileURLToPath(new URL(import.meta.url.replace(/\.mjs$/, ".json")));
  writeFileSync(out, JSON.stringify(spec));
  console.log(`wrote ${out} (${frames.length} frames)`);
}
