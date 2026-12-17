//! The front door: a cloud AI app signs in, the owner says yes in the private
//! dashboard, and the app can ask the agents it was given. Nothing else.

use std::sync::Arc;
use std::time::Duration;

use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use hydrai::app::{router, AppState};
use hydrai::limits::MemLimiter;
use hydrai::store::MemStore;

const ADMIN: &str = "admin-token-for-tests-0123456789";
const BACK: &str = "https://claude.ai/api/mcp/auth_callback";
/// One white pixel.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGP4DwABAQEAsyRVDQAAAABJRU5ErkJggg==";
const VERIFIER: &str = "a-long-enough-verifier-for-the-tests-0123456789";

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

struct Env {
    main: String,
    door: String,
    http: reqwest::Client,
    state: AppState,
}

/// A hub with two outside agents ("helper" and "secret") and an open door.
async fn env() -> Env {
    env_with(AppState::new(
        Arc::new(MemStore::default()),
        Arc::new(MemLimiter::default()),
        ADMIN.into(),
    ))
    .await
}

async fn env_with(state: AppState) -> Env {
    let agent = serve(Router::new().route(
        "/v1/chat/completions",
        post(|Json(b): Json<Value>| async move {
            let said = b["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
            if said.contains("a chart") {
                let parts = &b["messages"][0]["content"];
                let got = parts[1]["file"]["filename"].as_str().unwrap_or("nothing").to_string();
                return Json(json!({"choices": [{"message": {"content": format!("got {got}"),
                    "files": [{"filename": "chart.png", "file_data": format!("data:image/png;base64,{PNG}")}]}}]}));
            }
            if said.contains("slow") {
                tokio::time::sleep(Duration::from_millis(900)).await;
            }
            Json(json!({"choices": [{"message": {"content": format!("did {said}")}}]}))
        }),
    ))
    .await;
    let e = Env {
        main: serve(router(state.clone(), 1 << 20)).await,
        door: serve(hydrai::door::router(state.clone())).await,
        http: reqwest::Client::new(),
        state,
    };
    for name in ["helper", "secret"] {
        let spec = json!({"spec": {"connect": "openai", "url": format!("{agent}/v1"), "role": "tests"}});
        let r = e.http.put(format!("{}/api/v1/resources/agent/{name}", e.main));
        assert!(r.bearer_auth(ADMIN).json(&spec).send().await.unwrap().status().is_success());
    }
    e
}

impl Env {
    async fn admin(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let r = self.http.request(m, format!("{}/api/v1{path}", self.main));
        let r = r.bearer_auth(ADMIN).json(&body).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn open(&self) {
        assert_eq!(self.admin("PUT", "/door", json!({"url": self.door})).await.0, 204);
    }
    async fn register(&self, back: &str) -> (u16, Value) {
        let b = json!({"client_name": "Claude", "redirect_uris": [back]});
        let r = self
            .http
            .post(format!("{}/oauth/register", self.door))
            .json(&b)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap())
    }
    /// The sign-in page's secret waiting id, and the app's client id.
    async fn start(&self) -> (String, String) {
        let client = self.register(BACK).await.1["client_id"].as_str().unwrap().to_string();
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER));
        let r = self.http.get(format!("{}/oauth/authorize", self.door)).query(&[
            ("response_type", "code"),
            ("client_id", &client),
            ("redirect_uri", BACK),
            ("state", "st&1"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("resource", &format!("{}/mcp", self.door)),
        ]);
        let r = r.send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert!(r.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'"));
        let html = r.text().await.unwrap();
        let id = html.split("data-id=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
        (id, client)
    }
    async fn wait(&self, id: &str) -> Value {
        let r = self.http.get(format!("{}/oauth/wait?id={id}", self.door)).send().await.unwrap();
        r.json().await.unwrap_or(Value::Null)
    }
    async fn ask_code(&self) -> String {
        let (_, v) = self.admin("GET", "/door", Value::Null).await;
        assert_eq!(v["asks"][0]["app"], "Claude");
        assert_eq!(v["asks"][0]["host"], "claude.ai");
        v["asks"][0]["code"].as_str().unwrap().to_string()
    }
    async fn token(&self, form: &[(&str, &str)]) -> (u16, Value) {
        let r = self
            .http
            .post(format!("{}/oauth/token", self.door))
            .form(form)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap())
    }
    /// Sign in fully; returns (tokens, key id).
    async fn sign_in(&self, agents: Value) -> (Value, String) {
        self.sign_in_with(json!({"agents": agents})).await
    }
    /// Sign in with this answer from the owner (agents, desks).
    async fn sign_in_with(&self, allow: Value) -> (Value, String) {
        let (id, client) = self.start().await;
        assert_eq!(self.wait(&id).await, json!({"wait": true}));
        let code = self.ask_code().await;
        let (st, v) = self.admin("POST", &format!("/door/asks/{code}/allow"), allow).await;
        assert_eq!(st, 200, "{v}");
        let go = self.wait(&id).await["go"].as_str().unwrap().to_string();
        let u = reqwest::Url::parse(&go).unwrap();
        assert_eq!(u.host_str(), Some("claude.ai"));
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        assert_eq!(q["state"], "st&1");
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", &client),
            ("code", &q["code"]),
            ("redirect_uri", BACK),
            ("code_verifier", VERIFIER),
        ];
        let (st, t) = self.token(&form).await;
        assert_eq!(st, 200, "{t}");
        assert_eq!(self.token(&form).await.0, 400, "a code works once");
        (t, v["key_id"].as_str().unwrap().to_string())
    }
    async fn mcp(&self, token: &str, method: &str, params: Value) -> (u16, Value) {
        let b = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let r = self
            .http
            .post(format!("{}/mcp", self.door))
            .bearer_auth(token)
            .json(&b)
            .send()
            .await
            .unwrap();
        let st = r.status().as_u16();
        let text = r.text().await.unwrap();
        let data = text.lines().find_map(|l| l.strip_prefix("data: ")).unwrap_or(&text);
        (st, serde_json::from_str(data).unwrap_or(Value::Null))
    }
    async fn ask(&self, token: &str, agent: &str) -> Value {
        let p = json!({"name": "ask_agent", "arguments": {"agent": agent, "task": "a job"}});
        self.mcp(token, "tools/call", p).await.1["result"].clone()
    }
}

