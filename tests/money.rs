//! Money & limits end to end: prices, spend, and a key's budget stopping it
//! or moving it to the free model.

use std::sync::Arc;
use std::time::Duration;

use axum::routing::post;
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

async fn fake(Json(b): Json<Value>) -> Json<Value> {
    let model = b["model"].as_str().unwrap_or("").to_string();
    Json(json!({
        "id": "c1", "object": "chat.completion", "model": model,
        "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": format!("Hello from {model}")}}],
        "usage": {"prompt_tokens": 1000, "completion_tokens": 100, "prompt_tokens_details": {"cached_tokens": 400}}
    }))
}

async fn provider(store: &MemStore, name: &str, url: &str, model: &str) -> uuid::Uuid {
    store
        .create_provider(NewProvider {
            personal: false,
            name: name.into(),
            kind: ApiKind::Openai,
            base_url: format!("{url}/v1"),
            api_key: Some("k".into()),
            models: vec![model.into()],
        })
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn budgets_price_stop_and_fall_back() {
    let up = serve(Router::new().route("/v1/chat/completions", post(fake))).await;
    let store = Arc::new(MemStore::default());
    let paid = provider(&store, "paidai", &up, "big").await;
    let free = provider(&store, "freeai", &up, "small").await;
    let key = crypto::new_api_key();
    let k = store
        .create_key(
            NewKey {
                personal: false,
                name: "hermes".into(),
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
    let url = serve(router(state, 1024 * 1024)).await;
    let c = reqwest::Client::new();
    let admin = |m: reqwest::Method, p: &str| {
        c.request(m, format!("{url}/api/v1{p}"))
            .bearer_auth(ADMIN)
            .header("x-hydrai-request", "1")
    };
    let chat = || {
        c.post(format!("{url}/v1/chat/completions"))
            .bearer_auth(&key)
            .json(&json!({"model": "paidai/big", "messages": [{"role": "user", "content": "hi"}]}))
            .send()
    };

    // $1 per million in, $0.10 cached, $10 out → 600·1 + 400·0.1 + 100·10 = $0.00164 a call.
    let r = admin(reqwest::Method::PUT, &format!("/providers/{paid}/money"))
        .json(&json!({"billing": "paid", "prices": {"big": {"input": 1.0, "output": 10.0, "cached": 0.1}}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    admin(reqwest::Method::PUT, &format!("/providers/{free}/money"))
        .json(&json!({"billing": "free"}))
        .send()
        .await
        .unwrap();
    // Wrong things get plain answers.
    let r = admin(reqwest::Method::PUT, &format!("/keys/{}/budgets", k.id))
        .json(&json!([{"scope": "all", "period": "day", "pct": 2}]))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);

    let r = admin(reqwest::Method::PUT, &format!("/keys/{}/budgets", k.id))
        .json(&json!([{"scope": "paid", "period": "day", "usd": 0.002, "on_limit": "stop"}]))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);

    assert_eq!(chat().await.unwrap().status(), 200);
    assert_eq!(chat().await.unwrap().status(), 200); // under $0.002 at the start of this one
    tokio::time::sleep(Duration::from_millis(200)).await; // logs are written in the background
    hydrai::money::reset_cache();
    let r = chat().await.unwrap();
    assert_eq!(r.status(), 429, "over budget: stopped");
    let err: Value = r.json().await.unwrap();
    assert!(err.to_string().contains("budget"), "{err}");

    // Now: at the limit, use the free model instead.
    admin(reqwest::Method::PUT, &format!("/keys/{}/budgets", k.id))
        .json(&json!([{"scope": "paid", "period": "day", "usd": 0.002, "on_limit": "free"}]))
        .send()
        .await
        .unwrap();
    let r = chat().await.unwrap();
    assert_eq!(r.status(), 200);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "Hello from small");

    // The money page adds it all up; the budget list shows it reached.
    let m: Value = admin(reqwest::Method::GET, "/money?days=7")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let paid_today = m["today"]["paid_usd"].as_f64().unwrap();
    assert!((paid_today - 0.00328).abs() < 1e-6, "{m}");
    assert_eq!(m["today"]["free_requests"], 1);
    assert_eq!(m["today"]["cached"], 1200);
    assert_eq!(m["by_key"][0]["name"], "hermes");
    let b: Value = admin(reqwest::Method::GET, "/money/budgets")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(b[0]["budgets"][0]["reached"], true, "{b}");
    let p: Value = admin(reqwest::Method::GET, "/money/providers")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        p.as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"] == "freeai" && x["billing"] == "free"),
        "{p}"
    );
    let s: Value = admin(reqwest::Method::GET, "/money/settings")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["free_model_now"], "freeai/small");
    assert_eq!(s["telegram"]["connected"], false);
    let lim: Value = admin(reqwest::Method::GET, "/limits").send().await.unwrap().json().await.unwrap();
    assert!(lim["balances"].is_array());
}
