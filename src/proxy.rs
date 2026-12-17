//! Route a request to its providers in order, translate formats when needed,
//! stream the answer back, and log what happened.

use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::Value;
use uuid::Uuid;

use crate::app::AppState;
use crate::error::ApiError;
use crate::formats::{self, AnthropicToOpenaiStream, OpenaiToAnthropicStream, Usage};
use crate::model::{ApiKey, ApiKind, Provider, RequestLog};
use crate::sse::SseParser;
use crate::store::Store;

const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(120);
const FULL_RESPONSE_TIMEOUT: Duration = Duration::from_secs(600);
/// A stream that stays silent this long is treated as dead.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const ANTHROPIC_VERSION: &str = "2023-06-01";

#[derive(Clone, Debug)]
pub struct Target {
    pub provider: Provider,
    pub model: String,
}

fn resolve_one(providers: &[Provider], spec: &str) -> Option<Target> {
    let (pname, model) = spec.split_once('/')?;
    providers.iter().find(|p| p.enabled && p.name == pname).map(|p| Target {
        provider: p.clone(),
        model: model.to_string(),
    })
}

/// Model name → ordered list of targets.
/// 1. a route name → its targets, in order
/// 2. `provider/model` → that provider
/// 3. a bare model name listed by providers → those providers, in order
pub async fn resolve(store: &dyn Store, model: &str) -> anyhow::Result<Vec<Target>> {
    let providers = store.providers().await?;
    if let Some(route) = store.route(model).await? {
        return Ok(route.targets.iter().filter_map(|t| resolve_one(&providers, t)).collect());
    }
    if let Some(t) = resolve_one(&providers, model) {
        return Ok(vec![t]);
    }
    let mut found: Vec<Target> = providers
        .iter()
        .filter(|p| p.enabled && p.models.iter().any(|m| m == model))
        .map(|p| Target {
            provider: p.clone(),
            model: model.to_string(),
        })
        .collect();
    // Claude Code asks for its small helper models by their own names
    // (claude-haiku-…): a Claude Code plan provider takes any Claude name.
    // Codex does the same with its own model names (gpt-…).
    if found.is_empty() && model.starts_with("gpt-") {
        found = providers
            .iter()
            .filter(|p| p.enabled && crate::responses::is_codex_plan(p))
            .map(|p| Target {
                provider: p.clone(),
                model: model.to_string(),
            })
            .collect();
    }
    if found.is_empty() && model.starts_with("claude-") {
        found = providers
            .iter()
            .filter(|p| p.enabled && is_pass_through(p))
            .map(|p| Target {
                provider: p.clone(),
                model: model.to_string(),
            })
            .collect();
    }
    Ok(found)
}

/// Never let a provider secret reach a log line or a caller, even if the
/// provider echoes it back in an error message.
pub fn redact(text: &str, secret: Option<&str>) -> String {
    match secret.filter(|s| s.len() >= 8) {
        Some(s) => text.replace(s, "[redacted]"),
        None => text.to_string(),
    }
}

/// A reqwest error with its causes ("error sending request: connection refused"),
/// without the URL.
pub(crate) fn describe(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut text = e.to_string();
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        let part = s.to_string();
        if !text.contains(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        src = s.source();
    }
    text
}

/// Errors worth trying the next provider for. 400/413/422 are the caller's
/// own request, so another provider would refuse it too.
pub fn should_fallback(status: StatusCode) -> bool {
    !matches!(status.as_u16(), 400 | 413 | 422)
}

fn upstream_url(p: &Provider) -> String {
    let base = p.base_url.trim_end_matches('/');
    match p.kind {
        ApiKind::Openai => format!("{base}/chat/completions"),
        ApiKind::Anthropic => format!("{base}/messages"),
    }
}

