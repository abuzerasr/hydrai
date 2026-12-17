//! Translation between the OpenAI Chat Completions format and the Anthropic
//! Messages format: requests, full responses, and streams (text + tool calls).
//!
//! When the caller and the provider speak the same format, Hydrai passes the
//! body through untouched; these functions run only when they differ.

use serde_json::{json, Map, Value};

use crate::sse::frame;

const DEFAULT_MAX_TOKENS: u64 = 4096;

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn copy_num(from: &Value, to: &mut Map<String, Value>, src: &str, dst: &str) {
    if let Some(v) = from.get(src).filter(|v| v.is_number()) {
        to.insert(dst.to_string(), v.clone());
    }
}

// ───────────────────────── OpenAI request → Anthropic request ─────────────────────────

fn openai_image_to_anthropic(part: &Value) -> Option<Value> {
    let url = part
        .get("image_url")
        .and_then(|u| u.get("url").or(Some(u)))
        .and_then(Value::as_str)?;
    if let Some(rest) = url.strip_prefix("data:") {
        let (meta, data) = rest.split_once(',')?;
        let media_type = meta.split(';').next().unwrap_or("image/png");
        Some(json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}}))
    } else {
        Some(json!({"type": "image", "source": {"type": "url", "url": url}}))
    }
}

fn openai_content_to_blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::String(s) if s.is_empty() => vec![],
        Value::String(s) => vec![json!({"type": "text", "text": s})],
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| match p.get("type").and_then(Value::as_str) {
                Some("text") => Some(json!({"type": "text", "text": p.get("text").and_then(Value::as_str).unwrap_or("")})),
                Some("image_url") => openai_image_to_anthropic(p),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

fn push_merged(messages: &mut Vec<Value>, role: &str, blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut() {
        if last["role"] == role {
            if let Some(arr) = last["content"].as_array_mut() {
                arr.extend(blocks);
                return;
            }
        }
    }
    messages.push(json!({"role": role, "content": blocks}));
}

pub fn openai_to_anthropic_request(req: &Value, upstream_model: &str) -> Value {
    let mut system = Vec::new();
    let mut messages: Vec<Value> = Vec::new();

    for m in req.get("messages").and_then(Value::as_array).into_iter().flatten() {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
        let content = m.get("content").cloned().unwrap_or(Value::Null);
        match role {
            "system" | "developer" => {
                let t = text_of(&content);
                if !t.is_empty() {
                    system.push(t);
                }
            }
            "assistant" => {
                let mut blocks = openai_content_to_blocks(&content);
                for call in m.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
                    let f = &call["function"];
                    let input = f
                        .get("arguments")
                        .and_then(Value::as_str)
                        .and_then(|a| serde_json::from_str::<Value>(a).ok())
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({}));
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call.get("id").cloned().unwrap_or(json!("toolu_0")),
                        "name": f.get("name").cloned().unwrap_or(json!("")),
                        "input": input,
                    }));
                }
                push_merged(&mut messages, "assistant", blocks);
            }
            "tool" => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": m.get("tool_call_id").cloned().unwrap_or(json!("")),
                    "content": text_of(&content),
                });
                push_merged(&mut messages, "user", vec![block]);
            }
            _ => push_merged(&mut messages, "user", openai_content_to_blocks(&content)),
        }
    }

    let mut out = Map::new();
    out.insert("model".into(), json!(upstream_model));
    out.insert("messages".into(), Value::Array(messages));
    if !system.is_empty() {
        out.insert("system".into(), json!(system.join("\n\n")));
    }
    let max = req
        .get("max_completion_tokens")
        .or_else(|| req.get("max_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_MAX_TOKENS);
    out.insert("max_tokens".into(), json!(max));
    // Anthropic takes temperature 0..1 (OpenAI 0..2) and newer models refuse
    // temperature and top_p together, so clamp and keep only one.
    if let Some(t) = req.get("temperature").and_then(Value::as_f64) {
        out.insert("temperature".into(), json!(t.clamp(0.0, 1.0)));
    } else {
        copy_num(req, &mut out, "top_p", "top_p");
    }
    match req.get("stop") {
        Some(Value::String(s)) => {
            out.insert("stop_sequences".into(), json!([s]));
        }
        Some(Value::Array(a)) if !a.is_empty() => {
            out.insert("stop_sequences".into(), json!(a));
        }
        _ => {}
    }
    if req.get("stream").and_then(Value::as_bool) == Some(true) {
        out.insert("stream".into(), json!(true));
    }
    if let Some(tools) = req.get("tools").and_then(Value::as_array) {
        let converted: Vec<Value> = tools
            .iter()
            .filter_map(|t| t.get("function"))
            .map(|f| {
                json!({
                    "name": f.get("name").cloned().unwrap_or(json!("")),
                    "description": f.get("description").cloned().unwrap_or(json!("")),
                    "input_schema": f.get("parameters").cloned().unwrap_or(json!({"type": "object", "properties": {}})),
                })
            })
            .collect();
        if !converted.is_empty() {
            out.insert("tools".into(), Value::Array(converted));
        }
    }
    if let Some(choice) = req.get("tool_choice") {
        let mapped = match choice {
            Value::String(s) if s == "auto" => Some(json!({"type": "auto"})),
            Value::String(s) if s == "none" => Some(json!({"type": "none"})),
            Value::String(s) if s == "required" => Some(json!({"type": "any"})),
            Value::Object(o) => o
                .get("function")
                .and_then(|f| f.get("name"))
                .map(|n| json!({"type": "tool", "name": n})),
            _ => None,
        };
        if let Some(m) = mapped {
            out.insert("tool_choice".into(), m);
        }
    }
    Value::Object(out)
}

// ───────────────────────── Anthropic response → OpenAI response ─────────────────────────

pub fn anthropic_stop_to_openai(reason: Option<&str>) -> &'static str {
    match reason {
        Some("max_tokens") => "length",
        Some("tool_use") => "tool_calls",
        Some("refusal") => "content_filter",
        _ => "stop",
    }
}

