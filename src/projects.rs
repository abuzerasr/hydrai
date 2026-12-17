//! Projects: the owner's code that agents may work on, and what happens to a
//! change they prepared.
//!
//! An agent writes a draft (`drafts.rs`). `check` tests it in a closed box
//! (`test_box.rs`). When that went well, the owner is asked: in the dashboard,
//! and with buttons in their own private Telegram bot. Only that yes puts a
//! change live. No agent, key or app can give it: the dashboard needs the admin
//! sign-in, and a tap counts only from a person the bot is for.
//!
//! Live means: pushed to the project's branch, exactly as it was tested. What
//! runs the project then picks it up as after any other push. With a health
//! address, Hydrai watches for ten minutes and takes the change back when the
//! project stops answering.

use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::app::AppState;
use crate::channels::{allowed, send_md, tg};
use crate::drafts::CHECK_WAIT;
use crate::model::Resource;
use crate::test_box::{saved_image, valid_image, Job};
use crate::workshop::{valid_branch, valid_name};

pub const PROJECT: &str = "project";
pub const CHANGE: &str = "change";
const SYNC_EVERY: u64 = 300;
const LOOK_EVERY: u64 = 15;
const WATCH_SECS: i64 = 600;
/// This many bad looks in a row (three minutes) and the change is taken back.
const BAD_LOOKS: u64 = 12;
/// Tools find these when they need to download something again.
const LOCKS: &[&str] = &[
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "cargo.toml",
    "cargo.lock",
    "requirements.txt",
    "pyproject.toml",
    "poetry.lock",
    "uv.lock",
    "pipfile.lock",
    "go.mod",
    "go.sum",
    "composer.json",
    "composer.lock",
    "gemfile",
    "gemfile.lock",
];
/// Parts of a path that make a change worth a closer look.
const CAREFUL: &[&str] = &[
    "dockerfile",
    "compose",
    ".github/",
    ".gitlab-ci",
    ".env",
    "migration",
    "auth",
    "login",
    "session",
    "secret",
    "crypto",
    "password",
    "permission",
    "payment",
    "deploy",
    "test",
    "spec.",
];

