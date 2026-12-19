//! gymia-render: JSON scene spec -> MP4 (or PNG stills).
//!
//!   gymia-render <spec.json> -o out.mp4 [--fonts DIR] [--threads N] [--no-audio]
//!   gymia-render <spec.json> --still 120 -o frame.png
//!   gymia-render <spec.json> --stills 0,30,60 -o dir/   (writes dir/f000030.png ...)
//!   gymia-render studio <scene.json | scene.mjs> [--port N] [--no-open]
//!
//! Frames are rendered in parallel (rayon) in ordered chunks and piped as raw
//! I420 (converted in the workers) into ffmpeg, which also mixes every audio track (offset, gain, envelope).

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod audio;
mod encoder;
mod fx;
mod gpu;
mod ibl;
mod material;
mod model;
mod particles;
mod prefix;
mod raster;
mod shapes;
mod render;
mod spec;
mod studio;
mod text;
mod video;
mod yuv;

use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Instant;

struct Args {
    spec: PathBuf,
    out: PathBuf,
    fonts: Option<PathBuf>,
    threads: Option<usize>,
    stills: Option<Vec<usize>>,
    audio: bool,
    bench: bool,
    raw: bool,
    raw_yuv: bool,
    ffmpeg: String,
    /// Print `progress <done> <total>` lines to stderr while encoding (used by the studio).
    progress: bool,
    assets_dir: Option<PathBuf>,
    /// Overrides the spec's `encode.encoder`.
    encoder: Option<String>,
}

fn parse_args() -> Result<Args> {
    let mut it = std::env::args().skip(1);
    let mut a = Args { spec: PathBuf::new(), out: PathBuf::from("out.mp4"), fonts: None, threads: None, stills: None, audio: true, bench: false, raw: false, raw_yuv: false, ffmpeg: std::env::var("FFMPEG").unwrap_or_else(|_| "ffmpeg".into()), progress: false, assets_dir: None, encoder: std::env::var("GYMIA_RENDER_ENCODER").ok() };
    let mut have_spec = false;
    while let Some(x) = it.next() {
        match x.as_str() {
            "-o" | "--out" => a.out = it.next().context("-o needs a path")?.into(),
            "--fonts" => a.fonts = Some(it.next().context("--fonts needs a dir")?.into()),
            "--threads" => a.threads = Some(it.next().context("--threads N")?.parse()?),
            "--still" => a.stills = Some(vec![it.next().context("--still N")?.parse()?]),
            "--stills" => a.stills = Some(it.next().context("--stills a,b,c")?.split(',').map(|s| s.trim().parse()).collect::<Result<_, _>>()?),
            "--no-audio" => a.audio = false,
            "--bench" => a.bench = true,
            "--raw" => a.raw = true,
            // I420 in the spec's encode matrix/range (pixFmt): 1.5 B/px instead of 4.
            "--raw-yuv" => {
                a.raw = true;
                a.raw_yuv = true;
            }
            "--ffmpeg" => a.ffmpeg = it.next().context("--ffmpeg PATH")?,
            "--progress" => a.progress = true,
            // GPU for 3D models: auto (default), on, off. Read by crate::gpu via the env.
            "--gpu" => std::env::set_var("GYMIA_RENDER_GPU", it.next().context("--gpu auto|on|off")?),
            "--encoder" => a.encoder = Some(it.next().context("--encoder x264|auto|nvenc|amf|qsv|mf")?),
            "--assets-dir" => a.assets_dir = Some(it.next().context("--assets-dir needs a dir")?.into()),
            "-h" | "--help" => {
                println!("usage: gymia-render <spec.json> -o out.mp4 [--fonts DIR] [--assets-dir DIR] [--threads N] [--still N | --stills a,b] [--no-audio] [--encoder x264|auto|nvenc|amf|qsv|mf] [--gpu auto|on|off] [--raw | --raw-yuv]");
                println!("       gymia-render studio <scene.json | scene.mjs> [--port N] [--no-open] [--fonts DIR] [--cmd \"node build.mjs\"]");
                println!("       gymia-render analyze <audio> [--fps 30] [-o analysis.json]   loudness, 8 bands, beats, bpm per frame");
                println!("       gymia-render spec [--full | --presets]   compact reference for agents (full typed spec, preset values)");
                std::process::exit(0);
            }
            s if !have_spec => {
                a.spec = s.into();
                have_spec = true;
            }
            s => bail!("unknown arg {s}"),
        }
    }
    if !have_spec {
        bail!("missing spec path (see --help)");
    }
    Ok(a)
}

