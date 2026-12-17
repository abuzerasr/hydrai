//! Admin API under `/api/v1`: the admin token as a Bearer header (scripts),
//! or the dashboard's session cookie.

use std::time::{Duration, Instant};

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::presented_key;
use crate::error::AdminError;
use crate::model::{ApiKey, ApiKind, KeyPatch, NewKey, NewProvider, ProviderPatch, ProviderView, Resource, ResourceView, Route};
use crate::{crypto, proxy, session};

/// Header the dashboard sends on every change. A cross-site form can't set
/// it, so a stolen click can't use the session cookie.
pub const CSRF_HEADER: &str = "x-hydrai-request";

pub fn router(state: AppState) -> Router<AppState> {
    let protected = Router::new()
        .route("/providers", get(list_providers).post(create_provider))
        .route("/providers/{id}", patch(update_provider).delete(delete_provider))
        .route("/probe", post(probe))
        .route("/discover", get(discover_list))
        .route("/discover/{id}", post(discover_add))
        .route("/discover/subscriptions/signin/{cli}", post(signin_start))
        .route("/discover/subscriptions/signin/{cli}/code", post(signin_code))
        .route("/connect", get(connect_list).post(connect_add))
        .route("/connect/{name}", axum::routing::delete(connect_remove))
        .route("/connect/{name}/restart", post(connect_restart))
        .route("/helper", get(helper_info))
        .route("/helper/chat", post(helper_chat))
        .route("/helper/do", post(helper_do))
        .route("/keys", get(list_keys).post(create_key))
        .route("/keys/{id}", patch(update_key).delete(delete_key))
        .route("/routes", get(list_routes))
        .route("/routes/{name}", put(put_route).delete(delete_route))
        .route("/usage", get(usage))
        .route("/requests", get(requests))
        .route("/stats", get(stats))
        .route("/playground", post(playground))
        .route("/resources/{kind}", get(list_resources))
        .route("/tools", get(list_tools))
        .route("/tools/call", post(call_tool))
        .route("/agents/{name}/run", post(run_agent))
        .route("/events", get(events))
        .route("/channels/{name}/status", get(channel_status))
        .route("/resources/{kind}/{name}", put(put_resource).delete(delete_resource))
        .route("/projects", get(projects_list))
        .route("/projects/agent", post(projects_agent))
        .route("/changes/{id}", get(change_show))
        .route("/changes/{id}/{step}", post(change_step))
        .merge(crate::door::admin_routes())
        .merge(crate::desks::admin_routes())
        .merge(crate::money_api::routes())
        .merge(crate::labels::routes())
        .layer(middleware::from_fn_with_state(state, require_admin));
    Router::new()
        .route("/session", get(session_status).post(login).delete(logout))
        .merge(protected)
}

pub(crate) fn has_session(state: &AppState, headers: &HeaderMap) -> bool {
    session::from_headers(headers).is_some_and(|c| session::verify(&state.admin_token, &c, Utc::now().timestamp()))
}

async fn require_admin(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if presented_key(req.headers()).is_some_and(|t| crypto::constant_time_eq(&t, &state.admin_token)) {
        return next.run(req).await;
    }
    if has_session(&state, req.headers()) {
        let safe = matches!(*req.method(), Method::GET | Method::HEAD);
        if !safe && !req.headers().contains_key(CSRF_HEADER) {
            return AdminError(StatusCode::FORBIDDEN, format!("changes need the {CSRF_HEADER} header")).into_response();
        }
        return next.run(req).await;
    }
    AdminError(StatusCode::UNAUTHORIZED, "admin token required".into()).into_response()
}

fn https(headers: &HeaderMap) -> bool {
    headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https")
}

async fn session_status(State(s): State<AppState>, headers: HeaderMap) -> Json<Value> {
    Json(json!({"authenticated": has_session(&s, &headers), "version": env!("CARGO_PKG_VERSION")}))
}

#[derive(Deserialize)]
struct Login {
    token: String,
}

