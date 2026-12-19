//! `gymia-render analyze <audio>`: per-video-frame loudness, frequency bands and beats as
//! JSON, so scenes can animate to music (pulse on the kick, bars from the bands, cut on beats).

use anyhow::{bail, Context, Result};
use std::process::Command;

const RATE: usize = 22050;
const WIN: usize = 2048;
/// Band edges in Hz (sub, bass, low-mid, mid, high-mid, presence, brilliance, air).
const EDGES: [f32; 9] = [20.0, 60.0, 150.0, 400.0, 1000.0, 2500.0, 5000.0, 8000.0, 11000.0];

pub struct Analysis {
    pub fps: f64,
    pub rms: Vec<f32>,
    pub bands: Vec<[f32; 8]>,
    pub beats_ms: Vec<f64>,
    pub bpm: Option<f64>,
}

fn decode(ffmpeg: &str, path: &str) -> Result<Vec<f32>> {
    let out = Command::new(ffmpeg)
        .args(["-v", "error", "-i", path, "-ac", "1", "-ar", &RATE.to_string(), "-f", "f32le", "-"])
        .output()
        .with_context(|| format!("run {ffmpeg}"))?;
    if !out.status.success() {
        bail!("ffmpeg could not decode {path}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
}

/// In-place radix-2 FFT (re, im), len a power of two.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (s, c) = (ang * k as f32).sin_cos();
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len <<= 1;
    }
}

pub fn analyze(samples: &[f32], fps: f64) -> Analysis {
    let hop = RATE as f64 / fps;
    let frames = ((samples.len() as f64) / hop).ceil() as usize;
    let hann: Vec<f32> = (0..WIN).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / WIN as f32).cos()).collect();
    let bin_hz = RATE as f32 / WIN as f32;
    let (mut rms, mut bands, mut flux) = (Vec::with_capacity(frames), Vec::with_capacity(frames), Vec::with_capacity(frames));
    let mut prev = vec![0.0f32; WIN / 2];
    for f in 0..frames {
        let centre = (f as f64 * hop) as isize;
        let (mut re, mut im) = (vec![0.0f32; WIN], vec![0.0f32; WIN]);
        let mut sq = 0.0;
        for i in 0..WIN {
            let k = centre - WIN as isize / 2 + i as isize;
            let v = if k >= 0 && (k as usize) < samples.len() { samples[k as usize] } else { 0.0 };
            sq += v * v;
            re[i] = v * hann[i];
        }
        rms.push((sq / WIN as f32).sqrt());
        fft(&mut re, &mut im);
        let mag: Vec<f32> = (0..WIN / 2).map(|i| (re[i] * re[i] + im[i] * im[i]).sqrt()).collect();
        let mut b = [0.0f32; 8];
        for (bi, w) in EDGES.windows(2).enumerate() {
            let (lo, hi) = ((w[0] / bin_hz) as usize, ((w[1] / bin_hz) as usize).min(WIN / 2 - 1));
            let n = (hi.saturating_sub(lo)).max(1);
            b[bi] = (lo..hi.max(lo + 1)).map(|i| mag[i]).sum::<f32>() / n as f32;
        }
        bands.push(b);
        // Spectral flux on log magnitudes, weighted to the low end (kicks, snares).
        let fl: f32 = mag.iter().zip(&prev).enumerate().map(|(i, (m, p))| ((1.0 + m).ln() - (1.0 + p).ln()).max(0.0) * if (i as f32) * bin_hz < 4000.0 { 1.0 } else { 0.3 }).sum();
        flux.push(fl);
        prev = mag;
    }
    // Normalise to 0..1 by the 98th percentile so one spike doesn't flatten everything.
    let p98 = |v: &mut Vec<f32>| {
        let mut s = v.clone();
        s.sort_by(f32::total_cmp);
        let m = s.get(s.len() * 98 / 100).copied().unwrap_or(1.0).max(1e-6);
        v.iter_mut().for_each(|x| *x = (*x / m).min(1.0));
    };
    p98(&mut rms);
    for bi in 0..8 {
        let mut col: Vec<f32> = bands.iter().map(|b| b[bi]).collect();
        p98(&mut col);
        for (b, c) in bands.iter_mut().zip(col) {
            b[bi] = c;
        }
    }
    // Beats: flux peaks above a moving average, at least 0.25 s apart.
    let mut beats = Vec::new();
    let win = (fps * 0.5) as usize;
    let min_gap = (fps * 0.25).max(1.0) as usize;
    let mut last: Option<usize> = None;
    for i in 1..flux.len().saturating_sub(1) {
        let lo = i.saturating_sub(win);
        let hi = (i + win).min(flux.len());
        let mean = flux[lo..hi].iter().sum::<f32>() / (hi - lo) as f32;
        let sd = (flux[lo..hi].iter().map(|x| (x - mean).powi(2)).sum::<f32>() / (hi - lo) as f32).sqrt();
        if flux[i] > mean + 1.2 * sd && flux[i] >= flux[i - 1] && flux[i] >= flux[i + 1] && last.is_none_or(|l| i - l >= min_gap) {
            beats.push(i);
            last = Some(i);
        }
    }
    let beats_ms: Vec<f64> = beats.iter().map(|&i| i as f64 * 1000.0 / fps).collect();
    let bpm = if beats_ms.len() >= 4 {
        let mut gaps: Vec<f64> = beats_ms.windows(2).map(|w| w[1] - w[0]).collect();
        gaps.sort_by(f64::total_cmp);
        let med = gaps[gaps.len() / 2];
        let mut bpm = 60000.0 / med;
        while bpm < 70.0 {
            bpm *= 2.0;
        }
        while bpm > 180.0 {
            bpm /= 2.0;
        }
        Some((bpm * 10.0).round() / 10.0)
    } else {
        None
    };
    Analysis { fps, rms, bands, beats_ms, bpm }
}

