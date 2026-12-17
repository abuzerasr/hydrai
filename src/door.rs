//! The front door: lets AI apps that live in the cloud (Claude, ChatGPT and
//! others that speak MCP) ask this Hydrai's agents, and nothing else.
//!
//! It is a separate small server on its own port, so putting it on the
//! internet never shows the dashboard, the models or the admin API. It stays
//! shut until the owner sets its public address in the dashboard (Apps).
//!
//! Signing in is OAuth 2.1 with PKCE. The public page only shows a short code;
//! the owner says yes in the private dashboard, so the admin token is never
//! typed on a public page. Each app that is let in becomes a key: the owner
//! picks the agents it may ask, and deleting the key shuts the app out at once.
//!
//! Cloud apps give up on slow tools, so a job that takes longer than [`WAIT`]
//! goes on in the background and the app asks for the answer with `check_job`.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Form, Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use chrono::Utc;
use hmac::{Hmac, Mac};
use rand::{Rng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::presented_key;
use crate::error::AdminError;
use crate::limits::Verdict;
use crate::mcp::{rpc_error, text_result, PROTOCOL, SUPPORTED};
use crate::model::{ApiKey, NewKey};

/// How long one tool call waits before it hands back a job number.
const WAIT: Duration = Duration::from_secs(45);
/// A small sign of life while waiting, so proxies keep the connection open.
const BEAT: Duration = Duration::from_secs(10);
const JOB_KEPT: Duration = Duration::from_secs(3600);
const JOBS_PER_APP: usize = 3;
const JOBS_KEPT_PER_APP: usize = 50;
const MAX_TASK: usize = 20_000;

const ASK_FOR: Duration = Duration::from_secs(600);
const CODE_FOR: Duration = Duration::from_secs(120);
const MAX_WAITING: usize = 20;
/// Sign-in steps a minute, all callers together: strangers can't flood it.
const STEPS_PER_MINUTE: usize = 120;
const ACCESS_SECS: i64 = 3600;
const REFRESH_SECS: i64 = 60 * 24 * 3600;
/// An app that missed our answer may use its old refresh token a moment longer.
const REFRESH_GRACE_SECS: i64 = 120;

const DEFAULT_RPM: i64 = 30;
const TOKEN_PREFIX: &str = "hyt_";
const CLIENT_PREFIX: &str = "hyc_";
const UPLOAD_PREFIX: &str = "hyu_";
/// How long an upload address works.
const UPLOAD_SECS: i64 = 15 * 60;
/// Where a sign-in may return to. Others can be added in the `door` setting (`hosts`).
const KNOWN_APPS: &[(&str, &str)] = &[
    ("claude.ai", "Claude"),
    ("claude.com", "Claude"),
    ("chatgpt.com", "ChatGPT"),
    ("chat.openai.com", "ChatGPT"),
    ("oauth-redirect.googleusercontent.com", "Gemini"),
    ("oauth-redirect-sandbox.googleusercontent.com", "Gemini"),
    ("oauth-redirect-test.googleusercontent.com", "Gemini"),
];

/// Google passes sign-ins on for many products at the same hosts. This is the
/// Gemini app's own part: each connection there has its own id.
fn gemini_id(uri: &str) -> Option<String> {
    let u = reqwest::Url::parse(uri).ok()?;
    if !is_gemini(u.host_str()?) || u.query().is_some() {
        return None;
    }
    let id = u.path().strip_prefix("/r/").or(u.path().strip_prefix("/a/"))?;
    let own = id.strip_prefix("user_bound_custom-mcp-")?;
    let plain = !own.is_empty() && own.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    plain.then(|| id.to_string())
}

fn is_gemini(host: &str) -> bool {
    KNOWN_APPS.iter().any(|(h, n)| *h == host && *n == "Gemini")
}

/// Apps whose chats can be woken (MCP Events); the others don't see it.
const CAN_WAKE: &[&str] = &["chatgpt.com", "chat.openai.com"];

#[derive(Clone)]
enum Answer {
    Waiting,
    No,
    Yes(Uuid),
}

/// A sign-in waiting for the owner. Only the app's browser knows `id`.
struct Ask {
    id: String,
    /// Shown on both screens, so the owner allows the right one.
    code: String,
    app: String,
    host: String,
    client: String,
    redirect: String,
    state: Option<String>,
    challenge: String,
    at: Instant,
    answer: Answer,
}

struct Grant {
    key: Uuid,
    client: String,
    redirect: String,
    challenge: String,
    at: Instant,
}

struct Job {
    key: Uuid,
    agent: String,
    at: Instant,
    done: watch::Receiver<Option<Result<String, String>>>,
}

pub struct Door {
    wait: Duration,
    asks: Mutex<Vec<Ask>>,
    grants: Mutex<HashMap<String, Grant>>,
    jobs: Mutex<HashMap<String, Job>>,
    steps: Mutex<Vec<Instant>>,
    /// One change to the list of connected apps at a time.
    apps: tokio::sync::Mutex<()>,
}

impl Default for Door {
    fn default() -> Self {
        Door::with_wait(WAIT)
    }
}

impl Door {
    /// A door whose calls wait this long before they hand back a job number.
    pub fn with_wait(wait: Duration) -> Self {
        Door {
            wait,
            asks: Mutex::default(),
            grants: Mutex::default(),
            jobs: Mutex::default(),
            steps: Mutex::default(),
            apps: tokio::sync::Mutex::default(),
        }
    }

    fn allow_step(&self) -> bool {
        let mut s = self.steps.lock().unwrap();
        s.retain(|t| t.elapsed() < Duration::from_secs(60));
        if s.len() >= STEPS_PER_MINUTE {
            return false;
        }
        s.push(Instant::now());
        true
    }
}

// ───────────────────────── settings ─────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Settings {
    /// `https://hydrai.example.com`; empty = the door is shut.
    #[serde(default)]
    url: String,
    /// More hosts a sign-in may return to.
    #[serde(default)]
    hosts: Vec<String>,
}

