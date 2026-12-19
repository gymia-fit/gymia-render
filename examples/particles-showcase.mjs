// A 6 s, 1080x1920 particle showcase: a campfire on a hill at night.
//   gymia-render studio examples                       live preview
//   node examples/particles-showcase.mjs && gymia-render examples/particles-showcase.json -o particles.mp4
//
// Every effect is one `particles` node. Particles are stateless (a closed-form function
// of `time`), so the scene only passes its clock; scrubbing and parallel rendering work.
// The planes sit at camera depths, so snow near the lens is big, fast and out of focus.
import { writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const W = 1080, H = 1920, FPS = 30, TOTAL_MS = 6000;
const FIRE = [W / 2, 1545]; // on the hill top
const ease = (x) => 0.5 - 0.5 * Math.cos(Math.PI * Math.min(1, Math.max(0, x)));
const layer = (name, depth, children) => ({ t: "group", layer: name, depth, children });

function frame(ms) {
  const s = ms / 1000, p = ease(ms / TOTAL_MS);
  const sparksAt = 3.2; // a log settles: burst of sparks
  return [
    { t: "camera", x: -60 + 120 * p, y: 40 * p, z: 120 * p, focus: 0, aperture: 4, fogColor: "#0c1430", fog: 0.25, fogStart: 300 },
    layer("Sky", 3000, [
      { t: "rect", x: -800, y: -800, w: W + 1600, h: H + 1600, fill: { kind: "linear", x0: 0, y0: 0, x1: 0, y1: H, stops: [[0, "#060a1c"], [1, "#1a2346"]] } },
      // Stars: a burst that never dies, twinkling via soft sprites.
      { t: "particles", time: 1, seed: 3, burst: 260, shape: "rect", x: W / 2, y: H / 2 - 300, w: W + 1400, h: H, life: [99, 99], size: [2, 5], sprite: "soft", colors: ["#e8eeff"], fadeIn: 0, fadeOut: 0, opacity: 0.8 },
    ]),
    layer("Snow far", 900, [
      { t: "particles", time: s + 8, seed: 11, rate: 70, shape: "line", x: W / 2, y: -300, w: W + 1600, angle: 90, spread: 20, speed: [60, 110], life: [14, 18], size: [3, 6], turbulence: 30, turbulenceFreq: 0.3, wind: [25, 0], colors: ["#dfe8ff"], sprite: "soft" },
    ]),
    layer("Hill", 0, [
      { t: "svg", svg: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${W + 800} 900"><path d="M0 420 Q ${(W + 800) / 2} 160 ${W + 800} 420 L ${W + 800} 900 L 0 900 Z" fill="#05070f"/></svg>`, x: -400, y: 1240, w: W + 800, h: 900 },
      // Fire glow on the ground.
      { t: "rect", x: FIRE[0] - 420, y: FIRE[1] - 420, w: 840, h: 840, fill: { kind: "radial", cx: 420, cy: 420, r: 420, stops: [[0, `rgba(255,140,50,${0.35 + 0.05 * Math.sin(s * 13)})`], [1, "rgba(255,90,20,0)"]] } },
      // Flames: many short-lived additive soft blobs rising and shrinking.
      { t: "particles", time: s + 2, seed: 1, rate: 90, shape: "circle", x: FIRE[0], y: FIRE[1], w: 110, angle: -90, spread: 25, speed: [120, 220], life: [0.5, 0.9], gravity: [0, -120], drag: 1.2, turbulence: 14, turbulenceFreq: 2.5, size: [45, 75], sizeEnd: 0.2, colors: ["rgba(255,214,140,0.55)", "rgba(255,140,50,0.5)", "rgba(230,60,15,0.4)", "rgba(90,15,0,0)"], fadeIn: 0.15, fadeOut: 0.5, sprite: "soft", blend: "add" },
      // Embers: small sparks drifting up and wandering.
      { t: "particles", time: s + 4, seed: 2, rate: 18, shape: "circle", x: FIRE[0], y: FIRE[1] - 40, w: 60, angle: -90, spread: 40, speed: [80, 180], life: [1.8, 3.2], gravity: [0, -30], drag: 0.6, turbulence: 40, turbulenceFreq: 0.8, size: [4, 7], sizeEnd: 0.3, colors: ["#fff1b0", "#ff8a2a", "#a02400"], sprite: "spark", streak: 0.04, blend: "add" },
      // Spark burst when the log settles.
      { t: "particles", time: s - sparksAt, seed: 5, burst: 70, x: FIRE[0], y: FIRE[1] - 30, angle: -90, spread: 130, speed: [300, 750], life: [0.6, 1.3], gravity: [0, 900], drag: 0.8, size: [3, 6], colors: ["#ffffff", "#ffd27a", "#ff6a1a"], fadeIn: 0, fadeOut: 0.4, sprite: "spark", streak: 0.03, blend: "add" },
      // Smoke above the flames.
      { t: "particles", time: s + 6, seed: 4, rate: 10, shape: "circle", x: FIRE[0], y: FIRE[1] - 220, w: 60, angle: -90, spread: 20, speed: [60, 90], life: [3, 4.5], wind: [30, 0], turbulence: 40, turbulenceFreq: 0.4, size: [80, 120], sizeEnd: 3, colors: ["rgba(90,90,110,0.35)", "rgba(60,60,80,0)"], fadeIn: 0.2, fadeOut: 0.5, sprite: "soft" },
    ]),
    layer("Snow near", -500, [
      { t: "particles", time: s + 8, seed: 12, rate: 14, shape: "line", x: W / 2, y: -400, w: W + 1000, angle: 90, spread: 20, speed: [180, 260], life: [10, 12], size: [8, 14], turbulence: 50, turbulenceFreq: 0.25, wind: [40, 0], colors: ["#ffffff"], sprite: "soft" },
    ]),
    { t: "text", text: "Particles", x: W / 2, y: 260, anchor: [0.5, 0.5], size: 96, weight: 700, color: "#ffe3b8", opacity: ease((ms - 400) / 800) },
  ];
}

const frames = Array.from({ length: Math.ceil((TOTAL_MS / 1000) * FPS) }, (_, f) => frame((f / FPS) * 1000));
const spec = { width: W, height: H, fps: FPS, background: "#000", frames };
if (process.env.GYMIA_RENDER_STUDIO) {
  process.stdout.write(JSON.stringify(spec));
} else {
  const out = fileURLToPath(new URL("./particles-showcase.json", import.meta.url));
  writeFileSync(out, JSON.stringify(spec));
  console.log(`wrote ${out} (${frames.length} frames)`);
}