pub(crate) fn default_fonts_dir() -> PathBuf {
    if let Ok(p) = std::env::var("GYMIA_RENDER_FONTS") {
        return p.into();
    }
    let exe = std::env::current_exe().ok();
    let candidates = [
        exe.as_ref().and_then(|e| e.parent().map(|p| p.join("fonts"))),
        exe.as_ref().and_then(|e| e.parent().and_then(|p| p.parent()).and_then(|p| p.parent()).map(|p| p.join("fonts"))),
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fonts")),
    ];
    candidates.into_iter().flatten().find(|p| p.is_dir()).unwrap_or_else(|| "fonts".into())
}

/// ffmpeg `-filter_complex` that mixes `tracks` (ffmpeg inputs `first_input..`) into `[aout]`:
/// each trimmed, resampled to 48 kHz stereo, delayed sample-exactly, gain/envelope applied,
/// then summed and padded/cut to exactly `dur` seconds.
pub(crate) fn audio_mix_filter(tracks: &[&spec::AudioTrack], first_input: usize, dur: f64) -> String {
    let mut fg = String::new();
    for (i, t) in tracks.iter().enumerate() {
        let delay = (t.at_ms.max(0.0) * 48.0).round() as i64; // samples @48k, sample-exact
        let vol = if t.envelope.len() >= 2 { format!("volume='{}':eval=frame", envelope_expr(&t.envelope)) } else { format!("volume={:.4}", t.volume) };
        fg.push_str(&format!(
            "[{}:a]atrim=start={:.4},asetpts=PTS-STARTPTS,aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo,adelay=delays={delay}S:all=1,{vol}[a{i}];",
            i + first_input,
            t.trim_ms / 1000.0
        ));
    }
    for i in 0..tracks.len() {
        fg.push_str(&format!("[a{i}]"));
    }
    fg.push_str(&format!("amix=inputs={}:normalize=0:duration=longest:dropout_transition=0,apad,atrim=end={dur:.4}[aout]", tracks.len()));
    fg
}

fn envelope_expr(env: &[[f64; 2]]) -> String {
    let pts: Vec<(f64, f64)> = env.iter().map(|p| (p[0] / 1000.0, p[1])).collect();
    let mut expr = format!("{:.5}", pts.last().unwrap().1);
    for k in (0..pts.len().saturating_sub(1)).rev() {
        let (t0, g0) = pts[k];
        let (t1, g1) = pts[k + 1];
        let seg = if (t1 - t0).abs() < 1e-9 { format!("{g1:.5}") } else { format!("{g0:.5}+({:.5})*(t-{t0:.5})/{:.5}", g1 - g0, t1 - t0) };
        expr = format!("if(lt(t,{t1:.5}),{seg},{expr})");
    }
    format!("if(lt(t,{:.5}),{:.5},{expr})", pts[0].0, pts[0].1)
}