static ONE_BOX: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
/// Held while a change goes from one state to the next, so two taps are one.
static STEP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn validate(name: &str, spec: &Value) -> Result<(), String> {
    if !valid_name(name) {
        return Err("project name: up to 40 small letters, digits, '-' or '_'".into());
    }
    let url = reqwest::Url::parse(spec["url"].as_str().unwrap_or("")).map_err(|_| "a project needs its git address (https://…)")?;
    if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none() {
        return Err("the git address must start with https://".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("put the token in its own field, not in the address".into());
    }
    if spec["branch"].as_str().is_some_and(|b| !valid_branch(b)) {
        return Err("that branch name can't be used".into());
    }
    if spec["image"].as_str().is_some_and(|i| !i.is_empty() && !valid_image(i)) {
        return Err("that image name can't be used".into());
    }
    if spec["health"]
        .as_str()
        .is_some_and(|h| !h.is_empty() && !h.starts_with("https://") && !h.starts_with("http://"))
    {
        return Err("the health address must start with https:// or http://".into());
    }
    Ok(())
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("").trim()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// One job for the projects service.
async fn ask(state: &AppState, op: &str, body: Value) -> Result<Vec<u8>, String> {
    let Some((url, token)) = &state.neighbours.projects else {
        return Err("working on projects is not turned on in this install".into());
    };
    let r = state
        .http
        .post(format!("{url}/project/{op}"))
        .bearer_auth(token)
        .json(&body)
        .timeout(Duration::from_secs(330))
        .send()
        .await
        .map_err(|_| "the projects service isn't answering".to_string())?;
    let ok = r.status().is_success();
    let b = r.bytes().await.map_err(|_| "the projects service stopped answering".to_string())?;
    if ok {
        return Ok(b.to_vec());
    }
    let v: Value = serde_json::from_slice(&b).unwrap_or_default();
    Err(v["error"]["message"].as_str().unwrap_or("the projects service refused").to_string())
}

async fn job(state: &AppState, op: &str, p: &Resource, more: Value) -> Result<Value, String> {
    let mut body = json!({"project": p.name, "url": p.spec["url"], "user": p.spec["user"],
        "branch": p.str("branch").filter(|b| !b.is_empty()).unwrap_or("main"), "token": p.secret("token")});
    for (k, v) in more.as_object().into_iter().flatten() {
        body[k] = v.clone();
    }
    serde_json::from_slice(&ask(state, op, body).await?).map_err(|_| "the projects service answered oddly".into())
}

pub async fn sync(state: &AppState, p: &Resource) -> Value {
    let r = match job(state, "sync", p, json!({})).await {
        Ok(v) => json!({"at": now(), "commit": v["commit"]}),
        Err(e) => json!({"at": now(), "error": e}),
    };
    state.store.put_setting(&format!("project:{}", p.name), r.clone()).await.ok();
    r
}

pub async fn removed(state: &AppState, name: &str) {
    ask(state, "remove", json!({"project": name})).await.ok();
    for c in changes(state).await {
        if c.spec["project"] == name {
            state.store.delete_resource(CHANGE, &c.name).await.ok();
        }
    }
    state.store.put_setting(&format!("project:{name}"), Value::Null).await.ok();
    state.store.put_setting(&format!("box:{name}"), Value::Null).await.ok();
}

pub async fn project(state: &AppState, name: &str) -> Option<Resource> {
    let p = state.store.resource(PROJECT, name).await.ok().flatten()?;
    p.enabled.then_some(p)
}

async fn changes(state: &AppState) -> Vec<Resource> {
    state.store.resources(CHANGE).await.unwrap_or_default()
}

async fn change(state: &AppState, id: &str) -> Option<Resource> {
    state.store.resource(CHANGE, id).await.ok().flatten()
}

async fn save(state: &AppState, c: &Resource) {
    if let Err(e) = state.store.put_resource(c.clone()).await {
        tracing::warn!(error = %e, "couldn't save a change");
    }
    state.emit(json!({"type": "change", "id": c.name, "project": c.spec["project"], "state": c.spec["state"]}));
}

async fn set(state: &AppState, c: &mut Resource, st: &str, note: &str) {
    c.spec["state"] = json!(st);
    c.spec["note"] = json!(note);
    c.spec["at"] = json!(now());
    save(state, c).await;
}

/// Files the owner should have looked at before saying yes.
fn careful(p: &Resource, files: &Value) -> Vec<String> {
    let own: Vec<String> = text(&p.spec, "careful")
        .lines()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    files
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["path"].as_str())
        .filter(|f| {
            let low = f.to_lowercase();
            low.ends_with(".sh") || is_lock(&low) || CAREFUL.iter().any(|w| low.contains(w)) || own.iter().any(|w| low.contains(w.as_str()))
        })
        .map(str::to_string)
        .collect()
}

fn is_lock(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    LOCKS.contains(&name.as_str())
}

// ───────────────────────── testing ─────────────────────────

/// `hydrai__code_check` for a project from the Projects page.
pub async fn check(state: &AppState, p: &Resource, args: &Value) -> Result<String, String> {
    let draft = text(args, "draft");
    let info = job(state, "info", p, json!({"draft": draft})).await?;
    let same = |c: &&Resource| c.spec["project"] == p.name.as_str() && c.spec["draft"] == draft;
    let step = STEP.lock().await;
    let mut id = None;
    for c in changes(state).await.iter().filter(same) {
        match text(&c.spec, "state") {
            "publishing" | "watching" => return Err("that draft is being put live right now".into()),
            "live" | "undone" => {}
            // The same version again: its result still counts, or is on its way.
            _ if c.spec["commit"] == info["commit"] && c.spec["state"] != "failed" => id = Some(c.name.clone()),
            _ => {
                state.store.delete_resource(CHANGE, &c.name).await.ok();
            }
        }
    }
    let id = match id {
        Some(id) => id,
        None => {
            let mut c = Resource {
                kind: CHANGE.into(),
                name: uuid::Uuid::new_v4().simple().to_string()[..16].into(),
                spec: json!({"project": p.name, "draft": draft, "created": now()}),
                secrets: Default::default(),
                enabled: true,
            };
            start_test(state, p, &mut c, info).await;
            c.name
        }
    };
    drop(step);
    let end = tokio::time::Instant::now() + CHECK_WAIT;
    loop {
        let c = change(state, &id).await.ok_or("that draft was thrown away")?;
        let out = text(&c.spec, "output");
        let tail: String = out.chars().skip(out.chars().count().saturating_sub(8000)).collect();
        match text(&c.spec, "state") {
            "testing" => {}
            "failed" => return Ok(format!("Tests FAILED. {}\n{tail}", text(&c.spec, "note"))),
            _ if c.spec["tested"] == true => return Ok("Tests passed. The owner was asked to approve it.".into()),
            _ => return Ok(format!("{} Say clearly that the draft was not tested.", text(&c.spec, "note"))),
        }
        if tokio::time::Instant::now() >= end {
            return Ok("The tests are still running. Say so; the owner is asked to approve it when they pass.".into());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Note the draft as it is now and test it in the background.
async fn start_test(state: &AppState, p: &Resource, c: &mut Resource, info: Value) {
    for k in ["commit", "base", "about", "files"] {
        c.spec[k] = info[k].clone();
    }
    c.spec["careful"] = json!(careful(p, &info["files"]));
    c.spec["tested"] = json!(false);
    c.spec["output"] = json!("");
    set(state, c, "testing", "").await;
    tokio::spawn(test_later(state.clone(), p.clone(), c.name.clone()));
}

/// Boxed, because a test can end in publishing, and that in another test.
fn test_later(state: AppState, p: Resource, id: String) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move { test(&state, &p, &id).await })
}

async fn test(state: &AppState, p: &Resource, id: &str) {
    let Some(c) = change(state, id).await else { return };
    let result = match tests_of(state, p) {
        Err(why) => Ok((None, why.to_string())),
        Ok(()) => {
            let _one = ONE_BOX.acquire().await;
            in_box(state, p, &c.spec).await.map(|(ok, out)| (Some(ok), out))
        }
    };
    let _step = STEP.lock().await;
    // Thrown away or changed meanwhile: this result is about something else.
    let Some(mut c) = change(state, id)
        .await
        .filter(|n| n.spec["commit"] == c.spec["commit"] && n.spec["state"] == "testing")
    else {
        return;
    };
    let approved = c.spec["approved"] == true;
    match result {
        Ok((Some(true), out)) => {
            c.spec["output"] = json!(out);
            c.spec["tested"] = json!(true);
            set(state, &mut c, "ready", "").await;
        }
        Ok((None, why)) => set(state, &mut c, "ready", &why).await,
        Ok((Some(false), out)) => {
            c.spec["output"] = json!(out);
            set(state, &mut c, "failed", "").await;
        }
        Err(e) => set(state, &mut c, "failed", &format!("The tests could not run: {e}.")).await,
    }
    if c.spec["state"] == "ready" && approved {
        // The owner said yes before the project moved on; the same change, tested again.
        return publish(state, p, &mut c).await;
    }
    if c.spec["state"] == "ready" {
        offer(state, &c).await;
    } else if approved {
        c.spec["approved"] = json!(false);
        save(state, &c).await;
        let t = "Not put live: the project changed in the meantime, and together the tests fail. Ask for the change again.";
        tell(state, &format!("❌ **{}**\n\n{t}", p.name)).await;
    }
}

fn tests_of(state: &AppState, p: &Resource) -> Result<(), &'static str> {
    if text(&p.spec, "test").is_empty() || text(&p.spec, "image").is_empty() {
        Err("This project has no tests set up.")
    } else if state.neighbours.docker.is_none() {
        Err("The test box needs the Docker helper, which is off in this install.")
    } else {
        Ok(())
    }
}

async fn run_box(state: &AppState, j: &Job, tar: Vec<u8>) -> Result<Value, String> {
    use base64::Engine;
    let h = state.neighbours.docker.as_ref().ok_or("the Docker helper is off")?;
    let head = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(j).unwrap_or_default());
    let r = state
        .http
        .post(format!("{}/box", h.url))
        .bearer_auth(&h.token)
        .header("x-hydrai-box", head)
        .body(tar)
        .timeout(Duration::from_secs(j.minutes * 60 + 3600))
        .send()
        .await
        .map_err(|_| "the Docker helper isn't answering".to_string())?;
    let ok = r.status().is_success();
    let v: Value = r.json().await.unwrap_or_default();
    if ok {
        Ok(v)
    } else {
        Err(v["error"].as_str().unwrap_or("the test box didn't start").to_string())
    }
}

