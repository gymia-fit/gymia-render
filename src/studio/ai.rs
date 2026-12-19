//! The studio's AI prompt: sends a request to Claude (Anthropic API), which edits the
//! scene through [codemap](https://github.com/gymia-fit/codemap) tools, then checks the
//! scene loads and looks at the frames it changed.
//!
//! Credentials come from the environment, as the Anthropic SDK resolves them:
//! `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, or an `ant auth login` profile.
//! The codemap binary is `codemap` on PATH, or the path in `CODEMAP`.

use anyhow::{anyhow, bail, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use super::usage::{self, Record, Tally};

const MODEL: &str = "claude-opus-5-5";
/// Tools that change a file: after the last one in a turn the harness reloads the scene
/// and returns the result with it, so the model needs no separate check step.
const EDIT_TOOLS: [&str; 4] = ["edit_code", "codemap_replace", "codemap_add", "write_file"];

/// The model, `GYMIA_AI_MODEL` to compare another one.
fn model() -> String {
    std::env::var("GYMIA_AI_MODEL").ok().filter(|m| !m.trim().is_empty()).unwrap_or_else(|| MODEL.into())
}

/// Thinking effort, `GYMIA_AI_EFFORT` (low, medium, high, xhigh, max) to compare levels.
fn effort() -> BetaEffortLevel {
    match std::env::var("GYMIA_AI_EFFORT").unwrap_or_default().trim() {
        "low" => BetaEffortLevel::Low,
        "medium" => BetaEffortLevel::Medium,
        "xhigh" => BetaEffortLevel::XHigh,
        "max" => BetaEffortLevel::Max,
        _ => BetaEffortLevel::High,
    }
}
/// Room for a whole new scene in one tool call (the reply streams, so no request timeout).
const MAX_TOKENS: i64 = 32000;
/// Reference images sent with one request.
const MAX_REFERENCES: usize = 4;
const MAX_TURNS: usize = 40;
/// Longest tool output sent back to the model.
const MAX_TOOL_OUTPUT: usize = 60_000;
/// Height of the frames the model looks at.
const VIEW_HEIGHT: u32 = 768;
/// Height of each frame in a `view_frames` contact sheet.
const SHEET_HEIGHT: u32 = 480;
/// Files the model reads and edits with codemap, never whole.
const CODE_EXTS: [&str; 7] = ["ts", "tsx", "js", "jsx", "mjs", "cjs", "rs"];
const SPEC_TS: &str = include_str!("../../ts/spec.ts");

/// What the agent needs from the studio.
pub trait Host: Send + Sync {
    /// The open scene file.
    fn scene_path(&self) -> PathBuf;
    /// Folders the agent may read and write in.
    fn roots(&self) -> Vec<PathBuf>;
    /// Reload the scene; a one-line summary, or the load error.
    fn check(&self) -> Result<String>;
    /// A preview frame as JPEG, downscaled to height `h`.
    fn frame_jpeg(&self, frame: usize, h: u32) -> Result<Vec<u8>>;
    /// Several frames side by side in one JPEG (each `h` tall), to judge motion.
    fn contact_sheet(&self, frames: &[usize], h: u32) -> Result<Vec<u8>>;
    /// Layout problems (cut-off, unsafe-zone or overlapping text) in these frames.
    fn lint(&self, frames: &[usize]) -> Result<Vec<String>>;
    /// Size, fps, frame count and the load error, for the prompt.
    fn meta(&self) -> serde_json::Value;
    /// The key saved in Settings; `None` falls back to the environment.
    fn api_key(&self) -> Option<String>;
    /// The project's assets: (kind, path relative to the assets folder, used by the scene).
    fn assets(&self) -> Vec<(String, String, bool)>;
    /// An image asset (path relative to the assets folder) as a JPEG small enough to send.
    fn reference_jpeg(&self, rel: &str) -> Result<Vec<u8>>;
}

#[derive(Clone, serde::Serialize)]
pub struct Entry {
    /// `user`, `assistant`, `tool`, `result`, `error` or `done`.
    kind: &'static str,
    text: String,
}

#[derive(Default)]
struct State {
    running: bool,
    log: Vec<Entry>,
    /// The scene the conversation is about, and the messages so far.
    convo: Option<(PathBuf, Vec<BetaMessageParam>)>,
    cancel: Arc<AtomicBool>,
    /// Tokens and tools of the request running now (or the last one).
    usage: Tally,
    /// The same, summed over the conversation.
    convo_usage: Tally,
    /// Requests in the conversation so far.
    turn: u32,
    /// What the running request is doing now, for the progress line.
    live: Option<Live>,
    /// The plan the model set for the current request: (step, status).
    plan: Vec<(String, String)>,
    /// Files the plan uses: path, kind, whether it is in the project, what it is for.
    plan_assets: Vec<serde_json::Value>,
}

/// The step the agent is on and what it is doing in it.
struct Live {
    step: u32,
    /// `waiting` for the model, `thinking`, `writing` its reply, `calling` a tool (the model
    /// is still writing the call), or `running` the tool.
    phase: &'static str,
    tool: Option<String>,
    /// Characters the model has written in the current block.
    chars: usize,
    since: Instant,
}

#[derive(Default)]
pub struct Agent {
    state: Mutex<State>,
}

#[derive(serde::Deserialize)]
pub struct PromptRequest {
    prompt: String,
    /// The frame the user is looking at.
    #[serde(default)]
    frame: usize,
    /// Change only this part of the video: first and last frame, inclusive.
    #[serde(default)]
    range: Option<[usize; 2]>,
    /// The asset the request is about (path relative to the assets folder).
    #[serde(default)]
    asset: Option<String>,
    /// Images to use as the visual target (paths relative to the assets folder).
    #[serde(default)]
    references: Vec<String>,
    /// Change only this layer of the scene (a group with this `layer` name).
    #[serde(default)]
    layer: Option<String>,
    /// The first request of a new project: propose a plan and a skeleton, then wait.
    #[serde(default)]
    kickoff: bool,
}

use anthropic::types::beta::messages::{
    BetaBase64ImageSourceMediaType, BetaCacheControlEphemeral, BetaCacheControlEphemeralTtl, BetaContentBlock, BetaEffortLevel, BetaFallbacksParam, BetaImageBlockParam,
    BetaImageBlockParamSource, BetaMessage, BetaMessageParam, BetaOutputConfig, BetaStopReason, BetaTextBlockParam,
    BetaThinkingConfigAdaptive, BetaTool, BetaToolInputSchema, BetaToolResultBlockParam, BetaToolResultBlockParamContent,
    BetaToolResultBlockParamContentItem, BetaToolUseBlock, MessageCreateParams, BetaContentBlockParam, BetaMessageStreamEvent,
    BetaContentBlockStartEventContentBlock, BetaContentBlockDelta,
};

impl Agent {
    pub fn status(&self, since: usize) -> serde_json::Value {
        let s = self.state.lock().unwrap();
        let since = since.min(s.log.len());
        serde_json::json!({
            "running": s.running,
            "total": s.log.len(),
            "entries": &s.log[since..],
            "turns": s.convo.as_ref().map(|(_, m)| m.len()).unwrap_or(0),
            "usage": &s.usage,
            "convoUsage": &s.convo_usage,
            "planAssets": &s.plan_assets,
            "plan": s.plan.iter().map(|(t, st)| serde_json::json!({ "title": t, "status": st })).collect::<Vec<_>>(),
            "live": s.live.as_ref().filter(|_| s.running).map(|l| serde_json::json!({
                "step": l.step,
                "phase": l.phase,
                "tool": l.tool,
                "chars": l.chars,
                "secs": l.since.elapsed().as_secs(),
            })),
        })
    }

    /// Forget the conversation (not while it runs).
    pub fn reset(&self) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.running {
            bail!("the AI is still working; stop it first");
        }
        s.convo = None;
        s.log.clear();
        s.plan.clear();
        s.plan_assets.clear();
        s.usage = Tally::default();
        s.convo_usage = Tally::default();
        s.turn = 0;
        Ok(())
    }

    pub fn stop(&self) {
        self.state.lock().unwrap().cancel.store(true, Ordering::SeqCst);
    }

    /// Start working on a prompt in the background.
    pub fn start(self: &Arc<Self>, host: Arc<dyn Host>, req: PromptRequest) -> Result<()> {
        let prompt = req.prompt.trim().to_string();
        if prompt.is_empty() {
            bail!("the prompt is empty");
        }
        // Any exit status will do (`--help` exits 2): only whether it runs matters.
        Command::new(codemap_bin()).arg("--help").stdout(Stdio::null()).stderr(Stdio::null()).status().map_err(|_| {
            anyhow!("codemap is not installed. Install it with: cargo install --git https://github.com/gymia-fit/codemap (or set CODEMAP to its path)")
        })?;
        let scene = host.scene_path();
        let mut s = self.state.lock().unwrap();
        if s.running {
            bail!("the AI is already working on a prompt");
        }
        let history = match s.convo.take() {
            Some((p, m)) if p == scene => m,
            _ => {
                s.log.clear();
                s.convo_usage = Tally::default();
                s.turn = 0;
                vec![]
            }
        };
        s.running = true;
        s.usage = Tally::default();
        s.plan.clear();
        s.plan_assets.clear();
        s.turn += 1;
        s.cancel = Arc::new(AtomicBool::new(false));
        s.log.push(Entry { kind: "user", text: prompt.clone() });
        let cancel = s.cancel.clone();
        drop(s);

        let agent = self.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            let messages = Arc::new(Mutex::new(history));
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("start the async runtime")
                .and_then(|rt| rt.block_on(agent.run(host.as_ref(), &prompt, &req, &messages, &cancel)));
            let mut s = agent.state.lock().unwrap();
            let outcome = match &result {
                Ok(t) if t == "Stopped." => "stopped",
                Ok(_) => "done",
                Err(_) => "error",
            };
            match result {
                Ok(text) => s.log.push(Entry { kind: "done", text }),
                Err(e) => s.log.push(Entry { kind: "error", text: format!("{e:#}") }),
            }
            let tally = s.usage.clone();
            s.convo_usage.merge(&tally);
            if tally.calls > 0 {
                let record = Record {
                    at: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
                    scene: scene.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    prompt: usage::cut(&prompt, 160),
                    outcome: outcome.into(),
                    part: req.range.is_some(),
                    asset: req.asset.is_some(),
                    turn: s.turn,
                    ms: started.elapsed().as_millis() as u64,
                    usage: tally,
                };
                if let Err(e) = usage::append(&record) {
                    eprintln!("studio: could not save AI usage: {e:#}");
                }
            }
            let messages = std::mem::take(&mut *messages.lock().unwrap());
            s.convo = Some((scene, messages));
            s.running = false;
            s.live = None;
        });
        Ok(())
    }

    fn live(&self, step: u32, phase: &'static str, tool: Option<String>) {
        self.state.lock().unwrap().live = Some(Live { step, phase, tool, chars: 0, since: Instant::now() });
    }

    fn push(&self, kind: &'static str, text: impl Into<String>) {
        self.state.lock().unwrap().log.push(Entry { kind, text: text.into() });
    }

    async fn run(
        &self,
        host: &dyn Host,
        prompt: &str,
        req: &PromptRequest,
        messages: &Mutex<Vec<BetaMessageParam>>,
        cancel: &AtomicBool,
    ) -> Result<String> {
        let client = match host.api_key() {
            Some(key) => anthropic::Client::new(key),
            None => anthropic::Client::from_env(),
        }
        .map_err(|e| anyhow!("no Anthropic API key ({e}). Add your key in Settings."))?;
        let scene = host.scene_path();
        let dir = scene.parent().map(Path::to_path_buf).unwrap_or_default();
        let rel = scene.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        // The harness runs `codemap map` itself so the model starts with the scene's outline.
        let map = codemap(&["map", &rel], None, &dir).unwrap_or_else(|e| format!("(codemap map failed: {e:#})"));
        let meta = host.meta();
        let fps = meta["fps"].as_f64().unwrap_or(30.0);
        let assets: Vec<String> = host
            .assets()
            .into_iter()
            .take(300)
            .map(|(kind, path, used)| format!("{kind}\t{path}{}", if used { "\t(used by the scene)" } else { "" }))
            .collect();
        let mut user = format!(
            "<scene file=\"{rel}\" folder=\"{}\">\n{}\n</scene>\n\n<code_map>\n{map}\n</code_map>\n\n<assets note=\"paths are relative to the assets folder\">\n{}\n</assets>\n\nThe user is looking at frame {} ({:.2} s).",
            dir.display(),
            serde_json::to_string_pretty(&meta).unwrap_or_default(),
            if assets.is_empty() { "(none)".to_string() } else { assets.join("\n") },
            req.frame,
            req.frame as f64 / fps,
        );
        if let Some([a, b]) = req.range {
            let (a, b) = (a.min(b), a.max(b));
            user.push_str(&format!(
                "\n\n<part from_frame=\"{a}\" to_frame=\"{b}\" from_seconds=\"{:.2}\" to_seconds=\"{:.2}\">\nThe user selected this part of the video. Change only what happens between these frames. Every frame outside the part must render exactly as before, so guard the change with the frame time (for example `ms >= {:.0} && ms <= {:.0}`) instead of editing shared code that other frames use. Look at frames inside the part to check the result, and at one frame just outside it to check nothing else changed.\n</part>",
                a as f64 / fps,
                b as f64 / fps,
                a as f64 / fps * 1000.0,
                (b + 1) as f64 / fps * 1000.0,
            ));
        }
        if let Some(asset) = &req.asset {
            user.push_str(&format!(
                "\n\n<asset path=\"{asset}\">\nThe request is about this asset. Change how the scene uses it (position, size, rotation, timing, colours; for 3D models also per-part colour, offset, rotation or hiding via `parts`), or point the scene at another asset from the list. You cannot create new image, sound or model files: if the request needs one, say which file the user should add.\n</asset>"
            ));
        }
        if let Some(layer) = req.layer.as_deref().filter(|l| !l.trim().is_empty()) {
            user.push_str(&format!(
                "\n\n<layer name=\"{layer}\">\nThe request is about this layer only: the group with layer \"{layer}\" and the code that builds its children. Change only that code. Every other layer must stay exactly as it is: do not rewrite, reorder or restyle them, and do not rewrite the file. Use edit_code for small, targeted edits. Check the result with view_frame.\n</layer>"
            ));
        }
        if req.kickoff {
            user.push_str("\n\n<new_project>\nThis project was just created; the request below is what the user wants the video to be. Do not build the whole video yet. In this turn:\n1. Call plan with 3 to 8 steps to build it, all pending, and the assets list: every file the video will use, existing ones and ones the user should add.\n2. write_file a short skeleton of the scene that loads: format, length, background, title text and timing, with one named layer group and function per visual piece (left empty for now).\n3. Reply in a few short lines: what the video will show, its length and format, which existing assets it will use, and which files the user should add (models, images, music), if any. End by asking the user to approve or change the plan.\nThen stop. When the user approves, build the steps in order, marking each one active and done with plan.\n</new_project>");
        }
        user.push_str(&format!("\n\n<request>\n{prompt}\n</request>"));
        let refs: Vec<&String> = req.references.iter().take(MAX_REFERENCES).collect();
        if refs.is_empty() {
            messages.lock().unwrap().push(BetaMessageParam::user(user));
        } else {
            let mut blocks: Vec<BetaContentBlockParam> = vec![];
            for (i, r) in refs.iter().enumerate() {
                let jpeg = host.reference_jpeg(r).with_context(|| format!("reference image {r}"))?;
                blocks.push(BetaTextBlockParam::new(format!("<reference_image path=\"{r}\" n=\"{} of {}\"/>", i + 1, refs.len())).into());
                blocks.push(BetaImageBlockParam::from_bytes(jpeg, BetaBase64ImageSourceMediaType::Jpeg).into());
            }
            user.push_str("\n\nThe images above are reference images the user attached: use them as the visual target for this request.");
            blocks.push(BetaTextBlockParam::new(user).into());
            messages.lock().unwrap().push(BetaMessageParam::user(blocks));
        }

        let mut last_text = String::new();
        for step in 1..=MAX_TURNS as u32 {
            if cancel.load(Ordering::SeqCst) {
                return Ok("Stopped.".into());
            }
            let params = self.params(messages.lock().unwrap().clone());
            self.live(step, "waiting", None);
            // Stream the reply so the panel can show what the model is doing while it writes.
            let mut stream = client.beta().messages().create_stream(&params).accumulate().await.map_err(api_error)?;
            while let Some(ev) = stream.try_next().await.map_err(|e| anyhow!("Anthropic API: {e}"))? {
                match &ev {
                    BetaMessageStreamEvent::ContentBlockStart(e) => match &e.content_block {
                        BetaContentBlockStartEventContentBlock::Thinking(_) | BetaContentBlockStartEventContentBlock::RedactedThinking(_) => {
                            self.live(step, "thinking", None)
                        }
                        BetaContentBlockStartEventContentBlock::Text(_) => self.live(step, "writing", None),
                        BetaContentBlockStartEventContentBlock::ToolUse(t) => self.live(step, "calling", Some(t.name.clone())),
                        _ => {}
                    },
                    BetaMessageStreamEvent::ContentBlockDelta(e) => {
                        let n = match &e.delta {
                            BetaContentBlockDelta::InputJson(d) => d.partial_json.len(),
                            BetaContentBlockDelta::Text(d) => d.text.len(),
                            _ => 0,
                        };
                        if n > 0 {
                            if let Some(l) = self.state.lock().unwrap().live.as_mut() {
                                l.chars += n;
                            }
                        }
                    }
                    _ => {}
                }
                if cancel.load(Ordering::SeqCst) {
                    return Ok("Stopped.".into()); // Dropping the stream cancels the request.
                }
            }
            let mut reply: BetaMessage = stream.final_message().await.map_err(|e| anyhow!("Anthropic API: {e}"))?;
            {
                let u = &reply.usage;
                let thinking = u.output_tokens_details.as_ref().map(|d| d.thinking_tokens).unwrap_or(0);
                let write_1h = u.cache_creation.as_ref().map(|c| c.ephemeral_1h_input_tokens).unwrap_or(0);
                self.state.lock().unwrap().usage.add_call(
                    reply.model.as_str(),
                    u.input_tokens,
                    u.cache_read_input_tokens.unwrap_or(0),
                    u.cache_creation_input_tokens.unwrap_or(0),
                    write_1h,
                    u.output_tokens,
                    thinking,
                );
            }
            drop_refused_attempt(&mut reply);
            for b in &reply.content {
                if let BetaContentBlock::Text(t) = b {
                    if !t.text.trim().is_empty() {
                        last_text = t.text.clone();
                        self.push("assistant", t.text.clone());
                    }
                }
            }
            reply.content.retain(|b| !matches!(b, BetaContentBlock::Text(t) if t.text.is_empty()));
            match reply.stop_reason.clone() {
                Some(BetaStopReason::ToolUse) => {
                    let calls: Vec<BetaToolUseBlock> = reply.tool_uses().cloned().collect();
                    let last_edit = calls.iter().rposition(|c| EDIT_TOOLS.contains(&c.name.as_str()));
                    let results: Vec<BetaToolResultBlockParam> = calls
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            self.live(step, "running", Some(c.name.clone()));
                            self.run_tool(host, c, Some(i) == last_edit)
                        })
                        .collect();
                    let mut m = messages.lock().unwrap();
                    m.push(reply.into());
                    m.push(BetaMessageParam::user(results));
                }
                Some(BetaStopReason::PauseTurn) => messages.lock().unwrap().push(reply.into()),
                Some(BetaStopReason::EndTurn) | Some(BetaStopReason::StopSequence) => {
                    messages.lock().unwrap().push(reply.into());
                    return Ok(if last_text.is_empty() { "Done.".into() } else { String::new() });
                }
                Some(BetaStopReason::Refusal) => bail!("Claude declined this request ({:?})", reply.stop_details),
                Some(BetaStopReason::MaxTokens) => bail!("the reply was cut off at {MAX_TOKENS} tokens; try a smaller request"),
                other => bail!("stopped: {other:?}"),
            }
        }
        bail!("no final answer after {MAX_TURNS} steps")
    }

    fn params(&self, messages: Vec<BetaMessageParam>) -> MessageCreateParams {
        // Tools and the system prompt are the same on every request: cache them for an hour so
        // new chats and requests after a pause read them instead of writing them again.
        let system = BetaTextBlockParam::new(system_prompt()).cache_control(BetaCacheControlEphemeral::new().ttl(BetaCacheControlEphemeralTtl::OneHour));
        let mut p = MessageCreateParams::new(model(), messages, MAX_TOKENS)
            .system([system])
            .thinking(BetaThinkingConfigAdaptive::new())
            .output_config(BetaOutputConfig::new().effort(effort()))
            .cache_control(BetaCacheControlEphemeral::new())
            .add_beta("server-side-fallback-2026-07-01")
            .fallbacks(BetaFallbacksParam::Default);
        for t in tools() {
            p = p.add_tool(t);
        }
        p
    }

    fn run_tool(&self, host: &dyn Host, call: &BetaToolUseBlock, check_after: bool) -> BetaToolResultBlockParam {
        let input: serde_json::Value = call.parse_input().unwrap_or(serde_json::Value::Null);
        if call.name == "plan" {
            // The plan is shown as a checklist above the log, not as a step.
            let steps: Vec<(String, String)> = input["steps"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| Some((v["title"].as_str()?.trim().to_string(), v["status"].as_str().unwrap_or("pending").to_string())))
                        .filter(|(t, _)| !t.is_empty())
                        .take(10)
                        .collect()
                })
                .unwrap_or_default();
            let mut s = self.state.lock().unwrap();
            if steps.is_empty() {
                return call.error_result("the plan needs at least one step with a title");
            }
            s.plan = steps;
            if let Some(list) = input["assets"].as_array() {
                let have: std::collections::HashSet<String> = host.assets().into_iter().map(|(_, p, _)| p).collect();
                s.plan_assets = list
                    .iter()
                    .take(12)
                    .filter_map(|a| {
                        let path = a["path"].as_str()?.trim().trim_start_matches("./").replace('\\', "/");
                        (!path.is_empty() && !path.contains("..")).then(|| serde_json::json!({
                            "path": path,
                            "kind": a["kind"].as_str().unwrap_or("image"),
                            "purpose": a["purpose"].as_str().unwrap_or(""),
                            "required": a["required"].as_bool().unwrap_or(true),
                            "have": have.contains(&path),
                        }))
                    })
                    .collect();
            }
            s.usage.add_tool("plan", 0, false);
            return call.result("The plan is on screen.");
        }
        self.push("tool", describe_call(&call.name, &input));
        let out = exec_tool(host, &call.name, &input).map(|o| match o {
            // Reload once after the turn's last edit and report it with the edit.
            Output::Text(t) if check_after => Output::Text(match host.check() {
                Ok(c) => format!("{t}\nscene reloaded: {c}"),
                Err(e) => format!("{t}\nTHE SCENE NO LONGER LOADS, fix it:\n{e:#}"),
            }),
            o => o,
        });
        match out {
            Ok(Output::Text(t)) => {
                self.push("result", first_lines(&t, 6));
                let t = clip(t);
                self.state.lock().unwrap().usage.add_tool(&call.name, t.len(), false);
                call.result(t)
            }
            Ok(Output::Image(jpeg, caption)) => {
                self.push("result", caption.clone());
                self.state.lock().unwrap().usage.add_tool(&call.name, caption.len(), true);
                use base64::Engine;
                let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
                let image = BetaImageBlockParam::new(BetaImageBlockParamSource::base64(data, BetaBase64ImageSourceMediaType::Jpeg));
                let items: Vec<BetaToolResultBlockParamContentItem> = vec![caption.into(), image.into()];
                call.result(BetaToolResultBlockParamContent::Blocks(items))
            }
            Err(e) => {
                let msg = format!("{e:#}");
                self.push("result", format!("error: {}", first_lines(&msg, 4)));
                let msg = clip(msg);
                self.state.lock().unwrap().usage.add_tool(&call.name, msg.len(), false);
                call.error_result(msg)
            }
        }
    }
}

