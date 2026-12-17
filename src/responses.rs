//! `/v1/responses`: OpenAI's Responses format, the one Codex speaks.
//!
//! With a "Codex plan" provider (no key, ChatGPT's Codex address) Codex's own
//! ChatGPT sign-in passes through untouched, so Hydrai needs no sign-in of its
//! own. A relay blend whose first head is on the Codex plan streams it live
//! and swaps only a refusal for the next heads (which may be any model).

use std::time::Instant;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::app::AppState;
use crate::blends::{self, Peek, Peeker, Verdict};
use crate::error::ApiError;
use crate::model::{ApiKey, ApiKind, Provider, RequestLog};
use crate::proxy::{self, Target};

/// Headers that belong to the hop to Hydrai, not to the provider.
const HOP: &[&str] = &[
    "host",
    "content-length",
    "connection",
    "accept-encoding",
    "transfer-encoding",
    "x-api-key",
    crate::blends::DEPTH_HEADER,
];

/// A keyless provider at ChatGPT's Codex address: it uses the caller's own sign-in.
pub fn is_codex_plan(p: &Provider) -> bool {
    let host = reqwest::Url::parse(&p.base_url).ok().and_then(|u| u.host_str().map(str::to_string));
    let test_host = std::env::var("HYDRAI_PASS_THROUGH_HOST").ok();
    p.kind == ApiKind::Openai && p.api_key.is_none() && host.is_some_and(|h| h == "chatgpt.com" || test_host.is_some_and(|t| t == h))
}

fn err(status: StatusCode, msg: impl Into<String>) -> Response {
    ApiError::new(ApiKind::Openai, status, msg).into_response()
}

/// The caller's headers, minus the hop's own and Hydrai's key.
fn pass_headers(rb: reqwest::RequestBuilder, caller: &HeaderMap) -> reqwest::RequestBuilder {
    let mut rb = rb;
    for (name, value) in caller {
        let n = name.as_str();
        if HOP.contains(&n) {
            continue;
        }
        if n == "authorization"
            && value
                .to_str()
                .ok()
                .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
                .is_some_and(|k| k.trim().starts_with(crate::crypto::KEY_PREFIX))
        {
            continue;
        }
        rb = rb.header(name, value);
    }
    rb
}

/// Codex plan targets for a model name. Codex's own helper models
/// (codex-auto-review…) go to the Codex plan under their own name.
async fn codex_targets(state: &AppState, model: &str) -> Vec<Target> {
    let found: Vec<Target> = proxy::resolve(state.store.as_ref(), model)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.provider.enabled && is_codex_plan(&t.provider))
        .collect();
    if !found.is_empty() || model.contains('/') {
        return found;
    }
    state
        .store
        .providers()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.enabled && is_codex_plan(p))
        .map(|p| Target {
            provider: p,
            model: model.to_string(),
        })
        .collect()
}

pub async fn responses(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let key = match crate::outlets::admit(&state, &headers, ApiKind::Openai).await {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v @ Value::Object(_)) => v,
        _ => return err(StatusCode::BAD_REQUEST, "body must be a JSON object"),
    };
    let Some(model) = body["model"].as_str().map(str::to_string) else {
        return err(StatusCode::BAD_REQUEST, "request has no \"model\"");
    };
    if !key.allows_model(&model) {
        return err(StatusCode::FORBIDDEN, format!("this key may not use model \"{model}\""));
    }
    if let Ok(Some(b)) = state.store.resource("blend", &model).await {
        if b.enabled && b.spec["mode"] == "relay" {
            return relay(&state, &key, &headers, &b, &body, &model).await;
        }
        return err(
            StatusCode::BAD_REQUEST,
            "Codex can use relay blends; chain and council blends work through the chat format only",
        );
    }
    let Some(t) = codex_targets(&state, &model).await.into_iter().next() else {
        return err(
            StatusCode::NOT_FOUND,
            format!("\"{model}\" isn't a Codex plan model or a relay blend; add the Codex plan provider first"),
        );
    };
    // Budgets apply here too (Codex talking to its own plan through Hydrai).
    let gate = crate::money::gate(&state, &key, std::slice::from_ref(&t)).await;
    if let Some(why) = gate.blocked.get(&0) {
        return err(StatusCode::TOO_MANY_REQUESTS, why.clone());
    }
    match send(&state, &key, &headers, &t, &body, &model).await {
        Ok(resp) => piped(resp, Vec::new(), None),
        Err(r) => r,
    }
}