async fn login(State(s): State<AppState>, headers: HeaderMap, Json(l): Json<Login>) -> Response {
    if !crypto::constant_time_eq(l.token.trim(), &s.admin_token) {
        // Slow down guessing; the token itself is long enough that guessing is hopeless.
        tokio::time::sleep(Duration::from_millis(400)).await;
        return AdminError(StatusCode::UNAUTHORIZED, "That admin token is not right.".into()).into_response();
    }
    let _ = s.store.audit("session.login", json!({})).await;
    let cookie = session::set_cookie(
        &session::issue(&s.admin_token, Utc::now().timestamp()),
        session::TTL_SECS,
        https(&headers),
    );
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
}

async fn logout(headers: HeaderMap) -> Response {
    (
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, session::set_cookie("", 0, https(&headers)))],
    )
        .into_response()
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

async fn list_providers(State(s): State<AppState>) -> Result<Json<Vec<ProviderView>>, AdminError> {
    Ok(Json(s.store.providers().await?.iter().map(ProviderView::from).collect()))
}

async fn create_provider(State(s): State<AppState>, Json(p): Json<NewProvider>) -> Result<(StatusCode, Json<ProviderView>), AdminError> {
    let created = add_provider(&s, p).await?;
    Ok((StatusCode::CREATED, Json(ProviderView::from(&created))))
}

/// Add a provider after the same checks the dashboard's form gets.
pub async fn add_provider(s: &AppState, p: NewProvider) -> Result<crate::model::Provider, AdminError> {
    if !valid_name(&p.name) {
        return Err(AdminError::bad("name: 1-64 letters, digits, '-', '_' or '.'"));
    }
    if !valid_url(&p.base_url) {
        return Err(AdminError::bad("base_url must start with http:// or https://"));
    }
    if s.store.providers().await?.iter().any(|x| x.name == p.name) {
        return Err(AdminError(StatusCode::CONFLICT, "a provider with this name exists".into()));
    }
    let created = s.store.create_provider(p).await?;
    s.store
        .audit("provider.create", json!({"id": created.id, "name": created.name}))
        .await?;
    Ok(created)
}

async fn discover_list(State(s): State<AppState>) -> Result<Json<Value>, AdminError> {
    Ok(Json(crate::discover::list(&s).await?))
}

async fn discover_add(State(s): State<AppState>, Path(id): Path<String>, body: Option<Json<Value>>) -> Result<Json<Value>, AdminError> {
    let key = body.as_ref().and_then(|Json(b)| b["key"].as_str().map(str::to_string));
    crate::discover::add(&s, &id, key.as_deref())
        .await
        .map(Json)
        .map_err(|(code, msg)| AdminError(StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), msg))
}

fn discover_err((code, msg): (u16, String)) -> AdminError {
    AdminError(StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), msg)
}

async fn signin_start(State(s): State<AppState>, Path(cli): Path<String>) -> Result<Json<Value>, AdminError> {
    crate::discover::sign_in(&s, &cli, None).await.map(Json).map_err(discover_err)
}

async fn signin_code(State(s): State<AppState>, Path(cli): Path<String>, Json(b): Json<Value>) -> Result<Json<Value>, AdminError> {
    let code = b["code"].as_str().unwrap_or("").to_string();
    crate::discover::sign_in(&s, &cli, Some(&code))
        .await
        .map(Json)
        .map_err(discover_err)
}

#[derive(Deserialize)]
struct Quick {
    #[serde(default)]
    quick: Option<u8>,
}

async fn connect_list(State(s): State<AppState>, Query(q): Query<Quick>) -> Result<Json<Value>, AdminError> {
    crate::connect::overview(&s, q.quick == Some(1))
        .await
        .map(Json)
        .map_err(discover_err)
}

async fn connect_add(State(s): State<AppState>, Json(r): Json<crate::connect::ConnectReq>) -> Result<Json<Value>, AdminError> {
    crate::connect::connect(&s, r).await.map(Json).map_err(discover_err)
}

async fn connect_restart(State(s): State<AppState>, Path(name): Path<String>) -> Result<Json<Value>, AdminError> {
    crate::connect::restart(&s, &name).await.map(Json).map_err(discover_err)
}

