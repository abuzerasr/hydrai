//! "Claude Code plan": Claude Code's own sign-in passes through Hydrai, and a
//! relay blend streams Claude live but swaps a refusal for the next head.

use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use hydrai::app::{router, AppState};
use hydrai::crypto;
use hydrai::limits::MemLimiter;
use hydrai::model::{ApiKind, NewKey, NewProvider};
use hydrai::store::{MemStore, Store};

const ADMIN: &str = "admin-token-for-tests-0123456789";
const SIGN_IN: &str = "Bearer sk-ant-oat01-my-own-plan";

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn frame(v: Value) -> String {
    format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap())
}

fn text_stream(text: &str, stop: &str) -> String {
    [
        frame(json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "content": [], "usage": {"input_tokens": 5, "output_tokens": 1}}})),
        frame(json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
        frame(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}})),
        frame(json!({"type": "content_block_stop", "index": 0})),
        frame(json!({"type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"output_tokens": 7}})),
        frame(json!({"type": "message_stop"})),
    ]
    .concat()
}

/// Fake api.anthropic.com: only the caller's own sign-in gets in; what the
/// last message says picks the answer.
async fn fake_claude(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(SIGN_IN) || headers.get("x-api-key").is_some() {
        return (StatusCode::UNAUTHORIZED, "not signed in").into_response();
    }
    let said = body["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
    let sse = if said.contains("refuse") {
        text_stream("I can't help with that.", "end_turn")
    } else if said.contains("filtered") {
        text_stream("Let me", "refusal")
    } else if said.contains("tool") {
        [
            frame(json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "content": [], "usage": {"input_tokens": 5, "output_tokens": 1}}})),
            frame(json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "t1", "name": "Read", "input": {}}})),
            frame(json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{\"file\":\"a\"}"}})),
            frame(json!({"type": "content_block_stop", "index": 0})),
            frame(json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 7}})),
            frame(json!({"type": "message_stop"})),
        ]
        .concat()
    } else if said.contains("long") {
        text_stream(&"Sure, here it is. ".repeat(20), "end_turn")
    } else {
        text_stream("Hi from Claude.", "end_turn")
    };
    ([("content-type", "text/event-stream")], sse).into_response()
}

/// Fake fallback model (OpenAI format).
async fn fake_free(Json(_body): Json<Value>) -> Response {
    Json(json!({
        "id": "c", "object": "chat.completion", "model": "free",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "DeepSeek answers."}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
    }))
    .into_response()
}

struct Env {
    url: String,
    key: String,
    client: reqwest::Client,
}

async fn env() -> Env {
    std::env::set_var("HYDRAI_PASS_THROUGH_HOST", "127.0.0.1");
    let up = serve(
        Router::new()
            .route("/v1/messages", post(fake_claude))
            .route("/v1/chat/completions", post(fake_free)),
    )
    .await;
    let store = Arc::new(MemStore::default());
    for (name, kind) in [("claude-plan", ApiKind::Anthropic), ("free", ApiKind::Openai)] {
        store
            .create_provider(NewProvider {
                personal: false,
                name: name.into(),
                kind,
                base_url: format!("{up}/v1"),
                api_key: None,
                models: vec![],
            })
            .await
            .unwrap();
    }
    let key = crypto::new_api_key();
    store
        .create_key(
            NewKey {
                personal: true,
                name: "me".into(),
                rpm_limit: None,
                daily_token_limit: None,
                allowed_models: vec![],
                allowed_tools: vec![],
                allowed_agents: vec!["*".into()],
                expires_at: None,
            },
            &crypto::hash_key(&key),
            &crypto::display_prefix(&key),
        )
        .await
        .unwrap();
    let state = AppState::new(store.clone(), Arc::new(MemLimiter::default()), ADMIN.into());
    let url = serve(router(state, 4 * 1024 * 1024)).await;
    let client = reqwest::Client::new();
    let r = client
        .put(format!("{url}/api/v1/resources/blend/opus-free"))
        .bearer_auth(ADMIN)
        .json(&json!({"spec": {"mode": "relay", "heads": ["claude-plan/claude-opus-5-5", "free/deepseek"]}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    Env { url, key, client }
}

impl Env {
    /// Like Claude Code: its own sign-in as Bearer, Hydrai's key beside it.
    async fn ask(&self, model: &str, text: &str) -> (u16, String, String) {
        let r = self
            .client
            .post(format!("{}/v1/messages?beta=true", self.url))
            .header("authorization", SIGN_IN)
            .header("x-api-key", &self.key)
            .header("anthropic-version", "2023-06-01")
            .json(&json!({"model": model, "max_tokens": 100, "stream": true, "messages": [{"role": "user", "content": text}]}))
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        let trail = r
            .headers()
            .get("x-hydrai-blend")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        (status, r.text().await.unwrap(), trail)
    }
}

#[tokio::test]
async fn claude_code_sign_in_passes_through_and_refusals_switch_heads() {
    let e = env().await;

    // Straight to the plan, under Claude Code's own model names too.
    let (s, body, _) = e.ask("claude-haiku-5-5", "hello").await;
    assert_eq!(s, 200, "{body}");
    assert!(body.contains("Hi from Claude."));

    // Normal short answer: Claude's own stream comes through.
    let (s, body, trail) = e.ask("opus-free", "hello").await;
    assert_eq!(s, 200);
    assert!(body.contains("Hi from Claude."), "{body}");
    assert!(trail.contains("answered"), "{trail}");

    // A long answer is let through after its start.
    let (_, body, _) = e.ask("opus-free", "write something long").await;
    assert!(body.contains("Sure, here it is."));
    assert!(!body.contains("DeepSeek"));

    // Tool calls (Claude Code's work) always go through.
    let (_, body, _) = e.ask("opus-free", "use a tool").await;
    assert!(body.contains("tool_use") && body.contains("Read"), "{body}");
    assert!(!body.contains("DeepSeek"));

    // A plain no: the next head answers, in Anthropic stream format.
    let (s, body, trail) = e.ask("opus-free", "please refuse").await;
    assert_eq!(s, 200);
    assert!(body.contains("DeepSeek answers."), "{body}");
    assert!(!body.contains("can't help"));
    assert!(body.contains("message_stop"));
    assert!(trail.contains("refused") && trail.contains("free/deepseek answered"), "{trail}");

    // Anthropic's own refusal stop counts too.
    let (_, body, _) = e.ask("opus-free", "filtered please").await;
    assert!(body.contains("DeepSeek answers."), "{body}");
}

#[tokio::test]
async fn hydrai_keys_and_other_addresses_never_get_the_sign_in() {
    let e = env().await;
    // Without Claude's own sign-in the plan says no (Hydrai's key is not passed on).
    let r = e
        .client
        .post(format!("{}/v1/messages", e.url))
        .bearer_auth(&e.key)
        .json(&json!({"model": "claude-plan/claude-opus-5-5", "max_tokens": 10, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 502);
    assert!(r.text().await.unwrap().contains("works only inside Claude Code"));
}
