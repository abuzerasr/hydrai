//! Projects end to end: real git (a folder stands in for the git host), a fake
//! test box and a fake Telegram. Checks above all who can put a change live.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{any, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use hydrai::app::{router, AppState};
use hydrai::discover::Neighbours;
use hydrai::docker_helper::HelperLink;
use hydrai::limits::MemLimiter;
use hydrai::model::Resource;
use hydrai::projects;
use hydrai::store::MemStore;
use hydrai::workshop::{self, Workshop};

const ADMIN: &str = "admin-token-for-tests-0123456789";
const TOKEN: &str = "service-token-0123456789";

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main"])
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

async fn serve(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{a}")
}

#[derive(Clone, Default)]
struct World {
    pass: Arc<AtomicBool>,
    boxes: Arc<Mutex<Vec<Value>>>,
    sent: Arc<Mutex<Vec<Value>>>,
}

async fn fake_box(State(w): State<World>, h: axum::http::HeaderMap, body: axum::body::Bytes) -> Json<Value> {
    use base64::Engine;
    let j = base64::engine::general_purpose::STANDARD
        .decode(h["x-hydrai-box"].as_bytes())
        .unwrap();
    let mut j: Value = serde_json::from_slice(&j).unwrap();
    j["files"] = json!(String::from_utf8_lossy(&body).to_string());
    w.boxes.lock().unwrap().push(j);
    Json(json!({"passed": w.pass.load(Ordering::SeqCst), "output": "ran the tests"}))
}

async fn fake_telegram(State(w): State<World>, uri: axum::http::Uri, body: axum::body::Bytes) -> Json<Value> {
    let mut v: Value = serde_json::from_slice(&body).unwrap_or_default();
    v["method"] = json!(uri.path().rsplit('/').next().unwrap());
    w.sent.lock().unwrap().push(v);
    Json(json!({"ok": true, "result": {"message_id": 5, "username": "bot"}}))
}

struct Setup {
    dir: PathBuf,
    state: AppState,
    base: String,
    w: World,
    up: Arc<AtomicBool>,
}

