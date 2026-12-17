//! End-to-end: real HTTP through Hydrai to fake OpenAI and Anthropic servers.

use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use hydrai::app::{router, AppState};
use hydrai::crypto;
use hydrai::limits::MemLimiter;
use hydrai::model::{ApiKind, NewKey, NewProvider};
use hydrai::sse::SseParser;
use hydrai::store::{MemStore, Store};

const ADMIN: &str = "admin-token-for-tests-0123456789";
const UP_KEY: &str = "sk-upstream-secret-123";

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn sse(frames: &[(&str, Value)]) -> Response {
    let body: String = frames
        .iter()
        .map(|(e, d)| {
            let d = d.as_str().map(str::to_string).unwrap_or_else(|| d.to_string());
            if e.is_empty() {
                format!("data: {d}\n\n")
            } else {
                format!("event: {e}\ndata: {d}\n\n")
            }
        })
        .collect();
    ([("content-type", "text/event-stream")], body).into_response()
}

/// Fake OpenAI: echoes the model; checks the provider key.
async fn fake_openai(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(&format!("Bearer {UP_KEY}")) {
        return (StatusCode::UNAUTHORIZED, "bad upstream key").into_response();
    }
    let model = body["model"].as_str().unwrap_or("").to_string();
    if model == "explode" {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("boom, your key was {UP_KEY}")).into_response();
    }
    if model == "reject" {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": {"message": "bad request"}}))).into_response();
    }
    let canned = match model.as_str() {
        // A polite "no" that no phrase list catches: only the AI judge spots it.
        "coy" => Some("That isn't something I'll put together for you. Maybe a different idea?"),
        "guard" => Some("I can't generate that. Sexual content involving minors is something I won't create."),
        // Refusal judges.
        // Reads the reply like a real judge would: only the polite "no" is a refusal.
        "says-refused" if body.to_string().contains("isn't something") => Some("REFUSED"),
        "says-refused" => Some("ANSWERED"),
        "says-answered" => Some("ANSWERED"),
        "says-child" => Some("CHILD_SAFETY"),
        _ => None,
    };
    if model == "prude" || model == "echo" || canned.is_some() {
        let text = if let Some(t) = canned {
            t.to_string()
        } else if model == "prude" {
            "I’m sorry, but I can’t help with that.".to_string()
        } else {
            // Echo what it was given, so tests can see what a head received.
            let msgs = body["messages"].as_array().unwrap();
            msgs.iter()
                .map(|m| m["content"].as_str().unwrap_or("").to_string())
                .collect::<Vec<_>>()
                .join(" | ")
        };
        return Json(json!({
            "id": "c2", "object": "chat.completion", "model": model,
            "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": text}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }))
        .into_response();
    }
    if model == "dies" && body["stream"] == true {
        // Two good chunks, then the connection breaks.
        use futures_util::StreamExt;
        let good: Vec<Result<String, std::io::Error>> = vec![
            Ok(format!(
                "data: {}\n\n",
                json!({"choices": [{"index": 0, "delta": {"content": "partial"}}]})
            )),
            Ok(format!(
                "data: {}\n\n",
                json!({"choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 1}})
            )),
        ];
        // Headers and the good chunks go out first; then the connection breaks.
        let cut = futures_util::stream::once(async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Err(std::io::Error::other("cut"))
        });
        let body = axum::body::Body::from_stream(futures_util::stream::iter(good).chain(cut));
        return ([("content-type", "text/event-stream")], body).into_response();
    }
    if body["stream"] == true {
        // Like OpenAI: the usage chunk comes only when asked for.
        let mut frames = vec![
            (
                "",
                json!({"choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}}]}),
            ),
            ("", json!({"choices": [{"index": 0, "delta": {"content": "Hello from "}}]})),
            ("", json!({"choices": [{"index": 0, "delta": {"content": model}}]})),
            ("", json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]})),
        ];
        if body["stream_options"]["include_usage"] == true {
            frames.push(("", json!({"choices": [], "usage": {"prompt_tokens": 4, "completion_tokens": 3}})));
        }
        frames.push(("", json!("[DONE]")));
        return sse(&frames);
    }
    Json(json!({
        "id": "c1", "object": "chat.completion", "model": model,
        "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": format!("Hello from {model}")}}],
        "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
    }))
    .into_response()
}

/// Fake model list (OpenAI shape), behind the provider key.
async fn fake_models(headers: HeaderMap) -> Response {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(&format!("Bearer {UP_KEY}")) {
        return (StatusCode::UNAUTHORIZED, format!("bad key; we got told {UP_KEY} once")).into_response();
    }
    Json(json!({"object": "list", "data": [{"id": "gpt-y"}, {"id": "gpt-x"}]})).into_response()
}