fn api_error(e: anthropic::CallError) -> anyhow::Error {
    let auth = matches!(&e, anthropic::CallError::Api(api) if api.kind() == anthropic::ApiErrorKind::Authentication);
    let msg = e.to_string();
    if auth || msg.contains("credential") {
        anyhow!("Anthropic API: {msg}\n\nThe API key in Settings was refused. Use an API key from the Claude Console (console.anthropic.com → API Keys); it starts with sk-ant-api.")
    } else {
        anyhow!("Anthropic API: {msg}")
    }
}

/// With a server-side fallback, the thinking and tool calls before the last `fallback`
/// block come from the model that declined; the API rejects them when sent back.
fn drop_refused_attempt(reply: &mut BetaMessage) {
    let Some(last) = reply.content.iter().rposition(|b| b.kind() == "fallback") else { return };
    let mut i = 0;
    reply.content.retain(|b| {
        let keep = i >= last || !matches!(b, BetaContentBlock::Thinking(_) | BetaContentBlock::RedactedThinking(_) | BetaContentBlock::ToolUse(_));
        i += 1;
        keep
    });
}

fn system_prompt() -> String {
    format!(
        r#"You edit video scenes for gymia-render inside its studio, a live preview app. The user types a request; you change the scene so the preview shows what they asked for.

How a scene works: a scene is a Node.js script (.mjs/.js/.ts) that builds a JSON spec and, when the environment variable GYMIA_RENDER_STUDIO is set, prints the spec JSON to stdout. The spec is immediate mode: the script evaluates its animation math for every frame and returns that frame's node list. Keep that stdout contract intact. A scene can also be a plain spec .json file. The studio reloads the preview whenever a file in the scene folder is saved. Asset paths (images, audio, video, models) are relative to the scene folder.

The spec format, as TypeScript types:
<spec_ts>
{SPEC_TS}
</spec_ts>

Plan first when the request is bigger than a couple of edits (a new scene, a new object, several changes): call plan with 3 to 8 short steps the user understands, then work through them in order. Call plan again, in the same turn as a step's tool calls, to mark that step active or done, so the user can follow along. Small requests need no plan.

Layers: build every scene from named layers, like an animator's cels. Each visual piece is one top-level group with a `layer` name the user understands, e.g. `{{ t: "group", layer: "Castle", children: drawCastle(ms) }}`, one function per layer, drawn back to front (Sky, Moon, Castle, Fog, Bats, Title). The studio lists the layers so the user can look at one alone, hide it, or ask to change just that one; keep each layer's code separate so a change to one never touches another. When you edit a scene without layers, add them.

Depth and camera: for scenes with depth (landscapes, buildings, characters in a world), work like an animation studio's multiplane camera, not like a flat slideshow. Draw each plane flat (sky, far hills, mid-ground, main subject, foreground) as a layer group with a `depth` in px (far planes positive, e.g. sky 3000, hills 800, subject 0, foreground -300), start each frame with one `camera` node, and animate only the camera (pan x/y, dolly z, zoom, roll) instead of moving planes by hand: parallax then comes for free. Use `focus` + `aperture` for depth of field, `fogColor` + `fog` for atmospheric perspective, and `light` + `lightColor` per plane for lighting. Draw planes wider than the frame (about 400 px each side) so pans never show an edge. Titles and UI have no depth: they stay put.

Particles: for fire, embers, sparks, smoke, snow, rain, dust, confetti, magic, stars or bokeh use one `particles` node per effect instead of drawing dots by hand. Pass the clock as `time` (seconds since the effect started, e.g. (ms - startMs) / 1000; negative before it starts), pick `sprite` (soft for glow/smoke/snow, spark for streaks, square for confetti) and use `blend: "add"` for anything that emits light. Stack several emitters for richer looks (flames + embers + smoke). Put long-running weather at a negative time offset (time: s + 8) so it is already in full flow on frame 0.

Short over long: reach for a preset or a one-word option before spelling out fields. `{{ t: "particles", preset: "rain", time: s }}` replaces a dozen emitter fields; a model's `preset: "moonlit"` sets its lights, world and fog; `post: {{ preset: "night" }}` sets the grade; a part's `surface: "masonry"` (rock, slate, wood, metal, ground, window) gives a plain model real stonework, rock or leaded windows with no texture files. Override only the fields that differ. Short scenes cost fewer tokens to write and to read back.

3D realism: models are flat colour unless their parts get detail. Give every visible part a `surface` (or `texture` for a photo), add `fog` with `scatter` for haze and light shafts, light from the side or behind with a cool key and a weak fill (or a preset), and set `glow` on emissive parts so windows and lamps light the stone around them. Avoid `rim` for realism: it is a stylised outline.

Make it look modern, the way motion designers finish work:
- Import helpers instead of rewriting them: `import {{ ... }} from "./gymia/anim.mjs"` (the studio keeps that file next to the scenes). It has: clamp, lerp, mapRange, progress(ms, start, dur, ease), ease.(out|inOut|expoOut|backOut|elasticOut|bounceOut|bezier(...)), spring(ms, {{from, to, stiffness, damping}}), interpolate(ms, [inputs], [outputs or colours], {{ease}}), stagger, mixColor, rng(seed), noise(x, seed), shake(ms, amount), splitIn / splitOut / unitCount (kinetic type), captions(words, ms, style), audioData(json).at(ms) -> {{rms, bands, bass, beat}}, morph(dA, dB, t), polygon, shapePoints, transition(kind, p, aNodes, bNodes, {{w, h, dir}}) with crossfade | wipe | slide | push | zoom | whip | iris | glitch | blur, motionBlurFrames(frameFn, {{fps, totalMs, samples, shutter}}), lowerThird, countUp, progressBar, drawOn.
- Text: animate titles per letter or word (`split` + `each` from splitIn), use `stroke` for outlined text and gradient `fill`.
- Light: `blend: "screen"` or `"add"` for light leaks, flares and glows; group `effects: [{{ glow: {{ radius, threshold }} }}]` for bloom; `effects: [{{ shadow }}]` for soft drop shadows; `{{ blur }}` for depth.
- Finish every video with a `post` grade on the spec (contrast ~1.05-1.15, a little vignette 0.2-0.35 and grain 0.02-0.05; temperature for mood; `lut` if the user supplies a .cube). Animate it with a `{{ t: "post" }}` node in a frame (e.g. a flash: exposure up on a beat).
- Shapes: native `path` nodes (stroke, dash, `trim` to draw lines on) instead of SVG strings; morph shapes with the same command structure.
- Mattes: group `mask` (text as a window onto video, wipes, reveals) with `maskFeather` for soft edges. `backdrop` on a box for frosted glass cards.
- Paints: conic gradients for rings and sweeps, `noise` paint (animate `time`) for smoke, film, organic backgrounds.
- Fast motion: build frames with motionBlurFrames (samples 6-8) so whips and spins blur like film.
- Music: if there is a song, tell the user to run `gymia-render analyze song.mp3` (or read an existing *.analysis.json) and drive pulses, cuts and bars from it.
- Captions on talking videos: captions(words, ms) with the current word highlighted.
Check your work with view_frames (several frames in one image: judge motion and transitions) and lint_scene (text cut off, under the platform buttons, or overlapping) before you finish.

Build big things in pieces. Keep every tool call's code under about 250 lines: for a new scene, write_file a short working skeleton first, then add one part at a time with codemap_add or edit_code, checking that it loads as you go. One huge file in a single call gets cut off.

Read and edit code only through the codemap tools. They save most of the tokens and steps of reading whole files. Work in few tool calls:
1. The scene's code map is already in the request. Call codemap_map only for other files (for example a helper the scene imports), and codemap_find for a name you cannot place.
2. Call codemap_show for every declaration body you must see, several symbols in one call. Never ask for a whole source file.
3. Make every edit, all of them in one turn when you can: edit_code to change a few lines inside a declaration (the usual case, and the cheapest), codemap_replace only when most of a declaration changes, codemap_add for new code after a declaration. They refuse an edit that would break the syntax. Use write_file only for a new file, or for a file codemap cannot parse (such as a .json spec).
4. The last edit of a turn reloads the scene and reports whether it still loads; if it does not, fix it. check_scene is only needed when you changed nothing.
5. Call view_frame on one or two frames that show the change (both in the same turn), and fix what looks wrong (overlaps, text off screen or cut off, unreadable contrast, timing).

Reference images: when the request comes with reference images, treat them as the visual target (shapes, proportions, colours, lighting, composition) and say briefly how the result follows them. They are files in the project's references/ folder; place one in the video itself (as an image) only if the user asks for that.

Keep the scene's existing style, structure and timing unless the user asks to change them. Make the change the user asked for and nothing more. When you finish, reply in one to three short sentences: what changed, and on which frames or seconds to look. No code in the reply."#
    )
}

