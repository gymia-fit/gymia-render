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
    pub extra: Vec<String>,
}

impl Default for Encode {
    fn default() -> Self {
        Self { crf: 18, preset: "veryfast".into(), pix_fmt: "yuv420p".into(), audio_bitrate: "320k".into(), extra: vec![] }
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
    /// "radial" (cx, cy, r) or "linear" (x0,y0 -> x1,y1); local px of the node.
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
    Rect(Rect),
    Image(Image),
    Svg(Svg),
    Box(BoxNode),
    Text(Text),
    Video(Video),
    Model(Model),
    Use { id: String },
}

/// A 3D model (`.glb`) drawn into the box `x, y, w, h`. Rotations are degrees,
/// applied as X · Y · Z (spin with `rotY`, tilt with `rotX`). glTF is Y-up.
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
    /// Direction toward the key light in view space (x right, y up, z toward camera).
    #[serde(default)]
    pub light: Option<[f32; 3]>,
    /// Key light intensity.
    #[serde(default = "key")]
    pub key: f32,
    /// Fill (sky/ground) intensity.
    #[serde(default = "ambient")]
    pub ambient: f32,
    /// Rim light colour (edges facing away from the camera).
    #[serde(default)]
    pub rim: Option<String>,
    #[serde(default = "rim_strength")]
    pub rim_strength: f32,
    #[serde(default = "onef")]
    pub exposure: f32,
    /// Supersampling factor for anti-aliasing (1-4).
    #[serde(default = "aa")]
    pub aa: u32,
    /// Per-part overrides keyed by glTF node / mesh name.
    #[serde(default)]
    pub parts: HashMap<String, PartFx>,
    #[serde(default)]
    pub margin: [f32; 4],
}
fn fov() -> f32 {
    30.0
}
fn key() -> f32 {
    2.6
}
fn ambient() -> f32 {
    0.9
}
fn rim_strength() -> f32 {
    0.5
}
fn aa() -> u32 {
    2
}

/// Override for one part of a model: move it (model units, before the model's
/// rotation), rotate it about its own centre, recolour it or hide it.
#[derive(Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PartFx {
    pub offset: [f32; 3],
    pub rot: [f32; 3],
    pub color: Option<String>,
    pub emissive: Option<String>,
    pub hidden: bool,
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
    pub children: Vec<Node>,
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
            Node::Use { .. } => None,
        }
    }
}
