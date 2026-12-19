//! The JSON scene spec. The TS side evaluates its animation math per frame and
//! emits one node tree per frame (immediate mode, like a React render), so this
//! crate only lays out, rasterises and encodes. Field names are camelCase.

use serde::Deserialize;
use std::collections::HashMap;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spec {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    #[serde(default = "black")]
    pub background: String,
    /// Base dir for relative asset paths (images, svg files, audio).
    #[serde(default)]
    pub assets_dir: Option<String>,
    /// Reusable subtrees referenced by `{"t":"use","id":..}`.
    #[serde(default)]
    pub defs: HashMap<String, Node>,
    /// One list of root nodes per frame, painted in order.
    pub frames: Vec<Vec<Node>>,
    #[serde(default)]
    pub audio: Vec<AudioTrack>,
    #[serde(default)]
    pub encode: Encode,
    /// Whole-video finishing (grade, LUT, bloom, grain, vignette, chroma).
    #[serde(default)]
    pub post: Option<Post>,
    /// Motion blur: `frames` holds `samples` sub-frames per output frame (spread over the
    /// shutter) that are averaged. See anim.mjs `motionBlurFrames`.
    #[serde(default)]
    pub motion_blur: Option<MotionBlur>,
}

impl Spec {
    /// With motion blur, `frames` holds `samples` sub-frames per output frame: fold each
    /// run into one `Motion` node so the rest of the pipeline sees output frames only.
    pub fn fold_motion_blur(&mut self) {
        let Some(s) = self.motion_blur.as_ref().map(|m| m.samples as usize).filter(|s| *s > 1) else { return };
        let frames = std::mem::take(&mut self.frames);
        let mut out = Vec::with_capacity(frames.len() / s + 1);
        let mut it = frames.into_iter().peekable();
        while it.peek().is_some() {
            let chunk: Vec<Vec<Node>> = it.by_ref().take(s).collect();
            out.push(vec![Node::Motion(chunk)]);
        }
        self.frames = out;
    }
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MotionBlur {
    pub samples: u32,
}

fn black() -> String {
    "#000".into()
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrack {
    pub src: String,
    /// Timeline start in ms.
    #[serde(default)]
    pub at_ms: f64,
    #[serde(default = "one")]
    pub volume: f64,
    /// Piecewise-linear volume envelope `[[ms, gain], ...]` on the timeline; overrides `volume`.
    #[serde(default)]
    pub envelope: Vec<[f64; 2]>,
    /// Seek into the source (ms).
    #[serde(default)]
    pub trim_ms: f64,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Encode {
    pub crf: u32,
    pub preset: String,
    /// "yuvj420p" (Remotion's jpeg-frame output) or "yuv420p" (bt709 tv range).
    pub pix_fmt: String,
    pub audio_bitrate: String,
    /// "x264" (default), "auto" (first working hardware encoder, else x264),
    /// "nvenc", "amf", "qsv", "mf", or any ffmpeg encoder name.
    pub encoder: String,
    pub extra: Vec<String>,
}

impl Default for Encode {
    fn default() -> Self {
        Self { crf: 18, preset: "veryfast".into(), pix_fmt: "yuv420p".into(), audio_bitrate: "320k".into(), encoder: "x264".into(), extra: vec![] }
    }
}

fn one() -> f64 {
    1.0
}
fn onef() -> f32 {
    1.0
}
fn half() -> [f32; 2] {
    [0.5, 0.5]
}

/// Transform + opacity shared by every node. CSS order:
/// `translate(tx,ty) rotate(rot) scale(scale)` about `origin` (fraction of own size).
#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Fx {
    /// position:absolute inside a box: placed at its own x,y,anchor against the box's border box.
    #[serde(default)]
    pub abs: bool,
    #[serde(default)]
    pub tx: f32,
    #[serde(default)]
    pub ty: f32,
    #[serde(default = "onef")]
    pub scale: f32,
    #[serde(default)]
    pub rot: f32,
    #[serde(default = "half")]
    pub origin: [f32; 2],
    #[serde(default = "onef")]
    pub opacity: f32,
    /// How the node mixes with what is under it: normal, multiply, screen, overlay, darken,
    /// lighten, colorDodge, colorBurn, hardLight, softLight, difference, exclusion, hue,
    /// saturation, color, luminosity, add.
    #[serde(default)]
    pub blend: Option<String>,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum Radius {
    One(f32),
    Four([f32; 4]),
}
impl Default for Radius {
    fn default() -> Self {
        Radius::One(0.0)
    }
}
impl Radius {
    pub fn corners(&self) -> [f32; 4] {
        match self {
            Radius::One(r) => [*r; 4],
            Radius::Four(r) => *r,
        }
    }
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum Paint {
    Color(String),
    Grad(Gradient),
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Gradient {
    /// "radial" (cx, cy, r), "linear" (x0,y0 -> x1,y1), "conic" (cx, cy, angle) or
    /// "noise" (scale, seed, octaves, time; stops map the noise value 0..1); local px.
    pub kind: String,
    #[serde(default)]
    pub cx: f32,
    #[serde(default)]
    pub cy: f32,
    #[serde(default)]
    pub r: f32,
    #[serde(default)]
    pub x0: f32,
    #[serde(default)]
    pub y0: f32,
    #[serde(default)]
    pub x1: f32,
    #[serde(default)]
    pub y1: f32,
    /// Coordinates are fractions of the painted box (CSS `linear-gradient(...)` on a box).
    #[serde(default)]
    pub rel: bool,
    pub stops: Vec<(f32, String)>,
    /// "conic": start angle in degrees around (cx, cy).
    #[serde(default)]
    pub angle: f32,
    /// "noise": feature size px, seed, octaves (detail), and `time` to animate it.
    #[serde(default)]
    pub scale: Option<f32>,
    #[serde(default)]
    pub seed: u32,
    #[serde(default)]
    pub octaves: Option<u32>,
    #[serde(default)]
    pub time: f32,
}

#[derive(Deserialize, Clone, PartialEq)]
pub struct Border {
    pub w: f32,
    pub color: String,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Shadow {
    #[serde(default)]
    pub dx: f32,
    #[serde(default)]
    pub dy: f32,
    #[serde(default)]
    pub blur: f32,
    #[serde(default)]
    pub spread: f32,
    pub color: String,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum Node {
    Group(Group),
    Camera(Camera),
    Particles(Particles),
    Post(Post),
    Path(PathNode),
    /// Internal: one output frame's motion-blur sub-frames (built by `fold_motion_blur`).
    #[serde(skip)]
    Motion(Vec<Vec<Node>>),
    Rect(Rect),
    Image(Image),
    Svg(Svg),
    Box(BoxNode),
    Text(Text),
    Video(Video),
    Model(Model),
    Use { id: String },
}

/// A 3D model (`.glb` / `.gltf`) drawn into the box `x, y, w, h`, lit like
/// Blender's EEVEE. Rotations are degrees, applied as X · Y · Z (spin with `rotY`,
/// tilt with `rotX`). glTF is Y-up.
#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    #[serde(flatten)]
    pub fx: Fx,
    pub src: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub rot_x: f32,
    #[serde(default)]
    pub rot_y: f32,
    #[serde(default)]
    pub rot_z: f32,
    /// 1 = the bounding sphere fills the box's shorter side.
    #[serde(default = "onef")]
    pub zoom: f32,
    /// Shift in bounding-sphere radii (x right, y up), after rotation.
    #[serde(default)]
    pub pan: [f32; 2],
    /// Vertical field of view, degrees.
    #[serde(default = "fov")]
    pub fov: f32,
    /// Lights. Omitted: one key sun from `light` with strength `key`.
    #[serde(default)]
    pub lights: Option<Vec<Light>>,
    /// Direction toward the default key sun, view space (x right, y up, z toward camera).
    #[serde(default)]
    pub light: Option<[f32; 3]>,
    /// Default key sun strength (irradiance, like a Blender sun's Strength).
    #[serde(default = "key")]
    pub key: f32,
    /// World lighting: `"studio"` (built in), `"#rrggbb"` (plain colour) or an
    /// equirectangular `.hdr` path (Blender's mapping).
    #[serde(default)]
    pub env: Option<String>,
    /// World strength.
    #[serde(default = "onef")]
    pub ambient: f32,
    /// Turn the world around the vertical axis, degrees.
    #[serde(default)]
    pub env_rot: f32,
    #[serde(default = "yes")]
    pub shadows: bool,
    /// Ambient occlusion strength (0 = off).
    #[serde(default = "onef")]
    pub ao: f32,
    /// Ambient occlusion distance, in bounding-sphere radii.
    #[serde(default = "ao_distance")]
    pub ao_distance: f32,
    /// Shadow-catcher floor under the model: only its shadow and contact AO are drawn.
    #[serde(default)]
    pub floor: Option<Floor>,
    /// View transform: "agx" (Blender's default), "filmic" or "standard".
    #[serde(default = "agx")]
    pub view: String,
    /// Optional stylised rim light colour (edges facing away from the camera).
    #[serde(default)]
    pub rim: Option<String>,
    #[serde(default = "rim_strength")]
    pub rim_strength: f32,
    /// Linear multiplier before the view transform (2 = +1 stop).
    #[serde(default = "onef")]
    pub exposure: f32,
    /// Supersampling factor for anti-aliasing (1-4).
    #[serde(default = "aa")]
    pub aa: u32,
    /// Per-part overrides keyed by glTF node / mesh name.
    #[serde(default)]
    pub parts: HashMap<String, PartFx>,
    /// Fog inside the 3D scene: per-pixel distance haze, optional height falloff and
    /// light shafts from the suns through it (volumetric scattering).
    #[serde(default)]
    pub fog: Option<ModelFog>,
    #[serde(default)]
    pub margin: [f32; 4],
}
fn fov() -> f32 {
    30.0
}
fn key() -> f32 {
    2.0
}
fn ao_distance() -> f32 {
    0.25
}
fn agx() -> String {
    "agx".into()
}
fn rim_strength() -> f32 {
    0.5
}
fn aa() -> u32 {
    2
}

/// Fog in a model's 3D space. Distances are in bounding-sphere radii.
#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelFog {
    pub color: String,
    /// Extinction per radius of travel (0.3 = light haze, 2 = thick).
    pub density: f32,
    /// Fog starts this far (radii) past the front of the model's bounding sphere.
    pub start: f32,
    /// Height falloff: density halves every `height` radii above the model's base (0 = uniform).
    pub height: f32,
    /// Light shafts: how much sunlight the fog scatters toward the camera (0 = off).
    pub scatter: f32,
    /// Forward scattering 0..0.9 (higher = brighter around the light, like haze toward the moon).
    pub anisotropy: f32,
}
impl Default for ModelFog {
    fn default() -> Self {
        ModelFog { color: "#8a93a8".into(), density: 0.5, start: 0.0, height: 0.0, scatter: 0.0, anisotropy: 0.6 }
    }
}

/// A light, in view space. `kind: "sun"` (default) shines from `dir` with soft
/// shadows set by `angle` (degrees, like a Blender sun); `kind: "point"` sits at
/// `pos` (bounding-sphere radii from the model's centre), without shadows.
#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Light {
    pub kind: String,
    pub dir: Option<[f32; 3]>,
    pub pos: Option<[f32; 3]>,
    pub color: Option<String>,
    pub strength: f32,
    pub angle: f32,
    pub shadow: bool,
}
impl Default for Light {
    fn default() -> Self {
        Light { kind: "sun".into(), dir: None, pos: None, color: None, strength: 2.0, angle: 8.0, shadow: true }
    }
}

/// Shadow-catcher floor: a horizontal plane `y` bounding-sphere radii below the
/// model's centre that shows only shadows, faded out at `size` radii.
#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Floor {
    pub y: f32,
    pub opacity: f32,
    pub size: f32,
}
impl Default for Floor {
    fn default() -> Self {
        Floor { y: 1.0, opacity: 0.75, size: 3.0 }
    }
}

/// Override for one part of a model: move it (model units, before the model's
/// rotation), rotate it about its own centre, change its material or hide it.
#[derive(Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PartFx {
    pub offset: [f32; 3],
    pub rot: [f32; 3],
    pub color: Option<String>,
    pub emissive: Option<String>,
    pub roughness: Option<f32>,
    pub metallic: Option<f32>,
    pub hidden: bool,
    /// Procedural surface detail, no UVs needed: masonry, rock, slate, wood, metal, ground.
    pub surface: Option<String>,
    /// Multiplies the surface's feature size (block, tile, plank).
    pub surface_scale: Option<f32>,
    /// Relief strength of `surface` / `normalMap` (1 = default).
    pub bump: Option<f32>,
    /// Weathering for `surface`: grime, streaks, moss, rust (0..1, default 0.5).
    pub wear: Option<f32>,
    /// An image projected on the part from three sides (triplanar; no UVs needed).
    pub texture: Option<String>,
    /// Tangent-space normal map for `texture`.
    pub normal_map: Option<String>,
    /// Roughness map for `texture` (green channel, glTF packing).
    pub rough_map: Option<String>,
    /// Object units per repeat of `texture` (default 1).
    pub tex_size: Option<f32>,
    /// This part glows onto nearby surfaces with its emissive colour (light strength).
    pub glow: Option<f32>,
}

/// A playing clip. `time` = seconds into the clip at this frame; `looped`
/// wraps it over (duration - 0.05 s) like the HTML reels do.
#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Video {
    #[serde(flatten)]
    pub fx: Fx,
    pub src: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub time: f64,
    #[serde(default = "yes", rename = "loop")]
    pub looped: bool,
    /// Green/blue screen: make `key.color` transparent.
    #[serde(default)]
    pub key: Option<ChromaKey>,
    /// Use only part of the source: [x, y, w, h] as fractions 0..1 of the source frame.
    #[serde(default)]
    pub crop: Option<[f32; 4]>,
    /// contain (default) | cover | fill
    #[serde(default = "contain")]
    pub fit: String,
    #[serde(default)]
    pub margin: [f32; 4],
}
fn contain() -> String {
    "contain".into()
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    #[serde(flatten)]
    pub fx: Fx,
    /// Absolute transform origin in local px (CSS transform-origin), default 0 0.
    #[serde(default)]
    pub ox: f32,
    #[serde(default)]
    pub oy: f32,
    #[serde(default)]
    pub clip: Option<Clip>,
    /// Names a top-level group as a layer of the scene ("Sky", "Castle"): the studio lists
    /// layers, shows one alone or hides it, and lets the AI change one layer only.
    #[serde(default)]
    pub layer: Option<String>,
    /// Image effects on the whole group, applied in order.
    #[serde(default)]
    pub effects: Vec<Effect>,
    /// A matte: the group shows only where this node is drawn (alpha), bright (luma), or the
    /// opposite (invert / invertLuma). Drawn in the group's own coordinates.
    #[serde(default)]
    pub mask: Option<Box<Node>>,
    #[serde(default)]
    pub mask_mode: Option<String>,
    /// Soft matte edge, blur px.
    #[serde(default)]
    pub mask_feather: f32,
    /// Multiplane depth in px behind the screen plane (negative: in front of it). A group
    /// with a depth is seen through the frame's camera: parallax, depth of field and fog.
    /// At rest (camera at 0,0,0) it looks exactly as drawn.
    #[serde(default)]
    pub depth: Option<f32>,
    /// Light on this layer: 1 as drawn, below 1 darker, above 1 brighter.
    #[serde(default)]
    pub light: Option<f32>,
    /// Colour the light tints the layer with (multiply), e.g. "#9fb4ff" for moonlight.
    #[serde(default)]
    pub light_color: Option<String>,
    pub children: Vec<Node>,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChromaKey {
    #[serde(default = "green")]
    pub color: String,
    /// How far from the key colour still counts as background (0..1, default 0.15).
    #[serde(default = "key_tol")]
    pub tolerance: f32,
    /// Edge softness (default 0.08).
    #[serde(default = "key_soft")]
    pub softness: f32,
    /// Remove the key colour's tint from edges (default true).
    #[serde(default = "yes_key")]
    pub spill: bool,
}
fn green() -> String {
    "#00ff00".into()
}
fn key_tol() -> f32 {
    0.15
}
fn key_soft() -> f32 {
    0.08
}
fn yes_key() -> bool {
    true
}

/// One image effect. Every field present is applied, in this order: shadow, blur, colour
/// (brightness, contrast, saturate, hue, tint, invert), glow.
#[derive(Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Effect {
    /// Gaussian blur, px.
    #[serde(default)]
    pub blur: Option<f32>,
    /// Multiplier: 1 = unchanged.
    #[serde(default)]
    pub brightness: Option<f32>,
    #[serde(default)]
    pub contrast: Option<f32>,
    #[serde(default)]
    pub saturate: Option<f32>,
    /// Hue rotation, degrees.
    #[serde(default)]
    pub hue: Option<f32>,
    /// Colourise toward this colour by `tint_amount` (default 1).
    #[serde(default)]
    pub tint: Option<String>,
    #[serde(default)]
    pub tint_amount: Option<f32>,
    /// 0..1.
    #[serde(default)]
    pub invert: Option<f32>,
    /// Bright parts bleed light: radius px, strength (1 = normal), threshold 0..1 (0 = everything glows).
    #[serde(default)]
    pub glow: Option<Glow>,
    /// Drop shadow of the whole group's silhouette.
    #[serde(default)]
    pub shadow: Option<Shadow>,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Glow {
    #[serde(default = "glow_radius")]
    pub radius: f32,
    #[serde(default = "onef")]
    pub strength: f32,
    #[serde(default)]
    pub threshold: f32,
    /// Tint the glow (default: the content's own colours).
    #[serde(default)]
    pub color: Option<String>,
}
fn glow_radius() -> f32 {
    20.0
}

/// Whole-frame finishing, like a colourist's grade. `Spec.post` for the whole video; a
/// `post` node in a frame replaces it for that frame (to animate it).
#[derive(Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Post {
    /// Exposure in stops (+1 = twice as bright).
    #[serde(default)]
    pub exposure: f32,
    /// 1 = unchanged.
    #[serde(default)]
    pub contrast: Option<f32>,
    #[serde(default)]
    pub saturation: Option<f32>,
    /// Warm (+) / cool (-), about -1..1.
    #[serde(default)]
    pub temperature: f32,
    /// Green (-) / magenta (+), about -1..1.
    #[serde(default)]
    pub tint: f32,
    /// Lift shadows / crush (+/-, about -0.2..0.2).
    #[serde(default)]
    pub lift: f32,
    /// A .cube 3D LUT file and how much of it to apply (default 1).
    #[serde(default)]
    pub lut: Option<String>,
    #[serde(default)]
    pub lut_mix: Option<f32>,
    /// Bloom over the whole frame.
    #[serde(default)]
    pub bloom: Option<Glow>,
    /// Film grain amount (0.05 subtle, 0.15 strong) and grain size px.
    #[serde(default)]
    pub grain: f32,
    #[serde(default)]
    pub grain_size: Option<f32>,
    /// Darkened corners 0..1, and how far in they reach (0..1, default 0.5).
    #[serde(default)]
    pub vignette: f32,
    #[serde(default)]
    pub vignette_size: Option<f32>,
    /// Chromatic aberration: red/blue split at the edges, px.
    #[serde(default)]
    pub chroma: f32,
}

/// A vector shape from SVG path data, drawn natively (fill, stroke, dash, trim).
#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PathNode {
    #[serde(flatten)]
    pub fx: Fx,
    /// SVG path data ("M0 0 L100 0 A50 50 0 0 1 ..."), in local px.
    pub d: String,
    /// Offset of the path's origin.
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub fill: Option<Paint>,
    #[serde(default)]
    pub stroke: Option<PathStroke>,
    /// Draw only part of the outline: [start, end] or [start, end, offset], fractions of its
    /// length (animate end 0 -> 1 to draw the line on).
    #[serde(default)]
    pub trim: Option<Vec<f32>>,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PathStroke {
    #[serde(default = "stroke_w")]
    pub w: f32,
    pub color: Paint,
    /// butt | round | square
    #[serde(default)]
    pub cap: Option<String>,
    /// miter | round | bevel
    #[serde(default)]
    pub join: Option<String>,
    #[serde(default)]
    pub dash: Vec<f32>,
    #[serde(default)]
    pub dash_offset: f32,
}
fn stroke_w() -> f32 {
    2.0
}

/// A particle emitter. Stateless: every particle's path is a closed-form function of
/// `time`, so any frame renders on its own (scrubbing, parallel rendering).
#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Particles {
    #[serde(flatten)]
    pub fx: Fx,
    /// Seconds since the emitter started (the scene passes its clock, e.g. ms / 1000).
    pub time: f32,
    #[serde(default)]
    pub seed: u32,
    /// Emitter centre.
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    /// Spawn area: "point", "rect" (w x h), "circle" (radius w/2), "line" (w wide, rotated by `angle`).
    #[serde(default)]
    pub shape: Option<String>,
    #[serde(default)]
    pub w: f32,
    #[serde(default)]
    pub h: f32,
    /// Particles per second (continuous), and/or `burst` particles all at time 0.
    #[serde(default)]
    pub rate: f32,
    #[serde(default)]
    pub burst: u32,
    /// Stop spawning after this many seconds (particles alive keep going).
    #[serde(default)]
    pub duration: Option<f32>,
    /// Seconds each particle lives (min, max).
    #[serde(default = "life_default")]
    pub life: [f32; 2],
    /// Start speed px/s (min, max), direction in degrees (0 = right, 90 = down) and spread.
    #[serde(default)]
    pub speed: [f32; 2],
    #[serde(default)]
    pub angle: f32,
    #[serde(default = "spread_default")]
    pub spread: f32,
    /// Acceleration px/s^2 (e.g. [0, 600] falls, [0, -40] rises).
    #[serde(default)]
    pub gravity: [f32; 2],
    /// Air drag per second (0 = none, 2 = slows quickly).
    #[serde(default)]
    pub drag: f32,
    /// Constant wind px/s added to every particle.
    #[serde(default)]
    pub wind: [f32; 2],
    /// Wandering: amplitude px and frequency Hz of a smooth per-particle wobble.
    #[serde(default)]
    pub turbulence: f32,
    #[serde(default = "turb_freq")]
    pub turbulence_freq: f32,
    /// Size px at birth and death (min, max picked per particle at birth, scaled by `size_end` ratio).
    #[serde(default = "size_default")]
    pub size: [f32; 2],
    /// Size at death as a multiple of the birth size.
    #[serde(default = "onef")]
    pub size_end: f32,
    /// Colours over life (evenly spaced stops), e.g. ["#fff6d8", "#ff9a3c", "#5a1a00"].
    #[serde(default)]
    pub colors: Vec<String>,
    /// Opacity fade in / out as fractions of life.
    #[serde(default = "fade_in")]
    pub fade_in: f32,
    #[serde(default = "fade_out")]
    pub fade_out: f32,
    /// Spin in deg/s (min, max); matters for "square" and "spark".
    #[serde(default)]
    pub spin: [f32; 2],
    /// Look: "dot" (hard circle), "soft" (glowing falloff), "square", "spark" (streak along motion).
    #[serde(default)]
    pub sprite: Option<String>,
    /// Streak length for "spark", in seconds of motion.
    #[serde(default = "streak_default")]
    pub streak: f32,
}
fn life_default() -> [f32; 2] {
    [1.0, 2.0]
}
fn spread_default() -> f32 {
    360.0
}
fn turb_freq() -> f32 {
    0.5
}
fn size_default() -> [f32; 2] {
    [4.0, 8.0]
}
fn fade_in() -> f32 {
    0.1
}
fn fade_out() -> f32 {
    0.3
}
fn streak_default() -> f32 {
    0.05
}