/// Passed or not, and what the tests printed.
async fn in_box(state: &AppState, p: &Resource, c: &Value) -> Result<(bool, String), String> {
    let (image, prepare) = (text(&p.spec, "image"), text(&p.spec, "prepare"));
    let mut j = Job {
        image: image.into(),
        command: text(&p.spec, "test").into(),
        memory_gb: p.spec["memory_gb"].as_u64().unwrap_or(2).clamp(1, 64),
        minutes: p.spec["minutes"].as_u64().unwrap_or(20).clamp(1, 120),
        remove: vec![],
        save: None,
    };
    let tar = |commit: Value| ask(state, "tar", json!({"project": p.name, "commit": commit}));
    if prepare.is_empty() {
        let v = run_box(state, &j, tar(c["commit"].clone()).await?).await?;
        return Ok((v["passed"] == true, text(&v, "output").into()));
    }
    let key = format!("box:{}", p.name);
    let how = hex::encode(Sha256::digest(format!("{image}\n{prepare}\n{}", text(&p.spec, "url"))));
    let between = |from: Value, to: Value| ask(state, "between", json!({"project": p.name, "from": from, "to": to}));
    let saved = state.store.setting(&key).await.ok().flatten().unwrap_or_default();
    let mut fresh = false;
    if saved["how"] == how.as_str() {
        // Still good unless the project itself needs other downloads since.
        if let Ok(b) = between(saved["commit"].clone(), c["base"].clone()).await {
            let v: Value = serde_json::from_slice(&b).unwrap_or_default();
            fresh = v["changed"]
                .as_array()
                .is_some_and(|f| !f.iter().filter_map(|f| f.as_str()).any(is_lock));
        }
    }
    let mut from = saved["commit"].clone();
    for _ in 0..2 {
        if !fresh {
            // With the project's own code, never the draft's: this step has the internet.
            let prep = Job {
                command: prepare.into(),
                save: Some(p.name.clone()),
                minutes: 60,
                ..j.clone()
            };
            let v = run_box(state, &prep, tar(c["base"].clone()).await?).await?;
            if v["passed"] != true {
                return Err(format!("preparing the test box failed:\n{}", text(&v, "output")));
            }
            from = c["base"].clone();
            state.store.put_setting(&key, json!({"how": how, "commit": from})).await.ok();
        }
        let gone = between(from.clone(), c["commit"].clone()).await?;
        let gone: Value = serde_json::from_slice(&gone).unwrap_or_default();
        j.image = saved_image(&p.name);
        j.remove = gone["gone"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str().map(str::to_string))
            .collect();
        let v = run_box(state, &j, tar(c["commit"].clone()).await?).await?;
        if v["missing"] == true {
            fresh = false; // someone cleaned up Docker's images
            continue;
        }
        return Ok((v["passed"] == true, text(&v, "output").into()));
    }
    Err("the prepared test box is missing".into())
}

