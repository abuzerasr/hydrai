//! "Connect an agent": an agent that lives elsewhere (a nanobot, Hermes,
//! OpenClaw, Claude Desktop, Cursor…) uses Hydrai's tools and models, set up
//! from the dashboard.
//!
//! For agents in Docker on the same machine the docker helper puts Hydrai on
//! the agent's network, and for a nanobot it also adds Hydrai to its settings
//! and restarts it, so there is nothing to paste. Everything else gets a key and
//! the exact settings to paste, and the dashboard shows when the agent first
//! uses its key.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::app::AppState;
use crate::crypto;
use crate::model::{NewKey, Resource};

pub const KIND: &str = "link";
/// The address agents on a shared Docker network use for Hydrai.
pub const IN_DOCKER: &str = "http://hydrai:7733";

/// Agent kinds the dashboard knows how to set up.
const KINDS: &[&str] = &["nanobot", "hermes", "openclaw", "claude-desktop", "claude-code", "cursor", "other"];

type Fail = (u16, String);

fn bad(msg: impl Into<String>) -> Fail {
    (400, msg.into())
}

pub(crate) async fn helper(
    state: &AppState,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
    wait: Duration,
) -> Result<Value, String> {
    let h = state.neighbours.docker.as_ref().ok_or("finding agents in Docker is off")?;
    let mut req = state
        .http
        .request(method, format!("{}{path}", h.url))
        .bearer_auth(&h.token)
        .timeout(wait);
    if let Some(b) = body {
        req = req.json(&b);
    }
    let r = req.send().await.map_err(|_| "the Docker helper isn't answering".to_string())?;
    let ok = r.status().is_success();
    let v: Value = r.json().await.unwrap_or(json!({}));
    if ok {
        Ok(v)
    } else {
        Err(v["error"].as_str().unwrap_or("the Docker helper refused").to_string())
    }
}

fn seen(state: &AppState, key_id: Option<Uuid>) -> Option<DateTime<Utc>> {
    key_id.and_then(|id| state.seen.lock().unwrap().get(&id).copied())
}

fn link_view(state: &AppState, r: &Resource) -> Value {
    let key_id = r.spec["key_id"].as_str().and_then(|s| s.parse().ok());
    json!({
        "name": r.name,
        "kind": r.spec["kind"],
        "container": r.spec["container"],
        "network": r.spec["network"],
        "configured": r.spec["configured"],
        "created": r.spec["created"],
        "seen": seen(state, key_id),
    })
}

/// What the Connect page shows: agents found in Docker and the connected ones.
pub async fn overview(state: &AppState, quick: bool) -> Result<Value, Fail> {
    let links = state.store.resources(KIND).await.map_err(|e| (500, e.to_string()))?;
    let views: Vec<Value> = links.iter().map(|r| link_view(state, r)).collect();
    if quick {
        return Ok(json!({"links": views}));
    }
    let (docker, containers, error) = if state.neighbours.docker.is_none() {
        (false, vec![], None)
    } else {
        match helper(state, reqwest::Method::GET, "/containers", None, Duration::from_secs(8)).await {
            Ok(v) => (true, v["containers"].as_array().cloned().unwrap_or_default(), None),
            Err(e) => (false, vec![], Some(e)),
        }
    };
    let linked: Vec<&str> = links.iter().filter_map(|r| r.spec["container"].as_str()).collect();
    let containers: Vec<Value> = containers
        .into_iter()
        .map(|mut c| {
            let on = c["name"].as_str().is_some_and(|n| linked.contains(&n));
            c["connected"] = json!(on);
            c
        })
        .collect();
    Ok(json!({"docker": docker, "docker_error": error, "containers": containers, "links": views}))
}

#[derive(Deserialize)]
pub struct ConnectReq {
    pub kind: String,
    /// A container found in Docker on this machine.
    #[serde(default)]
    pub container: Option<String>,
    /// The name to show for it (defaults to the container or the kind).
    #[serde(default)]
    pub name: Option<String>,
    /// The dashboard's own address, for agents outside Docker.
    #[serde(default)]
    pub origin: Option<String>,
}

fn tidy(name: &str) -> String {
    let n: String = name
        .trim()
        .replace(char::is_whitespace, "-")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(64)
        .collect();
    if n.is_empty() {
        "agent".into()
    } else {
        n
    }
}

/// Put Hydrai on a container's network, so it can reach an agent there.
pub async fn join(state: &AppState, container: &str) -> Result<(), Fail> {
    helper(
        state,
        reqwest::Method::POST,
        "/join",
        Some(json!({"container": container})),
        Duration::from_secs(30),
    )
    .await
    .map(|_| ())
    .map_err(bad)
}

