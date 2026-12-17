//! Agents: a model with instructions and tools that works until a job is done.
//!
//! An agent is a `resources` row of kind `agent`:
//! `{"role": "researcher", "model": "smart", "instructions": "...",
//!   "tools": ["search__*", "hydrai__ask_agent"], "max_steps": 8, "a2a": true}`
//! Its tools come from the MCP hub, so an agent can use any connected tool —
//! and other agents, through `hydrai__ask_agent`. Every step shows in the
//! dashboard's Live view.
//!
//! A2A: agents marked `a2a` are offered to other agent systems at
//! `/.well-known/agent-card.json` and `/a2a/{agent}`.
//!
//! Outside agents (`connect`: openai, nanobot or a2a) live elsewhere; Hydrai
//! sends them the job instead of running it. See `outside.rs`.
//!
//! Sessions: a caller may name a `session` to keep talking to an agent; the
//! agent then sees the earlier messages of that session.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::app::AppState;
use crate::model::{ApiKey, ApiKind, Resource};
use crate::outside::{self, connect_kind};
use crate::{mcp, proxy};

const MAX_NESTING: usize = 3;
const DEFAULT_STEPS: u64 = 8;
const MAX_STEPS: u64 = 30;

/// Which hub tools an agent may use: its own list of names or `prefix*` patterns.
fn agent_allows(agent: &Resource, tool: &str) -> bool {
    agent.spec["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str())
        .any(|p| match p.strip_suffix('*') {
            Some(prefix) => tool.starts_with(prefix),
            None => p == tool,
        })
}

/// OpenAI function names allow only letters, digits, `_` and `-`.
fn function_name(tool: &str) -> String {
    let mut s: String = tool
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    s.truncate(64);
    s
}

pub fn validate(spec: &Value) -> Result<(), String> {
    let url = spec["url"].as_str().unwrap_or("");
    let connect = match spec["connect"].as_str().unwrap_or("") {
        "" if !url.is_empty() => "a2a",
        c => c,
    };
    match connect {
        "" => {
            if spec["model"].as_str().unwrap_or("").is_empty() {
                return Err("an agent needs a model, or a way to connect to an outside agent".into());
            }
            if let Some(n) = spec.get("max_steps") {
                if n.as_u64().map_or(true, |n| n == 0 || n > MAX_STEPS) {
                    return Err(format!("max_steps must be 1–{MAX_STEPS}"));
                }
            }
            if spec.get("tools").is_some_and(|t| !t.is_array()) {
                return Err("tools must be a list of tool names".into());
            }
        }
        "a2a" | "openai" => {
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err("the address must start with http:// or https://".into());
            }
        }
        "nanobot" => {
            if !(url.starts_with("ws://") || url.starts_with("wss://")) {
                return Err("a nanobot address must start with ws:// or wss://".into());
            }
        }
        "app" => {
            if spec["key"].as_str().map_or(true, |k| uuid::Uuid::parse_str(k).is_err()) {
                return Err("key must be the key id of a connected app".into());
            }
        }
        _ => return Err("connect must be openai, nanobot, a2a or app".into()),
    }
    if spec
        .get("memory")
        .is_some_and(|m| !matches!(m.as_str(), Some("hydrai") | Some("agent")))
    {
        return Err("memory must be hydrai or agent".into());
    }
    if let Some(k) = spec["caller_key"].as_str().filter(|k| !k.is_empty()) {
        if uuid::Uuid::parse_str(k).is_err() {
            return Err("caller_key must be a key id".into());
        }
    }
    Ok(())
}

/// "agent a › agent b": who is working, so nesting can be seen and capped.
fn chain_of(key: &ApiKey) -> Vec<String> {
    key.source
        .as_deref()
        .and_then(|s| s.strip_prefix("agent "))
        .map(|s| s.split(" › ").map(str::to_string).collect())
        .unwrap_or_default()
}

type Boxed<'a> = Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

