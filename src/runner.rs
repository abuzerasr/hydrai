//! `hydrai runner`: Claude Code, Codex and Gemini CLI behind an OpenAI-style
//! API, so an AI subscription can be one of Hydrai's heads.
//!
//! It runs as its own small service next to Hydrai (the CLIs need Node.js,
//! which the main image doesn't have), protected by its own token, with a
//! cap on how many CLIs run at once. Hydrai adds it as an OpenAI provider.
//!
//! Tools: the CLIs have no function calling of their own here, so when an app
//! sends `tools` the runner lists them in the instructions and asks for a
//! small JSON reply, then turns that into normal OpenAI `tool_calls`. Agents
//! (Hermes, Matrix, OpenCode…) can then use a subscription with their tools.
//!
//! Model names: `claude`, `claude:opus`, `codex`, `codex:gpt-5`, `gemini`,
//! `gemini:gemini-2.5-pro` — the part after `:` goes to the CLI's model flag.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::crypto;
use crate::formats::{self, AnthropicToOpenaiStream};

#[derive(Clone, Debug)]
pub struct RunnerConfig {
    pub token: String,
    pub bind: String,
    pub port: u16,
    pub max_parallel: usize,
    pub timeout: Duration,
    pub claude: String,
    pub codex: String,
    pub gemini: String,
}

impl RunnerConfig {
    pub fn from_env() -> Result<Self> {
        let get = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        let token = std::env::var("HYDRAI_RUNNER_TOKEN").context("HYDRAI_RUNNER_TOKEN is required")?;
        if token.len() < 24 {
            bail!("HYDRAI_RUNNER_TOKEN must be at least 24 characters");
        }
        Ok(RunnerConfig {
            token,
            bind: get("HYDRAI_RUNNER_BIND", "0.0.0.0"),
            port: get("HYDRAI_RUNNER_PORT", "7734").parse().context("HYDRAI_RUNNER_PORT")?,
            max_parallel: get("HYDRAI_RUNNER_MAX", "2").parse::<usize>().context("HYDRAI_RUNNER_MAX")?.max(1),
            timeout: Duration::from_secs(
                get("HYDRAI_RUNNER_TIMEOUT_SECS", "600")
                    .parse()
                    .context("HYDRAI_RUNNER_TIMEOUT_SECS")?,
            ),
            claude: get("HYDRAI_RUNNER_CLAUDE", "claude"),
            codex: get("HYDRAI_RUNNER_CODEX", "codex"),
            gemini: get("HYDRAI_RUNNER_GEMINI", "gemini"),
        })
    }
}

#[derive(Clone)]
struct Runner {
    cfg: Arc<RunnerConfig>,
    slots: Arc<Semaphore>,
    logins: crate::runner_login::Logins,
}

pub fn router(cfg: RunnerConfig) -> Router {
    let slots = Arc::new(Semaphore::new(cfg.max_parallel));
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat))
        .route("/status", get(status))
        .route("/usage", get(usage))
        .route("/code/{tool}", post(code))
        .route("/login/{cli}", post(login_start))
        .route("/login/{cli}/code", post(login_code))
        .with_state(Runner {
            cfg: Arc::new(cfg),
            slots,
            logins: Default::default(),
        })
}

pub async fn serve() -> Result<()> {
    let cfg = RunnerConfig::from_env()?;
    let addr = format!("{}:{}", cfg.bind, cfg.port);
    let found: Vec<&str> = [("claude", &cfg.claude), ("codex", &cfg.codex), ("gemini", &cfg.gemini)]
        .iter()
        .filter(|(_, bin)| find_binary(bin).is_some())
        .map(|(n, _)| *n)
        .collect();
    tracing::info!(%addr, clis = ?found, parallel = cfg.max_parallel, "hydrai runner is listening");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    axum::serve(listener, router(cfg)).await?;
    Ok(())
}

/// A binary by absolute path, or found on `PATH`.
fn find_binary(bin: &str) -> Option<PathBuf> {
    let p = Path::new(bin);
    if p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|dir| dir.join(bin))
        .find(|c| c.is_file())
}

