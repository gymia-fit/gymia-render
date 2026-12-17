//! Shared leading layers across consecutive frames.
//!
//! Specs are immediate mode, so long stretches of frames repeat their first
//! nodes exactly (the phone mock while only a caption animates, held frames).
//! For each run of frames whose first `k` nodes are equal, those `k` nodes are
//! painted once into a full-frame layer; every frame in the run starts from a
//! copy of it and paints only the rest. The output is bit-identical, because
//! painting the same nodes onto the same background gives the same pixels.

use crate::spec::{Node, Spec};
use resvg::tiny_skia::Pixmap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct Run {
    k: usize,
    layer: Mutex<Option<Arc<Pixmap>>>,
    /// Frames of the run not yet rendered; the layer is dropped at zero.
    left: AtomicUsize,
}

pub struct Prefix {
    /// frame -> run index
    of: Vec<Option<usize>>,
    runs: Vec<Run>,
}

fn lcp(a: &[Node], b: &[Node]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

impl Prefix {
    pub fn plan(spec: &Spec) -> Prefix {
        let n = spec.frames.len();
        let mut of = vec![None; n];
        let mut runs = Vec::new();
        let mut s = 0;
        while s < n {
            let k = if s + 1 < n { lcp(&spec.frames[s], &spec.frames[s + 1]) } else { 0 };
            if k == 0 {
                s += 1;
                continue;
            }
            let mut e = s + 1;
            while e < n && lcp(&spec.frames[s][..k], &spec.frames[e]) == k {
                e += 1;
            }
            let id = runs.len();
            for o in &mut of[s..e] {
                *o = Some(id);
            }
            runs.push(Run { k, layer: Mutex::new(None), left: AtomicUsize::new(e - s) });
            s = e;
        }
        Prefix { of, runs }
    }

    /// Frames that reuse a shared layer (for logs).
    pub fn covered(&self) -> usize {
        self.of.iter().filter(|o| o.is_some()).count()
    }

    /// Number of leading nodes already painted into `base`, plus the frame
    /// pixmap to continue on. `paint` renders the first `k` nodes onto a fresh frame.
    pub fn start(&self, idx: usize, fresh: impl Fn() -> Pixmap, paint: impl Fn(&mut Pixmap, usize)) -> (Pixmap, usize) {
        let Some(r) = self.of[idx].map(|i| &self.runs[i]) else { return (fresh(), 0) };
        let layer = {
            let mut g = r.layer.lock().unwrap();
            g.get_or_insert_with(|| {
                let mut pm = fresh();
                paint(&mut pm, r.k);
                Arc::new(pm)
            })
            .clone()
        };
        let pm = (*layer).clone();
        drop(layer);
        if r.left.fetch_sub(1, Ordering::AcqRel) == 1 {
            r.layer.lock().unwrap().take();
        }
        (pm, r.k)
    }
}
