//! `gymia-render studio`: a local preview app.
//!
//! Serves a web UI on 127.0.0.1, renders preview frames on demand (JPEG, optionally
//! downscaled), reloads the scene when its files change and renders the MP4 in a
//! child process so the preview stays responsive.
//!
//! A scene is either a spec JSON file or a script (`.mjs`, `.js`, `.ts`, or any
//! command via `--cmd`). Scripts run with `GYMIA_RENDER_STUDIO=1` set and print the
//! spec JSON to stdout; a script that prints nothing may instead write
//! `<scene name>.json` next to itself.

use crate::{raster, render, spec::Spec, video};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response, Server};

const INDEX_HTML: &str = include_str!("studio/index.html");
const DEFAULT_PORT: u16 = 3210;
const WATCH_INTERVAL: Duration = Duration::from_millis(300);
const WATCH_DEPTH: usize = 4;
const SKIP_DIRS: [&str; 5] = ["node_modules", "target", "dist", "build", "out"];
/// Sample rate the waveform peaks are computed at.
const PEAK_RATE: f64 = 8000.0;

struct Opts {
    scene: PathBuf,
    port: u16,
    open: bool,
    fonts: PathBuf,
    cmd: Option<String>,
}

fn parse_opts(args: Vec<String>) -> Result<Opts> {
    let mut it = args.into_iter();
    let mut scene = None;
    let mut opts = Opts { scene: PathBuf::new(), port: DEFAULT_PORT, open: true, fonts: crate::default_fonts_dir(), cmd: None };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" => opts.port = it.next().context("--port N")?.parse().context("--port N")?,
            "--no-open" => opts.open = false,
            "--fonts" => opts.fonts = it.next().context("--fonts DIR")?.into(),
            "--cmd" => opts.cmd = Some(it.next().context("--cmd \"node build.mjs\"")?),
            "-h" | "--help" => {
                println!("usage: gymia-render studio <scene.json | scene.mjs | scene.ts> [--port N] [--no-open] [--fonts DIR] [--cmd \"node build.mjs\"]");
                std::process::exit(0);
            }
            s if scene.is_none() && !s.starts_with("--") => scene = Some(PathBuf::from(s)),
            s => bail!("unknown studio arg {s}"),
        }
    }
    let scene = scene.context("missing scene path: gymia-render studio <scene.json | scene.mjs>")?;
    opts.scene = strip_verbatim(std::fs::canonicalize(&scene).with_context(|| format!("scene not found: {}", scene.display()))?);
    Ok(opts)
}

/// The scene as last loaded without errors.
struct Loaded {
    spec: Arc<Spec>,
    raw: Arc<Vec<u8>>,
    assets: PathBuf,
    version: u64,
    load_ms: f64,
}

#[derive(Default)]
struct Job {
    running: bool,
    done: usize,
    total: usize,
    error: Option<String>,
    out: Option<PathBuf>,
    secs: f64,
    version: u64,
    seq: u64,
}

/// Mixed preview audio for one spec version.
#[derive(Clone)]
struct PreviewAudio {
    version: u64,
    path: PathBuf,
    /// Peak level (0..1) per video frame, for the timeline waveform.
    peaks: Arc<Vec<f32>>,
}

struct Studio {
    opts: Opts,
    dir: PathBuf,
    out_dir: PathBuf,
    stem: String,
    current: RwLock<Option<Loaded>>,
    error: RwLock<Option<String>>,
    version: AtomicU64,
    job: Mutex<Job>,
    /// Held while building, so concurrent requests wait for one build.
    audio: Mutex<Option<PreviewAudio>>,
}

pub fn run(args: Vec<String>) -> Result<()> {
    let opts = parse_opts(args)?;
    crate::text::load(&opts.fonts)?;
    let dir = opts.scene.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    let stem = opts.scene.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "scene".into());
    let studio = Arc::new(Studio {
        out_dir: dir.join("out"),
        dir,
        stem,
        opts,
        current: RwLock::new(None),
        error: RwLock::new(None),
        version: AtomicU64::new(0),
        job: Mutex::new(Job::default()),
        audio: Mutex::new(None),
    });
    studio.reload();

    let (server, port) = bind(studio.opts.port)?;
    let url = format!("http://127.0.0.1:{port}");
    eprintln!("gymia-render studio: {} -> {url}  (Ctrl+C to stop)", studio.opts.scene.display());
    if studio.opts.open {
        open_browser(&url);
    }

    let watcher = studio.clone();
    std::thread::spawn(move || watcher.watch());

    let server = Arc::new(server);
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let (server, studio) = (server.clone(), studio.clone());
            std::thread::spawn(move || {
                while let Ok(req) = server.recv() {
                    studio.handle(req);
                }
            })
        })
        .collect();
    for w in workers {
        w.join().ok();
    }
    Ok(())
}