/// Run the agent called `name` on `task`. `by` says who asked (for the Live
/// view); `session` keeps a conversation with the agent going.
pub fn run_named<'a>(
    state: &'a AppState,
    key: &'a ApiKey,
    name: &'a str,
    task: &'a str,
    by: &'a str,
    session: Option<&'a str>,
) -> Boxed<'a> {
    Box::pin(async move {
        let agent = match state.store.resource("agent", name).await {
            Ok(Some(a)) if a.enabled && key.allows_agent(name) => a,
            Ok(_) => {
                // Name the agents there are, so a caller with an old tool list can fix its call.
                let names: Vec<String> = state
                    .store
                    .resources("agent")
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|a| a.enabled && key.allows_agent(&a.name))
                    .map(|a| a.name)
                    .collect();
                return Err(format!("no agent named \"{name}\"; agents: {}", names.join(", ")));
            }
            Err(e) => return Err(e.to_string()),
        };
        let mut chain = chain_of(key);
        // An outside agent calling in with its own key: carry on the chain of
        // the job Hydrai has open at it, or start a chain with it.
        if chain.is_empty() {
            if let Some(caller) = outside::agent_of_key(state, key).await {
                chain = state.jobs.chain_for(&caller, name).unwrap_or_else(|| vec![caller]);
            }
        }
        let from = chain.last().cloned().unwrap_or_else(|| by.to_string());
        // Stopped hand-offs show in Live too, so the safety can be seen working.
        // The error tells the agent plainly not to try again: agents that
        // retry a refused hand-off burn their whole time limit on it.
        let blocked = |why: String| {
            state.emit(json!({"type": "agent", "phase": "blocked", "agent": name, "from": from, "text": why}));
            Err(format!(
                "{why}. This hand-off is not allowed: do not retry it, finish the job without {name}."
            ))
        };
        if chain.len() >= MAX_NESTING {
            return blocked("agents are handing work to each other too deeply".into());
        }
        if chain.iter().any(|a| a == name) {
            return blocked(format!("{name} is already working on this job"));
        }
        if !chain.is_empty() && !state.jobs.allow_pair(&from, name) {
            return blocked(format!(
                "{from} has asked {name} too often in the last minute (limit {})",
                outside::PAIR_PER_MINUTE
            ));
        }
        let mut next = chain.clone();
        next.push(name.to_string());
        let inner = ApiKey {
            source: Some(format!("agent {}", next.join(" › "))),
            ..key.clone()
        };
        let _open = state.jobs.open(name, &next);
        state.emit(json!({"type": "agent", "phase": "start", "agent": name, "from": from,
            "kind": connect_kind(&agent), "text": clip(task, 280)}));
        let past = outside::history(state, &agent, key, session).await;
        let out = match connect_kind(&agent) {
            "a2a" => send_remote(state, &agent, task, &next, session).await,
            "openai" => outside::send_openai(state, &agent, task, past, session, &next).await,
            "nanobot" => outside::send_nanobot(&agent, task, session).await,
            "app" => crate::wake::send(state, &agent, if by == "mcp" && chain.is_empty() { &key.name } else { &from }, task).await,
            _ => tool_loop(state, &inner, &agent, task, past).await,
        };
        match &out {
            Ok(text) => {
                outside::remember(state, &agent, key, session, task, text).await;
                state.emit(json!({"type": "agent", "phase": "done", "agent": name, "from": from, "text": clip(text, 280)}))
            }
            Err(e) => state.emit(json!({"type": "agent", "phase": "error", "agent": name, "from": from, "text": clip(e, 280)})),
        }
        out
    })
}

fn clip(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        out.push('…');
    }
    out
}

