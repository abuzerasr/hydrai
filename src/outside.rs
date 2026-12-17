//! Outside agents: agents that live somewhere else (Hermes, OpenClaw, a
//! nanobot like Matrix, any A2A agent) but are full members of the hub. Other
//! agents reach them with `hydrai__ask_agent`, like Hydrai's own.
//!
//! An agent's `connect` says which door Hydrai knocks on:
//! - `openai`: an OpenAI-style chat API (`url` = base like `http://hermes:8642/v1`,
//!   `remote_model` = the name it wants, e.g. `hermes-agent` or `openclaw:main`).
//! - `nanobot`: nanobot's WebSocket channel (`url` = `ws://matrix:8765/`).
//! - `a2a`: an A2A agent (`url` = its JSON-RPC address); see `agents.rs`.
//! - `app`: a listening chat of a cloud AI app (`key` = the app's key id); see `wake.rs`.
//!
//! Loop safety: an outside agent that calls back into Hydrai uses its own key,
//! so the chain header is lost on the way. The agent's `caller_key` names that
//! key; while Hydrai has a job open at that agent, its calls continue that
//! job's chain, and the usual "already working on this" check stops loops.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};

use crate::app::AppState;
use crate::model::{ApiKey, Resource};
use crate::proxy;

/// How long an outside agent may work on one job.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(600);
/// How many past messages of a session are sent along (Hydrai keeps the memory).
pub const MEMORY: i64 = 20;
/// Most jobs one agent may hand to the same other agent in a minute.
pub const PAIR_PER_MINUTE: usize = 30;

pub fn connect_kind(agent: &Resource) -> &str {
    match agent.str("connect") {
        Some(k) => k,
        // Older A2A agents have only a url.
        None if agent.str("url").is_some() => "a2a",
        None => "",
    }
}

/// Per agent: (job id, the job's chain) for each job open there.
type OpenList = HashMap<String, Vec<(u64, Vec<String>)>>;

/// Jobs Hydrai has open at agents right now, and recent agent-to-agent calls.
#[derive(Default)]
pub struct Jobs {
    next: AtomicU64,
    open: Mutex<OpenList>,
    pairs: Mutex<HashMap<(String, String), VecDeque<Instant>>>,
}

/// Removes its job from the open list when the job ends, however it ends.
pub struct OpenJob<'a> {
    jobs: &'a Jobs,
    agent: String,
    id: u64,
}

impl Drop for OpenJob<'_> {
    fn drop(&mut self) {
        if let Ok(mut open) = self.jobs.open.lock() {
            if let Some(list) = open.get_mut(&self.agent) {
                list.retain(|(id, _)| *id != self.id);
                if list.is_empty() {
                    open.remove(&self.agent);
                }
            }
        }
    }
}

impl Jobs {
    /// Note that `agent` is working on a job whose chain (ending with it) is `chain`.
    pub fn open(&self, agent: &str, chain: &[String]) -> OpenJob<'_> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.open
            .lock()
            .unwrap()
            .entry(agent.to_string())
            .or_default()
            .push((id, chain.to_vec()));
        OpenJob {
            jobs: self,
            agent: agent.to_string(),
            id,
        }
    }

    /// The chain to carry on when `agent` calls `target` with its own key, or
    /// `None` if it is not working on anything for us. With several jobs open
    /// at `agent` we can't tell which one the call belongs to, so the call is
    /// stopped only when every one of them would stop it: a job that does not
    /// hold `target` (the shortest such) wins. Leftover runs of finished jobs
    /// then can't block a fresh job; depth and pair caps still bound runaways.
    pub fn chain_for(&self, agent: &str, target: &str) -> Option<Vec<String>> {
        let open = self.open.lock().unwrap();
        let list = open.get(agent)?;
        list.iter()
            .map(|(_, c)| c)
            .filter(|c| !c.iter().any(|a| a == target))
            .min_by_key(|c| c.len())
            .or_else(|| list.iter().map(|(_, c)| c).max_by_key(|c| c.len()))
            .cloned()
    }

    /// Count one call from `from` to `to`; false when that pair is over its limit.
    pub fn allow_pair(&self, from: &str, to: &str) -> bool {
        let now = Instant::now();
        let mut pairs = self.pairs.lock().unwrap();
        let q = pairs.entry((from.to_string(), to.to_string())).or_default();
        while q.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60)) {
            q.pop_front();
        }
        if q.len() >= PAIR_PER_MINUTE {
            return false;
        }
        q.push_back(now);
        true
    }
}

/// Which agent uses this key to call Hydrai (its `caller_key`), if any.
pub async fn agent_of_key(state: &AppState, key: &ApiKey) -> Option<String> {
    let id = key.id.to_string();
    state
        .store
        .resources("agent")
        .await
        .ok()?
        .into_iter()
        .find(|a| a.enabled && a.str("caller_key") == Some(id.as_str()))
        .map(|a| a.name)
}