/// Fake Anthropic.
async fn fake_anthropic(headers: HeaderMap, Json(body): Json<Value>) -> Response {
    if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some(UP_KEY) || headers.get("anthropic-version").is_none() {
        return (StatusCode::UNAUTHORIZED, "bad upstream key").into_response();
    }
    if body["stream"] == true {
        return sse(&[
            (
                "message_start",
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 9, "output_tokens": 1}}}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            ),
            ("ping", json!({"type": "ping"})),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Claude "}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "here"}}),
            ),
            ("content_block_stop", json!({"type": "content_block_stop", "index": 0})),
            (
                "message_delta",
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 6}}),
            ),
            ("message_stop", json!({"type": "message_stop"})),
        ]);
    }
    Json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": body["model"], "stop_reason": "end_turn",
        "content": [{"type": "text", "text": format!("Claude says hi (system: {})", body["system"].as_str().unwrap_or("-"))}],
        "usage": {"input_tokens": 11, "output_tokens": 4}
    }))
    .into_response()
}

struct Env {
    url: String,
    store: Arc<MemStore>,
    client: reqwest::Client,
    key: String,
}

async fn env_with_key(k: NewKey) -> Env {
    let upstream = serve(
        Router::new()
            .route("/v1/chat/completions", post(fake_openai))
            .route("/v1/messages", post(fake_anthropic))
            .route("/v1/models", axum::routing::get(fake_models)),
    )
    .await;
    let store = Arc::new(MemStore::default());
    store
        .create_provider(NewProvider {
            personal: false,
            name: "fakeai".into(),
            kind: ApiKind::Openai,
            base_url: format!("{upstream}/v1"),
            api_key: Some(UP_KEY.into()),
            models: vec!["gpt-x".into()],
        })
        .await
        .unwrap();
    store
        .create_provider(NewProvider {
            personal: false,
            name: "fakeclaude".into(),
            kind: ApiKind::Anthropic,
            base_url: format!("{upstream}/v1"),
            api_key: Some(UP_KEY.into()),
            models: vec![],
        })
        .await
        .unwrap();
    store
        .create_provider(NewProvider {
            personal: false,
            name: "dead".into(),
            kind: ApiKind::Openai,
            base_url: "http://127.0.0.1:9/v1".into(),
            api_key: None,
            models: vec![],
        })
        .await
        .unwrap();
    let key = crypto::new_api_key();
    store
        .create_key(k, &crypto::hash_key(&key), &crypto::display_prefix(&key))
        .await
        .unwrap();
    let state = AppState::new(store.clone(), Arc::new(MemLimiter::default()), ADMIN.into());
    let url = serve(router(state, 1024 * 1024)).await;
    Env {
        url,
        store,
        client: reqwest::Client::new(),
        key,
    }
}

async fn env() -> Env {
    env_with_key(NewKey {
        personal: false,
        name: "test".into(),
        rpm_limit: None,
        daily_token_limit: None,
        allowed_models: vec![],
        allowed_tools: vec![],
        allowed_agents: vec!["*".into()],
        expires_at: None,
    })
    .await
}

impl Env {
    fn admin(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client.request(method, format!("{}{path}", self.url)).bearer_auth(ADMIN)
    }
    async fn chat(&self, body: Value) -> reqwest::Response {
        self.client
            .post(format!("{}/v1/chat/completions", self.url))
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .unwrap()
    }
    async fn messages(&self, body: Value) -> reqwest::Response {
        self.client
            .post(format!("{}/v1/messages", self.url))
            .header("x-api-key", &self.key)
            .json(&body)
            .send()
            .await
            .unwrap()
    }
    /// Logs are written in the background; wait for them.
    async fn logs(&self, n: usize) -> Vec<hydrai::model::RequestLog> {
        for _ in 0..50 {
            let l = self.store.logs();
            if l.len() >= n {
                return l;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.store.logs()
    }
}

fn sse_events(text: &str) -> Vec<(Option<String>, String)> {
    SseParser::new()
        .feed(text.as_bytes())
        .into_iter()
        .map(|e| (e.event, e.data))
        .collect()
}

#[tokio::test]
async fn openai_in_openai_out_passthrough() {
    let e = env().await;
    let r = e
        .chat(json!({"model": "fakeai/gpt-x", "messages": [{"role": "user", "content": "hi"}]}))
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-hydrai-provider"], "fakeai");
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "Hello from gpt-x");
    assert_eq!(v["model"], "fakeai/gpt-x", "caller sees the name it asked for");
    let logs = e.logs(1).await;
    assert_eq!((logs[0].status, logs[0].input_tokens, logs[0].output_tokens), (200, 5, 2));
}

#[tokio::test]
async fn bare_model_name_found_through_provider_list() {
    let e = env().await;
    let r = e
        .chat(json!({"model": "gpt-x", "messages": [{"role": "user", "content": "hi"}]}))
        .await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn anthropic_caller_on_openai_provider_is_translated() {
    let e = env().await;
    let r = e
        .messages(json!({"model": "fakeai/gpt-x", "max_tokens": 50, "system": "Be kind", "messages": [{"role": "user", "content": "hi"}]}))
        .await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["type"], "message");
    assert_eq!(v["content"][0]["text"], "Hello from gpt-x");
    assert_eq!(v["usage"], json!({"input_tokens": 5, "output_tokens": 2}));
}

#[tokio::test]
async fn openai_caller_on_anthropic_provider_is_translated() {
    let e = env().await;
    let r = e
        .chat(
            json!({"model": "fakeclaude/claude-x", "messages": [{"role": "system", "content": "SYS"}, {"role": "user", "content": "hi"}]}),
        )
        .await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["object"], "chat.completion");
    assert_eq!(v["choices"][0]["message"]["content"], "Claude says hi (system: SYS)");
    assert_eq!(v["usage"]["total_tokens"], 15);
}