pub fn anthropic_to_openai_response(resp: &Value, model: &str) -> Value {
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for block in resp.get("content").and_then(Value::as_array).into_iter().flatten() {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => text.push_str(block.get("text").and_then(Value::as_str).unwrap_or("")),
            Some("tool_use") => tool_calls.push(json!({
                "id": block.get("id").cloned().unwrap_or(json!("")),
                "type": "function",
                "function": {
                    "name": block.get("name").cloned().unwrap_or(json!("")),
                    "arguments": block.get("input").map(|i| i.to_string()).unwrap_or_else(|| "{}".into()),
                },
            })),
            _ => {}
        }
    }
    let mut message =
        json!({"role": "assistant", "content": if text.is_empty() && !tool_calls.is_empty() { Value::Null } else { json!(text) }});
    if !tool_calls.is_empty() {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    let usage = resp.get("usage").cloned().unwrap_or(json!({}));
    let input = usage_input_anthropic(&usage);
    let output = usage.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
    json!({
        "id": format!("chatcmpl-{}", resp.get("id").and_then(Value::as_str).unwrap_or("hydrai")),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": anthropic_stop_to_openai(resp.get("stop_reason").and_then(Value::as_str)),
        }],
        "usage": {"prompt_tokens": input, "completion_tokens": output, "total_tokens": input + output},
    })
}

/// Anthropic splits input into fresh + cached tokens; callers want the total.
/// Input tokens served from the prompt cache (billed at a fraction of input).
pub fn usage_cached(usage: &Value) -> i64 {
    usage["cache_read_input_tokens"]
        .as_i64()
        .or_else(|| usage["prompt_tokens_details"]["cached_tokens"].as_i64())
        .or_else(|| usage["input_tokens_details"]["cached_tokens"].as_i64())
        .unwrap_or(0)
}

pub fn usage_input_anthropic(usage: &Value) -> i64 {
    ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
        .iter()
        .filter_map(|k| usage.get(*k).and_then(Value::as_i64))
        .sum()
}

// ───────────────────────── Anthropic request → OpenAI request ─────────────────────────

fn anthropic_image_to_openai(block: &Value) -> Option<Value> {
    let src = block.get("source")?;
    let url = match src.get("type").and_then(Value::as_str) {
        Some("base64") => format!(
            "data:{};base64,{}",
            src.get("media_type").and_then(Value::as_str).unwrap_or("image/png"),
            src.get("data").and_then(Value::as_str).unwrap_or("")
        ),
        Some("url") => src.get("url").and_then(Value::as_str)?.to_string(),
        _ => return None,
    };
    Some(json!({"type": "image_url", "image_url": {"url": url}}))
}

pub fn anthropic_to_openai_request(req: &Value, upstream_model: &str) -> Value {
    let mut messages = Vec::new();
    let system = req.get("system").map(text_of).unwrap_or_default();
    if !system.is_empty() {
        messages.push(json!({"role": "system", "content": system}));
    }

    for m in req.get("messages").and_then(Value::as_array).into_iter().flatten() {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
        let content = m.get("content").cloned().unwrap_or(Value::Null);
        let blocks: Vec<Value> = match content {
            Value::String(s) => vec![json!({"type": "text", "text": s})],
            Value::Array(a) => a,
            _ => vec![],
        };
        let mut parts = Vec::new();
        let mut tool_calls = Vec::new();
        for b in &blocks {
            match b.get("type").and_then(Value::as_str) {
                Some("text") => parts.push(json!({"type": "text", "text": b.get("text").and_then(Value::as_str).unwrap_or("")})),
                Some("image") => parts.extend(anthropic_image_to_openai(b)),
                Some("tool_use") => tool_calls.push(json!({
                    "id": b.get("id").cloned().unwrap_or(json!("")),
                    "type": "function",
                    "function": {"name": b.get("name").cloned().unwrap_or(json!("")), "arguments": b.get("input").map(|i| i.to_string()).unwrap_or_else(|| "{}".into())},
                })),
                Some("tool_result") => {
                    // OpenAI wants each tool result as its own "tool" message, before any user text.
                    let content = b.get("content").map(text_of).unwrap_or_default();
                    messages.push(json!({"role": "tool", "tool_call_id": b.get("tool_use_id").cloned().unwrap_or(json!("")), "content": content}));
                }
                _ => {} // thinking, redacted_thinking, documents: not carried across
            }
        }
        if role == "assistant" {
            let text: String = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("");
            let mut msg = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
            if !tool_calls.is_empty() {
                msg["tool_calls"] = Value::Array(tool_calls);
            }
            if !(msg["content"].is_null() && msg.get("tool_calls").is_none()) {
                messages.push(msg);
            }
        } else if !parts.is_empty() {
            let only_text = parts.iter().all(|p| p["type"] == "text");
            let content = if only_text {
                json!(parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n"))
            } else {
                Value::Array(parts)
            };
            messages.push(json!({"role": "user", "content": content}));
        }
    }

    let mut out = Map::new();
    out.insert("model".into(), json!(upstream_model));
    out.insert("messages".into(), Value::Array(messages));
    copy_num(req, &mut out, "max_tokens", "max_tokens");
    copy_num(req, &mut out, "temperature", "temperature");
    copy_num(req, &mut out, "top_p", "top_p");
    if let Some(stops) = req.get("stop_sequences").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        out.insert("stop".into(), json!(stops));
    }
    if req.get("stream").and_then(Value::as_bool) == Some(true) {
        out.insert("stream".into(), json!(true));
        out.insert("stream_options".into(), json!({"include_usage": true}));
    }
    if let Some(tools) = req.get("tools").and_then(Value::as_array) {
        let converted: Vec<Value> = tools
            .iter()
            .filter(|t| t.get("input_schema").is_some())
            .map(|t| {
                json!({"type": "function", "function": {
                    "name": t.get("name").cloned().unwrap_or(json!("")),
                    "description": t.get("description").cloned().unwrap_or(json!("")),
                    "parameters": t.get("input_schema").cloned().unwrap_or(json!({"type": "object"})),
                }})
            })
            .collect();
        if !converted.is_empty() {
            out.insert("tools".into(), Value::Array(converted));
        }
    }
    if let Some(choice) = req.get("tool_choice") {
        let mapped = match choice.get("type").and_then(Value::as_str) {
            Some("auto") => Some(json!("auto")),
            Some("none") => Some(json!("none")),
            Some("any") => Some(json!("required")),
            Some("tool") => choice.get("name").map(|n| json!({"type": "function", "function": {"name": n}})),
            _ => None,
        };
        if let Some(m) = mapped {
            out.insert("tool_choice".into(), m);
        }
    }
    Value::Object(out)
}