/// Send to the Codex plan; a failure comes back as the caller's error answer.
async fn send(
    state: &AppState,
    key: &ApiKey,
    caller: &HeaderMap,
    t: &Target,
    body: &Value,
    asked: &str,
) -> Result<reqwest::Response, Response> {
    if !proxy::brings_sign_in(caller) {
        return Err(err(
            StatusCode::UNAUTHORIZED,
            format!(
                "{}: works only inside Codex (this request came without a ChatGPT sign-in)",
                t.provider.name
            ),
        ));
    }
    let started = Instant::now();
    let mut b = body.clone();
    b["model"] = json!(t.model);
    let url = format!("{}/responses", t.provider.base_url.trim_end_matches('/'));
    let rb = pass_headers(state.http.post(url), caller).json(&b);
    let mut log = RequestLog {
        key_id: Some(key.id),
        outlet: "openai",
        model: asked.to_string(),
        provider: Some(t.provider.name.clone()),
        upstream_model: Some(t.model.clone()),
        attempts: 1,
        source: key.source.clone(),
        ..Default::default()
    };
    let out = match rb.send().await {
        Ok(r) if r.status().is_success() => Ok(r),
        Ok(r) => {
            let status = r.status();
            let text: String = r.text().await.unwrap_or_default().chars().take(400).collect();
            Err((status, format!("{} answered {}: {text}", t.provider.name, status.as_u16())))
        }
        Err(e) => Err((StatusCode::BAD_GATEWAY, format!("{}: {}", t.provider.name, proxy::describe(e)))),
    };
    log.latency_ms = started.elapsed().as_millis() as i64;
    log.status = match &out {
        Ok(_) => 200,
        Err((s, m)) => {
            log.error = Some(m.clone());
            s.as_u16() as i32
        }
    };
    tokio::spawn(proxy::record(state.clone(), key.id, log));
    out.map_err(|(s, m)| err(if s.is_server_error() { StatusCode::BAD_GATEWAY } else { s }, m))
}

/// Held bytes, then the rest of the provider's stream, as is.
fn piped(resp: reqwest::Response, held: Vec<Bytes>, trail: Option<String>) -> Response {
    let ct = resp.headers().get("content-type").cloned();
    let rest = resp.bytes_stream().map(|r| r.map_err(std::io::Error::other));
    piped_stream(futures_util::stream::iter(held.into_iter().map(Ok)).chain(rest), ct, trail)
}

fn piped_stream(
    s: impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
    ct: Option<HeaderValue>,
    trail: Option<String>,
) -> Response {
    let mut r = Response::new(Body::from_stream(s));
    let h = r.headers_mut();
    h.insert("content-type", ct.unwrap_or_else(|| HeaderValue::from_static("text/event-stream")));
    if let Some(v) = trail.and_then(|t| HeaderValue::from_str(&t).ok()) {
        h.insert("x-hydrai-blend", v);
    }
    r
}

