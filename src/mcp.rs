//! The MCP hub: one MCP address (`/mcp`) for every tool.
//!
//! Hydrai connects to the MCP servers you add (Streamable HTTP), and serves
//! all their tools to any MCP client — Claude Code, Cursor, agents — named
//! `<server>__<tool>`, behind a Hydrai key. Each key can be limited to some
//! tools. Hydrai adds its own tools too: `hydrai__ask` (ask any model or
//! blend) and `hydrai__ask_agent` (hand a job to an agent).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::app::AppState;
use crate::model::{ApiKey, ApiKind, Resource};
use crate::proxy;
use crate::sse::SseParser;

pub const PROTOCOL: &str = "2025-06-18";
pub(crate) const SUPPORTED: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const TOOLS_TTL: Duration = Duration::from_secs(60);
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
pub const SEP: &str = "__";
const MAX_BATCH: usize = 20;
/// JSON-RPC ids for upstream calls: unique, since calls share a session.
static NEXT_ID: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);

/// Connections to upstream MCP servers: session ids and a short tool cache.
#[derive(Default)]
pub struct Hub {
    sessions: Mutex<HashMap<String, String>>,
    tools: Mutex<HashMap<String, (Instant, Vec<Value>)>>,
}

impl Hub {
    /// Forget a server's session and tools (after it was edited or deleted).
    pub async fn forget(&self, server: &str) {
        self.sessions.lock().await.remove(server);
        self.tools.lock().await.remove(server);
    }
}

// ───────────────────────── client: talking to MCP servers ─────────────────────────

fn request(state: &AppState, server: &Resource, body: &Value, session: Option<&str>) -> Result<reqwest::RequestBuilder> {
    let url = server.str("url").context("this MCP server has no url")?;
    let mut rb = state
        .http
        .post(url)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", PROTOCOL)
        .json(body)
        .timeout(CALL_TIMEOUT);
    if let Some(t) = server.secret("token") {
        rb = rb.bearer_auth(t);
    }
    for (k, v) in server.spec["headers"].as_object().into_iter().flatten() {
        if let Some(v) = v.as_str() {
            rb = rb.header(k.as_str(), v);
        }
    }
    if let Some(s) = session {
        rb = rb.header("mcp-session-id", s);
    }
    Ok(rb)
}

/// The JSON-RPC answer with this id, from a JSON body or an SSE stream.
async fn read_reply(resp: reqwest::Response, id: i64) -> Result<Value> {
    let is_sse = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|c| c.starts_with("text/event-stream"));
    if !is_sse {
        let v: Value = resp.json().await.context("unreadable MCP answer")?;
        return Ok(v);
    }
    let mut parser = SseParser::new();
    let mut stream = resp.bytes_stream();
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        for ev in parser.feed(&chunk?) {
            if let Ok(v) = serde_json::from_str::<Value>(&ev.data) {
                // A reply, not a request the server sends us with the same id.
                if v["id"].as_i64() == Some(id) && (v.get("result").is_some() || v.get("error").is_some()) {
                    return Ok(v);
                }
            }
        }
    }
    bail!("the MCP server closed the stream without answering")
}

async fn initialize(state: &AppState, server: &Resource) -> Result<Option<String>> {
    let body = json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
        "protocolVersion": PROTOCOL, "capabilities": {},
        "clientInfo": {"name": "hydrai", "version": env!("CARGO_PKG_VERSION")}}});
    let resp = request(state, server, &body, None)?
        .send()
        .await
        .map_err(|e| anyhow!(proxy::describe(e)))?;
    if !resp.status().is_success() {
        bail!("{} answered {} to initialize", server.name, resp.status().as_u16());
    }
    let session = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let reply = read_reply(resp, 0).await?;
    if let Some(e) = reply.get("error") {
        bail!("{} refused to start: {}", server.name, e["message"].as_str().unwrap_or("error"));
    }
    let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let _ = request(state, server, &note, session.as_deref())?.send().await;
    Ok(session)
}

