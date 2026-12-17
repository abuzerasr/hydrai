//! Read-only code tools: real git, with secrets planted everywhere.

use std::path::{Path, PathBuf};
use std::process::Command;

use hydrai::code::run;
use serde_json::{json, Value};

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

const KEY: &str = "sk-live-abcdefghijklmnopqrst";

/// `app` (a normal clone) and `lib.git` (a bare one).
fn setup() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hydrai-code-{}", uuid::Uuid::new_v4()));
    let app = dir.join("app");
    std::fs::create_dir_all(app.join("src")).unwrap();
    git(&app, &["init", "-q"]);
    std::fs::write(
        app.join("src/main.rs"),
        format!("fn main() {{}}\nlet k = \"{KEY}\";\nfn login() {{}}\n"),
    )
    .unwrap();
    std::fs::write(app.join("prod.env"), "PASSWORD=committed-by-mistake\n").unwrap();
    git(&app, &["add", "-A"]);
    git(&app, &["commit", "-qm", "First version"]);
    std::fs::write(app.join("src/main.rs"), "fn main() { login() }\nfn login() {}\n").unwrap();
    git(&app, &["commit", "-qam", "Call the login"]);
    // Never committed: must stay invisible.
    std::fs::write(app.join(".env"), "TOKEN=never-committed\n").unwrap();
    std::fs::write(app.join("notes.txt"), "private notes\n").unwrap();
    git(&dir, &["clone", "-q", "--bare", "app", "lib.git"]);
    dir
}

async fn ok(dir: &Path, tool: &str, args: Value) -> String {
    run(dir, tool, &args).await.unwrap_or_else(|e| panic!("{tool}: {e}"))
}

#[tokio::test]
async fn reads_history_files_and_changes() {
    let d = setup();
    assert_eq!(ok(&d, "projects", json!({})).await, "app\nlib");
    for p in ["app", "lib"] {
        let h = ok(&d, "history", json!({"project": p})).await;
        assert!(
            h.contains("Call the login") && h.contains("First version") && h.contains("src/main.rs"),
            "{h}"
        );
        assert_eq!(ok(&d, "files", json!({"project": p})).await, "src/main.rs");
        let r = ok(&d, "read", json!({"project": p, "path": "src/main.rs", "from": 2})).await;
        assert!(r.contains("2  fn login() {}") && !r.contains("fn main"), "{r}");
        assert_eq!(ok(&d, "search", json!({"project": p, "text": "LOGIN()"})).await.lines().count(), 2);
        assert_eq!(
            ok(&d, "search", json!({"project": p, "text": "nothing like it"})).await,
            "Not found."
        );
    }
    let id = git(&d.join("app"), &["rev-parse", "--short", "HEAD"]);
    let c = ok(&d, "change", json!({"project": "app", "commit": id})).await;
    assert!(
        c.contains("+fn main() { login() }") && c.contains("[hidden]") && !c.contains(KEY),
        "{c}"
    );
    std::fs::remove_dir_all(d).unwrap();
}

#[tokio::test]
async fn nothing_secret_and_nothing_outside() {
    let d = setup();
    let first = git(&d.join("app"), &["rev-parse", "HEAD~1"]);
    let mut seen = String::new();
    for (tool, args) in [
        ("history", json!({"project": "app"})),
        ("change", json!({"project": "app", "commit": first})),
        ("files", json!({"project": "app"})),
        ("search", json!({"project": "app", "text": "PASSWORD"})),
        ("search", json!({"project": "app", "text": "TOKEN"})),
        ("search", json!({"project": "app", "text": "private"})),
    ] {
        seen += &ok(&d, tool, args).await;
    }
    for s in ["committed-by-mistake", "never-committed", "private notes", "prod.env", KEY] {
        assert!(!seen.contains(s), "{s} in {seen}");
    }
    for (tool, args) in [
        ("read", json!({"project": "app", "path": ".env"})),
        ("read", json!({"project": "app", "path": "prod.env"})),
        ("read", json!({"project": "app", "path": "notes.txt"})),
        ("read", json!({"project": "app", "path": "../app/src/main.rs"})),
        ("read", json!({"project": "app", "path": ".git/config"})),
        ("read", json!({"project": "app", "path": "/etc/passwd"})),
        ("read", json!({"project": "../", "path": "x"})),
        ("history", json!({"project": "app/.git"})),
        ("change", json!({"project": "app", "commit": "--output=/tmp/x"})),
        ("change", json!({"project": "app", "commit": "HEAD"})),
        ("write", json!({"project": "app", "path": "x"})),
    ] {
        assert!(run(&d, tool, &args).await.is_err(), "{tool} {args}");
    }
    // Options inside the text to find are just text.
    let r = ok(&d, "search", json!({"project": "app", "text": "--open-files-in-pager=id"})).await;
    assert_eq!(r, "Not found.");
    std::fs::remove_dir_all(d).unwrap();
}