// ───────────────────────── asking the owner ─────────────────────────

/// The owner's private Telegram bot and their chat with it.
async fn owner_chat(state: &AppState) -> Option<(Resource, i64)> {
    let mut all: Vec<Resource> = state.store.resources("channel").await.ok()?;
    all.retain(|c| c.enabled && c.str("type") == Some("telegram") && private(c));
    all.sort_by_key(|c| c.spec["helper"] != true);
    for c in all {
        let known = state.store.setting(&format!("owner_chat:{}", c.name)).await.ok().flatten();
        let id = known.and_then(|v| v.as_i64()).or_else(|| {
            c.spec["allowed_users"]
                .as_array()?
                .iter()
                .find_map(|u| u.as_i64().or_else(|| u.as_str()?.parse().ok()))
        });
        if let Some(id) = id {
            return Some((c, id));
        }
    }
    None
}

/// A bot that is only for the people on its list.
fn private(ch: &Resource) -> bool {
    (ch.spec["mine"] == true || ch.spec["helper"] == true) && ch.spec["allowed_users"].as_array().is_some_and(|u| !u.is_empty())
}

/// Remember where the owner talks to their bot, to write there first.
pub async fn seen_owner(state: &AppState, ch: &Resource, msg: &Value) {
    let from = msg["from"]["id"].as_i64().unwrap_or(0);
    let user = msg["from"]["username"].as_str().unwrap_or("");
    if msg["chat"]["type"] != "private" || !private(ch) || !allowed(ch, &[&from.to_string(), user]) {
        return;
    }
    let key = format!("owner_chat:{}", ch.name);
    if state.store.setting(&key).await.ok().flatten() != Some(json!(from)) {
        state.store.put_setting(&key, json!(from)).await.ok();
    }
}