async fn tool_loop(state: &AppState, key: &ApiKey, agent: &Resource, task: &str, past: Vec<Value>) -> Result<String, String> {
    let model = agent.str("model").ok_or("this agent has no model")?;
    let steps = agent.spec["max_steps"].as_u64().unwrap_or(DEFAULT_STEPS).clamp(1, MAX_STEPS);
    // The agent's tools, as OpenAI functions; remember the hub name behind each.
    let mut by_function: HashMap<String, String> = HashMap::new();
    let mut functions = Vec::new();
    for t in mcp::list_tools(state, key).await {
        let name = t["name"].as_str().unwrap_or("").to_string();
        // An agent never gets itself as a tool target, and only its listed tools.
        if !agent_allows(agent, &name) {
            continue;
        }
        let mut f = function_name(&name);
        while by_function.contains_key(&f) {
            f = format!("{}_", &f[..f.len().min(62)]);
        }
        functions.push(json!({"type": "function", "function": {
            "name": f, "description": t["description"].as_str().unwrap_or(""),
            "parameters": if t["inputSchema"].is_object() { t["inputSchema"].clone() } else { json!({"type": "object"}) }}}));
        by_function.insert(f, name);
    }
    let mut system = agent
        .str("instructions")
        .unwrap_or("You are a helpful agent. Finish the job, then reply with the result.")
        .to_string();
    if let Some(role) = agent.str("role") {
        system = format!("You are {} ({role}).\n\n{system}", agent.name);
    }
    let mut messages = vec![json!({"role": "system", "content": system})];
    messages.extend(past);
    messages.push(json!({"role": "user", "content": task}));
    for _ in 0..steps {
        let mut body = json!({"messages": messages});
        if !functions.is_empty() {
            body["tools"] = json!(functions);
        }
        let answer = proxy::complete(state, key, &HeaderMap::new(), body, model).await?;
        let msg = answer["choices"][0]["message"].clone();
        let calls = msg["tool_calls"].as_array().cloned().unwrap_or_default();
        if calls.is_empty() {
            return Ok(msg["content"].as_str().unwrap_or("").to_string());
        }
        messages.push(json!({"role": "assistant", "content": msg["content"], "tool_calls": calls}));
        for c in &calls {
            let f = c["function"]["name"].as_str().unwrap_or("");
            let args: Value = serde_json::from_str(c["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
            let result = match by_function.get(f) {
                Some(tool) => mcp::call_tool(state, key, tool, args, &format!("agent {}", agent.name)).await,
                None => json!({"content": [{"type": "text", "text": format!("no tool named {f}")}], "isError": true}),
            };
            messages.push(json!({"role": "tool", "tool_call_id": c["id"], "content": result_text(&result)}));
        }
    }
    Err(format!("{} used all {steps} steps without finishing", agent.name))
}

/// A tool result as plain text for the model.
fn result_text(r: &Value) -> String {
    let mut parts: Vec<String> = r["content"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| match c["type"].as_str() {
            Some("text") => c["text"].as_str().unwrap_or("").to_string(),
            Some(other) => format!("[{other}]"),
            None => String::new(),
        })
        .collect();
    if parts.is_empty() && !r["structuredContent"].is_null() {
        parts.push(r["structuredContent"].to_string());
    }
    let text = parts.join("\n");
    let text: String = text.chars().take(20_000).collect();
    if r["isError"] == true {
        format!("Tool error: {text}")
    } else {
        text
    }
}

// ───────────────────────── A2A ─────────────────────────

/// The text in an A2A reply: a message, or a task's artifacts / status message.
fn a2a_text(result: &Value) -> String {
    let parts_text = |parts: &Value| -> Vec<String> {
        parts
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["text"].as_str().map(str::to_string))
            .collect()
    };
    let mut out = parts_text(&result["parts"]);
    for a in result["artifacts"].as_array().into_iter().flatten() {
        out.extend(parts_text(&a["parts"]));
    }
    if out.is_empty() {
        out.extend(parts_text(&result["status"]["message"]["parts"]));
    }
    out.join("\n")
}

/// Header that carries "who is already working on this job" across A2A hops,
/// so agents that point at each other can't call round in circles.
pub const CHAIN_HEADER: &str = "x-hydrai-chain";

async fn send_remote(state: &AppState, agent: &Resource, task: &str, chain: &[String], session: Option<&str>) -> Result<String, String> {
    let url = agent.str("url").ok_or("no url")?;
    let mut message = json!({"role": "user", "kind": "message", "messageId": uuid::Uuid::new_v4().to_string(),
        "parts": [{"kind": "text", "text": task}]});
    // A2A agents keep their own memory per context.
    if let Some(s) = session {
        message["contextId"] = json!(format!("hydrai-{s}"));
    }
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "message/send", "params": {"message": message}});
    let mut rb = state
        .http
        .post(url)
        .json(&body)
        .header(CHAIN_HEADER, chain.join(","))
        .timeout(outside::JOB_TIMEOUT);
    if let Some(t) = agent.secret("token") {
        rb = rb.bearer_auth(t);
    }
    let resp = rb.send().await.map_err(|e| format!("{}: {}", agent.name, proxy::describe(e)))?;
    let status = resp.status();
    let v: Value = resp
        .json()
        .await
        .map_err(|_| format!("{}: unreadable A2A answer ({status})", agent.name))?;
    if let Some(e) = v.get("error") {
        return Err(format!("{}: {}", agent.name, e["message"].as_str().unwrap_or("error")));
    }
    let text = a2a_text(&v["result"]);
    if text.is_empty() {
        return Err(format!("{} answered without text", agent.name));
    }
    Ok(text)
}

