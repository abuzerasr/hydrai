//! `hydrai docker-helper`: lets the dashboard connect agents that run in
//! Docker on the same machine, so nobody edits networks or config files.
//!
//! It is the only part of Hydrai that sees the Docker socket, and it does a
//! few narrow things for Hydrai (behind a token, on Hydrai's internal network):
//!
//! - list the other containers, so the dashboard can show "Found on this server"
//! - put Hydrai's own container on an agent's network (as `hydrai`), and keep
//!   it there when Hydrai is recreated
//! - add Hydrai to a nanobot's config.json (with a backup), or take it out
//! - restart a container the person picked, so it reads its new settings
//! - test a change in a closed, throwaway box (see `test_box.rs`)
//!
//! Containers of Hydrai's own install are never touched.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A network every container can join when the agent has none of its own.
pub const LINK_NETWORK: &str = "hydrai-link";
const KEEP_EVERY: Duration = Duration::from_secs(30);

/// How to reach Docker: its socket, or (for tests) an HTTP address.
#[derive(Clone, Debug)]
pub enum Docker {
    Socket(PathBuf),
    Http(String),
}

impl Docker {
    pub fn from_env() -> Docker {
        match std::env::var("DOCKER_HOST").ok().filter(|v| !v.is_empty()) {
            Some(h) if h.starts_with("http://") => Docker::Http(h.trim_end_matches('/').to_string()),
            Some(h) if h.starts_with("tcp://") => Docker::Http(format!("http://{}", h.trim_start_matches("tcp://").trim_end_matches('/'))),
            Some(h) => Docker::Socket(PathBuf::from(h.trim_start_matches("unix://"))),
            None => Docker::Socket(PathBuf::from("/var/run/docker.sock")),
        }
    }

    /// One call to the Docker API: status and body bytes.
    pub async fn call(&self, method: &str, path: &str, ctype: &str, body: Vec<u8>) -> Result<(u16, Vec<u8>)> {
        self.call_for(method, path, ctype, body, Duration::from_secs(60)).await
    }

    /// The same, for calls that may take longer.
    pub async fn call_for(&self, method: &str, path: &str, ctype: &str, body: Vec<u8>, wait: Duration) -> Result<(u16, Vec<u8>)> {
        match self {
            Docker::Http(base) => {
                let client = reqwest::Client::new();
                let m = reqwest::Method::from_bytes(method.as_bytes())?;
                let r = client
                    .request(m, format!("{base}{path}"))
                    .header("content-type", ctype)
                    .body(body)
                    .timeout(wait)
                    .send()
                    .await?;
                Ok((r.status().as_u16(), r.bytes().await?.to_vec()))
            }
            Docker::Socket(sock) => {
                let mut s = tokio::time::timeout(Duration::from_secs(5), tokio::net::UnixStream::connect(sock))
                    .await
                    .map_err(|_| anyhow!("Docker didn't answer"))?
                    .with_context(|| format!("can't open the Docker socket {}", sock.display()))?;
                let head = format!(
                    "{method} {path} HTTP/1.0\r\nHost: docker\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                s.write_all(head.as_bytes()).await?;
                s.write_all(&body).await?;
                let mut raw = Vec::new();
                tokio::time::timeout(wait, s.read_to_end(&mut raw))
                    .await
                    .map_err(|_| anyhow!("Docker took too long"))??;
                parse_http(&raw)
            }
        }
    }

    pub(crate) async fn json(&self, method: &str, path: &str, body: Option<Value>) -> Result<(u16, Value)> {
        let bytes = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        let (status, out) = self.call(method, path, "application/json", bytes).await?;
        let v = serde_json::from_slice(&out).unwrap_or_else(|_| json!({"message": String::from_utf8_lossy(&out).trim()}));
        Ok((status, v))
    }

    pub(crate) async fn ok_json(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let (status, v) = self.json(method, path, body).await?;
        if status >= 300 {
            bail!("Docker said: {}", v["message"].as_str().unwrap_or("error"));
        }
        Ok(v)
    }
}

/// Status and body of an HTTP/1.x answer (chunked or not).
fn parse_http(raw: &[u8]) -> Result<(u16, Vec<u8>)> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("odd answer from Docker"))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("odd answer from Docker"))?;
    let mut body = raw[split + 4..].to_vec();
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        body = dechunk(&body);
    }
    Ok((status, body))
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(eol) = b.windows(2).position(|w| w == b"\r\n") {
        let size = usize::from_str_radix(String::from_utf8_lossy(&b[..eol]).split(';').next().unwrap_or("").trim(), 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        let start = eol + 2;
        let end = (start + size).min(b.len());
        out.extend_from_slice(&b[start..end]);
        b = &b[(end + 2).min(b.len())..];
    }
    out
}

