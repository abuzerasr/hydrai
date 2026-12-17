//! "Found on this server": the runner and model servers next to Hydrai are
//! found and added in one step, with the runner's token kept server-side.

use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use hydrai::app::{router, AppState};
use hydrai::discover::{Candidate, Neighbours};
use hydrai::limits::MemLimiter;
use hydrai::store::{MemStore, Store};

const ADMIN: &str = "admin-token-for-tests-0123456789";
const RUNNER_TOKEN: &str = "runner-token-for-tests-0123456789";

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn authed(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {RUNNER_TOKEN}"))
}

/// A runner where Claude is signed in and Codex isn't yet (until `codex` flips).
async fn fake_runner(codex: Arc<Mutex<bool>>) -> String {
    let c2 = codex.clone();
    serve(
        Router::new()
            .route(
                "/status",
                get(move |h: HeaderMap| {
                    let codex = *c2.lock().unwrap();
                    async move {
                        if !authed(&h) {
                            return StatusCode::UNAUTHORIZED.into_response();
                        }
                        Json(json!({"clis": [
                            {"name": "claude", "installed": true, "signed_in": true},
                            {"name": "codex", "installed": true, "signed_in": codex},
                            {"name": "gemini", "installed": false, "signed_in": false},
                        ]}))
                        .into_response()
                    }
                }),
            )
            .route(
                "/v1/chat/completions",
                axum::routing::post(|| async {
                    Json(json!({"id": "x", "object": "chat.completion", "model": "claude",
                    "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": "hi from claude"}}]}))
                }),
            )
            .route(
                "/v1/models",
                get(|h: HeaderMap| async move {
                    if !authed(&h) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    Json(json!({"data": [{"id": "claude"}, {"id": "claude:haiku"}, {"id": "codex"}]})).into_response()
                }),
            ),
    )
    .await
}

struct Env {
    url: String,
    store: Arc<MemStore>,
    http: reqwest::Client,
}