/// Windows `canonicalize` returns `\\?\C:\...`; drop the prefix for local drives so paths read normally.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => p,
    }
}

fn bind(port: u16) -> Result<(Server, u16)> {
    for p in port..port.saturating_add(20) {
        if let Ok(s) = Server::http(("127.0.0.1", p)) {
            return Ok((s, p));
        }
    }
    bail!("no free port in {port}..{}", port.saturating_add(20))
}

fn open_browser(url: &str) {
    let r = if cfg!(windows) {
        Command::new("cmd").args(["/C", "start", "", url]).spawn()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(url).spawn()
    } else {
        Command::new("xdg-open").arg(url).spawn()
    };
    if r.is_err() {
        eprintln!("open {url} in your browser");
    }
}

/// Remove ANSI escape sequences (`ESC [ ... letter`) so tool output reads cleanly in the UI.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn tail(bytes: &[u8], lines: usize) -> String {
    let s = strip_ansi(&String::from_utf8_lossy(bytes));
    let all: Vec<&str> = s.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

fn header(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).expect("valid header")
}

fn query(url: &str) -> Vec<(String, String)> {
    url.split_once('?')
        .map(|(_, q)| q.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect())
        .unwrap_or_default()
}

fn query_num<T: std::str::FromStr>(q: &[(String, String)], key: &str) -> Option<T> {
    q.iter().find(|(k, _)| k == key).and_then(|(_, v)| v.parse().ok())
}

