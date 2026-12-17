//! The setup helper end to end, with a fake model that picks tools and a fake
//! provider that checks its key. Checks: nothing changes before "Do it", keys
//! never reach the model, bad proposals are refused, a card runs once.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use hydrai::app::{router, AppState};
use hydrai::limits::MemLimiter;
use hydrai::model::{ApiKind, NewProvider};
use hydrai::store::{MemStore, Store};

const ADMIN: &str = "admin-token-for-tests-0123456789";
const GOOD_KEY: &str = "good-key-0123456789";

type Seen = Arc<Mutex<Vec<String>>>;

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn call(name: &str, args: Value) -> Value {
    json!([{"id": "t1", "type": "function", "function": {"name": name, "arguments": args.to_string()}}])
}

/// The fake model: decides from the newest user message; after a tool result it just talks.
async fn model(State((seen, base)): State<(Seen, Arc<String>)>, Json(b): Json<Value>) -> Response {
    seen.lock().unwrap().push(b.to_string());
    let msgs = b["messages"].as_array().unwrap();
    let last = msgs.last().unwrap();
    let (content, tools) = if last["role"] == "tool" {
        (json!(format!("result: {}", last["content"].as_str().unwrap_or(""))), None)
    } else {
        let t = last["content"].as_str().unwrap_or("");
        if t.contains("add mine") {
            (
                Value::Null,
                Some(call(
                    "add_provider",
                    json!({"preset": "custom", "name": "mine", "base_url": format!("{base}/v1"),
                "needs_key": true, "say": "This adds your own server."}),
                )),
            )
        } else if t.contains("bad blend") {
            (
                Value::Null,
                Some(call("make_blend", json!({"name": "solo", "mode": "relay", "heads": ["fake/x"]}))),
            )
        } else if t.contains("refuses") {
            (
                Value::Null,
                Some(call(
                    "make_blend",
                    json!({"name": "smart", "mode": "relay", "heads": ["fake/gpt-5", "fake/plain"]}),
                )),
            )
        } else if t.contains("key for my blend") {
            (Value::Null, Some(call("make_key", json!({"name": "me", "models": ["subsy"]}))))
        } else if t.contains("bot for my blend") {
            let users = if t.contains("@abu") { json!(["@abu"]) } else { json!([]) };
            (
                Value::Null,
                Some(call(
                    "add_channel",
                    json!({"type": "telegram", "name": "bot", "answer_with": "subsy", "allowed_users": users}),
                )),
            )
        } else if t.contains("backup") {
            (
                Value::Null,
                Some(call(
                    "set_backup_order",
                    json!({"name": "smart", "models": ["fake/gpt-5", "fake/plain"]}),
                )),
            )
        } else if t.contains("ask my hermes") {
            (
                Value::Null,
                Some(call(
                    "add_outside_agent",
                    json!({"name": "scout", "kind": "hermes", "url": format!("{base}/v1"), "role": "knows my notes"}),
                )),
            )
        } else if t.contains("test it") {
            (Value::Null, Some(call("test_model", json!({"model": "fake/plain"}))))
        } else {
            (json!("Hello! I can set Hydrai up for you."), None)
        }
    };
    let mut msg = json!({"role": "assistant", "content": content});
    if let Some(t) = tools {
        msg["tool_calls"] = t;
    }
    Json(json!({"id": "c", "object": "chat.completion", "model": "x",
        "choices": [{"index": 0, "message": msg, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 2, "completion_tokens": 2, "total_tokens": 4}}))
    .into_response()
}

/// A provider that lists models only with the right key.
async fn models(headers: HeaderMap) -> Response {
    let ok = headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {GOOD_KEY}"));
    if ok {
        Json(json!({"data": [{"id": "m1"}, {"id": "m2"}]})).into_response()
    } else {
        (axum::http::StatusCode::UNAUTHORIZED, Json(json!({"error": {"message": "bad key"}}))).into_response()
    }
}

struct Env {
    url: String,
    seen: Seen,
    store: Arc<MemStore>,
    c: reqwest::Client,
}

impl Env {
    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let r = self
            .c
            .post(format!("{}/api/v1{path}", self.url))
            .bearer_auth(ADMIN)
            .json(&body)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn chat(&self, text: &str) -> Value {
        let (code, v) = self
            .post("/helper/chat", json!({"messages": [{"role": "user", "content": text}]}))
            .await;
        assert_eq!(code, 200, "{v}");
        v
    }
}

async fn env(with_model: bool) -> Env {
    let seen: Seen = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(model))
        .route("/v1/models", get(models))
        .with_state((seen.clone(), Arc::new(fake.clone())));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = Arc::new(MemStore::default());
    if with_model {
        store
            .create_provider(NewProvider {
                personal: false,
                name: "fake".into(),
                kind: ApiKind::Openai,
                base_url: format!("{fake}/v1"),
                api_key: None,
                models: vec!["plain".into(), "gpt-5".into(), "text-embedding-3".into()],
            })
            .await
            .unwrap();
    }
    let state = AppState::new(store.clone(), Arc::new(MemLimiter::default()), ADMIN.into());
    let url = serve(router(state, 1024 * 1024)).await;
    Env {
        url,
        seen,
        store,
        c: reqwest::Client::new(),
    }
}