/// The multiplane camera for one frame: put it first in the frame's node list. Layers
/// (groups with a `depth`) are projected through it; everything else stays in screen space.
#[derive(Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Camera {
    /// Pan in px at the screen plane (layers further back move less).
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    /// Dolly in px toward the scene: near layers grow faster than far ones.
    #[serde(default)]
    pub z: f32,
    /// Lens zoom (all layers scale alike; no parallax).
    #[serde(default)]
    pub zoom: Option<f32>,
    /// Roll in degrees.
    #[serde(default)]
    pub roll: f32,
    /// Depth that is in focus (px, same scale as layer depth).
    #[serde(default)]
    pub focus: f32,
    /// Depth of field strength: blur in px for a layer 1000 px from the focus depth. 0 = all sharp.
    #[serde(default)]
    pub aperture: f32,
    /// Atmospheric fog: layers fade toward `fog_color` with depth.
    #[serde(default)]
    pub fog_color: Option<String>,
    /// Fog per 1000 px of depth beyond `fog_start` (0.3 = gentle haze, 1.5 = thick).
    #[serde(default)]
    pub fog: f32,
    #[serde(default)]
    pub fog_start: f32,
}

#[derive(Deserialize, Clone, PartialEq)]
pub struct Clip {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub r: f32,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Rect {
    #[serde(flatten)]
    pub fx: Fx,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub r: Radius,
    #[serde(default)]
    pub fill: Option<Paint>,
    #[serde(default)]
    pub border: Option<Border>,
    #[serde(default)]
    pub shadows: Vec<Shadow>,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Image {
    #[serde(flatten)]
    pub fx: Fx,
    pub src: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub r: f32,
    #[serde(default)]
    pub margin: [f32; 4],
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Svg {
    #[serde(flatten)]
    pub fx: Fx,
    /// Inline SVG markup, or `src` path.
    #[serde(default)]
    pub svg: Option<String>,
    #[serde(default)]
    pub src: Option<String>,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub margin: [f32; 4],
}

#[derive(Deserialize, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub enum Dir {
    Row,
    #[default]
    Col,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub enum Align {
    Start,
    Center,
    End,
    #[default]
    Stretch,
}

/// A CSS-like flex box: measured from its children, placed at x,y by `anchor`
/// when it is a root (or a group child); laid out by its parent otherwise.
#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BoxNode {
    #[serde(flatten)]
    pub fx: Fx,
    /// Frosted glass: blur (and recolour) whatever is behind the box, inside its shape.
    #[serde(default)]
    pub backdrop: Option<Effect>,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub anchor: [f32; 2],
    #[serde(default)]
    pub w: Option<f32>,
    #[serde(default)]
    pub h: Option<f32>,
    /// top right bottom left
    #[serde(default)]
    pub pad: [f32; 4],
    #[serde(default)]
    pub margin: [f32; 4],
    #[serde(default)]
    pub bg: Option<Paint>,
    #[serde(default)]
    pub r: Radius,
    #[serde(default)]
    pub border: Option<Border>,
    #[serde(default)]
    pub shadows: Vec<Shadow>,
    #[serde(default)]
    pub dir: Dir,
    #[serde(default)]
    pub wrap: bool,
    /// [row-gap, column-gap]
    #[serde(default)]
    pub gap: [f32; 2],
    #[serde(default = "start")]
    pub justify: Align,
    #[serde(default)]
    pub align: Align,
    #[serde(default)]
    pub children: Vec<Node>,
    /// overflow:hidden (children clipped to the rounded border box)
    #[serde(default)]
    pub clip: bool,
}
fn start() -> Align {
    Align::Start
}

#[derive(Deserialize, Clone, PartialEq)]
pub struct Span {
    pub text: String,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub enum TextAlign {
    Left,
    #[default]
    Center,
    Right,
}

/// Inline background painted per line (CSS box-decoration-break: clone).
#[derive(Deserialize, Clone, PartialEq)]
pub struct LineBg {
    pub fill: String,
    /// [vertical, horizontal]
    #[serde(default)]
    pub pad: [f32; 2],
    #[serde(default)]
    pub r: f32,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Text {
    #[serde(flatten)]
    pub fx: Fx,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub spans: Vec<Span>,
    /// Font family; empty or unknown uses the default family from fonts.json.
    #[serde(default)]
    pub family: String,
    pub size: f32,
    #[serde(default = "w400")]
    pub weight: u16,
    /// Line-height multiplier; None = font's normal.
    #[serde(default)]
    pub lh: Option<f32>,
    /// Letter spacing in px.
    #[serde(default)]
    pub ls: f32,
    #[serde(default = "white")]
    pub color: String,
    #[serde(default)]
    pub upper: bool,
    #[serde(default)]
    pub align: TextAlign,
    #[serde(default = "yes")]
    pub wrap: bool,
    #[serde(default)]
    pub bg: Option<LineBg>,
    #[serde(default)]
    pub shadow: Option<Shadow>,
    /// Fill paint for the letters (gradient, conic, noise); overrides `color`. Coordinates
    /// are the text block's local px.
    #[serde(default)]
    pub fill: Option<Paint>,
    /// Outline the letters: { w, color }. With `fill: "transparent"` gives hollow text.
    #[serde(default)]
    pub stroke: Option<Border>,
    /// Animate letters, words or lines one by one: `split` picks the unit and `each[i]` is
    /// unit i's transform/opacity/colour (about the unit's centre). Layout and kerning stay.
    #[serde(default)]
    pub split: Option<String>,
    #[serde(default)]
    pub each: Vec<UnitFx>,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    /// Block width (wrap width / alignment box) when a root.
    #[serde(default)]
    pub w: Option<f32>,
    #[serde(default)]
    pub anchor: [f32; 2],
    #[serde(default)]
    pub margin: [f32; 4],
}
/// One letter / word / line of a split text.
#[derive(Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct UnitFx {
    #[serde(default)]
    pub tx: f32,
    #[serde(default)]
    pub ty: f32,
    #[serde(default = "onef")]
    pub scale: f32,
    #[serde(default)]
    pub rot: f32,
    #[serde(default = "onef")]
    pub opacity: f32,
    #[serde(default)]
    pub color: Option<String>,
}

fn w400() -> u16 {
    400
}
fn white() -> String {
    "#fff".into()
}
fn yes() -> bool {
    true
}

impl Node {
    pub fn fx(&self) -> Option<&Fx> {
        match self {
            Node::Group(g) => Some(&g.fx),
            Node::Rect(n) => Some(&n.fx),
            Node::Image(n) => Some(&n.fx),
            Node::Svg(n) => Some(&n.fx),
            Node::Box(n) => Some(&n.fx),
            Node::Text(n) => Some(&n.fx),
            Node::Video(n) => Some(&n.fx),
            Node::Model(n) => Some(&n.fx),
            Node::Use { .. } | Node::Camera(_) | Node::Post(_) | Node::Motion(_) => None,
            Node::Particles(p) => Some(&p.fx),
            Node::Path(p) => Some(&p.fx),
        }
    }
}

// ---------------------------------------------------------------- presets

/// Built-in presets: `{ "t": "particles", "preset": "rain" }` fills every field the node
/// does not set from the named preset (fields the node sets win; objects merge). Values
/// like `"W*0.5"` / `"H*1.2"` scale with the spec's width and height.
const PRESETS: &str = include_str!("presets.json");

pub fn presets() -> &'static serde_json::Value {
    static P: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(|| serde_json::from_str(PRESETS).expect("presets.json"));
    &P
}

/// Parse a spec, expanding presets.
pub fn parse(raw: &[u8]) -> anyhow::Result<Spec> {
    // Specs without presets skip the tree walk (big specs parse straight from bytes).
    if !raw.windows(8).any(|w| w == b"\"preset\"") {
        return Ok(serde_json::from_slice(raw)?);
    }
    let mut v: serde_json::Value = serde_json::from_slice(raw)?;
    let (w, h) = (v.get("width").and_then(|x| x.as_f64()).unwrap_or(1080.0), v.get("height").and_then(|x| x.as_f64()).unwrap_or(1920.0));
    expand(&mut v, w, h)?;
    Ok(serde_json::from_value(v)?)
}

fn expand(v: &mut serde_json::Value, w: f64, h: f64) -> anyhow::Result<()> {
    use serde_json::Value;
    match v {
        Value::Array(a) => a.iter_mut().try_for_each(|x| expand(x, w, h)),
        Value::Object(o) => {
            for (k, x) in o.iter_mut() {
                // The spec-level `post` grade has no `t`: expand it as a post node.
                if k == "post" {
                    if let Value::Object(p) = x {
                        if !p.contains_key("t") {
                            p.insert("t".into(), "post".into());
                            expand(x, w, h)?;
                            if let Value::Object(p) = x {
                                p.remove("t");
                            }
                            continue;
                        }
                    }
                }
                expand(x, w, h)?;
            }
            // Only nodes (objects with a `t`) take presets: other objects may have their
            // own `preset` field (the encoder's x264 preset).
            let Some(kind) = o.get("t").and_then(Value::as_str).map(str::to_string) else { return Ok(()) };
            let Some(Value::String(name)) = o.get("preset").cloned() else { return Ok(()) };
            let kind = kind.as_str();
            let table = presets().get(kind).and_then(Value::as_object);
            let Some(p) = table.and_then(|t| t.get(&name)) else {
                let names: Vec<&String> = table.map(|t| t.keys().collect()).unwrap_or_default();
                anyhow::bail!("unknown {kind} preset \"{name}\" (have: {names:?})");
            };
            o.remove("preset");
            let mut base = p.clone();
            scale_dims(&mut base, w, h);
            merge_under(o, base);
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Fill `o` from `base` where `o` has nothing; nested objects merge.
fn merge_under(o: &mut serde_json::Map<String, serde_json::Value>, base: serde_json::Value) {
    let serde_json::Value::Object(b) = base else { return };
    for (k, bv) in b {
        match (o.get_mut(&k), bv) {
            (None, bv) => {
                o.insert(k, bv);
            }
            (Some(serde_json::Value::Object(mine)), serde_json::Value::Object(theirs)) => merge_under(mine, serde_json::Value::Object(theirs)),
            _ => {}
        }
    }
}

fn scale_dims(v: &mut serde_json::Value, w: f64, h: f64) {
    use serde_json::Value;
    match v {
        Value::String(s) => {
            let (dim, rest) = match s.split_once('*') {
                Some(("W", r)) => (w, r),
                Some(("H", r)) => (h, r),
                _ => return,
            };
            if let Ok(k) = rest.trim().parse::<f64>() {
                *v = serde_json::json!(dim * k);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| scale_dims(x, w, h)),
        Value::Object(o) => o.values_mut().for_each(|x| scale_dims(x, w, h)),
        _ => {}
    }
}

#[cfg(test)]
mod preset_tests {
    use super::*;

    #[test]
    fn preset_fills_missing_fields_and_user_wins() {
        let raw = br#"{"width":1000,"height":2000,"fps":30,"frames":[[
            {"t":"particles","preset":"rain","time":1,"rate":50},
            {"t":"model","src":"a.glb","w":10,"h":10,"preset":"moonlit","fog":{"density":0.9}},
            {"t":"post","preset":"night","grain":0.1}
        ]]}"#;
        let v: serde_json::Value = {
            let mut v: serde_json::Value = serde_json::from_slice(raw).unwrap();
            expand(&mut v, 1000.0, 2000.0).unwrap();
            v
        };
        let f = &v["frames"][0];
        assert_eq!(f[0]["rate"], 50);
        assert_eq!(f[0]["sprite"], "spark");
        assert_eq!(f[0]["x"], 750.0, "W*0.75 scaled");
        assert_eq!(f[1]["fog"]["density"], 0.9, "user value kept");
        assert_eq!(f[1]["fog"]["scatter"], 1.0, "nested default filled");
        assert_eq!(f[2]["grain"], 0.1);
        assert!(f[2].get("preset").is_none());
        assert!(parse(raw).is_ok());
    }

    #[test]
    fn unknown_preset_lists_the_names() {
        let raw = br#"{"width":10,"height":10,"fps":30,"frames":[[{"t":"particles","preset":"lava"}]]}"#;
        let e = parse(raw).err().expect("must fail").to_string();
        assert!(e.contains("rain") && e.contains("lava"), "{e}");
    }

    #[test]
    fn encoder_preset_and_spec_post_preset() {
        let raw = br#"{"width":10,"height":10,"fps":30,"encode":{"preset":"veryfast"},"post":{"preset":"night"},"frames":[[]]}"#;
        let s = parse(raw).ok().expect("parses");
        assert_eq!(s.encode.preset, "veryfast");
        assert!(s.post.is_some_and(|p| p.vignette > 0.0));
    }
}