#[tokio::test]
async fn shut_until_the_owner_gives_it_an_address() {
    let e = env().await;
    for p in ["/mcp", "/.well-known/oauth-authorization-server", "/oauth/authorize"] {
        assert_eq!(e.http.get(format!("{}{p}", e.door)).send().await.unwrap().status(), 404);
    }
    assert_eq!(e.admin("PUT", "/door", json!({"url": "http://not-safe.example"})).await.0, 400);
    assert_eq!(e.admin("PUT", "/door", json!({"url": "https://a.example/path"})).await.0, 400);
}

/// Gemini's way in: six addresses, a secret, and one refresh token it keeps.
#[tokio::test]
async fn gemini_signs_in_with_its_secret_and_keeps_its_refresh_token() {
    let e = env().await;
    e.open().await;
    let uris: Vec<String> = ["", "-sandbox", "-test"]
        .iter()
        .flat_map(|h| ["r", "a"].map(|p| format!("https://oauth-redirect{h}.googleusercontent.com/{p}/user_bound_custom-mcp-a1")))
        .collect();
    let b = json!({"client_name": "Google", "redirect_uris": uris, "response_types": ["code"],
        "grant_types": ["authorization_code", "refresh_token"], "token_endpoint_auth_method": "client_secret_post"});
    let r = e.http.post(format!("{}/oauth/register", e.door)).json(&b).send().await.unwrap();
    assert_eq!(r.status(), 201);
    let c: Value = r.json().await.unwrap();
    assert_eq!(c["redirect_uris"].as_array().unwrap().len(), 6);
    let (client, secret) = (c["client_id"].as_str().unwrap(), c["client_secret"].as_str().unwrap());
    assert!(client.len() < 250, "{}", client.len());

    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER));
    let go = |back: String| {
        e.http
            .get(format!("{}/oauth/authorize", e.door))
            .query(&[
                ("response_type", "code"),
                ("client_id", client),
                ("redirect_uri", &back),
                ("state", "s"),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
            ])
            .send()
    };
    assert_eq!(go(uris[0].replace("-a1", "-b2")).await.unwrap().status(), 400);

    let mut codes = vec![];
    for _ in 0..2 {
        let html = go(uris[0].clone()).await.unwrap().text().await.unwrap();
        let id = html.split("data-id=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
        let (_, v) = e.admin("GET", "/door", Value::Null).await;
        assert_eq!(v["asks"][0]["app"], "Gemini");
        let code = v["asks"][0]["code"].as_str().unwrap().to_string();
        let (st, _) = e
            .admin("POST", &format!("/door/asks/{code}/allow"), json!({"agents": ["helper"]}))
            .await;
        assert_eq!(st, 200);
        let back = e.wait(&id).await["go"].as_str().unwrap().to_string();
        let u = reqwest::Url::parse(&back).unwrap();
        codes.push(u.query_pairs().find(|(k, _)| k == "code").unwrap().1.to_string());
    }
    let form = |code: &str, secret: &str| {
        [
            ("grant_type", "authorization_code".to_string()),
            ("client_id", client.to_string()),
            ("client_secret", secret.to_string()),
            ("code", code.to_string()),
            ("redirect_uri", uris[0].clone()),
            ("code_verifier", VERIFIER.to_string()),
        ]
    };
    let e = &e;
    let send = |f: Vec<(&'static str, String)>| async move {
        let r = e.http.post(format!("{}/oauth/token", e.door)).form(&f).send().await.unwrap();
        (r.status().as_u16(), r.json::<Value>().await.unwrap())
    };
    assert_eq!(send(form(&codes[0], "wrong").to_vec()).await.0, 400);
    let (st, t) = send(form(&codes[1], secret).to_vec()).await;
    assert_eq!(st, 200, "{t}");
    let access = t["access_token"].as_str().unwrap();
    assert_eq!(e.ask(access, "helper").await["isError"], false);
    assert_eq!(e.ask(access, "secret").await["isError"], true);

    let refresh = t["refresh_token"].as_str().unwrap();
    for _ in 0..2 {
        let f = [
            ("grant_type", "refresh_token"),
            ("client_id", client),
            ("client_secret", secret),
            ("refresh_token", refresh),
        ];
        let (st, t2) = e.token(&f).await;
        assert_eq!(st, 200, "{t2}");
        assert_eq!(t2["refresh_token"], refresh);
    }
    // Stolen alone, it is worth nothing.
    let alone = [("grant_type", "refresh_token"), ("refresh_token", refresh)];
    assert_eq!(e.token(&alone).await.0, 400);
    assert_eq!(e.token(&[alone[0], alone[1], ("client_id", client)]).await.0, 400);
}