fn err(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"error": {"message": message.into(), "type": "runner_error", "code": null}})),
    )
        .into_response()
}

fn authorized(r: &Runner, headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| crypto::constant_time_eq(t.trim(), &r.cfg.token))
}

async fn models(State(r): State<Runner>, headers: HeaderMap) -> Response {
    if !authorized(&r, &headers) {
        return err(StatusCode::UNAUTHORIZED, "runner token required");
    }
    let mut ids = Vec::new();
    if find_binary(&r.cfg.claude).is_some() {
        ids.extend(["claude", "claude:opus", "claude:sonnet", "claude:haiku"]);
    }
    let mut named: Vec<String> = Vec::new();
    if find_binary(&r.cfg.codex).is_some() {
        ids.push("codex");
        // Codex keeps the models a ChatGPT plan offers; list them by name.
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        if let Ok(b) = std::fs::read(home.join(".codex/models_cache.json")) {
            named = codex_models(&b).into_iter().map(|m| format!("codex:{m}")).collect();
        }
    }
    ids.extend(named.iter().map(String::as_str));
    if find_binary(&r.cfg.gemini).is_some() {
        ids.extend(["gemini", "gemini:gemini-2.5-pro", "gemini:gemini-2.5-flash"]);
    }
    Json(json!({"object": "list", "data": ids.iter().map(|id| json!({"id": id, "object": "model", "owned_by": "hydrai-runner"})).collect::<Vec<_>>()}))
        .into_response()
}

/// The models Codex offers in its picker (newest first), from its models_cache.json.
pub fn codex_models(cache: &[u8]) -> Vec<String> {
    let v: Value = serde_json::from_slice(cache).unwrap_or(Value::Null);
    let mut ms: Vec<(i64, String)> = v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["visibility"].as_str().map_or(true, |x| x == "list"))
        .filter_map(|m| {
            let slug = m["slug"].as_str()?;
            let ok = !slug.is_empty() && slug.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
            ok.then(|| (m["priority"].as_i64().unwrap_or(i64::MAX), slug.to_string()))
        })
        .collect();
    ms.sort();
    ms.into_iter().map(|(_, s)| s).take(12).collect()
}

/// Where each CLI keeps its sign-in, under the runner's home folder, and the
/// environment variables that sign it in without a file.
const SIGN_INS: [(&str, &str, &[&str]); 3] = [
    (
        "claude",
        ".claude/.credentials.json",
        &["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"],
    ),
    ("codex", ".codex/auth.json", &["OPENAI_API_KEY"]),
    ("gemini", ".gemini/oauth_creds.json", &["GEMINI_API_KEY", "GOOGLE_API_KEY"]),
];