/// An app that was let in, by key id.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct App {
    app: String,
    host: String,
    /// Refresh tokens that still work: token id → until when.
    #[serde(default)]
    refresh: BTreeMap<String, i64>,
}
type Apps = BTreeMap<Uuid, App>;

async fn settings(state: &AppState) -> Settings {
    match state.store.setting("door").await {
        Ok(v) => v.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default(),
        Err(e) => {
            tracing::warn!(error = %e, "could not read the front door's settings");
            Settings::default()
        }
    }
}

/// The public address, or nothing while the door is shut.
pub(crate) async fn address(state: &AppState) -> String {
    settings(state).await.url
}

async fn apps(state: &AppState) -> anyhow::Result<Apps> {
    Ok(state
        .store
        .setting("door_apps")
        .await?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

async fn save_apps(state: &AppState, apps: &Apps) -> anyhow::Result<()> {
    state.store.put_setting("door_apps", serde_json::to_value(apps)?).await
}

// ───────────────────────── signed tokens ─────────────────────────

fn sign(state: &AppState, what: &str, payload: &str) -> Hmac<Sha256> {
    let key = Sha256::digest(format!("hydrai-door-v1:{}", state.admin_token));
    let mut m = Hmac::<Sha256>::new_from_slice(&key).expect("HMAC takes any key length");
    m.update(what.as_bytes());
    m.update(b":");
    m.update(payload.as_bytes());
    m
}

/// `<prefix><payload>.<signature>`: nothing to store, nothing to guess.
fn seal(state: &AppState, prefix: &str, v: &Value) -> String {
    let payload = B64.encode(v.to_string());
    let sig = B64.encode(sign(state, prefix, &payload).finalize().into_bytes());
    format!("{prefix}{payload}.{sig}")
}

fn unseal(state: &AppState, prefix: &str, s: &str) -> Option<Value> {
    let (payload, sig) = s.strip_prefix(prefix)?.split_once('.')?;
    sign(state, prefix, payload).verify_slice(&B64.decode(sig).ok()?).ok()?;
    serde_json::from_slice(&B64.decode(payload).ok()?).ok()
}

pub(crate) fn random_id() -> String {
    let mut b = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut b);
    B64.encode(b)
}

/// Two groups of three, without letters and digits that look alike.
fn short_code() -> String {
    const ABC: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let mut r = rand::thread_rng();
    let mut g = || (0..3).map(|_| ABC[r.gen_range(0..ABC.len())] as char).collect::<String>();
    format!("{}-{}", g(), g())
}

// ───────────────────────── the public side ─────────────────────────

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/mcp", post(serve).get(no_stream).delete(|| async { StatusCode::OK }))
        .route("/.well-known/oauth-protected-resource", get(resource_card))
        .route("/.well-known/oauth-protected-resource/mcp", get(resource_card))
        .route("/.well-known/oauth-authorization-server", get(server_card))
        .route("/oauth/register", post(register))
        .route("/oauth/authorize", get(authorize))
        .route("/oauth/wait", get(wait))
        .route("/oauth/wait.js", get(wait_js))
        .route("/oauth/token", post(token))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .layer(DefaultBodyLimit::max(256 * 1024))
        // Files have their own headers (a video player needs other ones).
        .route("/f/{id}/{name}", get(crate::files::get))
        .route("/u/{pass}/{name}", put(upload).layer(DefaultBodyLimit::max(crate::files::MAX_FILE)))
        .with_state(state)
}

/// A file from an app that has no other way to hand one over (`upload_link`).
async fn upload(State(state): State<AppState>, Path((pass, name)): Path<(String, String)>, body: Bytes) -> Response {
    let pass = unseal(&state, UPLOAD_PREFIX, &pass).filter(|p| p["exp"].as_i64().unwrap_or(0) > Utc::now().timestamp());
    let key = pass.and_then(|p| Uuid::parse_str(p["k"].as_str()?).ok());
    match key {
        Some(k) if matches!(key_of(&state, k).await, Ok(Some(_))) => crate::files::kept(&state, &name, &body).await,
        _ => (StatusCode::FORBIDDEN, "this upload address is no longer valid").into_response(),
    }
}

/// Shut (404 for everything) until it has an address; sign-in steps are counted.
async fn guard(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let s = settings(&state).await;
    if s.url.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    // Polling isn't counted: it needs an id only the waiting browser has.
    let counted = matches!(req.uri().path(), "/oauth/register" | "/oauth/authorize" | "/oauth/token");
    if counted && !state.door.allow_step() {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "60")],
            "busy, try again in a minute",
        )
            .into_response();
    }
    req.extensions_mut().insert(s);
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    for (k, v) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; script-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
    ] {
        h.insert(k, axum::http::HeaderValue::from_static(v));
    }
    r
}

type Set = axum::Extension<Settings>;

async fn no_stream() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response()
}

async fn resource_card(s: Set) -> Json<Value> {
    Json(json!({
        "resource": format!("{}/mcp", s.url),
        "authorization_servers": [s.url],
        "bearer_methods_supported": ["header"],
        "scopes_supported": ["agents"],
        "resource_name": "Hydrai",
    }))
}

async fn server_card(s: Set) -> Json<Value> {
    Json(json!({
        "issuer": s.url,
        "authorization_endpoint": format!("{}/oauth/authorize", s.url),
        "token_endpoint": format!("{}/oauth/token", s.url),
        "registration_endpoint": format!("{}/oauth/register", s.url),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
        "scopes_supported": ["agents"],
    }))
}

fn oauth_error(code: &str, text: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": code, "error_description": text}))).into_response()
}

