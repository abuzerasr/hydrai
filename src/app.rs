//! Shared state and the HTTP router.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post, put};
use axum::Router;

use crate::limits::Limiter;
use crate::store::Store;
use crate::{admin, agents, channels, mcp, outlets, ui};

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn Store>,
    pub limiter: Arc<dyn Limiter>,
    pub http: reqwest::Client,
    pub admin_token: Arc<String>,
    /// Live happenings (tool calls, agent steps, channel messages) for the dashboard.
    pub events: tokio::sync::broadcast::Sender<serde_json::Value>,
    pub mcp: Arc<crate::mcp::Hub>,
    /// Telegram channels in polling mode: one background task each.
    pub pollers: Arc<std::sync::Mutex<std::collections::HashMap<String, tokio::task::AbortHandle>>>,
    /// Jobs open at agents, for loop safety across outside agents.
    pub jobs: Arc<crate::outside::Jobs>,
    /// What "Found on this server" looks for.
    pub neighbours: Arc<crate::discover::Neighbours>,
    /// When each key was last used, so the dashboard sees an agent connect.
    pub seen: Arc<std::sync::Mutex<std::collections::HashMap<uuid::Uuid, chrono::DateTime<chrono::Utc>>>>,
    /// Changes the helper proposed, waiting for the owner's tap.
    pub proposals: Arc<crate::helper::Proposals>,
    /// Sign-ins and jobs at the front door for cloud AI apps.
    pub door: Arc<crate::door::Door>,
    /// Messages that Hydrai sent to cloud AI apps and their answers.
    pub wake: Arc<crate::wake::Wake>,
    /// Pictures and other files on their way between agents, for a day.
    pub files: Arc<crate::files::Files>,
}

impl AppState {
    /// Tell anyone watching the Live view. Nobody watching is fine.
    pub fn emit(&self, mut event: serde_json::Value) {
        if let Some(o) = event.as_object_mut() {
            o.insert("ts".into(), serde_json::json!(chrono::Utc::now().to_rfc3339()));
        }
        let _ = self.events.send(event);
    }
}

impl AppState {
    pub fn new(store: Arc<dyn Store>, limiter: Arc<dyn Limiter>, admin_token: String) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            // A provider must not bounce Hydrai (and its key) to another host.
            .redirect(reqwest::redirect::Policy::none())
            .pool_idle_timeout(Duration::from_secs(90))
            .user_agent(concat!("hydrai/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("http client");
        AppState {
            store,
            limiter,
            http,
            admin_token: Arc::new(admin_token),
            events: tokio::sync::broadcast::channel(256).0,
            mcp: Arc::new(crate::mcp::Hub::default()),
            pollers: Arc::default(),
            jobs: Arc::default(),
            neighbours: Arc::new(crate::discover::Neighbours::from_env()),
            seen: Arc::default(),
            proposals: Arc::default(),
            door: Arc::default(),
            wake: Arc::default(),
            files: Arc::default(),
        }
    }
}

pub fn router(state: AppState, max_body_bytes: usize) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/chat/completions", post(outlets::chat_completions))
        .route("/v1/messages", post(outlets::messages))
        .route("/v1/responses", post(crate::responses::responses))
        .route("/v1/models", get(outlets::models))
        .route("/v1/messages/count_tokens", post(outlets::count_tokens))
        .route("/f/{id}/{name}", get(crate::files::get))
        .route("/df/{id}/{name}", get(crate::files::get_desk))
        .route(
            "/files/{name}",
            put(crate::files::put).layer(DefaultBodyLimit::max(crate::files::MAX_FILE)),
        )
        .route("/mcp", post(mcp::serve).get(mcp::no_stream).delete(mcp::end_session))
        .route("/hooks/{channel}", post(channels::hook).get(channels::verify))
        .route("/chat/{channel}", get(channels::page))
        .route("/chat/{channel}/widget.js", get(channels::widget))
        .route("/chat/{channel}/message", post(channels::webchat).options(channels::preflight))
        .route("/.well-known/agent-card.json", get(agents::hub_card))
        .route("/.well-known/agent.json", get(agents::hub_card))
        .route("/a2a/{agent}", post(agents::a2a_send))
        .route("/a2a/{agent}/.well-known/agent-card.json", get(agents::agent_card))
        .nest("/api/v1", admin::router(state.clone()))
        .fallback(ui::serve)
        .layer(DefaultBodyLimit::max(max_body_bytes))
        .with_state(state)
}