impl Env {
    async fn get(&self) -> Value {
        self.http
            .get(format!("{}/api/v1/discover", self.url))
            .bearer_auth(ADMIN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn add(&self, id: &str) -> (u16, Value) {
        let r = self
            .http
            .post(format!("{}/api/v1/discover/{id}", self.url))
            .bearer_auth(ADMIN)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
}

async fn env(runner: Option<String>) -> Env {
    let ollama = serve(Router::new().route("/v1/models", get(|| async { Json(json!({"data": [{"id": "llama3"}]})) }))).await;
    let store = Arc::new(MemStore::default());
    let mut state = AppState::new(store.clone(), Arc::new(MemLimiter::default()), ADMIN.into());
    state.neighbours = Arc::new(Neighbours {
        projects: None,
        runner: runner.map(|u| (u, RUNNER_TOKEN.to_string())),
        install_dir: Some("/opt/hydrai".into()),
        candidates: vec![
            Candidate {
                id: "ollama".into(),
                label: "Ollama".into(),
                hint: "h".into(),
                base: format!("{ollama}/v1"),
            },
            // Nothing listens here: it must simply not show up.
            Candidate {
                id: "lmstudio".into(),
                label: "LM Studio".into(),
                hint: "h".into(),
                base: "http://127.0.0.1:9/v1".into(),
            },
        ],
        docker: None,
    });
    let url = serve(router(state, 1024 * 1024)).await;
    Env {
        url,
        store,
        http: reqwest::Client::new(),
    }
}

#[tokio::test]
async fn subscriptions_and_local_models_are_found_and_added_in_one_step() {
    let codex = Arc::new(Mutex::new(false));
    let e = env(Some(fake_runner(codex.clone()).await)).await;
    let v = e.get().await;
    let found = v["found"].as_array().unwrap();
    let ids: Vec<&str> = found.iter().map(|f| f["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["subscriptions", "ollama"], "{v}");
    let subs = &found[0];
    // Only signed-in CLIs give models; the others say how to sign in.
    assert_eq!(subs["models"], json!(["claude", "claude:haiku"]));
    let codex_cli = subs["clis"].as_array().unwrap().iter().find(|c| c["name"] == "codex").unwrap();
    assert_eq!(codex_cli["signed_in"], false);
    assert_eq!(codex_cli["sign_in"], "docker compose exec -it runner codex login --device-auth");
    assert_eq!(
        codex_cli["sign_in_full"],
        "cd /opt/hydrai && docker compose exec -it runner codex login --device-auth"
    );
    assert_eq!(subs["dir"], "/opt/hydrai");
    assert!(
        subs["clis"].as_array().unwrap().iter().all(|c| c["name"] != "gemini"),
        "not installed: not shown"
    );
    // The token never reaches the dashboard.
    assert!(!v.to_string().contains(RUNNER_TOKEN));
    assert!(subs["provider"].is_null());

    // One tap: a working provider with the runner's token.
    let (code, r) = e.add("subscriptions").await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(r["provider"], "subscriptions");
    let p = e
        .store
        .providers()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.name == "subscriptions")
        .unwrap();
    assert_eq!(p.api_key.as_deref(), Some(RUNNER_TOKEN));
    assert_eq!(p.models, vec!["claude", "claude:haiku"]);
    assert_eq!(e.get().await["found"][0]["provider"], "subscriptions");

    // Codex signs in later: the card offers its models, and adding again updates.
    *codex.lock().unwrap() = true;
    assert_eq!(e.get().await["found"][0]["new_models"], json!(["codex"]));
    let (code, r) = e.add("subscriptions").await;
    assert_eq!((code, r["updated"].clone()), (200, json!(true)));
    let p = e
        .store
        .providers()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.name == "subscriptions")
        .unwrap();
    assert_eq!(p.models, vec!["claude", "claude:haiku", "codex"]);

    // Ollama needs no key.
    let (code, _) = e.add("ollama").await;
    assert_eq!(code, 200);
    let p = e.store.providers().await.unwrap().into_iter().find(|p| p.name == "ollama").unwrap();
    assert_eq!((p.api_key, p.models), (None, vec!["llama3".to_string()]));

    // Something that isn't there can't be added.
    assert_eq!(e.add("lmstudio").await.0, 404);
}

#[tokio::test]
async fn a_runner_that_is_down_says_how_to_start_it() {
    let e = env(Some("http://127.0.0.1:9".into())).await;
    let v = e.get().await;
    let subs = &v["found"][0];
    assert_eq!(subs["id"], "subscriptions");
    assert!(
        subs["error"]
            .as_str()
            .unwrap()
            .contains("docker compose --profile subscriptions up -d"),
        "{v}"
    );
    assert_eq!(e.add("subscriptions").await.0, 409);
    // Without a runner token, there is no subscriptions card at all.
    let e = env(None).await;
    assert_eq!(e.get().await["found"][0]["id"], "ollama");
}

#[tokio::test]
async fn subscriptions_are_only_for_keys_marked_as_the_owners() {
    let e = env(Some(fake_runner(Arc::new(Mutex::new(false))).await)).await;
    assert_eq!(e.add("subscriptions").await.0, 200);
    let p = e
        .store
        .providers()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.name == "subscriptions")
        .unwrap();
    assert!(p.personal, "added from the found card: personal");
    let mk = |personal: bool| {
        let http = e.http.clone();
        let url = e.url.clone();
        async move {
            let v: Value = http
                .post(format!("{url}/api/v1/keys"))
                .bearer_auth(ADMIN)
                .json(&json!({"name": if personal { "mine" } else { "an-app" }, "personal": personal}))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(v["info"]["personal"], personal, "{v}");
            v["key"].as_str().unwrap().to_string()
        }
    };
    let (app, mine) = (mk(false).await, mk(true).await);
    let ask = |key: String, model: &'static str| {
        let http = e.http.clone();
        let url = e.url.clone();
        async move {
            let r = http
                .post(format!("{url}/v1/chat/completions"))
                .bearer_auth(key)
                .json(&json!({"model": model, "messages": [{"role": "user", "content": "hi"}]}))
                .send()
                .await
                .unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }
    };
    // An ordinary key is refused, by full name and by bare model name.
    for model in ["subscriptions/claude", "claude"] {
        let (code, body) = ask(app.clone(), model).await;
        assert_eq!(code, 403, "{body}");
        assert!(body.contains("personal subscription"), "{body}");
    }
    // The owner's key gets through.
    let (code, body) = ask(mine.clone(), "subscriptions/claude").await;
    assert_eq!(code, 200, "{body}");
    assert!(body.contains("hi from claude"));
    // The list of models an ordinary key sees leaves them out too.
    let v: Value = e
        .http
        .get(format!("{}/v1/models", e.url))
        .bearer_auth(&app)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!v.to_string().contains("subscriptions/"), "{v}");
}

