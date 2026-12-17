//! "Found on this server": AI services next to Hydrai that the dashboard can
//! add in one tap, so nobody has to know addresses, formats or tokens.
//!
//! - The subscription runner (Claude Code, Codex, Gemini CLI). Its address and
//!   token come from Hydrai's own environment (the installer writes both), so
//!   the token never passes through the browser.
//! - Model servers people often run alongside: Ollama, LM Studio, vLLM. They
//!   are looked for at their usual addresses with a short timeout. More can be
//!   named in HYDRAI_DISCOVER ("id=http://host:port/v1", comma-separated).

use std::time::Duration;

use serde_json::{json, Value};

use crate::app::AppState;
use crate::model::{ApiKind, NewProvider, ProviderPatch};

const LOOK_TIMEOUT: Duration = Duration::from_millis(1500);

/// One place a model server is often found.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub id: String,
    pub label: String,
    pub hint: String,
    /// Base URL ending in /v1.
    pub base: String,
}

/// What to look for. From the environment in production; tests set it directly.
#[derive(Clone, Debug, Default)]
pub struct Neighbours {
    /// The runner's base URL (without /v1) and its token.
    pub runner: Option<(String, String)>,
    /// Where Hydrai was installed, for the sign-in commands it shows.
    pub install_dir: Option<String>,
    pub candidates: Vec<Candidate>,
    /// The docker helper, when "find agents in Docker" is on.
    pub docker: Option<crate::docker_helper::HelperLink>,
    /// The projects service (base URL and token), when agents may work on code.
    pub projects: Option<(String, String)>,
}

fn cand(id: &str, label: &str, hint: &str, base: &str) -> Candidate {
    Candidate {
        id: id.into(),
        label: label.into(),
        hint: hint.into(),
        base: base.into(),
    }
}

impl Neighbours {
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let runner = var("HYDRAI_RUNNER_TOKEN").map(|t| {
            let url = var("HYDRAI_RUNNER_URL").unwrap_or_else(|| "http://runner:7734".into());
            (url.trim_end_matches('/').trim_end_matches("/v1").to_string(), t)
        });
        let mut candidates = vec![
            cand(
                "ollama",
                "Ollama",
                "Models running on this machine",
                "http://host.docker.internal:11434/v1",
            ),
            cand("ollama", "Ollama", "Models running next to Hydrai", "http://ollama:11434/v1"),
            cand(
                "lmstudio",
                "LM Studio",
                "Models running on this machine",
                "http://host.docker.internal:1234/v1",
            ),
            cand("vllm", "vLLM", "Models running next to Hydrai", "http://vllm:8000/v1"),
        ];
        candidates.extend(extra(&var("HYDRAI_DISCOVER").unwrap_or_default()));
        let projects = var("HYDRAI_PROJECTS_TOKEN").filter(|t| t.len() >= 16).map(|t| {
            let url = var("HYDRAI_PROJECTS_URL").unwrap_or_else(|| "http://projects:7736".into());
            (url.trim_end_matches('/').to_string(), t)
        });
        Neighbours {
            projects,
            runner,
            install_dir: var("HYDRAI_DIR"),
            candidates,
            docker: crate::docker_helper::HelperLink::from_env(),
        }
    }
}

/// Your own model servers to look for: "id=http://host:port/v1, ...".
pub fn extra(list: &str) -> Vec<Candidate> {
    list.split(',')
        .filter_map(|item| {
            let (id, url) = item.trim().split_once('=')?;
            let (id, url) = (id.trim(), url.trim().trim_end_matches('/'));
            let ok = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
            (ok && (url.starts_with("http://") || url.starts_with("https://"))).then(|| cand(id, id, "Named in HYDRAI_DISCOVER", url))
        })
        .collect()
}