fn upstream_body(outlet: ApiKind, t: &Target, body: &Value) -> Value {
    match (outlet, t.provider.kind) {
        (ApiKind::Openai, ApiKind::Anthropic) => formats::openai_to_anthropic_request(body, &t.model),
        (ApiKind::Anthropic, ApiKind::Openai) => formats::anthropic_to_openai_request(body, &t.model),
        _ => {
            let mut b = body.clone();
            if let Some(o) = b.as_object_mut() {
                o.insert("model".into(), Value::String(t.model.clone()));
                // Ask for the usage chunk so tokens can be counted; dropped again
                // on the way back if the caller didn't ask for it.
                if t.provider.kind == ApiKind::Openai && o.get("stream").and_then(Value::as_bool) == Some(true) {
                    let opts = o.entry("stream_options").or_insert_with(|| serde_json::json!({}));
                    if let Some(opts) = opts.as_object_mut() {
                        opts.insert("include_usage".into(), Value::Bool(true));
                    }
                }
            }
            b
        }
    }
}

fn build_request(state: &AppState, outlet: ApiKind, t: &Target, body: &Value, caller: &HeaderMap) -> reqwest::RequestBuilder {
    let mut rb = state.http.post(upstream_url(&t.provider)).json(&upstream_body(outlet, t, body));
    match t.provider.kind {
        ApiKind::Openai => {
            if let Some(k) = &t.provider.api_key {
                rb = rb.bearer_auth(k);
            }
        }
        ApiKind::Anthropic => {
            if let Some(k) = &t.provider.api_key {
                rb = rb.header("x-api-key", k);
            } else if outlet == ApiKind::Anthropic && is_pass_through(&t.provider) {
                rb = pass_sign_in(rb, caller);
            }
            let version = caller
                .get("anthropic-version")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(ANTHROPIC_VERSION);
            rb = rb.header("anthropic-version", version);
            // Beta flags only make sense when the caller already speaks Anthropic.
            if outlet == ApiKind::Anthropic {
                if let Some(beta) = caller.get("anthropic-beta") {
                    rb = rb.header("anthropic-beta", beta.clone());
                }
            }
        }
    }
    rb
}

/// A keyless Anthropic provider ("Claude Code plan") passes the caller's own
/// Claude sign-in through: Claude Code sends it as Bearer, with Hydrai's key
/// beside it. Hydrai keys are never passed on.
fn pass_sign_in(mut rb: reqwest::RequestBuilder, caller: &HeaderMap) -> reqwest::RequestBuilder {
    if let Some(a) = caller.get("authorization") {
        let theirs = a
            .to_str()
            .ok()
            .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
            .is_some_and(|k| !k.trim().starts_with(crate::crypto::KEY_PREFIX));
        if theirs {
            rb = rb.header("authorization", a.clone());
        }
    }
    for h in ["user-agent", "x-app", "x-claude-code-session-id"] {
        if let Some(v) = caller.get(h) {
            rb = rb.header(h, v.clone());
        }
    }
    rb
}

/// The caller sent its own sign-in (not a Hydrai key) as Bearer.
pub fn brings_sign_in(caller: &HeaderMap) -> bool {
    caller
        .get("authorization")
        .and_then(|a| a.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .is_some_and(|k| !k.trim().is_empty() && !k.trim().starts_with(crate::crypto::KEY_PREFIX))
}

/// Uses the caller's own Claude sign-in instead of a stored key.
/// Only Anthropic's own address ever sees a caller's sign-in (tests may add one more).
pub fn is_pass_through(p: &Provider) -> bool {
    let host = reqwest::Url::parse(&p.base_url).ok().and_then(|u| u.host_str().map(str::to_string));
    let test_host = std::env::var("HYDRAI_PASS_THROUGH_HOST").ok();
    p.kind == ApiKind::Anthropic
        && p.api_key.is_none()
        && host.is_some_and(|h| h == "api.anthropic.com" || test_host.is_some_and(|t| t == h))
}

fn usage_of(outlet: ApiKind, v: &Value) -> Usage {
    let u = &v["usage"];
    match outlet {
        ApiKind::Openai => Usage {
            input: u["prompt_tokens"].as_i64().unwrap_or(0),
            output: u["completion_tokens"].as_i64().unwrap_or(0),
            cached: formats::usage_cached(u),
        },
        ApiKind::Anthropic => Usage {
            input: formats::usage_input_anthropic(u),
            output: u["output_tokens"].as_i64().unwrap_or(0),
            cached: formats::usage_cached(u),
        },
    }
}

pub(crate) async fn record(state: AppState, key_id: Uuid, log: RequestLog) {
    let tokens = log.input_tokens + log.output_tokens;
    if let Err(e) = state.store.log_request(log).await {
        tracing::warn!(error = %e, "could not write request log");
    }
    if let Err(e) = state.limiter.add_tokens(key_id, tokens).await {
        tracing::warn!(error = %e, "could not count tokens");
    }
}

/// Writes the log when a stream ends — or when the caller hangs up mid-stream.
struct LogGuard {
    state: AppState,
    key_id: Uuid,
    started: Instant,
    log: RequestLog,
    finished: bool,
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.log.status = 499;
            self.log.error.get_or_insert_with(|| "caller closed the stream".into());
        }
        self.log.latency_ms = self.started.elapsed().as_millis() as i64;
        let (state, key_id, log) = (self.state.clone(), self.key_id, std::mem::take(&mut self.log));
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(record(state, key_id, log));
        }
    }
}