async fn relay(state: &AppState, key: &ApiKey, caller: &HeaderMap, b: &crate::model::Resource, body: &Value, name: &str) -> Response {
    let heads = blends::models_in(&b.spec, "heads");
    let Some(first) = heads.first() else {
        return err(StatusCode::BAD_REQUEST, "this blend has no heads");
    };
    let Some(t) = codex_targets(state, first).await.into_iter().next() else {
        return err(
            StatusCode::BAD_REQUEST,
            format!("Codex needs the blend's first model on the Codex plan; \"{first}\" isn't"),
        );
    };
    let inner = ApiKey {
        source: Some(format!("blend {}", b.name)),
        allowed_models: vec![],
        ..key.clone()
    };
    let chat = to_chat(body);
    let stream = body["stream"] != false;
    let extra = blends::models_in(&b.spec, "refusal_phrases");
    let mut trail = Vec::new();
    let mut held: Vec<Bytes> = Vec::new();
    let mut up = None;
    let refused = match send(state, &inner, caller, &t, body, first).await {
        Ok(resp) => {
            let ct = resp.headers().get("content-type").cloned();
            let mut s = resp.bytes_stream();
            let mut parser = crate::sse::SseParser::new();
            let mut peek = Peeker::default();
            let decision = loop {
                match s.next().await {
                    Some(Ok(chunk)) => {
                        for ev in parser.feed(&chunk) {
                            peek.on_responses_event(&ev.data);
                        }
                        held.push(chunk);
                    }
                    _ => {
                        if !peek.ended {
                            peek.ended = true;
                            peek.broke = peek.text.is_empty();
                        }
                    }
                }
                if let Some(d) = peek.decide(&extra) {
                    break d;
                }
            };
            up = Some((s, ct));
            match decision {
                Peek::Go => false,
                Peek::No | Peek::Ended { broke: true } => true,
                Peek::Ended { broke: false } => {
                    let said = json!({"choices": [{"message": {"content": peek.text}, "finish_reason": "stop"}]});
                    matches!(
                        blends::verdict(state, &inner, caller, &b.spec, &chat, &said).await.0,
                        Verdict::Refused
                    )
                }
            }
        }
        Err(_) => {
            trail.push(format!("{first} failed"));
            true
        }
    };
    if refused {
        if trail.is_empty() {
            trail.push(format!("{first} refused"));
        }
        let mut hdrs = caller.clone();
        hdrs.insert(blends::DEPTH_HEADER, HeaderValue::from(blends::depth(caller) + 1));
        if let Ok((answer, trail)) = blends::relay_from(state, &inner, &hdrs, b, &chat, 1, trail.clone()).await {
            let text = answer["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string();
            let usage = (
                answer["usage"]["prompt_tokens"].as_i64().unwrap_or(0),
                answer["usage"]["completion_tokens"].as_i64().unwrap_or(0),
            );
            let trail = Some(trail.join("; "));
            if !stream {
                let mut r = axum::Json(response_object(name, &text, usage)).into_response();
                if let Some(v) = trail.and_then(|t| HeaderValue::from_str(&t).ok()) {
                    r.headers_mut().insert("x-hydrai-blend", v);
                }
                return r;
            }
            let frames = text_events(name, &text, usage);
            return piped_stream(
                futures_util::stream::iter(frames.into_iter().map(|f| Ok(Bytes::from(f)))),
                None,
                trail,
            );
        }
        if up.is_none() {
            return err(StatusCode::BAD_GATEWAY, format!("blend \"{name}\": every head failed"));
        }
    } else {
        trail.push(format!("{first} answered"));
    }
    let Some((s, ct)) = up else {
        return err(StatusCode::BAD_GATEWAY, format!("blend \"{name}\": every head failed"));
    };
    let rest = s.map(|r| r.map_err(std::io::Error::other));
    piped_stream(
        futures_util::stream::iter(held.into_iter().map(Ok)).chain(rest),
        ct,
        Some(trail.join("; ")),
    )
}

fn text_of_content(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// A Responses request as a plain chat (text only), for heads that aren't Codex.
pub fn to_chat(body: &Value) -> Value {
    let mut messages = Vec::new();
    if let Some(i) = body["instructions"].as_str().filter(|s| !s.is_empty()) {
        messages.push(json!({"role": "system", "content": i}));
    }
    match &body["input"] {
        Value::String(s) => messages.push(json!({"role": "user", "content": s})),
        Value::Array(items) => {
            for it in items {
                match it["type"].as_str().unwrap_or("message") {
                    "message" => {
                        let role = match it["role"].as_str().unwrap_or("user") {
                            "assistant" => "assistant",
                            "system" | "developer" => "system",
                            _ => "user",
                        };
                        let text = text_of_content(&it["content"]);
                        if !text.is_empty() {
                            messages.push(json!({"role": role, "content": text}));
                        }
                    }
                    "function_call" | "custom_tool_call" | "local_shell_call" => {
                        let args = it["arguments"].as_str().or(it["input"].as_str()).unwrap_or("");
                        let name = it["name"].as_str().unwrap_or("shell");
                        messages.push(json!({"role": "assistant", "content": format!("[used tool {name}: {args}]")}));
                    }
                    "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => {
                        let out = match &it["output"] {
                            Value::String(s) => s.clone(),
                            v => text_of_content(v),
                        };
                        let out: String = out.chars().take(8000).collect();
                        messages.push(json!({"role": "user", "content": format!("[tool result]\n{out}")}));
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    json!({"messages": messages, "stream": false})
}

fn message_item(id: &str, text: &str, done: bool) -> Value {
    json!({
        "id": id, "type": "message", "role": "assistant",
        "status": if done { "completed" } else { "in_progress" },
        "content": if done { json!([{"type": "output_text", "text": text, "annotations": []}]) } else { json!([]) },
    })
}

fn response_object(model: &str, text: &str, usage: (i64, i64)) -> Value {
    json!({
        "id": format!("resp_{}", uuid::Uuid::new_v4().simple()),
        "object": "response",
        "created_at": chrono::Utc::now().timestamp(),
        "status": "completed",
        "model": model,
        "output": [message_item("msg_hydrai", text, true)],
        "usage": {
            "input_tokens": usage.0, "output_tokens": usage.1, "total_tokens": usage.0 + usage.1,
            "input_tokens_details": {"cached_tokens": 0}, "output_tokens_details": {"reasoning_tokens": 0},
        },
    })
}

/// A finished text answer as a Responses event stream.
fn text_events(model: &str, text: &str, usage: (i64, i64)) -> Vec<String> {
    let done = response_object(model, text, usage);
    let mut started = done.clone();
    started["status"] = json!("in_progress");
    started["output"] = json!([]);
    let id = "msg_hydrai";
    let part = |t: &str| json!({"type": "output_text", "text": t, "annotations": []});
    [
        json!({"type": "response.created", "response": started}),
        json!({"type": "response.in_progress", "response": started}),
        json!({"type": "response.output_item.added", "output_index": 0, "item": message_item(id, "", false)}),
        json!({"type": "response.content_part.added", "item_id": id, "output_index": 0, "content_index": 0, "part": part("")}),
        json!({"type": "response.output_text.delta", "item_id": id, "output_index": 0, "content_index": 0, "delta": text}),
        json!({"type": "response.output_text.done", "item_id": id, "output_index": 0, "content_index": 0, "text": text}),
        json!({"type": "response.content_part.done", "item_id": id, "output_index": 0, "content_index": 0, "part": part(text)}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": message_item(id, text, true)}),
        json!({"type": "response.completed", "response": done}),
    ]
    .iter()
    .enumerate()
    .map(|(i, v)| {
        let mut v = v.clone();
        v["sequence_number"] = json!(i);
        format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap_or(""))
    })
    .collect()
}

/// Codex asks for its model list in its own shape: pass the plan's list on.
pub async fn codex_models(state: &AppState, headers: &HeaderMap, uri: &Uri) -> Option<Response> {
    let p = state
        .store
        .providers()
        .await
        .ok()?
        .into_iter()
        .find(|p| p.enabled && is_codex_plan(p))?;
    let url = format!(
        "{}/models{}",
        p.base_url.trim_end_matches('/'),
        uri.query().map(|q| format!("?{q}")).unwrap_or_default()
    );
    let r = pass_headers(state.http.get(url), headers).send().await.ok()?;
    let status = StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut list: Value = r.json().await.ok()?;
    let blends = state.store.resources("blend").await.unwrap_or_default();
    Some((status, axum::Json(codex_list(&mut list, &p.name, &blends).clone())).into_response())
}

/// Hydrai speaks plain HTTP to Codex, never websockets; and relay blends that
/// start on the Codex plan are listed under their own name, with their first
/// model's details.
fn codex_list<'a>(list: &'a mut Value, provider: &str, blends: &[crate::model::Resource]) -> &'a Value {
    let Some(models) = list["models"].as_array_mut() else { return list };
    for m in models.iter_mut() {
        m["prefer_websockets"] = json!(false);
    }
    let mut extra = Vec::new();
    for b in blends.iter().filter(|b| b.enabled && b.spec["mode"] == "relay") {
        let first = blends::models_in(&b.spec, "heads").into_iter().next().unwrap_or_default();
        let Some(slug) = first.strip_prefix(&format!("{provider}/")) else {
            continue;
        };
        if let Some(m) = models.iter().find(|m| m["slug"] == slug) {
            let mut m = m.clone();
            m["slug"] = json!(b.name);
            m["display_name"] = json!(b.name);
            extra.push(m);
        }
    }
    models.extend(extra);
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_input_becomes_a_plain_chat() {
        let c = to_chat(&json!({
            "instructions": "be brief",
            "input": [
                {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "rules"}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "function_call", "name": "shell", "arguments": "{\"cmd\":\"ls\"}", "call_id": "c"},
                {"type": "function_call_output", "call_id": "c", "output": "a.txt"},
                {"type": "reasoning", "summary": []}
            ]
        }));
        let m = c["messages"].as_array().unwrap();
        assert_eq!(m.len(), 5);
        assert_eq!(m[0]["content"], "be brief");
        assert_eq!(m[1]["role"], "system");
        assert_eq!(m[2]["content"], "hi");
        assert!(m[3]["content"].as_str().unwrap().contains("shell"));
        assert!(m[4]["content"].as_str().unwrap().contains("a.txt"));
    }

    #[test]
    fn codex_list_never_asks_for_websockets_and_lists_blends() {
        let mut list = json!({"models": [{"slug": "gpt-a", "prefer_websockets": true}]});
        let b = crate::model::Resource {
            name: "codex-free".into(),
            enabled: true,
            kind: "blend".into(),
            spec: json!({"mode": "relay", "heads": ["codex-plan/gpt-a", "x/y"]}),
            secrets: Default::default(),
        };
        let out = codex_list(&mut list, "codex-plan", &[b]).clone();
        assert_eq!(out["models"][0]["prefer_websockets"], false);
        assert_eq!(out["models"][1]["slug"], "codex-free");
    }

    #[test]
    fn a_text_answer_streams_as_responses_events() {
        let f = text_events("m", "hello", (3, 2)).concat();
        assert!(f.starts_with("event: response.created"));
        assert!(f.contains("\"delta\":\"hello\""));
        assert!(f.contains("event: response.completed"));
    }
}