fn is_loopback(u: &reqwest::Url) -> bool {
    matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

/// Where a code may be sent: known AI apps over HTTPS, hosts the owner added,
/// or an app on the owner's own computer.
fn redirect_host(s: &Settings, uri: &str) -> Option<String> {
    let u = reqwest::Url::parse(uri).ok()?;
    if !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() {
        return None;
    }
    let host = u.host_str()?.to_string();
    if is_loopback(&u) {
        return (u.scheme() == "http").then_some(host);
    }
    if is_gemini(&host) && gemini_id(uri).is_none() {
        return None;
    }
    let known = KNOWN_APPS.iter().any(|(h, _)| *h == host) || s.hosts.contains(&host);
    (u.scheme() == "https" && u.port().is_none() && known).then_some(host)
}

/// Same address; an app on the owner's computer may pick a new port each time.
fn same_redirect(registered: &str, asked: &str) -> bool {
    if registered == asked {
        return true;
    }
    let (Ok(mut a), Ok(mut b)) = (reqwest::Url::parse(registered), reqwest::Url::parse(asked)) else {
        return false;
    };
    is_loopback(&a) && is_loopback(&b) && a.set_port(None).is_ok() && b.set_port(None).is_ok() && a == b
}

/// The app's name: ours for the ones we know (a stranger can't borrow it),
/// else what it says it is called.
fn app_name(host: &str, said: &str) -> String {
    if let Some((_, n)) = KNOWN_APPS.iter().find(|(h, _)| *h == host) {
        return n.to_string();
    }
    let clean: String = said
        .chars()
        .filter(|c| c.is_alphanumeric() || " -_.".contains(*c))
        .take(40)
        .collect();
    match clean.trim() {
        "" => "An app".into(),
        n => n.to_string(),
    }
}

/// Dynamic client registration. The client id carries its own (signed)
/// details, so strangers registering fill up nothing here.
async fn register(State(state): State<AppState>, s: Set, Json(b): Json<Value>) -> Response {
    let uris: Vec<String> = b["redirect_uris"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str().map(str::to_string))
        .collect();
    if uris.is_empty() || uris.len() > 6 || uris.iter().any(|u| u.len() > 500 || redirect_host(&s, u).is_none()) {
        let hosts: Vec<String> = uris
            .iter()
            .take(6)
            .filter_map(|u| reqwest::Url::parse(u).ok()?.host_str().map(|h| h.chars().take(80).collect()))
            .collect();
        tracing::warn!(?hosts, "front door: an app with an unknown return address was turned away");
        return oauth_error("invalid_redirect_uri", "this app's return address is not on this Hydrai's list");
    }
    let name: String = b["client_name"].as_str().unwrap_or("").chars().take(60).collect();
    // Gemini registers six addresses that differ only in host: keep their one
    // shared id, so the client id stays short.
    let ids: Option<Vec<String>> = uris.iter().map(|u| gemini_id(u)).collect();
    let mut client = match ids {
        Some(ids) if ids.iter().all(|i| *i == ids[0]) => json!({"n": name, "g": ids[0]}),
        _ => json!({"n": name, "r": uris}),
    };
    // Some apps (Gemini) want a secret of their own besides PKCE.
    let with_secret = b["token_endpoint_auth_method"] == "client_secret_post";
    if with_secret {
        client["s"] = json!(true);
    }
    let id = seal(&state, CLIENT_PREFIX, &client);
    let mut out = json!({
        "client_id": id, "client_name": name, "redirect_uris": uris,
        "client_id_issued_at": Utc::now().timestamp(),
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": if with_secret { "client_secret_post" } else { "none" },
    });
    if with_secret {
        out["client_secret"] = json!(client_secret(&state, &id));
        out["client_secret_expires_at"] = json!(0);
    }
    (StatusCode::CREATED, Json(out)).into_response()
}

/// Made from the client id, so there is nothing to store.
fn client_secret(state: &AppState, client_id: &str) -> String {
    B64.encode(sign(state, "client-secret", client_id).finalize().into_bytes())
}

/// Is the caller the app it says it is? Apps without a secret prove it with
/// PKCE alone; `must` says this one has to have a secret.
fn client_ok(state: &AppState, id: &str, secret: &str, must: bool) -> bool {
    let has = unseal(state, CLIENT_PREFIX, id).is_some_and(|c| c["s"] == true);
    if has {
        crate::crypto::constant_time_eq(secret, &client_secret(state, id))
    } else {
        !must
    }
}

#[derive(Deserialize)]
struct AuthorizeQuery {
    #[serde(default)]
    response_type: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    redirect_uri: String,
    state: Option<String>,
    #[serde(default)]
    code_challenge: String,
    #[serde(default)]
    code_challenge_method: String,
    resource: Option<String>,
}

const PAGE: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex"><title>Hydrai</title><style>
:root{--bg:#eef1ef;--card:#fff;--sunk:#e3e8e5;--ink:#13201c;--muted:#5d6d68;--jade:#0b7a68;color-scheme:light dark}
@media(prefers-color-scheme:dark){:root{--bg:#0c1311;--card:#141d1a;--sunk:#0f1715;--ink:#e3ece8;--muted:#8d9c97;--jade:#3dc4aa}}
*{box-sizing:border-box}body{margin:0;min-height:100dvh;display:grid;place-items:center;padding:20px;background:var(--bg);color:var(--ink);font:16px/1.5 system-ui,-apple-system,"Segoe UI",Roboto,sans-serif}
main{background:var(--card);border-radius:22px;padding:32px 28px;max-width:420px;width:100%}h1{font-size:22px;line-height:1.25;margin:0 0 10px}p{margin:0;color:var(--muted)}
.code{font:700 38px/1 ui-monospace,Menlo,monospace;letter-spacing:.06em;background:var(--sunk);border-radius:14px;padding:22px 10px;text-align:center;margin:22px 0}
ol{margin:0;padding-left:20px}li{margin:6px 0}#s{margin-top:20px;font-weight:600;color:var(--jade)}</style></head><body><main>BODY</main></body></html>"#;

fn page(status: StatusCode, body: &str) -> Response {
    (status, Html(PAGE.replace("BODY", body))).into_response()
}

fn oops(text: &str) -> Response {
    page(StatusCode::BAD_REQUEST, &format!("<h1>This sign-in can’t start</h1><p>{text}</p>"))
}

async fn authorize(State(state): State<AppState>, s: Set, Query(q): Query<AuthorizeQuery>) -> Response {
    let Some(client) = unseal(&state, CLIENT_PREFIX, &q.client_id) else {
        return oops("The app is not registered here. Remove the connection in the app and add it again.");
    };
    let mut registered = client["r"].as_array().into_iter().flatten().filter_map(|u| u.as_str());
    let host = redirect_host(&s, &q.redirect_uri);
    let same = match client["g"].as_str() {
        Some(g) => gemini_id(&q.redirect_uri).as_deref() == Some(g),
        None => registered.any(|u| same_redirect(u, &q.redirect_uri)),
    };
    let (Some(host), true) = (host, same) else {
        return oops("The app’s return address doesn’t match.");
    };
    if q.response_type != "code" || q.code_challenge_method != "S256" || q.code_challenge.len() != 43 {
        return oops("The app didn’t use the safe sign-in Hydrai needs (PKCE).");
    }
    if q.state.as_deref().is_some_and(|x| x.len() > 4000) {
        return oops("The app sent too much.");
    }
    if let Some(r) = &q.resource {
        if r.trim_end_matches('/') != s.url && r.trim_end_matches('/') != format!("{}/mcp", s.url) {
            return oops("The app asked for a different address.");
        }
    }
    let app = app_name(&host, client["n"].as_str().unwrap_or(""));
    let (id, code) = (random_id(), short_code());
    {
        let mut asks = state.door.asks.lock().unwrap();
        asks.retain(|a| a.at.elapsed() < ASK_FOR);
        if asks.len() >= MAX_WAITING {
            return page(
                StatusCode::TOO_MANY_REQUESTS,
                "<h1>Too many sign-ins are waiting</h1><p>Try again in ten minutes.</p>",
            );
        }
        asks.push(Ask {
            id: id.clone(),
            code: code.clone(),
            app: app.clone(),
            host,
            client: q.client_id,
            redirect: q.redirect_uri,
            state: q.state,
            challenge: q.code_challenge,
            at: Instant::now(),
            answer: Answer::Waiting,
        });
    }
    state.emit(json!({"type": "door", "phase": "ask", "app": app}));
    page(
        StatusCode::OK,
        &format!(
            "<h1>Let {app} ask your agents?</h1><p>Say yes in your own Hydrai, not here:</p><div class=\"code\">{code}</div>\
             <ol><li>Open your Hydrai dashboard and go to <b>Apps</b>.</li><li>Check that it shows this same code.</li>\
             <li>Choose the agents and press <b>Allow</b>.</li></ol><p id=\"s\" data-id=\"{id}\">Waiting for you…</p>\
             <script src=\"/oauth/wait.js\"></script>"
        ),
    )
}

async fn wait_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        "const s=document.getElementById('s');(async()=>{for(;;){try{const r=await fetch('/oauth/wait?id='+encodeURIComponent(s.dataset.id));\
         if(r.status===404){s.textContent='This sign-in has ended. Start again from the app.';return}\
         const v=await r.json();if(v.go){s.textContent='Done. Taking you back…';location.replace(v.go);return}}catch{}\
         await new Promise(r=>setTimeout(r,2000))}})();",
    )
}

#[derive(Deserialize)]
struct WaitQuery {
    #[serde(default)]
    id: String,
}

async fn wait(State(state): State<AppState>, Query(q): Query<WaitQuery>) -> Response {
    let ask = {
        let mut asks = state.door.asks.lock().unwrap();
        asks.retain(|a| a.at.elapsed() < ASK_FOR);
        let Some(i) = asks.iter().position(|a| a.id == q.id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if matches!(asks[i].answer, Answer::Waiting) {
            return Json(json!({"wait": true})).into_response();
        }
        asks.remove(i)
    };
    let Ok(mut go) = reqwest::Url::parse(&ask.redirect) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match ask.answer {
        Answer::Yes(key) => {
            let code = random_id();
            go.query_pairs_mut().append_pair("code", &code);
            let mut g = state.door.grants.lock().unwrap();
            g.retain(|_, g| g.at.elapsed() < CODE_FOR);
            g.insert(
                code,
                Grant {
                    key,
                    client: ask.client,
                    redirect: ask.redirect,
                    challenge: ask.challenge,
                    at: Instant::now(),
                },
            );
        }
        _ => {
            go.query_pairs_mut().append_pair("error", "access_denied");
        }
    }
    if let Some(s) = &ask.state {
        go.query_pairs_mut().append_pair("state", s);
    }
    Json(json!({"go": go.as_str()})).into_response()
}

#[derive(Deserialize)]
struct TokenForm {
    #[serde(default)]
    grant_type: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    code: String,
    #[serde(default)]
    redirect_uri: String,
    #[serde(default)]
    code_verifier: String,
    #[serde(default)]
    refresh_token: String,
}

async fn token(State(state): State<AppState>, Form(f): Form<TokenForm>) -> Response {
    let no = || oauth_error("invalid_grant", "this sign-in is used up or not valid; connect the app again");
    let (key, used) = match f.grant_type.as_str() {
        "authorization_code" => {
            // Taken out at once: a code works one time, right or wrong.
            let Some(g) = state.door.grants.lock().unwrap().remove(&f.code) else {
                return no();
            };
            let challenge = B64.encode(Sha256::digest(f.code_verifier.as_bytes()));
            if g.at.elapsed() > CODE_FOR
                || g.client != f.client_id
                || g.redirect != f.redirect_uri
                || !crate::crypto::constant_time_eq(&challenge, &g.challenge)
                || !client_ok(&state, &f.client_id, &f.client_secret, false)
            {
                return no();
            }
            (g.key, None)
        }
        "refresh_token" => {
            let Some(t) = unseal(&state, TOKEN_PREFIX, &f.refresh_token).filter(|t| t["t"] == "refresh") else {
                return no();
            };
            if !client_ok(&state, &f.client_id, &f.client_secret, t["s"] == true) {
                return no();
            }
            let (Some(k), Some(j)) = (t["k"].as_str().and_then(|k| Uuid::parse_str(k).ok()), t["j"].as_str()) else {
                return no();
            };
            (k, Some(j.to_string()))
        }
        _ => return oauth_error("unsupported_grant_type", "use authorization_code or refresh_token"),
    };
    match renew(&state, key, used).await {
        Ok(Some(refresh)) => {
            let access = seal(
                &state,
                TOKEN_PREFIX,
                &json!({"t": "access", "k": key, "x": Utc::now().timestamp() + ACCESS_SECS}),
            );
            Json(json!({"access_token": access, "token_type": "Bearer", "expires_in": ACCESS_SECS,
                "refresh_token": refresh, "scope": "agents"}))
            .into_response()
        }
        Ok(None) => no(),
        Err(e) => {
            tracing::error!(error = %e, "front door: could not save a sign-in");
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "server_error"}))).into_response()
        }
    }
}