/// The kind of agent a container runs, from its image and command.
pub fn agent_kind(image: &str, command: &str, name: &str) -> &'static str {
    let all = format!("{image} {command} {name}").to_ascii_lowercase();
    if all.contains("nanobot") {
        "nanobot"
    } else if all.contains("hermes") {
        "hermes"
    } else if all.contains("openclaw") {
        "openclaw"
    } else {
        "other"
    }
}

/// Words in an image or name that mean "this serves AI models".
const MODEL_SERVERS: &[&str] = &[
    "ollama",
    "vllm",
    "litellm",
    "localai",
    "local-ai",
    "llama.cpp",
    "llamacpp",
    "llama-server",
    "lmstudio",
    "venice",
    "text-generation",
    "sglang",
    "one-api",
    "new-api",
    "openai-proxy",
    "ai-gateway",
    "koboldcpp",
    "tabbyapi",
    "aphrodite",
    "xinference",
];

/// What a container is: an agent (nanobot, hermes, openclaw), a model
/// server ("models") or something else ("other").
pub fn container_kind(image: &str, command: &str, name: &str) -> &'static str {
    match agent_kind(image, command, name) {
        "other" => {
            let all = format!("{image} {name}").to_ascii_lowercase();
            if MODEL_SERVERS.iter().any(|w| all.contains(w)) {
                "models"
            } else {
                "other"
            }
        }
        k => k,
    }
}