#[tokio::test]
async fn an_app_signs_in_and_asks_only_its_agents() {
    let e = env().await;
    e.open().await;
    let r = e.http.post(format!("{}/mcp", e.door)).json(&json!({})).send().await.unwrap();
    assert_eq!(r.status(), 401);
    assert!(r.headers()["www-authenticate"]
        .to_str()
        .unwrap()
        .contains("/.well-known/oauth-protected-resource/mcp"));

    let (t, key) = e.sign_in(json!(["helper"])).await;
    let access = t["access_token"].as_str().unwrap();
    let (_, tools) = e.mcp(access, "tools/list", json!({})).await;
    let names: Vec<_> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["ask_agent", "check_job", "open_file", "upload_link"]);
    assert!(tools.to_string().contains("helper") && !tools.to_string().contains("secret"));

    let out = e.ask(access, "helper").await;
    assert_eq!(out["isError"], false, "{out}");
    assert!(out["content"][0]["text"].as_str().unwrap().contains("a job"));
    let out = e.ask(access, "secret").await;
    assert_eq!(out["isError"], true);
    assert!(out["content"][0]["text"].as_str().unwrap().ends_with("agents: helper"), "{out}");
    let (_, other) = e.mcp(access, "tools/call", json!({"name": "hydrai__ask", "arguments": {}})).await;
    assert_eq!(other["result"]["isError"], true);

    // The owner changes his mind, then shuts the app out: both work at once.
    assert_eq!(
        e.admin("PATCH", &format!("/keys/{key}"), json!({"allowed_agents": []})).await.0,
        204
    );
    assert_eq!(e.ask(access, "helper").await["isError"], true);
    assert_eq!(e.admin("DELETE", &format!("/keys/{key}"), Value::Null).await.0, 204);
    assert_eq!(e.mcp(access, "ping", json!({})).await.0, 401);
    let refresh = [
        ("grant_type", "refresh_token"),
        ("refresh_token", t["refresh_token"].as_str().unwrap()),
    ];
    assert_eq!(e.token(&refresh).await.0, 400);
}