/// Connect one agent: network (if in Docker), a key, its settings (nanobot), a restart.
pub async fn connect(state: &AppState, req: ConnectReq) -> Result<Value, Fail> {
    if !KINDS.contains(&req.kind.as_str()) {
        return Err(bad(format!("unknown kind of agent \"{}\"", req.kind)));
    }
    let name = tidy(req.name.as_deref().or(req.container.as_deref()).unwrap_or(&req.kind));

    // 1. Hydrai where the agent can reach it.
    let (base, network) = match &req.container {
        Some(c) => {
            let v = helper(
                state,
                reqwest::Method::POST,
                "/join",
                Some(json!({"container": c})),
                Duration::from_secs(30),
            )
            .await
            .map_err(bad)?;
            (IN_DOCKER.to_string(), v["network"].as_str().map(String::from))
        }
        None => {
            let o = req.origin.as_deref().unwrap_or("").trim_end_matches('/');
            if !(o.starts_with("http://") || o.starts_with("https://")) {
                return Err(bad("the dashboard's address is missing"));
            }
            (o.to_string(), None)
        }
    };

    // 2. Its own key (connecting again replaces the old one).
    let old = state.store.resource(KIND, &name).await.map_err(|e| (500, e.to_string()))?;
    if let Some(id) = old
        .as_ref()
        .and_then(|r| r.spec["key_id"].as_str())
        .and_then(|s| s.parse::<Uuid>().ok())
    {
        state.store.delete_key(id).await.ok();
    }
    let secret = crypto::new_api_key();
    let nk: NewKey = serde_json::from_value(json!({"name": name, "allowed_tools": ["*"]})).map_err(|e| (500, e.to_string()))?;
    let key = state
        .store
        .create_key(nk, &crypto::hash_key(&secret), &crypto::display_prefix(&secret))
        .await
        .map_err(|e| (500, e.to_string()))?;
    let mcp_url = format!("{base}/mcp");

    // Saved before the agent is touched, so a failure never leaves a key nobody sees.
    let save = |configured: bool| {
        let spec = json!({
            "kind": req.kind, "container": req.container, "network": network, "key_id": key.id,
            "configured": configured, "created": Utc::now(),
        });
        state.store.put_resource(Resource {
            kind: KIND.into(),
            name: name.clone(),
            spec,
            secrets: Default::default(),
            enabled: true,
        })
    };
    if let Err(e) = save(false).await {
        state.store.delete_key(key.id).await.ok();
        return Err((500, format!("couldn't save the connection: {e}")));
    }

    // 3. A nanobot in Docker: Hydrai adds itself to its settings and restarts it.
    let mut configured = false;
    let mut restarted = false;
    let mut note = None;
    if let (Some(c), "nanobot") = (&req.container, req.kind.as_str()) {
        match helper(
            state,
            reqwest::Method::POST,
            "/configure",
            Some(json!({"container": c, "url": mcp_url, "key": secret})),
            Duration::from_secs(30),
        )
        .await
        {
            Ok(_) => {
                configured = true;
                save(true).await.map_err(|e| (500, e.to_string()))?;
                match helper(
                    state,
                    reqwest::Method::POST,
                    "/restart",
                    Some(json!({"container": c})),
                    Duration::from_secs(60),
                )
                .await
                {
                    Ok(_) => restarted = true,
                    Err(e) => note = Some(format!("Added to its settings, but the restart failed: {e}")),
                }
            }
            Err(e) => {
                note = Some(format!(
                    "Hydrai couldn't change its settings by itself ({e}), so paste them in yourself."
                ))
            }
        }
    }
    state
        .store
        .audit(
            "link.connect",
            json!({"name": name, "kind": req.kind, "container": req.container, "network": network}),
        )
        .await
        .ok();

    Ok(json!({
        "name": name, "kind": req.kind, "container": req.container, "network": network,
        "key": secret, "mcp_url": mcp_url, "models_url": format!("{base}/v1"),
        "configured": configured, "restarted": restarted, "note": note,
    }))
}

async fn link(state: &AppState, name: &str) -> Result<Resource, Fail> {
    state
        .store
        .resource(KIND, name)
        .await
        .map_err(|e| (500, e.to_string()))?
        .ok_or((404, format!("no connected agent named {name}")))
}

pub async fn restart(state: &AppState, name: &str) -> Result<Value, Fail> {
    let r = link(state, name).await?;
    let c = r.spec["container"].as_str().ok_or_else(|| bad("it doesn't run in Docker here"))?;
    helper(
        state,
        reqwest::Method::POST,
        "/restart",
        Some(json!({"container": c})),
        Duration::from_secs(60),
    )
    .await
    .map_err(bad)?;
    Ok(json!({"restarted": true}))
}

/// Disconnect: its key stops working; a nanobot's settings lose Hydrai again.
pub async fn disconnect(state: &AppState, name: &str) -> Result<Value, Fail> {
    let r = link(state, name).await?;
    let mut note = None;
    if r.spec["configured"].as_bool() == Some(true) {
        if let Some(c) = r.spec["container"].as_str() {
            let undo = async {
                helper(
                    state,
                    reqwest::Method::POST,
                    "/configure",
                    Some(json!({"container": c})),
                    Duration::from_secs(30),
                )
                .await?;
                helper(
                    state,
                    reqwest::Method::POST,
                    "/restart",
                    Some(json!({"container": c})),
                    Duration::from_secs(60),
                )
                .await
            };
            if let Err(e) = undo.await {
                note = Some(format!("Its key is gone, but its settings still name Hydrai: {e}"));
            }
        }
    }
    if let Some(id) = r.spec["key_id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) {
        state.store.delete_key(id).await.ok();
    }
    state.store.delete_resource(KIND, name).await.map_err(|e| (500, e.to_string()))?;
    state.store.audit("link.disconnect", json!({"name": name})).await.ok();
    Ok(json!({"removed": true, "note": note}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_tidied() {
        assert_eq!(tidy(" my agent! "), "my-agent");
        assert_eq!(tidy("matrix"), "matrix");
        assert_eq!(tidy("!!!"), "agent");
    }
}