async fn key_of(state: &AppState, id: Uuid) -> anyhow::Result<Option<ApiKey>> {
    Ok(state
        .store
        .keys()
        .await?
        .into_iter()
        .find(|k| k.id == id && k.is_usable(Utc::now())))
}

/// A fresh refresh token for this app; the one it `used` stops working.
/// Google asks to get the same one back each time: its apps keep theirs, and
/// it only works together with the app's own secret.
async fn renew(state: &AppState, key: Uuid, used: Option<String>) -> anyhow::Result<Option<String>> {
    let _one = state.door.apps.lock().await;
    if key_of(state, key).await?.is_none() {
        return Ok(None);
    }
    let mut all = apps(state).await?;
    let Some(app) = all.get_mut(&key) else { return Ok(None) };
    let now = Utc::now().timestamp();
    app.refresh.retain(|_, until| *until > now);
    let keeps = is_gemini(&app.host);
    let token = |j: &str| {
        let mut t = json!({"t": "refresh", "k": key, "j": j});
        if keeps {
            t["s"] = json!(true);
        }
        seal(state, TOKEN_PREFIX, &t)
    };
    if let Some(j) = used {
        let Some(until) = app.refresh.get_mut(&j) else { return Ok(None) };
        if keeps {
            *until = now + REFRESH_SECS;
            save_apps(state, &all).await?;
            return Ok(Some(token(&j)));
        }
        *until = (*until).min(now + REFRESH_GRACE_SECS);
    }
    let j = random_id();
    app.refresh.insert(j.clone(), now + REFRESH_SECS);
    save_apps(state, &all).await?;
    Ok(Some(token(&j)))
}