#[tokio::test]
async fn with_no_ai_it_asks_for_one_first() {
    let e = env(false).await;
    assert_eq!(e.chat("hi").await["need_model"], true);
}

#[tokio::test]
async fn it_picks_a_good_chat_model() {
    let e = env(true).await;
    let r = e.c.get(format!("{}/api/v1/helper", e.url)).bearer_auth(ADMIN).send().await.unwrap();
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["model"], "fake/gpt-5");
    assert!(!v["models"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m.as_str().unwrap().contains("embedding")));
    assert_eq!(e.chat("hi").await["reply"], "Hello! I can set Hydrai up for you.");
}

#[tokio::test]
async fn changes_wait_for_the_tap_and_keys_never_reach_the_model() {
    let e = env(true).await;
    let pasted = "sk-pastedpastedpastedpasted123";
    let r = e.chat(&format!("add mine, my key is {pasted}")).await;
    assert_eq!(r["hidden"], true);
    let card = &r["cards"][0];
    assert_eq!(card["tool"], "add_provider");
    assert_eq!(card["needs"][0]["name"], "api_key");
    assert_eq!(r["reply"], "This adds your own server.");
    assert!(card["args"].get("say").is_none());
    // Nothing changed yet.
    assert_eq!(e.store.providers().await.unwrap().len(), 1);

    let id = card["id"].as_str().unwrap();
    let (code, v) = e.post("/helper/do", json!({"id": id})).await;
    assert_eq!(code, 400, "{v}");
    let (code, v) = e
        .post("/helper/do", json!({"id": id, "secrets": {"api_key": "wrong-key-000000"}}))
        .await;
    assert_eq!(code, 400);
    assert!(v["error"].as_str().unwrap().contains("didn't accept that key"), "{v}");
    let (code, v) = e.post("/helper/do", json!({"id": id, "secrets": {"api_key": GOOD_KEY}})).await;
    assert_eq!(code, 200, "{v}");
    assert!(v["text"].as_str().unwrap().contains("2 models"));
    let p = e.store.providers().await.unwrap().into_iter().find(|p| p.name == "mine").unwrap();
    assert_eq!(p.api_key.as_deref(), Some(GOOD_KEY));
    assert_eq!(p.models, vec!["m1", "m2"]);
    // A card runs once.
    assert_eq!(
        e.post("/helper/do", json!({"id": id, "secrets": {"api_key": GOOD_KEY}})).await.0,
        404
    );

    let all = e.seen.lock().unwrap().join("\n");
    assert!(!all.contains(pasted) && !all.contains(GOOD_KEY) && !all.contains("wrong-key"));
    assert!(all.contains("[hidden key]"));
}

#[tokio::test]
async fn bad_proposals_go_back_to_the_model_and_make_no_card() {
    let e = env(true).await;
    let r = e.chat("make a bad blend").await;
    assert!(r["cards"].as_array().unwrap().is_empty());
    assert!(r["reply"].as_str().unwrap().contains("Can't propose that"), "{r}");
    assert!(e.store.resources("blend").await.unwrap().is_empty());
}

#[tokio::test]
async fn looks_run_at_once_and_backup_orders_are_saved_on_tap() {
    let e = env(true).await;
    let r = e.chat("test it").await;
    assert_eq!(r["looked"][0], "test_model");
    assert!(r["reply"].as_str().unwrap().contains("fake/plain works"), "{r}");

    let r = e.chat("make a backup").await;
    assert!(e.store.route("smart").await.unwrap().is_none());
    let (code, _) = e.post("/helper/do", json!({"id": r["cards"][0]["id"]})).await;
    assert_eq!(code, 200);
    assert_eq!(
        e.store.route("smart").await.unwrap().unwrap().targets,
        vec!["fake/gpt-5", "fake/plain"]
    );
}