// ───────────────────────── OpenAI response → Anthropic response ─────────────────────────

pub fn openai_stop_to_anthropic(reason: Option<&str>) -> &'static str {
    match reason {
        Some("length") => "max_tokens",
        Some("tool_calls") | Some("function_call") => "tool_use",
        Some("content_filter") => "refusal",
        _ => "end_turn",
    }
}

pub fn openai_to_anthropic_response(resp: &Value, model: &str) -> Value {
    let choice = resp.get("choices").and_then(|c| c.get(0)).cloned().unwrap_or(json!({}));
    let msg = choice.get("message").cloned().unwrap_or(json!({}));
    let mut content = Vec::new();
    let text = text_of(msg.get("content").unwrap_or(&Value::Null));
    if !text.is_empty() {
        content.push(json!({"type": "text", "text": text}));
    }
    for call in msg.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
        let f = &call["function"];
        let input = f
            .get("arguments")
            .and_then(Value::as_str)
            .and_then(|a| serde_json::from_str::<Value>(a).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        content.push(json!({"type": "tool_use", "id": call.get("id").cloned().unwrap_or(json!("")), "name": f.get("name").cloned().unwrap_or(json!("")), "input": input}));
    }
    let usage = resp.get("usage").cloned().unwrap_or(json!({}));
    json!({
        "id": format!("msg_{}", resp.get("id").and_then(Value::as_str).unwrap_or("hydrai")),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": openai_stop_to_anthropic(choice.get("finish_reason").and_then(Value::as_str)),
        "stop_sequence": null,
        "usage": {
            "input_tokens": usage.get("prompt_tokens").and_then(Value::as_i64).unwrap_or(0),
            "output_tokens": usage.get("completion_tokens").and_then(Value::as_i64).unwrap_or(0),
        },
    })
}

// ───────────────────────── Streams ─────────────────────────

/// Token counts seen while a stream passes through.
#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub struct Usage {
    pub input: i64,
    pub output: i64,
    /// Part of `input` read from the prompt cache.
    pub cached: i64,
}

/// Anthropic stream events → OpenAI `chat.completion.chunk` frames.
pub struct AnthropicToOpenaiStream {
    id: String,
    model: String,
    created: i64,
    include_usage: bool,
    tool_index: Vec<(i64, usize)>, // anthropic block index → openai tool index
    pub usage: Usage,
    done: bool,
}

impl AnthropicToOpenaiStream {
    /// `include_usage`: the caller asked for `stream_options.include_usage`.
    pub fn new(model: &str, include_usage: bool) -> Self {
        AnthropicToOpenaiStream {
            id: format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
            model: model.to_string(),
            created: chrono::Utc::now().timestamp(),
            include_usage,
            tool_index: Vec::new(),
            usage: Usage::default(),
            done: false,
        }
    }

    fn chunk(&self, delta: Value, finish: Option<&str>) -> String {
        let c = json!({
            "id": self.id, "object": "chat.completion.chunk", "created": self.created, "model": self.model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        });
        frame(None, &c.to_string())
    }

    /// An OpenAI-style error frame; ends the stream without `[DONE]`.
    pub fn error(&mut self, message: &str) -> Vec<String> {
        if self.done {
            return vec![];
        }
        self.done = true;
        vec![frame(
            None,
            &json!({"error": {"message": message, "type": "upstream_error", "code": null}}).to_string(),
        )]
    }