fn tool(name: &str, description: &str, schema: serde_json::Value) -> BetaTool {
    let schema = BetaToolInputSchema::try_from(schema).expect("valid tool schema");
    BetaTool::new(name, schema).description(description.to_string())
}

fn tools() -> Vec<BetaTool> {
    use serde_json::json;
    let file = json!({ "type": "string", "description": "Path relative to the scene folder" });
    vec![
        tool(
            "plan",
            "Show the user your plan as a checklist, and keep it current. Send the whole list every time, each step with its status. Call it first for any request that needs more than a couple of edits, then again whenever a step starts or is done (in the same turn as that step's tool calls).",
            json!({ "type": "object", "properties": { "steps": { "type": "array", "minItems": 1, "maxItems": 10, "items": { "type": "object", "properties": {
                "title": { "type": "string", "description": "A short step the user understands, e.g. \"Draw the castle walls and towers\"" },
                "status": { "type": "string", "enum": ["pending", "active", "done"] } }, "required": ["title", "status"], "additionalProperties": false } },
                "assets": { "type": "array", "maxItems": 12, "description": "The files the video uses: existing project assets and files the user should add (3D models, images, music, sounds). Leave out to keep the last list.", "items": { "type": "object", "properties": {
                    "path": { "type": "string", "description": "Path relative to the assets folder; for a file to add, the name the scene will load, e.g. models/castle.glb" },
                    "kind": { "type": "string", "enum": ["model", "image", "video", "audio", "font"] },
                    "purpose": { "type": "string", "description": "What it is for, a few words" },
                    "required": { "type": "boolean", "description": "false when the video works without it" } }, "required": ["path", "kind", "purpose"], "additionalProperties": false } } },
                "required": ["steps"], "additionalProperties": false }),
        ),
        tool(
            "codemap_map",
            "Signatures of every declaration in the given files or folders, with line ranges (`codemap map`).",
            json!({ "type": "object", "properties": { "paths": { "type": "array", "items": file, "minItems": 1 } }, "required": ["paths"], "additionalProperties": false }),
        ),
        tool(
            "codemap_show",
            "The code of one or more declarations in a file (`codemap show`). Name methods as Class.method.",
            json!({ "type": "object", "properties": { "file": file, "symbols": { "type": "array", "items": { "type": "string" }, "minItems": 1 } }, "required": ["file", "symbols"], "additionalProperties": false }),
        ),
        tool(
            "codemap_find",
            "Where a name is declared and every line that references it (`codemap find`).",
            json!({ "type": "object", "properties": { "name": { "type": "string" }, "dir": { "type": "string", "description": "Folder relative to the scene folder; default the scene folder" } }, "required": ["name"], "additionalProperties": false }),
        ),
        tool(
            "edit_code",
            "Change part of a code file: replace `old`, an exact snippet that occurs once in the file (a few lines, enough to be unique), with `new`. Prefer this to codemap_replace for any change smaller than the whole declaration. Refuses an edit that breaks the file's syntax. Reloads the scene and reports whether it still loads.",
            json!({ "type": "object", "properties": { "file": file, "old": { "type": "string", "description": "Exact text from the file, as codemap_show printed it" }, "new": { "type": "string" } }, "required": ["file", "old", "new"], "additionalProperties": false }),
        ),
        tool(
            "codemap_replace",
            "Replace one whole declaration with new code (`codemap replace`). The code must be the complete declaration. Refuses code that breaks the file's syntax.",
            json!({ "type": "object", "properties": { "file": file, "symbol": { "type": "string" }, "code": { "type": "string" } }, "required": ["file", "symbol", "code"], "additionalProperties": false }),
        ),
        tool(
            "codemap_add",
            "Insert new code after a declaration, keeping indentation (`codemap add --after`). Refuses code that breaks the file's syntax.",
            json!({ "type": "object", "properties": { "file": file, "after": { "type": "string", "description": "The declaration to insert after" }, "code": { "type": "string" } }, "required": ["file", "after", "code"], "additionalProperties": false }),
        ),
        tool(
            "write_file",
            "Write a whole file. Only for a new file, or a file codemap cannot parse (such as .json). Existing code files must be edited with codemap_replace / codemap_add.",
            json!({ "type": "object", "properties": { "path": file, "content": { "type": "string" } }, "required": ["path", "content"], "additionalProperties": false }),
        ),
        tool(
            "read_file",
            "Read a file codemap cannot parse (such as a .json spec or a text asset). Code files must be read with codemap_show.",
            json!({ "type": "object", "properties": { "path": file }, "required": ["path"], "additionalProperties": false }),
        ),
        tool(
            "check_scene",
            "Reload the scene in the studio. Returns its size, fps and frame count, or the error that stops it from loading.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
        tool(
            "view_frames",
            "Look at several frames at once, left to right in one image, to judge motion, timing and transitions (not just one still). Give 2-9 frame numbers or times in seconds.",
            json!({ "type": "object", "properties": { "frames": { "type": "array", "items": { "type": "integer", "minimum": 0 }, "maxItems": 9 }, "seconds": { "type": "array", "items": { "type": "number", "minimum": 0 }, "maxItems": 9 } }, "additionalProperties": false }),
        ),
        tool(
            "lint_scene",
            "Check the layout across the video: text cut off by the frame edge, text under the TikTok/Reels/Shorts buttons and caption area, and texts overlapping each other. Run it after building or changing text.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
        tool(
            "view_frame",
            "Render one frame of the loaded scene and look at it. Give a frame number or a time in seconds.",
            json!({ "type": "object", "properties": { "frame": { "type": "integer", "minimum": 0 }, "seconds": { "type": "number", "minimum": 0 } }, "additionalProperties": false }),
        ),
    ]
}

enum Output {
    Text(String),
    Image(Vec<u8>, String),
}

fn str_arg<'a>(input: &'a serde_json::Value, key: &str) -> Result<&'a str> {
    input[key].as_str().with_context(|| format!("missing `{key}`"))
}