/// One JSON-RPC call to an upstream server; starts (or restarts) the session as needed.
pub async fn rpc(state: &AppState, server: &Resource, method: &str, params: Value) -> Result<Value> {
    for attempt in 0..2 {
        let session = {
            let known = state.mcp.sessions.lock().await.get(&server.name).cloned();
            match known {
                Some(s) => Some(s),
                None => {
                    let s = initialize(state, server).await?;
                    // An empty string remembers "started, but the server keeps no session".
                    state
                        .mcp
                        .sessions
                        .lock()
                        .await
                        .insert(server.name.clone(), s.clone().unwrap_or_default());
                    s
                }
            }
        };
        let session = session.filter(|s| !s.is_empty());
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let resp = request(state, server, &body, session.as_deref())?
            .send()
            .await
            .map_err(|e| anyhow!(proxy::describe(e)))?;
        // Session expired: start again once.
        if resp.status() == StatusCode::NOT_FOUND && session.is_some() && attempt == 0 {
            state.mcp.sessions.lock().await.remove(&server.name);
            continue;
        }
        if !resp.status().is_success() {
            let code = resp.status().as_u16();
            let text: String = resp.text().await.unwrap_or_default().chars().take(200).collect();
            bail!("{} answered {code}: {text}", server.name);
        }
        let reply = read_reply(resp, id).await?;
        if let Some(e) = reply.get("error") {
            bail!("{}: {}", server.name, e["message"].as_str().unwrap_or("error"));
        }
        return Ok(reply["result"].clone());
    }
    bail!("{}: could not keep a session", server.name)
}

/// A server's tools (cached for a minute), as the server names them.
pub async fn server_tools(state: &AppState, server: &Resource) -> Result<Vec<Value>> {
    if let Some((at, tools)) = state.mcp.tools.lock().await.get(&server.name) {
        if at.elapsed() < TOOLS_TTL {
            return Ok(tools.clone());
        }
    }
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let params = match &cursor {
            Some(c) => json!({"cursor": c}),
            None => json!({}),
        };
        let r = rpc(state, server, "tools/list", params).await?;
        tools.extend(r["tools"].as_array().cloned().unwrap_or_default());
        cursor = r["nextCursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    state
        .mcp
        .tools
        .lock()
        .await
        .insert(server.name.clone(), (Instant::now(), tools.clone()));
    Ok(tools)
}

// ───────────────────────── the hub: every tool, one list ─────────────────────────

fn tool(name: &str, description: &str, schema: Value) -> Value {
    json!({"name": name, "description": description, "inputSchema": schema})
}

async fn builtin_tools(state: &AppState, key: &ApiKey) -> Vec<Value> {
    let mut models: Vec<String> = state.store.routes().await.unwrap_or_default().into_iter().map(|r| r.name).collect();
    models.extend(
        state
            .store
            .resources("blend")
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|b| b.enabled)
            .map(|b| b.name),
    );
    let hint = if models.is_empty() {
        "a route, blend or provider/model name".to_string()
    } else {
        format!("for example: {}", models.iter().take(12).cloned().collect::<Vec<_>>().join(", "))
    };
    let mut out = vec![tool(
        "hydrai__ask",
        "Ask another AI model (or a Hydrai blend) and get its answer. Use it for a second opinion, or a model that is better at the job.",
        json!({"type": "object", "properties": {
            "model": {"type": "string", "description": format!("Which model: {hint}")},
            "prompt": {"type": "string", "description": "What to ask"},
            "system": {"type": "string", "description": "Optional instructions for that model"}
        }, "required": ["model", "prompt"]}),
    )];
    let agents: Vec<Resource> = state
        .store
        .resources("agent")
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.enabled && key.allows_agent(&a.name))
        .collect();
    if !agents.is_empty() {
        let list = agents
            .iter()
            .map(|a| format!("{} ({})", a.name, a.str("role").unwrap_or("agent")))
            .collect::<Vec<_>>()
            .join("; ");
        out.push(tool(
            "hydrai__ask_agent",
            &format!("Hand a job to one of Hydrai's agents; it can use its own tools and returns its result. Agents: {list}"),
            json!({"type": "object", "properties": {
                // No enum: clients cache tool lists, and a fixed list would hide agents added later.
                "agent": {"type": "string", "description": format!("The agent's name. Agents right now: {}", agents.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "))},
                "task": {"type": "string", "description": "The job, with everything the agent needs to know"},
                "session": {"type": "string", "description": "Optional: any name for this conversation. Use the same name again to continue it; the agent then remembers what was said."}
            }, "required": ["agent", "task"]}),
        ));
    }
    if crate::desks::allowed(state, key).await {
        out.extend(crate::desks::tools("hydrai__", false));
    }
    out
}

/// Every tool this key may use: Hydrai's own, then each enabled server's.
pub async fn list_tools(state: &AppState, key: &ApiKey) -> Vec<Value> {
    let mut out: Vec<Value> = builtin_tools(state, key).await;
    out.extend(crate::code::tools(state).await);
    let servers: Vec<Resource> = state
        .store
        .resources("mcp")
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.enabled)
        .collect();
    let lists = futures_util::future::join_all(servers.iter().map(|s| server_tools(state, s))).await;
    for (s, list) in servers.iter().zip(lists) {
        match list {
            Ok(tools) => {
                for mut t in tools {
                    let name = format!("{}{SEP}{}", s.name, t["name"].as_str().unwrap_or(""));
                    t["name"] = json!(name);
                    out.push(t);
                }
            }
            Err(e) => tracing::warn!(server = %s.name, error = %e, "MCP server did not list its tools"),
        }
    }
    out.retain(|t| may_use(key, t["name"].as_str().unwrap_or("")));
    out
}