impl Studio {
    fn is_script(&self) -> bool {
        self.opts.cmd.is_some() || !self.opts.scene.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))
    }

    /// Spec JSON bytes: the file itself, or what the scene script prints.
    fn build(&self) -> Result<Vec<u8>> {
        if !self.is_script() {
            return std::fs::read(&self.opts.scene).with_context(|| format!("read {}", self.opts.scene.display()));
        }
        let mut cmd = match &self.opts.cmd {
            Some(c) if cfg!(windows) => {
                let mut x = Command::new("cmd");
                x.args(["/C", c]);
                x
            }
            Some(c) => {
                let mut x = Command::new("sh");
                x.args(["-c", c]);
                x
            }
            None => {
                let mut x = Command::new("node");
                let ext = self.opts.scene.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                if ext == "ts" || ext == "mts" {
                    x.args(["--experimental-strip-types", "--no-warnings"]);
                }
                x.arg(&self.opts.scene);
                x
            }
        };
        let out = cmd
            .current_dir(&self.dir)
            .env("GYMIA_RENDER_STUDIO", "1")
            .env("NO_COLOR", "1")
            .env("FORCE_COLOR", "0")
            .stdin(Stdio::null())
            .output()
            .context("run the scene script (is Node.js installed and on PATH?)")?;
        if !out.status.success() {
            bail!("scene script failed ({}):\n{}", out.status, tail(&out.stderr, 30));
        }
        let stdout = out.stdout.trim_ascii();
        if stdout.first() == Some(&b'{') {
            return Ok(stdout.to_vec());
        }
        let sibling = self.dir.join(format!("{}.json", self.stem));
        if sibling.is_file() {
            return std::fs::read(&sibling).with_context(|| format!("read {}", sibling.display()));
        }
        bail!("the scene script printed no spec. Print the spec JSON to stdout when GYMIA_RENDER_STUDIO=1 is set.")
    }

    fn reload(&self) {
        let t = Instant::now();
        let loaded = (|| -> Result<(Spec, Vec<u8>)> {
            let raw = self.build()?;
            let spec: Spec = serde_json::from_slice(&raw).map_err(|e| anyhow!("invalid spec JSON: {e}"))?;
            if spec.frames.is_empty() {
                bail!("the spec has no frames");
            }
            Ok((spec, raw))
        })();
        let (spec, raw) = match loaded {
            Ok(x) => x,
            Err(e) => return self.fail(e),
        };
        let assets = spec.assets_dir.as_ref().map(|a| self.dir.join(a)).unwrap_or_else(|| self.dir.clone());
        raster::set_assets_dir(assets.clone());
        raster::clear_caches();
        if let Err(e) = video::plan(&spec) {
            return self.fail(e);
        }
        let version = self.version.fetch_add(1, Ordering::SeqCst) + 1;
        let load_ms = t.elapsed().as_secs_f64() * 1000.0;
        eprintln!("loaded {} frames in {load_ms:.0} ms (v{version})", spec.frames.len());
        *self.current.write().unwrap() = Some(Loaded { spec: Arc::new(spec), raw: Arc::new(raw), assets, version, load_ms });
        *self.error.write().unwrap() = None;
    }

    fn fail(&self, e: anyhow::Error) {
        let msg = format!("{e:#}");
        eprintln!("scene error: {msg}");
        *self.error.write().unwrap() = Some(msg);
    }

    /// Paths whose changes trigger a reload.
    fn watched(&self) -> Vec<PathBuf> {
        if !self.is_script() {
            return vec![self.opts.scene.clone()];
        }
        let mut files = vec![];
        let mut stack = vec![(self.dir.clone(), 0usize)];
        while let Some((d, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                if p.is_dir() {
                    if depth < WATCH_DEPTH && !SKIP_DIRS.contains(&name.as_str()) && p != self.out_dir {
                        stack.push((p, depth + 1));
                    }
                } else {
                    files.push(p);
                }
            }
        }
        files
    }

    fn fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        for p in self.watched() {
            if let Ok(m) = std::fs::metadata(&p) {
                p.hash(&mut h);
                m.len().hash(&mut h);
                m.modified().ok().hash(&mut h);
            }
        }
        h.finish()
    }

    fn watch(&self) {
        let mut last = self.fingerprint();
        loop {
            std::thread::sleep(WATCH_INTERVAL);
            let fp = self.fingerprint();
            if fp != last {
                // Let editors finish writing before reading.
                std::thread::sleep(Duration::from_millis(80));
                last = self.fingerprint();
                self.reload();
            }
        }
    }

    fn handle(self: &Arc<Self>, req: Request) {
        let url = req.url().to_string();
        let path = url.split('?').next().unwrap_or("/").to_string();
        let q = query(&url);
        let result = match (req.method(), path.as_str()) {
            (Method::Get, "/") => Ok(Response::from_string(INDEX_HTML).with_header(header("Content-Type", "text/html; charset=utf-8"))),
            (Method::Get, "/api/meta") => Ok(json(self.meta())),
            (Method::Get, "/api/frame") => self.frame(&q),
            (Method::Get, "/api/still") => self.still(&q),
            (Method::Get, "/api/render") => Ok(json(self.job_status())),
            (Method::Post, "/api/render") => self.start_render().map(|_| json(self.job_status())),
            (Method::Post, "/api/reload") => {
                self.reload();
                Ok(json(self.meta()))
            }
            (Method::Get, "/api/output") => {
                let path = self.job.lock().unwrap().out.clone();
                return serve_file(req, path, "video/mp4");
            }
            (Method::Get, "/api/audio") => {
                let path = self.preview_audio().ok().flatten().map(|a| a.path);
                return serve_file(req, path, "audio/mp4");
            }
            (Method::Get, "/api/peaks") => self.preview_audio().map(|a| {
                json(match a {
                    Some(a) => serde_json::json!({ "version": a.version, "peaks": a.peaks.as_slice() }),
                    None => serde_json::json!({ "version": self.version.load(Ordering::SeqCst), "peaks": null }),
                })
            }),
            _ => Ok(Response::from_string("not found").with_status_code(404)),
        };
        let resp = result.unwrap_or_else(|e| {
            Response::from_string(serde_json::json!({ "error": format!("{e:#}") }).to_string())
                .with_status_code(500)
                .with_header(header("Content-Type", "application/json"))
        });
        req.respond(resp).ok();
    }

    fn meta(&self) -> serde_json::Value {
        let cur = self.current.read().unwrap();
        let error = self.error.read().unwrap().clone();
        let scene = self.opts.scene.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        match cur.as_ref() {
            Some(l) => serde_json::json!({
                "version": l.version,
                "scene": scene,
                "path": self.opts.scene.display().to_string(),
                "kind": if self.is_script() { "script" } else { "json" },
                "width": l.spec.width,
                "height": l.spec.height,
                "fps": l.spec.fps,
                "frames": l.spec.frames.len(),
                "background": l.spec.background,
                "audioTracks": l.spec.audio.len(),
                "loadMs": l.load_ms,
                "error": error,
            }),
            None => serde_json::json!({ "version": 0, "scene": scene, "path": self.opts.scene.display().to_string(), "error": error }),
        }
    }

    fn snapshot(&self) -> Result<(Arc<Spec>, u64)> {
        let cur = self.current.read().unwrap();
        let l = cur.as_ref().ok_or_else(|| anyhow!("the scene has not loaded yet"))?;
        Ok((l.spec.clone(), l.version))
    }

    fn render_pixmap(&self, spec: &Spec, f: usize) -> Result<resvg::tiny_skia::Pixmap> {
        let f = f.min(spec.frames.len() - 1);
        video::prepare(f, f + 1)?;
        let scene = render::Scene { defs: &spec.defs, w: spec.width, h: spec.height, prefix: None };
        Ok(render::render_frame(spec, &scene, f))
    }

    /// Preview frame as JPEG, downscaled to height `h` when given.
    fn frame(&self, q: &[(String, String)]) -> Result<Response<std::io::Cursor<Vec<u8>>>> {
        let (spec, version) = self.snapshot()?;
        let f: usize = query_num(q, "f").unwrap_or(0);
        let t = Instant::now();
        let pm = self.render_pixmap(&spec, f)?;
        let (w, h) = (pm.width(), pm.height());
        let target_h: u32 = query_num(q, "h").unwrap_or(h).clamp(16, h);
        let (tw, th, rgba) = if target_h < h {
            let tw = ((w as u64 * target_h as u64) / h as u64).max(1) as u32;
            (tw, target_h, downscale(pm.data(), w, h, tw, target_h)?)
        } else {
            (w, h, pm.take())
        };
        // Pixels are premultiplied, so dropping alpha composites over black.
        let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        let mut jpeg = Vec::with_capacity(rgb.len() / 8);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 86).encode(&rgb, tw, th, image::ExtendedColorType::Rgb8)?;
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        Ok(Response::from_data(jpeg)
            .with_header(header("Content-Type", "image/jpeg"))
            .with_header(header("Cache-Control", "no-store"))
            .with_header(header("X-Render-Ms", &format!("{ms:.1}")))
            .with_header(header("X-Spec-Version", &version.to_string())))
    }

    /// Full-resolution PNG download.
    fn still(&self, q: &[(String, String)]) -> Result<Response<std::io::Cursor<Vec<u8>>>> {
        let (spec, _) = self.snapshot()?;
        let f: usize = query_num::<usize>(q, "f").unwrap_or(0).min(spec.frames.len() - 1);
        let png = self.render_pixmap(&spec, f)?.encode_png().context("encode png")?;
        let name = format!("{}-f{f:05}.png", self.stem);
        Ok(Response::from_data(png)
            .with_header(header("Content-Type", "image/png"))
            .with_header(header("Content-Disposition", &format!("attachment; filename=\"{name}\""))))
    }

    fn job_status(&self) -> serde_json::Value {
        let j = self.job.lock().unwrap();
        serde_json::json!({
            "running": j.running,
            "done": j.done,
            "total": j.total,
            "error": j.error,
            "out": j.out.as_ref().map(|p| p.display().to_string()),
            "secs": j.secs,
            "version": j.version,
            "seq": j.seq,
        })
    }

    fn start_render(self: &Arc<Self>) -> Result<()> {
        let mut job = self.job.lock().unwrap();
        if job.running {
            bail!("a render is already running");
        }
        let (raw, assets, version, total) = {
            let cur = self.current.read().unwrap();
            let l = cur.as_ref().ok_or_else(|| anyhow!("the scene has not loaded yet"))?;
            (l.raw.clone(), l.assets.clone(), l.version, l.spec.frames.len())
        };
        std::fs::create_dir_all(&self.out_dir).with_context(|| format!("create {}", self.out_dir.display()))?;
        let spec_path = self.out_dir.join(format!("{}.studio.json", self.stem));
        std::fs::write(&spec_path, raw.as_slice()).with_context(|| format!("write {}", spec_path.display()))?;
        let out = self.out_dir.join(format!("{}.mp4", self.stem));
        let exe = std::env::current_exe().context("locate gymia-render executable")?;
        let mut child = Command::new(exe)
            .arg(&spec_path)
            .arg("-o")
            .arg(&out)
            .arg("--progress")
            .arg("--fonts")
            .arg(&self.opts.fonts)
            .arg("--assets-dir")
            .arg(&assets)
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("start the render")?;
        *job = Job { running: true, done: 0, total, error: None, out: None, secs: 0.0, version, seq: job.seq + 1 };
        drop(job);

        let studio = self.clone();
        let stderr = child.stderr.take().expect("piped stderr");
        std::thread::spawn(move || {
            let t = Instant::now();
            let mut log: Vec<String> = vec![];
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut parts = line.split_whitespace();
                if parts.next() == Some("progress") {
                    let done = parts.next().and_then(|x| x.parse().ok());
                    let mut j = studio.job.lock().unwrap();
                    if let Some(d) = done {
                        j.done = d;
                    }
                    j.secs = t.elapsed().as_secs_f64();
                } else {
                    log.push(line);
                }
            }
            let ok = child.wait().map(|s| s.success()).unwrap_or(false);
            let mut j = studio.job.lock().unwrap();
            j.running = false;
            j.secs = t.elapsed().as_secs_f64();
            if ok {
                j.done = j.total;
                j.out = Some(out);
            } else {
                let n = log.len();
                j.error = Some(log[n.saturating_sub(20)..].join("\n")).filter(|s| !s.is_empty()).or(Some("the render failed".into()));
            }
        });
        Ok(())
    }

    /// Mix the spec's audio tracks into one AAC file (cached per spec version) and
    /// measure a peak per video frame. `None` when the scene has no audio.
    fn preview_audio(&self) -> Result<Option<PreviewAudio>> {
        let (spec, version) = self.snapshot()?;
        if spec.audio.is_empty() {
            return Ok(None);
        }
        let mut cache = self.audio.lock().unwrap();
        if let Some(a) = cache.as_ref().filter(|a| a.version == version) {
            return Ok(Some(a.clone()));
        }
        std::fs::create_dir_all(&self.out_dir).with_context(|| format!("create {}", self.out_dir.display()))?;
        let path = self.out_dir.join(format!("{}.preview.m4a", self.stem));
        let n = spec.frames.len();
        let dur = n as f64 / spec.fps;
        let tracks: Vec<&crate::spec::AudioTrack> = spec.audio.iter().collect();
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
        for t in &tracks {
            cmd.arg("-i").arg(raster::resolve(&t.src));
        }
        let out = cmd
            .args(["-filter_complex", &crate::audio_mix_filter(&tracks, 0, dur), "-map", "[aout]", "-c:a", "aac", "-b:a", "160k", "-ar", "48000", "-ac", "2"])
            .arg(&path)
            .stdin(Stdio::null())
            .output()
            .context("run ffmpeg for the preview audio")?;
        if !out.status.success() {
            bail!("preview audio failed:\n{}", tail(&out.stderr, 12));
        }
        let peaks = frame_peaks(&path, spec.fps, n)?;
        let a = PreviewAudio { version, path, peaks: Arc::new(peaks) };
        *cache = Some(a.clone());
        Ok(Some(a))
    }
}