fn exec_tool(host: &dyn Host, name: &str, input: &serde_json::Value) -> Result<Output> {
    let scene = host.scene_path();
    let dir = scene.parent().map(Path::to_path_buf).unwrap_or_default();
    let roots = host.roots();
    let path = |p: &str| inside(&dir, &roots, p);
    let text = match name {
        "codemap_map" => {
            let paths: Vec<String> = input["paths"].as_array().context("missing `paths`")?.iter().filter_map(|v| v.as_str()).map(String::from).collect();
            let mut args = vec!["map".to_string()];
            for p in &paths {
                args.push(rel_arg(&dir, &path(p)?));
            }
            codemap(&args.iter().map(String::as_str).collect::<Vec<_>>(), None, &dir)?
        }
        "codemap_show" => {
            let file = rel_arg(&dir, &path(str_arg(input, "file")?)?);
            let symbols = input["symbols"].as_array().context("missing `symbols`")?;
            let mut out = vec![];
            for s in symbols.iter().filter_map(|v| v.as_str()) {
                out.push(codemap(&["show", &file, s], None, &dir).unwrap_or_else(|e| format!("{s}: {e:#}")));
            }
            out.join("\n\n")
        }
        "codemap_find" => {
            let d = match input["dir"].as_str() {
                Some(d) => rel_arg(&dir, &path(d)?),
                None => ".".into(),
            };
            codemap(&["find", str_arg(input, "name")?, &d], None, &dir)?
        }
        "edit_code" => {
            let p = path(str_arg(input, "file")?)?;
            edit_snippet(&p, str_arg(input, "old")?, str_arg(input, "new")?)?
        }
        "codemap_replace" => {
            let file = rel_arg(&dir, &path(str_arg(input, "file")?)?);
            let out = codemap(&["replace", &file, str_arg(input, "symbol")?], Some(str_arg(input, "code")?), &dir)?;
            if out.trim().is_empty() { "replaced".into() } else { out }
        }
        "codemap_add" => {
            let file = rel_arg(&dir, &path(str_arg(input, "file")?)?);
            let out = codemap(&["add", &file, "--after", str_arg(input, "after")?], Some(str_arg(input, "code")?), &dir)?;
            if out.trim().is_empty() { "added".into() } else { out }
        }
        "write_file" => {
            let p = path(str_arg(input, "path")?)?;
            if p.is_file() && is_code(&p) {
                bail!("{} already exists and is code: edit it with codemap_replace or codemap_add", p.display());
            }
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let content = str_arg(input, "content")?;
            std::fs::write(&p, content).with_context(|| format!("write {}", p.display()))?;
            format!("wrote {} ({} bytes)", p.display(), content.len())
        }
        "read_file" => {
            let p = path(str_arg(input, "path")?)?;
            if is_code(&p) {
                bail!("{} is code: read it with codemap_map and codemap_show", p.display());
            }
            std::fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?
        }
        "check_scene" => host.check()?,
        "view_frames" => {
            let meta = host.meta();
            let frames = meta["frames"].as_u64().context("the scene has not loaded; call check_scene")? as usize;
            let fps = meta["fps"].as_f64().unwrap_or(30.0);
            let mut list: Vec<usize> = match (input["frames"].as_array(), input["seconds"].as_array()) {
                (Some(a), _) if !a.is_empty() => a.iter().filter_map(|v| v.as_u64()).map(|f| f as usize).collect(),
                (_, Some(a)) if !a.is_empty() => a.iter().filter_map(|v| v.as_f64()).map(|s| (s * fps).round() as usize).collect(),
                _ => (0..6).map(|i| i * frames.saturating_sub(1) / 5).collect(),
            };
            list.truncate(9);
            list.iter_mut().for_each(|f| *f = (*f).min(frames.saturating_sub(1)));
            let jpeg = host.contact_sheet(&list, SHEET_HEIGHT)?;
            let names: Vec<String> = list.iter().map(|f| format!("{f} ({:.2} s)", *f as f64 / fps)).collect();
            return Ok(Output::Image(jpeg, format!("frames left to right: {}", names.join(", "))));
        }
        "lint_scene" => {
            let meta = host.meta();
            let frames = meta["frames"].as_u64().context("the scene has not loaded; call check_scene")? as usize;
            let fps = meta["fps"].as_f64().unwrap_or(30.0).max(1.0);
            // Every half second.
            let step = ((fps / 2.0) as usize).max(1);
            let list: Vec<usize> = (0..frames).step_by(step).collect();
            let found = host.lint(&list)?;
            if found.is_empty() {
                "No layout problems found.".into()
            } else {
                found.join("\n")
            }
        }
        "view_frame" => {
            let meta = host.meta();
            let frames = meta["frames"].as_u64().context("the scene has not loaded; call check_scene")? as usize;
            let fps = meta["fps"].as_f64().unwrap_or(30.0);
            let f = match (input["frame"].as_u64(), input["seconds"].as_f64()) {
                (Some(f), _) => f as usize,
                (None, Some(s)) => (s * fps).round() as usize,
                _ => 0,
            }
            .min(frames.saturating_sub(1));
            let jpeg = host.frame_jpeg(f, VIEW_HEIGHT)?;
            return Ok(Output::Image(jpeg, format!("frame {f} of {frames} ({:.2} s)", f as f64 / fps)));
        }
        other => bail!("unknown tool {other}"),
    };
    Ok(Output::Text(text))
}