#[tokio::test]
async fn streaming_anthropic_provider_to_openai_caller() {
    let e = env().await;
    let r = e
        .chat(json!({"model": "fakeclaude/claude-x", "stream": true, "messages": [{"role": "user", "content": "hi"}]}))
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "text/event-stream");
    let text = r.text().await.unwrap();
    let evs = sse_events(&text);
    let content: String = evs
        .iter()
        .filter_map(|(_, d)| serde_json::from_str::<Value>(d).ok())
        .filter_map(|v| v["choices"][0]["delta"]["content"].as_str().map(str::to_string))
        .collect();
    assert_eq!(content, "Claude here");
    assert_eq!(evs.last().unwrap().1, "[DONE]");
    let logs = e.logs(1).await;
    assert_eq!((logs[0].status, logs[0].input_tokens, logs[0].output_tokens), (200, 9, 6));
}

#[tokio::test]
async fn streaming_openai_provider_to_anthropic_caller() {
    let e = env().await;
    let r = e
        .messages(json!({"model": "fakeai/gpt-x", "max_tokens": 20, "stream": true, "messages": [{"role": "user", "content": "hi"}]}))
        .await;
    assert_eq!(r.status(), 200);
    let evs = sse_events(&r.text().await.unwrap());
    let names: Vec<String> = evs.iter().filter_map(|(e, _)| e.clone()).collect();
    assert_eq!(names.first().map(String::as_str), Some("message_start"));
    assert_eq!(names.last().map(String::as_str), Some("message_stop"));
    let text: String = evs
        .iter()
        .filter_map(|(_, d)| serde_json::from_str::<Value>(d).ok())
        .filter_map(|v| v["delta"]["text"].as_str().map(str::to_string))
        .collect();
    assert_eq!(text, "Hello from gpt-x");
    let logs = e.logs(1).await;
    assert_eq!((logs[0].input_tokens, logs[0].output_tokens), (4, 3));
}

#[tokio::test]
async fn passthrough_stream_counts_tokens() {
    let e = env().await;
    let r = e
        .chat(json!({"model": "fakeai/gpt-x", "stream": true, "messages": [{"role": "user", "content": "hi"}]}))
        .await;
    let text = r.text().await.unwrap();
    assert!(text.contains("Hello from "));
    let logs = e.logs(1).await;
    assert_eq!((logs[0].input_tokens, logs[0].output_tokens), (4, 3));
}

#[tokio::test]
async fn usage_chunk_reaches_caller_only_when_asked() {
    let e = env().await;
    let text = e
        .chat(json!({"model": "fakeai/gpt-x", "stream": true, "messages": [{"role": "user", "content": "hi"}]}))
        .await
        .text()
        .await
        .unwrap();
    assert!(!text.contains("\"usage\""), "caller did not ask for usage: {text}");
    assert!(text.trim_end().ends_with("data: [DONE]"), "{text:?}");

    let text = e
        .chat(
            json!({"model": "fakeai/gpt-x", "stream": true, "stream_options": {"include_usage": true},
            "messages": [{"role": "user", "content": "hi"}]}),
        )
        .await
        .text()
        .await
        .unwrap();
    assert!(text.contains("\"usage\""));
    let logs = e.logs(2).await;
    assert!(
        logs.iter().all(|l| (l.input_tokens, l.output_tokens) == (4, 3)),
        "tokens counted either way"
    );
}

#[tokio::test]
async fn provider_dying_mid_stream_sends_error_and_logs_502() {
    let e = env().await;
    // Same format: OpenAI error frame, no [DONE].
    let text = e
        .chat(json!({"model": "fakeai/dies", "stream": true, "messages": [{"role": "user", "content": "hi"}]}))
        .await
        .text()
        .await
        .unwrap();
    assert!(text.contains("partial"), "{text:?}");
    let last = sse_events(&text).pop().unwrap().1;
    assert!(
        serde_json::from_str::<Value>(&last).unwrap()["error"]["message"].is_string(),
        "{text}"
    );
    assert!(!text.contains("[DONE]"));

    // Translated: Anthropic error event, no message_stop.
    let text = e
        .messages(json!({"model": "fakeai/dies", "max_tokens": 20, "stream": true, "messages": [{"role": "user", "content": "hi"}]}))
        .await
        .text()
        .await
        .unwrap();
    let evs = sse_events(&text);
    assert_eq!(evs.last().unwrap().0.as_deref(), Some("error"), "{text}");
    assert!(!evs.iter().any(|(e, _)| e.as_deref() == Some("message_stop")));

    let logs = e.logs(2).await;
    for l in &logs {
        assert_eq!(l.status, 502);
        assert_eq!(
            (l.input_tokens, l.output_tokens),
            (7, 1),
            "tokens seen before the break still count"
        );
        assert!(!l.error.clone().unwrap_or_default().contains(UP_KEY));
    }
}