#[tokio::test]
async fn drafts_stay_apart_from_the_project() {
    let d = setup();
    let drafts = d.join("the-drafts");
    let go = |tool: &'static str, args: Value| {
        let (d, drafts) = (d.clone(), drafts.clone());
        async move { hydrai::drafts::run(&d, &drafts, tool, &args).await }
    };
    assert!(go("can_edit", json!({})).await.is_err(), "off without a folder");
    std::fs::create_dir(&drafts).unwrap();
    for p in ["app", "lib"] {
        let repo = if p == "app" { d.join("app/.git") } else { d.join("lib.git") };
        let before = git(&repo, &["rev-parse", "HEAD"]);
        let e = |path: &str, more: Value| {
            let mut a = json!({"project": p, "draft": "greet", "about": "Say hello", "path": path});
            a.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            a
        };
        go(
            "edit",
            e("src/main.rs", json!({"old_text": "{ login() }", "new_text": "{ hello() }"})),
        )
        .await
        .unwrap();
        go("edit", e("docs/new.md", json!({"new_text": "Hi\n"}))).await.unwrap();
        let t = go("draft", json!({"project": p, "draft": "greet"})).await.unwrap();
        assert!(
            t.contains("Say hello") && t.contains("+fn main() { hello() }") && t.contains("docs/new.md"),
            "{t}"
        );
        let t = go("read", json!({"project": p, "draft": "greet", "path": "src/main.rs"}))
            .await
            .unwrap();
        assert!(t.contains("hello()"), "{t}");
        // The project didn't move, and has nothing new in it.
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), before);
        assert!(ok(&d, "read", json!({"project": p, "path": "src/main.rs"}))
            .await
            .contains("login()"));
        assert!(!ok(&d, "files", json!({"project": p})).await.contains("new.md"));
        for (path, more) in [
            ("src/main.rs", json!({"old_text": "nowhere", "new_text": "x"})),
            ("src/main.rs", json!({"old_text": "fn", "new_text": "x"})),
            ("src/main.rs", json!({"new_text": "x"})),
            ("src/main.rs", json!({"old_text": "hello()", "new_text": "[hidden]"})),
            ("prod.env", json!({"old_text": "PASSWORD", "new_text": "x"})),
            (".git/config", json!({"new_text": "x"})),
            ("../out", json!({"new_text": "x"})),
        ] {
            assert!(go("edit", e(path, more.clone())).await.is_err(), "{path} {more}");
        }
        go("edit", e("docs/new.md", json!({"delete": true}))).await.unwrap();
        let t = go("draft", json!({"project": p, "draft": "greet"})).await.unwrap();
        assert!(!t.contains("new.md"), "{t}");
    }
    for bad in ["../x", "A b", "-x", ""] {
        let a = json!({"project": "app", "draft": bad, "about": "x", "path": "a", "new_text": "x"});
        assert!(go("edit", a).await.is_err(), "{bad}");
    }
    // Five new ones a day; this project has one already.
    for i in 0..5 {
        let a = json!({"project": "app", "draft": format!("d{i}"), "about": "x", "path": "a", "new_text": "x"});
        assert_eq!(go("edit", a).await.is_ok(), i < 4, "{i}");
    }
    // Tests: none without a checker, then the checker's own words.
    let a = json!({"project": "app", "draft": "greet"});
    assert!(go("check", a.clone()).await.unwrap().contains("not tested"));
    std::fs::create_dir(d.join("checks")).unwrap();
    let id = format!("app-{}", git(&drafts.join("app.git"), &["rev-parse", "greet"]));
    let (note, result) = (drafts.join("wanted").join(&id), d.join("checks").join(&id));
    let checker = async {
        while !note.is_file() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        std::fs::write(&result, "failed\nboom in line 3\n").unwrap();
    };
    let (t, _) = tokio::join!(go("check", a), checker);
    let t = t.unwrap();
    assert!(t.contains("FAILED") && t.contains("boom"), "{t}");
    std::fs::remove_dir_all(&d).unwrap();
}