// ───────────────────────── memory ─────────────────────────

/// Where a session's messages are kept: per agent, per caller, per session name.
fn memory_slot(agent: &str, caller: &ApiKey, session: &str) -> (String, String) {
    (format!("agent:{agent}"), format!("{}:{session}", caller.id))
}

/// Does Hydrai keep this agent's memory (true), or the agent itself?
pub fn hydrai_remembers(agent: &Resource) -> bool {
    // nanobot and A2A agents keep a chat per session themselves.
    !matches!(connect_kind(agent), "nanobot" | "a2a" | "app") && agent.str("memory") != Some("agent")
}

pub async fn history(state: &AppState, agent: &Resource, caller: &ApiKey, session: Option<&str>) -> Vec<Value> {
    let Some(s) = session.filter(|_| hydrai_remembers(agent)) else {
        return vec![];
    };
    let (ch, chat) = memory_slot(&agent.name, caller, s);
    state
        .store
        .conversation(&ch, &chat, MEMORY)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect()
}

pub async fn remember(state: &AppState, agent: &Resource, caller: &ApiKey, session: Option<&str>, task: &str, answer: &str) {
    let Some(s) = session.filter(|_| hydrai_remembers(agent)) else {
        return;
    };
    let (ch, chat) = memory_slot(&agent.name, caller, s);
    let _ = state.store.remember(&ch, &chat, "user", task).await;
    let _ = state.store.remember(&ch, &chat, "assistant", answer).await;
}

// ───────────────────────── doors ─────────────────────────

/// An OpenAI-style agent API (Hermes, OpenClaw, anything with /chat/completions).
pub async fn send_openai(
    state: &AppState,
    agent: &Resource,
    task: &str,
    past: Vec<Value>,
    session: Option<&str>,
    chain: &[String],
) -> Result<String, String> {
    let base = agent.str("url").ok_or("this agent has no address")?.trim_end_matches('/');
    let mut messages = past;
    // An agent that takes files gets them with the job; others get the links.
    let mut content = json!(task);
    if agent.spec["files"] == true {
        let files = crate::files::as_parts(state, task).await;
        if !files.is_empty() {
            let mut parts = vec![json!({"type": "text", "text": task})];
            parts.extend(files);
            content = json!(parts);
        }
    }
    messages.push(json!({"role": "user", "content": content}));
    let mut body = json!({
        "model": agent.str("remote_model").unwrap_or("default"),
        "messages": messages,
        "stream": false,
    });
    // When the agent keeps the memory itself, tell it which conversation this is:
    // OpenClaw ties a stable `user` to a session, Hermes reads its own header.
    let own_session = session.filter(|_| !hydrai_remembers(agent)).map(|s| format!("hydrai-{s}"));
    if let Some(s) = &own_session {
        body["user"] = json!(s);
    }
    let mut rb = state
        .http
        .post(format!("{base}/chat/completions"))
        .json(&body)
        .header(crate::agents::CHAIN_HEADER, chain.join(","))
        .timeout(JOB_TIMEOUT);
    // Hermes derives a session from the text when none is named, so the same
    // one-off job twice can land in an old (even paused) session. A one-off
    // job gets a fresh id; a remembered conversation keeps its own.
    let hermes_session = own_session
        .clone()
        .unwrap_or_else(|| format!("hydrai-job-{}", uuid::Uuid::new_v4().simple()));
    rb = rb.header("x-hermes-session-id", hermes_session);
    if let Some(k) = agent.secret("api_key") {
        rb = rb.bearer_auth(k);
    }
    let resp = rb.send().await.map_err(|e| format!("{}: {}", agent.name, proxy::describe(e)))?;
    let status = resp.status();
    let v: Value = resp
        .json()
        .await
        .map_err(|_| format!("{}: unreadable answer ({status})", agent.name))?;
    if !status.is_success() {
        let msg = v["error"]["message"].as_str().or(v["error"].as_str()).unwrap_or("error");
        return Err(format!("{} answered {status}: {msg}", agent.name));
    }
    let text = crate::formats::openai_content_text(&v["choices"][0]["message"]["content"]);
    let files = crate::files::from_message(state, &v["choices"][0]["message"]).await;
    if text.trim().is_empty() && files.is_empty() {
        return Err(format!("{} answered without text", agent.name));
    }
    Ok(crate::files::with_links(state, &text, &files).await)
}

