//! Core data types shared by every part of Hydrai.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The wire format an API speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApiKind {
    Openai,
    Anthropic,
}

impl ApiKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ApiKind::Openai => "openai",
            ApiKind::Anthropic => "anthropic",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "openai" => Some(ApiKind::Openai),
            "anthropic" => Some(ApiKind::Anthropic),
            _ => None,
        }
    }
}

/// An upstream source of AI. `api_key` is decrypted and never serialized.
#[derive(Clone, Debug)]
pub struct Provider {
    pub id: Uuid,
    pub name: String,
    pub kind: ApiKind,
    pub base_url: String,
    pub api_key: Option<String>,
    pub models: Vec<String>,
    pub enabled: bool,
    /// Only keys marked as the owner's own may use it (subscriptions).
    pub personal: bool,
}

/// What the admin API shows about a provider: no secret, only whether one is set.
#[derive(Clone, Debug, Serialize)]
pub struct ProviderView {
    pub id: Uuid,
    pub name: String,
    pub kind: ApiKind,
    pub base_url: String,
    pub has_key: bool,
    pub models: Vec<String>,
    pub enabled: bool,
    pub personal: bool,
}

impl From<&Provider> for ProviderView {
    fn from(p: &Provider) -> Self {
        ProviderView {
            id: p.id,
            name: p.name.clone(),
            kind: p.kind,
            base_url: p.base_url.clone(),
            has_key: p.api_key.is_some(),
            models: p.models.clone(),
            enabled: p.enabled,
            personal: p.personal,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct NewProvider {
    pub name: String,
    pub kind: ApiKind,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub personal: bool,
}

/// A named model that tries its targets in order ("venice/glm", "openrouter/x").
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Route {
    pub name: String,
    pub targets: Vec<String>,
}

/// A caller key. The key itself is never stored, only its hash.
#[derive(Clone, Debug, Serialize)]
pub struct ApiKey {
    pub id: Uuid,
    pub name: String,
    pub prefix: String,
    pub enabled: bool,
    pub rpm_limit: Option<i64>,
    pub daily_token_limit: Option<i64>,
    pub allowed_models: Vec<String>,
    /// MCP tools (and agents) this key may use. Empty = none; `*` = all; `x*` matches by prefix.
    pub allowed_tools: Vec<String>,
    /// Agents this key may ask. Empty = none; `*` = all; `x*` matches by prefix.
    pub allowed_agents: Vec<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// The owner's own key: may use personal providers (subscriptions).
    pub personal: bool,
    /// Who is calling when it isn't a stored key ("Playground", "channel:support").
    #[serde(skip)]
    pub source: Option<String>,
}

fn pattern_match(list: &[String], name: &str) -> bool {
    list.is_empty()
        || list.iter().any(|m| match m.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => m == name,
        })
}

impl ApiKey {
    /// A key for Hydrai's own work: every model and tool, no limits.
    pub fn internal(id: Uuid, source: &str) -> ApiKey {
        ApiKey {
            id,
            name: source.to_string(),
            prefix: String::new(),
            enabled: true,
            rpm_limit: None,
            daily_token_limit: None,
            allowed_models: vec![],
            allowed_tools: vec!["*".to_string()],
            allowed_agents: vec!["*".to_string()],
            expires_at: None,
            created_at: Utc::now(),
            personal: false,
            source: Some(source.to_string()),
        }
    }

    /// Tools are opt-in: an empty list means no tools (keys made only for chat
    /// stay that way). `*` allows every tool.
    pub fn allows_tool(&self, tool: &str) -> bool {
        !self.allowed_tools.is_empty() && pattern_match(&self.allowed_tools, tool)
    }

    /// Which agents this key may hand work to: an empty list means none.
    pub fn allows_agent(&self, agent: &str) -> bool {
        !self.allowed_agents.is_empty() && pattern_match(&self.allowed_agents, agent)
    }

    pub fn is_usable(&self, now: DateTime<Utc>) -> bool {
        self.enabled && self.expires_at.map_or(true, |t| t > now)
    }

    /// Empty list = every model. An entry ending in `*` matches by prefix.
    pub fn allows_model(&self, model: &str) -> bool {
        pattern_match(&self.allowed_models, model)
    }
}

fn every() -> Vec<String> {
    vec!["*".to_string()]
}

#[derive(Clone, Debug, Deserialize)]
pub struct NewKey {
    pub name: String,
    #[serde(default)]
    pub rpm_limit: Option<i64>,
    #[serde(default)]
    pub daily_token_limit: Option<i64>,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// Left out = every agent (tools still decide whether agents can be asked at all).
    #[serde(default = "every")]
    pub allowed_agents: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub personal: bool,
}

/// One finished request, for the log. Holds no prompt or answer text.
#[derive(Clone, Debug, Default)]
pub struct RequestLog {
    pub key_id: Option<Uuid>,
    pub outlet: &'static str,
    pub model: String,
    pub provider: Option<String>,
    pub upstream_model: Option<String>,
    pub status: i32,
    pub latency_ms: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// Part of input_tokens read from the prompt cache.
    pub cached_tokens: i64,
    pub attempts: i32,
    pub error: Option<String>,
    /// Providers that failed before the last one tried.
    pub tried: Vec<String>,
    /// Why each of `tried` failed, same order.
    pub tried_errors: Vec<String>,
    /// Set when the caller isn't a stored key.
    pub source: Option<String>,
}

/// `Some(None)` in a patch: the field was sent as `null` (clear it).
/// `None`: the field was left out (keep it).
fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// A change to a provider; fields left out stay as they are.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ProviderPatch {
    pub enabled: Option<bool>,
    pub base_url: Option<String>,
    /// `null` removes the key.
    #[serde(default, deserialize_with = "double_option")]
    pub api_key: Option<Option<String>>,
    pub models: Option<Vec<String>>,
    pub personal: Option<bool>,
}

/// A change to a caller key; fields left out stay as they are.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct KeyPatch {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    pub rpm_limit: Option<Option<i64>>,
    #[serde(default, deserialize_with = "double_option")]
    pub daily_token_limit: Option<Option<i64>>,
    pub allowed_models: Option<Vec<String>>,
    pub allowed_tools: Option<Vec<String>>,
    pub allowed_agents: Option<Vec<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub expires_at: Option<Option<DateTime<Utc>>>,
    pub personal: Option<bool>,
}