pub fn run(args: Vec<String>) -> Result<()> {
    let mut it = args.into_iter();
    let (mut input, mut fps, mut out, mut ffmpeg) = (None, 30.0, None, std::env::var("FFMPEG").unwrap_or_else(|_| "ffmpeg".into()));
    while let Some(a) = it.next() {
        match a.as_str() {
            "--fps" => fps = it.next().context("--fps N")?.parse()?,
            "-o" | "--out" => out = Some(it.next().context("-o PATH")?),
            "--ffmpeg" => ffmpeg = it.next().context("--ffmpeg PATH")?,
            s if input.is_none() => input = Some(s.to_string()),
            s => bail!("unknown arg {s}"),
        }
    }
    let input = input.context("usage: gymia-render analyze <audio> [--fps 30] [-o analysis.json]")?;
    let a = analyze(&decode(&ffmpeg, &input)?, fps);
    let r3 = |x: f32| (x * 1000.0).round() / 1000.0;
    let json = serde_json::json!({
        "fps": a.fps,
        "frames": a.rms.len(),
        "bpm": a.bpm,
        "beatsMs": a.beats_ms.iter().map(|m| m.round()).collect::<Vec<_>>(),
        "rms": a.rms.iter().map(|x| r3(*x)).collect::<Vec<_>>(),
        "bandNames": ["sub", "bass", "lowMid", "mid", "highMid", "presence", "brilliance", "air"],
        "bands": a.bands.iter().map(|b| b.iter().map(|x| r3(*x)).collect::<Vec<_>>()).collect::<Vec<_>>(),
    });
    let out = out.unwrap_or_else(|| format!("{}.analysis.json", input));
    std::fs::write(&out, json.to_string())?;
    println!("wrote {out}: {} frames, {} beats{}", a.rms.len(), a.beats_ms.len(), a.bpm.map(|b| format!(", ~{b} bpm")).unwrap_or_default());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_beats_in_a_click_track() {
        // 120 bpm clicks over 6 s.
        let mut s = vec![0.0f32; RATE * 6];
        for b in 0..12 {
            let start = b * RATE / 2;
            for i in 0..400 {
                s[start + i] = (1.0 - i as f32 / 400.0) * ((i as f32) * 0.3).sin();
            }
        }
        let a = analyze(&s, 30.0);
        assert!(a.beats_ms.len() >= 10, "{:?}", a.beats_ms);
        assert!((a.bpm.unwrap() - 120.0).abs() < 4.0, "{:?}", a.bpm);
        assert!(a.rms.iter().all(|x| (0.0..=1.0).contains(x)));
    }
}