/// Replace the one occurrence of `old` in the file with `new`; keep the file's line endings.
/// JavaScript files are syntax-checked with `node --check` and restored if the edit breaks them.
fn edit_snippet(p: &Path, old: &str, new: &str) -> Result<String> {
    let text = std::fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?;
    let crlf = text.contains("\r\n");
    let (old, new) = if crlf {
        (old.replace("\r\n", "\n").replace('\n', "\r\n"), new.replace("\r\n", "\n").replace('\n', "\r\n"))
    } else {
        (old.to_string(), new.to_string())
    };
    if old.is_empty() {
        bail!("`old` is empty: give the exact snippet to replace");
    }
    match text.matches(&old).count() {
        0 => bail!("`old` was not found in {}: copy it exactly from codemap_show (spaces and line breaks included)", p.display()),
        1 => {}
        n => bail!("`old` occurs {n} times in {}: include more surrounding lines so it is unique", p.display()),
    }
    let edited = text.replacen(&old, &new, 1);
    std::fs::write(p, &edited).with_context(|| format!("write {}", p.display()))?;
    if let Err(e) = js_syntax(p) {
        std::fs::write(p, &text).ok();
        return Err(e.context("the edit was not applied"));
    }
    let line = text[..text.find(&old).unwrap_or(0)].lines().count() + 1;
    Ok(format!("edited {} at line {line} ({} → {} lines)", p.display(), old.lines().count(), new.lines().count()))
}