// ───────────────────────── asking agents ─────────────────────────

fn sign_in_please(s: &Settings) -> Response {
    let hint = format!(
        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\", scope=\"agents\"",
        s.url
    );
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, hint)],
        Json(json!({"error": "invalid_token", "error_description": "sign in first"})),
    )
        .into_response()
}

/// Only the front door's own tokens work here, never ordinary Hydrai keys.
async fn caller(state: &AppState, headers: &HeaderMap) -> Option<ApiKey> {
    let t = unseal(state, TOKEN_PREFIX, &presented_key(headers)?)?;
    if t["t"] != "access" || t["x"].as_i64()? <= Utc::now().timestamp() {
        return None;
    }
    let id = Uuid::parse_str(t["k"].as_str()?).ok()?;
    let key = key_of(state, id).await.ok()??;
    state.seen.lock().unwrap().insert(key.id, Utc::now());
    Some(key)
}

async fn serve(State(state): State<AppState>, s: Set, headers: HeaderMap, body: Bytes) -> Response {
    let Some(key) = caller(&state, &headers).await else {
        return sign_in_please(&s);
    };
    if let Ok(Verdict::Deny { reason, retry_after }) = state.limiter.check(&key).await {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, retry_after.to_string())],
            Json(json!({"error": reason})),
        )
            .into_response();
    }
    let Ok(msg @ Value::Object(_)) = serde_json::from_slice::<Value>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(rpc_error(&Value::Null, -32700, "send one JSON-RPC message")),
        )
            .into_response();
    };
    let Some(id) = msg.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response(); // a notification
    };
    let params = &msg["params"];
    let method = msg["method"].as_str().unwrap_or("");
    let wakes = apps(&state)
        .await
        .ok()
        .and_then(|a| a.get(&key.id).map(|a| CAN_WAKE.contains(&a.host.as_str())))
        .unwrap_or(false);
    if wakes && method.starts_with("events/") {
        tracing::info!(app = %key.name, method, "an app asked about events");
        let out = match method {
            "events/list" => Ok(crate::wake::definitions()),
            "events/subscribe" => crate::wake::subscribe(&state, &key, params).await,
            "events/unsubscribe" => crate::wake::unsubscribe(&state, &key, params).await,
            m => Err((-32601, format!("method not found: {m}"), Value::Null)),
        };
        return Json(match out {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, text, data)) => {
                let mut e = rpc_error(&id, code, &text);
                if !data.is_null() {
                    e["error"]["data"] = data;
                }
                e
            }
        })
        .into_response();
    }
    let result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or(PROTOCOL);
            let mut can = json!({"tools": {"listChanged": false}});
            if wakes {
                can["events"] = json!({});
            }
            json!({
                "protocolVersion": if SUPPORTED.contains(&asked) { asked } else { PROTOCOL },
                "capabilities": can,
                "serverInfo": {"name": "hydrai", "title": "Hydrai", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Hydrai connects its owner's AI agents. When the user asks you to ask, tell or get help from one of the agents, use ask_agent and give the user its answer. If it is still working, use check_job. An answer can come with links to files: give the user the links, and use open_file to look at one.",
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            let mut list = tools(&state, &key, wakes).await;
            if wakes {
                list.push(crate::wake::answer_tool());
            }
            json!({"tools": list})
        }
        "tools/call" => {
            let (name, args) = (params["name"].as_str().unwrap_or(""), &params["arguments"]);
            if wakes && name == crate::wake::ANSWER_TOOL {
                let r = match crate::wake::answer(&state, &key, args).await {
                    Ok(t) => text_result(t, false),
                    Err(e) => text_result(e, true),
                };
                return Json(json!({"jsonrpc": "2.0", "id": id, "result": r})).into_response();
            }
            if let Some(r) = crate::desks::call(&state, &key, &key.name, name, args).await {
                return Json(json!({"jsonrpc": "2.0", "id": id, "result": r})).into_response();
            }
            if matches!(name, "open_file" | "upload_link") {
                let r = match name {
                    "open_file" => {
                        let desks = crate::desks::allowed(&state, &key).await;
                        crate::files::open(&state, args["link"].as_str().unwrap_or(""), desks).await
                    }
                    _ => {
                        let pass = json!({"k": key.id, "exp": Utc::now().timestamp() + UPLOAD_SECS});
                        let to = format!("{}/u/{}", s.url, seal(&state, UPLOAD_PREFIX, &pass));
                        text_result(
                            format!(
                                "For 15 minutes: curl -T FILE {to}/NAME.png\nIt answers with the file's link. Put that link in the task."
                            ),
                            false,
                        )
                    }
                };
                return Json(json!({"jsonrpc": "2.0", "id": id, "result": r})).into_response();
            }
            let job = match name {
                "ask_agent" => match crate::files::from_app(&state, &args["files"]).await {
                    Ok(files) => start_job(&state, &key, args, files),
                    Err(e) => Err(e),
                },
                "check_job" => find_job(&state, &key, args["job"].as_str().unwrap_or("")),
                _ => Err(format!("no tool named \"{name}\"")),
            };
            return match job {
                Ok((no, agent, done)) => answer_slowly(state, id, no, agent, done),
                Err(e) => Json(json!({"jsonrpc": "2.0", "id": id, "result": text_result(e, true)})).into_response(),
            };
        }
        "resources/list" => json!({"resources": []}),
        "resources/templates/list" => json!({"resourceTemplates": []}),
        "prompts/list" => json!({"prompts": []}),
        m => return Json(rpc_error(&id, -32601, &format!("method not found: {m}"))).into_response(),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

async fn tools(state: &AppState, key: &ApiKey, gives_files: bool) -> Vec<Value> {
    let agents: Vec<String> = state
        .store
        .resources("agent")
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.enabled && key.allows_agent(&a.name))
        .map(|a| format!("{} ({})", a.name, a.str("role").unwrap_or("agent")))
        .collect();
    let list = if agents.is_empty() {
        "none yet; the owner connects them in Hydrai".to_string()
    } else {
        agents.join("; ")
    };
    let mut ask = json!({
        "name": "ask_agent", "title": "Ask an agent",
        "description": format!("Ask one of the owner's AI agents to do a job and get its answer. Agents: {list}. If it is still working, you get a job number: call check_job with it."),
        "inputSchema": {"type": "object", "required": ["agent", "task"], "properties": {
            "agent": {"type": "string", "description": "The agent's name"},
            "task": {"type": "string", "description": "The job, with everything the agent needs to know: it can't see this chat"},
            "session": {"type": "string", "description": "Optional name for this conversation. Use the same one again to continue it."}}},
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true},
    });
    // Only ChatGPT passes files to a tool; other apps use upload_link.
    if gives_files {
        ask["inputSchema"]["properties"]["files"] =
            crate::files::param_schema("Pictures or other files the agent needs for the job, from this chat or just made.");
        ask["_meta"] = json!({"openai/fileParams": ["files"]});
    }
    let mut out = vec![
        ask,
        json!({
            "name": "check_job", "title": "Get an agent's answer",
            "description": "Wait for the answer of a job that ask_agent started. Call it again if the agent is still working.",
            "inputSchema": {"type": "object", "required": ["job"], "properties": {
                "job": {"type": "string", "description": "The job number from ask_agent"}}},
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "openWorldHint": false},
        }),
        crate::files::open_tool(),
        json!({
            "name": "upload_link", "title": "Hand over a file",
            "description": "Get an address to upload a file to from your own shell or code (picture, video, sound, PDF, office file or text, at most 20 MB), so an agent can use it. You get a link back to put in the task.",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false},
        }),
    ];
    if crate::desks::allowed(state, key).await {
        out.extend(crate::desks::tools("", gives_files));
    }
    out
}

