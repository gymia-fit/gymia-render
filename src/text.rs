//! Fonts, shaping (rustybuzz), greedy line breaking and glyph outlines.
//!
//! Fonts load from `<family>-<weight>.ttf` files. An optional `fonts.json` in
//! the same folder names the default family and per-family fallbacks, e.g.
//! `{"default": "archivo", "fallbacks": {"archivo": ["golos"]}}` makes Golos
//! cover the glyphs Archivo lacks (Cyrillic) under the family name "archivo".
//! The colour-emoji font is always the last fallback. Weights follow the CSS
//! matching rule (900 -> 800 when 900 is missing).

use anyhow::{Context, Result};
use resvg::tiny_skia::{Path, PathBuilder};
use rustybuzz::ttf_parser::{self, GlyphId, OutlineBuilder};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

#[allow(dead_code)] // `data` owns the bytes `face` borrows; `name` is for debugging.
pub struct FontFace {
    pub name: String,
    pub data: &'static [u8],
    pub face: rustybuzz::Face<'static>,
    pub upem: f32,
    pub emoji: bool,
}

#[derive(serde::Deserialize, Default)]
struct FontConfig {
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    fallbacks: HashMap<String, Vec<String>>,
}

pub struct Fonts {
    pub faces: Vec<FontFace>,
    default_family: String,
    /// family (lowercase) -> weight -> chain of face ids (primary first)
    families: HashMap<String, Vec<(u16, Vec<usize>)>>,
    emoji: Option<usize>,
    pub emoji_family: Option<String>,
    pub emoji_path: Option<PathBuf>,
    outlines: RwLock<HashMap<(usize, u16), Option<Arc<Path>>>>,
}

static FONTS: OnceLock<Fonts> = OnceLock::new();

pub fn fonts() -> &'static Fonts {
    FONTS.get().expect("fonts not loaded")
}

fn leak(path: &FsPath) -> Result<&'static [u8]> {
    let b = std::fs::read(path).with_context(|| format!("read font {}", path.display()))?;
    Ok(Box::leak(b.into_boxed_slice()))
}

fn default_emoji() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("GYMIA_RENDER_EMOJI_FONT").or_else(|| std::env::var_os("GYMIA_EMOJI_FONT")) {
        return Some(PathBuf::from(p));
    }
    [
        "C:/Windows/Fonts/seguiemj.ttf",
        "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/noto/NotoColorEmoji.ttf",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.exists())
}

/// Load `<family>-<weight>.ttf` files from `dir` (e.g. archivo-800.ttf, golos-800.ttf, anton-400.ttf)
/// plus the optional `fonts.json` (default family and fallbacks).
pub fn load(dir: &FsPath) -> Result<()> {
    let mut faces = Vec::new();
    let mut by_file: HashMap<(String, u16), usize> = HashMap::new();
    for e in std::fs::read_dir(dir).with_context(|| format!("fonts dir {}", dir.display()))? {
        let p = e?.path();
        if p.extension().and_then(|x| x.to_str()) != Some("ttf") {
            continue;
        }
        let stem = p.file_stem().unwrap().to_string_lossy().to_lowercase();
        let Some((fam, w)) = stem.rsplit_once('-') else { continue };
        let Ok(w) = w.parse::<u16>() else { continue };
        let data = leak(&p)?;
        let face = rustybuzz::Face::from_slice(data, 0).context("parse font")?;
        let upem = face.units_per_em() as f32;
        by_file.insert((fam.to_string(), w), faces.len());
        faces.push(FontFace { name: stem.clone(), data, face, upem, emoji: false });
    }
    let mut emoji = None;
    let emoji_path = default_emoji();
    let mut emoji_family = None;
    if let Some(p) = &emoji_path {
        if let Ok(data) = leak(p) {
            if let Some(face) = rustybuzz::Face::from_slice(data, 0) {
                emoji_family = face
                    .names()
                    .into_iter()
                    .find(|n| n.name_id == ttf_parser::name_id::FAMILY && n.is_unicode())
                    .and_then(|n| n.to_string());
                let upem = face.units_per_em() as f32;
                emoji = Some(faces.len());
                faces.push(FontFace { name: "emoji".into(), data, face, upem, emoji: true });
            }
        }
    }
    let cfg: FontConfig = match std::fs::read(dir.join("fonts.json")) {
        Ok(b) => serde_json::from_slice(&b).context("parse fonts.json")?,
        Err(_) => FontConfig::default(),
    };
    // Family chains: the family's own face, then its configured fallbacks at the same weight.
    let mut families: HashMap<String, Vec<(u16, Vec<usize>)>> = HashMap::new();
    let mut fams: Vec<String> = by_file.keys().map(|k| k.0.clone()).collect();
    fams.sort();
    fams.dedup();
    anyhow::ensure!(!fams.is_empty(), "no <family>-<weight>.ttf fonts in {}", dir.display());
    for fam in &fams {
        let mut ws: Vec<u16> = by_file.keys().filter(|k| &k.0 == fam).map(|k| k.1).collect();
        ws.sort();
        let fallbacks = cfg.fallbacks.get(fam).cloned().unwrap_or_default();
        let list = ws
            .into_iter()
            .map(|w| {
                let mut chain = vec![by_file[&(fam.clone(), w)]];
                for fb in &fallbacks {
                    if let Some(g) = by_file.get(&(fb.to_lowercase(), w)) {
                        chain.push(*g);
                    }
                }
                (w, chain)
            })
            .collect();
        families.insert(fam.clone(), list);
    }
    let default_family = cfg.default.map(|d| d.to_lowercase()).filter(|d| families.contains_key(d)).unwrap_or_else(|| fams[0].clone());
    let fonts = Fonts { faces, default_family, families, emoji, emoji_family, emoji_path, outlines: RwLock::new(HashMap::new()) };
    FONTS.set(fonts).ok();
    Ok(())
}