enum Translate {
    /// Same format both sides. `drop_usage`: OpenAI stream where Hydrai asked
    /// for usage but the caller didn't, so the usage-only chunk is removed.
    Pass {
        kind: ApiKind,
        drop_usage: bool,
    },
    AnthropicToOpenai(AnthropicToOpenaiStream),
    OpenaiToAnthropic(OpenaiToAnthropicStream),
}

/// OpenAI's final usage-only chunk: no choices, a usage object.
fn is_usage_only_chunk(data: &str) -> bool {
    serde_json::from_str::<Value>(data).is_ok_and(|v| {
        v.get("usage").is_some_and(Value::is_object) && v.get("choices").and_then(Value::as_array).is_some_and(|c| c.is_empty())
    })
}

impl Translate {
    /// Frames to send for one upstream event. For a byte-exact passthrough this
    /// is empty and the caller forwards the raw bytes instead.
    fn frames(&mut self, event: Option<&str>, data: &str, raw_usage: &mut Usage) -> Vec<String> {
        match self {
            Translate::Pass { kind, drop_usage } => {
                formats::sniff_usage(*kind, event, data, raw_usage);
                if *drop_usage && !is_usage_only_chunk(data) {
                    vec![crate::sse::frame(event, data)]
                } else {
                    vec![]
                }
            }
            Translate::AnthropicToOpenai(t) => t.on_event(event, data),
            Translate::OpenaiToAnthropic(t) => t.on_data(data),
        }
    }

    fn reframes(&self) -> bool {
        !matches!(self, Translate::Pass { drop_usage: false, .. })
    }

    fn usage(&self, raw_usage: Usage) -> Usage {
        match self {
            Translate::Pass { .. } => raw_usage,
            Translate::AnthropicToOpenai(t) => t.usage,
            Translate::OpenaiToAnthropic(t) => t.usage,
        }
    }

    fn finish(&mut self) -> Vec<String> {
        match self {
            Translate::Pass { .. } => vec![],
            Translate::AnthropicToOpenai(t) => t.finish(),
            Translate::OpenaiToAnthropic(t) => t.finish(),
        }
    }

    /// An error frame in the caller's format, so it learns the answer is cut short.
    fn error(&mut self, outlet: ApiKind, message: &str) -> Vec<String> {
        match self {
            Translate::AnthropicToOpenai(t) => t.error(message),
            Translate::OpenaiToAnthropic(t) => t.error(message),
            Translate::Pass { .. } => vec![match outlet {
                ApiKind::Openai => crate::sse::frame(
                    None,
                    &serde_json::json!({"error": {"message": message, "type": "upstream_error", "code": null}}).to_string(),
                ),
                ApiKind::Anthropic => crate::sse::frame(
                    Some("error"),
                    &serde_json::json!({"type": "error", "error": {"type": "api_error", "message": message}}).to_string(),
                ),
            }],
        }
    }
}

fn caller_wants_usage(body: &Value) -> bool {
    body["stream_options"]["include_usage"].as_bool() == Some(true)
}

