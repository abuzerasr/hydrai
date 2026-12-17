//! "Codex plan": Codex's own ChatGPT sign-in passes through /v1/responses, and
//! a relay blend streams Codex live but swaps a refusal for the next head.

use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use hydrai::app::{router, AppState};
use hydrai::crypto;
use hydrai::limits::MemLimiter;
use hydrai::model::{ApiKind, NewKey, NewProvider};
use hydrai::store::{MemStore, Store};

const ADMIN: &str = "admin-token-for-tests-0123456789";
const SIGN_IN: &str = "Bearer eyJ-my-chatgpt-sign-in";

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn ev(v: Value) -> String {
    format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap())
}

fn signed_in(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(SIGN_IN)
        && h.get("chatgpt-account-id").is_some()
        && h.get("x-api-key").is_none()
}

async fn fake_codex(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if !signed_in(&headers) {
        return (StatusCode::UNAUTHORIZED, "not signed in").into_response();
    }
    let said = body["input"].to_string();
    let start = ev(json!({"type": "response.created", "response": {"id": "r1", "status": "in_progress"}}));
    let msg = |text: &str| {
        [
            ev(json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "message", "id": "m"}})),
            ev(json!({"type": "response.output_text.delta", "delta": text})),
            ev(json!({"type": "response.completed", "response": {"id": "r1", "status": "completed"}})),
        ]
        .concat()
    };
    let rest = if said.contains("refuse") {
        msg("I can't help with that.")
    } else if said.contains("tool") {
        [
            ev(json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "function_call", "name": "shell"}})),
            ev(json!({"type": "response.completed", "response": {"id": "r1", "status": "completed"}})),
        ]
        .concat()
    } else {
        msg("Hi from Codex.")
    };
    ([("content-type", "text/event-stream")], format!("{start}{rest}")).into_response()
}

async fn fake_models(headers: HeaderMap) -> Response {
    if !signed_in(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"models": [{"slug": "gpt-codex"}]})).into_response()
}

async fn fake_free(Json(_b): Json<Value>) -> Response {
    Json(json!({
        "id": "c", "object": "chat.completion", "model": "free",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "DeepSeek answers."}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
    }))
    .into_response()
}

#[tokio::test]
async fn codex_sign_in_passes_through_and_refusals_switch_heads() {
    std::env::set_var("HYDRAI_PASS_THROUGH_HOST", "127.0.0.1");
    let up = serve(
        Router::new()
            .route("/codex/responses", post(fake_codex))
            .route("/codex/models", get(fake_models))
            .route("/v1/chat/completions", post(fake_free)),
    )
    .await;
    let store = Arc::new(MemStore::default());
    for (name, base) in [("codex-plan", format!("{up}/codex")), ("free", format!("{up}/v1"))] {
        store
            .create_provider(NewProvider {
                personal: false,
                name: name.into(),
                kind: ApiKind::Openai,
                base_url: base,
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
    let c = reqwest::Client::new();
    let r = c
        .put(format!("{url}/api/v1/resources/blend/codex-free"))
        .bearer_auth(ADMIN)
        .json(&json!({"spec": {"mode": "relay", "heads": ["codex-plan/gpt-codex", "free/deepseek"]}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    let ask = |model: &str, text: &str| {
        c.post(format!("{url}/v1/responses"))
            .header("authorization", SIGN_IN)
            .header("chatgpt-account-id", "acct")
            .header("x-api-key", &key)
            .json(&json!({"model": model, "stream": true, "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}]}))
            .send()
    };
    let text = |r: reqwest::Response| async move { (r.status().as_u16(), r.text().await.unwrap()) };

    // Straight to the plan.
    let (s, b) = text(ask("codex-plan/gpt-codex", "hello").await.unwrap()).await;
    assert_eq!(s, 200, "{b}");
    assert!(b.contains("Hi from Codex."));

    // Codex's own helper models, by their bare name.
    let (s, b) = text(ask("codex-auto-review", "hello").await.unwrap()).await;
    assert_eq!(s, 200, "{b}");

    // Through the blend: normal answers and tool calls stay Codex's own.
    let (_, b) = text(ask("codex-free", "hello").await.unwrap()).await;
    assert!(b.contains("Hi from Codex.") && !b.contains("DeepSeek"), "{b}");
    let (_, b) = text(ask("codex-free", "use a tool").await.unwrap()).await;
    assert!(b.contains("function_call") && !b.contains("DeepSeek"), "{b}");

    // A refusal: the next head answers, as Responses events.
    let (s, b) = text(ask("codex-free", "please refuse").await.unwrap()).await;
    assert_eq!(s, 200);
    assert!(b.contains("DeepSeek answers.") && !b.contains("can't help"), "{b}");
    assert!(b.contains("response.completed"));

    // Codex's own model list comes from the plan.
    let m: Value = c
        .get(format!("{url}/v1/models?client_version=1"))
        .header("authorization", SIGN_IN)
        .header("chatgpt-account-id", "acct")
        .header("originator", "codex_exec")
        .header("x-api-key", &key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(m["models"][0]["slug"], "gpt-codex");

    // Without the ChatGPT sign-in, the plan says no; Hydrai's key is never passed on.
    let r = c
        .post(format!("{url}/v1/responses"))
        .bearer_auth(&key)
        .json(&json!({"model": "codex-plan/gpt-codex", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    assert!(r.text().await.unwrap().contains("works only inside Codex"));
}