    pub fn on_event(&mut self, event: Option<&str>, data: &str) -> Vec<String> {
        if self.done {
            return vec![];
        }
        let v: Value = serde_json::from_str(data).unwrap_or(Value::Null);
        let kind = event
            .map(str::to_string)
            .or_else(|| v.get("type").and_then(Value::as_str).map(str::to_string));
        let mut out = Vec::new();
        match kind.as_deref() {
            Some("message_start") => {
                self.usage.input = usage_input_anthropic(&v["message"]["usage"]);
                self.usage.cached = usage_cached(&v["message"]["usage"]);
                out.push(self.chunk(json!({"role": "assistant", "content": ""}), None));
            }
            Some("content_block_start") if v["content_block"]["type"] == "tool_use" => {
                let idx = self.tool_index.len();
                self.tool_index.push((v["index"].as_i64().unwrap_or(0), idx));
                out.push(self.chunk(
                    json!({"tool_calls": [{"index": idx, "id": v["content_block"]["id"], "type": "function", "function": {"name": v["content_block"]["name"], "arguments": ""}}]}),
                    None,
                ));
            }
            Some("content_block_delta") => match v["delta"]["type"].as_str() {
                Some("text_delta") => out.push(self.chunk(json!({"content": v["delta"]["text"]}), None)),
                Some("input_json_delta") => {
                    let block = v["index"].as_i64().unwrap_or(0);
                    if let Some(&(_, idx)) = self.tool_index.iter().find(|(b, _)| *b == block) {
                        out.push(self.chunk(
                            json!({"tool_calls": [{"index": idx, "function": {"arguments": v["delta"]["partial_json"]}}]}),
                            None,
                        ));
                    }
                }
                _ => {}
            },
            Some("message_delta") => {
                if let Some(o) = v["usage"]["output_tokens"].as_i64() {
                    self.usage.output = o;
                }
                let finish = anthropic_stop_to_openai(v["delta"]["stop_reason"].as_str());
                out.push(self.chunk(json!({}), Some(finish)));
            }
            Some("message_stop") => out.extend(self.finish()),
            Some("error") => {
                let msg = v["error"]["message"].as_str().unwrap_or("upstream error").to_string();
                out.extend(self.error(&msg));
            }
            _ => {}
        }
        out
    }

    /// Usage chunk (when the caller asked) + `[DONE]`, once.
    pub fn finish(&mut self) -> Vec<String> {
        if self.done {
            return vec![];
        }
        self.done = true;
        let mut out = Vec::new();
        if self.include_usage {
            let usage = json!({
                "id": self.id, "object": "chat.completion.chunk", "created": self.created, "model": self.model, "choices": [],
                "usage": {"prompt_tokens": self.usage.input, "completion_tokens": self.usage.output, "total_tokens": self.usage.input + self.usage.output},
            });
            out.push(frame(None, &usage.to_string()));
        }
        out.push(frame(None, "[DONE]"));
        out
    }
}

/// OpenAI chunks → Anthropic stream events.
///
/// Anthropic clients expect one content block open at a time, so a new block
/// (text after a tool call, or a second tool) always closes the previous one.
pub struct OpenaiToAnthropicStream {
    model: String,
    started: bool,
    next_block: usize,
    open: Option<Open>,
    tool_blocks: Vec<(i64, usize)>, // openai tool index → anthropic block index
    finish_reason: Option<String>,
    pub usage: Usage,
    done: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Open {
    Text(usize),
    Tool(usize),
}

impl Open {
    fn index(self) -> usize {
        match self {
            Open::Text(i) | Open::Tool(i) => i,
        }
    }
}

impl OpenaiToAnthropicStream {
    pub fn new(model: &str) -> Self {
        OpenaiToAnthropicStream {
            model: model.to_string(),
            started: false,
            next_block: 0,
            open: None,
            tool_blocks: Vec::new(),
            finish_reason: None,
            usage: Usage::default(),
            done: false,
        }
    }

    fn start(&mut self, out: &mut Vec<String>) {
        if self.started {
            return;
        }
        self.started = true;
        let msg = json!({"type": "message_start", "message": {
            "id": format!("msg_{}", uuid::Uuid::new_v4().simple()), "type": "message", "role": "assistant",
            "model": self.model, "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 0, "output_tokens": 0},
        }});
        out.push(frame(Some("message_start"), &msg.to_string()));
    }

    fn close_open(&mut self, out: &mut Vec<String>) {
        if let Some(o) = self.open.take() {
            out.push(frame(
                Some("content_block_stop"),
                &json!({"type": "content_block_stop", "index": o.index()}).to_string(),
            ));
        }
    }

    fn open_block(&mut self, kind: fn(usize) -> Open, content_block: Value, out: &mut Vec<String>) -> usize {
        self.close_open(out);
        let i = self.next_block;
        self.next_block += 1;
        self.open = Some(kind(i));
        out.push(frame(
            Some("content_block_start"),
            &json!({"type": "content_block_start", "index": i, "content_block": content_block}).to_string(),
        ));
        i
    }

    /// An Anthropic `error` event; ends the stream.
    pub fn error(&mut self, message: &str) -> Vec<String> {
        if self.done {
            return vec![];
        }
        self.done = true;
        vec![frame(
            Some("error"),
            &json!({"type": "error", "error": {"type": "api_error", "message": message}}).to_string(),
        )]
    }

    /// One `data:` payload from an OpenAI stream (already parsed from SSE).
    pub fn on_data(&mut self, data: &str) -> Vec<String> {
        let mut out = Vec::new();
        if self.done {
            return out;
        }
        if data.trim() == "[DONE]" {
            out.extend(self.finish());
            return out;
        }
        let v: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => return out,
        };
        if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
            let msg = e["message"].as_str().or(e.as_str()).unwrap_or("upstream error").to_string();
            return self.error(&msg);
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            self.usage.input = u["prompt_tokens"].as_i64().unwrap_or(self.usage.input);
            self.usage.output = u["completion_tokens"].as_i64().unwrap_or(self.usage.output);
            self.usage.cached = usage_cached(u);
        }
        let Some(choice) = v.get("choices").and_then(|c| c.get(0)) else {
            return out;
        };
        self.start(&mut out);
        let delta = &choice["delta"];

        if let Some(text) = delta.get("content").and_then(Value::as_str).filter(|t| !t.is_empty()) {
            let i = match self.open {
                Some(Open::Text(i)) => i,
                _ => self.open_block(Open::Text, json!({"type": "text", "text": ""}), &mut out),
            };
            out.push(frame(
                Some("content_block_delta"),
                &json!({"type": "content_block_delta", "index": i, "delta": {"type": "text_delta", "text": text}}).to_string(),
            ));
        }