#[tokio::test]
async fn an_outside_agent_is_added_on_tap_and_never_replaced() {
    let e = env(true).await;
    let r = e.chat("let the others ask my hermes").await;
    assert_eq!(r["cards"][0]["needs"][0]["name"], "secret", "{r}");
    assert!(e.store.resources("agent").await.unwrap().is_empty());
    let old = e.chat("let the others ask my hermes").await;
    let (code, v) = e
        .post("/helper/do", json!({"id": r["cards"][0]["id"], "secrets": {"secret": GOOD_KEY}}))
        .await;
    assert_eq!(code, 200, "{v}");
    assert!(v["text"].as_str().unwrap().contains("Try it"), "{v}");
    let a = e.store.resource("agent", "scout").await.unwrap().unwrap();
    assert_eq!(a.spec["connect"], "openai");
    assert_eq!(a.secrets.get("api_key").map(String::as_str), Some(GOOD_KEY));
    assert!(!e.seen.lock().unwrap().join("\n").contains(GOOD_KEY));
    // Neither an old card nor a new one touches an agent that is already there.
    assert_eq!(e.post("/helper/do", json!({"id": old["cards"][0]["id"]})).await.0, 400);
    let r = e.chat("let the others ask my hermes").await;
    assert!(r["cards"].as_array().unwrap().is_empty(), "{r}");
}

#[tokio::test]
async fn helper_channels_only_in_telegram_and_only_for_named_people() {
    let e = env(true).await;
    let put = |spec: Value| {
        let (c, url) = (e.c.clone(), e.url.clone());
        async move {
            c.put(format!("{url}/api/v1/resources/channel/setup"))
                .bearer_auth(ADMIN)
                .json(&json!({"spec": spec, "enabled": false}))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    assert_eq!(put(json!({"type": "telegram", "helper": true})).await, 400);
    assert_eq!(put(json!({"type": "webchat", "helper": true, "allowed_users": ["abu"]})).await, 400);
    assert_eq!(
        put(json!({"type": "telegram", "helper": true, "model": "fake/plain", "allowed_users": ["abu"]})).await,
        400
    );
    assert_eq!(
        put(json!({"type": "telegram", "helper": true, "allowed_users": ["abu"]})).await,
        200
    );
}

#[tokio::test]
async fn a_refusal_blend_replaces_a_backup_order_of_the_same_name() {
    let e = env(true).await;
    let r = e.chat("make a backup").await;
    e.post("/helper/do", json!({"id": r["cards"][0]["id"]})).await;
    assert!(e.store.route("smart").await.unwrap().is_some());
    let r = e.chat("if it refuses use plain").await;
    let (code, v) = e.post("/helper/do", json!({"id": r["cards"][0]["id"]})).await;
    assert_eq!(code, 200, "{v}");
    assert!(v["text"].as_str().unwrap().contains("replaces the backup order"), "{v}");
    assert!(e.store.route("smart").await.unwrap().is_none());
    let b = e.store.resource("blend", "smart").await.unwrap().unwrap();
    assert_eq!(b.spec["refusal_judge"], "fake/plain");
}

#[tokio::test]
async fn things_on_a_subscription_are_made_just_for_the_owner() {
    let e = env(true).await;
    e.store
        .create_provider(NewProvider {
            personal: true,
            name: "subscriptions".into(),
            kind: ApiKind::Openai,
            base_url: "http://127.0.0.1:9/v1".into(),
            api_key: None,
            models: vec!["codex".into()],
        })
        .await
        .unwrap();
    let blend = json!({"spec": {"mode": "relay", "heads": ["subscriptions/codex", "fake/plain"]}, "enabled": true});
    let r =
        e.c.put(format!("{}/api/v1/resources/blend/subsy", e.url))
            .bearer_auth(ADMIN)
            .json(&blend)
            .send()
            .await
            .unwrap();
    assert_eq!(r.status().as_u16(), 200);

    // A key for a blend that uses the subscription is the owner's own.
    let r = e.chat("make a key for my blend").await;
    assert!(r["cards"][0]["title"].as_str().unwrap().contains("yours only"), "{r}");
    let (code, _) = e.post("/helper/do", json!({"id": r["cards"][0]["id"]})).await;
    assert_eq!(code, 200);
    assert!(e.store.keys().await.unwrap().iter().any(|k| k.name == "me" && k.personal));

    // A bot on it needs to know who the owner is first.
    let r = e.chat("make a bot for my blend").await;
    assert!(r["cards"].as_array().unwrap().is_empty());
    assert!(r["reply"].as_str().unwrap().contains("allowed_users"), "{r}");
    let r = e.chat("make a bot for my blend, I'm @abu").await;
    assert!(r["cards"][0]["title"].as_str().unwrap().contains("just for you"), "{r}");
    assert_eq!(r["cards"][0]["args"]["mine"], true);
}