fn stream_response(outlet: ApiKind, t: &Target, requested: &str, wants_usage: bool, resp: reqwest::Response, guard: LogGuard) -> Response {
    let mut tx = match (outlet, t.provider.kind) {
        (ApiKind::Openai, ApiKind::Anthropic) => Translate::AnthropicToOpenai(AnthropicToOpenaiStream::new(requested, wants_usage)),
        (ApiKind::Anthropic, ApiKind::Openai) => Translate::OpenaiToAnthropic(OpenaiToAnthropicStream::new(requested)),
        (_, kind) => Translate::Pass {
            kind,
            drop_usage: kind == ApiKind::Openai && !wants_usage,
        },
    };
    let secret = t.provider.api_key.clone();
    let mut upstream = resp.bytes_stream();
    let body = async_stream::stream! {
        let mut guard = guard;
        let mut parser = SseParser::new();
        let mut raw_usage = Usage::default();
        let mut failure: Option<String> = None;
        loop {
            let chunk = match tokio::time::timeout(STREAM_IDLE_TIMEOUT, upstream.next()).await {
                Err(_) => {
                    failure = Some(format!("provider sent nothing for {} s", STREAM_IDLE_TIMEOUT.as_secs()));
                    break;
                }
                Ok(None) => break,
                Ok(Some(Err(e))) => {
                    failure = Some(redact(&format!("upstream stream broke: {}", describe(e)), secret.as_deref()));
                    break;
                }
                Ok(Some(Ok(bytes))) => bytes,
            };
            let events = parser.feed(&chunk);
            if tx.reframes() {
                for ev in events {
                    for f in tx.frames(ev.event.as_deref(), &ev.data, &mut raw_usage) {
                        yield Ok::<Bytes, std::io::Error>(Bytes::from(f));
                    }
                }
            } else {
                for ev in &events {
                    tx.frames(ev.event.as_deref(), &ev.data, &mut raw_usage);
                }
                yield Ok(chunk);
            }
            let u = tx.usage(raw_usage);
            guard.log.input_tokens = u.input;
            guard.log.output_tokens = u.output;
            guard.log.cached_tokens = u.cached;
        }
        match failure {
            Some(msg) => {
                for f in tx.error(outlet, &msg) {
                    yield Ok(Bytes::from(f));
                }
                guard.log.status = 502;
                guard.log.error = Some(msg);
            }
            None => {
                if let Some(ev) = parser.finish() {
                    let frames = tx.frames(ev.event.as_deref(), &ev.data, &mut raw_usage);
                    if tx.reframes() {
                        for f in frames {
                            yield Ok(Bytes::from(f));
                        }
                    }
                }
                for f in tx.finish() {
                    yield Ok(Bytes::from(f));
                }
            }
        }
        let u = tx.usage(raw_usage);
        guard.log.input_tokens = u.input;
        guard.log.output_tokens = u.output;
        guard.log.cached_tokens = u.cached;
        guard.finished = true;
    };

    let mut r = Response::new(Body::from_stream(body));
    let h = r.headers_mut();
    h.insert("content-type", HeaderValue::from_static("text/event-stream"));
    h.insert("cache-control", HeaderValue::from_static("no-cache"));
    if let Ok(v) = HeaderValue::from_str(&t.provider.name) {
        h.insert("x-hydrai-provider", v);
    }
    r
}

/// Remember that the provider just tried failed, and why (without its name in front).
fn note_failure(log: &mut RequestLog, error: &str) {
    if log.attempts == 0 {
        return;
    }
    if let Some(name) = log.provider.clone() {
        let why = error
            .strip_prefix(&format!("{name}: "))
            .or_else(|| error.strip_prefix(&format!("{name} ")))
            .unwrap_or(error);
        log.tried_errors.push(why.chars().take(300).collect());
        log.tried.push(name);
    }
}