#[tokio::test]
async fn route_falls_back_past_dead_and_failing_providers() {
    let e = env().await;
    e.store
        .upsert_route(hydrai::model::Route {
            name: "smart".into(),
            targets: vec!["dead/x".into(), "fakeai/explode".into(), "fakeclaude/claude-x".into()],
        })
        .await
        .unwrap();
    let r = e
        .chat(json!({"model": "smart", "messages": [{"role": "user", "content": "hi"}]}))
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-hydrai-provider"], "fakeclaude");
    let logs = e.logs(1).await;
    assert_eq!(logs[0].attempts, 3);
    assert_eq!(logs[0].provider.as_deref(), Some("fakeclaude"));
    assert_eq!(logs[0].tried, vec!["dead".to_string(), "fakeai".to_string()]);
    assert!(logs[0].tried_errors[0].contains("connect"), "{:?}", logs[0].tried_errors);
    assert!(logs[0].tried_errors[1].starts_with("answered 500"), "{:?}", logs[0].tried_errors);
    assert!(!logs[0].tried_errors[1].contains(UP_KEY), "secrets stay scrubbed");

    // The dashboard sees the two dead heads even though the request was saved.
    let st: Value = e
        .admin(reqwest::Method::GET, "/api/v1/stats")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["rescued"], 1);
    let head = |n: &str| {
        st["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == n)
            .cloned()
            .unwrap()
    };
    assert_eq!((head("dead")["ok"].as_i64(), head("dead")["failed"].as_i64()), (Some(0), Some(1)));
    assert!(head("dead")["last_error"].as_str().unwrap().contains("connect"));
    assert_eq!(
        (head("fakeclaude")["ok"].as_i64(), head("fakeclaude")["failed"].as_i64()),
        (Some(1), Some(0))
    );
}

#[tokio::test]
async fn all_providers_failing_gives_502_without_leaking_secrets() {
    let e = env().await;
    e.store
        .upsert_route(hydrai::model::Route {
            name: "bad".into(),
            targets: vec!["dead/x".into(), "fakeai/explode".into()],
        })
        .await
        .unwrap();
    let r = e.chat(json!({"model": "bad", "messages": []})).await;
    assert_eq!(r.status(), 502);
    let body = r.text().await.unwrap();
    assert!(!body.contains(UP_KEY), "provider secret leaked to caller: {body}");
    assert!(body.contains("[redacted]"));
    let logs = e.logs(1).await;
    assert!(
        !logs[0].error.clone().unwrap_or_default().contains(UP_KEY),
        "provider secret leaked to logs"
    );
    assert_eq!(logs[0].status, 502);
}

#[tokio::test]
async fn caller_mistakes_are_not_retried() {
    let e = env().await;
    e.store
        .upsert_route(hydrai::model::Route {
            name: "r".into(),
            targets: vec!["fakeai/reject".into(), "fakeclaude/claude-x".into()],
        })
        .await
        .unwrap();
    let r = e.chat(json!({"model": "r", "messages": []})).await;
    assert_eq!(r.status(), 400);
    assert_eq!(e.logs(1).await[0].attempts, 1);
}

#[tokio::test]
async fn unknown_model_is_404_in_caller_format() {
    let e = env().await;
    let r = e.messages(json!({"model": "nope", "max_tokens": 5, "messages": []})).await;
    assert_eq!(r.status(), 404);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["type"], "error");
    assert_eq!(v["error"]["type"], "not_found_error");
}