        for call in delta.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            let oi = call["index"].as_i64().unwrap_or(0);
            let block = match self.tool_blocks.iter().find(|(o, _)| *o == oi) {
                Some(&(_, b)) => b,
                None => {
                    let id = call
                        .get("id")
                        .cloned()
                        .filter(|i| !i.is_null())
                        .unwrap_or(json!(format!("toolu_{oi}")));
                    let b = self.open_block(
                        Open::Tool,
                        json!({"type": "tool_use", "id": id, "name": call["function"]["name"], "input": {}}),
                        &mut out,
                    );
                    self.tool_blocks.push((oi, b));
                    b
                }
            };
            // Arguments for a tool whose block was already closed can't be sent any more.
            if self.open != Some(Open::Tool(block)) {
                continue;
            }
            if let Some(args) = call["function"]["arguments"].as_str().filter(|a| !a.is_empty()) {
                out.push(frame(
                    Some("content_block_delta"),
                    &json!({"type": "content_block_delta", "index": block, "delta": {"type": "input_json_delta", "partial_json": args}})
                        .to_string(),
                ));
            }
        }

        if let Some(r) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(r.to_string());
        }
        out
    }

    /// Close the open block, then `message_delta` + `message_stop`, once.
    pub fn finish(&mut self) -> Vec<String> {
        if self.done {
            return vec![];
        }
        self.done = true;
        let mut out = Vec::new();
        self.start(&mut out);
        self.close_open(&mut out);
        out.push(frame(
            Some("message_delta"),
            &json!({"type": "message_delta",
            "delta": {"stop_reason": openai_stop_to_anthropic(self.finish_reason.as_deref()), "stop_sequence": null},
            "usage": {"input_tokens": self.usage.input, "output_tokens": self.usage.output}})
            .to_string(),
        ));
        out.push(frame(Some("message_stop"), &json!({"type": "message_stop"}).to_string()));
        out
    }
}

/// A finished OpenAI `chat.completion` replayed as stream chunks (text in
/// small pieces, tool calls whole), for answers that weren't streamed.
pub fn openai_response_to_chunks(resp: &Value, include_usage: bool) -> Vec<String> {
    let id = resp["id"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()));
    let model = resp["model"].clone();
    let created = resp["created"].as_i64().unwrap_or_else(|| chrono::Utc::now().timestamp());
    let chunk = |delta: Value, finish: Value| {
        frame(
            None,
            &json!({"id": id, "object": "chat.completion.chunk", "created": created, "model": model,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
            .to_string(),
        )
    };
    let msg = &resp["choices"][0]["message"];
    let mut out = vec![chunk(json!({"role": "assistant", "content": ""}), Value::Null)];
    if let Some(text) = msg["content"].as_str() {
        let chars: Vec<char> = text.chars().collect();
        for piece in chars.chunks(48) {
            out.push(chunk(json!({"content": piece.iter().collect::<String>()}), Value::Null));
        }
    }
    for (i, call) in msg["tool_calls"].as_array().into_iter().flatten().enumerate() {
        out.push(chunk(
            json!({"tool_calls": [{"index": i, "id": call["id"], "type": "function",
                "function": {"name": call["function"]["name"], "arguments": call["function"]["arguments"]}}]}),
            Value::Null,
        ));
    }
    let finish = resp["choices"][0]["finish_reason"].clone();
    out.push(chunk(json!({}), if finish.is_null() { json!("stop") } else { finish }));
    if include_usage && resp["usage"].is_object() {
        out.push(frame(
            None,
            &json!({"id": id, "object": "chat.completion.chunk", "created": created, "model": model, "choices": [],
                "usage": resp["usage"]})
            .to_string(),
        ));
    }
    out.push(frame(None, "[DONE]"));
    out
}

/// A plain-text answer as an OpenAI `chat.completion`.
pub fn openai_text_response(model: &str, text: &str, input: i64, output: i64, finish: &str) -> Value {
    json!({
        "id": format!("chatcmpl-{}", uuid::Uuid::new_v4().simple()),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{"index": 0, "finish_reason": finish, "message": {"role": "assistant", "content": text}}],
        "usage": {"prompt_tokens": input, "completion_tokens": output, "total_tokens": input + output},
    })
}

/// The text of an OpenAI message's `content` (a string or a list of parts).
pub fn openai_content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|p| match p["type"].as_str() {
                Some("text") => p["text"].as_str().unwrap_or("").to_string(),
                Some("image_url") => "[image]".to_string(),
                _ => String::new(),
            })
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// System text, and the conversation as one prompt (CLIs take a single prompt).
pub fn prompt_of(messages: &[Value]) -> (Option<String>, String) {
    let mut system = Vec::new();
    let mut turns: Vec<(String, String)> = Vec::new();
    // Tool results say which call they answer by id; show the tool's name instead.
    let mut call_names = std::collections::HashMap::new();
    for m in messages {
        let text = openai_content_text(&m["content"]);
        match m["role"].as_str() {
            Some("system") | Some("developer") => system.push(text),
            Some("assistant") => {
                let mut t = text;
                for c in m["tool_calls"].as_array().into_iter().flatten() {
                    let name = c["function"]["name"].as_str().unwrap_or("tool");
                    if let Some(id) = c["id"].as_str() {
                        call_names.insert(id.to_string(), name.to_string());
                    }
                    t.push_str(&format!("\n[called {name}({})]", c["function"]["arguments"].as_str().unwrap_or("")));
                }
                turns.push(("Assistant".into(), t));
            }
            Some("tool") => {
                let who = match m["tool_call_id"].as_str().and_then(|id| call_names.get(id)) {
                    Some(n) => format!("Tool result ({n})"),
                    None => "Tool result".into(),
                };
                turns.push((who, text));
            }
            _ => turns.push(("User".into(), text)),
        }
    }
    let system = (!system.is_empty()).then(|| system.join("\n\n"));
    let prompt = if turns.len() == 1 && turns[0].0 == "User" {
        turns.remove(0).1
    } else {
        let mut p = String::from("Here is the conversation so far.\n\n");
        for (who, t) in &turns {
            p.push_str(&format!("{who}: {t}\n\n"));
        }
        if turns.last().is_some_and(|(who, _)| who.starts_with("Tool result")) {
            p.push_str("Continue: use the tool results above to reply to the user, or call another tool.");
        } else {
            p.push_str("Reply to the last User message.");
        }
        p
    };
    (system, prompt)
}

