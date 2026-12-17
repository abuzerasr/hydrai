//! Work desks: one place for a piece of work that moves between apps.
//!
//! The owner talks in one app, makes a picture in another and goes on in a
//! third. Each app keeps its own chat, so on a desk the app writes where the
//! work stands, what comes next and which files belong to it. Any other app
//! or agent with desks switched on says "continue my Hydrai desk" and reads it.
//!
//! A desk is a resource of kind `desk`. Who may use desks is a list of keys
//! (setting `desk_keys`): a front-door app's key, an outside agent's
//! `caller_key`, or any other key the owner switched on. A built-in agent
//! works on the key of whoever asked it, so an app without desks can't reach
//! them through an agent either.

use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::app::AppState;
use crate::error::AdminError;
use crate::files::{self, Link};
use crate::model::{ApiKey, Resource};

pub const KIND: &str = "desk";
const KEYS: &str = "desk_keys";
const MAX_SUMMARY: usize = 4_000;
const MAX_NEXT: usize = 1_000;
const MAX_TITLE: usize = 80;
/// Entries a desk keeps; the oldest go first.
const MAX_ENTRIES: usize = 200;
const SHOWN_ENTRIES: usize = 10;
const SHOWN_FILES: usize = 10;
const SHOWN_OTHERS: usize = 5;
/// A done desk keeps its files this long.
const DONE_KEEPS: i64 = 30;

/// Saves on desks one at a time, so two apps saving at once both land.
static WRITING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub const OFF: &str = "Desks are off for this app. The owner can turn them on in Hydrai.";
pub const DROP_HINT: &str = "To add a picture or video from here, drop it on the desk in the Hydrai dashboard → Desks.";

// ───────────────────────── who may ─────────────────────────

async fn desk_keys(state: &AppState) -> Vec<String> {
    let v = state.store.setting(KEYS).await.ok().flatten().unwrap_or(json!([]));
    serde_json::from_value(v).unwrap_or_default()
}

/// May this key use desks? The Playground (the owner at the dashboard) may.
pub async fn allowed(state: &AppState, key: &ApiKey) -> bool {
    key.id.is_nil() || desk_keys(state).await.contains(&key.id.to_string())
}

/// May whoever sent these headers download a desk file? The owner's
/// dashboard, or a Hydrai key with desks switched on.
pub async fn may_fetch(state: &AppState, headers: &axum::http::HeaderMap) -> bool {
    let admin = crate::auth::presented_key(headers).is_some_and(|t| crate::crypto::constant_time_eq(&t, &state.admin_token));
    if admin || crate::admin::has_session(state, headers) {
        return true;
    }
    match crate::auth::authenticate(state, headers, crate::model::ApiKind::Openai).await {
        Ok(k) => !k.id.is_nil() && allowed(state, &k).await,
        Err(_) => false,
    }
}

/// Switch desks on or off for one key.
pub async fn set_allowed(state: &AppState, key: Uuid, on: bool) -> anyhow::Result<()> {
    let _w = WRITING.lock().await;
    let mut all = desk_keys(state).await;
    all.retain(|k| *k != key.to_string());
    if on {
        all.push(key.to_string());
    }
    state.store.put_setting(KEYS, json!(all)).await
}

// ───────────────────────── a desk ─────────────────────────

fn now() -> String {
    Utc::now().to_rfc3339()
}

fn when(at: &str) -> String {
    DateTime::parse_from_rfc3339(at).map_or_else(|_| at.to_string(), |t| t.format("%Y-%m-%d %H:%M UTC").to_string())
}

fn cut(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        return s.to_string();
    }
    format!("{}…", s.chars().take(n).collect::<String>().trim_end())
}

fn title_of(d: &Resource) -> &str {
    d.str("title").unwrap_or(&d.name)
}

fn open(d: &Resource) -> bool {
    d.str("status") != Some("done")
}