/// A nanobot (like Matrix) through its WebSocket channel. nanobot keeps the
/// memory itself: one chat per session.
pub async fn send_nanobot(agent: &Resource, task: &str, session: Option<&str>) -> Result<String, String> {
    let url = agent.str("url").ok_or("this agent has no address")?;
    let mut u = reqwest::Url::parse(url).map_err(|_| "the address is not a ws:// or wss:// URL".to_string())?;
    u.query_pairs_mut().append_pair("client_id", "hydrai");
    if let Some(t) = agent.secret("token") {
        u.query_pairs_mut().append_pair("token", t);
    }
    let chat = match session {
        Some(s) => nanobot_chat_id(s),
        None => format!("hydrai-{}", uuid::Uuid::new_v4().simple()),
    };
    let name = agent.name.clone();
    let work = async move {
        let (mut ws, _) = tokio_tungstenite::connect_async(u.as_str())
            .await
            .map_err(|e| format!("{name}: could not connect ({e})"))?;
        use tokio_tungstenite::tungstenite::Message;
        let send = |v: Value| Message::Text(v.to_string());
        ws.send(send(json!({"type": "attach", "chat_id": chat})))
            .await
            .map_err(|e| format!("{name}: {e}"))?;
        let turn = uuid::Uuid::new_v4().to_string();
        ws.send(send(json!({"type": "message", "chat_id": chat, "content": task, "turn_id": turn})))
            .await
            .map_err(|e| format!("{name}: {e}"))?;
        let mut streamed = String::new();
        let mut messages: Vec<String> = Vec::new();
        while let Some(frame) = ws.next().await {
            let frame = frame.map_err(|e| format!("{name}: connection lost ({e})"))?;
            let Message::Text(t) = frame else { continue };
            let Ok(v) = serde_json::from_str::<Value>(t.as_ref()) else {
                continue;
            };
            let for_us = v["chat_id"].as_str().map_or(true, |c| c == chat);
            match v["event"].as_str() {
                Some("error") if for_us => {
                    return Err(format!("{name}: {}", v["detail"].as_str().unwrap_or("error")));
                }
                Some("delta") if for_us => streamed.push_str(v["text"].as_str().unwrap_or("")),
                Some("stream_end") if for_us => {
                    let full = v["text"].as_str().map(str::to_string).unwrap_or(std::mem::take(&mut streamed));
                    if !full.trim().is_empty() {
                        messages.push(full);
                    }
                    streamed.clear();
                }
                Some("message") if for_us && v["side_channel"] != true => {
                    if let Some(text) = v["text"].as_str().filter(|t| !t.trim().is_empty()) {
                        // A streamed reply is often sent again whole: keep it once.
                        if messages.last().map(String::as_str) != Some(text) {
                            messages.push(text.to_string());
                        }
                    }
                }
                Some("turn_end") if for_us => break,
                _ => {}
            }
        }
        let _ = ws.close(None).await;
        if !streamed.trim().is_empty() {
            messages.push(streamed);
        }
        if messages.is_empty() {
            return Err(format!("{name} finished without an answer"));
        }
        Ok(messages.join("\n\n"))
    };
    tokio::time::timeout(JOB_TIMEOUT, work)
        .await
        .map_err(|_| format!("{} took longer than {} minutes", agent.name, JOB_TIMEOUT.as_secs() / 60))?
}

/// nanobot chat ids allow `[A-Za-z0-9_:-]{1,64}`.
pub fn nanobot_chat_id(session: &str) -> String {
    let clean: String = session
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(56)
        .collect();
    format!("hydrai-{clean}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_jobs_and_their_chains() {
        let j = Jobs::default();
        assert!(j.chain_for("matrix", "hermes").is_none());
        let a = j.open("matrix", &["hermes".into(), "matrix".into()]);
        // One job open: its chain holds hermes, so a call back to hermes is a loop.
        assert_eq!(j.chain_for("matrix", "hermes").unwrap(), vec!["hermes", "matrix"]);
        {
            // A second, fresh job at matrix: calling hermes is fine for it.
            let _b = j.open("matrix", &["matrix".into()]);
            assert_eq!(j.chain_for("matrix", "hermes").unwrap(), vec!["matrix"]);
            assert_eq!(j.chain_for("matrix", "coder").unwrap(), vec!["matrix"]);
        }
        assert_eq!(j.chain_for("matrix", "coder").unwrap().len(), 2);
        drop(a);
        assert!(j.chain_for("matrix", "hermes").is_none());
    }

    #[test]
    fn pairs_are_capped_per_minute() {
        let j = Jobs::default();
        for _ in 0..PAIR_PER_MINUTE {
            assert!(j.allow_pair("a", "b"));
        }
        assert!(!j.allow_pair("a", "b"));
        assert!(j.allow_pair("b", "a"), "each direction counts on its own");
    }

    #[test]
    fn chat_ids_are_safe_for_nanobot() {
        assert_eq!(nanobot_chat_id("trip plan #2"), "hydrai-trip-plan--2");
        assert!(nanobot_chat_id(&"x".repeat(200)).len() <= 64);
    }
}