fn base_url(headers: &HeaderMap) -> String {
    if let Ok(u) = std::env::var("HYDRAI_PUBLIC_URL") {
        if !u.is_empty() {
            return u.trim_end_matches('/').to_string();
        }
    }
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get("host"))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost:7733");
    let proto = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).unwrap_or("http");
    format!("{proto}://{host}")
}

fn card(base: &str, name: &str, description: &str, skills: Vec<Value>) -> Value {
    json!({
        "protocolVersion": "0.3.0",
        "name": name,
        "description": description,
        "url": base,
        "preferredTransport": "JSONRPC",
        "version": env!("CARGO_PKG_VERSION"),
        "capabilities": {"streaming": false, "pushNotifications": false},
        "defaultInputModes": ["text/plain"],
        "defaultOutputModes": ["text/plain"],
        "securitySchemes": {"hydrai": {"type": "http", "scheme": "bearer"}},
        "security": [{"hydrai": []}],
        "skills": skills,
    })
}

fn skill(a: &Resource) -> Value {
    json!({"id": a.name, "name": a.name, "description": a.str("role").unwrap_or("agent"), "tags": ["hydrai"]})
}

async fn shared(state: &AppState) -> Vec<Resource> {
    state
        .store
        .resources("agent")
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.enabled && a.spec["a2a"] == true)
        .collect()
}

/// `/.well-known/agent-card.json`: Hydrai's shared agents, as skills.
pub async fn hub_card(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let agents = shared(&state).await;
    if agents.is_empty() {
        return (StatusCode::NOT_FOUND, "no agents are shared over A2A").into_response();
    }
    let base = base_url(&headers);
    let url = format!("{base}/a2a/{}", agents[0].name);
    Json(card(
        &url,
        "Hydrai",
        "Agents on this Hydrai. Each skill is an agent at /a2a/<skill id>.",
        agents.iter().map(skill).collect(),
    ))
    .into_response()
}

/// `/a2a/{agent}/.well-known/agent-card.json`: one agent's own card.
pub async fn agent_card(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>) -> Response {
    let Some(a) = shared(&state).await.into_iter().find(|a| a.name == name) else {
        return (StatusCode::NOT_FOUND, "no such shared agent").into_response();
    };
    let url = format!("{}/a2a/{}", base_url(&headers), a.name);
    Json(card(&url, &a.name, a.str("role").unwrap_or("agent"), vec![skill(&a)])).into_response()
}

fn a2a_error(id: &Value, code: i64, message: &str) -> Response {
    Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})).into_response()
}