/// How each CLI signs in inside the runner: the command to show, and the
/// full one (with the folder to run it in) for the copy button.
fn sign_in_command(cli: &str, dir: Option<&str>) -> (String, String) {
    let run = match cli {
        "claude" => "docker compose exec -it runner claude auth login",
        "codex" => "docker compose exec -it runner codex login --device-auth",
        _ => "docker compose exec -it -e NO_BROWSER=true runner gemini",
    };
    let full = match dir {
        Some(d) => format!("cd {d} && {run}"),
        None => run.to_string(),
    };
    (run.to_string(), full)
}

fn cli_label(cli: &str) -> &'static str {
    match cli {
        "claude" => "Claude Code",
        "codex" => "Codex (ChatGPT)",
        _ => "Gemini CLI",
    }
}

async fn get_json(state: &AppState, url: &str, token: Option<&str>) -> Result<Value, String> {
    let mut req = state.http.get(url).timeout(LOOK_TIMEOUT);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let r = req.send().await.map_err(|_| "not reachable".to_string())?;
    if !r.status().is_success() {
        return Err(format!("answered {}", r.status().as_u16()));
    }
    r.json().await.map_err(|_| "unexpected answer".to_string())
}

fn model_ids(v: &Value) -> Vec<String> {
    v["data"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect())
        .unwrap_or_default()
}

/// One thing found, as the dashboard shows it. `models` are the ones that
/// would be listed; `provider` is set when it's already added (its name).
struct Found {
    id: String,
    label: String,
    hint: String,
    base: String,
    token: Option<String>,
    models: Vec<String>,
    clis: Vec<Value>,
    error: Option<String>,
    /// Where to run sign-in commands.
    dir: Option<String>,
    /// A model server in Docker: its container and ports. Found before
    /// Hydrai can reach it, so its models are known only once it's added.
    docker: Option<(String, Vec<u64>)>,
}

impl Found {
    fn view(&self, provider: Option<&crate::model::Provider>) -> Value {
        let missing: Vec<&String> = provider
            .map(|p| self.models.iter().filter(|m| !p.models.contains(m)).collect())
            .unwrap_or_default();
        json!({
            "id": self.id, "label": self.label, "hint": self.hint, "base_url": self.base, "dir": self.dir,
            "models": self.models, "clis": self.clis, "error": self.error,
            "provider": provider.map(|p| p.name.clone()),
            "new_models": missing,
            "docker": self.docker.is_some(),
        })
    }
}

async fn runner_found(state: &AppState, n: &Neighbours) -> Option<Found> {
    let (url, token) = n.runner.clone()?;
    let mut f = Found {
        id: "subscriptions".into(),
        label: "AI subscriptions".into(),
        hint: "Claude, ChatGPT and Gemini on your own plans".into(),
        base: format!("{url}/v1"),
        token: Some(token.clone()),
        models: vec![],
        clis: vec![],
        error: None,
        dir: n.install_dir.clone(),
        docker: None,
    };
    let status = match get_json(state, &format!("{url}/status"), Some(&token)).await {
        Ok(v) => v,
        Err(e) => {
            f.error = Some(format!(
                "The runner is {e}. Start it with: docker compose --profile subscriptions up -d"
            ));
            return Some(f);
        }
    };
    let all = get_json(state, &format!("{url}/v1/models"), Some(&token))
        .await
        .map(|v| model_ids(&v))
        .unwrap_or_default();
    for c in status["clis"].as_array().into_iter().flatten() {
        let name = c["name"].as_str().unwrap_or_default();
        if !c["installed"].as_bool().unwrap_or(false) {
            continue;
        }
        let signed_in = c["signed_in"].as_bool().unwrap_or(false);
        if signed_in {
            f.models.extend(all.iter().filter(|m| m.split(':').next() == Some(name)).cloned());
        }
        let (shown, full) = sign_in_command(name, n.install_dir.as_deref());
        f.clis.push(json!({
            "name": name, "label": cli_label(name), "signed_in": signed_in,
            "sign_in": shown, "sign_in_full": full,
        }));
    }
    Some(f)
}