fn main() -> Result<()> {
    if std::env::args().nth(1).as_deref() == Some("studio") {
        return studio::run(std::env::args().skip(2).collect());
    }
    if std::env::args().nth(1).as_deref() == Some("spec") {
        // Reference for agents: compact by default, the full typed spec or the presets on request.
        match std::env::args().nth(2).as_deref() {
            Some("--full") => print!("{}", include_str!("../ts/spec.ts")),
            Some("--presets") => println!("{}", serde_json::to_string_pretty(spec::presets())?),
            _ => print!("{}", include_str!("../docs/llms.txt")),
        }
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("analyze") {
        return audio::run(std::env::args().skip(2).collect());
    }
    if std::env::args().nth(1).as_deref() == Some("studio-thumb") {
        return studio::thumb(std::env::args().skip(2).collect());
    }
    if std::env::args().nth(1).as_deref() == Some("studio-env") {
        // Export the built-in "studio" world as a .hdr (e.g. to light Blender the same way).
        let out = std::env::args().nth(2).unwrap_or_else(|| "studio.hdr".into());
        ibl::write_studio_hdr(std::path::Path::new(&out))?;
        println!("wrote {out}");
        return Ok(());
    }
    let args = parse_args()?;
    let t0 = Instant::now();
    if let Some(n) = args.threads {
        rayon::ThreadPoolBuilder::new().num_threads(n).build_global().ok();
    }
    let raw = std::fs::read(&args.spec).with_context(|| format!("read {}", args.spec.display()))?;
    let mut spec: spec::Spec = spec::parse(&raw).context("parse spec")?;
    spec.fold_motion_blur();
    let base = spec
        .assets_dir
        .clone()
        .map(PathBuf::from)
        .or_else(|| args.assets_dir.clone())
        .unwrap_or_else(|| args.spec.parent().unwrap_or(std::path::Path::new(".")).to_path_buf());
    raster::set_assets_dir(base);
    text::load(&args.fonts.clone().unwrap_or_else(default_fonts_dir))?;
    // GR_NOPREFIX=1 disables shared leading layers (A/B checks).
    let prefix = (std::env::var_os("GR_NOPREFIX").is_none()).then(|| prefix::Prefix::plan(&spec));
    let scene = render::Scene { defs: &spec.defs, w: spec.width, h: spec.height, prefix };
    let n = spec.frames.len();
    video::plan(&spec)?;
    let t_parse = t0.elapsed();

    if let Some(stills) = &args.stills {
        let multi = stills.len() > 1 || args.out.extension().map(|e| e != "png").unwrap_or(true);
        if multi {
            std::fs::create_dir_all(&args.out)?;
        }
        stills.iter().try_for_each(|&f| -> Result<()> {
            let f = f.min(n - 1);
            video::prepare(f, f + 1)?;
            let pm = render::render_frame(&spec, &scene, f);
            let p = if multi { args.out.join(format!("f{f:06}.png")) } else { args.out.clone() };
            pm.save_png(&p).with_context(|| format!("write {}", p.display()))?;
            Ok(())
        })?;
        eprintln!("stills: {} in {:.2}s", stills.len(), t0.elapsed().as_secs_f64());
        return Ok(());
    }

    if args.bench {
        let t = Instant::now();
        video::prepare(0, n)?;
        let sum: u64 = (0..n).into_par_iter().map(|i| render::render_frame(&spec, &scene, i).data()[0] as u64).sum();
        let s = t.elapsed().as_secs_f64();
        for (k, v) in render::PROF.lock().unwrap().iter() {
            let tot: f64 = v.iter().sum();
            eprintln!("  {k}: n={} total={tot:.0}ms mean={:.2}ms max={:.1}ms", v.len(), tot / v.len() as f64, v.iter().cloned().fold(0.0, f64::max));
        }
        eprintln!("bench: {n} frames rasterised in {s:.2}s ({:.1} fps, {} threads) [{sum}]", n as f64 / s, rayon::current_num_threads());
        return Ok(());
    }

    let matrix = yuv::Matrix::for_pix_fmt(&spec.encode.pix_fmt);
    let (w, h) = (spec.width as usize, spec.height as usize);
    if args.raw {
        let to_yuv = args.raw_yuv;
        let chunk = rayon::current_num_threads().max(1) * 2;
        let mut out = std::io::BufWriter::with_capacity(1 << 22, std::io::stdout().lock());
        let mut start = 0;
        while start < n {
            let end = (start + chunk).min(n);
            video::prepare(start, end)?;
            let batch: Vec<Vec<u8>> = (start..end)
                .into_par_iter()
                .map(|i| {
                    let f = render::render_frame(&spec, &scene, i).take();
                    if to_yuv { yuv::rgba_to_i420(&f, w, h, matrix) } else { f }
                })
                .collect();
            for f in batch {
                out.write_all(&f)?;
            }
            start = end;
        }
        out.flush()?;
        eprintln!("raw: {n} frames in {:.2}s", t0.elapsed().as_secs_f64());
        return Ok(());
    }

    let dur = n as f64 / spec.fps;
    // GR_RGBPIPE=1: old path (RGBA over the pipe, swscale in ffmpeg).
    let rgb_pipe = std::env::var_os("GR_RGBPIPE").is_some();
    let in_fmt = if rgb_pipe { "rgba" } else if matrix == yuv::Matrix::Bt601Full { "yuvj420p" } else { "yuv420p" };
    let mut cmd = Command::new(&args.ffmpeg);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", in_fmt, "-s"])
        .arg(format!("{}x{}", spec.width, spec.height))
        .args(["-framerate"])
        .arg(format!("{}", spec.fps))
        .args(["-i", "pipe:0"]);
    let tracks: Vec<&spec::AudioTrack> = if args.audio { spec.audio.iter().collect() } else { vec![] };
    for t in &tracks {
        cmd.arg("-i").arg(raster::resolve(&t.src));
    }
    let enc = &spec.encode;
    let (vf, tags): (&str, Vec<&str>) = if enc.pix_fmt == "yuvj420p" {
        ("scale=out_color_matrix=bt601:out_range=full,format=yuvj420p", vec!["-colorspace", "bt470bg", "-color_range", "pc"])
    } else {
        (
            "scale=out_range=tv:out_color_matrix=bt709,format=yuv420p",
            vec!["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv"],
        )
    };
    if !tracks.is_empty() {
        let fg = audio_mix_filter(&tracks, 1, dur);
        cmd.args(["-filter_complex", &fg, "-map", "0:v", "-map", "[aout]"]);
    } else {
        cmd.args(["-map", "0:v"]);
    }
    if rgb_pipe {
        cmd.args(["-vf", vf]);
    }
    let encoder = encoder::resolve(&args.ffmpeg, args.encoder.as_deref().unwrap_or(&enc.encoder));
    cmd.args(encoder::video_args(&encoder, enc.crf, &enc.preset));
    cmd.args(&tags);
    if !tracks.is_empty() {
        cmd.args(["-c:a", "aac", "-b:a", &enc.audio_bitrate, "-ar", "48000", "-ac", "2"]);
    }
    cmd.args(&enc.extra);
    cmd.arg("-t").arg(format!("{dur:.4}")).arg(&args.out);
    cmd.stdin(Stdio::piped());
    let mut child = cmd.spawn().with_context(|| format!("spawn {}", args.ffmpeg))?;
    let mut stdin = child.stdin.take().unwrap();

    let chunk = rayon::current_num_threads().max(1) * 2;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<Vec<u8>>>(1);
    let writer = std::thread::spawn(move || -> Result<()> {
        for batch in rx {
            for f in batch {
                stdin.write_all(&f)?;
            }
        }
        drop(stdin);
        Ok(())
    });
    let t_render = Instant::now();
    let mut start = 0;
    while start < n {
        let end = (start + chunk).min(n);
        video::prepare(start, end)?;
        let batch: Vec<Vec<u8>> = (start..end)
            .into_par_iter()
            .map(|i| {
                let f = render::render_frame(&spec, &scene, i).take();
                if rgb_pipe { f } else { yuv::rgba_to_i420(&f, w, h, matrix) }
            })
            .collect();
        if tx.send(batch).is_err() {
            break;
        }
        start = end;
        if args.progress {
            eprintln!("progress {start} {n}");
        }
    }
    drop(tx);
    writer.join().unwrap().context("pipe to ffmpeg")?;
    let render_s = t_render.elapsed().as_secs_f64();
    let st = child.wait()?;
    if !st.success() {
        bail!("ffmpeg failed: {st}");
    }
    if let Some(p) = &scene.prefix {
        eprintln!("shared leading layers: {}/{n} frames", p.covered());
    }
    eprintln!(
        "rendered {n} frames ({dur:.2}s video) -> {} | parse {:.2}s, render+encode {:.2}s, total {:.2}s ({:.1} fps) [{encoder}]",
        args.out.display(),
        t_parse.as_secs_f64(),
        render_s,
        t0.elapsed().as_secs_f64(),
        n as f64 / t0.elapsed().as_secs_f64()
    );
    Ok(())
}
