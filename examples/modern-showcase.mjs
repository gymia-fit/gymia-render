// An 8 s, 1080x1920 tour of the "modern finishing" features.
//   node examples/modern-showcase.mjs && gymia-render examples/modern-showcase.json -o modern.mp4
//
//   0.0 s  Animated noise backdrop, a conic ring that draws itself on with bloom, a title
//          that rises letter by letter (gradient fill + outline), a screen-blended light leak,
//          a frosted-glass card with a lower third and a counter.
//   3.4 s  Whip transition (motion blur + blur effect).
//   3.8 s  Big letters used as a matte over moving colour, a star morphing into a circle,
//          word-by-word captions, an exposure flash on each "beat".
//   Whole video: motion blur (6 sub-frames), contrast, vignette, grain, chromatic aberration.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  clamp, ease, progress, spring, splitIn, unitCount, transition, captions, polygon, shapePoints,
  morph, lowerThird, countUp, motionBlurFrames, drawOn, interpolate, noise,
} from "../ts/anim.mjs";

const W = 1080, H = 1920, FPS = 30, TOTAL_MS = 8000;
const CUT = 3400, XF = 450;
const VIOLET = "#8b6cff", PEACH = "#ffb38a", MINT = "#7ef0c8";

function sceneA(ms) {
  const s = ms / 1000;
  const ring = progress(ms, 300, 1400, ease.inOut);
  const title = "MOVE BETTER";
  return [
    // Organic animated backdrop.
    { t: "rect", x: 0, y: 0, w: W, h: H, fill: { kind: "noise", scale: 520, octaves: 4, time: s * 0.35, seed: 4, stops: [[0, "#0b0a1a"], [0.55, "#1d1540"], [1, "#3b2a7a"]] } },
    // Light leak: soft warm blob, screen-blended, drifting.
    { t: "rect", x: -300 + 260 * s, y: 200, w: 1100, h: 1100, blend: "screen", opacity: 0.55,
      fill: { kind: "radial", cx: 550, cy: 550, r: 550, stops: [[0, "#ff8a5c"], [1, "rgba(255,120,60,0)"]] } },
    // Conic ring drawing on, with bloom.
    { t: "group", effects: [{ glow: { radius: 40, strength: 1.2, threshold: 0.2 } }], children: [
      { t: "path", d: circle(W / 2, 760, 300), stroke: { w: 26, cap: "round",
        color: { kind: "conic", cx: W / 2, cy: 760, angle: -90 + s * 40, stops: [[0, VIOLET], [0.5, MINT], [1, VIOLET]] } },
        trim: [0, ring, -0.25] },
    ] },
    { t: "text", text: countUp(ms, 87, { startMs: 400, dur: 1500 }) + "%", x: W / 2, y: 760, anchor: [0.5, 0.5], size: 150, weight: 800, color: "#fff" },
    // Kinetic title: letters rise with a spring-ish back ease, gradient fill + outline.
    { t: "text", text: title, x: W / 2, y: 1240, anchor: [0.5, 0.5], size: 120, weight: 900, align: "center",
      fill: { kind: "linear", x0: 0, y0: 0, x1: 900, y1: 0, stops: [[0, PEACH], [1, VIOLET]] },
      stroke: { w: 3, color: "#ffffff60" }, split: "char",
      each: splitIn(ms, unitCount(title), { start: 600, each: 45, dur: 700, e: ease.backOut, from: { ty: 120, opacity: 0, rot: 8 } }),
    },
    // Frosted glass card behind the lower third.
    { t: "box", x: 60, y: 1420, w: 960, h: 230, r: 36, backdrop: { blur: 30, saturate: 1.4, brightness: 1.1 },
      bg: "rgba(255,255,255,0.08)", border: { w: 2, color: "rgba(255,255,255,0.25)" },
      opacity: progress(ms, 1300, 500, ease.out), ty: 40 * (1 - progress(ms, 1300, 600, ease.expoOut)) },
    ...lowerThird(ms, { title: "Daily mobility", subtitle: "12 minutes, no equipment", x: 120, y: 1465, accent: MINT, inMs: 1500 }),
  ];
}

const words = "every rep counts when you show up".split(" ").map((text, i) => ({ text, startMs: CUT + 900 + i * 380, endMs: CUT + 900 + (i + 1) * 380 }));
const beats = [CUT + 900, CUT + 1660, CUT + 2420, CUT + 3180];

function sceneB(ms) {
  const s = ms / 1000;
  const m = clamp((Math.sin(s * 2.2) + 1) / 2);
  const star = polygon(shapePoints(10, W / 2, 1060, 170, { inner: 0.45 }));
  const round = polygon(shapePoints(10, W / 2, 1060, 140));
  return [
    { t: "rect", x: 0, y: 0, w: W, h: H, fill: "#07060c" },
    // Big letters as a window onto moving colour.
    { t: "group", mask: { t: "text", text: "FLOW", x: W / 2, y: 560, anchor: [0.5, 0.5], size: 330, weight: 900 }, children: [
      { t: "rect", x: 0, y: 0, w: W, h: 1000, fill: { kind: "conic", cx: W / 2 + 200 * Math.sin(s * 1.3), cy: 560, angle: s * 120, stops: [[0, PEACH], [0.33, VIOLET], [0.66, MINT], [1, PEACH]] } },
    ] },
    // Star morphing into a circle-ish shape, glowing.
    { t: "group", effects: [{ glow: { radius: 50, strength: 1.1 } }], children: [
      { t: "path", d: morph(star, round, ease.inOut(m)), fill: { kind: "linear", x0: 380, y0: 900, x1: 700, y1: 1220, stops: [[0, VIOLET], [1, MINT]] }, rot: s * 30 },
    ] },
    drawOn(ms, `M 160 1330 C 400 1260, 680 1400, 920 1330`, { startMs: CUT + 500, dur: 900, w: 10, color: "#ffffffcc" }),
    ...captions(words, ms, { y: 1500, highlight: "#ffd54a" }),
  ];
}

function frame(ms) {
  const p = clamp((ms - (CUT - XF / 2)) / XF);
  const body = p <= 0 ? sceneA(ms) : p >= 1 ? sceneB(ms) : transition("whip", p, sceneA(ms), sceneB(ms), { w: W, h: H, dir: "left" });
  // Exposure flash that decays after each beat.
  const since = Math.min(...beats.map((b) => (ms >= b ? ms - b : Infinity)));
  const flash = Number.isFinite(since) ? Math.exp(-since / 120) : 0;
  return [
    ...body,
    { t: "post", contrast: 1.1, saturation: 1.08, vignette: 0.3, grain: 0.04, chroma: 2 + 4 * flash, exposure: 0.6 * flash,
      bloom: { radius: 30, strength: 0.35, threshold: 0.7 } },
  ];
}

function circle(cx, cy, r) {
  return `M ${cx} ${cy - r} A ${r} ${r} 0 1 1 ${cx} ${cy + r} A ${r} ${r} 0 1 1 ${cx} ${cy - r}`;
}

const spec = { width: W, height: H, fps: FPS, background: "#000", ...motionBlurFrames(frame, { fps: FPS, totalMs: TOTAL_MS, samples: 6 }) };
if (process.env.GYMIA_RENDER_STUDIO) {
  process.stdout.write(JSON.stringify(spec));
} else {
  const out = fileURLToPath(new URL("./modern-showcase.json", import.meta.url));
  writeFileSync(out, JSON.stringify(spec));
  console.log(`wrote ${out} (${spec.frames.length} sub-frames)`);
}