async fn connect_remove(State(s): State<AppState>, Path(name): Path<String>) -> Result<Json<Value>, AdminError> {
    crate::connect::disconnect(&s, &name).await.map(Json).map_err(discover_err)
}

/// Which models the helper can think with (best first).
async fn helper_info(State(s): State<AppState>) -> Json<Value> {
    let models = crate::helper::candidates(&s).await;
    Json(json!({"model": models.first(), "models": models}))
}

#[derive(Deserialize)]
struct HelperChat {
    messages: Vec<Value>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    page: Option<String>,
}

async fn helper_chat(State(s): State<AppState>, Json(c): Json<HelperChat>) -> Result<Json<Value>, AdminError> {
    crate::helper::chat(&s, &c.messages, c.model.as_deref(), c.page.as_deref())
        .await
        .map(Json)
        .map_err(discover_err)
}

#[derive(Deserialize)]
struct HelperDo {
    id: String,
    #[serde(default)]
    secrets: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    origin: Option<String>,
}

/// The owner tapped "Do it" on a card.
async fn helper_do(State(s): State<AppState>, Json(d): Json<HelperDo>) -> Result<Json<Value>, AdminError> {
    crate::helper::run(&s, &d.id, &d.secrets, d.origin.as_deref())
        .await
        .map(Json)
        .map_err(discover_err)
}

fn valid_url(u: &str) -> bool {
    u.starts_with("http://") || u.starts_with("https://")
}

async fn update_provider(State(s): State<AppState>, Path(id): Path<Uuid>, Json(p): Json<ProviderPatch>) -> Result<StatusCode, AdminError> {
    if p.base_url.as_deref().is_some_and(|u| !valid_url(u)) {
        return Err(AdminError::bad("base_url must start with http:// or https://"));
    }
    if p.models.as_ref().is_some_and(|m| m.iter().any(|x| x.trim().is_empty())) {
        return Err(AdminError::bad("models: names can't be empty"));
    }
    let changed = json!({
        "id": id, "enabled": p.enabled, "base_url": p.base_url, "models": p.models,
        "api_key": p.api_key.as_ref().map(|k| if k.is_some() { "changed" } else { "removed" }),
    });
    if !s.store.update_provider(id, p).await? {
        return Err(AdminError::not_found());
    }
    s.store.audit("provider.update", changed).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Probe {
    kind: ApiKind,
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
    /// Use this saved provider's key when `api_key` is empty.
    #[serde(default)]
    provider_id: Option<Uuid>,
}

/// Check that a provider answers, and list the models it offers.
async fn probe(State(s): State<AppState>, Json(p): Json<Probe>) -> Result<Json<Value>, AdminError> {
    if !valid_url(&p.base_url) {
        return Err(AdminError::bad("base_url must start with http:// or https://"));
    }
    let mut key = p.api_key.filter(|k| !k.trim().is_empty());
    if let (None, Some(id)) = (&key, p.provider_id) {
        key = s.store.providers().await?.into_iter().find(|x| x.id == id).and_then(|x| x.api_key);
    }
    Ok(Json(models_at(&s, p.kind, &p.base_url, key.as_deref()).await))
}

/// Ask a provider for its models: `{"ok", "status", "latency_ms", "models" | "error"}`.
pub async fn models_at(s: &AppState, kind: ApiKind, base_url: &str, key: Option<&str>) -> Value {
    let mut rb = s
        .http
        .get(format!("{}/models", base_url.trim_end_matches('/')))
        .timeout(Duration::from_secs(10));
    match kind {
        ApiKind::Openai => {
            if let Some(k) = key {
                rb = rb.bearer_auth(k);
            }
        }
        ApiKind::Anthropic => {
            if let Some(k) = key {
                rb = rb.header("x-api-key", k);
            }
            rb = rb.header("anthropic-version", "2023-06-01");
        }
    }
    let started = Instant::now();
    let resp = match rb.send().await {
        Ok(r) => r,
        Err(e) => {
            let msg = proxy::redact(&proxy::describe(e), key);
            return json!({"ok": false, "error": msg});
        }
    };
    let latency_ms = started.elapsed().as_millis() as u64;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let msg: String = proxy::redact(&text, key).chars().take(300).collect();
        return json!({"ok": false, "status": status.as_u16(), "latency_ms": latency_ms,
            "error": format!("answered {}: {}", status.as_u16(), msg.trim())});
    }
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let mut models: Vec<String> = v["data"]
        .as_array()
        .or(v["models"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().or(m["name"].as_str()).map(str::to_string))
        .take(1000)
        .collect();
    models.sort();
    models.dedup();
    json!({"ok": true, "status": status.as_u16(), "latency_ms": latency_ms, "models": models})
}

async fn delete_provider(State(s): State<AppState>, Path(id): Path<Uuid>) -> Result<StatusCode, AdminError> {
    if !s.store.delete_provider(id).await? {
        return Err(AdminError::not_found());
    }
    s.store.audit("provider.delete", json!({"id": id})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_keys(State(s): State<AppState>) -> Result<impl IntoResponse, AdminError> {
    Ok(Json(s.store.keys().await?))
}

/// The full key is returned once, here, and never stored.
async fn create_key(State(s): State<AppState>, Json(k): Json<NewKey>) -> Result<impl IntoResponse, AdminError> {
    let (secret, created) = make_key(&s, k).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"key": secret, "info": created, "note": "Store this key now; it is not shown again."})),
    ))
}