fn entries(d: &Resource) -> Vec<Value> {
    d.spec["entries"].as_array().cloned().unwrap_or_default()
}

/// Every desk, the one changed last first.
pub async fn all(state: &AppState) -> Vec<Resource> {
    let mut v = state.store.resources(KIND).await.unwrap_or_default();
    v.sort_by(|a, b| b.str("updated_at").cmp(&a.str("updated_at")));
    v
}

pub enum Pick {
    One(Resource),
    Many(Vec<String>),
    None,
}

/// No title: the open desk used last. A title: that desk (any case), else
/// the open desks whose title holds it.
pub async fn pick(state: &AppState, title: Option<&str>) -> Pick {
    let desks = all(state).await;
    let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) else {
        return desks.into_iter().find(open).map_or(Pick::None, Pick::One);
    };
    let t = t.to_lowercase();
    if let Some(d) = desks.iter().find(|d| title_of(d).to_lowercase() == t) {
        return Pick::One(d.clone());
    }
    let mut near: Vec<Resource> = desks
        .into_iter()
        .filter(|d| open(d) && title_of(d).to_lowercase().contains(&t))
        .collect();
    match near.len() {
        0 => Pick::None,
        1 => Pick::One(near.remove(0)),
        _ => Pick::Many(near.iter().map(|d| title_of(d).to_string()).collect()),
    }
}

fn many(titles: &[String]) -> String {
    format!(
        "More than one desk fits: {}. Say which one.",
        titles.iter().map(|t| format!("«{t}»")).collect::<Vec<_>>().join(", ")
    )
}

fn new_desk(title: &str) -> Resource {
    let at = now();
    Resource {
        kind: KIND.into(),
        name: crate::door::random_id()[..12].to_lowercase(),
        spec: json!({"title": cut(title, MAX_TITLE), "status": "open", "created_at": at, "updated_at": at, "entries": []}),
        secrets: Default::default(),
        enabled: true,
    }
}

/// A title from the first words of a summary.
fn title_from(summary: &str) -> String {
    let words: Vec<&str> = summary.split_whitespace().take(6).collect();
    let t = words.join(" ");
    let t = t.trim_end_matches(['.', ',', ':', ';', '!', '?']);
    if t.is_empty() {
        "My work".into()
    } else {
        cut(t, MAX_TITLE)
    }
}

/// Add one step to a desk (a new desk when no title fits). The answer says
/// where it went and which files could not come along.
pub async fn save(
    state: &AppState,
    by: &str,
    title: Option<&str>,
    summary: &str,
    next: Option<&str>,
    links: Vec<Link>,
) -> Result<String, String> {
    let summary = summary.trim();
    if summary.is_empty() {
        return Err("summary is required: write where the work stands, so another app can go on without this chat".into());
    }
    if summary.chars().count() > MAX_SUMMARY {
        return Err(format!("the summary is too long (at most {MAX_SUMMARY} characters)"));
    }
    let next = next.map(str::trim).filter(|n| !n.is_empty());
    if next.is_some_and(|n| n.chars().count() > MAX_NEXT) {
        return Err(format!("next is too long (at most {MAX_NEXT} characters)"));
    }
    let _w = WRITING.lock().await;
    let title = title.map(str::trim).filter(|t| !t.is_empty());
    let desk = match pick(state, title).await {
        Pick::One(d) => d,
        Pick::Many(t) => return Err(many(&t)),
        Pick::None => new_desk(&title.map_or_else(|| title_from(summary), str::to_string)),
    };
    let (mut kept, mut missed) = (Vec::new(), Vec::new());
    for l in &links {
        match files::to_desk(state, l).await {
            Ok(d) => kept.push(d.path()),
            Err(e) => missed.push(format!("Could not add {}: {e}.", l.name())),
        }
    }
    let mut out = step(state, desk, by, summary, next, kept).await?;
    for m in missed {
        out += &format!("\n{m}");
    }
    if links.is_empty() {
        out += &format!("\n{DROP_HINT}");
    }
    Ok(out)
}