#[tokio::test]
async fn staying_signed_in() {
    let e = env().await;
    e.open().await;
    let (t, _) = e.sign_in(json!(["*"])).await;
    let old = t["refresh_token"].as_str().unwrap().to_string();
    let (st, t2) = e.token(&[("grant_type", "refresh_token"), ("refresh_token", &old)]).await;
    assert_eq!(st, 200);
    assert_ne!(t2["refresh_token"], t["refresh_token"]);
    assert_eq!(e.mcp(t2["access_token"].as_str().unwrap(), "ping", json!({})).await.0, 200);
    // A refresh token is no access token, and the other way round.
    assert_eq!(e.mcp(&old, "ping", json!({})).await.0, 401);
    let access = t["access_token"].as_str().unwrap();
    assert_eq!(e.token(&[("grant_type", "refresh_token"), ("refresh_token", access)]).await.0, 400);
}

#[tokio::test]
async fn strangers_get_nothing() {
    let e = env().await;
    e.open().await;
    assert_eq!(e.register("https://evil.example/cb").await.0, 400);
    for p in [
        "/",
        "/api/v1/keys",
        "/api/v1/session",
        "/v1/models",
        "/healthz",
        "/playground",
        "/a2a/helper",
    ] {
        let r = e.http.get(format!("{}{p}", e.door)).bearer_auth(ADMIN).send().await.unwrap();
        assert_eq!(r.status(), 404, "{p}");
    }
    // The admin token, an ordinary key and a changed token don't work here.
    let (_, k) = e.admin("POST", "/keys", json!({"name": "app", "allowed_tools": ["*"]})).await;
    let (t, _) = e.sign_in(json!(["helper"])).await;
    let changed = format!("{}x", t["access_token"].as_str().unwrap());
    for bad in [ADMIN, k["key"].as_str().unwrap(), changed.as_str(), "hyt_e30.AAAA"] {
        assert_eq!(e.mcp(bad, "tools/list", json!({})).await.0, 401);
    }
    // A code is useless without the app's secret verifier, and is then used up.
    let (id, client) = e.start().await;
    let code = e.ask_code().await;
    e.admin("POST", &format!("/door/asks/{code}/allow"), json!({"agents": ["helper"]}))
        .await;
    let go = e.wait(&id).await["go"].as_str().unwrap().to_string();
    let c = reqwest::Url::parse(&go)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .to_string();
    for verifier in ["wrong", VERIFIER] {
        let f = [
            ("grant_type", "authorization_code"),
            ("client_id", client.as_str()),
            ("code", c.as_str()),
            ("redirect_uri", BACK),
            ("code_verifier", verifier),
        ];
        assert_eq!(e.token(&f).await.0, 400);
    }
    // "No" sends the app away without a code.
    let (id, _) = e.start().await;
    let code = e.ask_code().await;
    assert_eq!(e.admin("POST", &format!("/door/asks/{code}/deny"), json!({})).await.0, 204);
    let go = e.wait(&id).await["go"].as_str().unwrap().to_string();
    assert!(go.contains("error=access_denied") && !go.contains("code="));
}