/// Peak level per video frame of an audio file (mono mixdown at `PEAK_RATE`), scaled so the loudest frame is 1.
fn frame_peaks(path: &Path, fps: f64, frames: usize) -> Result<Vec<f32>> {
    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-ac", "1", "-ar", &PEAK_RATE.to_string(), "-f", "f32le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("run ffmpeg for the waveform")?;
    let mut bytes = vec![];
    child.stdout.take().expect("piped stdout").read_to_end(&mut bytes)?;
    child.wait()?;
    let samples: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs()).collect();
    let per_frame = PEAK_RATE / fps;
    let mut peaks: Vec<f32> = (0..frames)
        .map(|f| {
            let a = (f as f64 * per_frame) as usize;
            let b = (((f + 1) as f64 * per_frame) as usize).min(samples.len());
            samples.get(a..b).map(|s| s.iter().cloned().fold(0.0, f32::max)).unwrap_or(0.0)
        })
        .collect();
    let max = peaks.iter().cloned().fold(0.0, f32::max);
    if max > 0.0 {
        peaks.iter_mut().for_each(|p| *p = (*p / max * 1000.0).round() / 1000.0);
    }
    Ok(peaks)
}

/// Serve a file with HTTP range support (media elements need it to seek); 404 when missing.
fn serve_file(req: Request, path: Option<PathBuf>, content_type: &str) {
    let Some(data) = path.and_then(|p| std::fs::read(p).ok()) else {
        req.respond(Response::from_string("not available").with_status_code(404)).ok();
        return;
    };
    let len = data.len();
    let range = req
        .headers()
        .iter()
        .find(|h| h.field.equiv("Range"))
        .and_then(|h| h.value.as_str().strip_prefix("bytes=").map(str::to_string))
        .and_then(|r| parse_range(&r, len));
    let base = |body: Vec<u8>| {
        Response::from_data(body)
            .with_header(header("Content-Type", content_type))
            .with_header(header("Accept-Ranges", "bytes"))
            .with_header(header("Cache-Control", "no-store"))
    };
    let resp = match range {
        Some((s, e)) => base(data[s..=e].to_vec()).with_status_code(206).with_header(header("Content-Range", &format!("bytes {s}-{e}/{len}"))),
        None => base(data),
    };
    req.respond(resp).ok();
}

