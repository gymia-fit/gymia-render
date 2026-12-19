//! Video clips inside a frame (`{"t":"video"}`): every clip is decoded once by
//! ffmpeg at its on-screen size, keeping only the frames the timeline asks for,
//! and dropped after its last use. Frames render out of order in parallel, so
//! clips are prepared per chunk before the chunk renders.

use crate::spec::{Node, Spec, Video};
use anyhow::{anyhow, bail, Context, Result};
use rayon::prelude::*;
use resvg::tiny_skia::{IntSize, Pixmap};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub src: String,
    pub w: u32,
    pub h: u32,
    pub fit: String,
}

struct Plan {
    needed: BTreeSet<usize>,
    first: usize,
    last: usize,
}

pub struct Clips {
    durations: HashMap<String, f64>,
    plans: HashMap<Key, Plan>,
    frames: RwLock<HashMap<Key, Arc<HashMap<usize, Arc<Pixmap>>>>>,
    fps: f64,
}

/// Clip plan for the current spec. Replaced by `plan` (the studio re-plans on reload).
static CLIPS: RwLock<Option<Arc<Clips>>> = RwLock::new(None);

fn clips() -> Option<Arc<Clips>> {
    CLIPS.read().unwrap().clone()
}

pub fn key(v: &Video) -> Key {
    Key { src: v.src.clone(), w: v.w.round().max(1.0) as u32, h: v.h.round().max(1.0) as u32, fit: v.fit.clone() }
}

fn probe_duration(path: &std::path::Path) -> Result<f64> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .context("spawn ffprobe")?;
    let s = String::from_utf8_lossy(&out.stdout);
    s.trim().parse::<f64>().map_err(|_| anyhow!("ffprobe: no duration for {}", path.display()))
}

/// Clip frame index for clip time `t` (s): CSS-reel semantics, looping over `dur - 0.05`.
pub fn frame_index(t: f64, looped: bool, dur: f64, fps: f64) -> usize {
    let span = (dur - 0.05).max(0.2);
    let t = if looped { t.rem_euclid(span) } else { t.clamp(0.0, span) };
    let n = (dur * fps).floor().max(1.0) as usize;
    ((t * fps + 1e-6).floor() as usize).min(n - 1)
}

fn walk<'a>(n: &'a Node, defs: &'a HashMap<String, Node>, f: &mut dyn FnMut(&'a Video)) {
    match n {
        Node::Video(v) => f(v),
        Node::Group(g) => g.children.iter().for_each(|c| walk(c, defs, f)),
        Node::Box(b) => b.children.iter().for_each(|c| walk(c, defs, f)),
        Node::Motion(ss) => ss.iter().flatten().for_each(|c| walk(c, defs, f)),
        Node::Use { id } => {
            if let Some(d) = defs.get(id) {
                walk(d, defs, f)
            }
        }
        _ => {}
    }
}

/// Scan every frame for clips, probe their durations, plan which frames each needs.
pub fn plan(spec: &Spec) -> Result<()> {
    let mut durations: HashMap<String, f64> = HashMap::new();
    let mut plans: HashMap<Key, Plan> = HashMap::new();
    for (fi, frame) in spec.frames.iter().enumerate() {
        let mut found: Vec<&Video> = vec![];
        for n in frame {
            walk(n, &spec.defs, &mut |v| found.push(v));
        }
        for v in found {
            if !durations.contains_key(&v.src) {
                durations.insert(v.src.clone(), probe_duration(&crate::raster::resolve(&v.src))?);
            }
            let idx = frame_index(v.time, v.looped, durations[&v.src], spec.fps);
            let p = plans.entry(key(v)).or_insert(Plan { needed: BTreeSet::new(), first: fi, last: fi });
            p.needed.insert(idx);
            p.last = fi;
        }
    }
    *CLIPS.write().unwrap() = Some(Arc::new(Clips { durations, plans, frames: RwLock::new(HashMap::new()), fps: spec.fps }));
    Ok(())
}

