//! Caller authentication: `Authorization: Bearer <key>` or `x-api-key: <key>`.

use axum::http::{HeaderMap, StatusCode};
use chrono::Utc;

use crate::app::AppState;
use crate::crypto;
use crate::error::ApiError;
use crate::model::{ApiKey, ApiKind};

pub fn presented_key(headers: &HeaderMap) -> Option<String> {
    let bearer = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(str::trim)
        .filter(|k| !k.is_empty());
    let x_api_key = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|k| !k.is_empty());
    // Some clients (Claude Code) send their own login token as Bearer *and*
    // our key as x-api-key: prefer whichever one is a Hydrai key.
    let is_ours = |k: &&str| k.starts_with(crypto::KEY_PREFIX);
    bearer
        .filter(is_ours)
        .or(x_api_key.filter(is_ours))
        .or(bearer)
        .or(x_api_key)
        .map(str::to_string)
}

pub async fn authenticate(state: &AppState, headers: &HeaderMap, format: ApiKind) -> Result<ApiKey, ApiError> {
    let presented = presented_key(headers).ok_or_else(|| ApiError::new(format, StatusCode::UNAUTHORIZED, "missing API key"))?;
    let key = state
        .store
        .key_by_hash(&crypto::hash_key(&presented))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "key lookup failed");
            ApiError::new(format, StatusCode::INTERNAL_SERVER_ERROR, "key lookup failed")
        })?
        .ok_or_else(|| ApiError::new(format, StatusCode::UNAUTHORIZED, "invalid API key"))?;
    if !key.is_usable(Utc::now()) {
        return Err(ApiError::new(format, StatusCode::UNAUTHORIZED, "API key is disabled or expired"));
    }
    state.seen.lock().unwrap().insert(key.id, Utc::now());
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bearer_or_x_api_key() {
        let mut h = HeaderMap::new();
        assert_eq!(presented_key(&h), None);
        h.insert("x-api-key", "hyd_abc".parse().unwrap());
        assert_eq!(presented_key(&h).as_deref(), Some("hyd_abc"));
        h.insert("authorization", "Bearer hyd_xyz".parse().unwrap());
        assert_eq!(presented_key(&h).as_deref(), Some("hyd_xyz"), "Bearer wins when both are sent");
        h.insert("authorization", "Bearer ".parse().unwrap());
        assert_eq!(presented_key(&h).as_deref(), Some("hyd_abc"));
        h.insert("authorization", "Bearer sk-ant-oat01-someone-elses-login".parse().unwrap());
        assert_eq!(
            presented_key(&h).as_deref(),
            Some("hyd_abc"),
            "a Hydrai key wins over a foreign token"
        );
        h.remove("x-api-key");
        h.insert("authorization", "Bearer admin-token-hex".parse().unwrap());
        assert_eq!(presented_key(&h).as_deref(), Some("admin-token-hex"));
    }
}