type Done = watch::Receiver<Option<Result<String, String>>>;

fn start_job(state: &AppState, key: &ApiKey, args: &Value, files: Vec<crate::files::Link>) -> Result<(String, String, Done), String> {
    let text = |k: &str| args[k].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let (Some(agent), Some(task)) = (text("agent"), text("task")) else {
        return Err("agent and task are required".into());
    };
    if task.chars().count() > MAX_TASK {
        return Err(format!("the task is too long (at most {MAX_TASK} characters)"));
    }
    // Each app's conversations are its own, even when two pick the same name.
    let session = text("session").map(|s| format!("{}-{}", &key.id.simple().to_string()[..12], s.chars().take(80).collect::<String>()));
    let (tell, done) = watch::channel(None);
    let no = short_code();
    {
        let mut jobs = state.door.jobs.lock().unwrap();
        jobs.retain(|_, j| j.at.elapsed() < JOB_KEPT);
        let mine = || jobs.values().filter(|j| j.key == key.id);
        if mine().filter(|j| j.done.borrow().is_none()).count() >= JOBS_PER_APP {
            return Err(format!(
                "{JOBS_PER_APP} jobs from this app are still running; wait for one to finish"
            ));
        }
        if mine().count() >= JOBS_KEPT_PER_APP {
            return Err("too many jobs this hour; try again later".into());
        }
        jobs.insert(
            no.clone(),
            Job {
                key: key.id,
                agent: agent.clone(),
                at: Instant::now(),
                done: done.clone(),
            },
        );
    }
    // Its own task: the job goes on when the app stops listening.
    let (state, key, name) = (state.clone(), key.clone(), agent.clone());
    tokio::spawn(async move {
        let by = key.name.clone();
        let task = crate::files::with_links(&state, &task, &files).await;
        let out = crate::agents::run_named(&state, &key, &name, &task, &by, session.as_deref()).await;
        let _ = tell.send(Some(out));
    });
    Ok((no, agent, done))
}

