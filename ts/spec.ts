/**
 * Types + builders for the gymia-render JSON scene spec (see src/spec.rs).
 *
 * The spec is immediate mode: content code evaluates its animation math for
 * every frame (like a React component reading the current frame) and
 * returns that frame's node list. Rust only lays out, rasterises and encodes.
 */

export type Paint = string | Gradient;
export interface Gradient {
  kind: "radial" | "linear";
  cx?: number; cy?: number; r?: number;
  x0?: number; y0?: number; x1?: number; y1?: number;
  /** coordinates are fractions of the painted box's size */
  rel?: boolean;
  stops: [number, string][];
}
export interface Shadow { dx?: number; dy?: number; blur?: number; spread?: number; color: string }
export interface Border { w: number; color: string }
/** translate(tx,ty) rotate(rot deg) scale(scale) about origin (fraction of own size). */
export interface Fx { /** position:absolute inside a box (x,y,anchor vs its border box) */ abs?: boolean; tx?: number; ty?: number; scale?: number; rot?: number; origin?: [number, number]; opacity?: number }
type Quad = [number, number, number, number];

export interface GroupNode extends Fx {
  t: "group"; ox?: number; oy?: number; clip?: { x: number; y: number; w: number; h: number; r?: number }; children: Node[];
  /** Names a top-level group as a layer ("Sky", "Castle"): the studio lists, hides and edits layers one at a time. */
  layer?: string;
  /** Multiplane depth in px behind the screen plane (negative = in front). Seen through the frame's camera:
   *  parallax, depth of field, fog. With the camera at rest the plane looks exactly as drawn. */
  depth?: number;
  /** Light on this plane: 1 = as drawn, 0.6 = in shadow, 1.2 = lit. */
  light?: number;
  /** Colour of that light (multiply), e.g. "#c9d6ff" cold moonlight, "#ffd8a8" warm lamp. */
  lightColor?: string;
}
/** Particle emitter. Stateless: pass the scene clock in `time` (seconds since the emitter started; negative =
 *  not started) and every particle's path is computed from it, so any frame renders on its own. Put it inside a
 *  layer group with `depth` to get parallax/DOF. Not inside `box` (flex) nodes. */
export interface ParticlesNode extends Fx {
  t: "particles";
  time: number; seed?: number;
  /** Emitter centre; spawn area: point | rect (w x h) | circle (diameter w) | line (w long, across `angle`). */
  x?: number; y?: number; shape?: "point" | "rect" | "circle" | "line"; w?: number; h?: number;
  /** Particles per second, and/or a burst of N at time 0. `duration` stops spawning after N s. */
  rate?: number; burst?: number; duration?: number;
  /** Lifetime seconds [min, max]. */
  life?: [number, number];
  /** Launch speed px/s [min, max], direction deg (0 right, 90 down, -90 up), spread deg (360 = all directions). */
  speed?: [number, number]; angle?: number; spread?: number;
  /** Forces: gravity px/s² [x, y], drag per s (gives terminal velocity gravity/drag), constant wind px/s. */
  gravity?: [number, number]; drag?: number; wind?: [number, number];
  /** Smooth wandering: amplitude px and frequency Hz (smoke 40/0.4, embers 40/0.8, flames 14/2.5). */
  turbulence?: number; turbulenceFreq?: number;
  /** Birth size px [min, max]; size at death as a multiple (0.2 shrinks, 3 grows like smoke). */
  size?: [number, number]; sizeEnd?: number;
  /** Colour stops over life, any CSS colour incl. rgba alpha. */
  colors?: string[];
  /** Fade in/out as fractions of life. */
  fadeIn?: number; fadeOut?: number;
  /** Spin deg/s [min, max]. */
  spin?: [number, number];
  /** dot (hard), soft (glowing falloff: flames, smoke, bokeh, snow), square (confetti), spark (streak along motion). */
  sprite?: "dot" | "soft" | "square" | "spark"; streak?: number;
  /** "add" = overlaps glow (fire, magic, sparks, light). */
  blend?: "normal" | "add";
}
/** Multiplane camera for one frame: put it FIRST in the frame. Planes (groups with `depth`) are projected
 *  through it (perspective distance 1000 px); nodes without depth stay in screen space (titles, UI). */