async fn tell(state: &AppState, t: &str) {
    if let Some((ch, chat)) = owner_chat(state).await {
        send_md(state, &ch, json!({"chat_id": chat}), t).await;
    }
}

async fn offer(state: &AppState, c: &Resource) {
    let Some((ch, chat)) = owner_chat(state).await else { return };
    let files: Vec<&Value> = c.spec["files"].as_array().into_iter().flatten().collect();
    let mut t = format!(
        "🛠 **{}: a change is ready**\n\n{}\n",
        text(&c.spec, "project"),
        text(&c.spec, "about").replace(['*', '`', '_', '['], "")
    );
    for f in files.iter().take(8) {
        t.push_str(&format!(
            "\n📄 `{}` (+{} −{})",
            text(f, "path").replace('`', ""),
            f["add"],
            f["del"]
        ));
    }
    if files.len() > 8 {
        t.push_str(&format!("\n… and {} more files", files.len() - 8));
    }
    t.push_str(if c.spec["tested"] == true {
        "\n\n✅ Tests passed"
    } else {
        "\n\n🟡 Not tested"
    });
    let no = json!({"text": "🗑 Throw away", "callback_data": format!("c:no:{}", c.name)});
    let mut row = vec![no];
    if c.spec["careful"].as_array().is_some_and(|f| !f.is_empty()) {
        t.push_str("\n\n⚠️ It touches an important part (like sign-in, settings or tests). Look at it on Hydrai's Projects page and approve it there.");
    } else {
        t.push_str("\n\nNot live yet.");
        row.insert(
            0,
            json!({"text": "✅ Approve", "callback_data": format!("c:go:{}", c.name), "style": "success"}),
        );
    }
    send_md(state, &ch, json!({"chat_id": chat, "reply_markup": {"inline_keyboard": [row]}}), &t).await;
}

/// A tap on one of our buttons. True: it was ours.
pub async fn tapped(state: &AppState, ch: &Resource, cq: &Value) -> bool {
    let Some((mv, id)) = cq["data"].as_str().and_then(|d| d.strip_prefix("c:")?.split_once(':')) else {
        return false;
    };
    let from = cq["from"]["id"].as_i64().unwrap_or(0);
    let user = cq["from"]["username"].as_str().unwrap_or("");
    let chat = cq["message"]["chat"]["id"].as_i64().unwrap_or(0);
    // Their own private chat with the bot, never a group where others can tap.
    let ok = from != 0 && chat == from && private(ch) && allowed(ch, &[&from.to_string(), user]);
    let answer = json!({"callback_query_id": cq["id"], "text": if ok { "" } else { "Not allowed" }});
    tg(state, ch, "answerCallbackQuery", answer).await.ok();
    if !ok {
        return true;
    }
    let gone = json!({"chat_id": chat, "message_id": cq["message"]["message_id"], "reply_markup": {"inline_keyboard": []}});
    tg(state, ch, "editMessageReplyMarkup", gone).await.ok();
    let say = match mv {
        "go" => match approve(state, id, true).await {
            Ok(()) => "⏳ Putting it live. I'll write when it's done.".to_string(),
            Err(e) => format!("❌ Not put live: {e}"),
        },
        "no" => match drop_change(state, id).await {
            Ok(()) => "🗑 Thrown away. Nothing was changed.".to_string(),
            Err(e) => format!("❌ {e}"),
        },
        _ => return true,
    };
    send_md(state, ch, json!({"chat_id": chat}), &say).await;
    // Said yes but it has to wait: here are the buttons again.
    if say.contains("still watching") {
        if let Some(c) = change(state, id).await {
            offer(state, &c).await;
        }
    }
    true
}