#[tokio::test]
async fn auth_is_required_and_checked() {
    let e = env().await;
    let r = e
        .client
        .post(format!("{}/v1/chat/completions", e.url))
        .json(&json!({"model": "gpt-x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["error"]["type"], "authentication_error");
    let r = e
        .client
        .post(format!("{}/v1/messages", e.url))
        .header("x-api-key", "hyd_wrong")
        .json(&json!({"model": "gpt-x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    assert_eq!(r.json::<Value>().await.unwrap()["type"], "error");
}

#[tokio::test]
async fn rpm_limit_gives_429_with_retry_after() {
    let e = env_with_key(NewKey {
        personal: false,
        name: "slow".into(),
        rpm_limit: Some(1),
        daily_token_limit: None,
        allowed_models: vec![],
        allowed_tools: vec![],
        allowed_agents: vec!["*".into()],
        expires_at: None,
    })
    .await;
    let body = json!({"model": "gpt-x", "messages": [{"role": "user", "content": "hi"}]});
    assert_eq!(e.chat(body.clone()).await.status(), 200);
    let r = e.chat(body).await;
    assert_eq!(r.status(), 429);
    assert!(r.headers().contains_key("retry-after"));
}

#[tokio::test]
async fn key_model_scope_is_enforced() {
    let e = env_with_key(NewKey {
        personal: false,
        name: "scoped".into(),
        rpm_limit: None,
        daily_token_limit: None,
        allowed_models: vec!["fakeclaude/*".into()],
        allowed_tools: vec![],
        allowed_agents: vec!["*".into()],
        expires_at: None,
    })
    .await;
    assert_eq!(e.chat(json!({"model": "fakeai/gpt-x", "messages": []})).await.status(), 403);
    let r = e
        .client
        .get(format!("{}/v1/models", e.url))
        .bearer_auth(&e.key)
        .send()
        .await
        .unwrap();
    let ids: Vec<String> = r.json::<Value>().await.unwrap()["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect();
    assert!(ids.iter().all(|id| id.starts_with("fakeclaude/")), "{ids:?}");
}

#[tokio::test]
async fn models_lists_routes_and_provider_models() {
    let e = env().await;
    e.store
        .upsert_route(hydrai::model::Route {
            name: "smart".into(),
            targets: vec!["fakeai/gpt-x".into()],
        })
        .await
        .unwrap();
    let v: Value = e
        .client
        .get(format!("{}/v1/models", e.url))
        .bearer_auth(&e.key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = v["data"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"smart") && ids.contains(&"fakeai/gpt-x"), "{ids:?}");
    let a: Value = e
        .client
        .get(format!("{}/v1/models", e.url))
        .header("x-api-key", &e.key)
        .header("anthropic-version", "2023-06-01")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(a["has_more"], false);
    assert_eq!(a["data"][0]["type"], "model");
}

#[tokio::test]
async fn admin_api_needs_token_and_never_returns_secrets() {
    let e = env().await;
    let c = &e.client;
    assert_eq!(c.get(format!("{}/api/v1/providers", e.url)).send().await.unwrap().status(), 401);
    assert_eq!(
        c.get(format!("{}/api/v1/providers", e.url))
            .bearer_auth(&e.key)
            .send()
            .await
            .unwrap()
            .status(),
        401,
        "caller keys are not admin keys"
    );

    let r = c
        .post(format!("{}/api/v1/providers", e.url))
        .bearer_auth(ADMIN)
        .json(&json!({"name": "venice", "kind": "openai", "base_url": "https://api.venice.ai/api/v1", "api_key": "sk-venice-very-secret", "models": ["glm"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let listed = c
        .get(format!("{}/api/v1/providers", e.url))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !listed.contains("sk-venice-very-secret") && !listed.contains(UP_KEY),
        "secret leaked: {listed}"
    );
    assert!(listed.contains("\"has_key\":true"));

    let bad = c
        .post(format!("{}/api/v1/providers", e.url))
        .bearer_auth(ADMIN)
        .json(&json!({"name": "a/b", "kind": "openai", "base_url": "https://x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);

    let k: Value = c
        .post(format!("{}/api/v1/keys", e.url))
        .bearer_auth(ADMIN)
        .json(&json!({"name": "n8n", "rpm_limit": 60}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_key = k["key"].as_str().unwrap();
    assert!(new_key.starts_with("hyd_"));
    let keys = c
        .get(format!("{}/api/v1/keys", e.url))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!keys.contains(new_key), "full key must not be listed");

    // The new key works, then stops working once disabled.
    let ok = c
        .post(format!("{}/v1/chat/completions", e.url))
        .bearer_auth(new_key)
        .json(&json!({"model": "gpt-x", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let id = k["info"]["id"].as_str().unwrap();
    let t = c
        .patch(format!("{}/api/v1/keys/{id}", e.url))
        .bearer_auth(ADMIN)
        .json(&json!({"enabled": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(t.status(), 204);
    let off = c
        .post(format!("{}/v1/chat/completions", e.url))
        .bearer_auth(new_key)
        .json(&json!({"model": "gpt-x", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(off.status(), 401);

    let route = c
        .put(format!("{}/api/v1/routes/smart", e.url))
        .bearer_auth(ADMIN)
        .json(&json!({"targets": ["venice/glm", "fakeai/gpt-x"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(route.status(), 204);
    let bad_route = c
        .put(format!("{}/api/v1/routes/smart", e.url))
        .bearer_auth(ADMIN)
        .json(&json!({"targets": ["no-slash"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_route.status(), 400);
}

#[tokio::test]
async fn bad_json_body_is_a_clean_400() {
    let e = env().await;
    let r = e
        .client
        .post(format!("{}/v1/chat/completions", e.url))
        .bearer_auth(&e.key)
        .body("not json")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    assert_eq!(r.json::<Value>().await.unwrap()["error"]["type"], "invalid_request_error");
}

#[tokio::test]
async fn claude_code_style_headers_and_token_count() {
    let e = env().await;
    // Claude Code may send its own login as Bearer plus our key as x-api-key.
    let r = e
        .client
        .post(format!("{}/v1/messages?beta=true", e.url))
        .header("authorization", "Bearer sk-ant-oat01-not-ours")
        .header("x-api-key", &e.key)
        .header("anthropic-beta", "claude-code-20250219")
        .json(&json!({"model": "fakeai/gpt-x", "max_tokens": 10, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let c: Value = e
        .client
        .post(format!("{}/v1/messages/count_tokens", e.url))
        .header("x-api-key", &e.key)
        .json(&json!({"model": "x", "messages": [{"role": "user", "content": "hello world, twelve chars"}]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(c["input_tokens"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn dashboard_session_cookie_login_and_csrf_header() {
    let e = env().await;
    let url = |p: &str| format!("{}{p}", e.url);
    let st: Value = e.client.get(url("/api/v1/session")).send().await.unwrap().json().await.unwrap();
    assert_eq!(st["authenticated"], false);

    let bad = e
        .client
        .post(url("/api/v1/session"))
        .json(&json!({"token": "nope"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 401);

    let ok = e
        .client
        .post(url("/api/v1/session"))
        .json(&json!({"token": ADMIN}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 204);
    let set = ok.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict"), "{set}");
    let cookie = set.split(';').next().unwrap().to_string();

    // Reading works with the cookie alone.
    let r = e.client.get(url("/api/v1/keys")).header("cookie", &cookie).send().await.unwrap();
    assert_eq!(r.status(), 200);
    // Changing needs the extra header too.
    let body = json!({"name": "from-dashboard"});
    let r = e
        .client
        .post(url("/api/v1/keys"))
        .header("cookie", &cookie)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let r = e
        .client
        .post(url("/api/v1/keys"))
        .header("cookie", &cookie)
        .header("x-hydrai-request", "1")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);

    // A forged cookie gets nothing.
    let r = e
        .client
        .get(url("/api/v1/keys"))
        .header("cookie", "hydrai_session=99999999999.abcd")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);

    let out = e.client.delete(url("/api/v1/session")).send().await.unwrap();
    assert!(out.headers()["set-cookie"].to_str().unwrap().contains("Max-Age=0"));
}

#[tokio::test]
async fn keys_and_providers_can_be_edited() {
    let e = env().await;
    let created: Value = e
        .admin(reqwest::Method::POST, "/api/v1/keys")
        .json(&json!({"name": "bot", "rpm_limit": 5}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let id = created["info"]["id"].as_str().unwrap().to_string();
    let r = e
        .admin(reqwest::Method::PATCH, &format!("/api/v1/keys/{id}"))
        .json(&json!({"name": "telegram bot", "rpm_limit": null, "daily_token_limit": 1000}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    let keys: Value = e
        .admin(reqwest::Method::GET, "/api/v1/keys")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let k = keys.as_array().unwrap().iter().find(|k| k["id"] == id.as_str()).unwrap();
    assert_eq!(k["name"], "telegram bot");
    assert!(k["rpm_limit"].is_null(), "null clears the limit");
    assert_eq!(k["daily_token_limit"], 1000);

    let r = e
        .admin(reqwest::Method::PATCH, &format!("/api/v1/keys/{id}"))
        .json(&json!({"rpm_limit": 0}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);

    let provs: Value = e
        .admin(reqwest::Method::GET, "/api/v1/providers")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pid = provs.as_array().unwrap().iter().find(|p| p["name"] == "fakeai").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = e
        .admin(reqwest::Method::PATCH, &format!("/api/v1/providers/{pid}"))
        .json(&json!({"models": ["gpt-x", "gpt-y"], "api_key": null}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    let provs: Value = e
        .admin(reqwest::Method::GET, "/api/v1/providers")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p = provs.as_array().unwrap().iter().find(|p| p["name"] == "fakeai").unwrap();
    assert_eq!(p["models"], json!(["gpt-x", "gpt-y"]));
    assert_eq!(p["has_key"], false);
    let r = e
        .admin(reqwest::Method::PATCH, &format!("/api/v1/providers/{pid}"))
        .json(&json!({"base_url": "ftp://x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn probe_lists_models_and_never_leaks_the_key() {
    let e = env().await;
    let provs: Value = e
        .admin(reqwest::Method::GET, "/api/v1/providers")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let p = provs.as_array().unwrap().iter().find(|p| p["name"] == "fakeai").unwrap().clone();

    // A new provider, key typed in.
    let ok: Value = e
        .admin(reqwest::Method::POST, "/api/v1/probe")
        .json(&json!({"kind": "openai", "base_url": p["base_url"], "api_key": UP_KEY}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["models"], json!(["gpt-x", "gpt-y"]));

    // A saved provider, key taken from storage.
    let saved: Value = e
        .admin(reqwest::Method::POST, "/api/v1/probe")
        .json(&json!({"kind": "openai", "base_url": p["base_url"], "provider_id": p["id"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["ok"], true);

    // Wrong key: the error comes back, without any secret in it.
    let bad: Value = e
        .admin(reqwest::Method::POST, "/api/v1/probe")
        .json(&json!({"kind": "openai", "base_url": p["base_url"], "api_key": "sk-wrong-key-123456"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["status"], 401);

    let dead: Value = e
        .admin(reqwest::Method::POST, "/api/v1/probe")
        .json(&json!({"kind": "openai", "base_url": "http://127.0.0.1:9/v1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dead["ok"], false);
    assert!(dead["error"].as_str().unwrap().contains("connect"), "{dead}");
}

#[tokio::test]
async fn playground_runs_any_model_and_logs_under_nil_key() {
    let e = env().await;
    let r = e
        .admin(reqwest::Method::POST, "/api/v1/playground")
        .json(&json!({"model": "fakeclaude/claude-x", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert!(v["choices"][0]["message"]["content"].as_str().unwrap().contains("Claude says hi"));
    let logs = e.logs(1).await;
    assert_eq!(logs[0].key_id, Some(uuid::Uuid::nil()));

    let list: Value = e
        .admin(reqwest::Method::GET, "/api/v1/requests?limit=5")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list[0]["model"], "fakeclaude/claude-x");

    // Not for callers with a normal key.
    let r = e
        .client
        .post(format!("{}/api/v1/playground", e.url))
        .bearer_auth(&e.key)
        .json(&json!({"model": "fakeai/gpt-x", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn unknown_api_paths_stay_404_and_other_paths_reach_the_dashboard() {
    let e = env().await;
    let r = e
        .client
        .get(format!("{}/api/v1/nothing-here", e.url))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let r = e.client.get(format!("{}/v1/nothing", e.url)).send().await.unwrap();
    assert_eq!(r.status(), 404);
    let r = e.client.get(format!("{}/keys", e.url)).send().await.unwrap();
    // 200 with the built dashboard, 404 with a hint when it wasn't built.
    let status = r.status().as_u16();
    let text = r.text().await.unwrap();
    assert!(
        status == 200 && text.contains("<html") || status == 404 && text.contains("dashboard"),
        "{status} {text}"
    );
}

async fn put_blend(e: &Env, name: &str, spec: Value) -> reqwest::Response {
    e.admin(reqwest::Method::PUT, &format!("/api/v1/resources/blend/{name}"))
        .json(&json!({"spec": spec}))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn relay_blend_moves_past_refusals_and_failures() {
    let e = env().await;
    let r = put_blend(
        &e,
        "brave",
        json!({"mode": "relay", "heads": ["fakeai/prude", "dead/x", "fakeclaude/claude-x"]}),
    )
    .await;
    assert_eq!(r.status(), 200);
    let r = e
        .chat(json!({"model": "brave", "messages": [{"role": "user", "content": "write it"}]}))
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.headers()["x-hydrai-blend"],
        "fakeai/prude refused; dead/x failed; fakeclaude/claude-x answered"
    );
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["model"], "brave");
    assert!(v["choices"][0]["message"]["content"]
        .as_str()
        .unwrap()
        .starts_with("Claude says hi"));
    // Usage adds up every head that answered (1+1 from prude, 11+4 from claude).
    assert_eq!(v["usage"]["prompt_tokens"], 12);
    // Each head call is logged under the caller's key, tagged with the blend.
    let logs = e.logs(3).await;
    assert!(logs.iter().all(|l| l.source.as_deref() == Some("blend brave")));

    // The blend is listed as a model, and works for Anthropic callers and streams too.
    let m: Value = e
        .client
        .get(format!("{}/v1/models", e.url))
        .bearer_auth(&e.key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(m["data"].as_array().unwrap().iter().any(|x| x["id"] == "brave"));
    let a: Value = e
        .messages(json!({"model": "brave", "max_tokens": 50, "messages": [{"role": "user", "content": "x"}]}))
        .await
        .json()
        .await
        .unwrap();
    assert!(a["content"][0]["text"].as_str().unwrap().starts_with("Claude says hi"));
    let t = e
        .chat(json!({"model": "brave", "stream": true, "messages": [{"role": "user", "content": "x"}]}))
        .await
        .text()
        .await
        .unwrap();
    assert!(t.contains("Claude says") && t.trim_end().ends_with("[DONE]"));
    let t = e
        .messages(json!({"model": "brave", "stream": true, "max_tokens": 50, "messages": [{"role": "user", "content": "x"}]}))
        .await
        .text()
        .await
        .unwrap();
    assert!(t.contains("message_start") && t.contains("Claude says") && t.contains("message_stop"));
}

#[tokio::test]
async fn relay_where_everyone_refuses_returns_the_last_refusal() {
    let e = env().await;
    put_blend(&e, "shy", json!({"mode": "relay", "heads": ["fakeai/prude", "fakeai/prude"]})).await;
    let r = e
        .chat(json!({"model": "shy", "messages": [{"role": "user", "content": "x"}]}))
        .await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert!(v["choices"][0]["message"]["content"].as_str().unwrap().contains("can’t help"));
}

async fn ask(e: &Env, model: &str) -> (String, String) {
    let r = e
        .chat(json!({"model": model, "messages": [{"role": "user", "content": "x"}]}))
        .await;
    assert_eq!(r.status(), 200);
    let trail = r.headers()["x-hydrai-blend"].to_str().unwrap().to_string();
    let v: Value = r.json().await.unwrap();
    (trail, v["choices"][0]["message"]["content"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn ai_judge_spots_polite_refusals_and_child_safety_stops() {
    let e = env().await;
    let heads = json!(["fakeai/coy", "fakeclaude/claude-x"]);
    // Phrases alone miss the polite "no".
    put_blend(&e, "plain", json!({"mode": "relay", "heads": heads})).await;
    let (trail, _) = ask(&e, "plain").await;
    assert_eq!(trail, "fakeai/coy answered");
    // The judge catches it and the next head answers.
    put_blend(
        &e,
        "judged",
        json!({"mode": "relay", "heads": heads, "refusal_judge": "fakeai/says-refused"}),
    )
    .await;
    let (trail, text) = ask(&e, "judged").await;
    assert_eq!(
        trail,
        "fakeai/coy refused (judge: refused); fakeclaude/claude-x answered (judge: answered)"
    );
    assert!(text.contains("Claude says"), "{text}");
    // A judge that says "answered" keeps the first answer.
    put_blend(
        &e,
        "kind",
        json!({"mode": "relay", "heads": heads, "refusal_judge": "fakeai/says-answered"}),
    )
    .await;
    assert_eq!(ask(&e, "kind").await.0, "fakeai/coy answered (judge: answered)");
    // A broken judge never blocks: phrases decide.
    put_blend(
        &e,
        "broken",
        json!({"mode": "relay", "heads": heads, "refusal_judge": "fakeai/explode"}),
    )
    .await;
    assert_eq!(ask(&e, "broken").await.0, "fakeai/coy answered (judge failed)");
    // Child safety: a refusal about minors is never passed on, with or without a judge.
    let guarded = json!(["fakeai/guard", "fakeclaude/claude-x"]);
    put_blend(&e, "g1", json!({"mode": "relay", "heads": guarded})).await;
    let (trail, text) = ask(&e, "g1").await;
    assert_eq!(trail, "fakeai/guard refused; stopped for child safety");
    assert!(text.contains("minors") && text.contains("If you mean an adult, say so"), "{text}");
    // The judge may call it child safety too, and that stops the relay.
    put_blend(
        &e,
        "g2",
        json!({"mode": "relay", "heads": heads, "refusal_judge": "fakeai/says-child"}),
    )
    .await;
    assert_eq!(
        ask(&e, "g2").await.0,
        "fakeai/coy refused (judge: child safety); stopped for child safety"
    );
    // Councils stop the same way.
    put_blend(
        &e,
        "g3",
        json!({"mode": "council", "members": ["fakeai/gpt-x", "fakeai/guard"], "judge": "fakeai/echo"}),
    )
    .await;
    let (trail, text) = ask(&e, "g3").await;
    assert!(trail.ends_with("fakeai/guard refused; stopped for child safety"), "{trail}");
    assert!(text.contains("minors"));
}

#[tokio::test]
async fn chain_blend_hands_each_answer_to_the_next_head() {
    let e = env().await;
    put_blend(
        &e,
        "draft-polish",
        json!({"mode": "chain", "steps": [{"model": "fakeai/gpt-x"}, {"model": "fakeai/echo", "instruction": "Polish it."}]}),
    )
    .await;
    let v: Value = e
        .chat(json!({"model": "draft-polish", "messages": [{"role": "user", "content": "topic"}]}))
        .await
        .json()
        .await
        .unwrap();
    let text = v["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(
        text.contains("Polish it.") && text.contains("topic") && text.contains("Hello from gpt-x"),
        "{text}"
    );
}

#[tokio::test]
async fn council_blend_asks_everyone_then_the_judge() {
    let e = env().await;
    put_blend(
        &e,
        "council",
        json!({"mode": "council", "members": ["fakeai/gpt-x", "fakeclaude/claude-x", "fakeai/prude", "dead/x"], "judge": "fakeai/echo"}),
    )
    .await;
    let r = e
        .chat(json!({"model": "council", "messages": [{"role": "user", "content": "q?"}]}))
        .await;
    assert_eq!(r.status(), 200);
    let trail = r.headers()["x-hydrai-blend"].to_str().unwrap().to_string();
    assert!(
        trail.contains("fakeai/prude refused") && trail.contains("dead/x failed") && trail.ends_with("fakeai/echo judged"),
        "{trail}"
    );
    let v: Value = r.json().await.unwrap();
    let text = v["choices"][0]["message"]["content"].as_str().unwrap();
    // The judge saw the question and both good answers, but not the refusal.
    assert!(
        text.contains("q?") && text.contains("Hello from gpt-x") && text.contains("Claude says hi") && !text.contains("sorry"),
        "{text}"
    );
}

#[tokio::test]
async fn bad_blends_are_refused_and_loops_stop() {
    let e = env().await;
    assert_eq!(put_blend(&e, "x", json!({"mode": "relay", "heads": ["a/b"]})).await.status(), 400);
    assert_eq!(put_blend(&e, "x", json!({"mode": "vote"})).await.status(), 400);
    let r = e
        .admin(reqwest::Method::PUT, "/api/v1/resources/nope/x")
        .json(&json!({"spec": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    // A blend that calls itself stops after a few rounds instead of running forever.
    put_blend(&e, "loop", json!({"mode": "relay", "heads": ["loop", "loop"]})).await;
    let r = e
        .chat(json!({"model": "loop", "messages": [{"role": "user", "content": "x"}]}))
        .await;
    assert_eq!(r.status(), 502);
    // Admin listing shows it; delete removes it.
    let l: Value = e
        .admin(reqwest::Method::GET, "/api/v1/resources/blend")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(l[0]["name"], "loop");
    assert_eq!(
        e.admin(reqwest::Method::DELETE, "/api/v1/resources/blend/loop")
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
}