/// Which CLIs are installed and signed in, so Hydrai can show what still
/// needs a sign-in. Never says anything about the sign-in itself.
async fn status(State(r): State<Runner>, headers: HeaderMap) -> Response {
    if !authorized(&r, &headers) {
        return err(StatusCode::UNAUTHORIZED, "runner token required");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let bins = [&r.cfg.claude, &r.cfg.codex, &r.cfg.gemini];
    let clis: Vec<Value> = SIGN_INS
        .iter()
        .zip(bins)
        .map(|((name, file, envs), bin)| {
            let signed_in = home.join(file).is_file() || envs.iter().any(|e| std::env::var(e).is_ok_and(|v| !v.trim().is_empty()));
            json!({"name": name, "installed": find_binary(bin).is_some(), "signed_in": signed_in})
        })
        .collect();
    Json(json!({"clis": clis})).into_response()
}

/// How much of each signed-in plan is used, as the plans' own sites report it.
/// Read with the sign-ins the CLIs saved here; nothing leaves but the numbers.
async fn usage(State(r): State<Runner>, headers: HeaderMap) -> Response {
    if !authorized(&r, &headers) {
        return err(StatusCode::UNAUTHORIZED, "runner token required");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/node".into());
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default();
    let (claude, codex) = tokio::join!(crate::plans::claude_usage(&http, &home), crate::plans::codex_usage(&http, &home));
    Json(json!({"claude": claude, "codex": codex})).into_response()
}

/// Questions about the owner's projects (`code.rs`) and drafts of changes (`drafts.rs`).
async fn code(
    State(r): State<Runner>,
    headers: HeaderMap,
    axum::extract::Path(tool): axum::extract::Path<String>,
    Json(args): Json<Value>,
) -> Response {
    if !authorized(&r, &headers) {
        return err(StatusCode::UNAUTHORIZED, "runner token required");
    }
    let out = crate::workshop::code(&crate::code::folder(), &crate::drafts::folder(), &tool, &args).await;
    match out {
        Ok(text) => Json(json!({"text": text})).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// Start a CLI's sign-in: answers with the link (and Codex's code) to show.
async fn login_start(State(r): State<Runner>, headers: HeaderMap, axum::extract::Path(cli): axum::extract::Path<String>) -> Response {
    if !authorized(&r, &headers) {
        return err(StatusCode::UNAUTHORIZED, "runner token required");
    }
    let bin = match cli.as_str() {
        "claude" => &r.cfg.claude,
        "codex" => &r.cfg.codex,
        "gemini" => &r.cfg.gemini,
        _ => return err(StatusCode::BAD_REQUEST, "only claude, codex and gemini sign in from the dashboard"),
    };
    match r.logins.start(&cli, bin).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

/// Type the code the browser showed into Claude's or Gemini's sign-in.
async fn login_code(
    State(r): State<Runner>,
    headers: HeaderMap,
    axum::extract::Path(cli): axum::extract::Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if !authorized(&r, &headers) {
        return err(StatusCode::UNAUTHORIZED, "runner token required");
    }
    match r.logins.finish(&cli, body["code"].as_str().unwrap_or("")).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// Which CLI, and which model to pass it.
#[derive(Debug, PartialEq)]
enum Cli {
    Claude(Option<String>),
    Codex(Option<String>),
    Gemini(Option<String>),
}

fn parse_model(model: &str) -> Option<Cli> {
    let (cli, m) = match model.split_once(':') {
        Some((c, m)) => (c, Some(m.to_string()).filter(|m| !m.is_empty())),
        None => (model, None),
    };
    // The part after ":" becomes a CLI argument: never let it look like a flag.
    if let Some(m) = &m {
        let safe = !m.starts_with('-') && m.len() <= 64 && m.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        if !safe {
            return None;
        }
    }
    match cli {
        "claude" | "claude-code" => Some(Cli::Claude(m)),
        "codex" => Some(Cli::Codex(m)),
        "gemini" => Some(Cli::Gemini(m)),
        _ => None,
    }
}

fn estimate_tokens(text: &str) -> i64 {
    (text.chars().count() as i64 / 4).max(1)
}

async fn chat(State(r): State<Runner>, headers: HeaderMap, body: Bytes) -> Response {
    if !authorized(&r, &headers) {
        return err(StatusCode::UNAUTHORIZED, "runner token required");
    }
    let Ok(req) = serde_json::from_slice::<Value>(&body) else {
        return err(StatusCode::BAD_REQUEST, "body must be JSON");
    };
    let model = req["model"].as_str().unwrap_or("").to_string();
    let Some(cli) = parse_model(&model) else {
        return err(
            StatusCode::NOT_FOUND,
            format!("unknown model \"{model}\"; use claude, codex or gemini"),
        );
    };
    let messages = req["messages"].as_array().cloned().unwrap_or_default();
    if messages.is_empty() {
        return err(StatusCode::BAD_REQUEST, "messages is empty");
    }
    // A busy runner says 429 quickly, so Hydrai can fall back to another head.
    let permit = match tokio::time::timeout(Duration::from_secs(20), r.slots.clone().acquire_owned()).await {
        Ok(Ok(p)) => p,
        _ => return err(StatusCode::TOO_MANY_REQUESTS, "every runner slot is busy"),
    };
    let stream = req["stream"].as_bool() == Some(true);
    let include_usage = req["stream_options"]["include_usage"].as_bool() == Some(true);
    let (system, prompt) = formats::prompt_of(&messages);

    // Tools: run to the end, then read the reply for tool calls.
    if let Some((rules, names)) = tool_rules(&req) {
        let system = Some(match &system {
            Some(s) => format!("{s}\n\n{rules}"),
            None => format!("{DEFAULT_SYSTEM}\n\n{rules}"),
        });
        let result = tokio::time::timeout(r.cfg.timeout, run_to_end(&r.cfg, &cli, system.as_deref(), &prompt)).await;
        drop(permit);
        let resp = match result {
            Err(_) => return err(StatusCode::GATEWAY_TIMEOUT, "the CLI took too long"),
            Ok(Err(e)) => return err(StatusCode::BAD_GATEWAY, e.to_string()),
            Ok(Ok((text, input, output))) => match parse_tool_calls(&text, &names) {
                Some(calls) => tool_call_response(&model, calls, input, output),
                None => formats::openai_text_response(&model, &text, input, output, "stop"),
            },
        };
        if stream {
            let frames = formats::openai_response_to_chunks(&resp, include_usage);
            let body = futures_util::stream::iter(frames.into_iter().map(|f| Ok::<_, std::io::Error>(Bytes::from(f))));
            return sse_response(Body::from_stream(body));
        }
        return Json(resp).into_response();
    }

    if let (Cli::Claude(m), true) = (&cli, stream) {
        let mut run = match spawn_claude(&r.cfg, m.as_deref(), system.as_deref(), &prompt).await {
            Ok(run) => run,
            Err(e) => return err(StatusCode::BAD_GATEWAY, e.to_string()),
        };
        // Wait for the first real event before saying 200: a CLI that fails at
        // once (logged out, usage limit) then gets a 502 and Hydrai can fall back.
        let deadline = tokio::time::Instant::now() + r.cfg.timeout;
        let Some(out) = run.child.stdout.take() else {
            return err(StatusCode::BAD_GATEWAY, "no output");
        };
        let mut lines = BufReader::new(out).lines();
        let first = loop {
            match tokio::time::timeout_at(deadline, lines.next_line()).await {
                Err(_) => return err(StatusCode::GATEWAY_TIMEOUT, "the CLI took too long"),
                Ok(Ok(Some(l))) => {
                    let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                    match v["type"].as_str() {
                        Some("stream_event") => break v,
                        Some("result") => {
                            let msg = v["result"].as_str().unwrap_or("error");
                            return err(StatusCode::BAD_GATEWAY, format!("claude: {msg}"));
                        }
                        _ => continue,
                    }
                }
                Ok(_) => {
                    let _ = run.child.wait().await;
                    let tail = stderr_tail(&run._dir.0);
                    return err(StatusCode::BAD_GATEWAY, format!("claude stopped without an answer: {tail}"));
                }
            }
        };
        return stream_claude(run, lines, first, model, include_usage, permit, deadline);
    }
    let result = tokio::time::timeout(r.cfg.timeout, run_to_end(&r.cfg, &cli, system.as_deref(), &prompt)).await;
    drop(permit);
    let resp = match result {
        Err(_) => return err(StatusCode::GATEWAY_TIMEOUT, "the CLI took too long"),
        Ok(Err(e)) => return err(StatusCode::BAD_GATEWAY, e.to_string()),
        Ok(Ok((text, input, output))) => formats::openai_text_response(&model, &text, input, output, "stop"),
    };
    if stream {
        let frames = formats::openai_response_to_chunks(&resp, include_usage);
        let body = futures_util::stream::iter(frames.into_iter().map(|f| Ok::<_, std::io::Error>(Bytes::from(f))));
        return sse_response(Body::from_stream(body));
    }
    Json(resp).into_response()
}

fn sse_response(body: Body) -> Response {
    let mut r = Response::new(body);
    r.headers_mut().insert("content-type", "text/event-stream".parse().unwrap());
    r.headers_mut().insert("cache-control", "no-cache".parse().unwrap());
    r
}

struct Run {
    child: tokio::process::Child,
    _dir: TempDir,
}

/// A fresh, empty working folder per run, removed afterwards.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self> {
        let p = std::env::temp_dir().join(format!("hydrai-run-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&p)?;
        Ok(TempDir(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Start a CLI in `dir`. Its stderr goes to a file there (a full pipe would
/// freeze it); stdout is piped only when we read it.
async fn spawn(bin: &str, args: &[String], dir: &Path, stdin_text: &str, read_stdout: bool) -> Result<tokio::process::Child> {
    let path = find_binary(bin).with_context(|| format!("{bin} is not installed in the runner"))?;
    let err = std::fs::File::create(dir.join("stderr.txt"))?;
    let mut child = Command::new(path)
        .args(args)
        .current_dir(dir)
        // Claude Code reports who runs it; unset, `-p` calls itself "sdk-cli".
        // Our own name used ~1.3x less of the 5-hour window (measured 2026-12-12).
        .env("CLAUDE_CODE_ENTRYPOINT", "hydrai")
        .stdin(Stdio::piped())
        .stdout(if read_stdout { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::from(err))
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {bin}"))?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    stdin.write_all(stdin_text.as_bytes()).await?;
    drop(stdin);
    Ok(child)
}

const DEFAULT_SYSTEM: &str = "You are a helpful assistant.";

/// The app's tools as instructions, and their names; `None` when there are none
/// (or the app said `tool_choice: "none"`).
pub fn tool_rules(req: &Value) -> Option<(String, Vec<String>)> {
    let tools: Vec<&Value> = req["tools"]
        .as_array()?
        .iter()
        .filter(|t| t["function"]["name"].as_str().is_some_and(|n| !n.is_empty()))
        .collect();
    if tools.is_empty() || req["tool_choice"] == "none" {
        return None;
    }
    let names: Vec<String> = tools.iter().map(|t| t["function"]["name"].as_str().unwrap().to_string()).collect();
    let list: Vec<Value> = tools
        .iter()
        .map(|t| {
            let f = &t["function"];
            json!({"name": f["name"], "description": f["description"], "parameters": f["parameters"]})
        })
        .collect();
    let must = match &req["tool_choice"] {
        Value::String(c) if c == "required" => "\nYou must call at least one tool now.".to_string(),
        Value::Object(o) => o
            .get("function")
            .and_then(|f| f["name"].as_str())
            .map(|n| format!("\nYou must call the tool {n} now."))
            .unwrap_or_default(),
        _ => String::new(),
    };
    // Worded so agentic CLIs (Codex) see the JSON reply as the way to call a
    // tool, not a tool of their own they fail to find, and skip their own search.
    let rules = format!(
        "## Tools (reply format)\n\
You are the brain of an app. The app has the tools listed below; you cannot run them yourself, \
and they are not in your own tool list. To use one, write a reply that contains ONLY this JSON, \
no other text and no code fences:\n\
{{\"tool_calls\": [{{\"name\": \"<tool name>\", \"arguments\": {{...}}}}]}}\n\
The app reads that reply, runs the tool, and sends you the result in the next message. \
You may request several tools at once, with arguments that match their parameters. Never invent tool results.\n\
Do not use any built-in tool of your own (web search, shell, file reading). When a listed tool fits the request, \
request it with the JSON instead of answering from your own knowledge or search. \
When no tool is needed, or the results are in, reply to the user in plain text without JSON.{must}\n\
The app runs on another machine, in its own folder: your own working directory and temp folder mean nothing there. \
Never put a path from your own folder into a tool call; use the paths the app and the user give, or relative paths.\n\n\
Available tools:\n{}",
        serde_json::to_string(&list).unwrap_or_default()
    );
    Some((rules, names))
}

/// Read a reply for tool calls: `(name, arguments as a JSON string)`. Plain text,
/// broken JSON or unknown tool names give `None`, and the reply stays text.
pub fn parse_tool_calls(text: &str, names: &[String]) -> Option<Vec<(String, String)>> {
    let t = text.trim();
    let t = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```"))
        .map(|x| x.trim_end().trim_end_matches("```").trim())
        .unwrap_or(t);
    let start = t.find('{')?;
    let end = t.rfind('}')?;
    if end <= start || !t[..start].trim().is_empty() {
        return None;
    }
    let v: Value = serde_json::from_str(&t[start..=end]).ok()?;
    let calls: Vec<(String, String)> = v["tool_calls"]
        .as_array()?
        .iter()
        .filter_map(|c| {
            let name = c["name"].as_str().or_else(|| c["function"]["name"].as_str())?;
            if !names.iter().any(|n| n == name) {
                return None;
            }
            let args = match c.get("arguments").or_else(|| c["function"].get("arguments")) {
                Some(Value::String(s)) => s.clone(),
                Some(a @ Value::Object(_)) => a.to_string(),
                _ => "{}".to_string(),
            };
            Some((name.to_string(), args))
        })
        .collect();
    (!calls.is_empty()).then_some(calls)
}

fn tool_call_response(model: &str, calls: Vec<(String, String)>, input: i64, output: i64) -> Value {
    let calls: Vec<Value> = calls
        .into_iter()
        .map(|(name, args)| {
            json!({"id": format!("call_{}", &uuid::Uuid::new_v4().simple().to_string()[..24]), "type": "function",
                   "function": {"name": name, "arguments": args}})
        })
        .collect();
    let mut resp = formats::openai_text_response(model, "", input, output, "tool_calls");
    resp["choices"][0]["message"] = json!({"role": "assistant", "content": null, "tool_calls": calls});
    resp
}

fn claude_args(model: Option<&str>, system: Option<&str>) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--tools",
        "",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--setting-sources",
        "",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // Always replace Claude Code's own long coding prompt: it costs ~4k tokens of
    // subscription usage per call and is about a coding tool this run doesn't have.
    a.extend(["--system-prompt".into(), system.unwrap_or(DEFAULT_SYSTEM).into()]);
    if let Some(m) = model {
        a.extend(["--model".into(), m.into()]);
    }
    a
}

async fn spawn_claude(cfg: &RunnerConfig, model: Option<&str>, system: Option<&str>, prompt: &str) -> Result<Run> {
    let dir = TempDir::new()?;
    let child = spawn(&cfg.claude, &claude_args(model, system), &dir.0, prompt, true).await?;
    Ok(Run { child, _dir: dir })
}

fn stderr_tail(dir: &Path) -> String {
    let s = std::fs::read_to_string(dir.join("stderr.txt")).unwrap_or_default();
    let s = s.trim();
    s.chars().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect()
}

/// Run a CLI to the end: (answer, input tokens, output tokens).
async fn run_to_end(cfg: &RunnerConfig, cli: &Cli, system: Option<&str>, prompt: &str) -> Result<(String, i64, i64)> {
    match cli {
        Cli::Claude(m) => {
            let mut run = spawn_claude(cfg, m.as_deref(), system, prompt).await?;
            let out = run.child.stdout.take().context("no stdout")?;
            let mut lines = BufReader::new(out).lines();
            let mut result: Option<Value> = None;
            while let Some(line) = lines.next_line().await? {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if v["type"] == "result" {
                        result = Some(v);
                    }
                }
            }
            let status = run.child.wait().await?;
            let Some(v) = result else {
                bail!("claude stopped without an answer ({status}): {}", stderr_tail(&run._dir.0));
            };
            if v["is_error"].as_bool() == Some(true) {
                bail!("claude: {}", v["result"].as_str().unwrap_or("error"));
            }
            let text = v["result"].as_str().unwrap_or("").to_string();
            let u = &v["usage"];
            let input = formats::usage_input_anthropic(u);
            Ok((
                text.clone(),
                input,
                u["output_tokens"].as_i64().unwrap_or_else(|| estimate_tokens(&text)),
            ))
        }
        Cli::Codex(m) => {
            let dir = TempDir::new()?;
            let answer = dir.0.join("answer.txt");
            let mut args: Vec<String> = [
                "exec",
                "--skip-git-repo-check",
                "--ephemeral",
                "-s",
                "read-only",
                "--color",
                "never",
                "-o",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect();
            args.push(answer.display().to_string());
            if let Some(m) = m {
                args.extend(["-m".into(), m.clone()]);
            }
            args.push("-".into());
            let full = match system {
                Some(s) => format!("{s}\n\n{prompt}"),
                None => prompt.to_string(),
            };
            let mut child = spawn(&cfg.codex, &args, &dir.0, &full, false).await?;
            let status = child.wait().await?;
            let text = std::fs::read_to_string(&answer).unwrap_or_default();
            if text.trim().is_empty() {
                bail!("codex stopped without an answer ({status}): {}", stderr_tail(&dir.0));
            }
            Ok((text.trim().to_string(), estimate_tokens(&full), estimate_tokens(&text)))
        }
        Cli::Gemini(m) => {
            let dir = TempDir::new()?;
            let full = match system {
                Some(s) => format!("{s}\n\n{prompt}"),
                None => prompt.to_string(),
            };
            // The prompt goes in on stdin (no size limit, not visible in `ps`);
            // Gemini adds -p's text after it.
            let mut args = vec!["-p".to_string(), "Answer the request above.".to_string()];
            if let Some(m) = m {
                args.extend(["-m".into(), m.clone()]);
            }
            let mut child = spawn(&cfg.gemini, &args, &dir.0, &full, true).await?;
            let mut text = String::new();
            if let Some(mut o) = child.stdout.take() {
                tokio::io::AsyncReadExt::read_to_string(&mut o, &mut text).await?;
            }
            let status = child.wait().await?;
            if !status.success() || text.trim().is_empty() {
                bail!("gemini stopped without an answer ({status}): {}", stderr_tail(&dir.0));
            }
            Ok((text.trim().to_string(), estimate_tokens(&full), estimate_tokens(&text)))
        }
    }
}

/// Claude Code's stream events are Anthropic events, so Hydrai's own
/// translator turns them into OpenAI chunks as they arrive.
fn stream_claude(
    mut run: Run,
    mut lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    first: Value,
    model: String,
    include_usage: bool,
    permit: OwnedSemaphorePermit,
    deadline: tokio::time::Instant,
) -> Response {
    let body = async_stream::stream! {
        let _permit = permit;
        let mut tx = AnthropicToOpenaiStream::new(&model, include_usage);
        let ev = &first["event"];
        for f in tx.on_event(ev["type"].as_str(), &ev.to_string()) {
            yield Ok::<Bytes, std::io::Error>(Bytes::from(f));
        }
        let mut failed: Option<String> = None;
        loop {
            let line = match tokio::time::timeout_at(deadline, lines.next_line()).await {
                Err(_) => { failed = Some("the CLI took too long".into()); break; }
                Ok(Ok(Some(l))) => l,
                Ok(Ok(None)) => break,
                Ok(Err(e)) => { failed = Some(e.to_string()); break; }
            };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            match v["type"].as_str() {
                Some("stream_event") => {
                    let ev = &v["event"];
                    for f in tx.on_event(ev["type"].as_str(), &ev.to_string()) {
                        yield Ok::<Bytes, std::io::Error>(Bytes::from(f));
                    }
                }
                Some("result") if v["is_error"].as_bool() == Some(true) => {
                    failed = Some(format!("claude: {}", v["result"].as_str().unwrap_or("error")));
                    break;
                }
                _ => {}
            }
        }
        if failed.is_none() {
            let _ = run.child.wait().await;
        }
        let tail = match failed {
            Some(msg) => tx.error(&msg),
            None => tx.finish(),
        };
        for f in tail {
            yield Ok(Bytes::from(f));
        }
    };
    sse_response(Body::from_stream(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_models_come_from_its_cache_in_picker_order() {
        let cache = br#"{"models":[
            {"slug":"gpt-b","priority":2,"visibility":"list"},
            {"slug":"hidden","priority":0,"visibility":"hide"},
            {"slug":"gpt-a","priority":1,"visibility":"list"},
            {"slug":"bad slug","priority":3,"visibility":"list"}]}"#;
        assert_eq!(codex_models(cache), vec!["gpt-a", "gpt-b"]);
        assert!(codex_models(b"not json").is_empty());
    }

    #[test]
    fn model_names_pick_the_cli() {
        assert_eq!(parse_model("claude"), Some(Cli::Claude(None)));
        assert_eq!(parse_model("claude:opus"), Some(Cli::Claude(Some("opus".into()))));
        assert_eq!(parse_model("codex:gpt-5"), Some(Cli::Codex(Some("gpt-5".into()))));
        assert_eq!(parse_model("gemini"), Some(Cli::Gemini(None)));
        assert_eq!(parse_model("gpt-4"), None);
        assert_eq!(parse_model("gemini:--yolo"), None, "a model name can't smuggle in a flag");
        assert_eq!(parse_model("codex:a b"), None);
    }

    #[test]
    fn one_question_stays_as_is_and_chats_become_a_transcript() {
        let (s, p) = formats::prompt_of(&[
            json!({"role": "system", "content": "Be brief."}),
            json!({"role": "user", "content": "Hi"}),
        ]);
        assert_eq!((s.as_deref(), p.as_str()), (Some("Be brief."), "Hi"));
        let (_, p) = formats::prompt_of(&[
            json!({"role": "user", "content": "Hi"}),
            json!({"role": "assistant", "content": "Hello"}),
            json!({"role": "user", "content": [{"type": "text", "text": "And?"}]}),
        ]);
        assert!(p.contains("User: Hi") && p.contains("Assistant: Hello") && p.ends_with("Reply to the last User message."));
    }

    #[test]
    fn app_tools_become_instructions_and_replies_become_tool_calls() {
        let req = json!({"tools": [{"type": "function", "function": {"name": "get_weather", "description": "Weather",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}}}]});
        let (rules, names) = tool_rules(&req).unwrap();
        assert!(rules.contains("get_weather") && rules.contains("tool_calls"));
        assert_eq!(names, vec!["get_weather"]);
        assert!(tool_rules(&json!({"tools": []})).is_none());
        assert!(tool_rules(&json!({"tools": req["tools"], "tool_choice": "none"})).is_none());
        let (rules, _) = tool_rules(&json!({"tools": req["tools"], "tool_choice": "required"})).unwrap();
        assert!(rules.contains("must call"));

        let calls = parse_tool_calls(
            r#"{"tool_calls": [{"name": "get_weather", "arguments": {"city": "Baku"}}]}"#,
            &names,
        )
        .unwrap();
        assert_eq!(calls, vec![("get_weather".to_string(), r#"{"city":"Baku"}"#.to_string())]);
        // Code fences are fine; plain text, prose before the JSON and unknown tools are not calls.
        assert!(parse_tool_calls(
            "```json\n{\"tool_calls\": [{\"name\": \"get_weather\", \"arguments\": {}}]}\n```",
            &names
        )
        .is_some());
        assert!(parse_tool_calls("It is sunny in Baku.", &names).is_none());
        assert!(parse_tool_calls(r#"Sure: {"tool_calls": [{"name": "get_weather", "arguments": {}}]}"#, &names).is_none());
        assert!(parse_tool_calls(r#"{"tool_calls": [{"name": "rm_rf", "arguments": {}}]}"#, &names).is_none());
        assert!(parse_tool_calls(r#"{"tool_calls": [{"name": "get_weather""#, &names).is_none());

        let r = tool_call_response("claude", calls, 10, 5);
        assert_eq!(r["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(r["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "get_weather");
    }

    #[test]
    fn claude_runs_without_its_own_tools_settings_or_saved_sessions() {
        let a = claude_args(Some("haiku"), Some("sys"));
        let pos = a.iter().position(|x| x == "--tools").unwrap();
        assert_eq!(a[pos + 1], "");
        assert!(a.contains(&"--no-session-persistence".to_string()));
        assert!(a.contains(&"--strict-mcp-config".to_string()));
        assert!(a.windows(2).any(|w| w[0] == "--model" && w[1] == "haiku"));
    }
}
