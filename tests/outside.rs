//! Outside agents as hub members: OpenAI-style agents (like Hermes or
//! OpenClaw), a nanobot over WebSocket (like Matrix), sessions, failures, and
//! loops between outside agents that call back in with their own keys.

use std::sync::{Arc, Mutex};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use hydrai::app::{router, AppState};
use hydrai::crypto;
use hydrai::limits::MemLimiter;
use hydrai::model::{ApiKind, NewKey, NewProvider};
use hydrai::store::{MemStore, Store};

const ADMIN: &str = "admin-token-for-tests-0123456789";

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// What the fake agents need to call Hydrai back: its address and their keys.
/// `seen` records (agent, request body + the Hermes session header as `_hs`, chain header).
#[derive(Clone, Default)]
struct World {
    hydrai: Arc<Mutex<String>>,
    keys: Arc<Mutex<std::collections::HashMap<String, String>>>,
    seen: Arc<Mutex<Vec<(String, Value, String)>>>,
}

async fn call_hydrai(w: &World, as_agent: &str, agent: &str, task: &str) -> String {
    let url = w.hydrai.lock().unwrap().clone();
    let key = w.keys.lock().unwrap()[as_agent].clone();
    let v: Value = reqwest::Client::new()
        .post(format!("{url}/mcp"))
        .bearer_auth(key)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "hydrai__ask_agent", "arguments": {"agent": agent, "task": task}}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    v["result"]["content"][0]["text"].as_str().unwrap_or("").to_string()
}

fn reply(text: String) -> Response {
    Json(json!({"id": "x", "object": "chat.completion", "model": "agent",
        "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": text}}]}))
    .into_response()
}

/// Fake OpenAI-style agents at /{name}/v1/chat/completions:
/// - `hermes` answers with what it got (and checks its key);
/// - `alpha` hands the job to `beta` through Hydrai; `beta` tries to hand it back to `alpha`.
async fn fake_agent(State(w): State<World>, Path(name): Path<String>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let chain = headers
        .get("x-hydrai-chain")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut noted = body.clone();
    noted["_hs"] = json!(headers.get("x-hermes-session-id").and_then(|v| v.to_str().ok()));
    w.seen.lock().unwrap().push((name.clone(), noted, chain));
    let msgs = body["messages"].as_array().cloned().unwrap_or_default();
    let last = msgs.last().and_then(|m| m["content"].as_str()).unwrap_or("").to_string();
    match name.as_str() {
        "hermes" => {
            if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer hermes-secret") {
                return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({"error": {"message": "bad key"}}))).into_response();
            }
            reply(format!("hermes did: {last} (saw {} msgs, model {})", msgs.len(), body["model"]))
        }
        "alpha" => reply(format!(
            "alpha asked beta: {}",
            call_hydrai(&w, "alpha", "beta", "please help").await
        )),
        "beta" => reply(format!(
            "beta tried alpha: {}",
            call_hydrai(&w, "beta", "alpha", "back to you").await
        )),
        _ => reply("?".into()),
    }
}

/// Fake nanobot WebSocket channel: needs the token, keeps a count per chat.
async fn fake_nanobot(
    State(w): State<World>,
    Query(q): Query<std::collections::HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    if q.get("token").map(String::as_str) != Some("nano-token") {
        return (axum::http::StatusCode::UNAUTHORIZED, "token").into_response();
    }
    ws.on_upgrade(move |socket| nanobot_session(socket, w))
}

async fn nanobot_session(mut socket: WebSocket, w: World) {
    let _ = socket
        .send(Message::Text(json!({"event": "ready", "chat_id": "default"}).to_string().into()))
        .await;
    while let Some(Ok(Message::Text(t))) = socket.recv().await {
        let v: Value = serde_json::from_str(t.as_ref()).unwrap();
        if v["type"] != "message" {
            continue;
        }
        let chat = v["chat_id"].as_str().unwrap().to_string();
        let task = v["content"].as_str().unwrap().to_string();
        let turn = {
            let mut seen = w.seen.lock().unwrap();
            seen.push(("nanobot".into(), v.clone(), String::new()));
            seen.iter()
                .filter(|(n, b, _)| n == "nanobot" && b["chat_id"] == chat.as_str())
                .count()
        };
        let full = format!("Matrix: {task} (turn {turn} in this chat)");
        let (a, b) = full.split_at(8);
        for frame in [
            json!({"event": "message", "chat_id": "someone-else", "text": "not for you"}),
            json!({"event": "delta", "chat_id": chat, "text": a}),
            json!({"event": "delta", "chat_id": chat, "text": b}),
            json!({"event": "stream_end", "chat_id": chat}),
            json!({"event": "message", "chat_id": chat, "text": full}),
            json!({"event": "turn_end", "chat_id": chat}),
        ] {
            let _ = socket.send(Message::Text(frame.to_string().into())).await;
        }
    }
}

struct Env {
    url: String,
    agents: String,
    world: World,
    client: reqwest::Client,
    key: String,
}

