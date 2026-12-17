//! RGBA → planar YUV 4:2:0 (I420) in the render workers, so the pipe to
//! ffmpeg carries 1.5 bytes/px instead of 4 and ffmpeg skips swscale.
//!
//! Frames are composited over an opaque background, so alpha is ignored (as
//! ffmpeg's `rgba` input would treat straight colour). Chroma is the 2x2 box
//! average of RGB, converted once — close to swscale's default.

/// Matrix/range of the output, matching the encode tags in main.rs / video.ts.
#[derive(Clone, Copy, PartialEq)]
pub enum Matrix {
    /// BT.601, full range (yuvj420p, tagged bt470bg/pc) — the Remotion promo contract.
    Bt601Full,
    /// BT.709, limited range (yuv420p, tagged bt709/tv) — the reel contract.
    Bt709Tv,
}

impl Matrix {
    pub fn for_pix_fmt(pix_fmt: &str) -> Self {
        if pix_fmt == "yuvj420p" { Matrix::Bt601Full } else { Matrix::Bt709Tv }
    }

    /// 16.16 fixed-point coefficients: (y[3], y_off, cb[3], cr[3]).
    fn coeffs(self) -> ([i32; 3], i32, [i32; 3], [i32; 3]) {
        let f = |v: f64| (v * 65536.0).round() as i32;
        match self {
            Matrix::Bt601Full => (
                [f(0.299), f(0.587), f(0.114)],
                0,
                [f(-0.168736), f(-0.331264), f(0.5)],
                [f(0.5), f(-0.418688), f(-0.081312)],
            ),
            Matrix::Bt709Tv => {
                let (ys, cs) = (219.0 / 255.0, 224.0 / 255.0);
                (
                    [f(0.2126 * ys), f(0.7152 * ys), f(0.0722 * ys)],
                    16,
                    [f(-0.114572 * cs), f(-0.385428 * cs), f(0.5 * cs)],
                    [f(0.5 * cs), f(-0.454153 * cs), f(-0.045847 * cs)],
                )
            }
        }
    }
}

/// Size in bytes of one I420 frame.
pub fn frame_len(w: usize, h: usize) -> usize {
    w * h + 2 * w.div_ceil(2) * h.div_ceil(2)
}

/// Convert one RGBA frame (w*h*4) to I420 (Y plane, then U, then V).
pub fn rgba_to_i420(rgba: &[u8], w: usize, h: usize, m: Matrix) -> Vec<u8> {
    let (cy, yo, cb, cr) = m.coeffs();
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut out = vec![0u8; frame_len(w, h)];
    let (yp, uv) = out.split_at_mut(w * h);
    let (up, vp) = uv.split_at_mut(cw * ch);
    const R: i32 = 1 << 15;
    for (row, yrow) in yp.chunks_exact_mut(w).enumerate() {
        let src = &rgba[row * w * 4..(row + 1) * w * 4];
        for (d, p) in yrow.iter_mut().zip(src.chunks_exact(4)) {
            let v = (cy[0] * p[0] as i32 + cy[1] * p[1] as i32 + cy[2] * p[2] as i32 + R) >> 16;
            *d = (v + yo).clamp(0, 255) as u8;
        }
    }
    for cyi in 0..ch {
        let r0 = cyi * 2;
        let r1 = (r0 + 1).min(h - 1);
        for cxi in 0..cw {
            let c0 = cxi * 2;
            let c1 = (c0 + 1).min(w - 1);
            let mut s = [0i32; 3];
            for (r, c) in [(r0, c0), (r0, c1), (r1, c0), (r1, c1)] {
                let i = (r * w + c) * 4;
                s[0] += rgba[i] as i32;
                s[1] += rgba[i + 1] as i32;
                s[2] += rgba[i + 2] as i32;
            }
            // s = 4x the average; fold the /4 into the shift.
            let u = (cb[0] * s[0] + cb[1] * s[1] + cb[2] * s[2] + (1 << 17)) >> 18;
            let v = (cr[0] * s[0] + cr[1] * s[1] + cr[2] * s[2] + (1 << 17)) >> 18;
            up[cyi * cw + cxi] = (u + 128).clamp(0, 255) as u8;
            vp[cyi * cw + cxi] = (v + 128).clamp(0, 255) as u8;
        }
    }
    out
}