#[tokio::test]
async fn a_slow_job_goes_on_and_only_its_app_gets_the_answer() {
    let mut state = AppState::new(Arc::new(MemStore::default()), Arc::new(MemLimiter::default()), ADMIN.into());
    state.door = Arc::new(hydrai::door::Door::with_wait(Duration::from_millis(300)));
    let e = env_with(state).await;
    e.open().await;
    let (a, _) = e.sign_in(json!(["helper"])).await;
    let (b, _) = e.sign_in(json!(["helper"])).await;
    let names: Vec<_> = e.state.store.keys().await.unwrap().into_iter().map(|k| k.name).collect();
    assert_eq!(names, ["Claude", "Claude 2"]);
    let (a, b) = (a["access_token"].as_str().unwrap(), b["access_token"].as_str().unwrap());
    let p = json!({"name": "ask_agent", "arguments": {"agent": "helper", "task": "a slow job"}});
    let (_, v) = e.mcp(a, "tools/call", p).await;
    let text = v["result"]["content"][0]["text"].as_str().unwrap().to_string();
    let job = text.split("This is job ").nth(1).expect(&text)[..7].to_string();
    let check = json!({"name": "check_job", "arguments": {"job": job}});
    assert_eq!(e.mcp(b, "tools/call", check.clone()).await.1["result"]["isError"], true);
    let mut got = String::new();
    for _ in 0..10 {
        let (_, v) = e.mcp(a, "tools/call", check.clone()).await;
        got = v["result"]["content"][0]["text"].as_str().unwrap().to_string();
        if !got.contains("still working") {
            break;
        }
    }
    assert!(got.starts_with("did"), "{got}");
}

/// A pretend ChatGPT: echoes the challenge, checks the signature and passes messages on.
async fn callback(tx: tokio::sync::mpsc::UnboundedSender<Value>, key: Vec<u8>) -> String {
    use hmac::Mac;
    let app = Router::new().route(
        "/cb",
        post(move |h: axum::http::HeaderMap, body: String| async move {
            let get = |n: &str| h[n].to_str().unwrap().to_string();
            let mut m = hmac::Hmac::<Sha256>::new_from_slice(&key).unwrap();
            m.update(format!("{}.{}.{body}", get("webhook-id"), get("webhook-timestamp")).as_bytes());
            let sig = base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes());
            assert_eq!(get("webhook-signature"), format!("v1,{sig}"));
            assert!(get("x-mcp-subscription-id").starts_with("sub_"));
            let v: Value = serde_json::from_str(&body).unwrap();
            if v["type"] == "verification" {
                return Json(json!({"challenge": v["challenge"]}));
            }
            assert_eq!(v["eventId"], get("webhook-id"));
            tx.send(v).unwrap();
            Json(json!({}))
        }),
    );
    format!("{}/cb", serve(app).await)
}

