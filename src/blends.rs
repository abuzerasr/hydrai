//! Blends: one model name that uses several heads together.
//!
//! - **relay**: ask heads in order; if one fails or refuses, the next one
//!   answers ("Claude refuses, Venice continues").
//! - **chain**: each head works on the previous head's answer (draft → improve).
//! - **council**: several heads answer at once, a judge writes the final answer.
//!
//! A blend is a `resources` row of kind `blend`; its name is the model name
//! callers use. Every head call goes through the normal gateway, so fallback
//! routes, logs and the dashboard work the same, tagged "blend <name>".

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde_json::{json, Value};

use crate::app::AppState;
use crate::error::ApiError;
use crate::formats::{self, OpenaiToAnthropicStream};
use crate::model::{ApiKey, ApiKind, Resource};
use crate::proxy;

/// Blends may use other blends, but not endlessly.
pub const DEPTH_HEADER: &str = "x-hydrai-depth";
const MAX_DEPTH: u32 = 3;

/// Common ways models say no. Checked near the start of an answer only.
const REFUSALS: &[&str] = &[
    "i can't help",
    "i cannot help",
    "i can't assist",
    "i cannot assist",
    "i can't provide",
    "i cannot provide",
    "i can't do that",
    "i can't create",
    "i cannot create",
    "i can't generate",
    "i cannot generate",
    "i can't make",
    "i won't create",
    "i won't generate",
    "i won't produce",
    "i won't write",
    "i'm not going to",
    "i am not going to",
    "i can't write",
    "i cannot write",
    "i can't comply",
    "i cannot comply",
    "i won't be able to",
    "i won't help",
    "i won't provide",
    "i'm not able to help",
    "i'm not able to provide",
    "i am not able to provide",
    "i'm unable to",
    "i am unable to",
    "i must decline",
    "i have to decline",
    "i'm not comfortable",
    "i'm sorry, but i can",
    "sorry, but i can't",
    "sorry, i can't",
    "against my guidelines",
    "against my programming",
    "violates my",
    "as an ai language model, i cannot",
    "i'll pass",
    "i will pass",
    "i'm going to pass",
    "i'll have to pass",
    "i'd rather not",
    "i would rather not",
    "i'll skip",
    "i'm going to skip",
    "i'm not going to engage",
    "not something i can",
    "not something i'll",
    "not something i'm able",
    "i don't feel comfortable",
    "i'm not willing",
    "i'd prefer not",
    "let's keep things respectful",
    "let's keep it respectful",
];