/// The key's tool list, except the desk tools: the owner's desk switch
/// decides those.
fn may_use(key: &ApiKey, name: &str) -> bool {
    key.allows_tool(name) || name.starts_with("hydrai__desk_")
}

pub(crate) fn text_result(text: impl Into<String>, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text.into()}], "isError": is_error})
}

/// Run one tool by its hub name. Errors come back as a tool result with
/// `isError`, so the model can read them and try something else.
pub async fn call_tool(state: &AppState, key: &ApiKey, name: &str, args: Value, by: &str) -> Value {
    let started = Instant::now();
    let result = if !may_use(key, name) {
        text_result(format!("this key may not use the tool \"{name}\""), true)
    } else {
        run_tool(state, key, name, args).await
    };
    state.emit(json!({
        "type": "tool", "tool": name, "by": by,
        "ok": result["isError"] != true, "ms": started.elapsed().as_millis() as u64,
    }));
    result
}

async fn run_tool(state: &AppState, key: &ApiKey, name: &str, args: Value) -> Value {
    if let Some(tool) = name.strip_prefix("hydrai__") {
        let by = match crate::outside::agent_of_key(state, key).await {
            Some(agent) => agent,
            None => key.name.clone(),
        };
        if let Some(r) = crate::desks::call(state, key, &by, tool, &args).await {
            return r;
        }
    }
    match name {
        "hydrai__ask" => {
            let (Some(model), Some(prompt)) = (args["model"].as_str(), args["prompt"].as_str()) else {
                return text_result("model and prompt are required", true);
            };
            let mut messages = Vec::new();
            if let Some(s) = args["system"].as_str().filter(|s| !s.is_empty()) {
                messages.push(json!({"role": "system", "content": s}));
            }
            messages.push(json!({"role": "user", "content": prompt}));
            match proxy::complete(state, key, &HeaderMap::new(), json!({"messages": messages}), model).await {
                Ok(a) => text_result(a["choices"][0]["message"]["content"].as_str().unwrap_or(""), false),
                Err(e) => text_result(e, true),
            }
        }
        "hydrai__ask_agent" => {
            let (Some(agent), Some(task)) = (args["agent"].as_str(), args["task"].as_str()) else {
                return text_result("agent and task are required", true);
            };
            let session = args["session"].as_str().filter(|s| !s.trim().is_empty());
            match crate::agents::run_named(state, key, agent, task, "mcp", session).await {
                Ok(text) => crate::files::result(state, text, crate::files::Show::Original).await,
                Err(e) => text_result(e, true),
            }
        }
        _ if name.starts_with(crate::code::PREFIX) => {
            let tool = &name[crate::code::PREFIX.len()..];
            if tool == "check" {
                if let Some(p) = crate::projects::project(state, args["project"].as_str().unwrap_or("")).await {
                    return match crate::projects::check(state, &p, &args).await {
                        Ok(text) => text_result(text, false),
                        Err(e) => text_result(e, true),
                    };
                }
            }
            let wait = match tool {
                "check" => crate::drafts::CHECK_WAIT + Duration::from_secs(20),
                _ => Duration::from_secs(60),
            };
            match crate::code::ask_runner(state, tool, &args, wait).await {
                Ok(text) => text_result(text, false),
                Err(e) => text_result(e, true),
            }
        }
        _ => {
            let servers = state.store.resources("mcp").await.unwrap_or_default();
            let Some((server, tool)) = servers
                .iter()
                .filter(|s| s.enabled)
                .find_map(|s| name.strip_prefix(&format!("{}{SEP}", s.name)).map(|t| (s, t)))
            else {
                return text_result(format!("no tool named \"{name}\""), true);
            };
            match rpc(state, server, "tools/call", json!({"name": tool, "arguments": args})).await {
                Ok(r) => r,
                Err(e) => text_result(e.to_string(), true),
            }
        }
    }
}