export interface CameraNode {
  t: "camera";
  /** Pan in px at the screen plane; far planes move less (parallax). */
  x?: number; y?: number;
  /** Dolly toward the scene in px: near planes grow faster than far ones. A plane at depth d is passed when z > 1000 + d. */
  z?: number;
  /** Lens zoom: every plane scales alike, no parallax. */
  zoom?: number;
  /** Roll in degrees. */
  roll?: number;
  /** Depth in focus, and blur in px for a plane 1000 px away from it (0 = all sharp; 2-6 is cinematic). */
  focus?: number; aperture?: number;
  /** Atmospheric perspective: planes fade toward fogColor with depth. fog = amount per 1000 px past fogStart (0.1 haze, 1 thick). */
  fogColor?: string; fog?: number; fogStart?: number;
}
export interface RectNode extends Fx { t: "rect"; x?: number; y?: number; w: number; h: number; r?: number | Quad; fill?: Paint; border?: Border; shadows?: Shadow[] }
export interface ImageNode extends Fx { t: "image"; src: string; x?: number; y?: number; w: number; h: number; r?: number; margin?: Quad }
export interface SvgNode extends Fx { t: "svg"; svg?: string; src?: string; x?: number; y?: number; w: number; h: number; margin?: Quad }
export type Align = "start" | "center" | "end" | "stretch";
export interface BoxNode extends Fx {
  t: "box";
  x?: number; y?: number; anchor?: [number, number]; w?: number; h?: number;
  pad?: Quad; margin?: Quad; bg?: Paint; r?: number | Quad; border?: Border; shadows?: Shadow[];
  dir?: "row" | "col"; wrap?: boolean; gap?: [number, number]; justify?: Align; align?: Align;
  children?: Node[];
  /** overflow:hidden with the box's radius */
  clip?: boolean;
}
export interface TextNode extends Fx {
  t: "text";
  text?: string; spans?: { text: string; color?: string }[];
  family?: string; size: number; weight?: number; lh?: number; ls?: number; color?: string; upper?: boolean;
  align?: "left" | "center" | "right"; wrap?: boolean;
  bg?: { fill: string; pad?: [number, number]; r?: number };
  shadow?: Shadow;
  x?: number; y?: number; w?: number; anchor?: [number, number]; margin?: Quad;
}
export interface VideoNode extends Fx { t: "video"; src: string; x?: number; y?: number; w: number; h: number; time: number; loop?: boolean; fit?: "contain" | "cover" | "fill"; margin?: Quad }
/** Per-part override, keyed by glTF node / mesh name. `offset` is in model units, `rot` in degrees about the part's centre. */
export interface PartFx { offset?: [number, number, number]; rot?: [number, number, number]; color?: string; emissive?: string; roughness?: number; metallic?: number; hidden?: boolean }
/** A light in view space (x right, y up, z toward the camera). Sun: `dir` toward the light, soft shadows from `angle` (degrees). Point: `pos` in bounding-sphere radii from the model's centre, no shadows. */
export interface Light { kind?: "sun" | "point"; dir?: [number, number, number]; pos?: [number, number, number]; color?: string; strength?: number; angle?: number; shadow?: boolean }
/** Shadow-catcher floor `y` radii below the model's centre; only shadow and contact AO are drawn. */
export interface Floor { y?: number; opacity?: number; size?: number }
/** A 3D model (.glb / .gltf) drawn into `x, y, w, h`, lit like Blender's EEVEE. Rotations in degrees, applied X · Y · Z. */
export interface ModelNode extends Fx {
  t: "model"; src: string; x?: number; y?: number; w: number; h: number;
  rotX?: number; rotY?: number; rotZ?: number;
  /** 1 = bounding sphere fills the box's shorter side. */
  zoom?: number;
  /** Shift in bounding-sphere radii (x right, y up). */
  pan?: [number, number];
  fov?: number;
  /** Lights; omitted = one key sun from `light` with strength `key`. */
  lights?: Light[];
  light?: [number, number, number];
  key?: number;
  /** World: "studio" (built-in HDRI), "#rrggbb", or an equirectangular .hdr path (Blender's mapping). */
  env?: string;
  /** World strength. */
  ambient?: number;
  envRot?: number;
  shadows?: boolean;
  /** Ambient occlusion strength (0 = off) and distance in radii. */
  ao?: number; aoDistance?: number;
  floor?: Floor;
  /** View transform: "agx" (Blender default), "filmic", "standard". */
  view?: "agx" | "filmic" | "standard";
  rim?: string; rimStrength?: number;
  /** Linear multiplier before the view transform. */
  exposure?: number;
  /** Supersampling 1-4 (default 2). */
  aa?: number;
  parts?: Record<string, PartFx>;
  margin?: Quad;
}
export interface UseNode { t: "use"; id: string }
export type Node = GroupNode | CameraNode | ParticlesNode | RectNode | ImageNode | SvgNode | BoxNode | TextNode | VideoNode | ModelNode | UseNode;

export interface AudioTrack { src: string; atMs?: number; volume?: number; envelope?: [number, number][]; trimMs?: number }
/** `encoder`: "x264" (default), "auto" (first working hardware encoder), "nvenc", "amf", "qsv", "mf" or an ffmpeg encoder name. */
export interface Encode { crf?: number; preset?: string; pixFmt?: "yuv420p" | "yuvj420p"; audioBitrate?: string; encoder?: string; extra?: string[] }
export interface Spec {
  width: number; height: number; fps: number; background?: string; assetsDir?: string;
  defs?: Record<string, Node>;
  frames: Node[][];
  audio?: AudioTrack[];
  encode?: Encode;
}

/** Drop falsy entries so `cond && node` reads like JSX. */
export const nodes = (...xs: (Node | Node[] | false | null | undefined)[]): Node[] => xs.flat().filter(Boolean) as Node[];

/** Sample `frame(ms)` for every frame of a `totalMs` timeline. */
export function sampleFrames(fps: number, totalMs: number, frame: (ms: number, f: number) => Node[]): Node[][] {
  const n = Math.ceil((totalMs / 1000) * fps);
  return Array.from({ length: n }, (_, f) => frame((f / fps) * 1000, f));
}