async fn make_key(store: &MemStore, name: &str) -> (String, String) {
    let key = crypto::new_api_key();
    let info = store
        .create_key(
            NewKey {
                personal: false,
                name: name.into(),
                rpm_limit: None,
                daily_token_limit: None,
                allowed_models: vec![],
                allowed_tools: vec!["hydrai__ask_agent".into()],
                allowed_agents: vec!["*".into()],
                expires_at: None,
            },
            &crypto::hash_key(&key),
            &crypto::display_prefix(&key),
        )
        .await
        .unwrap();
    (key, info.id.to_string())
}

async fn env() -> Env {
    let world = World::default();
    let agents = serve(
        Router::new()
            .route("/{name}/v1/chat/completions", post(fake_agent))
            .route("/nanobot", any(fake_nanobot))
            .with_state(world.clone()),
    )
    .await;
    let store = Arc::new(MemStore::default());
    store
        .create_provider(NewProvider {
            personal: false,
            name: "fake".into(),
            kind: ApiKind::Openai,
            base_url: format!("{agents}/hermes/v1"),
            api_key: Some("hermes-secret".into()),
            models: vec!["m".into()],
        })
        .await
        .unwrap();
    let (key, _) = make_key(&store, "team").await;
    let state = AppState::new(store.clone(), Arc::new(MemLimiter::default()), ADMIN.into());
    let url = serve(router(state, 1024 * 1024)).await;
    *world.hydrai.lock().unwrap() = url.clone();
    let e = Env {
        url,
        agents,
        world,
        client: reqwest::Client::new(),
        key,
    };
    // Two outside agents that call Hydrai back with their own keys.
    for name in ["alpha", "beta"] {
        let (k, id) = make_key(&store, name).await;
        e.world.keys.lock().unwrap().insert(name.into(), k);
        e.put(
            name,
            json!({"connect": "openai", "url": format!("{}/{name}/v1", e.agents), "caller_key": id}),
            json!({}),
        )
        .await;
    }
    e
}

impl Env {
    async fn put(&self, name: &str, spec: Value, secrets: Value) -> reqwest::Response {
        let r = self
            .client
            .put(format!("{}/api/v1/resources/agent/{name}", self.url))
            .bearer_auth(ADMIN)
            .json(&json!({"spec": spec, "secrets": secrets}))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{}", r.text().await.unwrap());
        r
    }
    async fn ask(&self, agent: &str, task: &str, session: Option<&str>) -> (String, bool) {
        let mut args = json!({"agent": agent, "task": task});
        if let Some(s) = session {
            args["session"] = json!(s);
        }
        let v: Value = self
            .client
            .post(format!("{}/mcp", self.url))
            .bearer_auth(&self.key)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "hydrai__ask_agent", "arguments": args}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        (
            v["result"]["content"][0]["text"].as_str().unwrap_or("").to_string(),
            v["result"]["isError"] == true,
        )
    }
}

#[tokio::test]
async fn openai_style_agents_answer_and_remember_sessions() {
    let e = env().await;
    e.put(
        "hermes",
        json!({"connect": "openai", "url": format!("{}/hermes/v1", e.agents), "remote_model": "hermes-agent"}),
        json!({"api_key": "hermes-secret"}),
    )
    .await;
    // One-off job: only the task is sent, with the agent's model name and key.
    let (text, err) = e.ask("hermes", "plan a trip", None).await;
    assert!(!err, "{text}");
    assert_eq!(text, r#"hermes did: plan a trip (saw 1 msgs, model "hermes-agent")"#);
    // A session: the second job sees the first question and answer.
    e.ask("hermes", "first", Some("s1")).await;
    let (text, _) = e.ask("hermes", "second", Some("s1")).await;
    assert!(text.contains("did: second (saw 3 msgs"), "{text}");
    // Another session starts fresh.
    let (text, _) = e.ask("hermes", "other", Some("s2")).await;
    assert!(text.contains("saw 1 msgs"), "{text}");
    // The agent was told who is working on the job; Hydrai keeps the memory, so no session marker.
    let last = |e: &Env| {
        e.world
            .seen
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(n, _, _)| n == "hermes")
            .cloned()
            .unwrap()
    };
    let (_, body, chain) = last(&e);
    assert_eq!(chain, "hermes");
    assert!(body.get("user").is_none());
    // Every job without agent-kept memory gets its own fresh Hermes session id.
    let ids: Vec<String> = e
        .world
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(n, _, _)| n == "hermes")
        .map(|(_, b, _)| b["_hs"].as_str().unwrap().to_string())
        .collect();
    assert!(ids.iter().all(|i| i.starts_with("hydrai-job-")), "{ids:?}");
    assert_eq!(
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        ids.len(),
        "ids are never reused"
    );
    // An agent that keeps its own memory gets only the new message, plus the session as `user`.
    e.put(
        "hermes",
        json!({"connect": "openai", "url": format!("{}/hermes/v1", e.agents), "memory": "agent"}),
        json!({}),
    )
    .await;
    let (text, _) = e.ask("hermes", "third", Some("s1")).await;
    assert!(text.contains("saw 1 msgs"), "{text}");
    assert_eq!(last(&e).1["user"], "hydrai-s1");
    assert_eq!(last(&e).1["_hs"], "hydrai-s1");
}