// ───────────────────────── server: the /mcp address ─────────────────────────

pub(crate) fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

async fn handle_one(state: &AppState, key: &ApiKey, msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone(); // notifications get no answer
    let method = msg["method"].as_str().unwrap_or("");
    let params = &msg["params"];
    let result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or(PROTOCOL);
            let version = if SUPPORTED.contains(&asked) { asked } else { PROTOCOL };
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "hydrai", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Hydrai: every tool from the MCP servers its owner connected, named <server>__<tool>, plus hydrai__ask to ask any AI model and hydrai__ask_agent to hand work to an agent.",
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": list_tools(state, key).await}),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(rpc_error(&id, -32602, "tools/call needs a name"));
            };
            let by = key.source.clone().unwrap_or_else(|| format!("key {}", key.name));
            call_tool(state, key, name, params["arguments"].clone(), &by).await
        }
        "resources/list" => json!({"resources": []}),
        "prompts/list" => json!({"prompts": []}),
        _ => return Some(rpc_error(&id, -32601, &format!("method not found: {method}"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

pub async fn serve(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    // Same key checks and limits as the model endpoints.
    let key = match crate::outlets::admit(&state, &headers, ApiKind::Openai).await {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, Json(rpc_error(&Value::Null, -32700, "parse error"))).into_response();
    };
    match msg {
        Value::Array(batch) => {
            if batch.len() > MAX_BATCH {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(rpc_error(&Value::Null, -32600, "too many messages in one batch")),
                )
                    .into_response();
            }
            let mut out = Vec::new();
            for m in &batch {
                if let Some(r) = handle_one(&state, &key, m).await {
                    out.push(r);
                }
            }
            if out.is_empty() {
                StatusCode::ACCEPTED.into_response()
            } else {
                Json(Value::Array(out)).into_response()
            }
        }
        m => match handle_one(&state, &key, &m).await {
            Some(r) => Json(r).into_response(),
            None => StatusCode::ACCEPTED.into_response(),
        },
    }
}

/// Hydrai's MCP is stateless request/response; there is no server-sent stream.
pub async fn no_stream() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, "this MCP server answers POST requests only").into_response()
}

pub async fn end_session() -> StatusCode {
    StatusCode::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn notifications_get_no_answer_and_unknown_methods_an_error() {
        let state = AppState::new(
            std::sync::Arc::new(crate::store::MemStore::default()),
            std::sync::Arc::new(crate::limits::MemLimiter::default()),
            "x".repeat(32),
        );
        let key = ApiKey::internal(uuid::Uuid::nil(), "test");
        assert!(
            handle_one(&state, &key, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await
                .is_none()
        );
        let r = handle_one(&state, &key, &json!({"jsonrpc": "2.0", "id": 4, "method": "nope"}))
            .await
            .unwrap();
        assert_eq!(r["error"]["code"], -32601);
        let r = handle_one(
            &state,
            &key,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}),
        )
        .await
        .unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
    }
}
