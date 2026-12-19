#!/usr/bin/env node
// Measure what the studio's "Edit with AI" costs on a fixed set of edits, so prompt, tool
// and model changes can be compared on the same work.
//
//   cargo build --release
//   node tools/ai-eval.mjs --label baseline --runs 2
//   GYMIA_AI_EFFORT=medium node tools/ai-eval.mjs --label medium --runs 2
//   node tools/ai-eval.mjs --compare baseline medium
//
// Every run edits a fresh copy of examples/ in a temp folder, so the repo is never changed.
// It uses the API key saved in the studio's Settings (or ANTHROPIC_API_KEY) and costs real
// money: roughly $0.10–0.40 a task with Opus. Results go to eval-out/<label>/: one usage
// line per task in usage.jsonl, results.json, and frames to look at in frames/.
// GYMIA_AI_MODEL and GYMIA_AI_EFFORT are passed through to the studio.

import { spawn } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
// GR_BIN runs another build (for example main, for a before/after).
const BIN = process.env.GR_BIN || join(ROOT, "target", "release", process.platform === "win32" ? "gymia-render.exe" : "gymia-render");
const OUT = join(ROOT, "eval-out");

// Each task: the scene, the request, an optional part (frames), a check on the edited
// source, and frames to save for a look.
const TASKS = [
  {
    id: "castle-text",
    scene: "castle-showcase.mjs",
    prompt: "Change the end card line \"Modelled in 60 lines of Sculta\" to \"Built in Rust, rendered in Rust\".",
    check: (src) => src.includes("Built in Rust, rendered in Rust") && !src.includes("Modelled in 60 lines of Sculta"),
    frames: [350],
  },
  {
    id: "castle-chip",
    scene: "castle-showcase.mjs",
    prompt: "Add a fourth chip \"MIT\" after the other chips on the end card.",
    check: (src) => /chip\(\s*["']MIT["']/.test(src),
    frames: [355],
  },
  {
    id: "motion-color",
    scene: "motion-showcase.mjs",
    prompt: "Make the big frame counter number orange (#ff8a3d).",
    check: (src) => /#ff8a3d/i.test(src),
    frames: [120, 150, 180],
  },
  {
    id: "motion-part",
    scene: "motion-showcase.mjs",
    prompt: "Make the headline type on twice as fast.",
    range: [0, 75],
    check: null,
    frames: [15, 30, 60],
  },
  {
    id: "dumbbell-speed",
    scene: "dumbbell-3d.mjs",
    prompt: "Slow the dumbbell's rotation to half its current speed.",
    check: null,
    frames: [30, 90],
  },
];

const args = process.argv.slice(2);
const opt = (name, def) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 ? args[i + 1] : def;
};

if (args.includes("--compare")) {
  compare(args.slice(args.indexOf("--compare") + 1));
} else {
  await run(opt("label", "run"), Number(opt("runs", "1")), opt("only", ""));
}

async function run(label, runs, only) {
  if (!existsSync(BIN)) throw new Error(`build first: cargo build --release (${BIN})`);
  const out = join(OUT, label);
  mkdirSync(join(out, "frames"), { recursive: true });
  const usageLog = join(out, "usage.jsonl");
  const results = existsSync(join(out, "results.json")) ? JSON.parse(readFileSync(join(out, "results.json"), "utf8")) : [];
  const tasks = TASKS.filter((t) => !only || only.split(",").includes(t.id));
  let port = 3300 + Math.floor(Math.random() * 500);
  for (let r = 1; r <= runs; r++) {
    for (const task of tasks) {
      const dir = mkdtempSync(join(tmpdir(), "gr-eval-"));
      cpSync(join(ROOT, "examples"), dir, { recursive: true, filter: (p) => !/[\\/]out([\\/]|$)/.test(p.slice(join(ROOT, "examples").length)) });
      const scene = join(dir, task.scene);
      const before = readFileSync(scene, "utf8");
      port += 1;
      const studio = spawn(BIN, ["studio", scene, "--no-open", "--port", String(port)], {
        env: { ...process.env, GYMIA_RENDER_USAGE: usageLog },
        stdio: ["ignore", "ignore", "pipe"],
      });
      let stderr = "";
      studio.stderr.on("data", (d) => (stderr += d));
      const base = `http://127.0.0.1:${port}`;
      const t0 = Date.now();
      let res;
      try {
        await waitFor(base);
        await post(`${base}/api/ai`, { prompt: task.prompt, frame: task.frames[0], range: task.range ?? null, asset: null });
        let status;
        do {
          await sleep(1500);
          status = await (await fetch(`${base}/api/ai`)).json();
        } while (status.running);
        const last = status.entries.at(-1) ?? {};
        const after = readFileSync(scene, "utf8");
        const loads = (await (await fetch(`${base}/api/reload`, { method: "POST" })).json()).error ? false : true;
        const frames = [];
        for (const f of task.frames) {
          const png = await fetch(`${base}/api/still?f=${f}`);
          if (png.ok) {
            const file = join(out, "frames", `${task.id}-r${r}-f${f}.png`);
            writeFileSync(file, Buffer.from(await png.arrayBuffer()));
            frames.push(file);
          }
        }
        res = {
          task: task.id,
          run: r,
          outcome: last.kind,
          changed: after !== before,
          loads,
          check: task.check ? task.check(after) : null,
          seconds: Math.round((Date.now() - t0) / 1000),
          usage: status.usage,
          reply: last.text,
          frames,
        };
      } catch (e) {
        res = { task: task.id, run: r, outcome: "harness-error", error: String(e), stderr: stderr.slice(-2000) };
      } finally {
        studio.kill();
        await sleep(300);
        rmSync(dir, { recursive: true, force: true });
      }
      results.push(res);
      writeFileSync(join(out, "results.json"), JSON.stringify(results, null, 2));
      const u = res.usage;
      console.log(
        `${task.id} #${r}: ${res.outcome}${res.check === false ? " (CHECK FAILED)" : ""}${res.loads === false ? " (DOES NOT LOAD)" : ""}` +
          (u ? ` · ${u.calls} calls · ${tok(u.input + u.cacheRead + u.cacheWrite)} in · ${tok(u.output)} out · $${(u.cost ?? 0).toFixed(3)} · ${res.seconds}s` : ""),
      );
    }
  }
  console.log(`\n${summary(label, results)}\nFrames: ${join(out, "frames")}`);
}

function compare(labels) {
  for (const label of labels) {
    const file = join(OUT, label, "results.json");
    if (!existsSync(file)) {
      console.log(`${label}: no results (${file})`);
      continue;
    }
    console.log(summary(label, JSON.parse(readFileSync(file, "utf8"))));
  }
}

function summary(label, results) {
  const ok = results.filter((r) => r.usage);
  const med = (f) => {
    const v = ok.map(f).sort((a, b) => a - b);
    return v.length ? v[Math.floor(v.length / 2)] : 0;
  };
  const sum = (f) => ok.reduce((a, r) => a + f(r), 0);
  const passed = results.filter((r) => r.outcome === "done" && r.loads && r.check !== false).length;
  return [
    `${label}: ${results.length} runs, ${passed} done + loading + passing checks`,
    `  cost  total $${sum((r) => r.usage.cost ?? 0).toFixed(2)} · median $${med((r) => r.usage.cost ?? 0).toFixed(3)} / task`,
    `  calls median ${med((r) => r.usage.calls)} · output median ${tok(med((r) => r.usage.output))} (thinking ${tok(med((r) => r.usage.thinking))}) · input median ${tok(med((r) => r.usage.input + r.usage.cacheRead + r.usage.cacheWrite))} · time median ${med((r) => r.seconds)}s`,
  ].join("\n");
}

function tok(n) {
  return n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n);
}

async function waitFor(base) {
  for (let i = 0; i < 100; i++) {
    try {
      const r = await fetch(`${base}/api/meta`);
      if (r.ok) return;
    } catch {
      /* not up yet */
    }
    await sleep(200);
  }
  throw new Error("the studio did not start");
}

async function post(url, body) {
  const r = await fetch(url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
  if (!r.ok) throw new Error(`${url}: ${r.status} ${await r.text()}`);
  return r.json();
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}