fn find_job(state: &AppState, key: &ApiKey, no: &str) -> Result<(String, String, Done), String> {
    let jobs = state.door.jobs.lock().unwrap();
    jobs.get(no.trim())
        .filter(|j| j.key == key.id)
        .map(|j| (no.trim().to_string(), j.agent.clone(), j.done.clone()))
        .ok_or_else(|| "no such job; jobs are kept for an hour".into())
}

/// Answer as an event stream that stays alive while the agent works.
fn answer_slowly(state: AppState, id: Value, no: String, agent: String, mut done: Done) -> Response {
    let stream = async_stream::stream! {
        // Copied out at once: the watch guard can't be held across the yield.
        let got = tokio::time::timeout(state.door.wait, done.wait_for(Option::is_some))
            .await
            .map(|r| r.ok().and_then(|v| v.clone()));
        let result = match got {
            Ok(Some(Ok(text))) => crate::files::result(&state, text, crate::files::Show::Small).await,
            Ok(Some(Err(e))) => text_result(e, true),
            Ok(None) => text_result(format!("{agent} stopped without an answer"), true),
            Err(_) => text_result(
                format!("{agent} is still working. This is job {no}: call check_job with it now to wait for the answer."),
                false,
            ),
        };
        let msg = json!({"jsonrpc": "2.0", "id": id, "result": result});
        yield Ok::<_, Infallible>(Event::default().event("message").data(msg.to_string()));
    };
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(BEAT).text("working"))
        .into_response()
}

// ───────────────────────── the owner's side (admin API) ─────────────────────────

pub fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/door", get(overview).put(set_door))
        .route("/door/asks/{code}/allow", post(allow))
        .route("/door/asks/{code}/deny", post(deny))
        .route("/door/apps/{key}/message", post(message))
}

async fn overview(State(state): State<AppState>) -> Result<Json<Value>, AdminError> {
    Ok(Json(picture(&state).await?))
}

/// The front door, who asks to come in, and the connected apps.
pub async fn picture(state: &AppState) -> anyhow::Result<Value> {
    let s = settings(state).await;
    let asks: Vec<Value> = {
        let asks = state.door.asks.lock().unwrap();
        asks.iter()
            .filter(|a| matches!(a.answer, Answer::Waiting) && a.at.elapsed() < ASK_FOR)
            .map(|a| json!({"code": a.code, "app": a.app, "host": a.host, "seconds_ago": a.at.elapsed().as_secs()}))
            .collect()
    };
    let connected = apps(state).await?;
    let seen = state.seen.lock().unwrap().clone();
    let keys = state.store.keys().await?;
    let mut listening = HashMap::new();
    for (id, _) in connected.iter().filter(|(_, a)| CAN_WAKE.contains(&a.host.as_str())) {
        listening.insert(*id, crate::wake::listening(state, *id).await);
    }
    let list: Vec<Value> = keys
        .iter()
        .filter_map(|k| {
            let a = connected.get(&k.id)?;
            Some(
                json!({"key_id": k.id, "name": k.name, "app": a.app, "host": a.host, "enabled": k.enabled,
                "allowed_agents": k.allowed_agents, "created_at": k.created_at, "last_used": seen.get(&k.id),
                "can_wake": listening.contains_key(&k.id), "listening": listening.get(&k.id)}),
            )
        })
        .collect();
    Ok(json!({"url": s.url, "hosts": s.hosts, "asks": asks, "apps": list}))
}

#[derive(Deserialize)]
struct DoorBody {
    url: String,
    hosts: Option<Vec<String>>,
}