// ───────────────────────── after the owner's yes ─────────────────────────

pub async fn drop_change(state: &AppState, id: &str) -> Result<(), String> {
    let _step = STEP.lock().await;
    let c = change(state, id).await.ok_or("that change is gone already")?;
    match text(&c.spec, "state") {
        "publishing" | "watching" => return Err("it is being put live right now".into()),
        "live" | "undone" => {}
        _ => {
            ask(state, "drop", json!({"project": c.spec["project"], "draft": c.spec["draft"]})).await?;
        }
    }
    state.store.delete_resource(CHANGE, id).await.map_err(|e| e.to_string())?;
    state.store.audit("change.drop", json!({"change": id})).await.ok();
    state.emit(json!({"type": "change", "id": id, "state": "gone"}));
    Ok(())
}

/// Test it once more (after a failure that wasn't the change's fault).
pub async fn again(state: &AppState, id: &str) -> Result<(), String> {
    let _step = STEP.lock().await;
    let mut c = change(state, id).await.ok_or("that change is gone")?;
    if !matches!(text(&c.spec, "state"), "failed" | "ready") {
        return Err("it can't be tested now".into());
    }
    let p = project(state, text(&c.spec, "project"))
        .await
        .ok_or("that project is off or gone")?;
    let info = job(state, "info", &p, json!({"draft": c.spec["draft"]})).await?;
    c.spec["approved"] = json!(false);
    start_test(state, &p, &mut c, info).await;
    Ok(())
}

/// The owner's yes. From Telegram only for changes that need no closer look.
pub async fn approve(state: &AppState, id: &str, from_telegram: bool) -> Result<(), String> {
    let _step = STEP.lock().await;
    let mut c = change(state, id).await.ok_or("that change is gone")?;
    if c.spec["state"] != "ready" {
        return Err("it isn't waiting for approval any more".into());
    }
    if from_telegram && c.spec["careful"].as_array().is_some_and(|f| !f.is_empty()) {
        return Err("it touches an important part; look at it on the Projects page".into());
    }
    let p = project(state, text(&c.spec, "project"))
        .await
        .ok_or("that project is off or gone")?;
    // One at a time, or nobody could tell which of two changes broke the project.
    for o in changes(state).await {
        if o.spec["project"] == p.name.as_str() && matches!(text(&o.spec, "state"), "publishing" | "watching") {
            let left = (WATCH_SECS - (now() - o.spec["pushed"].as_i64().unwrap_or(now()))).max(60) / 60;
            return Err(format!(
                "Hydrai is still watching the change before it. Try again in about {left} minutes"
            ));
        }
    }
    // What is approved is what was shown, not what an agent made of the draft since.
    let info = job(state, "info", &p, json!({"draft": c.spec["draft"]})).await?;
    if info["commit"] != c.spec["commit"] {
        return Err("the draft was changed after its test; have it tested again".into());
    }
    if !healthy(state, &p).await.unwrap_or(true) {
        return Err(
            "the project isn't answering at its health address right now, so Hydrai couldn't tell whether the change breaks it".into(),
        );
    }
    state
        .store
        .audit(
            "change.approve",
            json!({"change": id, "project": p.name, "commit": c.spec["commit"], "telegram": from_telegram}),
        )
        .await
        .ok();
    c.spec["approved"] = json!(true);
    set(state, &mut c, "publishing", "").await;
    let state = state.clone();
    tokio::spawn(async move {
        let _step = STEP.lock().await;
        publish(&state, &p, &mut c).await;
    });
    Ok(())
}