impl Fonts {
    /// CSS font matching for weight: for w > 500 prefer heavier, then lighter.
    pub fn chain(&self, family: &str, weight: u16) -> Vec<usize> {
        let fam = family.to_lowercase();
        let list = self.families.get(&fam).unwrap_or_else(|| &self.families[&self.default_family]);
        let pick = if let Some(x) = list.iter().find(|(w, _)| *w == weight) {
            x
        } else if weight > 500 {
            list.iter().find(|(w, _)| *w > weight).or_else(|| list.iter().rev().find(|(w, _)| *w < weight)).unwrap()
        } else {
            list.iter().rev().find(|(w, _)| *w < weight).or_else(|| list.iter().find(|(w, _)| *w > weight)).unwrap()
        };
        let mut c = pick.1.clone();
        if let Some(e) = self.emoji {
            c.push(e);
        }
        c
    }

    pub fn outline(&self, face: usize, gid: u16) -> Option<Arc<Path>> {
        if let Some(p) = self.outlines.read().unwrap().get(&(face, gid)) {
            return p.clone();
        }
        let mut b = Outline(PathBuilder::new());
        let ok = self.faces[face].face.outline_glyph(GlyphId(gid), &mut b).is_some();
        let p = if ok { b.0.finish().map(Arc::new) } else { None };
        self.outlines.write().unwrap().insert((face, gid), p.clone());
        p
    }
}

struct Outline(PathBuilder);
impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y)
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y)
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y)
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y)
    }
    fn close(&mut self) {
        self.0.close()
    }
}

#[derive(Clone)]
pub struct PGlyph {
    pub face: usize,
    pub gid: u16,
    /// Pen x within the line, px.
    pub x: f32,
    pub y_off: f32,
    pub color: Option<usize>,
    /// For emoji glyphs: the cluster text (rendered through resvg).
    pub emoji: Option<String>,
    pub adv: f32,
}

#[derive(Clone)]
pub struct Line {
    pub glyphs: Vec<PGlyph>,
    pub width: f32,
}

#[derive(Clone)]
pub struct Laid {
    pub lines: Vec<Line>,
    pub width: f32,
    pub line_h: f32,
    /// Baseline offset from the top of each line box.
    pub base: f32,
    pub asc: f32,
    pub desc: f32,
    pub size: f32,
}

impl Laid {
    pub fn height(&self) -> f32 {
        self.lines.len() as f32 * self.line_h
    }
    /// Baseline of line i measured from the block top (CSS half-leading).
    pub fn baseline(&self, i: usize) -> f32 {
        i as f32 * self.line_h + self.base
    }
}