/// A blend, MCP server, agent or channel: a name, a JSON spec and secrets.
#[derive(Clone, Debug, PartialEq)]
pub struct Resource {
    pub kind: String,
    pub name: String,
    pub spec: serde_json::Value,
    /// Decrypted; never serialized.
    pub secrets: std::collections::BTreeMap<String, String>,
    pub enabled: bool,
}

impl Resource {
    pub fn secret(&self, name: &str) -> Option<&str> {
        self.secrets.get(name).map(String::as_str).filter(|s| !s.is_empty())
    }
    pub fn str(&self, field: &str) -> Option<&str> {
        self.spec.get(field).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }
}

/// What the admin API shows: which secrets are set, never their values.
#[derive(Clone, Debug, Serialize)]
pub struct ResourceView {
    pub kind: String,
    pub name: String,
    pub spec: serde_json::Value,
    pub secrets_set: Vec<String>,
    pub enabled: bool,
}

impl From<&Resource> for ResourceView {
    fn from(r: &Resource) -> Self {
        ResourceView {
            kind: r.kind.clone(),
            name: r.name.clone(),
            spec: r.spec.clone(),
            secrets_set: r.secrets.iter().filter(|(_, v)| !v.is_empty()).map(|(k, _)| k.clone()).collect(),
            enabled: r.enabled,
        }
    }
}

/// One request as the dashboard shows it.
#[derive(Clone, Debug, Serialize)]
pub struct LogEntry {
    pub id: i64,
    pub ts: DateTime<Utc>,
    pub key_id: Option<Uuid>,
    pub key_name: Option<String>,
    pub outlet: String,
    pub model: String,
    pub provider: Option<String>,
    pub upstream_model: Option<String>,
    pub status: i32,
    pub latency_ms: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub attempts: i32,
    pub error: Option<String>,
    pub tried: Vec<String>,
    pub tried_errors: Vec<String>,
    pub source: Option<String>,
}

/// Activity over the last `hours`, for the dashboard's home page.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Stats {
    pub hours: i64,
    pub requests: i64,
    pub errors: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// Requests that a fallback saved.
    pub rescued: i64,
    pub p50_ms: Option<f64>,
    /// Requests in the period before, for the change pill.
    pub prev_requests: i64,
    pub series: Vec<StatPoint>,
    pub providers: Vec<ProviderStat>,
    pub apps: Vec<AppStat>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StatPoint {
    pub t: String,
    pub requests: i64,
    pub errors: i64,
    pub tokens: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProviderStat {
    pub name: String,
    pub ok: i64,
    pub failed: i64,
    pub p50_ms: Option<f64>,
    pub last_ok: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    /// When the last error happened: if it answered fine since, it has recovered.
    pub last_failed: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AppStat {
    pub key_id: Option<Uuid>,
    pub key_name: Option<String>,
    pub requests: i64,
    pub errors: i64,
    pub tokens: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct UsageRow {
    pub day: String,
    pub key_name: Option<String>,
    pub model: String,
    pub requests: i64,
    pub errors: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(allowed: &[&str]) -> ApiKey {
        ApiKey {
            id: Uuid::new_v4(),
            name: "t".into(),
            prefix: "hyd_".into(),
            enabled: true,
            rpm_limit: None,
            daily_token_limit: None,
            allowed_models: allowed.iter().map(|s| s.to_string()).collect(),
            allowed_tools: vec![],
            allowed_agents: vec![],
            expires_at: None,
            created_at: Utc::now(),
            personal: false,
            source: None,
        }
    }

    #[test]
    fn empty_allow_list_allows_everything() {
        assert!(key(&[]).allows_model("anything/at-all"));
    }

    #[test]
    fn allow_list_exact_and_prefix() {
        let k = key(&["venice/*", "claude-free"]);
        assert!(k.allows_model("venice/glm-5.2"));
        assert!(k.allows_model("claude-free"));
        assert!(!k.allows_model("openai/gpt"));
        assert!(!k.allows_model("claude-free-2"));
    }

    #[test]
    fn expired_or_disabled_keys_are_not_usable() {
        let now = Utc::now();
        let mut k = key(&[]);
        assert!(k.is_usable(now));
        k.expires_at = Some(now - chrono::Duration::seconds(1));
        assert!(!k.is_usable(now));
        k.expires_at = None;
        k.enabled = false;
        assert!(!k.is_usable(now));
    }
}
