//! Video encoder choice: software x264 (default, identical everywhere) or a
//! hardware H.264 encoder through ffmpeg (NVIDIA NVENC, AMD AMF, Intel Quick Sync,
//! Windows Media Foundation). `auto` probes which hardware encoder actually works on
//! this machine (listing is not enough: ffmpeg lists NVENC without an NVIDIA GPU).

use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Hardware encoders tried by `auto`, fastest first.
const HW: [&str; 4] = ["h264_nvenc", "h264_amf", "h264_qsv", "h264_mf"];

fn alias(name: &str) -> &str {
    match name {
        "" | "x264" | "libx264" | "cpu" | "software" => "libx264",
        "nvenc" | "nvidia" => "h264_nvenc",
        "amf" | "amd" => "h264_amf",
        "qsv" | "intel" | "quicksync" => "h264_qsv",
        "mf" | "mediafoundation" => "h264_mf",
        other => other,
    }
}

/// Encode one black frame with `encoder` to see whether the hardware is really there.
fn works(ffmpeg: &str, encoder: &str) -> bool {
    Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=black:s=256x256:d=0.04", "-frames:v", "1", "-pix_fmt", "yuv420p", "-c:v", encoder, "-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Resolve a requested encoder (`x264`, `auto`, `nvenc`, `amf`, `qsv`, `mf` or an
/// ffmpeg encoder name) to the ffmpeg encoder to use.
pub fn resolve(ffmpeg: &str, requested: &str) -> String {
    if requested != "auto" && requested != "hw" {
        return alias(requested).to_string();
    }
    static PROBED: OnceLock<String> = OnceLock::new();
    PROBED.get_or_init(|| HW.iter().find(|e| works(ffmpeg, e)).map(|e| e.to_string()).unwrap_or_else(|| "libx264".into())).clone()
}

/// ffmpeg video codec arguments for `encoder`, with `crf` mapped to each encoder's
/// constant-quality control so quality stays comparable.
pub fn video_args(encoder: &str, crf: u32, preset: &str) -> Vec<String> {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let q = crf.to_string();
    let mut a = s(&["-c:v", encoder]);
    match encoder {
        "libx264" => a.extend(s(&["-preset", preset, "-crf", &q])),
        "h264_nvenc" => a.extend(s(&["-preset", "p4", "-tune", "hq", "-rc", "vbr", "-cq", &q, "-b:v", "0"])),
        "h264_amf" => {
            let (p, b) = ((crf + 2).to_string(), (crf + 4).to_string());
            a.extend(s(&["-quality", "quality", "-rc", "cqp", "-qp_i", &q, "-qp_p", &p, "-qp_b", &b]))
        }
        "h264_qsv" => a.extend(s(&["-preset", "medium", "-global_quality", &q])),
        // Media Foundation has no constant-quality mode in ffmpeg: use a generous bitrate.
        "h264_mf" => a.extend(s(&["-rate_control", "quality", "-quality", "90", "-b:v", "16M"])),
        _ => {}
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_args() {
        assert_eq!(resolve("ffmpeg", "x264"), "libx264");
        assert_eq!(resolve("ffmpeg", "amf"), "h264_amf");
        assert_eq!(video_args("libx264", 18, "veryfast"), ["-c:v", "libx264", "-preset", "veryfast", "-crf", "18"]);
        assert!(video_args("h264_amf", 18, "x").contains(&"-qp_p".to_string()));
    }
}