/// A signed-in runner whose model list the test changes.
async fn runner_with(models: Arc<Mutex<Vec<&'static str>>>) -> String {
    serve(
        Router::new()
            .route(
                "/status",
                get(|| async { Json(json!({"clis": [{"name": "codex", "installed": true, "signed_in": true}]})) }),
            )
            .route(
                "/v1/models",
                get(move || {
                    let ids: Vec<Value> = models.lock().unwrap().iter().map(|m| json!({"id": m})).collect();
                    async move { Json(json!({"data": ids})) }
                }),
            ),
    )
    .await
}

#[tokio::test]
async fn new_subscription_models_are_added_by_themselves_but_removed_ones_stay_removed() {
    use hydrai::discover::add_new_subscription_models;
    use hydrai::model::ProviderPatch;
    let models = Arc::new(Mutex::new(vec!["codex", "codex:gpt-6.2-sol"]));
    let store = Arc::new(MemStore::default());
    let mut state = AppState::new(store.clone(), Arc::new(MemLimiter::default()), ADMIN.into());
    state.neighbours = Arc::new(Neighbours {
        projects: None,
        runner: Some((runner_with(models.clone()).await, RUNNER_TOKEN.to_string())),
        install_dir: None,
        candidates: vec![],
        docker: None,
    });
    // Not added yet: nothing is made by itself.
    assert!(add_new_subscription_models(&state).await.is_empty());
    assert!(store.providers().await.unwrap().is_empty());

    let url = serve(router(state.clone(), 1024 * 1024)).await;
    let r = reqwest::Client::new()
        .post(format!("{url}/api/v1/discover/subscriptions"))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let models_now = || async { store.providers().await.unwrap()[0].models.clone() };
    assert_eq!(models_now().await, vec!["codex", "codex:gpt-6.2-sol"]);

    // Codex updates and lists a new GPT: it's added, nothing else changes.
    models.lock().unwrap().push("codex:gpt-6.3-astra");
    assert_eq!(add_new_subscription_models(&state).await, vec!["codex:gpt-6.3-astra"]);
    assert_eq!(models_now().await, vec!["codex", "codex:gpt-6.2-sol", "codex:gpt-6.3-astra"]);
    assert!(add_new_subscription_models(&state).await.is_empty(), "nothing new the second time");

    // The owner removes one by hand: it isn't added back.
    let id = store.providers().await.unwrap()[0].id;
    let patch = ProviderPatch {
        models: Some(vec!["codex".into(), "codex:gpt-6.3-astra".into()]),
        ..Default::default()
    };
    store.update_provider(id, patch).await.unwrap();
    assert!(add_new_subscription_models(&state).await.is_empty());
    assert_eq!(models_now().await, vec!["codex", "codex:gpt-6.3-astra"]);

    // The next new one still comes.
    models.lock().unwrap().push("codex:gpt-6.4-sol");
    assert_eq!(add_new_subscription_models(&state).await, vec!["codex:gpt-6.4-sol"]);
}
