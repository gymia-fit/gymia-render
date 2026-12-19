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

use crate::{raster, render, spec::{Node, Spec}, video};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response, Server};

const INDEX_HTML: &str = include_str!("studio/index.html");
const DEFAULT_PORT: u16 = 3210;
const WATCH_INTERVAL: Duration = Duration::from_millis(300);
const WATCH_DEPTH: usize = 4;
const SKIP_DIRS: [&str; 6] = ["gymia", "node_modules", "target", "dist", "build", "out"];
/// Sample rate the waveform peaks are computed at.
const PEAK_RATE: f64 = 8000.0;

/// Starter scene for "New project".
const TEMPLATE: &str = include_str!("studio/template.mjs");
/// The animation helpers scenes import as `./gymia/anim.mjs`.
const ANIM_LIB: &str = include_str!("../ts/anim.mjs");

/// Put the current anim.mjs in `<dir>/gymia/` (scenes import it relatively).
fn install_lib(dir: &Path) {
    let p = dir.join("gymia").join("anim.mjs");
    if std::fs::read_to_string(&p).ok().as_deref() == Some(ANIM_LIB) {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(dir.join("gymia")).and_then(|_| std::fs::write(&p, ANIM_LIB)) {
        eprintln!("could not write {}: {e}", p.display());
    }
}
/// JSON files that are never scenes.
const NOT_SCENES: [&str; 5] = ["package.json", "package-lock.json", "tsconfig.json", "fonts.json", "manifest.json"];
/// How deep project folders are searched for scenes.
const PROJECT_DEPTH: usize = 2;

struct Opts {
    /// The scene opened first.
    scene: PathBuf,
    /// Folders whose scenes are listed as projects.
    roots: Vec<PathBuf>,
    port: u16,
    open: bool,
    fonts: PathBuf,
    /// Build command for the first scene only.
    cmd: Option<String>,
}

fn parse_opts(args: Vec<String>) -> Result<Opts> {
    let mut it = args.into_iter();
    let mut paths = vec![];
    let mut opts =
        Opts { scene: PathBuf::new(), roots: vec![], port: DEFAULT_PORT, open: true, fonts: crate::default_fonts_dir(), cmd: None };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" => opts.port = it.next().context("--port N")?.parse().context("--port N")?,
            "--no-open" => opts.open = false,
            "--fonts" => opts.fonts = it.next().context("--fonts DIR")?.into(),
            "--cmd" => opts.cmd = Some(it.next().context("--cmd \"node build.mjs\"")?),
            "-h" | "--help" => {
                println!("usage: gymia-render studio <scene.json | scene.mjs | scene.ts | folder>... [--port N] [--no-open] [--fonts DIR] [--cmd \"node build.mjs\"]");
                println!("Every scene in the given folders (and next to the given scenes) is listed as a project.");
                std::process::exit(0);
            }
            s if !s.starts_with("--") => paths.push(PathBuf::from(s)),
            s => bail!("unknown studio arg {s}"),
        }
    }
    if paths.is_empty() {
        // No path: the projects in the current folder.
        paths.push(PathBuf::from("."));
    }
    let mut first = None;
    for p in paths {
        let p = strip_verbatim(std::fs::canonicalize(&p).with_context(|| format!("not found: {}", p.display()))?);
        let root = if p.is_dir() { p.clone() } else { p.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".")) };
        if p.is_file() && first.is_none() {
            first = Some(p);
        }
        if !opts.roots.contains(&root) {
            opts.roots.push(root);
        }
    }
    opts.scene = match first {
        Some(f) => f,
        None => match find_scenes(&opts.roots).into_iter().next() {
            Some(f) => f,
            None => {
                // An empty folder: start it with one project.
                let p = opts.roots[0].join("my-first-video.mjs");
                std::fs::write(&p, TEMPLATE.replace("__TITLE__", "My first video"))
                    .with_context(|| format!("no scenes in {}, and writing a starter failed", opts.roots[0].display()))?;
                eprintln!("gymia-render studio: no scenes in {}, wrote {}", opts.roots[0].display(), p.display());
                p
            }
        },
    };
    Ok(opts)
}

/// Whether `p` looks like a scene: a script that knows the studio's env var, or a spec JSON.
fn is_scene(p: &Path) -> bool {
    let name = p.file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let head = |n: usize| -> String {
        let mut buf = vec![0u8; n];
        let len = std::fs::File::open(p).and_then(|mut f| f.read(&mut buf)).unwrap_or(0);
        String::from_utf8_lossy(&buf[..len]).into_owned()
    };
    match ext.as_str() {
        "mjs" | "js" | "ts" | "mts" => std::fs::read_to_string(p).map(|s| s.contains("GYMIA_RENDER_STUDIO")).unwrap_or(false),
        "json" => {
            if NOT_SCENES.contains(&name.as_str()) || name.ends_with(".studio.json") {
                return false;
            }
            // A spec a script writes (`title-card.json` next to `title-card.mjs`) is not its own project.
            let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if ["mjs", "js", "ts", "mts"].iter().any(|e| p.with_file_name(format!("{stem}.{e}")).is_file()) {
                return false;
            }
            let h = head(64 * 1024);
            h.trim_start().starts_with('{') && h.contains("\"frames\"")
        }
        _ => false,
    }
}