/// `POST /a2a/{agent}`: A2A JSON-RPC `message/send`, answered with a message.
pub async fn a2a_send(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>, body: axum::body::Bytes) -> Response {
    let key = match crate::outlets::admit(&state, &headers, ApiKind::Openai).await {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let Ok(req) = serde_json::from_slice::<Value>(&body) else {
        return a2a_error(&Value::Null, -32700, "parse error");
    };
    let id = req["id"].clone();
    if !key.allows_tool("hydrai__ask_agent") {
        return a2a_error(&id, -32001, "this key may not use agents");
    }
    if !shared(&state).await.iter().any(|a| a.name == name) {
        return a2a_error(&id, -32001, "no such shared agent");
    }
    match req["method"].as_str() {
        Some("message/send") => {}
        Some("tasks/get") | Some("tasks/cancel") => {
            return a2a_error(&id, -32001, "this agent answers at once; there are no tasks to look up")
        }
        Some("message/stream") => return a2a_error(&id, -32004, "streaming is not supported"),
        _ => return a2a_error(&id, -32601, "method not found"),
    }
    let msg = &req["params"]["message"];
    let task = a2a_text(msg);
    if task.is_empty() {
        return a2a_error(&id, -32602, "the message has no text");
    }
    let context = msg["contextId"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    // Carry on the chain a calling Hydrai sent, so loops through A2A stop too.
    let chain: Vec<&str> = headers
        .get(CHAIN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|c| c.split(',').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let caller = ApiKey {
        source: Some(if chain.is_empty() {
            format!("a2a {}", key.name)
        } else {
            format!("agent {}", chain.join(" › "))
        }),
        ..key.clone()
    };
    let session = msg["contextId"].as_str();
    let text = match run_named(&state, &caller, &name, &task, &format!("A2A ({})", key.name), session).await {
        Ok(t) => t,
        Err(e) => return a2a_error(&id, -32603, &e),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": {
        "kind": "message", "role": "agent", "messageId": uuid::Uuid::new_v4().to_string(),
        "contextId": context, "parts": [{"kind": "text", "text": text}]}}))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(tools: Value) -> Resource {
        Resource {
            kind: "agent".into(),
            name: "a".into(),
            spec: json!({"model": "m", "tools": tools}),
            secrets: Default::default(),
            enabled: true,
        }
    }

    #[test]
    fn tool_patterns_and_function_names() {
        let a = agent(json!(["web__*", "hydrai__ask"]));
        assert!(agent_allows(&a, "web__search") && agent_allows(&a, "hydrai__ask"));
        assert!(!agent_allows(&a, "files__delete"));
        assert!(!agent_allows(&agent(json!([])), "web__search"));
        assert_eq!(function_name("my.server__do it"), "my_server__do_it");
    }

    #[test]
    fn nesting_is_read_from_the_source() {
        let mut k = ApiKey::internal(uuid::Uuid::nil(), "agent a › b");
        assert_eq!(chain_of(&k), vec!["a", "b"]);
        k.source = Some("Playground".into());
        assert!(chain_of(&k).is_empty());
    }

    #[test]
    fn a2a_text_from_messages_and_tasks() {
        assert_eq!(a2a_text(&json!({"parts": [{"kind": "text", "text": "hi"}]})), "hi");
        assert_eq!(
            a2a_text(&json!({"artifacts": [{"parts": [{"kind": "text", "text": "done"}]}]})),
            "done"
        );
        assert_eq!(a2a_text(&json!({"status": {"message": {"parts": [{"text": "s"}]}}})), "s");
    }

    #[test]
    fn specs_are_checked() {
        assert!(validate(&json!({"model": "m"})).is_ok());
        assert!(validate(&json!({})).is_err());
        assert!(validate(&json!({"url": "ftp://x"})).is_err());
        assert!(validate(&json!({"url": "https://other/a2a"})).is_ok());
        assert!(validate(&json!({"model": "m", "max_steps": 0})).is_err());
        assert!(validate(&json!({"connect": "openai", "url": "http://hermes:8642/v1"})).is_ok());
        assert!(validate(&json!({"connect": "openai", "url": "ws://x"})).is_err());
        assert!(validate(&json!({"connect": "nanobot", "url": "ws://matrix:8765/"})).is_ok());
        assert!(validate(&json!({"connect": "nanobot", "url": "http://matrix"})).is_err());
        assert!(validate(&json!({"connect": "telepathy", "url": "http://x"})).is_err());
        assert!(validate(&json!({"model": "m", "memory": "forever"})).is_err());
        assert!(validate(&json!({"model": "m", "caller_key": "not-a-uuid"})).is_err());
    }
}
