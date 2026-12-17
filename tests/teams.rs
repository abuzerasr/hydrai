//! End-to-end for the team features: MCP hub, agents, A2A and channels.
//! Fake model, fake MCP server and fake chat platforms; nothing real is called.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use axum::{Json, Router};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;

use hydrai::app::{router, AppState};
use hydrai::crypto;
use hydrai::limits::MemLimiter;
use hydrai::model::{ApiKind, NewKey, NewProvider};
use hydrai::store::{MemStore, Store};

const ADMIN: &str = "admin-token-for-tests-0123456789";

type Sent = Arc<Mutex<Vec<(String, Value)>>>;

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn completion(content: Value, tool_calls: Option<Value>) -> Response {
    let mut msg = json!({"role": "assistant", "content": content});
    if let Some(t) = tool_calls {
        msg["tool_calls"] = t;
    }
    Json(json!({"id": "c", "object": "chat.completion", "model": "x",
        "choices": [{"index": 0, "message": msg, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 2, "completion_tokens": 2, "total_tokens": 4}}))
    .into_response()
}

/// Fake model. `plain` echoes the last user message and how many messages it saw;
/// `toolbot` calls its first tool, then reports what the tool said.
async fn fake_model(Json(body): Json<Value>) -> Response {
    let msgs = body["messages"].as_array().cloned().unwrap_or_default();
    match body["model"].as_str().unwrap_or("") {
        "toolbot" => {
            if let Some(t) = msgs.iter().rev().find(|m| m["role"] == "tool") {
                return completion(json!(format!("done: {}", t["content"].as_str().unwrap_or(""))), None);
            }
            let Some(f) = body["tools"][0]["function"]["name"].as_str() else {
                return completion(json!("no tools"), None);
            };
            let args = if f.contains("ask_agent") {
                json!({"agent": "helper", "task": "ping"})
            } else {
                json!({"text": "ping"})
            };
            completion(
                Value::Null,
                Some(json!([{"id": "call1", "type": "function", "function": {"name": f, "arguments": args.to_string()}}])),
            )
        }
        _ => {
            let last = msgs
                .iter()
                .rev()
                .find(|m| m["role"] == "user")
                .and_then(|m| m["content"].as_str())
                .unwrap_or("");
            completion(json!(format!("plain says: {last} ({} msgs)", msgs.len())), None)
        }
    }
}

/// Fake MCP server with one tool, `echo`; insists on its session id.
async fn fake_mcp(headers: HeaderMap, Json(req): Json<Value>) -> Response {
    let id = req["id"].clone();
    match req["method"].as_str().unwrap_or("") {
        "initialize" => {
            let mut r = Json(json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "fake"}}})).into_response();
            r.headers_mut().insert("mcp-session-id", "sess-1".parse().unwrap());
            r
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        _ if headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) != Some("sess-1") => StatusCode::NOT_FOUND.into_response(),
        "tools/list" => Json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [
            {"name": "echo", "description": "Echo text", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}}]}}))
        .into_response(),
        "tools/call" => {
            // Answered as an SSE stream, like many Streamable HTTP servers do.
            let text = format!("echo: {}", req["params"]["arguments"]["text"].as_str().unwrap_or(""));
            let data = json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}]}});
            ([("content-type", "text/event-stream")], format!("event: message\ndata: {data}\n\n")).into_response()
        }
        _ => Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "nope"}})).into_response(),
    }
}

/// Fake chat platforms: record what Hydrai sends.
async fn fake_platform(State(sent): State<Sent>, Path(path): Path<String>, body: Option<Json<Value>>) -> Response {
    let body = body.map(|b| b.0).unwrap_or(Value::Null);
    sent.lock().unwrap().push((path.clone(), body));
    if path.ends_with("getMe") {
        return Json(json!({"ok": true, "result": {"username": "test_bot"}})).into_response();
    }
    if path.ends_with("getWebhookInfo") {
        return Json(json!({"ok": true, "result": {"url": "https://example.test/hooks/tg"}})).into_response();
    }
    Json(json!({"ok": true, "result": true})).into_response()
}