/// `node --check` for plain JavaScript files; other files pass.
fn js_syntax(p: &Path) -> Result<()> {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if !["js", "mjs", "cjs"].contains(&ext.as_str()) {
        return Ok(());
    }
    let out = match Command::new("node").arg("--check").arg(p).output() {
        Ok(o) => o,
        Err(_) => return Ok(()), // No node: the scene reload reports the error instead.
    };
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    bail!("syntax error: {}", first_lines(err.trim(), 8))
}

fn is_code(p: &Path) -> bool {
    p.extension().map(|e| CODE_EXTS.contains(&e.to_string_lossy().to_lowercase().as_str())).unwrap_or(false)
}

/// Resolve `p` against the scene folder and refuse anything outside the allowed roots.
fn inside(dir: &Path, roots: &[PathBuf], p: &str) -> Result<PathBuf> {
    let joined = dir.join(p);
    let mut clean = PathBuf::new();
    for c in joined.components() {
        match c {
            std::path::Component::ParentDir => {
                clean.pop();
            }
            std::path::Component::CurDir => {}
            c => clean.push(c),
        }
    }
    if !roots.iter().any(|r| clean.starts_with(r)) {
        bail!("{p} is outside the project folder");
    }
    Ok(clean)
}

/// A path codemap gets as an argument: relative to the scene folder when inside it.
fn rel_arg(dir: &Path, p: &Path) -> String {
    p.strip_prefix(dir).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| p.display().to_string())
}

