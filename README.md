# gymia-render

**Render video without a browser.** Describe each frame as JSON, get an MP4 back.
Written in Rust (tiny-skia, resvg, rustybuzz), with frames rendered in parallel and encoded by ffmpeg.

It's a faster alternative to rendering motion graphics with Chromium (Remotion,
Puppeteer, Playwright frame capture). There's no browser to start, no page to
load and no screenshot per frame.

| Video (16-thread laptop)            | gymia-render | Chromium-based |
| ----------------------------------- | ------------ | -------------- |
| Promo, 879 frames, 1080×1920        | **15 s**     | 46 s (Remotion) |
| Countdown reel, 507 frames          | **12 s**     | 31 s (Playwright) |

These renders reach SSIM 0.97–0.99 against the browser-rendered originals. The
rasteriser alone runs at 100–115 frames per second; most of the remaining time is
the x264 encode.

Built at [GymiaFit](https://gymia.fit), where it renders the app's daily social reels.

## Install

You need [ffmpeg](https://ffmpeg.org/download.html) on your `PATH` and a
[Rust toolchain](https://rustup.rs).

```sh
cargo install --git https://github.com/gymia-fit/gymia-render
```

The binary looks for fonts in a `fonts/` folder next to itself, then in the
crate folder. Set `GYMIA_RENDER_FONTS` or pass `--fonts DIR` to use your own.

## Quick start

```sh
git clone https://github.com/gymia-fit/gymia-render && cd gymia-render
cargo build --release
node examples/title-card.mjs                                   # writes examples/title-card.json
./target/release/gymia-render examples/title-card.json -o title-card.mp4
```

```sh
gymia-render spec.json -o out.mp4             # MP4 with audio
gymia-render spec.json --still 45 -o f.png    # one frame as PNG
gymia-render spec.json --stills 0,45 -o dir/  # several frames
gymia-render spec.json --bench                # rasterise only, print fps
```

Other flags: `--threads N`, `--no-audio`, `--ffmpeg PATH`, `--raw` / `--raw-yuv`
(write raw frames to stdout instead of encoding).

For AI agents, `spec` prints a compact reference ([`docs/llms.txt`](docs/llms.txt)):

```sh
gymia-render spec                 # compact reference
gymia-render spec --full          # full typed spec
gymia-render spec --presets       # preset values
```

## Studio

A local preview app, started from the same binary:

```sh
gymia-render studio examples
```

![gymia-render studio](docs/studio.png)

- **Projects.** The studio opens on a grid of every scene in the folders you pass
  (the current folder if you pass none), each with a thumbnail. Each project has
  its own URL (`/p/intro.mjs#f=120`), so links, back and forward work. "New
  project" starts a scene from a template.
- **Live reload.** Save the scene and the preview updates. Errors appear over the
  preview while the last good version stays on screen.
- **Timeline.** Scrub, play at full frame rate, step one frame at a time and loop.
- **Sound.** The scene's audio tracks are mixed for the preview and play in sync
  with the picture, with a waveform on the timeline and a mute button.
- **Assets.** The 3D models, images, videos and sounds in the project's folder,
  with the ones the video uses marked. Open one to view it (turn 3D models by
  dragging, play videos and sounds), replace the file, or add new ones.
- **Safe zones.** For 9:16 video, an overlay marks the area TikTok, Reels and
  Shorts keep clear of their buttons and captions (approximate).
- **Export.** Render the MP4 with one click, watch it and download it.
- **Edit with AI.** Describe a change and Claude edits the scene, checks it loads
  and looks at the frames it changed. Select a part of the timeline to change
  only that part, or open an asset and choose "Change with AI". It reads and
  edits code only through [codemap](https://github.com/gymia-fit/codemap) (a map
  of signatures, then one declaration at a time), so it never reads whole files.
  Needs `codemap` on PATH (`cargo install --git https://github.com/gymia-fit/codemap`)
  and an Anthropic API key, entered in Settings (saved in your user config
  folder) or set as `ANTHROPIC_API_KEY`. API usage is billed to your Anthropic
  account. Build without it: `--no-default-features`.

### Desktop app (Windows)

The studio also ships as an installable app: it keeps your projects in
`Documents\Gymia Render` (starting you off with one) and opens in its own window.
Build the installer from `desktop/` with the [Tauri CLI](https://v2.tauri.app):

```sh
cargo install tauri-cli --version "^2" --locked
cd desktop
cargo tauri build
```

This builds `gymia-render` too and writes the installers to
`desktop/target/release/bundle/` (`nsis/*-setup.exe` and `msi/*.msi`). Like the
command line, the app needs `ffmpeg` on PATH to export MP4s, Node.js for `.mjs`
scenes, and `codemap` for Edit with AI.

The scene can be a spec JSON file or a script. Scripts (`.mjs`, `.js`, or `.ts` on
Node 22.6+) run again on every save, with `GYMIA_RENDER_STUDIO=1` set, and print
the spec JSON to stdout:

```js
if (process.env.GYMIA_RENDER_STUDIO) process.stdout.write(JSON.stringify(spec));
else writeFileSync("scene.json", JSON.stringify(spec));
```

Any other build step works with `--cmd "python make_scene.py"`. Other options:
`--port N` (default 3210) and `--no-open`. The studio only listens on
127.0.0.1. Rendered files go to an `out/` folder next to the scene.

## How it works

The spec is **immediate mode**. `frames[i]` holds the full list of nodes for frame
`i`, so all animation maths stays in your own code (JS, Python, anything that
writes JSON), much like a React component reading the current frame.
gymia-render only lays out, draws and encodes.

```js
const frames = Array.from({ length: 90 }, (_, f) => [
  { t: "rect", w: 1080, h: 1920, fill: "#1b1035" },
  { t: "text", text: "Hello", x: 540, y: 960, anchor: [0.5, 0.5], size: 120, weight: 800,
    opacity: Math.min(1, f / 15), scale: 0.8 + 0.2 * Math.min(1, f / 15) },
]);
writeFileSync("hello.json", JSON.stringify({ width: 1080, height: 1920, fps: 30, frames }));
```

When consecutive frames start with the same nodes (a static background, say), those layers are drawn once
and reused. The output is identical.

TypeScript types for the whole spec are in [`ts/spec.ts`](ts/spec.ts).

## Spec

Top level: `{ width, height, fps, background?, assetsDir?, defs?, frames, audio?, encode? }`.
Relative asset paths resolve against `assetsDir`, else the spec file's folder.

| `t`     | What it draws                                                                                                                       |
| ------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `group` | Children with a transform (`tx, ty, scale, rot` about absolute `ox, oy`), opacity and an optional rounded `clip`                    |
| `rect`  | `x, y, w, h`, radius (one value or four corners), fill (colour, linear or radial gradient), border, CSS-style box shadows           |
| `image` | PNG, JPEG or WebP at `x, y, w, h`, optional corner radius                                                                           |
| `svg`   | Inline markup (`svg`) or a file (`src`), rasterised at device resolution                                                            |
| `video` | A clip at `time` seconds into the source, `fit: contain / cover / fill`, optional loop                                              |
| `model` | A 3D model (`.glb` / `.gltf`) at `x, y, w, h`: rotation, zoom, pan, studio lighting, per-part move / rotate / recolour / hide  |
| `box`   | Flexbox subset: row/col, wrap, gap, justify, align, padding, margin, background, border, shadows, `clip`; placed by `x, y, anchor`  |
| `text`  | Shaped text with fallback fonts and emoji, weight, line height, letter spacing, uppercase, wrapping, alignment, per-line background, glow shadow, `\n` line breaks |
| `use`   | A node from `defs` by `id`                                                                                                          |

Every node also takes `tx, ty, scale, rot, origin, opacity`, applied like CSS
`translate rotate scale` about `origin`. Opacity on a node with children renders
through an offscreen layer, as in CSS.

**Audio:** `{ src, atMs, volume | envelope: [[ms, gain], ...], trimMs }`. Delays are sample-exact at 48 kHz.

**Encode:** `{ crf (18), preset ("veryfast"), pixFmt: "yuv420p" (bt709 tv) | "yuvj420p" (bt601 full), audioBitrate, encoder, extra: [ffmpeg args] }`.

`encoder` (or `--encoder`): `"x264"` (default, same output everywhere), `"auto"`
(the first hardware H.264 encoder that actually works here: NVIDIA NVENC, AMD AMF,
Intel Quick Sync, then Windows Media Foundation, else x264), or one of `"nvenc"`,
`"amf"`, `"qsv"`, `"mf"`. `crf` maps to each encoder's constant-quality setting.

## 3D models

A `model` node draws a glTF 2.0 file (`.glb` / `.gltf`), lit the way Blender's
EEVEE lights a scene, on the CPU, then composited like any image:

- **Principled-style materials** from the file's PBR factors: Lambert diffuse,
  GGX specular with Smith visibility, Fresnel and multiscatter energy
  compensation.
- **Maps.** glTF base colour, metallic-roughness, normal, emissive and occlusion
  maps are read, with UVs, vertex colours and tangents.
- **World lighting from an HDRI**: the built-in `"studio"` (softboxes and a
  strip light), a plain `"#rrggbb"`, or any equirectangular `.hdr` in Blender's
  mapping, so a Poly Haven HDRI lights the model as it would in Blender.
- **Lights**: suns with soft shadows from their angle (like a Blender sun), and point
  lights. Point lights cast shadows unless `shadow: false`.
- **Ambient occlusion**, a **shadow-catcher floor** that drops only the shadow
  onto whatever 2D background sits behind, and Blender's **AgX** view transform.

```json
{ "t": "model", "src": "3d/dumbbell.glb", "x": 0, "y": 360, "w": 1080, "h": 1080,
  "rotX": 20, "rotY": -35, "zoom": 0.9,
  "env": "studio", "lights": [{ "dir": [-0.45, 0.75, 0.5], "strength": 2, "angle": 8 }],
  "floor": { "y": 0.8 },
  "parts": { "head_l": { "offset": [-1.2, 0, 0], "rot": [180, 0, 0] } } }
```

Animate it the same way as everything else: change `rotY`, `zoom`, `pan` or a
part's `offset` per frame. Every named glTF node is a part.

**GPU.** When the machine has a GPU (Vulkan, Metal or DX12, through
[wgpu](https://wgpu.rs)), models render there with the same passes and shading;
otherwise on the CPU. Both give the same image (mean difference under 1/255).
On an integrated AMD Radeon the 6.5 s dumbbell reel renders in 11 s instead of
32 s, and a studio preview frame in about 60 ms instead of 470 ms. `--gpu off`
(or `GYMIA_RENDER_GPU=off`) forces the CPU; `--gpu on` also accepts software
adapters. Servers without a GPU just use the CPU path. Surface detail, model fog, point-light
shadows and glow currently render on the CPU path, so frames that use them skip the GPU.

To check the shading against Blender, `gymia-render studio-env studio.hdr` writes
the built-in world as a `.hdr`. Lit with it, the same model, camera and sun
render within about 10% per region of a Cycles path-traced reference.

[`examples/dumbbell-3d.mjs`](examples/dumbbell-3d.mjs) is a 6.5 s reel built this way.
Its model, [`examples/3d/dumbbell.sculta`](examples/3d/dumbbell.sculta), is 14 lines
of [Sculta](https://github.com/wrong-nebula/sculta), a code-first 3D modeller
designed for AI agents:

```sh
sculta eval --strict --scene --out dumbbell.glb dumbbell.sculta
```

Any tool that exports `.glb` works (Blender, Sculta, online converters).

### Surface detail

Parts can get a procedural or image surface. No UVs are needed. Set these in `parts`:

- `surface`: `masonry`, `rock`, `slate`, `wood`, `metal`, `ground` or `window`.
  `surfaceScale` sets the feature size, `bump` the relief (1 by default) and `wear`
  (0 to 1) the grime, streaks and moss. `window` is leaded glass with one brightness
  per window, so set `emissive` too.
- `texture`: an image projected from three sides. `texSize` sets the model units per
  repeat. `normalMap` and `roughMap` take images in the same way.
- `glow` (0.3 to 1): an emissive part lights the surfaces around it.

```json
{ "t": "model", "src": "3d/castle.glb", "x": 0, "y": 0, "w": 1080, "h": 1080,
  "parts": {
    "walls": { "surface": "masonry", "surfaceScale": 1.5, "bump": 0.8, "wear": 0.4 },
    "roof": { "surface": "slate" },
    "windows": { "surface": "window", "emissive": "#ff9a48", "glow": 0.5 }
  } }
```

### Fog and light shafts

The model's `fog` field fills the space around the model. Distances are in
bounding-sphere radii.

- `color`, `density`, `start` and `height` set the haze.
- `scatter` above 0 adds light shafts from the suns.
- `anisotropy` shapes the scatter.

```json
{ "fog": { "color": "#9fb4d8", "density": 0.15, "start": 1, "scatter": 0.6, "anisotropy": 0.5 } }
```

## Presets

`preset` fills every field you leave out. Fields you set win, and objects merge, so
you only change what differs.

- **Model lighting** (on a `model` node): `moonlit`, `storm-night`, `golden-hour`,
  `overcast`, `studio`. Each sets the lights, world, ambient, exposure and fog.
- **Particles** (on a `particles` node): `rain`, `snow`, `embers`, `fire`, `smoke`,
  `mist`, `clouds`, `stars`, `dust`. Sizes scale to the canvas.
- **Post** (on the spec or a `post` node): `cinematic`, `night`, `film`, `clean`.

Preset values written as `"W*0.5"` or `"H*1.2"` scale with the spec's width and height.
`gymia-render spec --presets` prints every preset's values.

## Fonts

Fonts are `<family>-<weight>.ttf` files, e.g. `inter-400.ttf`, `inter-700.ttf`.
An optional `fonts.json` in the same folder sets the default family and fallbacks:

```json
{ "default": "archivo", "fallbacks": { "archivo": ["golos"] } }
```

Here Golos covers the Cyrillic that Archivo lacks. A text node with an empty or
unknown `family` uses the default. Weights match like CSS (900 falls back to 800).
The colour-emoji font is always the last fallback: Segoe UI Emoji on Windows,
Noto Color Emoji on Linux, or set `GYMIA_RENDER_EMOJI_FONT`.

The bundled fonts are [Archivo](https://fonts.google.com/specimen/Archivo) and
[Golos Text](https://fonts.google.com/specimen/Golos+Text), both under the SIL
Open Font License ([`fonts/OFL.txt`](fonts/OFL.txt)).

## Debugging

`GR_PROF=1` with `--bench` prints timings per root node. `GR_NOPREFIX=1` turns off
layer reuse (for A/B checks). `GR_NOSHADOW`, `GR_NOCLIP` and `GR_SLOWIMG` switch off
individual fast paths.

## Roadmap

- TypeScript SDK with keyframes and easing helpers
- GPU compositing for the 2D layers

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
Bundled fonts are under the SIL Open Font License 1.1.