struct Env {
    url: String,
    fake: String,
    sent: Sent,
    client: reqwest::Client,
    key: String,
    store: Arc<MemStore>,
}

async fn env_with(allowed_tools: Vec<String>) -> Env {
    let sent: Sent = Arc::default();
    let fake = serve(
        Router::new()
            .route("/v1/chat/completions", post(fake_model))
            .route("/mcp", post(fake_mcp))
            .route("/api/{*path}", any(fake_platform))
            .with_state(sent.clone()),
    )
    .await;
    let store = Arc::new(MemStore::default());
    store
        .create_provider(NewProvider {
            personal: false,
            name: "fake".into(),
            kind: ApiKind::Openai,
            base_url: format!("{fake}/v1"),
            api_key: None,
            models: vec!["plain".into(), "toolbot".into()],
        })
        .await
        .unwrap();
    let key = crypto::new_api_key();
    store
        .create_key(
            NewKey {
                personal: false,
                name: "team".into(),
                rpm_limit: None,
                daily_token_limit: None,
                allowed_models: vec![],
                allowed_tools,
                allowed_agents: vec!["*".into()],
                expires_at: None,
            },
            &crypto::hash_key(&key),
            &crypto::display_prefix(&key),
        )
        .await
        .unwrap();
    let state = AppState::new(store.clone(), Arc::new(MemLimiter::default()), ADMIN.into());
    let url = serve(router(state, 1024 * 1024)).await;
    Env {
        url,
        fake,
        sent,
        client: reqwest::Client::new(),
        key,
        store,
    }
}