/// Send `body` (in `outlet` format) to the model's providers, first success wins.
pub async fn forward(state: &AppState, outlet: ApiKind, key: &ApiKey, caller: &HeaderMap, body: Value) -> Response {
    let started = Instant::now();
    let Some(model) = body.get("model").and_then(Value::as_str).map(str::to_string) else {
        return ApiError::new(outlet, StatusCode::BAD_REQUEST, "request has no \"model\"").into_response();
    };
    let mut log = RequestLog {
        key_id: Some(key.id),
        outlet: outlet.as_str(),
        model: model.clone(),
        source: key.source.clone(),
        ..Default::default()
    };

    let finish_err = |log: RequestLog, err: ApiError| {
        let mut log = log;
        log.status = err.status.as_u16() as i32;
        log.error = Some(err.message.clone());
        log.latency_ms = started.elapsed().as_millis() as i64;
        tokio::spawn(record(state.clone(), key.id, log));
        err.into_response()
    };

    if !key.allows_model(&model) {
        return finish_err(
            log,
            ApiError::new(outlet, StatusCode::FORBIDDEN, format!("this key may not use model \"{model}\"")),
        );
    }
    if let Some(resp) = crate::blends::maybe_run(state, outlet, key, caller, &body, &model).await {
        return resp;
    }
    let targets = match resolve(state.store.as_ref(), &model).await {
        // Subscriptions are for the owner: other keys never reach them.
        Ok(mut t) if !t.is_empty() => {
            t.retain(|t| !t.provider.personal || key.personal);
            if t.is_empty() {
                return finish_err(
                    log,
                    ApiError::new(
                        outlet,
                        StatusCode::FORBIDDEN,
                        format!("\"{model}\" runs on a personal subscription; only keys marked as the owner's own may use it"),
                    ),
                );
            }
            t
        }
        Ok(_) => {
            return finish_err(
                log,
                ApiError::new(outlet, StatusCode::NOT_FOUND, format!("model \"{model}\" not found")),
            )
        }
        Err(e) => {
            tracing::error!(error = %e, "resolving model failed");
            return finish_err(
                log,
                ApiError::new(outlet, StatusCode::INTERNAL_SERVER_ERROR, "could not load providers"),
            );
        }
    };
    // Budgets: skip targets this key may no longer spend on; maybe add a free one.
    let gate = crate::money::gate(state, key, &targets).await;
    let mut targets = targets;
    if let Some(f) = gate.fallback.clone() {
        targets.push(f);
    }
    let stream = body.get("stream").and_then(Value::as_bool) == Some(true);
    let mut last_error = String::from("no provider answered");
    let mut budget_only = !gate.blocked.is_empty();

    for (i, t) in targets.iter().enumerate() {
        // Reaching the next target means the previous one failed.
        note_failure(&mut log, &last_error);
        log.attempts += 1;
        log.provider = Some(t.provider.name.clone());
        log.upstream_model = Some(t.model.clone());
        if let Some(why) = gate.blocked.get(&i) {
            last_error = why.clone();
            continue;
        }
        budget_only = false;
        // A Claude Code plan answers only with Claude Code's own sign-in.
        if is_pass_through(&t.provider) && (outlet != ApiKind::Anthropic || !brings_sign_in(caller)) {
            last_error = format!(
                "{}: works only inside Claude Code (this request came without a Claude sign-in)",
                t.provider.name
            );
            continue;
        }
        // Non-stream: one deadline for connect + headers + body together.
        let deadline = tokio::time::Instant::now() + if stream { FIRST_BYTE_TIMEOUT } else { FULL_RESPONSE_TIMEOUT };
        let resp = match tokio::time::timeout_at(deadline, build_request(state, outlet, t, &body, caller).send()).await {
            Err(_) => {
                last_error = format!("{}: timed out", t.provider.name);
                continue;
            }
            Ok(Err(e)) => {
                last_error = redact(&format!("{}: {}", t.provider.name, describe(e)), t.provider.api_key.as_deref());
                continue;
            }
            Ok(Ok(r)) => r,
        };
        let status = resp.status();
        if !status.is_success() {
            let text = tokio::time::timeout_at(deadline, resp.text())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            // Redact the whole text first: cutting first could split a secret.
            let text: String = redact(&text, t.provider.api_key.as_deref()).chars().take(400).collect();
            last_error = format!("{} answered {}: {}", t.provider.name, status.as_u16(), text);
            if should_fallback(status) {
                continue;
            }
            return finish_err(log, ApiError::new(outlet, status, last_error));
        }

        if stream {
            log.status = 200;
            let guard = LogGuard {
                state: state.clone(),
                key_id: key.id,
                started,
                log,
                finished: false,
            };
            return stream_response(outlet, t, &model, caller_wants_usage(&body), resp, guard);
        }

        let upstream: Value = match tokio::time::timeout_at(deadline, resp.json()).await {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                last_error = redact(
                    &format!("{}: unreadable answer: {}", t.provider.name, describe(e)),
                    t.provider.api_key.as_deref(),
                );
                continue;
            }
            Err(_) => {
                last_error = format!("{}: timed out reading the answer", t.provider.name);
                continue;
            }
        };
        let mut answer = match (outlet, t.provider.kind) {
            (ApiKind::Openai, ApiKind::Anthropic) => formats::anthropic_to_openai_response(&upstream, &model),
            (ApiKind::Anthropic, ApiKind::Openai) => formats::openai_to_anthropic_response(&upstream, &model),
            _ => upstream,
        };
        let Some(obj) = answer.as_object_mut() else {
            last_error = format!("{}: answer is not a JSON object", t.provider.name);
            continue;
        };
        obj.insert("model".into(), Value::String(model.clone()));
        let usage = usage_of(outlet, &answer);
        log.status = 200;
        log.input_tokens = usage.input;
        log.output_tokens = usage.output;
        log.cached_tokens = usage.cached;
        log.latency_ms = started.elapsed().as_millis() as i64;
        tokio::spawn(record(state.clone(), key.id, log));

        let mut r = axum::Json(answer).into_response();
        if let Ok(v) = HeaderValue::from_str(&t.provider.name) {
            r.headers_mut().insert("x-hydrai-provider", v);
        }
        return r;
    }

    note_failure(&mut log, &last_error);
    if budget_only {
        // Nothing was tried: every target is over this key's budget.
        return finish_err(log, ApiError::new(outlet, StatusCode::TOO_MANY_REQUESTS, last_error));
    }
    finish_err(
        log,
        ApiError::new(
            outlet,
            StatusCode::BAD_GATEWAY,
            format!("all providers failed; last error: {last_error}"),
        ),
    )
}

