//! "Connect an agent" end to end, against a fake Docker: the helper finds a
//! nanobot, puts Hydrai on its network, adds Hydrai to its config.json and
//! restarts it; the dashboard then sees the agent use its key. Disconnecting
//! undoes all of it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use hydrai::app::{router, AppState};
use hydrai::discover::Neighbours;
use hydrai::docker_helper::{self, tar_files, untar_one, Docker, HelperLink, TarFile};
use hydrai::limits::MemLimiter;
use hydrai::store::MemStore;

const ADMIN: &str = "admin-token-for-tests-0123456789";
const HELPER_TOKEN: &str = "helper-token-for-tests-0123456789";
const CONFIG: &str =
    r#"{"agents":{"defaults":{"model":"x"}},"tools":{"mcpServers":{"fox":{"type":"streamableHttp","url":"http://matrix-fox:8000/mcp"}}}}"#;

#[derive(Default)]
struct Fake {
    /// container id -> networks
    nets: HashMap<String, Vec<String>>,
    config: String,
    backup: Option<String>,
    owner: (u32, u32),
    restarts: u32,
    link_network: bool,
}

type S = Arc<Mutex<Fake>>;

fn container(id: &str, name: &str, image: &str, cmd: &str, project: &str, service: &str, nets: &[String]) -> Value {
    let n: serde_json::Map<String, Value> = nets.iter().map(|n| (n.clone(), json!({}))).collect();
    json!({"Id": id, "Names": [format!("/{name}")], "Image": image, "Command": cmd, "State": "running",
        "Labels": {"com.docker.compose.project": project, "com.docker.compose.service": service},
        "NetworkSettings": {"Networks": n}})
}

async fn list(State(s): State<S>) -> Json<Value> {
    let f = s.lock().unwrap();
    Json(json!([
        container("h1", "hy-hydrai-1", "hydrai", "hydrai", "hy", "hydrai", &f.nets["h1"]),
        container("h2", "hy-postgres-1", "postgres:16", "postgres", "hy", "postgres", &f.nets["h2"]),
        container(
            "m1",
            "matrix",
            "b5a61b538b3a",
            "sh -c 'python /opt/m.py; exec nanobot gateway'",
            "ai-matrix",
            "matrix",
            &f.nets["m1"]
        ),
        container("l1", "lonely", "nousresearch/hermes-agent", "hermes", "", "", &f.nets["l1"]),
    ]))
}

async fn connect(State(s): State<S>, Path(net): Path<String>, Json(b): Json<Value>) -> impl IntoResponse {
    let mut f = s.lock().unwrap();
    if net == docker_helper::LINK_NETWORK && !f.link_network {
        return (StatusCode::NOT_FOUND, Json(json!({"message": "network not found"})));
    }
    let id = b["Container"].as_str().unwrap().to_string();
    let list = f.nets.get_mut(&id).unwrap();
    if list.contains(&net) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"message": "endpoint with name x already exists in network"})),
        );
    }
    list.push(net);
    (StatusCode::OK, Json(json!({})))
}

async fn inspect(Path(id): Path<String>) -> Json<Value> {
    Json(
        json!({"Id": id, "Config": {"Env": ["PATH=/bin", "HOME=/home/matrix"], "Labels": {"com.docker.compose.project": "hy"}},
        "Mounts": [{"Source": "/var/lib/docker/volumes/matrix-data/_data", "Destination": "/home/matrix/.nanobot"}]}),
    )
}

async fn get_file(State(s): State<S>, Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let f = s.lock().unwrap();
    if q.get("path").map(String::as_str) != Some("/home/matrix/.nanobot/config.json") {
        return (StatusCode::NOT_FOUND, Vec::new());
    }
    let like = TarFile {
        data: vec![],
        mode: 0o600,
        uid: f.owner.0,
        gid: f.owner.1,
    };
    (StatusCode::OK, tar_files(&[("config.json", f.config.as_bytes(), &like)]))
}