/// Write one step on this desk. The caller holds `WRITING`.
async fn step(
    state: &AppState,
    mut desk: Resource,
    by: &str,
    summary: &str,
    next: Option<&str>,
    kept: Vec<String>,
) -> Result<String, String> {
    let at = now();
    let mut list = entries(&desk);
    list.push(json!({"by": by, "at": at, "summary": summary, "next": next, "files": kept}));
    let dropped = list.len().saturating_sub(MAX_ENTRIES);
    if dropped > 0 {
        list.drain(..dropped);
        desk.spec["dropped"] = json!(desk.spec["dropped"].as_u64().unwrap_or(0) + dropped as u64);
    }
    desk.spec["entries"] = json!(list);
    // Every file the desk ever got, also of steps dropped above: the desk
    // deletes them when it goes.
    let mut all_files: Vec<Value> = desk.spec["files"].as_array().cloned().unwrap_or_default();
    all_files.extend(kept.iter().map(|k| json!(k)));
    desk.spec["files"] = json!(all_files);
    desk.spec["updated_at"] = json!(at);
    desk.spec["last_by"] = json!(by);
    if desk.str("status") == Some("done") {
        // Working on it again.
        desk.spec["status"] = json!("open");
        desk.spec["done_at"] = Value::Null;
    }
    let name = title_of(&desk).to_string();
    state.store.put_resource(desk).await.map_err(|e| {
        tracing::warn!(error = %e, "could not save a desk");
        "Hydrai could not save the desk".to_string()
    })?;
    let mut out = format!("Saved on desk «{name}».");
    if !kept.is_empty() {
        out += &format!(" {} file(s) are on the desk now.", kept.len());
    }
    Ok(out)
}

/// The desk as another app needs it to go on: short.
pub async fn resume(state: &AppState, title: Option<&str>) -> Result<String, String> {
    let desk = match pick(state, title).await {
        Pick::One(d) => d,
        Pick::Many(t) => return Err(many(&t)),
        Pick::None if title.is_some_and(|t| !t.trim().is_empty()) => {
            return Err(format!(
                "No desk is called «{}». Open desks: {}.",
                title.unwrap_or("").trim(),
                others(state, None).await.unwrap_or_else(|| "none".into())
            ))
        }
        Pick::None => {
            return Ok("No open desk yet. Say \"put this on my Hydrai desk\" to start one, and Hydrai keeps it for the next app.".into())
        }
    };
    let list = entries(&desk);
    let mut by: Vec<String> = Vec::new();
    for e in &list {
        let b = e["by"].as_str().unwrap_or("?").to_string();
        if !by.contains(&b) {
            by.push(b);
        }
    }
    let status = if open(&desk) { "open" } else { "done" };
    let mut out = format!("Desk «{}» ({status}). Worked on by {}.", title_of(&desk), by.join(", "));
    if let Some(last) = list.last() {
        out += &format!(
            "\nLast step: {} by {}.\n\nNow: {}",
            when(last["at"].as_str().unwrap_or("")),
            last["by"].as_str().unwrap_or("?"),
            last["summary"].as_str().unwrap_or("")
        );
        if let Some(n) = last["next"].as_str().filter(|n| !n.is_empty()) {
            out += &format!("\nNext: {n}");
        }
    }
    let earlier: Vec<&Value> = list.iter().rev().skip(1).collect();
    if !earlier.is_empty() {
        out += "\n\nEarlier (newest first):";
        for e in earlier.iter().take(SHOWN_ENTRIES) {
            let line = e["summary"].as_str().unwrap_or("").lines().next().unwrap_or("");
            out += &format!(
                "\n- {}, {}: {}",
                e["by"].as_str().unwrap_or("?"),
                when(e["at"].as_str().unwrap_or("")),
                cut(line, 140)
            );
        }
        let more = earlier.len().saturating_sub(SHOWN_ENTRIES) as u64 + desk.spec["dropped"].as_u64().unwrap_or(0);
        if more > 0 {
            out += &format!("\n(and {more} earlier steps)");
        }
    }
    let mut paths: Vec<String> = Vec::new();
    for e in list.iter().rev() {
        for f in e["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !paths.iter().any(|p| p == f) {
                paths.push(f.to_string());
            }
        }
    }
    if desk.spec["files_gone"] == true {
        out += "\n\nThe files of this desk were removed (it was done for more than 30 days).";
    } else if !paths.is_empty() {
        // Bare links: they open nothing on the internet, only through Hydrai.
        out += "\n\nFiles (look at one with open_file; agents fetch it from Hydrai with their key; the owner sees them in Hydrai → Desks):";
        for p in paths.iter().take(SHOWN_FILES) {
            let name = p.rsplit('/').next().unwrap_or(p);
            out += &format!("\n- {name}: {p}");
        }
        if paths.len() > SHOWN_FILES {
            out += &format!("\n(and {} older files)", paths.len() - SHOWN_FILES);
        }
    }
    if let Some(o) = others(state, Some(&desk.name)).await {
        out += &format!("\n\nOther open desks: {o}.");
    }
    Ok(out)
}