/// Scenes under the roots, sorted by path.
fn find_scenes(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = vec![];
    for root in roots {
        let mut stack = vec![(root.clone(), 0usize)];
        while let Some((d, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                if p.is_dir() {
                    if depth < PROJECT_DEPTH && !SKIP_DIRS.contains(&name.as_str()) {
                        stack.push((p, depth + 1));
                    }
                } else if is_scene(&p) && !found.contains(&p) {
                    found.push(p);
                }
            }
        }
    }
    found.sort();
    found
}

/// The open scene.
struct Scene {
    path: PathBuf,
    dir: PathBuf,
    out_dir: PathBuf,
    stem: String,
    cmd: Option<String>,
}

impl Scene {
    fn new(path: PathBuf, cmd: Option<String>) -> Arc<Self> {
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "scene".into());
        Arc::new(Scene { out_dir: dir.join("out"), dir, stem, path, cmd })
    }

    fn is_script(&self) -> bool {
        self.cmd.is_some() || !self.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))
    }
}

/// The scene as last loaded without errors.
struct Loaded {
    spec: Arc<Spec>,
    raw: Arc<Vec<u8>>,
    assets: PathBuf,
    version: u64,
    load_ms: f64,
    /// Named layers: (name, first frame, last frame), in drawing order.
    layers: Vec<(String, usize, usize)>,
}

/// The layer a root node belongs to, if it is a named group.
fn layer_of(n: &Node) -> Option<&str> {
    match n {
        Node::Group(g) => g.layer.as_deref(),
        _ => None,
    }
}

/// Every named layer with the frames it appears in, ordered by where it is drawn.
fn find_layers(spec: &Spec) -> Vec<(String, usize, usize)> {
    let mut out: Vec<(String, usize, usize, usize)> = vec![]; // name, first, last, draw position
    for (f, nodes) in spec.frames.iter().enumerate() {
        for (i, n) in nodes.iter().enumerate() {
            let Some(name) = layer_of(n) else { continue };
            match out.iter_mut().find(|l| l.0 == name) {
                Some(l) => l.2 = f,
                None => out.push((name.to_string(), f, f, i)),
            }
        }
    }
    out.sort_by_key(|l| l.3);
    out.into_iter().map(|(n, a, b, _)| (n, a, b)).collect()
}

/// The root nodes of a frame with layers left out: `solo` keeps only that layer,
/// `hide` drops the named ones. Nodes outside any layer stay unless `solo` is set.
fn filter_layers(nodes: &[Node], solo: Option<&str>, hide: &[String]) -> Vec<Node> {
    nodes
        .iter()
        .filter(|n| matches!(n, Node::Camera(_)) || match (solo, layer_of(n)) {
            (Some(s), l) => l == Some(s),
            (None, Some(l)) => !hide.iter().any(|h| h == l),
            (None, None) => true,
        })
        .cloned()
        .collect()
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

/// One scene is open at a time: the renderer's asset folder and video caches are global.
struct Studio {
    opts: Opts,
    scene: RwLock<Arc<Scene>>,
    /// Serialises project switches with reloads.
    switching: Mutex<()>,
    /// A scene reload is running (the page shows "Updating preview").
    reloading: AtomicBool,
    current: RwLock<Option<Loaded>>,
    error: RwLock<Option<String>>,
    version: AtomicU64,
    job: Mutex<Job>,
    /// Held while building, so concurrent requests wait for one build.
    audio: Mutex<Option<PreviewAudio>>,
    settings: RwLock<settings::Settings>,
    /// Encoded preview frames of the current version, most recent last.
    frames: Mutex<FrameCache>,
    /// Serialises thumbnail builds so a grid of projects does not start them all at once.
    thumbs: Mutex<()>,
    #[cfg(feature = "ai")]
    ai: Arc<ai::Agent>,
}

#[cfg(feature = "ai")]
mod ai;
mod assets;
mod settings;
mod usage;

pub fn run(args: Vec<String>) -> Result<()> {
    let opts = parse_opts(args)?;
    crate::text::load(&opts.fonts)?;
    let scene = Scene::new(opts.scene.clone(), opts.cmd.clone());
    let studio = Arc::new(Studio {
        opts,
        scene: RwLock::new(scene),
        switching: Mutex::new(()),
        reloading: AtomicBool::new(false),
        current: RwLock::new(None),
        error: RwLock::new(None),
        version: AtomicU64::new(0),
        job: Mutex::new(Job::default()),
        audio: Mutex::new(None),
        settings: RwLock::new(settings::load()),
        frames: Mutex::new(FrameCache::default()),
        thumbs: Mutex::new(()),
        #[cfg(feature = "ai")]
        ai: Arc::new(ai::Agent::default()),
    });
    for r in studio.opts.roots.iter().chain([&studio.scene().dir]) {
        install_lib(r);
    }
    studio.reload();

    let (server, port) = bind(studio.opts.port)?;
    let url = format!("http://127.0.0.1:{port}");
    eprintln!("gymia-render studio: {} -> {url}  (Ctrl+C to stop)", studio.opts.scene.display());
    {
        use std::io::Write;
        let mut out = std::io::stdout();
        writeln!(out, "GYMIA_STUDIO_URL={url}").ok();
        out.flush().ok();
    }
    if studio.opts.open {
        open_browser(&url);
    }

    let watcher = studio.clone();
    std::thread::spawn(move || watcher.watch());

    let server = Arc::new(server);
    let workers: Vec<_> = (0..12)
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
    if port == 0 {
        // Any free port, chosen by the OS (the desktop app reads it from stdout).
        let s = Server::http(("127.0.0.1", 0)).map_err(|e| anyhow!("bind: {e}"))?;
        let p = s.server_addr().to_ip().map(|a| a.port()).context("no port")?;
        return Ok((s, p));
    }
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

fn query_str(q: &[(String, String)], key: &str) -> Option<String> {
    q.iter().find(|(k, _)| k == key).map(|(_, v)| percent_decode(v))
}

/// Decode `%XX` escapes and `+` in a query value.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(v) => {
                    out.push(v);
                    i += 3;
                    continue;
                }
                None => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(serde::Deserialize)]