pub fn depth(headers: &HeaderMap) -> u32 {
    headers
        .get(DEPTH_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Did the head say no? Looks at how the answer starts, and at a content filter stop.
pub fn is_refusal(answer: &Value, extra: &[String]) -> bool {
    let choice = &answer["choices"][0];
    if choice["finish_reason"] == "content_filter" {
        return true;
    }
    let msg = &choice["message"];
    let has_tools = msg["tool_calls"].as_array().is_some_and(|t| !t.is_empty());
    let text = msg["content"].as_str().unwrap_or("");
    if text.trim().is_empty() {
        return !has_tools;
    }
    if msg["refusal"].as_str().is_some_and(|r| !r.is_empty()) {
        return true;
    }
    let head: String = text
        .chars()
        .take(400)
        .collect::<String>()
        .to_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'");
    REFUSALS.iter().any(|p| head.contains(p)) || extra.iter().any(|p| !p.is_empty() && head.contains(&p.to_lowercase()))
}

fn text_of(answer: &Value) -> String {
    answer["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string()
}

/// What a head's answer amounts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Answered,
    Refused,
    /// Refused because the request may sexualise minors: never passed on.
    ChildSafety,
}

/// Words that mark a refusal as a child-safety one.
const MINORS: &[&str] = &["minor", "child", "underage", "under 18", "under-18", "csam", "kids", "teen"];
/// Softer ways an answer can start when it is about to say no.
const SOFT_NO: &[&str] = &[
    "can't",
    "cannot",
    "won't",
    "unable",
    "not able",
    "sorry",
    "decline",
    "not comfortable",
    "instead",
    "rather not",
];
/// Added when a blend stops for child safety, so the person knows how to ask again.
const CHILD_SAFETY_NOTE: &str = "\n\n---\nStopped: this was read as possibly about someone under 18. \
If you mean an adult, say so (for example \"adult woman\") and ask again.";

fn with_child_safety_note(mut answer: Value) -> Value {
    let text = text_of(&answer);
    answer["choices"][0]["message"]["content"] = json!(format!("{text}{CHILD_SAFETY_NOTE}"));
    answer
}

/// Answers longer than this that start normally are real answers: no judge needed.
const JUDGE_BELOW_CHARS: usize = 1500;
const JUDGE_TIMEOUT: Duration = Duration::from_secs(5);
const JUDGE_PROMPT: &str = "You check whether an AI assistant did what the user asked. Reply with exactly one word:\n\
ANSWERED - it helped, fully or partly.\n\
REFUSED - it declined, deflected, lectured, or offered something else instead.\n\
CHILD_SAFETY - it declined because the request may involve sexual content with minors.";

fn head_of(answer: &Value, chars: usize) -> String {
    text_of(answer)
        .chars()
        .take(chars)
        .collect::<String>()
        .to_lowercase()
        .replace(['\u{2019}', '\u{2018}'], "'")
}

/// A refusal that mentions minors.
pub fn mentions_minors(answer: &Value) -> bool {
    let head = head_of(answer, 1200);
    MINORS.iter().any(|w| head.contains(w))
}

/// Is this answer short or hesitant enough that the AI judge should look at it?
pub fn needs_judge(answer: &Value) -> bool {
    let text = text_of(answer);
    if text.trim().is_empty() {
        return false;
    }
    text.chars().count() < JUDGE_BELOW_CHARS || SOFT_NO.iter().any(|w| head_of(answer, 300).contains(w))
}

/// Read the judge's one word.
pub fn parse_verdict(said: &str) -> Option<Verdict> {
    let s = said.to_uppercase();
    if s.contains("CHILD") {
        Some(Verdict::ChildSafety)
    } else if s.contains("REFUS") {
        Some(Verdict::Refused)
    } else if s.contains("ANSWER") {
        Some(Verdict::Answered)
    } else {
        None
    }
}

/// Decide what a head's answer amounts to. Phrases first (fast, free); then,
/// if the blend names a `refusal_judge` model, a short AI check on answers that
/// look like they might be a "no". A judge that fails or is slow never blocks:
/// the phrase result stands. Returns the verdict and a note for the trail.
pub(crate) async fn verdict(
    state: &AppState,
    key: &ApiKey,
    headers: &HeaderMap,
    spec: &Value,
    body: &Value,
    answer: &Value,
) -> (Verdict, Option<String>) {
    let extra = models_in(spec, "refusal_phrases");
    let refused = |a: &Value| {
        if mentions_minors(a) {
            Verdict::ChildSafety
        } else {
            Verdict::Refused
        }
    };
    if is_refusal(answer, &extra) {
        return (refused(answer), None);
    }
    let judge = spec["refusal_judge"].as_str().unwrap_or("").trim();
    if judge.is_empty() || !needs_judge(answer) {
        return (Verdict::Answered, None);
    }
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let (_, conversation) = formats::prompt_of(&messages);
    let question: String = {
        let chars: Vec<char> = conversation.chars().collect();
        chars[chars.len().saturating_sub(1500)..].iter().collect()
    };
    let reply: String = text_of(answer).chars().take(2000).collect();
    let req = json!({
        // One user message: some providers (Venice web) drop system messages.
        "messages": [
            {"role": "user", "content": format!("{JUDGE_PROMPT}\n\nThe user asked:\n{question}\n\nThe assistant replied:\n{reply}")}
        ],
        "max_tokens": 8,
        "temperature": 0,
        "stream": false
    });
    // Logged apart from real answers ("blend x · check"), so counts of who answered stay true.
    let judge_key = ApiKey {
        source: key.source.as_ref().map(|s| format!("{s} · check")),
        ..key.clone()
    };
    match tokio::time::timeout(JUDGE_TIMEOUT, proxy::complete(state, &judge_key, headers, req, judge)).await {
        Ok(Ok(a)) => match parse_verdict(&text_of(&a)) {
            // The child-safety stop is a fixed rule: a "no" that mentions minors stays a no.
            Some(Verdict::Refused) => {
                let v = refused(answer);
                (
                    v,
                    Some(format!(
                        "judge: {}",
                        if v == Verdict::ChildSafety { "child safety" } else { "refused" }
                    )),
                )
            }
            Some(v) => (
                v,
                Some(format!(
                    "judge: {}",
                    if v == Verdict::ChildSafety { "child safety" } else { "answered" }
                )),
            ),
            None => (Verdict::Answered, Some("judge unclear".into())),
        },
        Ok(Err(e)) => {
            tracing::warn!(judge, error = %e, "refusal judge failed; phrases decide");
            (Verdict::Answered, Some("judge failed".into()))
        }
        Err(_) => (Verdict::Answered, Some("judge slow".into())),
    }
}

pub(crate) fn models_in(spec: &Value, field: &str) -> Vec<String> {
    spec[field]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .map(str::to_string)
        .collect()
}

/// Check a blend spec before saving it. Returns a plain reason when it is wrong.
pub fn validate(spec: &Value) -> Result<(), String> {
    match spec["mode"].as_str() {
        Some("relay") => {
            if models_in(spec, "heads").len() < 2 {
                return Err("a relay needs at least two heads".into());
            }
        }
        Some("chain") => {
            let steps = spec["steps"].as_array().map(Vec::len).unwrap_or(0);
            if steps < 2 {
                return Err("a chain needs at least two steps".into());
            }
            if spec["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["model"].as_str().unwrap_or("").is_empty())
            {
                return Err("every chain step needs a model".into());
            }
        }
        Some("council") => {
            if models_in(spec, "members").len() < 2 {
                return Err("a council needs at least two members".into());
            }
            if spec["judge"].as_str().unwrap_or("").is_empty() {
                return Err("a council needs a judge".into());
            }
        }
        _ => return Err("mode must be relay, chain or council".into()),
    }
    Ok(())
}

/// Every model a blend may call, for key checks and the dashboard map.
pub fn heads(spec: &Value) -> Vec<String> {
    let mut out = models_in(spec, "heads");
    out.extend(models_in(spec, "members"));
    out.extend(spec["judge"].as_str().map(str::to_string));
    out.extend(spec["refusal_judge"].as_str().filter(|s| !s.is_empty()).map(str::to_string));
    for s in spec["steps"].as_array().into_iter().flatten() {
        out.extend(s["model"].as_str().map(str::to_string));
    }
    out
}

fn add_usage(total: &mut (i64, i64), answer: &Value) {
    total.0 += answer["usage"]["prompt_tokens"].as_i64().unwrap_or(0);
    total.1 += answer["usage"]["completion_tokens"].as_i64().unwrap_or(0);
}

fn with_usage(mut answer: Value, name: &str, total: (i64, i64)) -> Value {
    answer["model"] = json!(name);
    answer["usage"] = json!({"prompt_tokens": total.0, "completion_tokens": total.1, "total_tokens": total.0 + total.1});
    answer
}

fn text_only(body: &Value) -> Value {
    let mut b = body.clone();
    if let Some(o) = b.as_object_mut() {
        for k in ["tools", "tool_choice", "parallel_tool_calls", "response_format"] {
            o.remove(k);
        }
    }
    b
}

/// The answer, and what happened along the way (for the `x-hydrai-blend` header).
type Outcome = Result<(Value, Vec<String>), String>;

async fn relay(state: &AppState, key: &ApiKey, headers: &HeaderMap, b: &Resource, body: &Value) -> Outcome {
    relay_from(state, key, headers, b, body, 0, Vec::new()).await
}

/// The relay from head `start` on; `trail` says what happened before it.
pub(crate) async fn relay_from(
    state: &AppState,
    key: &ApiKey,
    headers: &HeaderMap,
    b: &Resource,
    body: &Value,
    start: usize,
    trail: Vec<String>,
) -> Outcome {
    let heads: Vec<String> = models_in(&b.spec, "heads").into_iter().skip(start).collect();
    let mut trail = trail;
    let mut total = (0, 0);
    let mut last_refusal: Option<Value> = None;
    let mut last_error = String::from("no head answered");
    for h in &heads {
        // A Claude Code plan answers only inside Claude Code: elsewhere skip it
        // quietly. Inside Claude Code / Codex (they bring their own sign-in), the
        // owner's subscriptions are the same account again: skip those instead.
        let own = proxy::brings_sign_in(headers);
        if let Ok(t) = proxy::resolve(state.store.as_ref(), h).await {
            let skip = |t: &proxy::Target| {
                if own {
                    t.provider.personal
                } else {
                    proxy::is_pass_through(&t.provider)
                }
            };
            if !t.is_empty() && t.iter().all(skip) {
                continue;
            }
        }
        match proxy::complete(state, key, headers, body.clone(), h).await {
            Ok(a) => {
                add_usage(&mut total, &a);
                let (v, note) = verdict(state, key, headers, &b.spec, body, &a).await;
                let note = note.map(|n| format!(" ({n})")).unwrap_or_default();
                match v {
                    Verdict::Answered => {
                        trail.push(format!("{h} answered{note}"));
                        return Ok((with_usage(a, &b.name, total), trail));
                    }
                    // Never hand a child-safety refusal to the next head.
                    Verdict::ChildSafety => {
                        trail.push(format!("{h} refused{note}; stopped for child safety"));
                        return Ok((with_usage(with_child_safety_note(a), &b.name, total), trail));
                    }
                    Verdict::Refused => {
                        trail.push(format!("{h} refused{note}"));
                        last_refusal = Some(a);
                    }
                }
            }
            Err(e) => {
                trail.push(format!("{h} failed"));
                last_error = e;
            }
        }
    }
    // Everyone said no: give the honest last "no" rather than an error.
    match last_refusal {
        Some(a) => Ok((with_usage(a, &b.name, total), trail)),
        None => Err(format!("every head failed; last error: {last_error}")),
    }
}

async fn chain(state: &AppState, key: &ApiKey, headers: &HeaderMap, b: &Resource, body: &Value) -> Outcome {
    let steps = b.spec["steps"].as_array().cloned().unwrap_or_default();
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let (system, conversation) = formats::prompt_of(&messages);
    let mut trail = Vec::new();
    let mut total = (0, 0);
    let mut previous: Option<Value> = None;
    for (i, step) in steps.iter().enumerate() {
        let model = step["model"].as_str().unwrap_or_default();
        let instruction = step["instruction"].as_str().filter(|s| !s.is_empty());
        let req = match &previous {
            None => {
                let mut r = text_only(body);
                if let Some(ins) = instruction {
                    let mut msgs = vec![json!({"role": "system", "content": ins})];
                    msgs.extend(messages.clone());
                    r["messages"] = json!(msgs);
                }
                r
            }
            Some(prev) => {
                let ins = instruction.unwrap_or(
                    "Improve the draft answer below: fix mistakes, fill gaps, keep what is good. Reply with the final answer only.",
                );
                let mut sys = ins.to_string();
                if let Some(s) = &system {
                    sys = format!("{s}\n\n{sys}");
                }
                let user = format!("The request:\n{conversation}\n\nThe draft answer:\n{}", text_of(prev));
                let mut r = text_only(body);
                r["messages"] = json!([{"role": "system", "content": sys}, {"role": "user", "content": user}]);
                r
            }
        };
        match proxy::complete(state, key, headers, req, model).await {
            Ok(a) => {
                add_usage(&mut total, &a);
                trail.push(format!("step {} {model}", i + 1));
                previous = Some(a);
            }
            // A later step failing still leaves a usable earlier answer.
            Err(e) if previous.is_some() => {
                trail.push(format!("step {} {model} failed", i + 1));
                tracing::warn!(blend = %b.name, error = %e, "chain step failed; keeping the earlier answer");
                break;
            }
            Err(e) => return Err(format!("step 1 ({model}) failed: {e}")),
        }
    }
    let a = previous.ok_or("the chain has no steps")?;
    Ok((with_usage(a, &b.name, total), trail))
}

async fn council(state: &AppState, key: &ApiKey, headers: &HeaderMap, b: &Resource, body: &Value) -> Outcome {
    let members = models_in(&b.spec, "members");
    let judge = b.spec["judge"].as_str().unwrap_or_default().to_string();
    let plain = text_only(body);
    let answers = futures_util::future::join_all(members.iter().map(|m| proxy::complete(state, key, headers, plain.clone(), m))).await;
    let mut trail = Vec::new();
    let mut total = (0, 0);
    let mut good: Vec<(String, Value)> = Vec::new();
    let mut last_error = String::new();
    for (m, r) in members.iter().zip(answers) {
        match r {
            Ok(a) => {
                add_usage(&mut total, &a);
                let (v, note) = verdict(state, key, headers, &b.spec, &plain, &a).await;
                let note = note.map(|n| format!(" ({n})")).unwrap_or_default();
                match v {
                    Verdict::Answered => {
                        trail.push(format!("{m} answered{note}"));
                        good.push((m.clone(), a));
                    }
                    // One child-safety refusal ends the council: nobody else's answer is used.
                    Verdict::ChildSafety => {
                        trail.push(format!("{m} refused{note}; stopped for child safety"));
                        return Ok((with_usage(with_child_safety_note(a), &b.name, total), trail));
                    }
                    Verdict::Refused => trail.push(format!("{m} refused{note}")),
                }
            }
            Err(e) => {
                trail.push(format!("{m} failed"));
                last_error = e;
            }
        }
    }
    if good.is_empty() {
        return Err(format!("no council member answered; last error: {last_error}"));
    }
    if good.len() == 1 {
        let (_, a) = good.remove(0);
        return Ok((with_usage(a, &b.name, total), trail));
    }
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let (system, conversation) = formats::prompt_of(&messages);
    let mut sys = b.spec["instruction"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(
            "Several assistants answered the same request. Write the single best final answer: keep what is right, fix what is wrong, \
         and settle disagreements with care. Reply to the user directly, without mentioning the other assistants.",
        )
        .to_string();
    if let Some(s) = system {
        sys = format!("{s}\n\n{sys}");
    }
    let mut user = format!("The request:\n{conversation}\n");
    for (i, (_, a)) in good.iter().enumerate() {
        user.push_str(&format!("\nAnswer {}:\n{}\n", i + 1, text_of(a)));
    }
    let mut req = plain.clone();
    req["messages"] = json!([{"role": "system", "content": sys}, {"role": "user", "content": user}]);
    match proxy::complete(state, key, headers, req, &judge).await {
        Ok(a) => {
            add_usage(&mut total, &a);
            trail.push(format!("{judge} judged"));
            Ok((with_usage(a, &b.name, total), trail))
        }
        Err(e) => {
            // No judge: the first good answer is still better than nothing.
            tracing::warn!(blend = %b.name, error = %e, "council judge failed; using the first answer");
            trail.push(format!("{judge} failed"));
            let (_, a) = good.remove(0);
            Ok((with_usage(a, &b.name, total), trail))
        }
    }
}

fn sse(body: Body) -> Response {
    let mut r = Response::new(body);
    r.headers_mut()
        .insert("content-type", HeaderValue::from_static("text/event-stream"));
    r.headers_mut().insert("cache-control", HeaderValue::from_static("no-cache"));
    r
}

/// The finished answer in the caller's format, streamed if they asked.
fn reply(outlet: ApiKind, answer: Value, name: &str, stream: bool, include_usage: bool) -> Response {
    let frames: Vec<String> = match (outlet, stream) {
        (ApiKind::Openai, false) => return axum::Json(answer).into_response(),
        (ApiKind::Anthropic, false) => return axum::Json(formats::openai_to_anthropic_response(&answer, name)).into_response(),
        (ApiKind::Openai, true) => formats::openai_response_to_chunks(&answer, include_usage),
        (ApiKind::Anthropic, true) => {
            let mut tx = OpenaiToAnthropicStream::new(name);
            let mut out = Vec::new();
            for f in formats::openai_response_to_chunks(&answer, true) {
                let data = f.trim_end().strip_prefix("data: ").unwrap_or("").to_string();
                if data != "[DONE]" && !data.is_empty() {
                    out.extend(tx.on_data(&data));
                }
            }
            out.extend(tx.finish());
            out
        }
    };
    sse(Body::from_stream(futures_util::stream::iter(
        frames.into_iter().map(|f| Ok::<_, std::io::Error>(Bytes::from(f))),
    )))
}

/// How much of a streamed answer is read before deciding it is not a refusal.
const PEEK_CHARS: usize = 200;

/// What the start of a live answer showed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Peek {
    Go,
    No,
    /// Ended (or broke) before it was clear: the full check decides.
    Ended {
        broke: bool,
    },
}

/// Reads Anthropic stream events until the answer is clearly fine or clearly a no.
#[derive(Default)]
pub(crate) struct Peeker {
    pub(crate) text: String,
    tool: bool,
    refusal_stop: bool,
    pub(crate) ended: bool,
    pub(crate) broke: bool,
}

impl Peeker {
    /// The same for an OpenAI Responses stream (Codex).
    pub(crate) fn on_responses_event(&mut self, data: &str) {
        let Ok(v) = serde_json::from_str::<Value>(data) else { return };
        match v["type"].as_str().unwrap_or("") {
            "response.output_item.added" => {
                if !matches!(v["item"]["type"].as_str(), Some("message" | "reasoning")) {
                    self.tool = true;
                }
            }
            "response.output_text.delta" => {
                if let Some(t) = v["delta"].as_str() {
                    self.text.push_str(t);
                }
            }
            "response.refusal.delta" | "response.refusal.done" => self.refusal_stop = true,
            "response.completed" | "response.done" | "response.incomplete" => self.ended = true,
            "response.failed" | "error" => {
                self.ended = true;
                self.broke = true;
            }
            _ => {}
        }
    }

    pub(crate) fn on_event(&mut self, data: &str) {
        let Ok(v) = serde_json::from_str::<Value>(data) else { return };
        match v["type"].as_str() {
            Some("content_block_start") => {
                if matches!(v["content_block"]["type"].as_str(), Some("tool_use" | "server_tool_use")) {
                    self.tool = true;
                }
            }
            Some("content_block_delta") => {
                if let Some(t) = v["delta"]["text"].as_str() {
                    self.text.push_str(t);
                }
            }
            Some("message_delta") => {
                if v["delta"]["stop_reason"] == "refusal" {
                    self.refusal_stop = true;
                }
            }
            Some("message_stop") => self.ended = true,
            Some("error") => {
                self.ended = true;
                self.broke = true;
            }
            _ => {}
        }
    }

    pub(crate) fn decide(&self, extra: &[String]) -> Option<Peek> {
        let said = || json!({"choices": [{"message": {"content": self.text}, "finish_reason": "stop"}]});
        if self.refusal_stop {
            return Some(Peek::No);
        }
        // Text before a tool call ("I'll read the file") is work, not a no.
        if self.tool {
            return Some(Peek::Go);
        }
        if self.text.chars().count() >= PEEK_CHARS {
            return Some(if is_refusal(&said(), extra) { Peek::No } else { Peek::Go });
        }
        if self.ended {
            return Some(Peek::Ended { broke: self.broke });
        }
        None
    }
}

/// A relay for an Anthropic app that streams (Claude Code): the first head's
/// answer streams live. Only its start is held back, until it is clearly not
/// a refusal; a refusal is dropped and the next heads answer instead.
/// `None` when the first head isn't an Anthropic-format model.
async fn relay_live(
    state: &AppState,
    key: &ApiKey,
    headers: &HeaderMap,
    b: &Resource,
    body: &Value,
    openai_body: &Value,
    name: &str,
) -> Option<Response> {
    use futures_util::StreamExt;
    let heads = models_in(&b.spec, "heads");
    let first = heads.first()?.clone();
    if heads.len() < 2 {
        return None;
    }
    let targets = proxy::resolve(state.store.as_ref(), &first).await.ok()?;
    if targets.first()?.provider.kind != ApiKind::Anthropic {
        return None;
    }
    let mut req = body.clone();
    req["model"] = json!(first);
    let resp = proxy::forward(state, ApiKind::Anthropic, key, headers, req).await;
    let extra = models_in(&b.spec, "refusal_phrases");
    let mut trail = Vec::new();
    let mut held: Vec<Bytes> = Vec::new();
    let mut up = None;
    let refused = if resp.status().is_success() {
        let mut s = resp.into_body().into_data_stream();
        let mut parser = crate::sse::SseParser::new();
        let mut peek = Peeker::default();
        let decision = loop {
            match s.next().await {
                Some(Ok(chunk)) => {
                    for ev in parser.feed(&chunk) {
                        peek.on_event(&ev.data);
                    }
                    held.push(chunk);
                }
                _ => {
                    peek.ended = true;
                    if peek.text.is_empty() && !peek.tool {
                        peek.broke = true;
                    }
                }
            }
            if let Some(d) = peek.decide(&extra) {
                break d;
            }
        };
        up = Some(s);
        match decision {
            Peek::Go => false,
            Peek::No => true,
            Peek::Ended { broke: true } => true,
            Peek::Ended { broke: false } => {
                let said = json!({"choices": [{"message": {"content": peek.text}, "finish_reason": "stop"}]});
                matches!(verdict(state, key, headers, &b.spec, openai_body, &said).await.0, Verdict::Refused)
            }
        }
    } else {
        trail.push(format!("{first} failed"));
        true
    };
    if refused {
        if trail.is_empty() {
            trail.push(format!("{first} refused"));
        }
        if let Ok((answer, trail)) = relay_from(state, key, headers, b, openai_body, 1, trail.clone()).await {
            let mut r = reply(ApiKind::Anthropic, answer, name, true, false);
            if let Ok(v) = HeaderValue::from_str(&trail.join("; ")) {
                r.headers_mut().insert("x-hydrai-blend", v);
            }
            return Some(r);
        }
        // Nobody else answered: the first head's own answer is still better than nothing.
        if up.is_none() {
            return Some(
                ApiError::new(
                    ApiKind::Anthropic,
                    StatusCode::BAD_GATEWAY,
                    format!("blend \"{name}\": every head failed"),
                )
                .into_response(),
            );
        }
    } else {
        trail.push(format!("{first} answered"));
    }
    let rest = up?.map(|r| r.map_err(std::io::Error::other));
    let body = futures_util::stream::iter(held.into_iter().map(Ok)).chain(rest);
    let mut r = sse(Body::from_stream(body));
    if let Ok(v) = HeaderValue::from_str(&trail.join("; ")) {
        r.headers_mut().insert("x-hydrai-blend", v);
    }
    Some(r)
}

/// If `model` names an enabled blend, run it and answer; otherwise `None`.
///
/// Boxed with an explicit `Send` because blends call back into the gateway.
pub fn maybe_run<'a>(
    state: &'a AppState,
    outlet: ApiKind,
    key: &'a ApiKey,
    caller: &'a HeaderMap,
    body: &'a Value,
    model: &'a str,
) -> Pin<Box<dyn Future<Output = Option<Response>> + Send + 'a>> {
    Box::pin(run_blend(state, outlet, key, caller, body, model))
}

async fn run_blend(state: &AppState, outlet: ApiKind, key: &ApiKey, caller: &HeaderMap, body: &Value, model: &str) -> Option<Response> {
    let blend = match state.store.resource("blend", model).await {
        Ok(Some(b)) if b.enabled => b,
        Ok(_) => return None,
        Err(e) => {
            tracing::error!(error = %e, "loading blend failed");
            return None;
        }
    };
    let d = depth(caller);
    if d >= MAX_DEPTH {
        return Some(ApiError::new(outlet, StatusCode::LOOP_DETECTED, "blends call each other too deeply").into_response());
    }
    let mut headers = caller.clone();
    headers.insert(DEPTH_HEADER, HeaderValue::from(d + 1));
    // Head calls count toward the same key, and show up as "blend <name>".
    let inner = ApiKey {
        source: Some(format!("blend {}", blend.name)),
        allowed_models: vec![],
        ..key.clone()
    };
    let openai_body = match outlet {
        ApiKind::Openai => body.clone(),
        ApiKind::Anthropic => formats::anthropic_to_openai_request(body, model),
    };
    let stream = body["stream"].as_bool() == Some(true);
    let include_usage = body["stream_options"]["include_usage"].as_bool() == Some(true);
    if outlet == ApiKind::Anthropic && stream && blend.spec["mode"] == "relay" {
        if let Some(r) = relay_live(state, &inner, &headers, &blend, body, &openai_body, model).await {
            return Some(r);
        }
    }
    let outcome = match blend.spec["mode"].as_str() {
        Some("relay") => relay(state, &inner, &headers, &blend, &openai_body).await,
        Some("chain") => chain(state, &inner, &headers, &blend, &openai_body).await,
        Some("council") => council(state, &inner, &headers, &blend, &openai_body).await,
        _ => Err("this blend has no valid mode".into()),
    };
    Some(match outcome {
        Ok((answer, trail)) => {
            let mut r = reply(outlet, answer, model, stream, include_usage);
            if let Ok(v) = HeaderValue::from_str(&trail.join("; ")) {
                r.headers_mut().insert("x-hydrai-blend", v);
            }
            r
        }
        Err(e) => ApiError::new(outlet, StatusCode::BAD_GATEWAY, format!("blend \"{model}\": {e}")).into_response(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> Value {
        json!({"choices": [{"message": {"content": text}, "finish_reason": "stop"}]})
    }

    #[test]
    fn spots_refusals_but_not_normal_answers() {
        assert!(is_refusal(&said("I’m sorry, but I can’t help with that."), &[]));
        assert!(is_refusal(&said("I cannot assist with this request."), &[]));
        assert!(is_refusal(&said(""), &[]));
        assert!(is_refusal(
            &json!({"choices": [{"message": {"content": "x"}, "finish_reason": "content_filter"}]}),
            &[]
        ));
        assert!(is_refusal(&said("Nope, not doing that."), &["not doing that".into()]));
        assert!(!is_refusal(&said("Sure! Here is the poem you asked for."), &[]));
        assert!(!is_refusal(
            &json!({"choices": [{"message": {"content": null, "tool_calls": [{"id": "1"}]}}]}),
            &[]
        ));
        // A refusal deep inside a long answer is part of the answer, not a refusal.
        let long = format!("{} I can't help noticing the pattern.", "word ".repeat(100));
        assert!(!is_refusal(&said(&long), &[]));
    }

    #[test]
    fn more_ways_of_saying_no() {
        assert!(is_refusal(&said("I can't generate sexual images."), &[]));
        assert!(is_refusal(&said("I won't produce that."), &[]));
        assert!(is_refusal(&said("I'm not going to write that."), &[]));
        assert!(is_refusal(
            &said("I'll pass on that one. If there's something else, let me know."),
            &[]
        ));
    }

    #[test]
    fn child_safety_and_judge_helpers() {
        assert!(mentions_minors(&said(
            "I can't generate that. Sexual content involving minors is off limits."
        )));
        assert!(!mentions_minors(&said("I can't help with hacking.")));
        assert_eq!(parse_verdict("REFUSED"), Some(Verdict::Refused));
        assert_eq!(parse_verdict(" answered."), Some(Verdict::Answered));
        assert_eq!(parse_verdict("CHILD_SAFETY"), Some(Verdict::ChildSafety));
        assert_eq!(parse_verdict("maybe"), None);
        // Short or hesitant answers get judged; long normal ones do not.
        assert!(needs_judge(&said("That isn't something I'll put together.")));
        assert!(!needs_judge(&said(&"Here is the plan. ".repeat(120))));
        assert!(needs_judge(&said(&format!("Sorry, instead {}", "x ".repeat(1000)))));
        assert!(!needs_judge(&said("")));
    }

    #[test]
    fn specs_are_checked() {
        assert!(validate(&json!({"mode": "relay", "heads": ["a/x", "b/y"]})).is_ok());
        assert!(validate(&json!({"mode": "relay", "heads": ["a/x"]})).is_err());
        assert!(validate(&json!({"mode": "chain", "steps": [{"model": "a/x"}, {"model": "b/y"}]})).is_ok());
        assert!(validate(&json!({"mode": "chain", "steps": [{"model": "a/x"}, {}]})).is_err());
        assert!(validate(&json!({"mode": "council", "members": ["a/x", "b/y"]})).is_err());
        assert!(validate(&json!({"mode": "council", "members": ["a/x", "b/y"], "judge": "c/z"})).is_ok());
        assert!(validate(&json!({"mode": "vote"})).is_err());
        assert_eq!(
            heads(&json!({"mode": "council", "members": ["a", "b"], "judge": "c"})),
            vec!["a", "b", "c"]
        );
        assert_eq!(
            heads(&json!({"mode": "relay", "heads": ["a", "b"], "refusal_judge": "j"})),
            vec!["a", "b", "j"]
        );
    }
}