async fn others(state: &AppState, not: Option<&str>) -> Option<String> {
    let t: Vec<String> = all(state)
        .await
        .iter()
        .filter(|d| open(d) && Some(d.name.as_str()) != not)
        .take(SHOWN_OTHERS)
        .map(|d| format!("«{}»", title_of(d)))
        .collect();
    (!t.is_empty()).then(|| t.join(", "))
}

fn desk_links(d: &Resource) -> Vec<Link> {
    let mut out: Vec<Link> = Vec::new();
    let listed = d.spec["files"].as_array().cloned().unwrap_or_default();
    let in_steps = entries(d)
        .into_iter()
        .flat_map(|e| e["files"].as_array().cloned().unwrap_or_default());
    for f in listed.into_iter().chain(in_steps) {
        for l in files::mentioned(f.as_str().unwrap_or("")).into_iter().filter(Link::on_desk) {
            if !out.contains(&l) {
                out.push(l);
            }
        }
    }
    out
}

/// Desks done for more than 30 days lose their files; the text stays.
pub async fn prune(state: &AppState) -> usize {
    let mut n = 0;
    let limit = Utc::now() - chrono::Duration::days(DONE_KEEPS);
    for seen in all(state).await {
        let old = seen
            .str("done_at")
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .is_some_and(|t| t < limit);
        if open(&seen) || !old || seen.spec["files_gone"] == true {
            continue;
        }
        let _w = WRITING.lock().await;
        // Read it again under the lock: a save may have opened it meanwhile.
        let Ok(Some(mut d)) = state.store.resource(KIND, &seen.name).await else {
            continue;
        };
        if open(&d) {
            continue;
        }
        for l in desk_links(&d) {
            state.files.remove(&l).await;
            n += 1;
        }
        d.spec["files_gone"] = json!(true);
        state.store.put_resource(d).await.ok();
    }
    n
}

/// Clean up now and then, next to the one-day files.
pub fn keep_tidy(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(6 * 3600));
        loop {
            tick.tick().await;
            prune(&state).await;
        }
    });
}

// ───────────────────────── the owner's side (admin API) ─────────────────────────

pub fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/desks", get(list).post(create))
        .route("/desks/keys", get(keys))
        .route("/desks/keys/{id}", put(set_key))
        .route("/desks/{id}", get(show).patch(change).delete(remove))
        .route(
            "/desks/{id}/files/{name}",
            post(drop_file).layer(DefaultBodyLimit::max(files::MAX_DESK_FILE + 1024)),
        )
}

