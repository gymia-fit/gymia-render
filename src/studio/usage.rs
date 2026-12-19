//! Token usage of the studio's AI requests, so prompt and tool changes can be compared.
//!
//! Each finished request appends one JSON line to `<config dir>/gymia-render/usage.jsonl`
//! (next to `settings.json`). The costs are estimates from list prices per model; the
//! Anthropic Console has the billed amounts.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;

/// Requests kept in memory and sent to the page.
const MAX_RECORDS: usize = 500;

/// Token counts and tool activity of one request (all its API calls).
#[derive(Clone, Default, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tally {
    /// API calls (one per model turn).
    pub calls: u32,
    /// Input tokens not read from or written to the cache.
    pub input: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    /// Output tokens, thinking included.
    pub output: i64,
    pub thinking: i64,
    /// Estimated cost in US dollars, `None` when a call used a model without a price here.
    pub cost: Option<f64>,
    /// Tool calls by tool name.
    pub tools: BTreeMap<String, u32>,
    /// Characters of tool output sent back to the model, by tool name.
    pub tool_chars: BTreeMap<String, u64>,
    /// Frames sent to the model as images.
    pub images: u32,
    /// Size of the prompt on the last call (input + cache read + cache write): the context.
    pub context: i64,
    /// Models that answered, by calls.
    pub models: BTreeMap<String, u32>,
}

/// List prices per million tokens: input, output, cache read, cache write (5 minutes).
fn price(model: &str) -> Option<[f64; 4]> {
    let p = match model {
        m if m.starts_with("claude-opus-5-5") => [4.0, 20.0, 0.20, 5.0],
        m if m.starts_with("claude-opus-5") || m.starts_with("claude-opus-4") => [5.0, 25.0, 0.50, 6.25],
        m if m.starts_with("claude-sonnet-5-5") => [2.0, 10.0, 0.10, 2.5],
        _ => return None,
    };
    Some(p)
}

impl Tally {
    /// Add one API call's usage.
    #[allow(clippy::too_many_arguments)]
    /// `write_1h` is the part of `cache_write` written to the one-hour cache (twice the input price).
    pub fn add_call(&mut self, model: &str, input: i64, cache_read: i64, cache_write: i64, write_1h: i64, output: i64, thinking: i64) {
        let first = self.calls == 0;
        self.calls += 1;
        self.input += input;
        self.cache_read += cache_read;
        self.cache_write += cache_write;
        self.output += output;
        self.thinking += thinking;
        self.context = input + cache_read + cache_write;
        *self.models.entry(model.to_string()).or_default() += 1;
        let m = 1e-6;
        // A call to a model without a price makes the whole estimate unknown.
        let prev = if first { Some(0.0) } else { self.cost };
        self.cost = match (price(model), prev) {
            (Some(p), Some(c)) => Some(
                c + input as f64 * p[0] * m
                    + output as f64 * p[1] * m
                    + cache_read as f64 * p[2] * m
                    + (cache_write - write_1h) as f64 * p[3] * m
                    + write_1h as f64 * 2.0 * p[0] * m,
            ),
            _ => None,
        };
    }

    pub fn add_tool(&mut self, name: &str, chars: usize, image: bool) {
        *self.tools.entry(name.to_string()).or_default() += 1;
        *self.tool_chars.entry(name.to_string()).or_default() += chars as u64;
        if image {
            self.images += 1;
        }
    }

    /// Add another tally (for the totals of a conversation).
    pub fn merge(&mut self, o: &Tally) {
        let empty = self.calls == 0;
        self.calls += o.calls;
        self.input += o.input;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
        self.output += o.output;
        self.thinking += o.thinking;
        self.cost = match (if empty { Some(0.0) } else { self.cost }, o.cost) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
        for (k, v) in &o.tools {
            *self.tools.entry(k.clone()).or_default() += v;
        }
        for (k, v) in &o.tool_chars {
            *self.tool_chars.entry(k.clone()).or_default() += v;
        }
        self.images += o.images;
        self.context = o.context;
        for (k, v) in &o.models {
            *self.models.entry(k.clone()).or_default() += v;
        }
    }
}

/// One finished request.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    /// Unix time in seconds when the request finished.
    pub at: u64,
    pub scene: String,
    /// The prompt, cut to 160 characters.
    pub prompt: String,
    /// `done`, `stopped` or `error`.
    pub outcome: String,
    /// The request was about a part of the video / an asset.
    #[serde(default)]
    pub part: bool,
    #[serde(default)]
    pub asset: bool,
    /// Position of the request in its conversation (1 = a new chat).
    #[serde(default)]
    pub turn: u32,
    pub ms: u64,
    pub usage: Tally,
}

/// The log file; `GYMIA_RENDER_USAGE` points it elsewhere (the AI eval keeps its runs apart).
pub fn path() -> PathBuf {
    match std::env::var_os("GYMIA_RENDER_USAGE") {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => super::settings::path().with_file_name("usage.jsonl"),
    }
}

pub fn append(r: &Record) -> Result<()> {
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p).with_context(|| format!("open {}", p.display()))?;
    writeln!(f, "{}", serde_json::to_string(r)?)?;
    Ok(())
}

/// The most recent records, oldest first. Lines that do not parse are skipped.
pub fn load() -> Vec<Record> {
    let Ok(text) = std::fs::read_to_string(path()) else { return vec![] };
    let mut v: Vec<Record> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    if v.len() > MAX_RECORDS {
        v.drain(..v.len() - MAX_RECORDS);
    }
    v
}

pub fn clear() -> Result<()> {
    match std::fs::remove_file(path()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e).context("remove the usage log"),
        _ => Ok(()),
    }
}

pub fn cut(s: &str, n: usize) -> String {
    let s = s.trim();
    match s.char_indices().nth(n) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tally_prices_opus_and_merges() {
        let mut t = Tally::default();
        t.add_call("claude-opus-5-5", 1_000_000, 0, 0, 0, 0, 0);
        assert!((t.cost.unwrap() - 4.0).abs() < 1e-9);
        t.add_call("claude-opus-5-5", 0, 1_000_000, 1_000_000, 0, 1_000_000, 10);
        assert!((t.cost.unwrap() - (4.0 + 0.2 + 5.0 + 20.0)).abs() < 1e-9);
        assert_eq!(t.calls, 2);
        assert_eq!(t.context, 2_000_000);
        t.add_tool("codemap", 400, false);
        t.add_tool("view_frame", 30, true);
        let mut all = Tally::default();
        all.merge(&t);
        all.merge(&t);
        assert_eq!(all.calls, 4);
        assert_eq!(all.tools["codemap"], 2);
        assert_eq!(all.images, 2);
        assert!((all.cost.unwrap() - 2.0 * t.cost.unwrap()).abs() < 1e-9);
    }

    #[test]
    fn one_hour_cache_writes_cost_twice_the_input_price() {
        let mut t = Tally::default();
        t.add_call("claude-opus-5-5", 0, 0, 1_000_000, 1_000_000, 0, 0);
        assert!((t.cost.unwrap() - 8.0).abs() < 1e-9);
    }

    #[test]
    fn unknown_model_has_no_cost() {
        let mut t = Tally::default();
        t.add_call("claude-opus-5-5", 10, 0, 0, 0, 10, 0);
        t.add_call("some-other-model", 10, 0, 0, 0, 10, 0);
        assert!(t.cost.is_none());
        assert_eq!(t.models.len(), 2);
    }

    #[test]
    fn cut_keeps_short_text() {
        assert_eq!(cut("  hi ", 5), "hi");
        assert_eq!(cut("abcdef", 3), "abc…");
    }
}