struct NewProject {
    name: String,
}

const MAX_BODY: u64 = 1 << 20;
/// Bytes of encoded preview frames kept in memory.
const FRAME_CACHE_BYTES: usize = 192 << 20;

/// Preview JPEGs keyed by (spec version, frame, height); cleared when the version changes.
#[derive(Default)]
struct FrameCache {
    version: u64,
    map: std::collections::HashMap<(usize, u32), Arc<Vec<u8>>>,
    order: std::collections::VecDeque<(usize, u32)>,
    bytes: usize,
}

impl FrameCache {
    fn get(&mut self, version: u64, key: (usize, u32)) -> Option<Arc<Vec<u8>>> {
        if self.version != version {
            return None;
        }
        self.map.get(&key).cloned()
    }

    fn put(&mut self, version: u64, key: (usize, u32), data: Arc<Vec<u8>>) {
        if self.version != version {
            *self = FrameCache { version, ..Default::default() };
        }
        self.bytes += data.len();
        if let Some(old) = self.map.insert(key, data) {
            self.bytes -= old.len();
        } else {
            self.order.push_back(key);
        }
        while self.bytes > FRAME_CACHE_BYTES {
            let Some(k) = self.order.pop_front() else { break };
            if let Some(d) = self.map.remove(&k) {
                self.bytes -= d.len();
            }
        }
    }
}

/// Largest asset upload.
const MAX_UPLOAD: u64 = 1 << 30;

fn body_json<T: serde::de::DeserializeOwned>(req: &mut Request) -> Result<T> {
    let mut body = vec![];
    req.as_reader().take(MAX_BODY).read_to_end(&mut body).context("read the request body")?;
    serde_json::from_slice(&body).map_err(|e| anyhow!("invalid request JSON: {e}"))
}

impl Studio {
    fn scene(&self) -> Arc<Scene> {
        self.scene.read().unwrap().clone()
    }