fn view(d: &Resource) -> Value {
    let list = entries(d);
    json!({
        "id": d.name, "title": title_of(d), "status": if open(d) { "open" } else { "done" },
        "created_at": d.spec["created_at"], "updated_at": d.spec["updated_at"], "done_at": d.spec["done_at"],
        "last_by": d.spec["last_by"], "files": desk_links(d).len(), "steps": list.len(),
        "files_gone": d.spec["files_gone"] == true,
    })
}

async fn list(State(state): State<AppState>) -> Json<Value> {
    let desks: Vec<Value> = all(&state).await.iter().map(view).collect();
    let used = state.files.desk_space().await;
    Json(json!({"desks": desks, "space": {"used": used, "room": files::DESK_ROOM}}))
}

#[derive(Deserialize)]
struct NewDesk {
    title: String,
}

async fn create(State(state): State<AppState>, Json(b): Json<NewDesk>) -> Result<Json<Value>, AdminError> {
    let t = b.title.trim();
    if t.is_empty() {
        return Err(AdminError::bad("a desk needs a title"));
    }
    let _w = WRITING.lock().await;
    if all(&state).await.iter().any(|d| title_of(d).eq_ignore_ascii_case(t)) {
        return Err(AdminError::bad("a desk with this title is there already"));
    }
    let d = new_desk(t);
    state.store.put_resource(d.clone()).await?;
    Ok(Json(view(&d)))
}

async fn find(state: &AppState, id: &str) -> Result<Resource, AdminError> {
    state.store.resource(KIND, id).await?.ok_or_else(AdminError::not_found)
}