#[tokio::test]
async fn a_failing_or_wrongly_keyed_agent_is_a_readable_error() {
    let e = env().await;
    e.put("deaf", json!({"connect": "openai", "url": "http://127.0.0.1:9/v1"}), json!({}))
        .await;
    let (text, err) = e.ask("deaf", "hello?", None).await;
    assert!(err && text.starts_with("deaf:"), "{text}");
    e.put(
        "locked",
        json!({"connect": "openai", "url": format!("{}/hermes/v1", e.agents)}),
        json!({"api_key": "wrong"}),
    )
    .await;
    let (text, err) = e.ask("locked", "hello?", None).await;
    assert!(err && text.contains("401") && text.contains("bad key"), "{text}");
}

#[tokio::test]
async fn outside_agents_calling_back_cannot_loop() {
    let e = env().await;
    // alpha asks beta (through Hydrai, with alpha's own key); beta tries to ask
    // alpha back. Hydrai links both calls to the open job and stops the loop.
    let (text, err) = e.ask("alpha", "start", None).await;
    assert!(!err, "{text}");
    assert!(
        text.starts_with("alpha asked beta: beta tried alpha: alpha is already working on this job"),
        "{text}"
    );
    // The refusal tells the agent not to try again.
    assert!(text.contains("do not retry"), "{text}");
    // The chain each agent was told grew one step per hop.
    let seen = e.world.seen.lock().unwrap().clone();
    let chains: Vec<&str> = seen.iter().map(|(_, _, c)| c.as_str()).collect();
    assert_eq!(chains, vec!["alpha", "alpha,beta"]);
    // With no job open at beta, beta's own call starts a fresh chain and works.
    let back = call_hydrai(&e.world, "beta", "alpha", "hi").await;
    assert!(back.starts_with("alpha asked beta: beta is already working"), "{back}");
}

#[tokio::test]
async fn nanobot_agents_talk_over_websocket_with_their_own_memory() {
    let e = env().await;
    let ws = e.agents.replace("http://", "ws://") + "/nanobot";
    e.put("matrix", json!({"connect": "nanobot", "url": ws}), json!({"token": "nano-token"}))
        .await;
    let (text, err) = e.ask("matrix", "hello", Some("trip")).await;
    assert!(!err, "{text}");
    // Only this chat's reply, kept once although it was streamed and then sent whole.
    assert_eq!(text, "Matrix: hello (turn 1 in this chat)");
    let (text, _) = e.ask("matrix", "again", Some("trip")).await;
    assert_eq!(text, "Matrix: again (turn 2 in this chat)", "same session = same nanobot chat");
    let (text, _) = e.ask("matrix", "new", None).await;
    assert!(text.ends_with("(turn 1 in this chat)"), "no session = a fresh chat: {text}");
    // A wrong token is a readable error.
    e.put("matrix", json!({"connect": "nanobot", "url": ws}), json!({"token": "nope"}))
        .await;
    let (text, err) = e.ask("matrix", "hello", None).await;
    assert!(err && text.contains("could not connect"), "{text}");
}

#[tokio::test]
async fn agents_added_later_are_reachable_and_unknown_names_get_the_list() {
    let e = env().await;
    // The tool takes any name (no fixed list that a client's cached copy would freeze).
    let tools: Value = e
        .client
        .post(format!("{}/mcp", e.url))
        .bearer_auth(&e.key)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ask = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "hydrai__ask_agent")
        .unwrap();
    assert!(ask["inputSchema"]["properties"]["agent"].get("enum").is_none());
    assert!(ask["inputSchema"]["properties"]["agent"]["description"]
        .as_str()
        .unwrap()
        .contains("alpha"));
    let (text, err) = e.ask("ghost", "boo", None).await;
    assert!(err && text.contains("agents: alpha, beta"), "{text}");
}

#[tokio::test]
async fn outside_agent_settings_are_checked() {
    let e = env().await;
    let put = |spec: Value| {
        e.client
            .put(format!("{}/api/v1/resources/agent/x", e.url))
            .bearer_auth(ADMIN)
            .json(&json!({"spec": spec}))
            .send()
    };
    assert_eq!(put(json!({"connect": "nanobot", "url": "http://x"})).await.unwrap().status(), 400);
    assert_eq!(put(json!({"connect": "openai", "url": "ws://x"})).await.unwrap().status(), 400);
    assert_eq!(
        put(json!({"connect": "openai", "url": "http://x/v1", "memory": "never"}))
            .await
            .unwrap()
            .status(),
        400
    );
    assert!(put(json!({"connect": "openai", "url": "http://x/v1", "memory": "agent"}))
        .await
        .unwrap()
        .status()
        .is_success());
}
