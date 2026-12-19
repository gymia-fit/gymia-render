//! Gymia Render Studio for the desktop: runs the bundled `gymia-render studio`
//! on a free local port and shows it in a native window.
//!
//! Projects live in `Documents/Gymia Render` (created on first run, with a
//! starter project). Links to other sites open in the default browser.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use tauri::{Manager, RunEvent, Url, WebviewUrl, WebviewWindowBuilder};

const URL_PREFIX: &str = "GYMIA_STUDIO_URL=";

/// Clicks on `target="_blank"` links become plain navigations, which
/// `on_navigation` sends to the default browser.
const INIT_SCRIPT: &str = r#"
document.addEventListener("click", (e) => {
  const a = e.target.closest && e.target.closest('a[target="_blank"]');
  if (!a || !/^https?:/.test(a.href) || a.origin === location.origin) return;
  e.preventDefault();
  location.href = a.href;
}, true);
"#;

struct Studio(Mutex<Option<Child>>);

fn studio_exe() -> PathBuf {
    let name = if cfg!(windows) { "gymia-render.exe" } else { "gymia-render" };
    std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(name))).unwrap_or_else(|| name.into())
}

fn open_in_browser(url: &str) {
    #[cfg(windows)]
    let r = {
        use std::os::windows::process::CommandExt;
        Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).creation_flags(0x0800_0000).spawn()
    };
    #[cfg(target_os = "macos")]
    let r = Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = Command::new("xdg-open").arg(url).spawn();
    let _ = r;
}

fn is_local(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1") | Some("localhost") | Some("tauri.localhost")) || url.scheme() == "tauri"
}

fn start_studio(app: &tauri::AppHandle) -> Result<(Child, String), String> {
    let docs = app.path().document_dir().map_err(|e| format!("no Documents folder: {e}"))?;
    let projects = docs.join("Gymia Render");
    std::fs::create_dir_all(&projects).map_err(|e| format!("create {}: {e}", projects.display()))?;
    let fonts = app.path().resource_dir().map(|d| d.join("fonts")).ok().filter(|d| d.is_dir());

    let mut cmd = Command::new(studio_exe());
    cmd.arg("studio").arg(&projects).args(["--no-open", "--port", "0"]);
    if let Some(f) = &fonts {
        cmd.arg("--fonts").arg(f);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|e| format!("start {}: {e}", studio_exe().display()))?;

    let stdout = child.stdout.take().ok_or("no stdout")?;
    let mut stderr = child.stderr.take().ok_or("no stderr")?;
    let mut lines = BufReader::new(stdout).lines();
    let url = loop {
        match lines.next() {
            Some(Ok(l)) => {
                if let Some(u) = l.strip_prefix(URL_PREFIX) {
                    break u.trim().to_string();
                }
            }
            _ => {
                let mut err = String::new();
                stderr.read_to_string(&mut err).ok();
                let _ = child.wait();
                return Err(format!("The studio stopped while starting.\n\n{}", err.trim()));
            }
        }
    };
    // Keep draining both pipes so the studio never blocks on a full pipe.
    std::thread::spawn(move || for _ in lines {});
    std::thread::spawn(move || {
        let mut sink = [0u8; 4096];
        while matches!(stderr.read(&mut sink), Ok(n) if n > 0) {}
    });
    Ok((child, url))
}

fn main() {
    let app = tauri::Builder::default()
        .manage(Studio(Mutex::new(None)))
        .setup(|app| {
            // 1440x900, shrunk to fit the screen (minus room for the taskbar and title bar):
            // on a 1536x864 laptop screen the full size hid the timeline below the screen edge.
            let (w, h) = app
                .primary_monitor()
                .ok()
                .flatten()
                .map(|m| {
                    let s = m.size().to_logical::<f64>(m.scale_factor());
                    ((s.width * 0.94).min(1440.0), ((s.height - 90.0) * 0.96).min(900.0))
                })
                .unwrap_or((1280.0, 760.0));
            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Gymia Render Studio")
                .inner_size(w.max(900.0), h.max(600.0))
                .center()
                .min_inner_size(900.0, 600.0)
                .initialization_script(INIT_SCRIPT)
                .on_navigation(|url| {
                    if is_local(url) {
                        return true;
                    }
                    if matches!(url.scheme(), "http" | "https" | "mailto") {
                        open_in_browser(url.as_str());
                    }
                    false
                })
                .build()?;
            let handle = app.handle().clone();
            std::thread::spawn(move || match start_studio(&handle) {
                Ok((child, url)) => {
                    *handle.state::<Studio>().0.lock().unwrap() = Some(child);
                    if let Ok(u) = Url::parse(&url) {
                        let _ = window.navigate(u);
                    }
                }
                Err(e) => {
                    let msg = serde_json_escape(&e);
                    let _ = window.eval(&format!("window.showError({msg})"));
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("build the app");

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            if let Some(mut c) = handle.state::<Studio>().0.lock().unwrap().take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    });
}

/// A JS string literal for `s`.
fn serde_json_escape(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
