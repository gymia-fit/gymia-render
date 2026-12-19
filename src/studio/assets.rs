//! A project's assets: the 3D models, images, videos and sounds in its assets folder.

use crate::{render, spec::Spec};
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Component, Path, PathBuf};

const DEPTH: usize = 4;
/// Folder for reference images: pictures the AI works from, not part of the video.
pub const REFERENCES: &str = "references/";
/// Longest side of a reference image sent to the AI.
const REFERENCE_SIDE: u32 = 1280;
const SKIP_DIRS: [&str; 5] = ["node_modules", "target", "dist", "build", "out"];

pub fn kind(p: &Path) -> Option<&'static str> {
    let ext = p.extension()?.to_string_lossy().to_lowercase();
    Some(match ext.as_str() {
        "glb" | "gltf" => "model",
        "png" | "jpg" | "jpeg" | "webp" | "svg" | "gif" | "hdr" => "image",
        "mp4" | "mov" | "webm" | "mkv" | "m4v" => "video",
        "wav" | "mp3" | "m4a" | "aac" | "ogg" | "flac" | "opus" => "audio",
        _ => return None,
    })
}

pub fn content_type(p: &Path) -> &'static str {
    match p.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("wav") => "audio/wav",
        Some("mp3") => "audio/mpeg",
        Some("m4a" | "aac") => "audio/mp4",
        Some("ogg" | "opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("glb") => "model/gltf-binary",
        Some("gltf") => "model/gltf+json",
        _ => "application/octet-stream",
    }
}

/// `rel` (with `/`) inside `root`; refuses absolute paths and `..`.
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf> {
    let rel = rel.trim_start_matches("./");
    let p = Path::new(rel);
    if rel.is_empty() || p.components().any(|c| !matches!(c, Component::Normal(_))) {
        bail!("bad asset path {rel}");
    }
    Ok(root.join(p))
}

fn rel_of(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

/// Every asset under `root`, the ones the spec uses first. `spec_raw` is the loaded spec JSON.
pub fn list(root: &Path, out_dir: &Path, spec_raw: &[u8]) -> Vec<serde_json::Value> {
    let raw = String::from_utf8_lossy(spec_raw);
    let mut found = vec![];
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if p.is_dir() {
                if depth < DEPTH && !SKIP_DIRS.contains(&name.as_str()) && p != out_dir {
                    stack.push((p, depth + 1));
                }
                continue;
            }
            let Some(k) = kind(&p) else { continue };
            let rel = rel_of(root, &p);
            let used = raw.contains(&format!("\"{rel}\"")) || raw.contains(&format!("\"./{rel}\""));
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            found.push((used, k, rel, name, size));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)).then(a.2.cmp(&b.2)));
    found
        .into_iter()
        .map(|(used, kind, path, name, size)| {
            let reference = path.starts_with(REFERENCES);
            serde_json::json!({ "path": path, "name": name, "kind": kind, "size": size, "used": used, "reference": reference })
        })
        .collect()
}

/// A square render of a model asset, turned `yaw` / `pitch` degrees.
pub fn view_model(rel: &str, yaw: f32, pitch: f32, size: u32) -> Result<resvg::tiny_skia::Pixmap> {
    let size = size.clamp(64, 1024);
    let v = serde_json::json!({
        "width": size, "height": size, "fps": 30, "background": "#0a0b0f",
        "frames": [[{ "t": "model", "src": rel, "x": 0, "y": 0, "w": size, "h": size, "rotX": pitch, "rotY": yaw, "zoom": 0.9 }]],
    });
    let spec: Spec = serde_json::from_value(v).map_err(|e| anyhow!("model view spec: {e}"))?;
    let scene = render::Scene { defs: &spec.defs, w: spec.width, h: spec.height, prefix: None };
    Ok(render::render_frame(&spec, &scene, 0))
}

/// Write an uploaded file; the replaced file is kept in `out/.replaced/`.
pub fn write(root: &Path, out_dir: &Path, rel: &str, data: &[u8]) -> Result<String> {
    let p = resolve(root, rel)?;
    if kind(&p).is_none() {
        bail!("only 3D models, images, videos and sounds can be added");
    }
    if p.is_file() {
        let keep = out_dir.join(".replaced");
        std::fs::create_dir_all(&keep)?;
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        std::fs::copy(&p, keep.join(format!("{stamp}-{name}"))).context("keep the old file")?;
    }
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&p, data).with_context(|| format!("write {}", p.display()))?;
    Ok(rel_of(root, &p))
}

/// Move `p` into `trash_dir` (named `<unix time>-<name>`), so a delete can be undone by hand.
pub fn to_trash(p: &Path, trash_dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(trash_dir).with_context(|| format!("create {}", trash_dir.display()))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dest = trash_dir.join(format!("{stamp}-{name}"));
    // rename fails across drives; fall back to copy + remove.
    if std::fs::rename(p, &dest).is_err() {
        std::fs::copy(p, &dest).with_context(|| format!("move {} to the trash", p.display()))?;
        std::fs::remove_file(p).with_context(|| format!("remove {}", p.display()))?;
    }
    Ok(dest)
}

/// Delete an asset: it moves to `out/.trash/`.
pub fn delete(root: &Path, out_dir: &Path, rel: &str) -> Result<()> {
    let p = resolve(root, rel)?;
    if !p.is_file() || kind(&p).is_none() {
        bail!("no asset {rel}");
    }
    to_trash(&p, &out_dir.join(".trash"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_extension() {
        assert_eq!(kind(Path::new("a/b.GLB")), Some("model"));
        assert_eq!(kind(Path::new("x.wav")), Some("audio"));
        assert_eq!(kind(Path::new("scene.mjs")), None);
    }

    #[test]
    fn asset_paths_stay_inside() {
        let root = Path::new("/p");
        assert_eq!(resolve(root, "3d/a.glb").unwrap(), root.join("3d/a.glb"));
        assert_eq!(resolve(root, "./a.png").unwrap(), root.join("a.png"));
        assert!(resolve(root, "../x.png").is_err());
        assert!(resolve(root, "/etc/x.png").is_err());
        assert!(resolve(root, "").is_err());
    }
}

/// An image file as a JPEG no larger than `REFERENCE_SIDE` on its longest side.
pub fn reference_jpeg(p: &Path) -> Result<Vec<u8>> {
    let img = image::open(p).with_context(|| format!("open {}", p.display()))?;
    let img = if img.width().max(img.height()) > REFERENCE_SIDE {
        img.resize(REFERENCE_SIDE, REFERENCE_SIDE, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    let mut out = std::io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85).encode_image(&img.to_rgb8()).context("encode the reference image")?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod delete_tests {
    use super::*;

    #[test]
    fn delete_moves_to_trash() {
        let dir = std::env::temp_dir().join(format!("gr-del-{}", std::process::id()));
        let out = dir.join("out");
        std::fs::create_dir_all(dir.join("img")).unwrap();
        std::fs::write(dir.join("img/a.png"), b"x").unwrap();
        assert!(delete(&dir, &out, "../a.png").is_err());
        assert!(delete(&dir, &out, "img/missing.png").is_err());
        delete(&dir, &out, "img/a.png").unwrap();
        assert!(!dir.join("img/a.png").exists());
        let trashed: Vec<_> = std::fs::read_dir(out.join(".trash")).unwrap().flatten().collect();
        assert_eq!(trashed.len(), 1);
        assert!(trashed[0].file_name().to_string_lossy().ends_with("-a.png"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