/// The TCP ports a container listens on, lowest first.
fn ports(c: &Value) -> Vec<u64> {
    let mut v: Vec<u64> = c["Ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["Type"].as_str().map_or(true, |t| t == "tcp"))
        .filter_map(|p| p["PrivatePort"].as_u64())
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Networks a container can find others on by name (not the default bridge).
fn named_networks(c: &Value) -> Vec<String> {
    let mut v: Vec<String> = c["NetworkSettings"]["Networks"]
        .as_object()
        .map(|m| {
            m.keys()
                .filter(|n| !matches!(n.as_str(), "bridge" | "host" | "none"))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn container_name(c: &Value) -> String {
    c["Names"][0].as_str().unwrap_or("").trim_start_matches('/').to_string()
}

fn label<'a>(c: &'a Value, k: &str) -> Option<&'a str> {
    c["Labels"][k].as_str().or_else(|| c["Config"]["Labels"][k].as_str())
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 128 && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// The network to join for an agent: one named after it, else its first one.
pub fn pick_network(agent: &str, networks: &[String]) -> Option<String> {
    // "venice-web" matches "ai-veniceweb-a1b2c3_default" too.
    let plain = |s: &str| s.to_ascii_lowercase().replace(['-', '_', '.'], "");
    let a = plain(agent);
    networks.iter().find(|n| plain(n).contains(&a)).or(networks.first()).cloned()
}

// ---------- config.json inside a container (Docker hands files over as tar) ----------

/// The first file in a tar: its bytes and owner/mode, to write it back the same way.
#[derive(Debug, Clone, PartialEq)]
pub struct TarFile {
    pub data: Vec<u8>,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

fn octal(field: &[u8]) -> u64 {
    let s = String::from_utf8_lossy(field);
    u64::from_str_radix(s.trim_matches(|c: char| c == '\0' || c == ' '), 8).unwrap_or(0)
}

pub fn untar_one(tar: &[u8]) -> Result<TarFile> {
    if tar.len() < 512 {
        bail!("empty file listing from Docker");
    }
    let h = &tar[..512];
    let size = octal(&h[124..136]) as usize;
    if tar.len() < 512 + size {
        bail!("cut-off file from Docker");
    }
    Ok(TarFile {
        data: tar[512..512 + size].to_vec(),
        mode: octal(&h[100..108]) as u32,
        uid: octal(&h[108..116]) as u32,
        gid: octal(&h[116..124]) as u32,
    })
}

/// A tar of plain files (name, content, like), for Docker to unpack in one go.
pub fn tar_files(files: &[(&str, &[u8], &TarFile)]) -> Vec<u8> {
    let mut out = Vec::new();
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    for (name, data, like) in files {
        let mut h = [0u8; 512];
        let put = |h: &mut [u8; 512], at: usize, len: usize, v: &[u8]| h[at..at + v.len().min(len)].copy_from_slice(&v[..v.len().min(len)]);
        put(&mut h, 0, 100, name.as_bytes());
        put(&mut h, 100, 8, format!("{:07o}\0", like.mode & 0o7777).as_bytes());
        put(&mut h, 108, 8, format!("{:07o}\0", like.uid).as_bytes());
        put(&mut h, 116, 8, format!("{:07o}\0", like.gid).as_bytes());
        put(&mut h, 124, 12, format!("{:011o}\0", data.len()).as_bytes());
        put(&mut h, 136, 12, format!("{now:011o}\0").as_bytes());
        h[156] = b'0';
        put(&mut h, 257, 6, b"ustar\0");
        put(&mut h, 263, 2, b"00");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|b| *b as u32).sum();
        put(&mut h, 148, 8, format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

fn has_hydrai(config: &[u8]) -> bool {
    serde_json::from_slice::<Value>(config).is_ok_and(|v| v["tools"]["mcpServers"].get("hydrai").is_some())
}

/// nanobot's config with Hydrai added (or taken out, with `url` None).
pub fn nanobot_config(old: &[u8], url: Option<(&str, &str)>) -> Result<Vec<u8>> {
    let mut cfg: Value = serde_json::from_slice(old).context("its config.json isn't valid JSON")?;
    let root = cfg.as_object_mut().ok_or_else(|| anyhow!("its config.json isn't a JSON object"))?;
    let tools = root.entry("tools").or_insert_with(|| json!({}));
    let tools = tools
        .as_object_mut()
        .ok_or_else(|| anyhow!("\"tools\" in its config.json isn't an object"))?;
    let servers = tools.entry("mcpServers").or_insert_with(|| json!({}));
    let servers = servers
        .as_object_mut()
        .ok_or_else(|| anyhow!("\"mcpServers\" in its config.json isn't an object"))?;
    match url {
        Some((url, key)) => {
            servers.insert(
                "hydrai".into(),
                json!({"type": "streamableHttp", "url": url, "headers": {"Authorization": format!("Bearer {key}")}, "tool_timeout": 300}),
            );
        }
        None => {
            servers.remove("hydrai");
        }
    }
    let mut out = serde_json::to_vec_pretty(&cfg)?;
    out.push(b'\n');
    Ok(out)
}

// ---------- the helper itself ----------

#[derive(Clone, Default, Serialize, Deserialize, Debug, PartialEq)]
struct Link {
    network: String,
    /// Set when the agent was put on Hydrai's link network too.
    #[serde(default)]
    agent: Option<String>,
}

#[derive(Clone)]
struct Helper {
    docker: Docker,
    token: Arc<String>,
    /// Hydrai's own compose project: its containers are never touched.
    project: Arc<String>,
    /// Where joined networks are remembered, to join again after a restart.
    file: Option<PathBuf>,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl Helper {
    fn links(&self) -> Vec<Link> {
        self.file
            .as_ref()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn remember(&self, link: Link) {
        let Some(f) = &self.file else { return };
        let mut all = self.links();
        if !all.contains(&link) {
            all.push(link);
            if let Err(e) = std::fs::write(f, serde_json::to_vec_pretty(&all).unwrap_or_default()) {
                tracing::warn!(error = %e, "couldn't remember the network");
            }
        }
    }

    async fn containers(&self) -> Result<Vec<Value>> {
        let v = self.docker.ok_json("GET", "/containers/json?all=1", None).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    /// Hydrai's own app container (service "hydrai" in our project).
    async fn hydrai(&self, all: &[Value]) -> Result<Value> {
        all.iter()
            .find(|c| {
                label(c, "com.docker.compose.project") == Some(self.project.as_str())
                    && label(c, "com.docker.compose.service") == Some("hydrai")
            })
            .cloned()
            .ok_or_else(|| anyhow!("Hydrai's own container wasn't found"))
    }

    fn ours(&self, c: &Value) -> bool {
        label(c, "com.docker.compose.project") == Some(self.project.as_str())
    }

    async fn find(&self, name: &str) -> Result<Value> {
        if !valid_name(name) {
            bail!("that isn't a container name");
        }
        let all = self.containers().await?;
        let c = all
            .iter()
            .find(|c| container_name(c) == name)
            .cloned()
            .ok_or_else(|| anyhow!("no container named {name}"))?;
        if self.ours(&c) {
            bail!("{name} is part of Hydrai itself");
        }
        Ok(c)
    }

    async fn connect(&self, network: &str, container: &str, alias: &str) -> Result<()> {
        let (status, v) = self
            .docker
            .json(
                "POST",
                &format!("/networks/{network}/connect"),
                Some(json!({"Container": container, "EndpointConfig": {"Aliases": [alias]}})),
            )
            .await?;
        let msg = v["message"].as_str().unwrap_or("");
        if status < 300 || msg.contains("already") {
            Ok(())
        } else {
            bail!("couldn't join {network}: {msg}")
        }
    }

    /// Hydrai on the agent's network (or both on the link network). Returns the network.
    async fn join(&self, name: &str) -> Result<String> {
        let _g = self.lock.lock().await;
        let agent = self.find(name).await?;
        let all = self.containers().await?;
        let me = self.hydrai(&all).await?;
        let mine = named_networks(&me);
        let theirs = named_networks(&agent);
        if let Some(shared) = theirs.iter().find(|n| mine.contains(n)) {
            // Already together; make sure the "hydrai" name works there too.
            self.connect(shared, me["Id"].as_str().unwrap_or(""), "hydrai").await.ok();
            // Remember it too: a recreated Hydrai must join this network again.
            if !is_own_network(shared, &self.project) {
                self.remember(Link {
                    network: shared.clone(),
                    agent: None,
                });
            }
            return Ok(shared.clone());
        }
        let link = match pick_network(name, &theirs) {
            Some(net) => {
                self.connect(&net, me["Id"].as_str().unwrap_or(""), "hydrai").await?;
                Link { network: net, agent: None }
            }
            None => {
                let (s, _) = self.docker.json("GET", &format!("/networks/{LINK_NETWORK}"), None).await?;
                if s == 404 {
                    self.docker
                        .ok_json("POST", "/networks/create", Some(json!({"Name": LINK_NETWORK, "Driver": "bridge"})))
                        .await?;
                }
                self.connect(LINK_NETWORK, agent["Id"].as_str().unwrap_or(""), name).await?;
                self.connect(LINK_NETWORK, me["Id"].as_str().unwrap_or(""), "hydrai").await?;
                Link {
                    network: LINK_NETWORK.into(),
                    agent: Some(name.into()),
                }
            }
        };
        let net = link.network.clone();
        self.remember(link);
        Ok(net)
    }

    /// Join remembered networks again (Hydrai or the agent may have been recreated).
    async fn keep(&self) {
        let links = self.links();
        if links.is_empty() {
            return;
        }
        let _g = self.lock.lock().await;
        let Ok(all) = self.containers().await else { return };
        let Ok(me) = self.hydrai(&all).await else { return };
        let mine = named_networks(&me);
        for l in links {
            if !mine.contains(&l.network) {
                match self.connect(&l.network, me["Id"].as_str().unwrap_or(""), "hydrai").await {
                    Ok(()) => tracing::info!(network = %l.network, "joined again"),
                    Err(e) => tracing::debug!(error = %e, "couldn't join again"),
                }
            }
            if let Some(a) = &l.agent {
                if let Some(c) = all.iter().find(|c| &container_name(c) == a) {
                    if !named_networks(c).contains(&l.network) {
                        self.connect(&l.network, c["Id"].as_str().unwrap_or(""), a).await.ok();
                    }
                }
            }
        }
    }

    /// Where a nanobot keeps its config.json, inside its container.
    async fn nanobot_path(&self, id: &str) -> Result<String> {
        let c = self.docker.ok_json("GET", &format!("/containers/{id}/json"), None).await?;
        let mounted = c["Mounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["Destination"].as_str())
            .find(|d| d.trim_end_matches('/').ends_with("/.nanobot"))
            .map(|d| d.trim_end_matches('/').to_string());
        let home = c["Config"]["Env"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| e.as_str()?.strip_prefix("HOME="))
            .next()
            .map(|h| format!("{}/.nanobot", h.trim_end_matches('/')));
        let dir = mounted.or(home).unwrap_or_else(|| "/root/.nanobot".into());
        Ok(format!("{dir}/config.json"))
    }

    async fn read_file(&self, id: &str, path: &str) -> Result<TarFile> {
        let (status, tar) = self
            .docker
            .call(
                "GET",
                &format!("/containers/{id}/archive?path={}", enc(path)),
                "application/json",
                vec![],
            )
            .await?;
        if status == 404 {
            bail!("its settings file {path} wasn't found");
        }
        if status >= 300 {
            bail!("couldn't read {path} (Docker answered {status})");
        }
        untar_one(&tar)
    }

    /// Add Hydrai to (or take it out of) a nanobot's config.json. A copy of the
    /// file as it was is kept next to it.
    async fn configure(&self, name: &str, add: Option<(&str, &str)>) -> Result<String> {
        let c = self.find(name).await?;
        let kind = agent_kind(c["Image"].as_str().unwrap_or(""), c["Command"].as_str().unwrap_or(""), name);
        if kind != "nanobot" {
            bail!("Hydrai can only change a nanobot's settings by itself");
        }
        let id = c["Id"].as_str().unwrap_or("").to_string();
        let path = self.nanobot_path(&id).await?;
        let file = self.read_file(&id, &path).await?;
        let new = nanobot_config(&file.data, add)?;
        let (dir, base) = path.rsplit_once('/').ok_or_else(|| anyhow!("odd path {path}"))?;
        // The backup is the file as it was before Hydrai was ever in it.
        let backup = format!("{base}.bak-hydrai");
        let tar = if has_hydrai(&file.data) {
            tar_files(&[(base, &new, &file)])
        } else {
            tar_files(&[(&backup, &file.data, &file), (base, &new, &file)])
        };
        let (status, out) = self
            .docker
            .call(
                "PUT",
                &format!("/containers/{id}/archive?path={}", enc(dir)),
                "application/x-tar",
                tar,
            )
            .await?;
        if status >= 300 {
            bail!("couldn't save its settings: {}", String::from_utf8_lossy(&out).trim());
        }
        Ok(path)
    }

    async fn restart(&self, name: &str) -> Result<()> {
        let c = self.find(name).await?;
        self.docker
            .ok_json(
                "POST",
                &format!("/containers/{}/restart?t=10", c["Id"].as_str().unwrap_or("")),
                None,
            )
            .await
            .map(|_| ())
    }

    /// The other containers, as the dashboard shows them.
    async fn list(&self) -> Result<Value> {
        let all = self.containers().await?;
        let mine = self.hydrai(&all).await.map(|c| named_networks(&c)).unwrap_or_default();
        let out: Vec<Value> = all
            .iter()
            .filter(|c| !self.ours(c) && !crate::test_box::is_box(c))
            .map(|c| {
                let name = container_name(c);
                let image = c["Image"].as_str().unwrap_or("");
                let command = c["Command"].as_str().unwrap_or("");
                let nets = named_networks(c);
                json!({
                    "name": name,
                    "image": image,
                    "kind": container_kind(image, command, &name),
                    "ports": ports(c),
                    "running": c["State"].as_str() == Some("running"),
                    "reachable": nets.iter().any(|n| mine.contains(n)),
                    "project": label(c, "com.docker.compose.project"),
                })
            })
            .collect();
        Ok(json!({"containers": out}))
    }
}

pub(crate) fn enc(p: &str) -> String {
    p.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'.' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn authed(h: &Helper, headers: &HeaderMap) -> bool {
    let got = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    use subtle::ConstantTimeEq;
    !h.token.is_empty() && got.as_bytes().ct_eq(h.token.as_bytes()).into()
}

fn answer(r: Result<Value>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

#[derive(Deserialize)]
struct Pick {
    container: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    key: Option<String>,
}

async fn h_list(State(h): State<Helper>, headers: HeaderMap) -> Response {
    if !authed(&h, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    answer(h.list().await)
}

async fn h_join(State(h): State<Helper>, headers: HeaderMap, Json(p): Json<Pick>) -> Response {
    if !authed(&h, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    answer(h.join(&p.container).await.map(|n| json!({"network": n})))
}

async fn h_configure(State(h): State<Helper>, headers: HeaderMap, Json(p): Json<Pick>) -> Response {
    if !authed(&h, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let add = match (&p.url, &p.key) {
        (Some(u), Some(k)) => Some((u.as_str(), k.as_str())),
        _ => None,
    };
    answer(h.configure(&p.container, add).await.map(|path| json!({"path": path})))
}

async fn h_restart(State(h): State<Helper>, headers: HeaderMap, Json(p): Json<Pick>) -> Response {
    if !authed(&h, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    answer(h.restart(&p.container).await.map(|_| json!({"restarted": true})))
}

/// Test files in a closed box: the job is in the `x-hydrai-box` header, the files are the body.
async fn h_box(State(h): State<Helper>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    if !authed(&h, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    use base64::Engine;
    let job = headers
        .get("x-hydrai-box")
        .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v.as_bytes()).ok())
        .and_then(|b| serde_json::from_slice::<crate::test_box::Job>(&b).ok());
    let Some(job) = job else {
        return answer(Err(anyhow!("no job for the box")));
    };
    // Its own task: the box is always cleaned up, also when Hydrai stops listening.
    let docker = h.docker.clone();
    let done = tokio::spawn(async move { crate::test_box::run(&docker, &job, body.to_vec()).await });
    answer(done.await.unwrap_or_else(|_| Err(anyhow!("the box broke"))))
}

/// The helper's own routes, for `serve` and for tests.
pub async fn router(docker: Docker, token: String, project: Option<String>, file: Option<PathBuf>) -> Result<Router> {
    let project = match project {
        Some(p) => p,
        None => {
            // Our own container tells us which compose project we belong to.
            let me = std::env::var("HOSTNAME").unwrap_or_default();
            let c = docker
                .ok_json("GET", &format!("/containers/{me}/json"), None)
                .await
                .context("couldn't look at my own container")?;
            label(&c, "com.docker.compose.project")
                .ok_or_else(|| anyhow!("not started by Docker Compose"))?
                .to_string()
        }
    };
    let h = Helper {
        docker,
        token: Arc::new(token),
        project: Arc::new(project),
        file,
        lock: Arc::default(),
    };
    crate::test_box::clean(&h.docker).await;
    let keeper = h.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(KEEP_EVERY);
        loop {
            tick.tick().await;
            keeper.keep().await;
        }
    });
    Ok(Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/containers", get(h_list))
        .route("/join", post(h_join))
        .route("/configure", post(h_configure))
        .route("/restart", post(h_restart))
        .route(
            "/box",
            post(h_box).layer(axum::extract::DefaultBodyLimit::max(crate::test_box::MAX_TAR)),
        )
        .with_state(h))
}

pub async fn serve() -> Result<()> {
    let token = std::env::var("HYDRAI_HELPER_TOKEN").unwrap_or_default();
    if token.len() < 16 {
        bail!("HYDRAI_HELPER_TOKEN must be set (16+ characters)");
    }
    let dir = PathBuf::from(std::env::var("HYDRAI_HELPER_DATA").unwrap_or_else(|_| "/data".into()));
    std::fs::create_dir_all(&dir).ok();
    let app = router(
        Docker::from_env(),
        token,
        std::env::var("HYDRAI_PROJECT").ok().filter(|p| !p.is_empty()),
        Some(dir.join("links.json")),
    )
    .await?;
    let listener = tokio::net::TcpListener::bind("0.0.0.0:7735").await?;
    tracing::info!("docker helper is listening on :7735");
    axum::serve(listener, app).await?;
    Ok(())
}

/// What Hydrai needs to talk to the helper.
#[derive(Clone, Debug)]
pub struct HelperLink {
    pub url: String,
    pub token: String,
}

impl HelperLink {
    pub fn from_env() -> Option<HelperLink> {
        let token = std::env::var("HYDRAI_HELPER_TOKEN").ok().filter(|t| t.len() >= 16)?;
        let url = std::env::var("HYDRAI_HELPER_URL")
            .ok()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| "http://docker-helper:7735".into());
        Some(HelperLink {
            url: url.trim_end_matches('/').to_string(),
            token,
        })
    }
}

/// Hydrai's own compose networks (and Docker's defaults) are joined by compose itself.
fn is_own_network(net: &str, project: &str) -> bool {
    matches!(net, "bridge" | "host" | "none") || (!project.is_empty() && net.starts_with(&format!("{project}_")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_agents_by_image_command_or_name() {
        assert_eq!(
            agent_kind("b5a61b538b3a", "sh -c 'python /opt/x.py; exec nanobot gateway'", "matrix"),
            "nanobot"
        );
        assert_eq!(agent_kind("nousresearch/hermes-agent:latest", "", "x"), "hermes");
        assert_eq!(agent_kind("ghcr.io/openclaw/openclaw", "", "gw"), "openclaw");
        assert_eq!(agent_kind("postgres:16", "docker-entrypoint.sh", "db"), "other");
        assert_eq!(
            container_kind("ai-veniceweb-a1b2c3-venice-web", "node gate.js", "venice-web"),
            "models"
        );
        assert_eq!(container_kind("ollama/ollama", "", "ollama"), "models");
        assert_eq!(container_kind("matrix-nanobot:0.4.2", "", "matrix"), "nanobot");
        assert_eq!(container_kind("postgres:16", "", "db"), "other");
        let c = json!({"Ports": [{"PrivatePort": 3456, "Type": "tcp"}, {"PrivatePort": 53, "Type": "udp"}, {"PrivatePort": 3456, "Type": "tcp"}, {"PrivatePort": 80}]});
        assert_eq!(ports(&c), vec![80, 3456]);
    }

    #[test]
    fn picks_the_agents_own_network() {
        let nets = vec!["ai_default".to_string(), "matrix-net".to_string()];
        assert_eq!(pick_network("matrix", &nets).as_deref(), Some("matrix-net"));
        assert_eq!(pick_network("other", &nets).as_deref(), Some("ai_default"));
        assert_eq!(pick_network("x", &[]), None);
        let v = vec!["ai-veniceweb-a1b2c3_default".to_string(), "matrix-net".to_string()];
        assert_eq!(pick_network("venice-web", &v).as_deref(), Some("ai-veniceweb-a1b2c3_default"));
        let c = json!({"NetworkSettings": {"Networks": {"bridge": {}, "b": {}, "a": {}}}});
        assert_eq!(named_networks(&c), vec!["a", "b"]);
    }

    #[test]
    fn tar_round_trip_keeps_owner_and_mode() {
        let like = TarFile {
            data: vec![],
            mode: 0o600,
            uid: 10002,
            gid: 10002,
        };
        let tar = tar_files(&[("config.json", b"{\"a\":1}\n", &like)]);
        assert_eq!(tar.len() % 512, 0);
        let back = untar_one(&tar).unwrap();
        assert_eq!(back.data, b"{\"a\":1}\n");
        assert_eq!((back.mode, back.uid, back.gid), (0o600, 10002, 10002));
        // The header checksum is what tar readers check first.
        let sum: u32 = tar[..512]
            .iter()
            .enumerate()
            .map(|(i, b)| if (148..156).contains(&i) { 32 } else { *b as u32 })
            .sum();
        assert_eq!(octal(&tar[148..156]) as u32, sum);
    }

    #[test]
    fn adds_and_removes_hydrai_keeping_the_rest() {
        let old = br#"{"agents":{"x":1},"tools":{"mcpServers":{"fox":{"url":"http://fox/mcp"}},"web":{}}}"#;
        let added: Value = serde_json::from_slice(&nanobot_config(old, Some(("http://hydrai:7733/mcp", "hyd_k"))).unwrap()).unwrap();
        assert_eq!(added["tools"]["mcpServers"]["hydrai"]["url"], "http://hydrai:7733/mcp");
        assert_eq!(added["tools"]["mcpServers"]["hydrai"]["headers"]["Authorization"], "Bearer hyd_k");
        assert_eq!(added["tools"]["mcpServers"]["fox"]["url"], "http://fox/mcp");
        assert_eq!(added["agents"]["x"], 1);
        // Other keys keep their place in the file.
        let text = String::from_utf8(nanobot_config(old, Some(("u", "k"))).unwrap()).unwrap();
        assert!(text.find("\"agents\"").unwrap() < text.find("\"tools\"").unwrap());
        let removed: Value = serde_json::from_slice(&nanobot_config(&serde_json::to_vec(&added).unwrap(), None).unwrap()).unwrap();
        assert!(removed["tools"]["mcpServers"].get("hydrai").is_none());
        assert!(nanobot_config(b"[1]", None).is_err());
        let empty: Value = serde_json::from_slice(&nanobot_config(b"{}", Some(("u", "k"))).unwrap()).unwrap();
        assert_eq!(empty["tools"]["mcpServers"]["hydrai"]["url"], "u");
    }

    #[test]
    fn reads_plain_and_chunked_answers() {
        let (s, b) = parse_http(b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n[1]").unwrap();
        assert_eq!((s, b.as_slice()), (200, b"[1]".as_slice()));
        let (s, b) = parse_http(b"HTTP/1.1 404 Not Found\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").unwrap();
        assert_eq!((s, b.as_slice()), (404, b"abcde".as_slice()));
    }
}