/// Run a model to the end through the normal gateway, in OpenAI format:
/// what blends, MCP tools, agents and channels use. Returns the answer, or
/// the error message a caller would have seen.
pub async fn complete(state: &AppState, key: &ApiKey, headers: &HeaderMap, mut body: Value, model: &str) -> Result<Value, String> {
    body["model"] = Value::String(model.to_string());
    body["stream"] = Value::Bool(false);
    if let Some(o) = body.as_object_mut() {
        o.remove("stream_options");
    }
    let resp = forward(state, ApiKind::Openai, key, headers, body).await;
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024 * 1024)
        .await
        .map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| format!("{model}: unreadable answer"))?;
    if !status.is_success() {
        return Err(v["error"]["message"].as_str().unwrap_or("failed").to_string());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(name: &str, models: &[&str], enabled: bool) -> Provider {
        Provider {
            id: Uuid::new_v4(),
            name: name.into(),
            kind: ApiKind::Openai,
            base_url: "http://x/v1".into(),
            api_key: None,
            models: models.iter().map(|s| s.to_string()).collect(),
            enabled,
            personal: false,
        }
    }

    #[test]
    fn fallback_rules() {
        assert!(!should_fallback(StatusCode::BAD_REQUEST));
        assert!(!should_fallback(StatusCode::UNPROCESSABLE_ENTITY));
        assert!(should_fallback(StatusCode::TOO_MANY_REQUESTS));
        assert!(should_fallback(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(should_fallback(StatusCode::UNAUTHORIZED));
        assert!(should_fallback(StatusCode::NOT_FOUND));
    }

    #[test]
    fn resolve_one_skips_disabled_providers() {
        let ps = vec![provider("venice", &[], true), provider("off", &[], false)];
        assert_eq!(resolve_one(&ps, "venice/glm-5.2").unwrap().model, "glm-5.2");
        assert!(resolve_one(&ps, "off/x").is_none());
        assert!(resolve_one(&ps, "nobody/x").is_none());
        assert!(resolve_one(&ps, "no-slash").is_none());
    }

    #[test]
    fn urls_follow_provider_kind() {
        let mut p = provider("a", &[], true);
        p.base_url = "https://api.example.com/v1/".into();
        assert_eq!(upstream_url(&p), "https://api.example.com/v1/chat/completions");
        p.kind = ApiKind::Anthropic;
        assert_eq!(upstream_url(&p), "https://api.example.com/v1/messages");
    }
}