#[tokio::test]
async fn hydrai_wakes_a_chat_and_gets_its_answer() {
    let mut state = AppState::new(Arc::new(MemStore::default()), Arc::new(MemLimiter::default()), ADMIN.into());
    state.wake = Arc::new(hydrai::wake::Wake::with_local_callbacks());
    let e = env_with(state).await;
    e.open().await;
    let (t, key) = e.sign_in(json!([])).await;
    let token = t["access_token"].as_str().unwrap().to_string();
    // Claude has no events: it sees nothing of this.
    let caps = e.mcp(&token, "initialize", json!({})).await.1;
    assert!(caps["result"]["capabilities"].get("events").is_none());
    assert_eq!(
        e.mcp(&token, "tools/list", json!({})).await.1["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(e.mcp(&token, "events/list", json!({})).await.1["error"]["code"], -32601);
    // The same sign-in as ChatGPT.
    let mut apps = e.state.store.setting("door_apps").await.unwrap().unwrap();
    apps[&key]["host"] = json!("chatgpt.com");
    e.state.store.put_setting("door_apps", apps).await.unwrap();
    let caps = e.mcp(&token, "initialize", json!({})).await.1;
    assert!(caps["result"]["capabilities"]["events"].is_object());
    assert_eq!(
        e.mcp(&token, "tools/list", json!({})).await.1["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    let list = e.mcp(&token, "events/list", json!({})).await.1;
    assert_eq!(list["result"]["events"][0]["name"], "message.created");

    let say = json!({"text": "hello", "wait": 5});
    let path = format!("/door/apps/{key}/message");
    assert_eq!(e.admin("POST", &path, say.clone()).await.0, 502, "nobody listens yet");

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let signing = vec![7u8; 32];
    let secret = format!("whsec_{}", base64::engine::general_purpose::STANDARD.encode(&signing));
    let url = callback(tx, signing).await;
    let want = |url: &str, secret: &str| {
        json!({"name": "message.created", "arguments": {}, "cursor": null,
        "delivery": {"mode": "webhook", "url": url, "secret": secret}})
    };
    let err = e.mcp(&token, "events/subscribe", want(&url, "whsec_c2hvcnQ=")).await.1;
    assert_eq!(err["error"]["code"], -32602);
    let err = e
        .mcp(&token, "events/subscribe", want(&format!("{}/nowhere", e.door), &secret))
        .await
        .1;
    assert_eq!(
        (&err["error"]["code"], &err["error"]["data"]["reason"]),
        (&json!(-32015), &json!("challenge_failed"))
    );
    let sub = e.mcp(&token, "events/subscribe", want(&url, &secret)).await.1["result"].clone();
    assert!(sub["refreshBefore"].as_str().unwrap().ends_with('Z'), "{sub}");
    let again = e.mcp(&token, "events/subscribe", want(&url, &secret)).await.1["result"].clone();
    assert_eq!(sub["id"], again["id"], "asking twice is one subscription");

    let hear = async {
        let ev = rx.recv().await.unwrap();
        assert_eq!(ev["data"]["text"], "hello");
        let p = json!({"name": "answer_message", "arguments": {"message_id": ev["data"]["message_id"], "text": "hi back"}});
        let r = e.mcp(&token, "tools/call", p.clone()).await.1["result"].clone();
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(e.mcp(&token, "tools/call", p).await.1["result"]["isError"], false, "twice is fine");
        let p = json!({"name": "answer_message", "arguments": {"message_id": "msg_guess", "text": "x"}});
        assert_eq!(e.mcp(&token, "tools/call", p).await.1["result"]["isError"], true);
    };
    let ((st, v), ()) = tokio::join!(e.admin("POST", &path, say.clone()), hear);
    assert_eq!((st, &v["text"]), (200, &json!("hi back")));

    // The chat as an agent: whoever may ask it gets its answer.
    let spec = json!({"spec": {"connect": "app", "key": key, "role": "a chat"}});
    assert_eq!(e.admin("PUT", "/resources/agent/dots", spec).await.0, 200);
    let bad = json!({"spec": {"connect": "app", "key": "nope"}});
    assert_eq!(e.admin("PUT", "/resources/agent/other", bad).await.0, 400);
    let hear = async {
        let ev = rx.recv().await.unwrap();
        let p = json!({"name": "answer_message", "arguments": {"message_id": ev["data"]["message_id"], "text": "from dots"}});
        e.mcp(&token, "tools/call", p).await;
    };
    let (r, ()) = tokio::join!(e.admin("POST", "/agents/dots/run", json!({"task": "say hi"})), hear);
    assert_eq!(r, (200, json!({"text": "from dots"})));
    // Its answer can bring a picture, fetched from where ChatGPT keeps it.
    let cdn = serve(
        Router::new()
            .route(
                "/pic",
                get(|| async { base64::engine::general_purpose::STANDARD.decode(PNG).unwrap() }),
            )
            .route("/moved", get(|| async { axum::response::Redirect::temporary("/pic") }))
            .route("/bad", get(|| async { vec![b'M', b'Z', 0, 0] })),
    )
    .await;
    let hear = async {
        let ev = rx.recv().await.unwrap();
        let file = |p: &str| json!([{"download_url": format!("{cdn}{p}"), "file_id": "file_1", "file_name": "my robot.png"}]);
        let p =
            |f: Value| json!({"name": "answer_message", "arguments": {"message_id": ev["data"]["message_id"], "text": "here", "files": f}});
        assert_eq!(e.mcp(&token, "tools/call", p(file("/bad"))).await.1["result"]["isError"], true);
        assert_eq!(e.mcp(&token, "tools/call", p(json!(["file_1"]))).await.1["result"]["isError"], true);
        let r = e.mcp(&token, "tools/call", p(file("/moved"))).await.1["result"].clone();
        assert_eq!(r["isError"], false, "{r}");
    };
    let ((_, v), ()) = tokio::join!(e.admin("POST", "/agents/dots/run", json!({"task": "draw"})), hear);
    let text = v["text"].as_str().unwrap();
    assert!(text.starts_with("here") && text.contains("- my-robot.png (1 KB): http"), "{text}");
    let link = text.rsplit(' ').next().unwrap();
    let r = e.http.get(link).send().await.unwrap();
    assert_eq!(
        (r.status().as_u16(), &r.headers()["content-type"]),
        (200, &"image/png".parse().unwrap())
    );
    let open = json!({"name": "open_file", "arguments": {"link": link}});
    let r = e.mcp(&token, "tools/call", open).await.1["result"].clone();
    assert_eq!(
        (&r["content"][1]["mimeType"], &r["content"][1]["data"]),
        (&json!("image/png"), &json!(PNG))
    );
    let seen = e.admin("GET", "/door", Value::Null).await.1["apps"][0].clone();
    assert_eq!((&seen["can_wake"], &seen["listening"]), (&json!(true), &json!(1)));

    assert_eq!(
        e.mcp(&token, "events/unsubscribe", want(&url, &secret)).await.1["result"],
        json!({})
    );
    assert_eq!(e.admin("POST", &path, say).await.0, 502);
}

#[tokio::test]
async fn files_go_to_agents_and_come_back() {
    let e = env().await;
    e.open().await;
    let (t, key) = e.sign_in(json!(["helper"])).await;
    let token = t["access_token"].as_str().unwrap();
    // The app uploads with a pass of its own.
    let p = json!({"name": "upload_link", "arguments": {}});
    let said = e.mcp(token, "tools/call", p).await.1["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    let to = said.split("FILE ").nth(1).unwrap().split("/NAME").next().unwrap().to_string();
    let up = |to: String, body: Vec<u8>| e.http.put(to).body(body).send();
    let v: Value = up(format!("{to}/notes.csv"), b"a,b\n1,2".to_vec())
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let link = v["url"].as_str().unwrap().to_string();
    assert!(link.starts_with(&e.door) && link.ends_with("/notes.csv"), "{link}");
    assert_eq!(up(format!("{to}/x.exe"), vec![b'M', b'Z', 0]).await.unwrap().status(), 400);
    assert_eq!(up(format!("{to}x/a.csv"), b"a".to_vec()).await.unwrap().status(), 403);
    // Both ports open the link; a changed one opens nothing. Players may ask for a part.
    let r = e.http.get(&link).header("range", "bytes=2-").send().await.unwrap();
    assert_eq!((r.status().as_u16(), r.text().await.unwrap()), (206, "b\n1,2".into()));
    assert_eq!(e.http.get(link.replace(&e.door, &e.main)).send().await.unwrap().status(), 200);
    assert_eq!(e.http.get(link.replace("notes", "other")).send().await.unwrap().status(), 404);

    // An agent that takes files gets it with the job, and its chart comes back as a picture.
    let mut a = e.state.store.resource("agent", "helper").await.unwrap().unwrap();
    a.spec["files"] = json!(true);
    e.state.store.put_resource(a).await.unwrap();
    let p = json!({"name": "ask_agent", "arguments": {"agent": "helper", "task": format!("make a chart of {link}")}});
    let r = e.mcp(token, "tools/call", p).await.1["result"].clone();
    let text = r["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("got notes.csv") && text.contains("/chart.png"), "{text}");
    assert_eq!(r["content"][1]["data"], json!(PNG));

    // Agents with a key upload on the main port; strangers don't. A removed app's pass dies with it.
    let (_, k) = e.admin("POST", "/keys", json!({"name": "agent"})).await;
    let url = format!("{}/files/a.txt", e.main);
    assert_eq!(up(url.clone(), b"hi".to_vec()).await.unwrap().status(), 401);
    let r = e
        .http
        .put(url)
        .bearer_auth(k["key"].as_str().unwrap())
        .body("hi")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    e.admin("DELETE", &format!("/keys/{key}"), Value::Null).await;
    assert_eq!(up(format!("{to}/a.csv"), b"a".to_vec()).await.unwrap().status(), 403);
}

fn names(v: &Value) -> Vec<String> {
    v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

/// Desks at the front door: only with the owner's switch, then save and go on.
#[tokio::test]
async fn door_desk_tools_only_with_switch_and_round_trip() {
    let e = env().await;
    e.open().await;
    let (t, key) = e.sign_in(json!(["helper"])).await;
    let token = t["access_token"].as_str().unwrap();
    let (_, list) = e.mcp(token, "tools/list", json!({})).await;
    assert!(!names(&list).iter().any(|n| n.starts_with("desk")), "{list}");
    for t in list["result"]["tools"].as_array().unwrap() {
        if matches!(t["name"].as_str(), Some("check_job" | "open_file")) {
            assert_eq!(t["annotations"]["destructiveHint"], false, "Gemini must not call it destructive");
        }
    }
    let save = json!({"name": "desk_save", "arguments": {"summary": "Script written, calm voice", "next": "Make the video in Gemini", "desk": "Launch video"}});
    let (_, r) = e.mcp(token, "tools/call", save.clone()).await;
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert_eq!(r["result"]["content"][0]["text"], hydrai::desks::OFF);
    assert_eq!(e.admin("PUT", &format!("/desks/keys/{key}"), json!({"on": true})).await.0, 200);
    let (_, list) = e.mcp(token, "tools/list", json!({})).await;
    let n = names(&list);
    assert!(n.contains(&"desk_save".into()) && n.contains(&"desk_continue".into()), "{n:?}");
    let (_, r) = e.mcp(token, "tools/call", save).await;
    let said = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(said.starts_with("Saved on desk «Launch video»."), "{r}");
    let (_, r) = e.mcp(token, "tools/call", json!({"name": "desk_continue", "arguments": {}})).await;
    let said = r["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        said.contains("Worked on by Claude.") && said.contains("Next: Make the video in Gemini"),
        "{said}"
    );
}

#[tokio::test]
async fn allow_with_desks_switch_sets_it_and_without_does_not() {
    let e = env().await;
    e.open().await;
    let (_, with) = e.sign_in_with(json!({"agents": ["helper"], "desks": true})).await;
    let (_, without) = e.sign_in_with(json!({"agents": ["helper"], "desks": false})).await;
    let (_, k) = e.admin("GET", "/desks/keys", Value::Null).await;
    let keys = k["keys"].as_array().unwrap();
    assert!(keys.contains(&json!(with)) && !keys.contains(&json!(without)), "{k}");
}
