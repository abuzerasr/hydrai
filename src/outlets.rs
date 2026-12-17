//! Public model endpoints: OpenAI-style and Anthropic-style.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use serde_json::{json, Value};

use crate::app::AppState;
use crate::auth;
use crate::error::ApiError;
use crate::limits::Verdict;
use crate::model::{ApiKey, ApiKind};
use crate::proxy;

pub(crate) async fn admit(state: &AppState, headers: &HeaderMap, format: ApiKind) -> Result<ApiKey, ApiError> {
    let key = auth::authenticate(state, headers, format).await?;
    match state.limiter.check(&key).await {
        Ok(Verdict::Allow) => Ok(key),
        Ok(Verdict::Deny { reason, retry_after }) => {
            Err(ApiError::new(format, StatusCode::TOO_MANY_REQUESTS, reason).retry_after(retry_after))
        }
        Err(e) => {
            // Limits are a safety net: if Valkey is down, keep serving and say so in the logs.
            tracing::warn!(error = %e, "limit check failed; allowing request");
            Ok(key)
        }
    }
}

async fn handle(state: AppState, headers: HeaderMap, body: Bytes, format: ApiKind) -> Response {
    let key = match admit(&state, &headers, format).await {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v @ Value::Object(_)) => v,
        _ => return ApiError::new(format, StatusCode::BAD_REQUEST, "body must be a JSON object").into_response(),
    };
    proxy::forward(&state, format, &key, &headers, body).await
}

pub async fn chat_completions(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    handle(state, headers, body, ApiKind::Openai).await
}

pub async fn messages(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    handle(state, headers, body, ApiKind::Anthropic).await
}

/// Lists routes and `provider/model` names this key may use.
/// Anthropic clients (they send `anthropic-version`) get Anthropic's list shape.
pub async fn models(State(state): State<AppState>, headers: HeaderMap, uri: axum::http::Uri) -> Response {
    let format = if headers.contains_key("anthropic-version") {
        ApiKind::Anthropic
    } else {
        ApiKind::Openai
    };
    let key = match auth::authenticate(&state, &headers, format).await {
        Ok(k) => k,
        Err(e) => return e.into_response(),
    };
    // Codex wants its own model list (with its model details) from the Codex plan.
    let codex = headers
        .get("originator")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|o| o.starts_with("codex"));
    if codex {
        if let Some(r) = crate::responses::codex_models(&state, &headers, &uri).await {
            return r;
        }
    }
    let (providers, routes) = match (state.store.providers().await, state.store.routes().await) {
        (Ok(p), Ok(r)) => (p, r),
        _ => return ApiError::new(format, StatusCode::INTERNAL_SERVER_ERROR, "could not list models").into_response(),
    };
    let mut ids: Vec<(String, String)> = routes.into_iter().map(|r| (r.name, "hydrai".to_string())).collect();
    for b in state
        .store
        .resources("blend")
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|b| b.enabled)
    {
        ids.push((b.name, "hydrai-blend".to_string()));
    }
    // Personal providers (subscriptions) are listed only to the owner's keys.
    for p in providers.iter().filter(|p| p.enabled && (!p.personal || key.personal)) {
        for m in &p.models {
            ids.push((format!("{}/{}", p.name, m), p.name.clone()));
        }
    }
    ids.retain(|(id, _)| key.allows_model(id));
    let body = match format {
        ApiKind::Openai => json!({
            "object": "list",
            "data": ids.iter().map(|(id, owner)| json!({"id": id, "object": "model", "created": 0, "owned_by": owner})).collect::<Vec<_>>(),
        }),
        ApiKind::Anthropic => json!({
            "data": ids.iter().map(|(id, _)| json!({"type": "model", "id": id, "display_name": id, "created_at": "1970-01-01T00:00:00Z"})).collect::<Vec<_>>(),
            "has_more": false,
            "first_id": ids.first().map(|(id, _)| id),
            "last_id": ids.last().map(|(id, _)| id),
        }),
    };
    Json(body).into_response()
}

/// Anthropic's token counter. Providers differ, so this is an estimate
/// (about 4 characters per token), which is what clients use it for.
pub async fn count_tokens(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(e) = auth::authenticate(&state, &headers, ApiKind::Anthropic).await {
        return e.into_response();
    }
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return ApiError::new(ApiKind::Anthropic, StatusCode::BAD_REQUEST, "body must be JSON").into_response();
    };
    let chars = v.get("system").map(|s| s.to_string().len()).unwrap_or(0)
        + v.get("messages").map(|m| m.to_string().len()).unwrap_or(0)
        + v.get("tools").map(|t| t.to_string().len()).unwrap_or(0);
    Json(json!({"input_tokens": chars.div_ceil(4)})).into_response()
}