/// Usage seen in a stream that Hydrai passes through without translating.
pub fn sniff_usage(kind: crate::model::ApiKind, event: Option<&str>, data: &str, usage: &mut Usage) {
    let Ok(v) = serde_json::from_str::<Value>(data) else { return };
    match kind {
        crate::model::ApiKind::Openai => {
            if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                usage.input = u["prompt_tokens"].as_i64().unwrap_or(usage.input);
                usage.output = u["completion_tokens"].as_i64().unwrap_or(usage.output);
                usage.cached = usage_cached(u);
            }
        }
        crate::model::ApiKind::Anthropic => {
            let kind = event.or_else(|| v.get("type").and_then(Value::as_str));
            match kind {
                Some("message_start") => {
                    usage.input = usage_input_anthropic(&v["message"]["usage"]);
                    usage.cached = usage_cached(&v["message"]["usage"]);
                }
                Some("message_delta") => {
                    if let Some(o) = v["usage"]["output_tokens"].as_i64() {
                        usage.output = o;
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sse::SseParser;

    fn parse_frames(frames: &[String]) -> Vec<(Option<String>, Value)> {
        let mut p = SseParser::new();
        frames
            .iter()
            .flat_map(|f| p.feed(f.as_bytes()))
            .map(|e| (e.event, serde_json::from_str(&e.data).unwrap_or(json!(e.data))))
            .collect()
    }

    #[test]
    fn openai_request_with_system_images_and_tools_to_anthropic() {
        let req = json!({
            "model": "x", "max_tokens": 100, "temperature": 0.2, "stop": "END", "stream": true,
            "messages": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": [{"type": "text", "text": "What is this?"}, {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,AAAA"}}]},
                {"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "price", "arguments": "{\"coin\":\"BTC\"}"}}]},
                {"role": "tool", "tool_call_id": "call_1", "content": "97000"},
                {"role": "user", "content": "Thanks"}
            ],
            "tools": [{"type": "function", "function": {"name": "price", "description": "Get price", "parameters": {"type": "object", "properties": {"coin": {"type": "string"}}}}}],
            "tool_choice": "required"
        });
        let out = openai_to_anthropic_request(&req, "claude-sonnet-5-5");
        assert_eq!(out["model"], "claude-sonnet-5-5");
        assert_eq!(out["system"], "Be brief.");
        assert_eq!(out["max_tokens"], 100);
        assert_eq!(out["stop_sequences"], json!(["END"]));
        assert_eq!(out["stream"], true);
        assert_eq!(out["tool_choice"], json!({"type": "any"}));
        assert_eq!(out["tools"][0]["input_schema"]["properties"]["coin"]["type"], "string");
        let msgs = out["messages"].as_array().unwrap();
        // user, assistant(tool_use), user(tool_result + "Thanks" merged)
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["content"][1]["source"]["media_type"], "image/jpeg");
        assert_eq!(msgs[1]["content"][0]["type"], "tool_use");
        assert_eq!(msgs[1]["content"][0]["input"]["coin"], "BTC");
        assert_eq!(msgs[2]["content"][0]["type"], "tool_result");
        assert_eq!(msgs[2]["content"][0]["tool_use_id"], "call_1");
        assert_eq!(msgs[2]["content"][1]["text"], "Thanks");
    }

    #[test]
    fn openai_request_defaults_max_tokens() {
        let out = openai_to_anthropic_request(&json!({"messages": [{"role": "user", "content": "hi"}]}), "m");
        assert_eq!(out["max_tokens"], DEFAULT_MAX_TOKENS);
        assert!(out.get("system").is_none());
    }

    #[test]
    fn anthropic_response_with_tool_use_to_openai() {
        let resp = json!({
            "id": "msg_1", "type": "message", "role": "assistant", "stop_reason": "tool_use",
            "content": [{"type": "text", "text": "Checking."}, {"type": "tool_use", "id": "toolu_1", "name": "price", "input": {"coin": "ETH"}}],
            "usage": {"input_tokens": 10, "cache_read_input_tokens": 5, "output_tokens": 7}
        });
        let out = anthropic_to_openai_response(&resp, "claude-free");
        assert_eq!(out["model"], "claude-free");
        assert_eq!(out["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(out["choices"][0]["message"]["content"], "Checking.");
        let call = &out["choices"][0]["message"]["tool_calls"][0];
        assert_eq!(call["function"]["name"], "price");
        assert_eq!(
            serde_json::from_str::<Value>(call["function"]["arguments"].as_str().unwrap()).unwrap(),
            json!({"coin": "ETH"})
        );
        assert_eq!(out["usage"]["prompt_tokens"], 15);
        assert_eq!(out["usage"]["total_tokens"], 22);
    }

    #[test]
    fn anthropic_request_with_tool_results_to_openai() {
        let req = json!({
            "model": "m", "max_tokens": 50, "system": [{"type": "text", "text": "You are Claude Code."}], "stream": true,
            "stop_sequences": ["STOP"],
            "messages": [
                {"role": "user", "content": "Read the file"},
                {"role": "assistant", "content": [{"type": "thinking", "thinking": "hmm"}, {"type": "tool_use", "id": "toolu_9", "name": "Read", "input": {"path": "a.rs"}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_9", "content": [{"type": "text", "text": "fn main(){}"}]}, {"type": "text", "text": "Explain it"}]}
            ],
            "tools": [{"name": "Read", "description": "Read a file", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "tool", "name": "Read"}
        });
        let out = anthropic_to_openai_request(&req, "deepseek-v4");
        let msgs = out["messages"].as_array().unwrap();
        assert_eq!(msgs[0], json!({"role": "system", "content": "You are Claude Code."}));
        assert_eq!(msgs[1]["content"], "Read the file");
        assert_eq!(msgs[2]["role"], "assistant");
        assert!(msgs[2]["content"].is_null());
        assert_eq!(msgs[2]["tool_calls"][0]["function"]["name"], "Read");
        assert_eq!(
            msgs[3],
            json!({"role": "tool", "tool_call_id": "toolu_9", "content": "fn main(){}"})
        );
        assert_eq!(msgs[4], json!({"role": "user", "content": "Explain it"}));
        assert_eq!(out["stop"], json!(["STOP"]));
        assert_eq!(out["stream_options"]["include_usage"], true);
        assert_eq!(out["tools"][0]["function"]["parameters"], json!({"type": "object"}));
        assert_eq!(out["tool_choice"]["function"]["name"], "Read");
    }

    #[test]
    fn openai_response_to_anthropic() {
        let resp = json!({
            "id": "c1", "choices": [{"index": 0, "finish_reason": "length", "message": {"role": "assistant", "content": "Hello",
                "tool_calls": [{"id": "call_2", "type": "function", "function": {"name": "f", "arguments": "not json"}}]}}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 4}
        });
        let out = openai_to_anthropic_response(&resp, "venice/glm");
        assert_eq!(out["type"], "message");
        assert_eq!(out["stop_reason"], "max_tokens");
        assert_eq!(out["content"][0], json!({"type": "text", "text": "Hello"}));
        assert_eq!(out["content"][1]["input"], json!({}), "bad JSON arguments become an empty object");
        assert_eq!(out["usage"], json!({"input_tokens": 3, "output_tokens": 4}));
    }

    #[test]
    fn anthropic_stream_to_openai_chunks() {
        let mut s = AnthropicToOpenaiStream::new("claude-free", true);
        let mut frames = Vec::new();
        frames.extend(s.on_event(
            Some("message_start"),
            r#"{"type":"message_start","message":{"usage":{"input_tokens":12,"output_tokens":1}}}"#,
        ));
        frames.extend(s.on_event(
            Some("content_block_start"),
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        ));
        frames.extend(s.on_event(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#,
        ));
        frames.extend(s.on_event(
            Some("content_block_start"),
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"price","input":{}}}"#,
        ));
        frames.extend(s.on_event(
            Some("content_block_delta"),
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"coin\":"}}"#,
        ));
        frames.extend(s.on_event(
            Some("message_delta"),
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}"#,
        ));
        frames.extend(s.on_event(Some("message_stop"), r#"{"type":"message_stop"}"#));
        frames.extend(s.finish()); // second finish must add nothing

        let evs = parse_frames(&frames);
        assert_eq!(evs[0].1["choices"][0]["delta"]["role"], "assistant");
        assert_eq!(evs[1].1["choices"][0]["delta"]["content"], "Hi");
        assert_eq!(evs[2].1["choices"][0]["delta"]["tool_calls"][0]["function"]["name"], "price");
        assert_eq!(
            evs[3].1["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
            "{\"coin\":"
        );
        assert_eq!(evs[4].1["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(evs[5].1["usage"]["total_tokens"], 21);
        assert_eq!(evs[6].1, json!("[DONE]"));
        assert_eq!(evs.len(), 7);
        assert_eq!(
            s.usage,
            Usage {
                input: 12,
                output: 9,
                cached: 0
            }
        );
    }

    #[test]
    fn openai_stream_to_anthropic_events() {
        let mut s = OpenaiToAnthropicStream::new("deepseek");
        let mut frames = Vec::new();
        frames.extend(s.on_data(r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":""}}]}"#));
        frames.extend(s.on_data(r#"{"choices":[{"index":0,"delta":{"content":"Let me check"}}]}"#));
        frames.extend(s.on_data(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"price","arguments":""}}]}}]}"#,
        ));
        frames.extend(
            s.on_data(r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"coin\":\"BTC\"}"}}]}}]}"#),
        );
        frames.extend(s.on_data(r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#));
        frames.extend(s.on_data(r#"{"choices":[],"usage":{"prompt_tokens":20,"completion_tokens":8}}"#));
        frames.extend(s.on_data("[DONE]"));
        frames.extend(s.finish());

        let names: Vec<String> = parse_frames(&frames).iter().map(|(e, _)| e.clone().unwrap_or_default()).collect();
        assert_eq!(
            names,
            vec![
                "message_start",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "message_delta",
                "message_stop"
            ]
        );
        let evs = parse_frames(&frames);
        assert_eq!(evs[2].1["delta"]["text"], "Let me check");
        assert_eq!(evs[4].1["content_block"]["name"], "price");
        assert_eq!(evs[4].1["index"], 1);
        assert_eq!(evs[5].1["delta"]["partial_json"], "{\"coin\":\"BTC\"}");
        assert_eq!(evs[7].1["delta"]["stop_reason"], "tool_use");
        assert_eq!(evs[7].1["usage"]["output_tokens"], 8);
    }

    #[test]
    fn text_after_tool_and_second_tool_close_previous_block() {
        let mut s = OpenaiToAnthropicStream::new("m");
        let mut frames = Vec::new();
        frames.extend(s.on_data(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"one","arguments":"{}"}}]}}]}"#,
        ));
        frames.extend(s.on_data(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"b","function":{"name":"two","arguments":"{}"}}]}}]}"#,
        ));
        frames.extend(s.on_data(r#"{"choices":[{"index":0,"delta":{"content":"done"}}]}"#));
        frames.extend(s.finish());
        let evs = parse_frames(&frames);
        // Never two blocks open at once: every start follows a stop of the previous index.
        let mut open: Option<i64> = None;
        for (e, v) in &evs {
            match e.as_deref() {
                Some("content_block_start") => {
                    assert!(open.is_none(), "block opened while {open:?} still open");
                    open = v["index"].as_i64();
                }
                Some("content_block_stop") => {
                    assert_eq!(open, v["index"].as_i64());
                    open = None;
                }
                Some("content_block_delta") => assert_eq!(open, v["index"].as_i64()),
                _ => {}
            }
        }
        assert!(open.is_none());
        assert_eq!(evs.iter().filter(|(e, _)| e.as_deref() == Some("content_block_start")).count(), 3);
    }

    #[test]
    fn openai_stream_error_becomes_anthropic_error_event() {
        let mut s = OpenaiToAnthropicStream::new("m");
        let mut frames = s.on_data(r#"{"choices":[{"index":0,"delta":{"content":"hi"}}]}"#);
        frames.extend(s.on_data(r#"{"error":{"message":"overloaded"}}"#));
        frames.extend(s.finish());
        let evs = parse_frames(&frames);
        let last = evs.last().unwrap();
        assert_eq!(last.0.as_deref(), Some("error"));
        assert_eq!(last.1["error"]["message"], "overloaded");
        assert!(!evs.iter().any(|(e, _)| e.as_deref() == Some("message_stop")));
    }

    #[test]
    fn anthropic_stream_usage_chunk_only_when_asked_and_error_has_no_done() {
        let mut s = AnthropicToOpenaiStream::new("m", false);
        let evs = parse_frames(&s.finish());
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].1, json!("[DONE]"));

        let mut s = AnthropicToOpenaiStream::new("m", true);
        let mut frames = s.on_event(
            Some("error"),
            r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        );
        frames.extend(s.finish());
        let evs = parse_frames(&frames);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].1["error"]["message"], "busy");
    }

    #[test]
    fn temperature_is_clamped_and_top_p_dropped() {
        let out = openai_to_anthropic_request(
            &json!({"temperature": 1.7, "top_p": 0.9, "messages": [{"role": "user", "content": "hi"}]}),
            "m",
        );
        assert_eq!(out["temperature"], 1.0);
        assert!(out.get("top_p").is_none());
        let out = openai_to_anthropic_request(&json!({"top_p": 0.9, "messages": [{"role": "user", "content": "hi"}]}), "m");
        assert_eq!(out["top_p"], 0.9);
    }

    #[test]
    fn full_response_replays_as_a_stream() {
        let resp = openai_text_response("m", &"x".repeat(100), 3, 4, "stop");
        let evs = parse_frames(&openai_response_to_chunks(&resp, true));
        let text: String = evs
            .iter()
            .filter_map(|(_, v)| v["choices"][0]["delta"]["content"].as_str())
            .collect();
        assert_eq!(text, "x".repeat(100));
        assert_eq!(evs[evs.len() - 2].1["usage"]["total_tokens"], 7);
        assert_eq!(evs.last().unwrap().1, json!("[DONE]"));
        // And through the Anthropic translator, for Anthropic callers.
        let mut t = OpenaiToAnthropicStream::new("m");
        let mut frames = Vec::new();
        for f in openai_response_to_chunks(&resp, true) {
            for e in crate::sse::SseParser::new().feed(f.as_bytes()) {
                frames.extend(t.on_data(&e.data));
            }
        }
        frames.extend(t.finish());
        let names: Vec<_> = parse_frames(&frames).into_iter().filter_map(|(e, _)| e).collect();
        assert_eq!(names.first().map(String::as_str), Some("message_start"));
        assert_eq!(names.last().map(String::as_str), Some("message_stop"));
    }

    #[test]
    fn empty_openai_stream_still_closes_properly() {
        let mut s = OpenaiToAnthropicStream::new("m");
        let evs = parse_frames(&s.finish());
        let names: Vec<_> = evs.iter().map(|(e, _)| e.clone().unwrap()).collect();
        assert_eq!(names, vec!["message_start", "message_delta", "message_stop"]);
    }

    #[test]
    fn sniffs_usage_in_passthrough_streams() {
        let mut u = Usage::default();
        sniff_usage(
            crate::model::ApiKind::Anthropic,
            Some("message_start"),
            r#"{"message":{"usage":{"input_tokens":5}}}"#,
            &mut u,
        );
        sniff_usage(
            crate::model::ApiKind::Anthropic,
            Some("message_delta"),
            r#"{"usage":{"output_tokens":6}}"#,
            &mut u,
        );
        assert_eq!(
            u,
            Usage {
                input: 5,
                output: 6,
                cached: 0
            }
        );
        let mut o = Usage::default();
        sniff_usage(
            crate::model::ApiKind::Openai,
            None,
            r#"{"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":2}}"#,
            &mut o,
        );
        assert_eq!(
            o,
            Usage {
                input: 1,
                output: 2,
                cached: 0
            }
        );
    }
}