async fn look(state: &AppState) -> Vec<Found> {
    let n = state.neighbours.clone();
    let runner = runner_found(state, &n);
    let others = futures_util::future::join_all(n.candidates.iter().map(|c| async move {
        let v = get_json(state, &format!("{}/models", c.base), None).await.ok()?;
        Some(Found {
            id: c.id.clone(),
            label: c.label.clone(),
            hint: c.hint.clone(),
            base: c.base.clone(),
            token: None,
            models: model_ids(&v).into_iter().take(30).collect(),
            clis: vec![],
            error: None,
            dir: None,
            docker: None,
        })
    }));
    let (r, others, docker) = tokio::join!(runner, others, in_docker(state));
    let mut out: Vec<Found> = r.into_iter().collect();
    for f in others.into_iter().flatten().chain(docker) {
        // The same service can answer at two usual addresses: keep the first.
        if !out.iter().any(|o| o.id == f.id) {
            out.push(f);
        }
    }
    out
}

/// Model servers running in Docker on this machine (through the docker helper).
async fn in_docker(state: &AppState) -> Vec<Found> {
    if state.neighbours.docker.is_none() {
        return vec![];
    }
    let Ok(v) = crate::connect::helper(state, reqwest::Method::GET, "/containers", None, Duration::from_secs(8)).await else {
        return vec![];
    };
    v["containers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["kind"] == "models" && c["running"] == true)
        .filter_map(|c| {
            let name = c["name"].as_str()?.to_string();
            let ports: Vec<u64> = c["ports"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
            Some(Found {
                id: format!("docker:{name}"),
                label: name.clone(),
                hint: "AI models running in Docker here".into(),
                base: format!("http://{name}:{}/v1", ports.first().copied().unwrap_or(80)),
                token: None,
                models: vec![],
                clis: vec![],
                error: None,
                dir: None,
                docker: Some((name, ports)),
            })
        })
        .collect()
}

/// Whether a provider points at this container (any port).
fn is_container(base: &str, name: &str) -> bool {
    base.strip_prefix("http://")
        .and_then(|r| r.split_once(':'))
        .is_some_and(|(host, _)| host == name)
}

/// GET /api/v1/discover
pub async fn list(state: &AppState) -> anyhow::Result<Value> {
    let providers = state.store.providers().await?;
    let found = look(state).await;
    let views: Vec<Value> = found
        .iter()
        .map(|f| {
            f.view(providers.iter().find(|p| match &f.docker {
                Some((name, _)) => is_container(&p.base_url, name),
                None => p.base_url.trim_end_matches('/') == f.base,
            }))
        })
        .collect();
    Ok(json!({"found": views}))
}

/// POST /api/v1/discover/{id}: add it as a provider, or list the models that
/// became available since (a CLI signed in later).
pub async fn add(state: &AppState, id: &str, key: Option<&str>) -> Result<Value, (u16, String)> {
    let found = look(state).await;
    let mut f = found
        .into_iter()
        .find(|f| f.id == id)
        .ok_or((404, format!("\"{id}\" isn't found on this server right now")))?;
    if let Some((name, ports)) = f.docker.clone() {
        let providers = state.store.providers().await.map_err(|e| (500, e.to_string()))?;
        if let Some(p) = providers.iter().find(|p| is_container(&p.base_url, &name)) {
            return Ok(json!({"provider": p.name, "updated": false}));
        }
        let (base, models) = reach_docker(state, &name, &ports, key).await?;
        f.base = base;
        f.models = models;
        f.token = key.map(str::to_string);
    }
    if let Some(e) = &f.error {
        return Err((409, e.clone()));
    }
    let providers = state.store.providers().await.map_err(|e| (500, e.to_string()))?;
    if let Some(p) = providers.iter().find(|p| p.base_url.trim_end_matches('/') == f.base) {
        let mut models = p.models.clone();
        models.extend(f.models.iter().filter(|m| !p.models.contains(m)).cloned());
        let patch = ProviderPatch {
            models: Some(models),
            ..Default::default()
        };
        state.store.update_provider(p.id, patch).await.map_err(|e| (500, e.to_string()))?;
        return Ok(json!({"provider": p.name, "updated": true}));
    }
    let stem = f.id.strip_prefix("docker:").unwrap_or(&f.id).to_string();
    let mut name = stem.clone();
    let mut n = 2;
    while providers.iter().any(|p| p.name == name) {
        name = format!("{stem}-{n}");
        n += 1;
    }
    let created = state
        .store
        .create_provider(NewProvider {
            name,
            kind: ApiKind::Openai,
            base_url: f.base.clone(),
            api_key: f.token.clone(),
            models: f.models.clone(),
            // A subscription is for the owner only.
            personal: f.id == "subscriptions",
        })
        .await
        .map_err(|e| (500, e.to_string()))?;
    state
        .store
        .audit(
            "provider.create",
            json!({"id": created.id, "name": created.name, "from": "discover"}),
        )
        .await
        .map_err(|e| (500, e.to_string()))?;
    Ok(json!({"provider": created.name, "updated": false}))
}

/// Models the runner listed before, so a model the owner removed by hand
/// isn't added back.
const SEEN: &str = "subscription_models_seen";

/// New models of the AI subscriptions (a CLI update brings a new GPT, say)
/// are added to the subscriptions provider by themselves. Only models the
/// runner never listed before; nothing is changed or removed. Returns them.
pub async fn add_new_subscription_models(state: &AppState) -> Vec<String> {
    let n = state.neighbours.clone();
    let Some(f) = runner_found(state, &n).await else { return vec![] };
    if f.error.is_some() || f.models.is_empty() {
        return vec![];
    }
    let Ok(providers) = state.store.providers().await else {
        return vec![];
    };
    let Some(p) = providers.iter().find(|p| p.base_url.trim_end_matches('/') == f.base) else {
        return vec![];
    };
    // The first time, what the provider has stands for what was seen.
    let mut seen: Vec<String> = match state.store.setting(SEEN).await {
        Ok(Some(v)) => serde_json::from_value(v).unwrap_or_default(),
        Ok(None) => p.models.clone(),
        Err(_) => return vec![],
    };
    let new: Vec<String> = f
        .models
        .iter()
        .filter(|m| !seen.contains(m) && !p.models.contains(m))
        .cloned()
        .collect();
    if !new.is_empty() {
        let mut models = p.models.clone();
        models.extend(new.iter().cloned());
        let patch = ProviderPatch {
            models: Some(models),
            ..Default::default()
        };
        if let Err(e) = state.store.update_provider(p.id, patch).await {
            tracing::warn!(error = %e, "couldn't add the new subscription models");
            return vec![];
        }
        let _ = state
            .store
            .audit("provider.models_added", json!({"provider": p.name, "models": new}))
            .await;
        tracing::info!(provider = %p.name, models = ?new, "added new subscription models");
    }
    let before = seen.len();
    seen.extend(f.models.iter().filter(|m| !seen.contains(m)).cloned().collect::<Vec<_>>());
    if seen.len() != before || !new.is_empty() {
        let _ = state.store.put_setting(SEEN, json!(seen)).await;
    }
    new
}

/// Providers that are containers on this machine (base address like
/// `http://venice-web:8080`) stop resolving when Hydrai is recreated. Ask the
/// Docker helper to put Hydrai back on their network. Cheap: only a DNS lookup
/// per provider unless one is missing.
pub async fn keep_docker_providers(state: &AppState) {
    let Ok(providers) = state.store.providers().await else { return };
    for p in providers {
        let Ok(url) = reqwest::Url::parse(&p.base_url) else { continue };
        let Some(host) = url.host_str() else { continue };
        if host.contains('.') || host.contains(':') || matches!(host, "localhost" | "runner" | "docker-helper") {
            continue;
        }
        let port = url.port_or_known_default().unwrap_or(80);
        if tokio::net::lookup_host((host, port)).await.is_ok() {
            continue;
        }
        let r = crate::connect::helper(
            state,
            reqwest::Method::POST,
            "/join",
            Some(json!({"container": host})),
            Duration::from_secs(30),
        )
        .await;
        match r {
            Ok(_) => tracing::info!(provider = %p.name, "joined its network again"),
            Err(e) => tracing::debug!(provider = %p.name, error = %e, "couldn't join its network"),
        }
    }
}

/// Put Hydrai on a model server's network and find the port that lists
/// models. A server that wants a key answers 401: the caller asks for one.
async fn reach_docker(state: &AppState, name: &str, ports: &[u64], key: Option<&str>) -> Result<(String, Vec<String>), (u16, String)> {
    crate::connect::helper(
        state,
        reqwest::Method::POST,
        "/join",
        Some(json!({"container": name})),
        Duration::from_secs(30),
    )
    .await
    .map_err(|e| (502, e))?;
    let mut tries: Vec<u64> = ports.to_vec();
    if tries.is_empty() {
        tries = vec![80, 8000, 8080, 11434, 4000, 3000];
    }
    let mut locked = false;
    // A freshly joined network can take a moment to find the name.
    for round in 0..4 {
        for port in &tries {
            let base = format!("http://{name}:{port}/v1");
            let mut rb = state.http.get(format!("{base}/models")).timeout(Duration::from_secs(4));
            if let Some(k) = key.filter(|k| !k.trim().is_empty()) {
                rb = rb.bearer_auth(k.trim());
            }
            let Ok(r) = rb.send().await else { continue };
            let status = r.status().as_u16();
            if status == 401 || status == 403 {
                locked = true;
                continue;
            }
            if r.status().is_success() {
                if let Ok(v) = r.json::<Value>().await {
                    let mut models = model_ids(&v);
                    models.truncate(200);
                    return Ok((base, models));
                }
            }
        }
        if locked {
            break;
        }
        if round < 3 {
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
    }
    if locked {
        let why = if key.is_some() {
            "That key wasn't accepted"
        } else {
            "It needs a key"
        };
        return Err((401, format!("{why}: {name} only answers with its key.")));
    }
    Err((
        502,
        format!(
            "{name} didn't list any models on {}",
            tries.iter().map(u64::to_string).collect::<Vec<_>>().join(", ")
        ),
    ))
}

/// POST /api/v1/discover/subscriptions/signin/{cli} (start) and
/// .../signin/{cli}/code (Claude's or Gemini's code): passed to the runner with its token,
/// which never leaves Hydrai.
pub async fn sign_in(state: &AppState, cli: &str, code: Option<&str>) -> Result<Value, (u16, String)> {
    if !matches!(cli, "claude" | "codex" | "gemini") {
        return Err((400, "only Claude Code, Codex and Gemini sign in from here".into()));
    }
    let (url, token) = state
        .neighbours
        .runner
        .clone()
        .ok_or((404, "subscriptions are off on this Hydrai".to_string()))?;
    let (path, body) = match code {
        None => (format!("{url}/login/{cli}"), json!({})),
        Some(c) => (format!("{url}/login/{cli}/code"), json!({"code": c})),
    };
    let r = state
        .http
        .post(path)
        .bearer_auth(token)
        .json(&body)
        .timeout(Duration::from_secs(70))
        .send()
        .await
        .map_err(|_| (502, "the runner isn't reachable".to_string()))?;
    let ok = r.status().is_success();
    let v: Value = r.json().await.unwrap_or_default();
    if ok {
        Ok(v)
    } else {
        Err((502, v["error"]["message"].as_str().unwrap_or("the runner refused").to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_servers_from_the_environment() {
        let c = extra(" venice-web=http://venice-web:3456/v1/ , bad id=http://x, nourl=ftp://y, =http://z ");
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].id.as_str(), c[0].base.as_str()), ("venice-web", "http://venice-web:3456/v1"));
        assert!(extra("").is_empty());
    }
}