/// Push an approved change (with STEP held).
async fn publish(state: &AppState, p: &Resource, c: &mut Resource) {
    let fail = |e: String| format!("❌ **{}: not put live**\n\n{e}", p.name);
    let info = match job(state, "rebase", p, json!({"draft": c.spec["draft"]})).await {
        Ok(i) => i,
        Err(e) => {
            c.spec["approved"] = json!(false);
            set(state, c, "failed", &e).await;
            return tell(state, &fail(e)).await;
        }
    };
    if info["commit"] != c.spec["commit"] {
        // The project moved on: test the two together, then come back here.
        return start_test(state, p, c, info).await;
    }
    // Noted first: if Hydrai itself is what gets updated, it goes on watching after its restart.
    c.spec["pushed"] = json!(now());
    c.spec["bad"] = json!(0);
    set(state, c, "watching", "").await;
    if let Err(e) = job(state, "push", p, json!({"commit": c.spec["commit"]})).await {
        c.spec["approved"] = json!(false);
        set(state, c, "ready", &e).await;
        return tell(state, &fail(e)).await;
    }
    ask(state, "drop", json!({"project": p.name, "draft": c.spec["draft"]})).await.ok();
    if text(&p.spec, "health").is_empty() {
        set(state, c, "live", "Pushed. There is no health address, so Hydrai didn't watch it.").await;
        tell(
            state,
            &format!(
                "🟢 **{}: sent**\n\n{}\n\nI can't see whether it runs well: this project has no health address.",
                p.name,
                text(&c.spec, "about")
            ),
        )
        .await;
    }
}

/// Does the project answer? None: it has no health address.
async fn healthy(state: &AppState, p: &Resource) -> Option<bool> {
    let url = p.str("health").filter(|h| !h.is_empty())?;
    let r = state.http.get(url).timeout(Duration::from_secs(8)).send().await;
    Some(r.is_ok_and(|r| r.status().is_success()))
}

async fn look_after(state: &AppState, mut c: Resource) {
    let _step = STEP.lock().await;
    let name = text(&c.spec, "project").to_string();
    let Some(p) = project(state, &name).await else {
        return set(state, &mut c, "live", "The project was switched off while Hydrai was watching.").await;
    };
    let about = text(&c.spec, "about").to_string();
    let good = healthy(state, &p).await.unwrap_or(true);
    let bad = if good { 0 } else { c.spec["bad"].as_u64().unwrap_or(0) + 1 };
    if bad >= BAD_LOOKS {
        return match job(state, "undo", &p, json!({"commit": c.spec["commit"]})).await {
            Ok(_) => {
                set(
                    state,
                    &mut c,
                    "undone",
                    "The project stopped answering, so the change was taken back.",
                )
                .await;
                tell(state, &format!("↩️ **{name}: taken back**\n\n{about}\n\nThe project stopped answering, so I undid the change. Check in a few minutes that it answers again.")).await;
            }
            Err(e) => {
                set(
                    state,
                    &mut c,
                    "live",
                    &format!("The project stopped answering, but the change could not be taken back: {e}"),
                )
                .await;
                tell(
                    state,
                    &format!("🔴 **{name}: not answering**\n\n{about}\n\nI could not take the change back: {e}. Please look at it now."),
                )
                .await;
            }
        };
    }
    if good && now() - c.spec["pushed"].as_i64().unwrap_or(0) >= WATCH_SECS {
        set(state, &mut c, "live", "").await;
        return tell(
            state,
            &format!("🟢 **{name}: live**\n\n{about}\n\nTen minutes later the project still answers well."),
        )
        .await;
    }
    if c.spec["bad"] != bad {
        c.spec["bad"] = json!(bad);
        save(state, &c).await;
    }
}

/// Keeps the copies fresh, watches what just went live, and tidies up.
pub async fn keep(state: AppState) {
    if state.neighbours.projects.is_none() {
        return;
    }
    for mut c in changes(&state).await {
        if matches!(text(&c.spec, "state"), "testing" | "publishing") {
            c.spec["approved"] = json!(false);
            set(&state, &mut c, "failed", "Hydrai was restarted in the middle of it. Test it again.").await;
        }
    }
    let mut tick = tokio::time::interval(Duration::from_secs(LOOK_EVERY));
    let mut n = 0;
    loop {
        tick.tick().await;
        for c in changes(&state).await {
            match text(&c.spec, "state") {
                "watching" => look_after(&state, c).await,
                "live" | "undone" if now() - c.spec["at"].as_i64().unwrap_or(0) > 30 * 86_400 => {
                    state.store.delete_resource(CHANGE, &c.name).await.ok();
                }
                _ => {}
            }
        }
        if n % (SYNC_EVERY / LOOK_EVERY) == 0 {
            for p in state.store.resources(PROJECT).await.unwrap_or_default() {
                if p.enabled {
                    sync(&state, &p).await;
                }
            }
        }
        n += 1;
    }
}

// ───────────────────────── the dashboard ─────────────────────────