/// Make a caller key; the secret is returned once and never stored.
pub async fn make_key(s: &AppState, k: NewKey) -> Result<(String, ApiKey), AdminError> {
    if k.name.trim().is_empty() || k.name.len() > 100 {
        return Err(AdminError::bad("name is required (max 100 characters)"));
    }
    if k.rpm_limit.is_some_and(|n| n < 1) || k.daily_token_limit.is_some_and(|n| n < 1) {
        return Err(AdminError::bad("limits must be at least 1"));
    }
    let secret = crypto::new_api_key();
    let created = s
        .store
        .create_key(k, &crypto::hash_key(&secret), &crypto::display_prefix(&secret))
        .await?;
    s.store.audit("key.create", json!({"id": created.id, "name": created.name})).await?;
    Ok((secret, created))
}

async fn update_key(State(s): State<AppState>, Path(id): Path<Uuid>, Json(k): Json<KeyPatch>) -> Result<StatusCode, AdminError> {
    if k.name.as_deref().is_some_and(|n| n.trim().is_empty() || n.len() > 100) {
        return Err(AdminError::bad("name is required (max 100 characters)"));
    }
    if k.rpm_limit.flatten().is_some_and(|n| n < 1) || k.daily_token_limit.flatten().is_some_and(|n| n < 1) {
        return Err(AdminError::bad("limits must be at least 1"));
    }
    let changed = json!({"id": id, "name": k.name, "enabled": k.enabled, "rpm_limit": k.rpm_limit,
        "daily_token_limit": k.daily_token_limit, "allowed_models": k.allowed_models, "allowed_agents": k.allowed_agents, "expires_at": k.expires_at,
        "personal": k.personal});
    if !s.store.update_key(id, k).await? {
        return Err(AdminError::not_found());
    }
    s.store.audit("key.update", changed).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_key(State(s): State<AppState>, Path(id): Path<Uuid>) -> Result<StatusCode, AdminError> {
    if !s.store.delete_key(id).await? {
        return Err(AdminError::not_found());
    }
    s.store.audit("key.delete", json!({"id": id})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_routes(State(s): State<AppState>) -> Result<Json<Vec<Route>>, AdminError> {
    Ok(Json(s.store.routes().await?))
}

#[derive(Deserialize)]
struct RouteBody {
    targets: Vec<String>,
}

async fn put_route(State(s): State<AppState>, Path(name): Path<String>, Json(b): Json<RouteBody>) -> Result<StatusCode, AdminError> {
    save_route(&s, &name, b.targets).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Save a backup order: one name that tries its targets in turn.
pub async fn save_route(s: &AppState, name: &str, targets: Vec<String>) -> Result<(), AdminError> {
    let name = name.to_string();
    let b = RouteBody { targets };
    if !valid_name(&name) {
        return Err(AdminError::bad("route name: 1-64 letters, digits, '-', '_' or '.'"));
    }
    if b.targets.is_empty()
        || b.targets
            .iter()
            .any(|t| t.split_once('/').map_or(true, |(p, m)| p.is_empty() || m.is_empty()))
    {
        return Err(AdminError::bad("targets: a non-empty list of \"provider/model\""));
    }
    s.store
        .upsert_route(Route {
            name: name.clone(),
            targets: b.targets.clone(),
        })
        .await?;
    s.store.audit("route.put", json!({"name": name, "targets": b.targets})).await?;
    Ok(())
}

async fn delete_route(State(s): State<AppState>, Path(name): Path<String>) -> Result<StatusCode, AdminError> {
    if !s.store.delete_route(&name).await? {
        return Err(AdminError::not_found());
    }
    s.store.audit("route.delete", json!({"name": name})).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct UsageQuery {
    days: Option<i64>,
}

async fn usage(State(s): State<AppState>, Query(q): Query<UsageQuery>) -> Result<impl IntoResponse, AdminError> {
    let days = q.days.unwrap_or(7).clamp(1, 366);
    Ok(Json(s.store.usage(days).await?))
}

#[derive(Deserialize)]
struct RequestsQuery {
    limit: Option<i64>,
    before: Option<i64>,
}

async fn requests(State(s): State<AppState>, Query(q): Query<RequestsQuery>) -> Result<impl IntoResponse, AdminError> {
    Ok(Json(s.store.recent_requests(q.limit.unwrap_or(50).clamp(1, 500), q.before).await?))
}

#[derive(Deserialize)]
struct StatsQuery {
    hours: Option<i64>,
}

async fn stats(State(s): State<AppState>, Query(q): Query<StatsQuery>) -> Result<impl IntoResponse, AdminError> {
    Ok(Json(s.store.stats(q.hours.unwrap_or(24).clamp(1, 24 * 31)).await?))
}

/// The key the dashboard's playground runs as: every model, no limits.
/// Its requests show up in the log under the nil id.
pub fn playground_key() -> ApiKey {
    // The Playground is the owner at the dashboard: subscriptions are fine.
    ApiKey {
        personal: true,
        ..ApiKey::internal(Uuid::nil(), "Playground")
    }
}

/// Try any model from the dashboard (OpenAI chat format, streaming or not).
async fn playground(State(s): State<AppState>, Json(body): Json<Value>) -> Response {
    proxy::forward(&s, ApiKind::Openai, &playground_key(), &HeaderMap::new(), body).await
}

const KINDS: &[&str] = &["blend", "mcp", "agent", "channel", "project"];

fn known_kind(kind: &str) -> Result<(), AdminError> {
    if KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(AdminError(
            StatusCode::NOT_FOUND,
            format!("unknown kind \"{kind}\"; use blend, mcp, agent, channel or project"),
        ))
    }
}

async fn list_resources(State(s): State<AppState>, Path(kind): Path<String>) -> Result<Json<Vec<ResourceView>>, AdminError> {
    known_kind(&kind)?;
    Ok(Json(s.store.resources(&kind).await?.iter().map(ResourceView::from).collect()))
}

#[derive(Deserialize)]
struct ResourceBody {
    spec: Value,
    /// A string sets a secret, null removes it, a missing name keeps it.
    #[serde(default)]
    secrets: std::collections::BTreeMap<String, Option<String>>,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

/// Each kind checks its own spec before it is saved.
fn check_spec(kind: &str, name: &str, spec: &Value) -> Result<(), String> {
    if !spec.is_object() {
        return Err("spec must be a JSON object".into());
    }
    match kind {
        "blend" => crate::blends::validate(spec),
        "agent" => crate::agents::validate(spec),
        "mcp" if name.contains("__") => Err("an MCP server name can't contain \"__\" (it separates server and tool)".into()),
        "mcp" => match spec["url"].as_str() {
            Some(u) if u.starts_with("http://") || u.starts_with("https://") => Ok(()),
            _ => Err("an MCP server needs a url (http:// or https://)".into()),
        },
        "channel" => crate::channels::validate(spec),
        "project" => crate::projects::validate(name, spec),
        _ => Ok(()),
    }
}

async fn put_resource(
    State(s): State<AppState>,
    Path((kind, name)): Path<(String, String)>,
    Json(b): Json<ResourceBody>,
) -> Result<Json<Value>, AdminError> {
    save_resource(&s, &kind, &name, b.spec, b.secrets, b.enabled).await.map(Json)
}

/// Save a blend, MCP server, agent or channel after its kind's checks.
/// Secrets: a string sets one, `None` removes it, a missing name keeps it.
pub async fn save_resource(
    s: &AppState,
    kind: &str,
    name: &str,
    spec: Value,
    new_secrets: std::collections::BTreeMap<String, Option<String>>,
    enabled: bool,
) -> Result<Value, AdminError> {
    let (kind, name) = (kind.to_string(), name.to_string());
    let b = ResourceBody {
        spec,
        secrets: new_secrets,
        enabled,
    };
    known_kind(&kind)?;
    if !valid_name(&name) {
        return Err(AdminError::bad("name: 1-64 letters, digits, '-', '_' or '.'"));
    }
    check_spec(&kind, &name, &b.spec).map_err(AdminError::bad)?;
    let mut secrets = s.store.resource(&kind, &name).await?.map(|r| r.secrets).unwrap_or_default();
    for (k, v) in b.secrets {
        match v {
            Some(v) if !v.is_empty() => {
                secrets.insert(k, v);
            }
            _ => {
                secrets.remove(&k);
            }
        }
    }
    if kind == "channel" {
        crate::channels::prepare(&b.spec, &mut secrets);
    }
    let r = Resource {
        kind: kind.clone(),
        name: name.clone(),
        spec: b.spec,
        secrets,
        enabled: b.enabled,
    };
    s.store.put_resource(r.clone()).await?;
    if kind == "mcp" {
        s.mcp.forget(&name).await;
    }
    let setup = if kind == "channel" {
        crate::channels::on_saved(s, &r).await
    } else if kind == "project" && r.enabled {
        // Try the address and token right away, so a typo shows now.
        crate::projects::sync(s, &r).await["error"].as_str().map(str::to_string)
    } else {
        None
    };
    s.store
        .audit("resource.put", json!({"kind": kind, "name": name, "enabled": r.enabled}))
        .await?;
    let mut view = serde_json::to_value(ResourceView::from(&r)).unwrap_or_default();
    view["setup"] = json!(setup);
    Ok(view)
}

async fn delete_resource(State(s): State<AppState>, Path((kind, name)): Path<(String, String)>) -> Result<StatusCode, AdminError> {
    remove_resource(&s, &kind, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Delete a blend, MCP server, agent or channel, and stop what it was doing.
pub async fn remove_resource(s: &AppState, kind: &str, name: &str) -> Result<(), AdminError> {
    let (kind, name) = (kind.to_string(), name.to_string());
    known_kind(&kind)?;
    if !s.store.delete_resource(&kind, &name).await? {
        return Err(AdminError::not_found());
    }
    if kind == "mcp" {
        s.mcp.forget(&name).await;
    }
    if kind == "channel" {
        if let Some(h) = s.pollers.lock().unwrap().remove(&name) {
            h.abort();
        }
    }
    if kind == "project" {
        crate::projects::removed(s, &name).await;
    }
    s.store.audit("resource.delete", json!({"kind": kind, "name": name})).await?;
    Ok(())
}

async fn projects_list(State(s): State<AppState>) -> Json<Value> {
    Json(crate::projects::overview(&s).await)
}

#[derive(Deserialize)]
struct ProjectsAgent {
    model: String,
}

/// One tap: the agent that works on the projects.
async fn projects_agent(State(s): State<AppState>, Json(b): Json<ProjectsAgent>) -> Result<Json<Value>, AdminError> {
    if s.store.resource("agent", "code-helper").await?.is_some() {
        return Err(AdminError::bad("there is already an agent named code-helper"));
    }
    let spec = crate::projects::agent_spec(&b.model);
    save_resource(&s, "agent", "code-helper", spec, Default::default(), true)
        .await
        .map(Json)
}

async fn change_show(State(s): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, AdminError> {
    crate::projects::detail(&s, &id).await.map(Json).ok_or_else(AdminError::not_found)
}

/// The owner's word on a change. Behind the admin sign-in: no agent or key gets here.
async fn change_step(State(s): State<AppState>, Path((id, step)): Path<(String, String)>) -> Result<StatusCode, AdminError> {
    match step.as_str() {
        "approve" => crate::projects::approve(&s, &id, false).await,
        "drop" => crate::projects::drop_change(&s, &id).await,
        "test" => crate::projects::again(&s, &id).await,
        _ => return Err(AdminError::not_found()),
    }
    .map_err(AdminError::bad)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Every tool the hub offers right now (the admin sees all of them).
async fn list_tools(State(s): State<AppState>) -> Json<Vec<Value>> {
    Json(crate::mcp::list_tools(&s, &playground_key()).await)
}

#[derive(Deserialize)]
struct ToolCall {
    name: String,
    #[serde(default)]
    arguments: Value,
}

/// Try a tool from the dashboard.
async fn call_tool(State(s): State<AppState>, Json(c): Json<ToolCall>) -> Json<Value> {
    let args = if c.arguments.is_null() { json!({}) } else { c.arguments };
    Json(crate::mcp::call_tool(&s, &playground_key(), &c.name, args, "Dashboard").await)
}

#[derive(Deserialize)]
struct AgentRun {
    task: String,
    /// Optional conversation name: the agent remembers earlier jobs in it.
    #[serde(default)]
    session: Option<String>,
}

/// Give an agent a job from the dashboard; the Live view shows each step.
async fn run_agent(State(s): State<AppState>, Path(name): Path<String>, Json(r): Json<AgentRun>) -> Response {
    if r.task.trim().is_empty() {
        return AdminError::bad("task is empty").into_response();
    }
    match crate::agents::run_named(
        &s,
        &playground_key(),
        &name,
        &r.task,
        "Dashboard",
        r.session.as_deref().filter(|x| !x.trim().is_empty()),
    )
    .await
    {
        Ok(text) => Json(json!({"text": text})).into_response(),
        Err(e) => AdminError(StatusCode::BAD_GATEWAY, e).into_response(),
    }
}

/// Live events as Server-Sent Events, for the dashboard's Live view.
async fn events(State(s): State<AppState>) -> Response {
    let mut rx = s.events.subscribe();
    let body = async_stream::stream! {
        yield Ok::<_, std::io::Error>(bytes::Bytes::from(": connected\n\n"));
        let mut beat = tokio::time::interval(Duration::from_secs(20));
        beat.tick().await;
        loop {
            tokio::select! {
                ev = rx.recv() => match ev {
                    Ok(v) => yield Ok(bytes::Bytes::from(crate::sse::frame(None, &v.to_string()))),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                },
                _ = beat.tick() => yield Ok(bytes::Bytes::from(": beat\n\n")),
            }
        }
    };
    let mut r = Response::new(axum::body::Body::from_stream(body));
    r.headers_mut().insert(header::CONTENT_TYPE, "text/event-stream".parse().unwrap());
    r.headers_mut().insert(header::CACHE_CONTROL, "no-cache".parse().unwrap());
    r.headers_mut().insert("x-accel-buffering", "no".parse().unwrap());
    r
}

async fn channel_status(State(s): State<AppState>, Path(name): Path<String>, headers: HeaderMap) -> Response {
    match s.store.resource("channel", &name).await {
        Ok(Some(c)) => Json(crate::channels::status(&s, &c, &headers).await).into_response(),
        Ok(None) => AdminError::not_found().into_response(),
        Err(e) => AdminError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}