impl Env {
    async fn put(&self, kind: &str, name: &str, spec: Value, secrets: Value) -> Value {
        let r = self
            .client
            .put(format!("{}/api/v1/resources/{kind}/{name}", self.url))
            .bearer_auth(ADMIN)
            .json(&json!({"spec": spec, "secrets": secrets}))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "{}", r.text().await.unwrap());
        r.json().await.unwrap()
    }
    async fn mcp(&self, key: &str, method: &str, params: Value) -> Value {
        self.client
            .post(format!("{}/mcp", self.url))
            .bearer_auth(key)
            .json(&json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn admin_get(&self, path: &str) -> Value {
        self.client
            .get(format!("{}{path}", self.url))
            .bearer_auth(ADMIN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    /// Wait until the fake platform got a call whose path ends with `suffix`.
    async fn wait_sent(&self, suffix: &str, n: usize) -> Vec<Value> {
        for _ in 0..100 {
            let got: Vec<Value> = self
                .sent
                .lock()
                .unwrap()
                .iter()
                .filter(|(p, _)| p.ends_with(suffix))
                .map(|(_, b)| b.clone())
                .collect();
            if got.len() >= n {
                return got;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("nothing sent to …{suffix}: {:?}", self.sent.lock().unwrap());
    }
}

// ───────────────────────── MCP hub ─────────────────────────

#[tokio::test]
async fn mcp_hub_serves_every_tool_behind_one_key() {
    let e = env_with(vec!["*".into()]).await;
    e.put("mcp", "files", json!({"url": format!("{}/mcp", e.fake)}), json!({})).await;
    let init = e.mcp(&e.key, "initialize", json!({"protocolVersion": "2025-06-18"})).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "hydrai");
    let list = e.mcp(&e.key, "tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"files__echo") && names.contains(&"hydrai__ask"), "{names:?}");

    let r = e
        .mcp(&e.key, "tools/call", json!({"name": "files__echo", "arguments": {"text": "hi"}}))
        .await;
    assert_eq!(r["result"]["content"][0]["text"], "echo: hi");
    let r = e
        .mcp(
            &e.key,
            "tools/call",
            json!({"name": "hydrai__ask", "arguments": {"model": "fake/plain", "prompt": "yo"}}),
        )
        .await;
    assert_eq!(r["result"]["content"][0]["text"], "plain says: yo (1 msgs)");
    let r = e.mcp(&e.key, "tools/call", json!({"name": "nope__x", "arguments": {}})).await;
    assert_eq!(r["result"]["isError"], true);

    // No key, no tools.
    let r = e
        .client
        .post(format!("{}/mcp", e.url))
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    // The dashboard sees the same tools.
    let tools = e.admin_get("/api/v1/tools").await;
    assert!(tools.as_array().unwrap().iter().any(|t| t["name"] == "files__echo"));
}

#[tokio::test]
async fn keys_get_no_tools_unless_given_them() {
    let e = env_with(vec![]).await;
    let list = e.mcp(&e.key, "tools/list", json!({})).await;
    assert_eq!(list["result"]["tools"], json!([]));
    e.put("agent", "helper", json!({"model": "fake/plain", "a2a": true}), json!({}))
        .await;
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "message/send", "params": {"message": {"role": "user", "parts": [{"kind": "text", "text": "x"}]}}});
    let v: Value = e
        .client
        .post(format!("{}/a2a/helper", e.url))
        .bearer_auth(&e.key)
        .json(&msg)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["error"]["message"].as_str().unwrap().contains("may not use agents"), "{v}");
}

#[tokio::test]
async fn mcp_batches_are_capped() {
    let e = env_with(vec!["*".into()]).await;
    let batch: Vec<Value> = (0..50).map(|i| json!({"jsonrpc": "2.0", "id": i, "method": "ping"})).collect();
    let r = e
        .client
        .post(format!("{}/mcp", e.url))
        .bearer_auth(&e.key)
        .json(&batch)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn a_key_only_sees_and_runs_its_own_tools() {
    let e = env_with(vec!["hydrai__*".into()]).await;
    e.put("mcp", "files", json!({"url": format!("{}/mcp", e.fake)}), json!({})).await;
    let list = e.mcp(&e.key, "tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["hydrai__ask"]);
    let r = e
        .mcp(&e.key, "tools/call", json!({"name": "files__echo", "arguments": {"text": "x"}}))
        .await;
    assert_eq!(r["result"]["isError"], true);
    assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("may not use"));
}

// ───────────────────────── agents + A2A ─────────────────────────

#[tokio::test]
async fn agents_use_tools_and_hand_work_to_each_other_live() {
    let e = env_with(vec!["*".into()]).await;
    e.put("mcp", "files", json!({"url": format!("{}/mcp", e.fake)}), json!({})).await;
    e.put(
        "agent",
        "helper",
        json!({"role": "file helper", "model": "fake/toolbot", "tools": ["files__*"]}),
        json!({}),
    )
    .await;
    e.put(
        "agent",
        "boss",
        json!({"role": "lead", "model": "fake/toolbot", "tools": ["hydrai__ask_agent"]}),
        json!({}),
    )
    .await;

    // Watch the Live view while the boss works.
    let events = e
        .client
        .get(format!("{}/api/v1/events", e.url))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap();
    let watch = tokio::spawn(async move {
        let mut seen = String::new();
        let mut s = events.bytes_stream();
        use futures_util::StreamExt;
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(Ok(b)) = s.next().await {
                seen.push_str(&String::from_utf8_lossy(&b));
                if seen.matches("\"phase\":\"done\"").count() >= 2 {
                    break;
                }
            }
        })
        .await;
        seen
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let r = e
        .client
        .post(format!("{}/api/v1/agents/boss/run", e.url))
        .bearer_auth(ADMIN)
        .json(&json!({"task": "go"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["text"], "done: done: echo: ping");

    let seen = watch.await.unwrap();
    assert!(
        seen.contains("\"agent\":\"helper\"") && seen.contains("\"from\":\"boss\""),
        "{seen}"
    );
    assert!(seen.contains("\"tool\":\"files__echo\""), "{seen}");
    // Model calls are logged with who made them.
    let sources: Vec<String> = e.store.logs().iter().filter_map(|l| l.source.clone()).collect();
    assert!(sources.iter().any(|s| s == "agent boss › helper"), "{sources:?}");
}

#[tokio::test]
async fn agents_cannot_loop_back_into_themselves() {
    let e = env_with(vec!["*".into()]).await;
    // "helper" asks agents; toolbot always asks "helper" → helper would call itself.
    e.put(
        "agent",
        "helper",
        json!({"model": "fake/toolbot", "tools": ["hydrai__ask_agent"]}),
        json!({}),
    )
    .await;
    let v: Value = e
        .client
        .post(format!("{}/api/v1/agents/helper/run", e.url))
        .bearer_auth(ADMIN)
        .json(&json!({"task": "go"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["text"].as_str().unwrap().contains("already working"), "{v}");
}

#[tokio::test]
async fn a2a_shares_agents_and_calls_remote_ones() {
    let e = env_with(vec!["*".into()]).await;
    e.put(
        "agent",
        "helper",
        json!({"role": "says things", "model": "fake/plain", "a2a": true}),
        json!({}),
    )
    .await;
    e.put("agent", "private", json!({"model": "fake/plain"}), json!({})).await;
    let card: Value = e
        .client
        .get(format!("{}/.well-known/agent-card.json", e.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let skills: Vec<&str> = card["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(skills, vec!["helper"], "only agents marked a2a are shared");

    let msg = json!({"jsonrpc": "2.0", "id": 3, "method": "message/send", "params": {"message": {"role": "user", "messageId": "m1", "parts": [{"kind": "text", "text": "hello"}]}}});
    let r = e.client.post(format!("{}/a2a/helper", e.url)).json(&msg).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let v: Value = e
        .client
        .post(format!("{}/a2a/helper", e.url))
        .bearer_auth(&e.key)
        .json(&msg)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        v["result"]["parts"][0]["text"].as_str().unwrap().starts_with("plain says: hello"),
        "{v}"
    );
    let v: Value = e
        .client
        .post(format!("{}/a2a/private", e.url))
        .bearer_auth(&e.key)
        .json(&msg)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["error"].is_object());

    // A remote agent: Hydrai sends the job over A2A (here, to itself).
    e.put(
        "agent",
        "far",
        json!({"url": format!("{}/a2a/helper", e.url)}),
        json!({"token": e.key}),
    )
    .await;
    let v: Value = e
        .client
        .post(format!("{}/api/v1/agents/far/run", e.url))
        .bearer_auth(ADMIN)
        .json(&json!({"task": "over there"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["text"].as_str().unwrap().starts_with("plain says: over there"), "{v}");
}

// ───────────────────────── channels ─────────────────────────

#[tokio::test]
async fn telegram_webhook_answers_with_memory_and_checks_the_secret() {
    let e = env_with(vec!["*".into()]).await;
    let view = e
        .put(
            "channel",
            "tg",
            json!({"type": "telegram", "model": "fake/plain", "api_base": format!("{}/api/tg", e.fake), "public_url": "https://example.test", "instructions": "Be kind."}),
            json!({"bot_token": "123:abc"}),
        )
        .await;
    assert!(view["setup"].is_null(), "{view}");
    assert!(view["secrets_set"].as_array().unwrap().iter().any(|s| s == "webhook_secret"));
    let hook = e.wait_sent("/setWebhook", 1).await.remove(0);
    assert_eq!(hook["url"], "https://example.test/hooks/tg");
    let secret = hook["secret_token"].as_str().unwrap().to_string();

    let update = |text: &str| json!({"update_id": 1, "message": {"text": text, "chat": {"id": 42, "type": "private"}, "from": {"id": 7, "username": "abu"}}});
    let r = e
        .client
        .post(format!("{}/hooks/tg", e.url))
        .json(&update("hi"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "no secret, no entry");
    let send = |text: &'static str| {
        e.client
            .post(format!("{}/hooks/tg", e.url))
            .header("x-telegram-bot-api-secret-token", &secret)
            .json(&update(text))
            .send()
    };
    assert_eq!(send("hello").await.unwrap().status(), 200);
    let out = e.wait_sent("/sendMessage", 1).await;
    // System + user = 2 messages.
    assert_eq!(
        out[0],
        json!({"chat_id": 42, "text": "plain says: hello (2 msgs)", "parse_mode": "HTML"})
    );
    send("again").await.unwrap();
    let out = e.wait_sent("/sendMessage", 2).await;
    assert_eq!(out[1]["text"], "plain says: again (4 msgs)", "remembers the first exchange");
    send("/reset").await.unwrap();
    let out = e.wait_sent("/sendMessage", 3).await;
    assert_eq!(out[2]["text"], "Okay, starting fresh.");

    let st = e.admin_get("/api/v1/channels/tg/status").await;
    assert_eq!(st["ok"], true, "{st}");
    assert_eq!(st["items"][0]["value"], "@test_bot");
}

#[tokio::test]
async fn telegram_private_bots_and_groups() {
    let e = env_with(vec!["*".into()]).await;
    e.put(
        "channel",
        "tg",
        json!({"type": "telegram", "model": "fake/plain", "api_base": format!("{}/api/tg", e.fake), "public_url": "https://x.test", "allowed_users": ["@abu"]}),
        json!({"bot_token": "1:a"}),
    )
    .await;
    let secret = e.wait_sent("/setWebhook", 1).await[0]["secret_token"].as_str().unwrap().to_string();
    let post = |msg: Value| {
        e.client
            .post(format!("{}/hooks/tg", e.url))
            .header("x-telegram-bot-api-secret-token", &secret)
            .json(&json!({"update_id": 2, "message": msg}))
            .send()
    };
    post(json!({"text": "hi", "chat": {"id": 5, "type": "private"}, "from": {"id": 9, "username": "eve"}}))
        .await
        .unwrap();
    assert_eq!(e.wait_sent("/sendMessage", 1).await[0]["text"], "This bot is private.");
    // Group chatter is ignored; "/ask" is answered.
    post(json!({"text": "random talk", "chat": {"id": -1, "type": "group"}, "from": {"id": 8, "username": "abu"}}))
        .await
        .unwrap();
    post(json!({"text": "/ask what?", "chat": {"id": -1, "type": "group"}, "from": {"id": 8, "username": "abu"}}))
        .await
        .unwrap();
    let out = e.wait_sent("/sendMessage", 2).await;
    assert_eq!(out[1]["text"], "plain says: what? (1 msgs)");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(e.wait_sent("/sendMessage", 2).await.len(), 2, "group chatter got no reply");
}

fn slack_sign(secret: &str, ts: &str, body: &str) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    m.update(format!("v0:{ts}:{body}").as_bytes());
    format!("v0={}", hex::encode(m.finalize().into_bytes()))
}

#[tokio::test]
async fn slack_checks_signatures_and_replies_in_thread() {
    let e = env_with(vec!["*".into()]).await;
    e.put(
        "channel",
        "sl",
        json!({"type": "slack", "model": "fake/plain", "api_base": format!("{}/api/slack", e.fake)}),
        json!({"bot_token": "xoxb-1", "signing_secret": "shh"}),
    )
    .await;
    let ts = chrono::Utc::now().timestamp().to_string();
    let post = |body: Value, sig: String| {
        e.client
            .post(format!("{}/hooks/sl", e.url))
            .header("x-slack-request-timestamp", &ts)
            .header("x-slack-signature", sig)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
    };
    let challenge = json!({"type": "url_verification", "challenge": "abc"});
    assert_eq!(post(challenge.clone(), "v0=bad".into()).await.unwrap().status(), 401);
    let v: Value = post(challenge.clone(), slack_sign("shh", &ts, &challenge.to_string()))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["challenge"], "abc");

    let ev = json!({"type": "event_callback", "event": {"type": "app_mention", "user": "U1", "text": "<@UBOT> hello there", "channel": "C1", "ts": "111.1"}});
    assert_eq!(
        post(ev.clone(), slack_sign("shh", &ts, &ev.to_string())).await.unwrap().status(),
        200
    );
    let out = e.wait_sent("/chat.postMessage", 1).await;
    assert_eq!(
        out[0],
        json!({"channel": "C1", "text": "plain says: hello there (1 msgs)", "thread_ts": "111.1"})
    );
    // Its own messages are ignored.
    let mine = json!({"type": "event_callback", "event": {"type": "message", "channel_type": "im", "bot_id": "B1", "text": "x", "channel": "D1", "ts": "2"}});
    post(mine.clone(), slack_sign("shh", &ts, &mine.to_string())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(e.wait_sent("/chat.postMessage", 1).await.len(), 1);
}

#[tokio::test]
async fn discord_verifies_ed25519_and_answers_slash_commands() {
    use ed25519_dalek::{Signer, SigningKey};
    let e = env_with(vec!["*".into()]).await;
    let sk = SigningKey::from_bytes(&[7u8; 32]);
    let public = hex::encode(sk.verifying_key().to_bytes());
    e.put(
        "channel",
        "dc",
        json!({"type": "discord", "model": "fake/plain", "application_id": "app1", "public_key": public, "api_base": format!("{}/api/dc", e.fake), "public_url": "https://x.test"}),
        json!({"bot_token": "bot-tok"}),
    )
    .await;
    let cmds = e.wait_sent("/applications/app1/commands", 1).await;
    assert_eq!(cmds[0][0]["name"], "ask");

    let post = |body: Value, good: bool| {
        let ts = "1700000000";
        let msg = format!("{ts}{body}");
        let sig = if good {
            hex::encode(sk.sign(msg.as_bytes()).to_bytes())
        } else {
            "00".repeat(64)
        };
        e.client
            .post(format!("{}/hooks/dc", e.url))
            .header("x-signature-ed25519", sig)
            .header("x-signature-timestamp", ts)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
    };
    assert_eq!(post(json!({"type": 1}), false).await.unwrap().status(), 401);
    let v: Value = post(json!({"type": 1}), true).await.unwrap().json().await.unwrap();
    assert_eq!(v, json!({"type": 1}));
    let ask = json!({"type": 2, "token": "itok", "channel_id": "ch", "member": {"user": {"id": "u1", "username": "abu"}},
        "data": {"name": "ask", "options": [{"name": "question", "value": "why?"}]}});
    let v: Value = post(ask, true).await.unwrap().json().await.unwrap();
    assert_eq!(v["type"], 5);
    let out = e.wait_sent("/webhooks/app1/itok/messages/@original", 1).await;
    assert_eq!(out[0]["content"], "plain says: why? (1 msgs)");
}

#[tokio::test]
async fn whatsapp_verify_and_signed_messages() {
    let e = env_with(vec!["*".into()]).await;
    e.put(
        "channel",
        "wa",
        json!({"type": "whatsapp", "model": "fake/plain", "phone_number_id": "555", "api_base": format!("{}/api/wa", e.fake)}),
        json!({"access_token": "EA-1", "app_secret": "appsec"}),
    )
    .await;
    let st = e.admin_get("/api/v1/channels/wa/status").await;
    let verify = st["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["label"] == "Verify token")
        .unwrap()["value"]
        .as_str()
        .unwrap()
        .to_string();
    let r = e
        .client
        .get(format!(
            "{}/hooks/wa?hub.mode=subscribe&hub.verify_token={verify}&hub.challenge=ch42",
            e.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.text().await.unwrap(), "ch42");
    let r = e
        .client
        .get(format!(
            "{}/hooks/wa?hub.mode=subscribe&hub.verify_token=wrong&hub.challenge=x",
            e.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);

    let body = json!({"entry": [{"changes": [{"value": {"messages": [{"from": "4917", "type": "text", "text": {"body": "salam"}}]}}]}]})
        .to_string();
    let mut m = Hmac::<Sha256>::new_from_slice(b"appsec").unwrap();
    m.update(body.as_bytes());
    let sig = format!("sha256={}", hex::encode(m.finalize().into_bytes()));
    let r = e
        .client
        .post(format!("{}/hooks/wa", e.url))
        .header("x-hub-signature-256", "sha256=00")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    e.client
        .post(format!("{}/hooks/wa", e.url))
        .header("x-hub-signature-256", sig)
        .body(body)
        .send()
        .await
        .unwrap();
    let out = e.wait_sent("/555/messages", 1).await;
    assert_eq!(out[0]["to"], "4917");
    assert_eq!(out[0]["text"]["body"], "plain says: salam (1 msgs)");
}

#[tokio::test]
async fn your_own_app_posts_text_and_gets_a_reply() {
    let e = env_with(vec!["*".into()]).await;
    e.put("channel", "app", json!({"type": "webhook", "agent": "helper"}), json!({}))
        .await;
    e.put("agent", "helper", json!({"model": "fake/plain"}), json!({})).await;
    let st = e.admin_get("/api/v1/channels/app/status").await;
    let token = st["items"][1]["value"].as_str().unwrap().to_string();
    let r = e
        .client
        .post(format!("{}/hooks/app", e.url))
        .bearer_auth("wrong")
        .json(&json!({"text": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let v: Value = e
        .client
        .post(format!("{}/hooks/app", e.url))
        .bearer_auth(&token)
        .json(&json!({"text": "hi", "chat": "u1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["reply"], "plain says: hi (2 msgs)");
    let v: Value = e
        .client
        .post(format!("{}/hooks/app", e.url))
        .bearer_auth(&token)
        .json(&json!({"text": "more", "chat": "u1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        v["reply"].as_str().unwrap().starts_with("plain says: Conversation so far:"),
        "the agent gets the chat history: {v}"
    );
}

#[tokio::test]
async fn web_chat_bubble_only_answers_allowed_sites() {
    let e = env_with(vec!["*".into()]).await;
    e.put(
        "channel",
        "site",
        json!({"type": "webchat", "model": "fake/plain", "title": "Help", "allowed_origins": ["https://shop.example"], "visitor_rpm": 2}),
        json!({}),
    )
    .await;
    let js = e
        .client
        .get(format!("{}/chat/site/widget.js", e.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(js.contains("/chat/site/message") && js.contains("\"title\":\"Help\""));
    let page = e.client.get(format!("{}/chat/site", e.url)).send().await.unwrap();
    assert!(page.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("script-src 'self'"));

    let send = |origin: &str, text: &str| {
        e.client
            .post(format!("{}/chat/site/message", e.url))
            .header("origin", origin)
            .json(&json!({"session": "visitor-0001", "text": text}))
            .send()
    };
    assert_eq!(send("https://evil.example", "hi").await.unwrap().status(), 403);
    let r = send("https://shop.example", "hi").await.unwrap();
    assert_eq!(r.headers()["access-control-allow-origin"], "https://shop.example");
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["reply"], "plain says: hi (1 msgs)");
    // The chat's own page (same host) may always use it.
    let own = e.url.clone();
    let v: Value = send(&own, "two").await.unwrap().json().await.unwrap();
    assert!(v["reply"].as_str().unwrap().starts_with("plain says: two"));
    // One visitor can't flood it.
    let v: Value = send("https://shop.example", "three").await.unwrap().json().await.unwrap();
    assert!(v["reply"].as_str().unwrap().contains("quickly"), "{v}");
    // Other channel types have no web chat.
    assert_eq!(
        e.client
            .get(format!("{}/chat/nope/widget.js", e.url))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}