fn decode(k: &Key, needed: &BTreeSet<usize>, fps: f64) -> Result<HashMap<usize, Arc<Pixmap>>> {
    let (w, h) = (k.w, k.h);
    let fit = match k.fit.as_str() {
        "cover" => format!("scale={w}:{h}:force_original_aspect_ratio=increase:flags=bicubic,crop={w}:{h}"),
        "fill" => format!("scale={w}:{h}:flags=bicubic"),
        _ => format!("scale={w}:{h}:force_original_aspect_ratio=decrease:flags=bicubic,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black@0"),
    };
    let last = *needed.iter().next_back().unwrap_or(&0);
    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(crate::raster::resolve(&k.src))
        .args(["-vf", &format!("fps={fps},{fit},format=rgba"), "-frames:v", &(last + 1).to_string(), "-f", "rawvideo", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn ffmpeg (clip decode)")?;
    let mut out = child.stdout.take().unwrap();
    let size = (w * h * 4) as usize;
    let mut frames = HashMap::new();
    let mut i = 0usize;
    let mut buf = vec![0u8; size];
    let mut lastgood: Option<Arc<Pixmap>> = None;
    loop {
        if let Err(e) = out.read_exact(&mut buf) {
            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                break;
            }
            return Err(e.into());
        }
        if needed.contains(&i) {
            let mut data = buf.clone();
            for p in data.chunks_exact_mut(4) {
                let a = p[3] as u16;
                if a < 255 {
                    p[0] = ((p[0] as u16 * a + 127) / 255) as u8;
                    p[1] = ((p[1] as u16 * a + 127) / 255) as u8;
                    p[2] = ((p[2] as u16 * a + 127) / 255) as u8;
                }
            }
            let pm = Arc::new(Pixmap::from_vec(data, IntSize::from_wh(w, h).unwrap()).unwrap());
            lastgood = Some(pm.clone());
            frames.insert(i, pm);
        }
        i += 1;
    }
    let st = child.wait()?;
    if !st.success() && frames.is_empty() {
        let mut e = String::new();
        child.stderr.take().map(|mut s| s.read_to_string(&mut e));
        bail!("clip decode failed for {}: {e}", k.src);
    }
    // A clip that decodes a frame short: hold the last frame.
    if let Some(l) = lastgood {
        for n in needed {
            frames.entry(*n).or_insert_with(|| l.clone());
        }
    }
    Ok(frames)
}

/// Make sure every clip used by frames [a, b) is decoded; drop clips finished before `a`.
pub fn prepare(a: usize, b: usize) -> Result<()> {
    let Some(c) = clips() else { return Ok(()) };
    c.frames.write().unwrap().retain(|k, _| c.plans.get(k).map(|p| p.last >= a).unwrap_or(false));
    let todo: Vec<&Key> = {
        let have = c.frames.read().unwrap();
        c.plans.iter().filter(|(k, p)| p.first < b && p.last >= a && !have.contains_key(*k)).map(|(k, _)| k).collect()
    };
    let decoded: Vec<(Key, HashMap<usize, Arc<Pixmap>>)> = todo
        .par_iter()
        .map(|k| decode(k, &c.plans[*k].needed, c.fps).map(|f| ((*k).clone(), f)))
        .collect::<Result<_>>()?;
    let mut w = c.frames.write().unwrap();
    for (k, f) in decoded {
        w.insert(k, Arc::new(f));
    }
    Ok(())
}

pub fn frame(v: &Video) -> Option<Arc<Pixmap>> {
    let c = clips()?;
    let dur = *c.durations.get(&v.src)?;
    let idx = frame_index(v.time, v.looped, dur, c.fps);
    let clip = c.frames.read().unwrap().get(&key(v))?.clone();
    clip.get(&idx).cloned()
}
