//! Work desks: one app saves where the work stands, another goes on from it.
//! Checks above all who may reach a desk, and that files stay with it.

use std::sync::Arc;

use base64::Engine;
use serde_json::{json, Value};

use hydrai::app::{router, AppState};
use hydrai::desks;
use hydrai::files;
use hydrai::limits::MemLimiter;
use hydrai::model::ApiKey;
use hydrai::store::MemStore;

const ADMIN: &str = "admin-token-for-tests-0123456789";
/// One white pixel.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGP4DwABAQEAsyRVDQAAAABJRU5ErkJggg==";

fn png() -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(PNG).unwrap()
}

fn state() -> AppState {
    AppState::new(Arc::new(MemStore::default()), Arc::new(MemLimiter::default()), ADMIN.into())
}

async fn serve(app: axum::Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{a}")
}

async fn admin(main: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
    let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
    let r = reqwest::Client::new().request(m, format!("{main}/api/v1{path}"));
    let r = r.bearer_auth(ADMIN).json(&body).send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

async fn key(s: &AppState, main: &str, name: &str) -> ApiKey {
    // Only "ask an agent": the desk switch alone must be enough for desks.
    let (st, k) = admin(main, "POST", "/keys", json!({"name": name, "allowed_tools": ["hydrai__ask_agent"]})).await;
    assert_eq!(st, 201, "{k}");
    let id = k["info"]["id"].as_str().unwrap().to_string();
    s.store.keys().await.unwrap().into_iter().find(|k| k.id.to_string() == id).unwrap()
}

fn text(v: &Value) -> String {
    v["content"][0]["text"].as_str().unwrap_or("").to_string()
}

#[tokio::test]
async fn save_then_resume_shows_newest_summary_and_next() {
    let s = state();
    let a = desks::save(
        &s,
        "Claude",
        Some("Launch video"),
        "Script written, calm voice",
        Some("Make the video in Gemini"),
        vec![],
    )
    .await
    .unwrap();
    assert!(a.starts_with("Saved on desk «Launch video»."), "{a}");
    assert!(a.contains(desks::DROP_HINT), "an app without files learns where they go");
    desks::save(&s, "Gemini", None, "Video made, 8 seconds", Some("Add subtitles"), vec![])
        .await
        .unwrap();
    let r = desks::resume(&s, None).await.unwrap();
    assert!(r.contains("Desk «Launch video» (open). Worked on by Claude, Gemini."), "{r}");
    assert!(r.contains("Now: Video made, 8 seconds"), "{r}");
    assert!(r.contains("Next: Add subtitles"), "{r}");
    assert!(r.contains("- Claude, "), "the earlier step is one line: {r}");
    assert!(
        desks::save(&s, "x", None, "   ", None, vec![]).await.is_err(),
        "a summary is needed"
    );
}

#[tokio::test]
async fn resume_without_title_opens_last_used_open_desk() {
    let s = state();
    desks::save(&s, "Claude", Some("Logo"), "Three ideas", None, vec![]).await.unwrap();
    desks::save(&s, "Claude", Some("Landing page"), "Hero text done", None, vec![])
        .await
        .unwrap();
    let r = desks::resume(&s, None).await.unwrap();
    assert!(r.starts_with("Desk «Landing page»"), "{r}");
    assert!(r.contains("Other open desks: «Logo»."), "{r}");
    // A new step on the older desk makes it the one used last.
    desks::save(&s, "Researcher", Some("logo"), "Picked the blue one", None, vec![])
        .await
        .unwrap();
    assert!(desks::resume(&s, None).await.unwrap().starts_with("Desk «Logo»"));
}

#[tokio::test]
async fn resume_with_no_open_desk_says_how_to_start() {
    let s = state();
    let r = desks::resume(&s, None).await.unwrap();
    assert!(r.contains("No open desk yet") && r.contains("put this on my Hydrai desk"), "{r}");
    let e = desks::resume(&s, Some("nothing like it")).await.unwrap_err();
    assert!(e.contains("No desk is called «nothing like it»"), "{e}");
}

#[tokio::test]
async fn exact_title_beats_contains_and_ambiguous_lists_both() {
    let s = state();
    for t in ["Shop ad", "Shop ad v2", "Logo"] {
        desks::save(&s, "Claude", Some(t), &format!("about {t}"), None, vec![])
            .await
            .unwrap();
    }
    assert!(desks::resume(&s, Some("SHOP AD")).await.unwrap().starts_with("Desk «Shop ad» "));
    let e = desks::resume(&s, Some("ad")).await.unwrap_err();
    assert!(
        e.contains("More than one desk fits") && e.contains("«Shop ad»") && e.contains("«Shop ad v2»"),
        "{e}"
    );
    let e = desks::save(&s, "Claude", Some("ad"), "x", None, vec![]).await.unwrap_err();
    assert!(e.contains("More than one desk fits"), "a save never guesses either: {e}");
    assert!(desks::resume(&s, Some("v2")).await.unwrap().starts_with("Desk «Shop ad v2»"));
}

#[tokio::test]
async fn resume_shows_10_older_entries_as_one_line_and_counts_the_rest() {
    let s = state();
    for i in 1..=13 {
        desks::save(&s, "Claude", Some("Long one"), &format!("step {i}\nmore words"), None, vec![])
            .await
            .unwrap();
    }
    let r = desks::resume(&s, None).await.unwrap();
    let earlier = r.split("Earlier (newest first):").nth(1).unwrap();
    assert_eq!(earlier.lines().filter(|l| l.starts_with("- Claude")).count(), 10, "{r}");
    assert!(r.contains("(and 2 earlier steps)"), "{r}");
    assert!(r.contains("Now: step 13"), "{r}");
    assert!(!earlier.contains("more words"), "one line each: {r}");
}

#[tokio::test]
async fn file_link_is_copied_and_old_link_still_opens() {
    let s = state();
    let main = serve(router(s.clone(), 1 << 20)).await;
    let door = serve(hydrai::door::router(s.clone())).await;
    let day = files::save(&s, "cat.png", &png()).await.unwrap();
    let a = desks::save(&s, "Gemini", Some("Cats"), "A red cat", None, vec![day.clone()])
        .await
        .unwrap();
    assert!(a.contains("1 file(s) are on the desk now") && !a.contains(desks::DROP_HINT), "{a}");
    let r = desks::resume(&s, None).await.unwrap();
    let desk = files::mentioned(&r).into_iter().find(|l| l.on_desk()).expect("a desk link");
    assert_eq!(desk.name(), "cat.png");
    assert!(r.contains(&format!("- cat.png: {}", desk.path())), "a bare link, no address: {r}");
    let http = reqwest::Client::new();
    let get = |base: &str, p: String| http.get(format!("{base}{p}")).bearer_auth(ADMIN).send();
    assert_eq!(get(&main, desk.path()).await.unwrap().status(), 200);
    assert_eq!(get(&main, day.path()).await.unwrap().status(), 200, "the old link still works");
    assert_eq!(get(&door, desk.path()).await.unwrap().status(), 404, "never at the front door");
    // An app with desks can look at it with open_file; one without can't.
    let o = files::open(&s, &format!("http://x{}", desk.path()), true).await;
    assert_eq!(o["content"][1]["type"], "image", "{o}");
    let o = files::open(&s, &desk.path(), false).await;
    assert_eq!((o["isError"].as_bool(), text(&o)), (Some(true), desks::OFF.to_string()));
    // A desk link in a job or an answer carries nothing.
    assert!(files::as_parts(&s, &format!("look at {}", desk.path())).await.is_empty());
    let a = files::result(&s, format!("here {}", desk.path()), files::Show::Small).await;
    assert_eq!(a["content"].as_array().unwrap().len(), 1, "no picture attached: {a}");
}

/// Desk files open only for the dashboard or a key with desks switched on,
/// even on Hydrai's own address.
#[tokio::test]
async fn desk_file_needs_dashboard_or_switched_key() {
    let s = state();
    let main = serve(router(s.clone(), 1 << 20)).await;
    let l = files::save_on_desk(&s, "cat.png", &png(), files::MAX_DESK_FILE).await.unwrap();
    let url = format!("{main}{}", l.path());
    let http = reqwest::Client::new();
    assert_eq!(http.get(&url).send().await.unwrap().status(), 404, "no one");
    let (_, k) = admin(&main, "POST", "/keys", json!({"name": "agent", "allowed_tools": ["*"]})).await;
    let secret = k["key"].as_str().unwrap();
    assert_eq!(
        http.get(&url).bearer_auth(secret).send().await.unwrap().status(),
        404,
        "a key without desks"
    );
    let id = k["info"]["id"].as_str().unwrap();
    admin(&main, "PUT", &format!("/desks/keys/{id}"), json!({"on": true})).await;
    assert_eq!(
        http.get(&url).bearer_auth(secret).send().await.unwrap().status(),
        200,
        "a key with desks"
    );
    assert_eq!(http.get(&url).bearer_auth(ADMIN).send().await.unwrap().status(), 200, "the owner");
}

/// Each desk owns its files: deleting one never takes a file from another,
/// and a desk takes all of its files when it goes, also of old dropped steps.
#[tokio::test]
async fn each_desk_owns_its_files() {
    let s = state();
    let main = serve(router(s.clone(), 1 << 20)).await;
    let day = files::save(&s, "cat.png", &png()).await.unwrap();
    desks::save(&s, "Claude", Some("A"), "first", None, vec![day]).await.unwrap();
    let desk_link = |t: String| files::mentioned(&t).into_iter().find(|l| l.on_desk()).unwrap();
    let on_a = desk_link(desks::resume(&s, Some("A")).await.unwrap());
    desks::save(&s, "Claude", Some("B"), "same cat", None, vec![on_a.clone()])
        .await
        .unwrap();
    let on_b = desk_link(desks::resume(&s, Some("B")).await.unwrap());
    assert_ne!(on_a, on_b, "a copy");
    async fn id_of(s: &AppState, t: &str) -> String {
        desks::all(s).await.into_iter().find(|d| d.str("title") == Some(t)).unwrap().name
    }
    let a_id = id_of(&s, "A").await;
    admin(&main, "DELETE", &format!("/desks/{a_id}"), Value::Null).await;
    let get = |l: &files::Link| reqwest::Client::new().get(format!("{main}{}", l.path())).bearer_auth(ADMIN).send();
    assert_eq!(get(&on_a).await.unwrap().status(), 404);
    assert_eq!(get(&on_b).await.unwrap().status(), 200, "B keeps its file");
    // 200 more steps push the file's step out; deleting B still takes the file.
    for i in 0..201 {
        desks::save(&s, "Claude", Some("B"), &format!("step {i}"), None, vec![])
            .await
            .unwrap();
    }
    let b_id = id_of(&s, "B").await;
    admin(&main, "DELETE", &format!("/desks/{b_id}"), Value::Null).await;
    assert_eq!(get(&on_b).await.unwrap().status(), 404, "no file left behind");
}

#[tokio::test]
async fn expired_link_saves_text_and_names_the_missing_file() {
    let s = state();
    let gone = files::mentioned(&format!("/f/{}/old.png", "Z".repeat(32)));
    let a = desks::save(&s, "Claude", Some("Old"), "Text still counts", None, gone)
        .await
        .unwrap();
    assert!(a.contains("Saved on desk «Old».") && a.contains("Could not add old.png"), "{a}");
    assert!(desks::resume(&s, None).await.unwrap().contains("Now: Text still counts"));
}

#[tokio::test]
async fn desk_space_full_says_so_and_saves_text() {
    let s = state();
    s.files.set_desk_room(10);
    let day = files::save(&s, "cat.png", &png()).await.unwrap();
    let a = desks::save(&s, "Claude", Some("Full"), "No room", None, vec![day]).await.unwrap();
    assert!(a.contains("Could not add cat.png") && a.contains("the desks are full"), "{a}");
    assert!(desks::resume(&s, None).await.unwrap().contains("Now: No room"));
    let big = files::save_on_desk(&s, "a.png", &png(), 10).await.unwrap_err();
    assert!(big.contains("too big"), "{big}");
}

#[tokio::test]
async fn done_desk_files_pruned_after_30_days() {
    let s = state();
    let main = serve(router(s.clone(), 1 << 20)).await;
    let day = files::save(&s, "cat.png", &png()).await.unwrap();
    desks::save(&s, "Claude", Some("Old work"), "Finished", None, vec![day])
        .await
        .unwrap();
    let id = desks::all(&s).await[0].name.clone();
    assert_eq!(
        admin(&main, "PATCH", &format!("/desks/{id}"), json!({"status": "done"})).await.0,
        200
    );
    assert_eq!(desks::prune(&s).await, 0, "done today: files stay");
    let mut d = s.store.resource(desks::KIND, &id).await.unwrap().unwrap();
    d.spec["done_at"] = json!((chrono::Utc::now() - chrono::Duration::days(31)).to_rfc3339());
    s.store.put_resource(d).await.unwrap();
    let link = files::mentioned(&desks::resume(&s, Some("Old work")).await.unwrap())
        .into_iter()
        .find(|l| l.on_desk())
        .unwrap();
    assert_eq!(desks::prune(&s).await, 1);
    let r = reqwest::Client::new()
        .get(format!("{main}{}", link.path()))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    assert!(desks::resume(&s, Some("Old work")).await.unwrap().contains("were removed"));
}

#[tokio::test]
async fn mcp_desk_tools_hidden_and_refused_without_flag() {
    let s = state();
    let main = serve(router(s.clone(), 1 << 20)).await;
    let k = key(&s, &main, "matrix-key").await;
    let names = |v: Vec<Value>| v.iter().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert!(!names(hydrai::mcp::list_tools(&s, &k).await).iter().any(|n| n.contains("desk")));
    let r = hydrai::mcp::call_tool(&s, &k, "hydrai__desk_continue", json!({}), "t").await;
    assert_eq!(r["isError"], true);
    assert_eq!(text(&r), desks::OFF);
    // Switched on: listed, and saves under the key's name.
    let (st, _) = admin(&main, "PUT", &format!("/desks/keys/{}", k.id), json!({"on": true})).await;
    assert_eq!(st, 200);
    let n = names(hydrai::mcp::list_tools(&s, &k).await);
    assert!(
        n.contains(&"hydrai__desk_save".into()) && n.contains(&"hydrai__desk_continue".into()),
        "{n:?}"
    );
    let r = hydrai::mcp::call_tool(&s, &k, "hydrai__desk_save", json!({"summary": "From an agent", "desk": "A"}), "t").await;
    assert_eq!(r["isError"], false, "{r}");
    let r = hydrai::mcp::call_tool(&s, &k, "hydrai__desk_continue", json!({}), "t").await;
    assert!(text(&r).contains("Worked on by matrix-key."), "{r}");
    // And off again.
    admin(&main, "PUT", &format!("/desks/keys/{}", k.id), json!({"on": false})).await;
    let r = hydrai::mcp::call_tool(&s, &k, "hydrai__desk_continue", json!({}), "t").await;
    assert_eq!(r["isError"], true);
}

/// A built-in agent works on the key of whoever asked it: without the switch
/// on that key, the agent can't reach desks either.
#[tokio::test]
async fn builtin_agent_on_asker_key_without_flag_cannot_reach_desks() {
    let s = state();
    let main = serve(router(s.clone(), 1 << 20)).await;
    let with = key(&s, &main, "claude").await;
    let without = key(&s, &main, "app-without").await;
    desks::set_allowed(&s, with.id, true).await.unwrap();
    desks::save(&s, "Claude Code", Some("Server notes"), "Secret server details", None, vec![])
        .await
        .unwrap();
    // What an agent's tool loop calls, on the asker's key.
    let r = hydrai::mcp::call_tool(&s, &without, "hydrai__desk_continue", json!({}), "agent:helper").await;
    assert_eq!(r["isError"], true);
    assert!(!text(&r).contains("Secret"));
    let r = hydrai::mcp::call_tool(&s, &with, "hydrai__desk_continue", json!({}), "agent:helper").await;
    assert!(text(&r).contains("Secret server details"));
}

#[tokio::test]
async fn admin_desk_routes_round_trip() {
    let s = state();
    let main = serve(router(s.clone(), 1 << 20)).await;
    let (st, d) = admin(&main, "POST", "/desks", json!({"title": "Ad"})).await;
    assert_eq!(st, 200, "{d}");
    assert_eq!(
        admin(&main, "POST", "/desks", json!({"title": "ad"})).await.0,
        400,
        "one title once"
    );
    let id = d["id"].as_str().unwrap();
    let r = reqwest::Client::new()
        .post(format!("{main}/api/v1/desks/{id}/files/my cat.png"))
        .bearer_auth(ADMIN)
        .body(png())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let path = r.json::<Value>().await.unwrap()["path"].as_str().unwrap().to_string();
    let (_, v) = admin(&main, "GET", &format!("/desks/{id}"), Value::Null).await;
    assert_eq!(v["file_list"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["entries"][0]["by"], "Owner");
    assert_eq!(v["entries"][0]["summary"], "Added my-cat.png");
    let (_, l) = admin(&main, "GET", "/desks", Value::Null).await;
    assert_eq!(l["desks"][0]["files"], 1);
    assert!(l["space"]["used"].as_u64().unwrap() > 0);
    let shown = reqwest::Client::new()
        .get(format!("{main}{path}"))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap();
    assert_eq!(shown.status(), 200);
    admin(&main, "POST", "/desks", json!({"title": "Other"})).await;
    let (st, _) = admin(&main, "PATCH", &format!("/desks/{id}"), json!({"title": "other"})).await;
    assert_eq!(st, 400, "two desks never share a title");
    let (_, v) = admin(
        &main,
        "PATCH",
        &format!("/desks/{id}"),
        json!({"status": "done", "title": "Ad final"}),
    )
    .await;
    assert_eq!((v["status"].as_str(), v["title"].as_str()), (Some("done"), Some("Ad final")));
    assert_eq!(admin(&main, "DELETE", &format!("/desks/{id}"), Value::Null).await.0, 200);
    let gone = reqwest::Client::new()
        .get(format!("{main}{path}"))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404, "its files went too");
    assert_eq!(admin(&main, "GET", &format!("/desks/{id}"), Value::Null).await.0, 404);
}