    /// Spec JSON bytes: the file itself, or what the scene script prints.
    fn build(sc: &Scene) -> Result<Vec<u8>> {
        if !sc.is_script() {
            return std::fs::read(&sc.path).with_context(|| format!("read {}", sc.path.display()));
        }
        let mut cmd = match &sc.cmd {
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
                let ext = sc.path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                if ext == "ts" || ext == "mts" {
                    x.args(["--experimental-strip-types", "--no-warnings"]);
                }
                x.arg(&sc.path);
                x
            }
        };
        let out = cmd
            .current_dir(&sc.dir)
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
        let sibling = sc.dir.join(format!("{}.json", sc.stem));
        if sibling.is_file() {
            return std::fs::read(&sibling).with_context(|| format!("read {}", sibling.display()));
        }
        bail!("the scene script printed no spec. Print the spec JSON to stdout when GYMIA_RENDER_STUDIO=1 is set.")
    }

    fn reload(&self) {
        let _switch = self.switching.lock().unwrap();
        self.reloading.store(true, Ordering::SeqCst);
        struct Done<'a>(&'a AtomicBool);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _done = Done(&self.reloading);
        let sc = self.scene();
        let t = Instant::now();
        let loaded = (|| -> Result<(Spec, Vec<u8>)> {
            let raw = Self::build(&sc)?;
            let mut spec: Spec = serde_json::from_slice(&raw).map_err(|e| anyhow!("invalid spec JSON: {e}"))?;
            spec.fold_motion_blur();
            if spec.frames.is_empty() {
                bail!("the spec has no frames");
            }
            Ok((spec, raw))
        })();
        let (spec, raw) = match loaded {
            Ok(x) => x,
            Err(e) => return self.fail(e),
        };
        let assets = spec.assets_dir.as_ref().map(|a| sc.dir.join(a)).unwrap_or_else(|| sc.dir.clone());
        raster::set_assets_dir(assets.clone());
        raster::clear_caches();
        if let Err(e) = video::plan(&spec) {
            return self.fail(e);
        }
        let version = self.version.fetch_add(1, Ordering::SeqCst) + 1;
        let load_ms = t.elapsed().as_secs_f64() * 1000.0;
        eprintln!("loaded {} frames in {load_ms:.0} ms (v{version})", spec.frames.len());
        let layers = find_layers(&spec);
        *self.current.write().unwrap() = Some(Loaded { spec: Arc::new(spec), raw: Arc::new(raw), assets, version, load_ms, layers });
        *self.error.write().unwrap() = None;
    }

    fn fail(&self, e: anyhow::Error) {
        let msg = format!("{e:#}");
        eprintln!("scene error: {msg}");
        *self.error.write().unwrap() = Some(msg);
        // Bump the version so open pages notice the error.
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    /// Open another scene: drop the loaded one and load the new one.
    fn open(&self, path: PathBuf) -> Result<()> {
        if !self.projects().contains(&path) {
            bail!("not a project: {}", path.display());
        }
        {
            let _switch = self.switching.lock().unwrap();
            if self.scene().path == path {
                return Ok(());
            }
            let cmd = (path == self.opts.scene).then(|| self.opts.cmd.clone()).flatten();
            *self.scene.write().unwrap() = Scene::new(path, cmd);
            *self.current.write().unwrap() = None;
            *self.error.write().unwrap() = None;
            *self.audio.lock().unwrap() = None;
        }
        self.reload();
        Ok(())
    }

    /// Every scene the studio can open (the open one included).
    fn projects(&self) -> Vec<PathBuf> {
        let mut all = find_scenes(&self.opts.roots);
        let open = self.scene().path.clone();
        if !all.contains(&open) {
            all.insert(0, open);
        }
        all
    }

    /// Short id for URLs: the path below its root, with `/`.
    fn project_id(&self, p: &Path) -> String {
        let rel = self.opts.roots.iter().find_map(|r| p.strip_prefix(r).ok()).unwrap_or(p);
        let id = rel.to_string_lossy().replace('\\', "/");
        let multi = self.opts.roots.len() > 1;
        match self.opts.roots.iter().position(|r| p.starts_with(r)) {
            Some(i) if multi && i > 0 => format!("{i}:{id}"),
            _ => id,
        }
    }

    fn project_by_id(&self, id: &str) -> Option<PathBuf> {
        self.projects().into_iter().find(|p| self.project_id(p) == id)
    }

    fn projects_json(&self) -> serde_json::Value {
        let open = self.scene().path.clone();
        let list: Vec<serde_json::Value> = self
            .projects()
            .iter()
            .map(|p| {
                let rel = self.project_id(p);
                let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let modified = std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
                serde_json::json!({ "id": rel, "name": name, "open": *p == open, "modified": modified })
            })
            .collect();
        serde_json::json!({ "projects": list })
    }

    /// Create `<name>.mjs` from the starter template in the first root and open it.
    fn new_project(&self, name: &str) -> Result<String> {
        let slug: String = name
            .trim()
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        if slug.is_empty() {
            bail!("give the project a name");
        }
        let path = self.opts.roots[0].join(format!("{slug}.mjs"));
        if path.exists() {
            bail!("a project called {slug} already exists");
        }
        install_lib(&self.opts.roots[0]);
        std::fs::write(&path, TEMPLATE.replace("__TITLE__", name.trim())).with_context(|| format!("write {}", path.display()))?;
        self.open(path.clone())?;
        Ok(self.project_id(&path))
    }

    /// Delete a project: its scene file moves to `.trash/` next to it. The project's assets
    /// stay, since projects in one folder share them. Deleting the open project opens another.
    fn delete_project(&self, id: &str) -> Result<()> {
        let path = self.project_by_id(id).with_context(|| format!("no project {id}"))?;
        let others: Vec<PathBuf> = self.projects().into_iter().filter(|p| p != &path).collect();
        let is_open = self.scene().path == path;
        if is_open && others.is_empty() {
            bail!("this is the only project; create another one first");
        }
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        assets::to_trash(&path, &dir.join(".trash"))?;
        if is_open {
            self.open(others[0].clone())?;
        }
        Ok(())
    }

    /// Paths whose changes trigger a reload.
    fn watched(sc: &Scene) -> Vec<PathBuf> {
        if !sc.is_script() {
            return vec![sc.path.clone()];
        }
        let mut files = vec![];
        let mut stack = vec![(sc.dir.clone(), 0usize)];
        while let Some((d, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                if p.is_dir() {
                    if depth < WATCH_DEPTH && !SKIP_DIRS.contains(&name.as_str()) && p != sc.out_dir {
                        stack.push((p, depth + 1));
                    }
                } else {
                    files.push(p);
                }
            }
        }
        files
    }

    fn fingerprint(sc: &Scene) -> u64 {
        let mut h = DefaultHasher::new();
        sc.path.hash(&mut h);
        for p in Self::watched(sc) {
            if let Ok(m) = std::fs::metadata(&p) {
                p.hash(&mut h);
                m.len().hash(&mut h);
                m.modified().ok().hash(&mut h);
            }
        }
        h.finish()
    }

    fn watch(&self) {
        let mut path = self.scene().path.clone();
        let mut last = Self::fingerprint(&self.scene());
        loop {
            std::thread::sleep(WATCH_INTERVAL);
            let sc = self.scene();
            let fp = Self::fingerprint(&sc);
            if sc.path != path {
                // Switching projects loads the new scene itself.
                path = sc.path.clone();
                last = fp;
            } else if fp != last {
                // Let editors finish writing before reading.
                std::thread::sleep(Duration::from_millis(80));
                last = Self::fingerprint(&sc);
                self.reload();
            }
        }
    }

    fn handle(self: &Arc<Self>, mut req: Request) {
        let url = req.url().to_string();
        let path = url.split('?').next().unwrap_or("/").to_string();
        let q = query(&url);
        let result = match (req.method(), path.as_str()) {
            (Method::Get, p) if p == "/" || p.starts_with("/p/") => {
                Ok(Response::from_string(INDEX_HTML).with_header(header("Content-Type", "text/html; charset=utf-8")))
            }
            (Method::Get, "/api/settings") => Ok(json(self.settings.read().unwrap().public())),
            (Method::Post, "/api/settings") => body_json::<settings::Update>(&mut req).and_then(|u| {
                let mut st = self.settings.write().unwrap();
                st.apply(u)?;
                settings::save(&st)?;
                Ok(json(st.public()))
            }),
            (Method::Get, "/api/thumb") => {
                let id = query_str(&q, "p").unwrap_or_default();
                self.project_by_id(&id).with_context(|| format!("no project {id}")).and_then(|p| self.thumb_response(p))
            }
            (Method::Get, "/api/assets") => Ok(json(self.assets_json())),
            (Method::Get, "/api/asset") => {
                let path = query_str(&q, "path").and_then(|r| assets::resolve(&self.asset_root(), &r).ok()).filter(|p| p.is_file());
                let ct = path.as_deref().map(assets::content_type).unwrap_or("application/octet-stream");
                return serve_file(req, path, ct);
            }
            (Method::Get, "/api/asset/view") => {
                let rel = query_str(&q, "path").unwrap_or_default();
                let yaw: f32 = query_num(&q, "yaw").unwrap_or(-30.0);
                let pitch: f32 = query_num(&q, "pitch").unwrap_or(12.0);
                let size: u32 = query_num(&q, "s").unwrap_or(512);
                assets::resolve(&self.asset_root(), &rel)
                    .and_then(|_| {
                        let _switch = self.switching.lock().unwrap();
                        assets::view_model(&rel, yaw, pitch, size)
                    })
                    .and_then(|pm| jpeg(pm, None))
                    .map(|j| Response::from_data(j).with_header(header("Content-Type", "image/jpeg")).with_header(header("Cache-Control", "no-store")))
            }
            (Method::Post, "/api/asset") => {
                let rel = query_str(&q, "path").unwrap_or_default();
                let mut body = vec![];
                req.as_reader().take(MAX_UPLOAD).read_to_end(&mut body).context("read the upload").and_then(|_| {
                    let path = assets::write(&self.asset_root(), &self.scene().out_dir, &rel, &body)?;
                    // Show the new file: reload bumps the version, which drops cached frames.
                    self.reload();
                    Ok(json(serde_json::json!({ "path": path })))
                })
            }
            (Method::Delete, "/api/asset") => {
                let rel = query_str(&q, "path").unwrap_or_default();
                assets::delete(&self.asset_root(), &self.scene().out_dir, &rel).map(|_| {
                    self.reload();
                    json(self.assets_json())
                })
            }
            (Method::Delete, "/api/projects") => {
                let id = query_str(&q, "p").unwrap_or_default();
                self.delete_project(&id).map(|_| json(self.projects_json()))
            }
            (Method::Get, "/api/meta") => Ok(json(self.meta())),
            (Method::Get, "/api/frame") => self.frame(&q),
            (Method::Get, "/api/still") => self.still(&q),
            (Method::Get, "/api/render") => Ok(json(self.job_status())),
            (Method::Post, "/api/render") => self.start_render().map(|_| json(self.job_status())),
            (Method::Post, "/api/reload") => {
                self.reload();
                Ok(json(self.meta()))
            }
            (Method::Get, "/api/projects") => Ok(json(self.projects_json())),
            (Method::Post, "/api/projects") => body_json::<NewProject>(&mut req)
                .and_then(|b| self.new_project(&b.name))
                .map(|id| json(serde_json::json!({ "id": id }))),
            (Method::Post, "/api/open") => {
                let id = query_str(&q, "p").unwrap_or_default();
                self.project_by_id(&id)
                    .with_context(|| format!("no project {id}"))
                    .and_then(|p| self.open(p))
                    .map(|_| json(self.meta()))
            }
            #[cfg(feature = "ai")]
            (Method::Get, "/api/ai") => Ok(json(self.ai.status(query_num(&q, "since").unwrap_or(0)))),
            #[cfg(feature = "ai")]
            (Method::Post, "/api/ai") => body_json::<ai::PromptRequest>(&mut req).and_then(|b| {
                let host: Arc<dyn ai::Host> = self.clone();
                self.ai.start(host, b).map(|_| json(self.ai.status(0)))
            }),
            #[cfg(feature = "ai")]
            (Method::Post, "/api/ai/stop") => {
                self.ai.stop();
                Ok(json(self.ai.status(0)))
            }
            #[cfg(feature = "ai")]
            (Method::Post, "/api/ai/reset") => self.ai.reset().map(|_| json(self.ai.status(0))),
            (Method::Get, "/api/ai/usage") => Ok(json(serde_json::json!({ "records": usage::load() }))),
            (Method::Post, "/api/ai/usage/clear") => usage::clear().map(|_| json(serde_json::json!({ "records": [] }))),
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

    /// The folder asset paths in the spec are relative to.
    fn asset_root(&self) -> PathBuf {
        self.current.read().unwrap().as_ref().map(|l| l.assets.clone()).unwrap_or_else(|| self.scene().dir.clone())
    }

    fn assets_json(&self) -> serde_json::Value {
        let raw = self.current.read().unwrap().as_ref().map(|l| l.raw.clone()).unwrap_or_default();
        let list = assets::list(&self.asset_root(), &self.scene().out_dir, &raw);
        serde_json::json!({ "assets": list })
    }

    /// A project's thumbnail, rendered in a child process (the renderer's caches are global)
    /// and cached in `out/.thumbs/` until a file in its folder changes.
    fn thumb_response(&self, path: PathBuf) -> Result<Response<std::io::Cursor<Vec<u8>>>> {
        let cmd = (path == self.opts.scene).then(|| self.opts.cmd.clone()).flatten();
        let sc = Scene::new(path, cmd);
        let dir = sc.out_dir.join(".thumbs");
        let key = format!("{}-{:016x}", sc.stem, Self::fingerprint(&sc));
        let (img, info) = (dir.join(format!("{key}.jpg")), dir.join(format!("{key}.json")));
        if !img.is_file() {
            let _one = self.thumbs.lock().unwrap();
            if !img.is_file() {
                std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
                // Drop older thumbnails of this scene.
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    for e in rd.flatten() {
                        let n = e.file_name().to_string_lossy().into_owned();
                        if n.starts_with(&format!("{}-", sc.stem)) {
                            std::fs::remove_file(e.path()).ok();
                        }
                    }
                }
                let exe = std::env::current_exe().context("locate gymia-render executable")?;
                let mut c = Command::new(exe);
                c.arg("studio-thumb").arg(&sc.path).arg(&img).arg("--fonts").arg(&self.opts.fonts);
                if let Some(cmd) = &sc.cmd {
                    c.arg("--cmd").arg(cmd);
                }
                let out = c.stdin(Stdio::null()).output().context("render the thumbnail")?;
                if !out.status.success() {
                    bail!("thumbnail failed: {}", tail(&out.stderr, 6));
                }
                std::fs::write(&info, &out.stdout).ok();
            }
        }
        let data = std::fs::read(&img).with_context(|| format!("read {}", img.display()))?;
        let meta = std::fs::read_to_string(&info).unwrap_or_else(|_| "{}".into());
        Ok(Response::from_data(data)
            .with_header(header("Content-Type", "image/jpeg"))
            .with_header(header("Cache-Control", "no-store"))
            .with_header(header("X-Meta", meta.trim())))
    }

    fn meta(&self) -> serde_json::Value {
        let sc = self.scene();
        let cur = self.current.read().unwrap();
        let error = self.error.read().unwrap().clone();
        let scene = sc.path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let project = self.project_id(&sc.path);
        let ai = cfg!(feature = "ai");
        match cur.as_ref() {
            Some(l) => serde_json::json!({
                "version": self.version.load(Ordering::SeqCst).max(l.version),
                "project": project,
                "ai": ai,
                "scene": scene,
                "path": sc.path.display().to_string(),
                "kind": if sc.is_script() { "script" } else { "json" },
                "width": l.spec.width,
                "height": l.spec.height,
                "fps": l.spec.fps,
                "frames": l.spec.frames.len(),
                "background": l.spec.background,
                "audioTracks": l.spec.audio.len(),
                "loadMs": l.load_ms,
                "layers": l.layers.iter().map(|(n, a, b)| serde_json::json!({ "name": n, "from": a, "to": b })).collect::<Vec<_>>(),
                "reloading": self.reloading.load(Ordering::SeqCst),
                "error": error,
            }),
            None => serde_json::json!({ "version": self.version.load(Ordering::SeqCst), "project": project, "ai": ai, "scene": scene, "path": sc.path.display().to_string(), "error": error, "reloading": self.reloading.load(Ordering::SeqCst) }),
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
        let want: Option<u32> = query_num(q, "h");
        // One layer alone, or some hidden: drawn fresh, not cached.
        let solo = query_str(q, "solo").filter(|s| !s.is_empty());
        let hide: Vec<String> = query_str(q, "hide").map(|h| h.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect()).unwrap_or_default();
        if solo.is_some() || !hide.is_empty() {
            let f = f.min(spec.frames.len() - 1);
            video::prepare(f, f + 1)?;
            let nodes = filter_layers(&spec.frames[f], solo.as_deref(), &hide);
            let scene = render::Scene { defs: &spec.defs, w: spec.width, h: spec.height, prefix: None };
            let scale = want.filter(|&h| h > 0 && h < spec.height).map(|h| h as f32 / spec.height as f32).unwrap_or(1.0);
            let jpeg = jpeg(render::render_nodes_scaled(&spec, &scene, &nodes, scale), None)?;
            return Ok(Response::from_data(jpeg)
                .with_header(header("Content-Type", "image/jpeg"))
                .with_header(header("Cache-Control", "no-store"))
                .with_header(header("X-Spec-Version", &version.to_string())));
        }
        let key = (f.min(spec.frames.len() - 1), want.unwrap_or(0));
        if let Some(hit) = self.frames.lock().unwrap().get(version, key) {
            return Ok(Response::from_data(hit.as_slice().to_vec())
                .with_header(header("Content-Type", "image/jpeg"))
                .with_header(header("Cache-Control", "no-store"))
                .with_header(header("X-Render-Ms", "0"))
                .with_header(header("X-Spec-Version", &version.to_string())));
        }
        let jpeg = match want.filter(|&h| h > 0 && h < spec.height && std::env::var_os("GR_PREVIEW_DOWNSCALE").is_none()) {
            // Draw straight at the preview size: far fewer pixels than rendering full size and shrinking.
            Some(h) => {
                let f = f.min(spec.frames.len() - 1);
                video::prepare(f, f + 1)?;
                let scene = render::Scene { defs: &spec.defs, w: spec.width, h: spec.height, prefix: None };
                jpeg(render::render_frame_scaled(&spec, &scene, f, h as f32 / spec.height as f32), None)?
            }
            None => jpeg(self.render_pixmap(&spec, f)?, want)?,
        };
        self.frames.lock().unwrap().put(version, key, Arc::new(jpeg.clone()));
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
        let name = format!("{}-f{f:05}.png", self.scene().stem);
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
        let sc = self.scene();
        std::fs::create_dir_all(&sc.out_dir).with_context(|| format!("create {}", sc.out_dir.display()))?;
        let spec_path = sc.out_dir.join(format!("{}.studio.json", sc.stem));
        std::fs::write(&spec_path, raw.as_slice()).with_context(|| format!("write {}", spec_path.display()))?;
        let out = sc.out_dir.join(format!("{}.mp4", sc.stem));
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
            .current_dir(&sc.dir)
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
        let sc = self.scene();
        std::fs::create_dir_all(&sc.out_dir).with_context(|| format!("create {}", sc.out_dir.display()))?;
        let path = sc.out_dir.join(format!("{}.preview.m4a", sc.stem));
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

#[cfg(feature = "ai")]
impl ai::Host for Studio {
    fn scene_path(&self) -> PathBuf {
        self.scene().path.clone()
    }

    fn roots(&self) -> Vec<PathBuf> {
        let mut r = self.opts.roots.clone();
        let dir = self.scene().dir.clone();
        if !r.iter().any(|x| dir.starts_with(x)) {
            r.push(dir);
        }
        r
    }

    fn check(&self) -> Result<String> {
        self.reload();
        if let Some(e) = self.error.read().unwrap().clone() {
            bail!("the scene does not load:\n{e}");
        }
        let m = self.meta();
        Ok(format!("loaded: {}x{}, {} fps, {} frames ({:.2} s), {} audio tracks", m["width"], m["height"], m["fps"], m["frames"],
            m["frames"].as_f64().unwrap_or(0.0) / m["fps"].as_f64().unwrap_or(30.0), m["audioTracks"]))
    }

    fn frame_jpeg(&self, frame: usize, h: u32) -> Result<Vec<u8>> {
        let (spec, _) = self.snapshot()?;
        let pm = self.render_pixmap(&spec, frame)?;
        jpeg(pm, Some(h))
    }

    fn contact_sheet(&self, frames: &[usize], h: u32) -> Result<Vec<u8>> {
        use resvg::tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
        let (spec, _) = self.snapshot()?;
        let scale = h as f32 / spec.height as f32;
        let tw = ((spec.width as f32 * scale).round() as u32).max(1);
        let gap = 6;
        let n = frames.len().max(1) as u32;
        let mut sheet = Pixmap::new(tw * n + gap * (n - 1), h).context("sheet")?;
        sheet.fill(resvg::tiny_skia::Color::from_rgba8(40, 40, 46, 255));
        for (i, &f) in frames.iter().enumerate() {
            let pm = self.render_pixmap(&spec, f)?;
            let pp = PixmapPaint { quality: FilterQuality::Bilinear, ..PixmapPaint::default() };
            let x = i as u32 * (tw + gap);
            sheet.draw_pixmap(0, 0, pm.as_ref(), &pp, Transform::from_translate(x as f32, 0.0).pre_scale(tw as f32 / pm.width() as f32, h as f32 / pm.height() as f32), None);
        }
        jpeg(sheet, None)
    }

    fn lint(&self, frames: &[usize]) -> Result<Vec<String>> {
        let (spec, _) = self.snapshot()?;
        let scene = render::Scene { defs: &spec.defs, w: spec.width, h: spec.height, prefix: None };
        let fps = spec.fps.max(1.0);
        // Report each problem once, at the first time it shows.
        let mut seen = std::collections::HashSet::new();
        let mut out = vec![];
        for &f in frames {
            for p in render::lint(&spec, &scene, f.min(spec.frames.len().saturating_sub(1))) {
                if seen.insert(p.clone()) {
                    out.push(format!("{:.1} s: {p}", f as f64 / fps));
                }
            }
            if out.len() >= 30 {
                out.push("(more not shown)".into());
                break;
            }
        }
        Ok(out)
    }

    fn meta(&self) -> serde_json::Value {
        Studio::meta(self)
    }

    fn api_key(&self) -> Option<String> {
        self.settings.read().unwrap().anthropic_api_key.clone()
    }

    fn reference_jpeg(&self, rel: &str) -> Result<Vec<u8>> {
        let p = assets::resolve(&self.asset_root(), rel)?;
        if assets::kind(&p) != Some("image") {
            bail!("{rel} is not an image");
        }
        assets::reference_jpeg(&p)
    }

    fn assets(&self) -> Vec<(String, String, bool)> {
        self.assets_json()["assets"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|v| (v["kind"].as_str().unwrap_or("").to_string(), v["path"].as_str().unwrap_or("").to_string(), v["used"].as_bool().unwrap_or(false)))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// `gymia-render studio-thumb <scene> <out.jpg> [--fonts DIR] [--cmd CMD]`: render one
/// frame of a scene as a small JPEG and print its size, fps and frame count as JSON.
pub fn thumb(args: Vec<String>) -> Result<()> {
    let mut it = args.into_iter();
    let scene = PathBuf::from(it.next().context("scene path")?);
    let out = PathBuf::from(it.next().context("output path")?);
    let (mut fonts, mut cmd) = (crate::default_fonts_dir(), None);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--fonts" => fonts = it.next().context("--fonts DIR")?.into(),
            "--cmd" => cmd = Some(it.next().context("--cmd CMD")?),
            s => bail!("unknown arg {s}"),
        }
    }
    crate::text::load(&fonts)?;
    let sc = Scene::new(scene, cmd);
    let raw = Studio::build(&sc)?;
    let mut spec: Spec = serde_json::from_slice(&raw).map_err(|e| anyhow!("invalid spec JSON: {e}"))?;
            spec.fold_motion_blur();
    if spec.frames.is_empty() {
        bail!("the spec has no frames");
    }
    let assets = spec.assets_dir.as_ref().map(|a| sc.dir.join(a)).unwrap_or_else(|| sc.dir.clone());
    raster::set_assets_dir(assets);
    video::plan(&spec)?;
    // A frame a little past the start, when titles have usually landed.
    let f = ((spec.frames.len() as f64) * 0.4) as usize;
    video::prepare(f, f + 1)?;
    let rs = render::Scene { defs: &spec.defs, w: spec.width, h: spec.height, prefix: None };
    let pm = render::render_frame(&spec, &rs, f);
    std::fs::write(&out, jpeg(pm, Some(480))?).with_context(|| format!("write {}", out.display()))?;
    print!("{}", serde_json::json!({ "width": spec.width, "height": spec.height, "fps": spec.fps, "frames": spec.frames.len() }));
    Ok(())
}

/// Encode a frame as JPEG, downscaled to height `h` when given and smaller.
fn jpeg(pm: resvg::tiny_skia::Pixmap, h: Option<u32>) -> Result<Vec<u8>> {
    let (w, ph) = (pm.width(), pm.height());
    let target_h = h.unwrap_or(ph).clamp(16, ph);
    let (tw, th, rgba) = if target_h < ph {
        let tw = ((w as u64 * target_h as u64) / ph as u64).max(1) as u32;
        (tw, target_h, downscale(pm.data(), w, ph, tw, target_h)?)
    } else {
        (w, ph, pm.take())
    };
    // Pixels are premultiplied, so dropping alpha composites over black.
    let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut out = Vec::with_capacity(rgb.len() / 8);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 86).encode(&rgb, tw, th, image::ExtendedColorType::Rgb8)?;
    Ok(out)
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
    fn frame_cache_evicts_oldest_and_resets_on_new_version() {
        let mut c = FrameCache::default();
        let big = Arc::new(vec![0u8; FRAME_CACHE_BYTES / 2 + 1]);
        c.put(1, (0, 960), big.clone());
        c.put(1, (1, 960), big.clone());
        assert!(c.get(1, (0, 960)).is_none());
        assert!(c.get(1, (1, 960)).is_some());
        assert!(c.get(2, (1, 960)).is_none());
        c.put(2, (5, 960), Arc::new(vec![1]));
        assert_eq!(c.map.len(), 1);
        assert_eq!(c.bytes, 1);
    }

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

#[cfg(test)]
mod layer_tests {
    use super::*;

    #[test]
    fn layers_are_found_and_filtered() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "width": 10, "height": 10, "fps": 30,
            "frames": [
                [{ "t": "group", "layer": "Sky", "children": [] }, { "t": "rect", "x": 0, "y": 0, "w": 1, "h": 1, "fill": "#fff" }],
                [{ "t": "group", "layer": "Sky", "children": [] }, { "t": "group", "layer": "Title", "children": [] }]
            ]
        }))
        .unwrap();
        assert_eq!(find_layers(&spec), vec![("Sky".to_string(), 0, 1), ("Title".to_string(), 1, 1)]);
        assert_eq!(filter_layers(&spec.frames[1], Some("Title"), &[]).len(), 1);
        assert_eq!(filter_layers(&spec.frames[0], None, &["Sky".to_string()]).len(), 1);
        assert_eq!(filter_layers(&spec.frames[0], Some("Sky"), &[]).len(), 1);
    }
}