/// `a-b` / `a-` byte range (after `bytes=`) clamped to `len`; None when unsatisfiable.
fn parse_range(r: &str, len: usize) -> Option<(usize, usize)> {
    let (a, b) = r.split_once('-')?;
    let start: usize = a.parse().ok()?;
    let end: usize = if b.is_empty() { len.checked_sub(1)? } else { b.parse::<usize>().ok()?.min(len.checked_sub(1)?) };
    (start <= end && start < len).then_some((start, end))
}

fn json(v: serde_json::Value) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_data(v.to_string().into_bytes())
        .with_header(header("Content-Type", "application/json"))
        .with_header(header("Cache-Control", "no-store"))
}

fn downscale(rgba: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Result<Vec<u8>> {
    use fast_image_resize::{images::Image, images::ImageRef, FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
    let src = ImageRef::new(w, h, rgba, PixelType::U8x4).map_err(|e| anyhow!("resize source: {e:?}"))?;
    let mut dst = Image::new(tw, th, PixelType::U8x4);
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear)).use_alpha(false);
    Resizer::new().resize(&src, &mut dst, &opts).map_err(|e| anyhow!("resize: {e:?}"))?;
    Ok(dst.into_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi_colours() {
        assert_eq!(strip_ansi("\u{1b}[90m    at x\u{1b}[39m"), "    at x");
        assert_eq!(strip_ansi("plain"), "plain");
    }

    #[test]
    fn strips_windows_verbatim_prefix() {
        assert_eq!(strip_verbatim(PathBuf::from(r"\\?\C:\a\b.mjs")), PathBuf::from(r"C:\a\b.mjs"));
        assert_eq!(strip_verbatim(PathBuf::from("/home/a.mjs")), PathBuf::from("/home/a.mjs"));
    }

    #[test]
    fn parses_ranges() {
        assert_eq!(parse_range("0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("900-", 1000), Some((900, 999)));
        assert_eq!(parse_range("0-5000", 1000), Some((0, 999)));
        assert_eq!(parse_range("1000-", 1000), None);
        assert_eq!(parse_range("0-", 0), None);
    }

    #[test]
    fn parses_query() {
        let q = query("/api/frame?f=12&h=960");
        assert_eq!(query_num::<usize>(&q, "f"), Some(12));
        assert_eq!(query_num::<u32>(&q, "h"), Some(960));
        assert_eq!(query_num::<u32>(&q, "x"), None);
    }
}