async fn show(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, AdminError> {
    let d = find(&state, &id).await?;
    let mut v = view(&d);
    v["entries"] = json!(entries(&d));
    let mut files = Vec::new();
    for l in desk_links(&d).iter().rev() {
        if !files.iter().any(|f: &Value| f["path"] == l.path()) {
            files.push(json!({"name": l.name(), "path": l.path()}));
        }
    }
    v["file_list"] = json!(files);
    Ok(Json(v))
}

#[derive(Deserialize)]
struct Change {
    title: Option<String>,
    status: Option<String>,
}

async fn change(State(state): State<AppState>, Path(id): Path<String>, Json(b): Json<Change>) -> Result<Json<Value>, AdminError> {
    let _w = WRITING.lock().await;
    let mut d = find(&state, &id).await?;
    if let Some(t) = b.title.as_deref().map(str::trim) {
        if t.is_empty() {
            return Err(AdminError::bad("a desk needs a title"));
        }
        if all(&state)
            .await
            .iter()
            .any(|o| o.name != d.name && title_of(o).eq_ignore_ascii_case(t))
        {
            return Err(AdminError::bad("a desk with this title is there already"));
        }
        d.spec["title"] = json!(cut(t, MAX_TITLE));
    }
    match b.status.as_deref() {
        None => {}
        Some("done") if open(&d) => {
            d.spec["status"] = json!("done");
            d.spec["done_at"] = json!(now());
        }
        Some("open") => {
            d.spec["status"] = json!("open");
            d.spec["done_at"] = Value::Null;
        }
        Some("done") => {}
        Some(_) => return Err(AdminError::bad("status is open or done")),
    }
    state.store.put_resource(d.clone()).await?;
    Ok(Json(view(&d)))
}

async fn remove(State(state): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, AdminError> {
    let _w = WRITING.lock().await;
    let d = find(&state, &id).await?;
    for l in desk_links(&d) {
        state.files.remove(&l).await;
    }
    state.store.delete_resource(KIND, &id).await?;
    state.store.audit("desk.delete", json!({"desk": id})).await.ok();
    Ok(Json(json!({"ok": true})))
}

async fn drop_file(
    State(state): State<AppState>,
    Path((id, name)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<Value>, AdminError> {
    let _w = WRITING.lock().await;
    let d = find(&state, &id).await?;
    let l = files::save_on_desk(&state, &name, &body, files::MAX_DESK_FILE)
        .await
        .map_err(AdminError::bad)?;
    let summary = format!("Added {}", l.name());
    // This very desk, by its id; and no file left behind when that fails.
    if let Err(e) = step(&state, d, "Owner", &summary, None, vec![l.path()]).await {
        state.files.remove(&l).await;
        return Err(AdminError::bad(e));
    }
    Ok(Json(json!({"name": l.name(), "path": l.path()})))
}

async fn keys(State(state): State<AppState>) -> Json<Value> {
    Json(json!({"keys": desk_keys(&state).await}))
}

#[derive(Deserialize)]
struct On {
    on: bool,
}

async fn set_key(State(state): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<On>) -> Result<Json<Value>, AdminError> {
    if !state.store.keys().await?.iter().any(|k| k.id == id) {
        return Err(AdminError::not_found());
    }
    set_allowed(&state, id, b.on).await?;
    Ok(Json(json!({"ok": true})))
}

// ───────────────────────── the tools ─────────────────────────

pub const SAVE: &str = "desk_save";
pub const RESUME: &str = "desk_continue";

/// The two desk tools, their names after `prefix` (`""` at the front door,
/// `hydrai__` for agents). `gives_files`: the app hands files to tools (ChatGPT).
pub fn tools(prefix: &str, gives_files: bool) -> Vec<Value> {
    let mut save = json!({
        "name": format!("{prefix}{SAVE}"), "title": "Put on my Hydrai desk",
        "description": "Use when the user says \"put this on my Hydrai desk\", \"save where we are\" or wants to go on in another app. Saves where the work stands on the owner's work desk, so any other app or agent can continue it. Write the summary yourself: the next app can't see this chat.",
        "inputSchema": {"type": "object", "required": ["summary"], "properties": {
            "summary": {"type": "string", "description": "Where the work stands now: what it is, what was decided, what is done. Short, but enough to go on without this chat."},
            "next": {"type": "string", "description": "The next step"},
            "desk": {"type": "string", "description": "The desk's title. Leave out for the desk used last; a new title starts a new desk."},
            "links": {"type": "array", "items": {"type": "string"}, "description": "Hydrai file links (from an agent's answer) that belong on the desk"}}},
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false},
    });
    if gives_files {
        save["inputSchema"]["properties"]["files"] = files::param_schema("Pictures or other files from this chat that belong on the desk.");
        save["_meta"] = json!({"openai/fileParams": ["files"]});
    }
    vec![
        save,
        json!({
            "name": format!("{prefix}{RESUME}"), "title": "Continue my Hydrai desk",
            "description": "Use when the user says \"continue my Hydrai desk\", \"go on from Hydrai\" or \"where were we\". Gives the work desk: where the work stands, the next step and its files, written by the user's other apps and agents.",
            "inputSchema": {"type": "object", "properties": {
                "desk": {"type": "string", "description": "The desk's title. Leave out for the desk used last."}}},
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "openWorldHint": false},
        }),
    ]
}

/// Run a desk tool (its name without prefix). `None`: not a desk tool.
pub async fn call(state: &AppState, key: &ApiKey, by: &str, tool: &str, args: &Value) -> Option<Value> {
    if tool != SAVE && tool != RESUME {
        return None;
    }
    let text = |k: &str| args[k].as_str().map(str::trim).filter(|s| !s.is_empty());
    let r = if !allowed(state, key).await {
        Err(OFF.to_string())
    } else if tool == RESUME {
        resume(state, text("desk")).await
    } else {
        match files::from_app(state, &args["files"]).await {
            Err(e) => Err(e),
            Ok(mut links) => {
                for l in args["links"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    links.extend(files::mentioned(l));
                }
                save(state, by, text("desk"), text("summary").unwrap_or(""), text("next"), links).await
            }
        }
    };
    Some(match r {
        Ok(t) => crate::mcp::text_result(t, false),
        Err(e) => crate::mcp::text_result(e, true),
    })
}