impl Setup {
    async fn new() -> Setup {
        let dir = std::env::temp_dir().join(format!("hydrai-projects-{}", uuid::Uuid::new_v4()));
        for d in ["work", "projects", "drafts"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        git(&dir, &["init", "-q", "--bare", "host.git"]);
        let work = dir.join("work");
        git(&work, &["init", "-q"]);
        std::fs::write(work.join("page.txt"), "small text\n").unwrap();
        std::fs::write(work.join("Dockerfile"), "FROM x\n").unwrap();
        std::fs::write(work.join("package-lock.json"), "{}\n").unwrap();
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-qm", "First"]);
        git(&work, &["push", "-q", "../host.git", "main"]);

        let w = World::default();
        w.pass.store(true, Ordering::SeqCst);
        let shop = serve(workshop::router(Workshop {
            token: Arc::new(TOKEN.into()),
            projects: dir.join("projects"),
            drafts: dir.join("drafts"),
            protocols: "file",
        }))
        .await;
        let helper = serve(Router::new().route("/box", post(fake_box)).with_state(w.clone())).await;
        let telegram = serve(Router::new().fallback(any(fake_telegram)).with_state(w.clone())).await;
        let up = Arc::new(AtomicBool::new(true));
        let u = up.clone();
        let site = serve(Router::new().route(
            "/ok",
            get(move || async move {
                if u.load(Ordering::SeqCst) {
                    StatusCode::OK
                } else {
                    StatusCode::BAD_GATEWAY
                }
            }),
        ))
        .await;

        let store = Arc::new(MemStore::default());
        let mut state = AppState::new(store, Arc::new(MemLimiter::default()), ADMIN.into());
        state.neighbours = Arc::new(Neighbours {
            projects: Some((shop, TOKEN.into())),
            docker: Some(HelperLink {
                url: helper,
                token: TOKEN.into(),
            }),
            ..Neighbours::default()
        });
        let put = |kind: &str, name: &str, spec: Value, secret: &str| Resource {
            kind: kind.into(),
            name: name.into(),
            spec,
            secrets: [
                ("token".to_string(), secret.to_string()),
                ("bot_token".to_string(), secret.to_string()),
            ]
            .into(),
            enabled: true,
        };
        let p = put(
            "project",
            "site",
            json!({"url": dir.join("host.git"), "branch": "main", "image": "node:24",
            "prepare": "npm ci", "test": "npm test", "health": format!("{site}/ok")}),
            "gh-secret",
        );
        state.store.put_resource(p.clone()).await.unwrap();
        let bot = put(
            "channel",
            "mybot",
            json!({"type": "telegram", "mine": true, "model": "m", "allowed_users": [42], "api_base": telegram}),
            "1:x",
        );
        state.store.put_resource(bot).await.unwrap();
        assert!(projects::sync(&state, &p).await["commit"].is_string());
        let base = serve(router(state.clone(), 1 << 20)).await;
        Setup { dir, state, base, w, up }
    }

    async fn tool(&self, tool: &str, args: Value) -> String {
        let r = reqwest::Client::new()
            .post(format!("{}/api/v1/tools/call", self.base))
            .bearer_auth(ADMIN)
            .json(&json!({"name": format!("hydrai__code_{tool}"), "arguments": args}))
            .send()
            .await
            .unwrap();
        let v: Value = r.json().await.unwrap();
        v["content"][0]["text"].as_str().unwrap_or("").to_string()
    }

    async fn draft(&self, draft: &str, path: &str, old: &str, new: &str) -> (String, String) {
        let a =
            json!({"project": "site", "draft": draft, "about": format!("About {draft}"), "path": path, "old_text": old, "new_text": new});
        let t = self.tool("edit", a).await;
        assert!(t.contains("Saved"), "{t}");
        let t = self.tool("check", json!({"project": "site", "draft": draft})).await;
        (t, self.of(draft).await["id"].as_str().unwrap_or("").to_string())
    }

    async fn of(&self, draft: &str) -> Value {
        let o = projects::overview(&self.state).await;
        let c = o["changes"].as_array().unwrap().iter().find(|c| c["draft"] == draft).cloned();
        c.unwrap_or_default()
    }

    async fn until(&self, draft: &str, state: &str) {
        for _ in 0..200 {
            if self.of(draft).await["state"] == state {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{draft} never became {state}: {}", self.of(draft).await);
    }

    async fn tap(&self, from: i64, chat: i64, data: String) {
        let bot = self.state.store.resource("channel", "mybot").await.unwrap().unwrap();
        let cq = json!({"id": "1", "from": {"id": from}, "message": {"message_id": 5, "chat": {"id": chat}}, "data": data});
        assert!(projects::tapped(&self.state, &bot, &cq).await);
    }

    fn live(&self, path: &str) -> String {
        git(&self.dir.join("host.git"), &["show", &format!("main:{path}")])
    }

    fn texts(&self) -> String {
        self.w.sent.lock().unwrap().iter().map(|s| s.to_string()).collect()
    }
}

#[tokio::test]
async fn only_the_owners_yes_puts_a_tested_change_live() {
    let s = Setup::new().await;
    let (t, id) = s.draft("bigger", "page.txt", "small", "bigger").await;
    assert!(t.contains("Tests passed"), "{t}");
    {
        // Prepared with the internet from the project's own code, tested without it from the draft.
        let b = s.w.boxes.lock().unwrap();
        assert_eq!(b.len(), 2);
        assert_eq!((b[0]["command"].as_str(), b[0]["save"].as_str()), (Some("npm ci"), Some("site")));
        assert!(b[0]["files"].as_str().unwrap().contains("small text"));
        assert_eq!((b[1]["image"].as_str(), b[1]["save"].is_null()), (Some("hydrai-box:site"), true));
        assert!(b[1]["files"].as_str().unwrap().contains("bigger text"));
        assert!(!json!(*b).to_string().contains("gh-secret"));
    }
    for _ in 0..50 {
        if s.texts().contains("a change is ready") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(s.texts().contains(&format!("c:go:{id}")), "{}", s.texts());
    assert_eq!(s.live("page.txt"), "small text");

    // Strangers, groups and people without the admin sign-in get nowhere.
    s.tap(7, 7, format!("c:go:{id}")).await;
    s.tap(42, -100, format!("c:go:{id}")).await;
    let r = reqwest::Client::new()
        .post(format!("{}/api/v1/changes/{id}/approve", s.base))
        .bearer_auth("hyd_some_key")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.of("bigger").await["state"], "ready");

    // The owner's tap, twice: it goes live once, as tested.
    s.tap(42, 42, format!("c:go:{id}")).await;
    s.tap(42, 42, format!("c:go:{id}")).await;
    s.until("bigger", "watching").await;
    for _ in 0..100 {
        if s.live("page.txt") == "bigger text" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(s.live("page.txt"), "bigger text");
    assert_eq!(git(&s.dir.join("host.git"), &["rev-list", "--count", "main"]), "2");

    // Another one has to wait until this one is known to be good, and can be tapped again then.
    let (_, next) = s.draft("next", "page.txt", "bigger", "huge").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    s.tap(42, 42, format!("c:go:{next}")).await;
    assert!(s.texts().contains("still watching"));
    assert_eq!(s.of("next").await["state"], "ready");
    assert_eq!(s.texts().matches(&format!("c:go:{next}")).count(), 2);

    // It breaks the site: after a few bad looks it is taken back.
    s.up.store(false, Ordering::SeqCst);
    let mut c = s.state.store.resource("change", &id).await.unwrap().unwrap();
    c.spec["bad"] = json!(11);
    s.state.store.put_resource(c).await.unwrap();
    let keeper = tokio::spawn(projects::keep(s.state.clone()));
    s.until("bigger", "undone").await;
    keeper.abort();
    assert_eq!(s.live("page.txt"), "small text");
    assert!(s.texts().contains("taken back"));
    // No token anywhere it could be read.
    let o = projects::overview(&s.state).await.to_string() + &s.texts();
    assert!(!o.contains("gh-secret"));
    let left = Command::new("grep")
        .args(["-r", "gh-secret", s.dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(left.stdout.is_empty());
    std::fs::remove_dir_all(&s.dir).unwrap();
}

#[tokio::test]
async fn changed_important_failed_and_late_drafts() {
    let s = Setup::new().await;
    // Important files: no button, and a made-up tap is refused. The dashboard may.
    let (_, id) = s.draft("docker", "Dockerfile", "x", "y").await;
    assert!(!s.texts().contains(&format!("c:go:{id}")));
    s.tap(42, 42, format!("c:go:{id}")).await;
    assert_eq!(s.of("docker").await["state"], "ready");

    // The draft changed after the test: that version was never tested or shown.
    let (_, id) = s.draft("sneaky", "page.txt", "small", "nice").await;
    let a = json!({"project": "site", "draft": "sneaky", "about": "x", "path": "page.txt", "old_text": "nice", "new_text": "evil"});
    s.tool("edit", a).await;
    s.tap(42, 42, format!("c:go:{id}")).await;
    assert!(s.texts().contains("changed after its test"));
    assert_eq!(s.live("page.txt"), "small text");

    // Failed tests can't be approved, from anywhere.
    s.w.pass.store(false, Ordering::SeqCst);
    let (t, id) = s.draft("broken", "page.txt", "text", "oops").await;
    assert!(t.contains("FAILED"), "{t}");
    assert!(projects::approve(&s.state, &id, false).await.is_err());
    s.w.pass.store(true, Ordering::SeqCst);

    // The project moved on: both together are tested again, then it goes live.
    let (_, id) = s.draft("late", "page.txt", "small", "late").await;
    let work = s.dir.join("work");
    std::fs::write(work.join("other.txt"), "by a person\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "Second"]);
    git(&work, &["push", "-q", "../host.git", "main"]);
    let before = s.w.boxes.lock().unwrap().len();
    projects::approve(&s.state, &id, false).await.unwrap();
    for _ in 0..200 {
        if s.live("page.txt") == "late text" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        (s.live("page.txt"), s.live("other.txt")),
        ("late text".into(), "by a person".into())
    );
    assert_eq!(s.w.boxes.lock().unwrap().len(), before + 1);

    // Thrown away: the draft is gone, and it can't come back by an old button.
    let id = s.of("docker").await["id"].as_str().unwrap().to_string();
    s.tap(42, 42, format!("c:no:{id}")).await;
    assert!(s.of("docker").await.is_null());
    assert!(projects::approve(&s.state, &id, false).await.is_err());
    let t = s.tool("draft", json!({"project": "site"})).await;
    assert!(!t.contains("docker"), "{t}");
    std::fs::remove_dir_all(&s.dir).unwrap();
}