async fn put_files(State(s): State<S>, Query(q): Query<HashMap<String, String>>, body: Bytes) -> StatusCode {
    assert_eq!(q.get("path").map(String::as_str), Some("/home/matrix/.nanobot"));
    let mut f = s.lock().unwrap();
    let mut rest = &body[..];
    while rest.len() >= 512 && rest[0] != 0 {
        let name = String::from_utf8_lossy(&rest[..100]).trim_end_matches('\0').to_string();
        let file = untar_one(rest).unwrap();
        assert_eq!(
            (file.uid, file.gid, file.mode),
            (f.owner.0, f.owner.1, 0o600),
            "owner and mode kept"
        );
        let text = String::from_utf8(file.data.clone()).unwrap();
        match name.as_str() {
            "config.json" => f.config = text,
            "config.json.bak-hydrai" => f.backup = Some(text),
            other => panic!("unexpected file {other}"),
        }
        rest = &rest[512 + file.data.len().div_ceil(512) * 512..];
    }
    StatusCode::OK
}

async fn fake_docker(s: S) -> String {
    let app = Router::new()
        .route("/containers/json", get(list))
        .route("/containers/{id}/json", get(inspect))
        .route("/containers/{id}/archive", get(get_file).put(put_files))
        .route(
            "/containers/{id}/restart",
            post(|State(s): State<S>| async move {
                s.lock().unwrap().restarts += 1;
                StatusCode::NO_CONTENT
            }),
        )
        .route("/networks/{net}/connect", post(connect))
        .route(
            "/networks/{net}",
            get(|State(s): State<S>, Path(n): Path<String>| async move {
                if n == docker_helper::LINK_NETWORK && s.lock().unwrap().link_network {
                    (StatusCode::OK, Json(json!({"Name": n})))
                } else {
                    (StatusCode::NOT_FOUND, Json(json!({"message": "no such network"})))
                }
            }),
        )
        .route(
            "/networks/create",
            post(|State(s): State<S>| async move {
                s.lock().unwrap().link_network = true;
                (StatusCode::CREATED, Json(json!({"Id": "n1"})))
            }),
        )
        .with_state(s);
    serve(app).await
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

struct Env {
    url: String,
    fake: S,
    http: reqwest::Client,
}

async fn env(with_helper: bool) -> Env {
    let fake: S = Arc::new(Mutex::new(Fake {
        nets: HashMap::from([
            ("h1".into(), vec!["hy_internal".into(), "hy_public".into()]),
            ("h2".into(), vec!["hy_internal".into()]),
            ("m1".into(), vec!["matrix-net".into()]),
            ("l1".into(), vec!["bridge".into()]),
        ]),
        config: CONFIG.into(),
        owner: (10002, 10002),
        ..Default::default()
    }));
    let docker = fake_docker(fake.clone()).await;
    let helper_app = docker_helper::router(Docker::Http(docker), HELPER_TOKEN.into(), Some("hy".into()), None)
        .await
        .unwrap();
    let helper = serve(helper_app).await;
    let mut state = AppState::new(Arc::new(MemStore::default()), Arc::new(MemLimiter::default()), ADMIN.into());
    state.neighbours = Arc::new(Neighbours {
        docker: with_helper.then(|| HelperLink {
            url: helper,
            token: HELPER_TOKEN.into(),
        }),
        ..Default::default()
    });
    let url = serve(router(state, 1024 * 1024)).await;
    Env {
        url,
        fake,
        http: reqwest::Client::new(),
    }
}

impl Env {
    async fn admin(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut r = self
            .http
            .request(method, format!("{}/api/v1{path}", self.url))
            .bearer_auth(ADMIN)
            .header("x-hydrai-request", "1");
        if let Some(b) = body {
            r = r.json(&b);
        }
        let r = r.send().await.unwrap();
        let s = r.status().as_u16();
        (s, r.json().await.unwrap_or(json!(null)))
    }

    async fn mcp(&self, key: &str) -> u16 {
        self.http
            .post(format!("{}/mcp", self.url))
            .bearer_auth(key)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }
}

#[tokio::test]
async fn finds_agents_in_docker_but_never_hydrai_itself() {
    let e = env(true).await;
    let (s, v) = e.admin(reqwest::Method::GET, "/connect", None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["docker"], true);
    let names: Vec<&str> = v["containers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["matrix", "lonely"]);
    assert_eq!(v["containers"][0]["kind"], "nanobot");
    assert_eq!(v["containers"][0]["reachable"], false);
    assert_eq!(v["containers"][1]["kind"], "hermes");
}

#[tokio::test]
async fn connecting_a_nanobot_needs_no_pasting_and_disconnecting_undoes_it() {
    let e = env(true).await;
    let (s, v) = e
        .admin(
            reqwest::Method::POST,
            "/connect",
            Some(json!({"kind": "nanobot", "container": "matrix"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["network"], "matrix-net");
    assert_eq!(v["configured"], true);
    assert_eq!(v["restarted"], true);
    assert_eq!(v["mcp_url"], "http://hydrai:7733/mcp");
    let key = v["key"].as_str().unwrap().to_string();
    {
        let f = e.fake.lock().unwrap();
        assert!(
            f.nets["h1"].contains(&"matrix-net".to_string()),
            "Hydrai joined the agent's network"
        );
        assert!(
            !f.nets["m1"].contains(&docker_helper::LINK_NETWORK.to_string()),
            "the agent itself is left alone"
        );
        let cfg: Value = serde_json::from_str(&f.config).unwrap();
        assert_eq!(cfg["tools"]["mcpServers"]["hydrai"]["url"], "http://hydrai:7733/mcp");
        assert_eq!(
            cfg["tools"]["mcpServers"]["hydrai"]["headers"]["Authorization"],
            format!("Bearer {key}")
        );
        assert_eq!(
            cfg["tools"]["mcpServers"]["fox"]["url"], "http://matrix-fox:8000/mcp",
            "other servers kept"
        );
        assert_eq!(f.backup.as_deref(), Some(CONFIG), "the old file is kept next to it");
        assert_eq!(f.restarts, 1);
    }

    // Not seen until the agent uses its key; then the dashboard knows.
    let (_, v) = e.admin(reqwest::Method::GET, "/connect?quick=1", None).await;
    assert_eq!(v["links"][0]["name"], "matrix");
    assert!(v["links"][0]["seen"].is_null());
    assert_eq!(e.mcp(&key).await, 200);
    let (_, v) = e.admin(reqwest::Method::GET, "/connect?quick=1", None).await;
    assert!(v["links"][0]["seen"].is_string(), "{v}");
    let (_, v) = e.admin(reqwest::Method::GET, "/connect", None).await;
    assert_eq!(v["containers"][0]["connected"], true);
    assert_eq!(v["containers"][0]["reachable"], true);

    // Connecting again replaces the key: the old one stops working.
    let (_, v2) = e
        .admin(
            reqwest::Method::POST,
            "/connect",
            Some(json!({"kind": "nanobot", "container": "matrix"})),
        )
        .await;
    let key2 = v2["key"].as_str().unwrap().to_string();
    assert_eq!(
        e.fake.lock().unwrap().backup.as_deref(),
        Some(CONFIG),
        "the backup stays the file from before Hydrai"
    );
    assert_eq!(e.mcp(&key).await, 401);
    assert_eq!(e.mcp(&key2).await, 200);
    let (_, v) = e.admin(reqwest::Method::GET, "/connect?quick=1", None).await;
    assert_eq!(v["links"].as_array().unwrap().len(), 1);

    // Disconnect: key gone, Hydrai out of its settings, restarted again.
    let (s, v) = e.admin(reqwest::Method::DELETE, "/connect/matrix", None).await;
    assert_eq!(s, 200, "{v}");
    assert!(v["note"].is_null(), "{v}");
    assert_eq!(e.mcp(&key2).await, 401);
    let f = e.fake.lock().unwrap();
    let cfg: Value = serde_json::from_str(&f.config).unwrap();
    assert!(cfg["tools"]["mcpServers"].get("hydrai").is_none());
    assert_eq!(cfg["tools"]["mcpServers"]["fox"]["url"], "http://matrix-fox:8000/mcp");
    assert_eq!(f.restarts, 3);
}

#[tokio::test]
async fn an_agent_with_no_network_of_its_own_meets_hydrai_on_the_link_network() {
    let e = env(true).await;
    let (s, v) = e
        .admin(
            reqwest::Method::POST,
            "/connect",
            Some(json!({"kind": "hermes", "container": "lonely"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["network"], docker_helper::LINK_NETWORK);
    assert_eq!(v["configured"], false, "only a nanobot's settings are changed by Hydrai");
    let f = e.fake.lock().unwrap();
    assert!(f.link_network);
    assert!(f.nets["l1"].contains(&docker_helper::LINK_NETWORK.to_string()));
    assert!(f.nets["h1"].contains(&docker_helper::LINK_NETWORK.to_string()));
    assert_eq!(f.restarts, 0);
}

#[tokio::test]
async fn hydrais_own_containers_and_odd_names_are_refused() {
    let e = env(true).await;
    for c in ["hy-postgres-1", "hy-hydrai-1", "../etc", "nope"] {
        let (s, v) = e
            .admin(reqwest::Method::POST, "/connect", Some(json!({"kind": "other", "container": c})))
            .await;
        assert_eq!(s, 400, "{c}: {v}");
    }
    let (_, v) = e.admin(reqwest::Method::GET, "/connect?quick=1", None).await;
    assert_eq!(v["links"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn apps_outside_docker_get_the_dashboard_address_and_a_key() {
    let e = env(false).await;
    let (_, v) = e.admin(reqwest::Method::GET, "/connect", None).await;
    assert_eq!(v["docker"], false);
    let (s, v) = e
        .admin(
            reqwest::Method::POST,
            "/connect",
            Some(json!({"kind": "claude-desktop", "name": "My laptop", "origin": "http://localhost:7733"})),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["name"], "My-laptop");
    assert_eq!(v["mcp_url"], "http://localhost:7733/mcp");
    assert_eq!(v["models_url"], "http://localhost:7733/v1");
    assert_eq!(e.mcp(v["key"].as_str().unwrap()).await, 200);
    // Without the helper, Docker containers can't be picked.
    let (s, _) = e
        .admin(
            reqwest::Method::POST,
            "/connect",
            Some(json!({"kind": "nanobot", "container": "matrix"})),
        )
        .await;
    assert_eq!(s, 400);
    let (s, _) = e
        .admin(
            reqwest::Method::POST,
            "/connect",
            Some(json!({"kind": "bogus", "origin": "http://x"})),
        )
        .await;
    assert_eq!(s, 400);
}

#[tokio::test]
async fn the_helper_wants_its_token() {
    let fake: S = Arc::new(Mutex::new(Fake::default()));
    let docker = fake_docker(fake).await;
    let app = docker_helper::router(Docker::Http(docker), HELPER_TOKEN.into(), Some("hy".into()), None)
        .await
        .unwrap();
    let url = serve(app).await;
    let c = reqwest::Client::new();
    assert_eq!(c.get(format!("{url}/containers")).send().await.unwrap().status(), 401);
    assert_eq!(
        c.get(format!("{url}/containers"))
            .bearer_auth("wrong")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let r = c
        .post(format!("{url}/restart"))
        .json(&json!({"container": "matrix"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
}