/// Everything the Projects page shows.
pub async fn overview(state: &AppState) -> Value {
    let mut projects = Vec::new();
    for p in state.store.resources(PROJECT).await.unwrap_or_default() {
        let mut v = serde_json::to_value(crate::model::ResourceView::from(&p)).unwrap_or_default();
        v["sync"] = state
            .store
            .setting(&format!("project:{}", p.name))
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        projects.push(v);
    }
    let mut all: Vec<Value> = changes(state)
        .await
        .into_iter()
        .map(|c| {
            let mut v = c.spec;
            v["id"] = json!(c.name);
            v.as_object_mut().map(|o| o.remove("output"));
            v
        })
        .collect();
    all.sort_by_key(|c| -c["at"].as_i64().unwrap_or(0));
    let helper = state.store.resources("agent").await.unwrap_or_default();
    let helper = helper.iter().find(|a| {
        a.spec["tools"]
            .as_array()
            .is_some_and(|t| t.iter().any(|t| t.as_str().is_some_and(|t| t.starts_with(crate::code::PREFIX))))
    });
    json!({"on": state.neighbours.projects.is_some(), "box": state.neighbours.docker.is_some(),
        "telegram": owner_chat(state).await.map(|(c, _)| c.name), "agent": helper.map(|a| a.name.clone()),
        "projects": projects, "changes": all})
}

/// One change with everything it does and what its tests said.
pub async fn detail(state: &AppState, id: &str) -> Option<Value> {
    let c = change(state, id).await?;
    let args = json!({"project": c.spec["project"], "draft": c.spec["draft"]});
    // Once it is live the draft is gone, and the project's history has it.
    let diff = match crate::code::ask_runner(state, "draft", &args, Duration::from_secs(30)).await {
        Ok(d) => d,
        Err(_) => {
            let args = json!({"project": c.spec["project"], "commit": c.spec["commit"]});
            crate::code::ask_runner(state, "change", &args, Duration::from_secs(30))
                .await
                .unwrap_or_default()
        }
    };
    let mut v = c.spec;
    v["id"] = json!(c.name);
    v["diff"] = json!(diff);
    Some(v)
}

/// The agent that works on projects, ready to use.
pub fn agent_spec(model: &str) -> Value {
    json!({"role": "the code helper for the owner's projects: answers questions about the code and its history, and prepares fixes and changes as tested drafts; it can't put anything live",
        "model": model, "tools": [format!("{}*", crate::code::PREFIX)], "max_steps": 30,
        "instructions": include_str!("code_helper.txt")})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_settings_are_checked() {
        let ok = json!({"url": "https://github.com/me/app", "branch": "main", "image": "node:24"});
        assert!(validate("app", &ok).is_ok());
        for (name, more) in [
            ("App", json!({})),
            ("../x", json!({})),
            ("app", json!({"url": "file:///etc"})),
            ("app", json!({"url": "ext::sh -c id"})),
            ("app", json!({"url": "https://me:token@github.com/me/app"})),
            ("app", json!({"branch": "--upload-pack=x"})),
            ("app", json!({"branch": "a..b"})),
            ("app", json!({"image": "x;rm"})),
            ("app", json!({"health": "file:///x"})),
        ] {
            let mut s = ok.clone();
            for (k, v) in more.as_object().unwrap() {
                s[k] = v.clone();
            }
            assert!(validate(name, &s).is_err() || (more == json!({}) && name == "app"), "{name} {more}");
        }
    }

    #[test]
    fn important_files_are_noticed() {
        let p = Resource {
            kind: PROJECT.into(),
            name: "app".into(),
            spec: json!({"careful": "billing/\n"}),
            secrets: Default::default(),
            enabled: true,
        };
        let f = |p: &str| json!([{"path": p}]);
        for x in [
            "Dockerfile",
            "src/Login.tsx",
            "a/package.json",
            ".github/workflows/x.yml",
            "run.sh",
            "src/billing/x.py",
            "tests/a.rs",
        ] {
            assert_eq!(careful(&p, &f(x)).len(), 1, "{x}");
        }
        for x in ["ui/Home.svelte", "README.md", "src/colors.css"] {
            assert!(careful(&p, &f(x)).is_empty(), "{x}");
        }
    }
}