/// (ascent, descent, line gap) in em, the way Chrome reads them: typo metrics
/// when USE_TYPO_METRICS is set, else the Windows metrics (DirectWrite).
pub fn metrics(face: &rustybuzz::Face) -> (f32, f32, f32) {
    let upem = face.units_per_em() as f32;
    if let Some(os2) = face.tables().os2 {
        if os2.use_typographic_metrics() {
            return (os2.typographic_ascender() as f32 / upem, -(os2.typographic_descender() as f32) / upem, os2.typographic_line_gap() as f32 / upem);
        }
        if cfg!(windows) {
            return (os2.windows_ascender() as f32 / upem, -(os2.windows_descender() as f32) / upem, 0.0);
        }
    }
    (face.ascender() as f32 / upem, -(face.descender() as f32) / upem, face.line_gap() as f32 / upem)
}

struct Item {
    g: PGlyph,
    /// byte offset of the cluster in the text
    byte: usize,
}

fn is_joiner(c: char) -> bool {
    matches!(c, '\u{200d}' | '\u{fe0f}' | '\u{fe0e}' | '\u{20e3}') || ('\u{1f3fb}'..='\u{1f3ff}').contains(&c)
}

/// Shape + wrap. `max_w` None = no wrapping. `spans` carry an optional colour index.
pub fn layout(spans: &[(String, Option<usize>)], family: &str, weight: u16, size: f32, lh: Option<f32>, ls: f32, upper: bool, max_w: Option<f32>) -> Laid {
    let f = fonts();
    let chain = f.chain(family, weight);
    let primary = &f.faces[chain[0]];
    let scale = size / primary.upem;
    let _ = scale;
    let (pa, pd, pg) = metrics(&primary.face);
    let (asc, desc) = (pa * size, pd * size);

    // Flatten spans into one string with a colour per byte.
    let mut text = String::new();
    let mut colors: Vec<(usize, Option<usize>)> = vec![];
    for (s, c) in spans {
        colors.push((text.len(), *c));
        if upper {
            text.push_str(&s.to_uppercase());
        } else {
            text.push_str(s);
        }
    }
    let color_at = |b: usize| colors.iter().rev().find(|(o, _)| *o <= b).and_then(|(_, c)| *c);

    // Segment by face coverage.
    let mut segs: Vec<(usize, usize, usize)> = vec![]; // start, end, face
    let mut cur: Option<usize> = None;
    let mut seg_start = 0;
    for (i, c) in text.char_indices() {
        let face = if c == ' ' || is_joiner(c) {
            cur.unwrap_or(chain[0])
        } else {
            *chain.iter().find(|&&id| f.faces[id].face.glyph_index(c).is_some()).unwrap_or(&chain[0])
        };
        if Some(face) != cur {
            if let Some(cf) = cur {
                segs.push((seg_start, i, cf));
            }
            cur = Some(face);
            seg_start = i;
        }
    }
    if let Some(cf) = cur {
        segs.push((seg_start, text.len(), cf));
    }

    let mut items: Vec<Item> = vec![];
    let mut pen = 0.0f32;
    for (s, e, face_id) in segs {
        let ff = &f.faces[face_id];
        let sc = size / ff.upem;
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(&text[s..e]);
        buf.set_direction(rustybuzz::Direction::LeftToRight);
        let out = rustybuzz::shape(&ff.face, &[], buf);
        let infos = out.glyph_infos();
        let pos = out.glyph_positions();
        for (k, (gi, gp)) in infos.iter().zip(pos.iter()).enumerate() {
            let byte = s + gi.cluster as usize;
            let last_in_cluster = k + 1 >= infos.len() || infos[k + 1].cluster != gi.cluster;
            let mut adv = gp.x_advance as f32 * sc;
            if last_in_cluster {
                adv += ls;
            }
            let emoji = if ff.emoji {
                let end = if k + 1 < infos.len() { s + infos[k + 1].cluster as usize } else { e };
                Some(text[byte..end.max(byte)].to_string())
            } else {
                None
            };
            items.push(Item {
                g: PGlyph { face: face_id, gid: gi.glyph_id as u16, x: pen, y_off: gp.y_offset as f32 * sc, color: color_at(byte), emoji, adv },
                byte,
            });
            pen += adv;
        }
    }

    // Greedy wrap at spaces; `\n` forces a line break (CSS `white-space: pre-line`).
    let is_space = |it: &Item| text[it.byte..].starts_with(' ');
    let is_newline = |it: &Item| text[it.byte..].starts_with('\n') || text[it.byte..].starts_with('\r');
    let mut lines: Vec<Line> = vec![];
    let mut line: Vec<PGlyph> = vec![];
    let mut line_w = 0.0f32; // width without trailing spaces
    let mut run_w = 0.0f32; // including trailing spaces
    let mut i = 0;
    while i < items.len() {
        if is_newline(&items[i]) {
            lines.push(Line { glyphs: std::mem::take(&mut line), width: line_w });
            run_w = 0.0;
            line_w = 0.0;
            // "\r\n" is one break.
            let crlf = text[items[i].byte..].starts_with("\r\n");
            i += 1;
            if crlf && i < items.len() && text[items[i].byte..].starts_with('\n') {
                i += 1;
            }
            continue;
        }
        // next word: non-space glyphs, then its trailing spaces
        let mut j = i;
        while j < items.len() && !is_space(&items[j]) && !is_newline(&items[j]) {
            j += 1;
        }
        let mut k = j;
        while k < items.len() && is_space(&items[k]) {
            k += 1;
        }
        let word_w: f32 = items[i..j].iter().map(|x| x.g.adv).sum();
        let sp_w: f32 = items[j..k].iter().map(|x| x.g.adv).sum();
        if let Some(m) = max_w {
            if !line.is_empty() && run_w + word_w > m + 0.01 {
                lines.push(Line { glyphs: std::mem::take(&mut line), width: line_w });
                run_w = 0.0;
            }
        }
        for it in &items[i..k] {
            line.push(it.g.clone());
            run_w += it.g.adv;
        }
        line_w = run_w - sp_w;
        i = k;
    }
    lines.push(Line { glyphs: line, width: line_w });
    // Pen positions restart at each line.
    for l in &mut lines {
        let mut x = 0.0;
        for g in &mut l.glyphs {
            g.x = x;
            x += g.adv;
        }
    }
    // CSS line box: union of the inline boxes of the strut (primary face) and
    // every face actually used, each with its own half-leading. Like Chrome,
    // fallback faces only count when line-height is `normal`.
    let mut used: Vec<usize> = if lh.is_some() { Vec::new() } else { lines.iter().flat_map(|l| l.glyphs.iter().map(|g| g.face)).collect() };
    used.push(chain[0]);
    used.sort();
    used.dedup();
    let (mut top, mut bot) = (0.0f32, 0.0f32);
    for id in used {
        let (a, d, g) = metrics(&f.faces[id].face);
        let (a, d) = (a * size, d * size);
        let h = lh.map(|m| m * size).unwrap_or(a + d + if id == chain[0] { pg * size } else { g * size * 0.0 });
        let half = (h - (a + d)) / 2.0;
        top = top.max(a + half);
        bot = bot.max(d + half);
    }
    let width = lines.iter().map(|l| l.width).fold(0.0, f32::max);
    Laid { lines, width, line_h: top + bot, base: top, asc, desc, size }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn setup() {
        load(&FsPath::new(env!("CARGO_MANIFEST_DIR")).join("fonts")).unwrap();
    }

    fn lay(s: &str, max_w: Option<f32>) -> Laid {
        layout(&[(s.to_string(), None)], "", 700, 40.0, None, 0.0, false, max_w)
    }

    #[test]
    fn newline_forces_break_and_draws_no_glyph() {
        setup();
        let one = lay("ab cd", None);
        let two = lay("ab\ncd", None);
        let crlf = lay("ab\r\ncd", None);
        assert_eq!(one.lines.len(), 1);
        assert_eq!(two.lines.len(), 2);
        assert_eq!(crlf.lines.len(), 2);
        assert_eq!(two.lines[0].glyphs.len(), 2);
        assert_eq!(two.lines[1].glyphs.len(), 2);
    }

    #[test]
    fn wraps_at_spaces_when_too_wide() {
        setup();
        let wide = lay("one two three", None);
        let narrow = lay("one two three", Some(wide.width * 0.6));
        assert!(narrow.lines.len() >= 2);
    }

    #[test]
    fn unknown_family_uses_default_with_cyrillic_fallback() {
        setup();
        let f = fonts();
        let chain = f.chain("no-such-family", 700);
        assert_eq!(f.faces[chain[0]].name, "archivo-700");
        assert!(chain.iter().any(|&id| f.faces[id].name == "golos-700"));
    }
}