fn codemap_bin() -> String {
    std::env::var("CODEMAP").unwrap_or_else(|_| "codemap".into())
}

/// Run codemap in `cwd`, with `stdin` as the code for add/replace. Stdout, or the error it printed.
fn codemap(args: &[&str], stdin: Option<&str>, cwd: &Path) -> Result<String> {
    let mut child = Command::new(codemap_bin())
        .args(args)
        .current_dir(cwd)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("run codemap")?;
    if let Some(code) = stdin {
        child.stdin.take().expect("piped stdin").write_all(code.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("{}", format!("{stderr}\n{stdout}").trim());
    }
    Ok(stdout)
}

fn clip(mut s: String) -> String {
    if s.len() > MAX_TOOL_OUTPUT {
        let mut cut = MAX_TOOL_OUTPUT;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("\n… (cut off)");
    }
    s
}

fn first_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let mut out = lines[..lines.len().min(n)].join("\n");
    if lines.len() > n {
        out.push_str(&format!("\n… {} more lines", lines.len() - n));
    }
    out
}

/// One line for the UI's log.
fn describe_call(name: &str, input: &serde_json::Value) -> String {
    let s = |k: &str| input[k].as_str().unwrap_or("").to_string();
    let list = |k: &str| input[k].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    match name {
        "codemap_map" => format!("Reading the outline of {}", list("paths")),
        "codemap_show" => format!("Reading {} in {}", list("symbols"), s("file")),
        "codemap_find" => format!("Finding where {} is used", s("name")),
        "edit_code" => format!("Editing {}", s("file")),
        "codemap_replace" => format!("Rewriting {} in {}", s("symbol"), s("file")),
        "codemap_add" => format!("Adding code after {} in {}", s("after"), s("file")),
        "view_frames" => "Looking at several frames".into(),
        "lint_scene" => "Checking the layout".into(),
        "write_file" => format!("Writing {}", s("path")),
        "read_file" => format!("Reading {}", s("path")),
        "check_scene" => "Checking that the scene loads".into(),
        "view_frame" => match (input["frame"].as_u64(), input["seconds"].as_f64()) {
            (Some(f), _) => format!("Looking at frame {f}"),
            (None, Some(t)) => format!("Looking at {t:.2} s"),
            _ => "Looking at frame 0".into(),
        },
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_paths_inside_roots() {
        let root = PathBuf::from("/p");
        let dir = root.join("scenes");
        assert_eq!(inside(&dir, &[root.clone()], "a.mjs").unwrap(), dir.join("a.mjs"));
        assert_eq!(inside(&dir, &[root.clone()], "../lib/x.mjs").unwrap(), root.join("lib").join("x.mjs"));
        assert!(inside(&dir, &[root.clone()], "../../etc/passwd").is_err());
    }

    #[test]
    fn code_files_go_through_codemap() {
        assert!(is_code(Path::new("a.mjs")));
        assert!(is_code(Path::new("b.TS")));
        assert!(!is_code(Path::new("c.json")));
    }

    #[test]
    fn tool_schemas_are_valid() {
        assert_eq!(tools().len(), 13);
    }

    fn temp(name: &str, text: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gr-edit-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join(name);
        std::fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn edit_snippet_replaces_one_unique_match() {
        let p = temp("a.mjs", "const a = 1;\nconst b = 2;\n");
        edit_snippet(&p, "const b = 2;", "const b = 3;").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "const a = 1;\nconst b = 3;\n");
        assert!(edit_snippet(&p, "const c", "x").unwrap_err().to_string().contains("not found"));
        assert!(edit_snippet(&p, "const", "x").unwrap_err().to_string().contains("2 times"));
    }

    #[test]
    fn edit_snippet_keeps_crlf() {
        let p = temp("b.mjs", "function f() {\r\n  return 1;\r\n}\r\n");
        edit_snippet(&p, "{\n  return 1;", "{\n  return 2;").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "function f() {\r\n  return 2;\r\n}\r\n");
    }

    #[test]
    fn edit_snippet_restores_a_syntax_error() {
        if Command::new("node").arg("--version").output().is_err() {
            return;
        }
        let p = temp("c.mjs", "export const a = [1, 2];\n");
        let e = edit_snippet(&p, "[1, 2]", "[1, 2").unwrap_err();
        assert!(format!("{e:#}").contains("syntax error"), "{e:#}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "export const a = [1, 2];\n");
    }
}