async fn set_door(State(state): State<AppState>, Json(b): Json<DoorBody>) -> Result<StatusCode, AdminError> {
    let url = b.url.trim().trim_end_matches('/').trim_end_matches("/mcp").to_string();
    if !url.is_empty() {
        let ok = reqwest::Url::parse(&url).ok().is_some_and(|u| {
            (u.scheme() == "https" || (u.scheme() == "http" && is_loopback(&u)))
                && u.path() == "/"
                && u.query().is_none()
                && u.fragment().is_none()
                && u.username().is_empty()
        });
        if !ok {
            return Err(AdminError::bad("use an address like https://hydrai.example.com"));
        }
    }
    let hosts = match b.hosts {
        Some(h) => h.iter().map(|h| h.trim().to_lowercase()).filter(|h| !h.is_empty()).collect(),
        None => settings(&state).await.hosts,
    };
    let s = Settings { url, hosts };
    state
        .store
        .put_setting("door", serde_json::to_value(&s).map_err(anyhow::Error::from)?)
        .await?;
    state.store.audit("door.update", json!({"url": s.url, "hosts": s.hosts})).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AllowBody {
    agents: Vec<String>,
    /// May the app use work desks? The dashboard ticks it.
    #[serde(default)]
    desks: bool,
}

/// Is this sign-in still waiting? Returns its app and host.
fn waiting(state: &AppState, code: &str) -> Result<(String, String), AdminError> {
    let asks = state.door.asks.lock().unwrap();
    asks.iter()
        .find(|a| a.code == code && matches!(a.answer, Answer::Waiting) && a.at.elapsed() < ASK_FOR)
        .map(|a| (a.app.clone(), a.host.clone()))
        .ok_or_else(|| AdminError(StatusCode::NOT_FOUND, "this sign-in has ended; start again from the app".into()))
}

fn answer(state: &AppState, code: &str, with: Answer) {
    if let Some(a) = state.door.asks.lock().unwrap().iter_mut().find(|a| a.code == code) {
        a.answer = with;
    }
}

async fn allow(State(state): State<AppState>, Path(code): Path<String>, Json(b): Json<AllowBody>) -> Result<Json<Value>, AdminError> {
    let _one = state.door.apps.lock().await;
    let (app, host) = waiting(&state, &code)?;
    let keys = state.store.keys().await?;
    let mut all = apps(&state).await?;
    all.retain(|id, _| keys.iter().any(|k| k.id == *id)); // apps whose key was deleted
    let taken = |n: &str| keys.iter().any(|k| k.name == n);
    let name = (1..)
        .map(|i| if i == 1 { app.clone() } else { format!("{app} {i}") })
        .find(|n| !taken(n))
        .expect("some name is free");
    // The key behind the app. Its secret is thrown away, so only the app's own
    // sign-in works, and only at the front door.
    let new = NewKey {
        name: name.clone(),
        rpm_limit: Some(DEFAULT_RPM),
        daily_token_limit: None,
        allowed_models: vec![],
        allowed_tools: vec!["*".into()],
        allowed_agents: b.agents,
        expires_at: None,
        personal: true,
    };
    let (_, key) = crate::admin::make_key(&state, new).await?;
    if b.desks {
        crate::desks::set_allowed(&state, key.id, true).await?;
    }
    all.insert(
        key.id,
        App {
            app,
            host: host.clone(),
            refresh: BTreeMap::new(),
        },
    );
    save_apps(&state, &all).await?;
    answer(&state, &code, Answer::Yes(key.id));
    state
        .store
        .audit("door.allow", json!({"id": key.id, "name": name, "host": host}))
        .await?;
    Ok(Json(json!({"key_id": key.id, "name": name})))
}

#[derive(Deserialize)]
struct MessageBody {
    text: String,
    /// How long to wait for the answer (seconds).
    wait: Option<u64>,
}

/// Send a message to an app's listening chat and return its answer.
async fn message(State(state): State<AppState>, Path(key): Path<Uuid>, Json(b): Json<MessageBody>) -> Result<Json<Value>, AdminError> {
    if !key_of(&state, key).await?.is_some_and(|k| k.enabled) {
        return Err(AdminError(StatusCode::NOT_FOUND, "no such app".into()));
    }
    let wait = Duration::from_secs(b.wait.unwrap_or(120).min(600));
    match crate::wake::ask(&state, key, "Hydrai's owner", &b.text, wait).await {
        Ok(text) => Ok(Json(json!({"text": text}))),
        Err(e) => Err(AdminError(StatusCode::BAD_GATEWAY, e)),
    }
}

async fn deny(State(state): State<AppState>, Path(code): Path<String>) -> Result<StatusCode, AdminError> {
    waiting(&state, &code)?;
    answer(&state, &code, Answer::No);
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_goes_only_to_known_apps_or_the_owners_computer() {
        let s = Settings {
            url: "https://h.example".into(),
            hosts: vec!["my.app".into()],
        };
        for ok in [
            "https://claude.ai/api/mcp/auth_callback",
            "https://chatgpt.com/connector/oauth/abc",
            "https://oauth-redirect.googleusercontent.com/r/user_bound_custom-mcp-a1",
            "https://oauth-redirect-test.googleusercontent.com/a/user_bound_custom-mcp-a1",
            "https://my.app/cb",
            "http://127.0.0.1:5000/callback",
            "http://localhost/cb",
        ] {
            assert!(redirect_host(&s, ok).is_some(), "{ok}");
        }
        for bad in [
            "https://evil.example/cb",
            "https://claude.ai.evil.example/cb",
            "https://claude.ai@evil.example/cb",
            "https://x@claude.ai/cb",
            "http://claude.ai/cb",
            "https://claude.ai:8443/cb",
            "javascript:alert(1)",
            "https://claude.ai/cb#x",
            // Other people's Google projects share these hosts.
            "https://oauth-redirect.googleusercontent.com/r/some-project",
            "https://oauth-redirect.googleusercontent.com/r/user_bound_custom-mcp-a1/../../x",
            "https://oauth-redirect.googleusercontent.com/r/user_bound_custom-mcp-a1?x=1",
            "https://evil.googleusercontent.com/r/user_bound_custom-mcp-a1",
        ] {
            assert!(redirect_host(&s, bad).is_none(), "{bad}");
        }
        assert!(same_redirect("http://127.0.0.1:1/cb", "http://127.0.0.1:2/cb"));
        assert!(!same_redirect("http://127.0.0.1:1/cb", "http://127.0.0.1:2/other"));
        assert!(!same_redirect("https://claude.ai/a", "https://claude.ai/b"));
    }

    #[test]
    fn a_stranger_cannot_borrow_a_known_name_or_add_html() {
        assert_eq!(app_name("claude.ai", "Evil"), "Claude");
        assert_eq!(app_name("127.0.0.1", "<b>x</b>"), "bxb");
        assert_eq!(app_name("127.0.0.1", "<>"), "An app");
    }
}
