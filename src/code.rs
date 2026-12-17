//! Read-only look at the owner's projects, for agents that answer questions
//! about code ("what changed this week?", "where is the login handled?").
//!
//! Projects are git repositories in one folder the runner sees (`/projects`,
//! read-only). Everything is read out of git's saved history, never from the
//! working folder: files that were never committed (`.env`, notes, builds)
//! can't be reached, nothing is written and nothing from a project is run.
//! Secret-looking files are left out and secret-looking text is masked.
//!
//! Changes are possible only as drafts, kept apart: see `drafts.rs`.
//!
//! The git part runs in the projects service (`workshop.rs`), or in the runner
//! for a folder the owner filled by hand; Hydrai asks it with its token.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::app::AppState;

pub const PREFIX: &str = "hydrai__code_";
const FOLDER: &str = "/projects";
const TIMEOUT: Duration = Duration::from_secs(20);
/// Most bytes read from git, and most characters given to the agent.
const MAX_READ: u64 = 4 << 20;
const MAX_TEXT: usize = 18_000;

// ───────────────────────── the tools ─────────────────────────

/// The tools, when the runner has projects to show.
pub async fn tools(state: &AppState) -> Vec<Value> {
    let Ok(list) = ask_runner(state, "projects", &json!({}), Duration::from_secs(2)).await else {
        return vec![];
    };
    if list.trim().is_empty() {
        return vec![];
    }
    let names = list.lines().collect::<Vec<_>>().join(", ");
    let project = json!({"type": "string", "description": format!("One of: {names}")});
    let path = |d: &str| json!({"type": "string", "description": d});
    let tool = |name: &str, text: &str, props: Value, required: Value| {
        json!({"name": format!("{PREFIX}{name}"), "description": text,
            "inputSchema": {"type": "object", "properties": props, "required": required},
            "annotations": {"readOnlyHint": true, "openWorldHint": false}})
    };
    let mut out = vec![
        tool(
            "history",
            "What changed in a project: its commits, newest first, with the files each one touched.",
            json!({"project": project, "days": {"type": "integer", "description": "How many days back (default 7)"},
                "path": path("Optional: only changes to this file or folder")}),
            json!(["project"]),
        ),
        tool(
            "change",
            "One commit in full: its message and exactly which lines changed.",
            json!({"project": project, "commit": {"type": "string", "description": "The commit id from code_history"},
                "path": path("Optional: only this file or folder")}),
            json!(["project", "commit"]),
        ),
        tool(
            "files",
            "List a project's files, or those in one folder.",
            json!({"project": project, "path": path("Optional folder")}),
            json!(["project"]),
        ),
        tool(
            "read",
            "Read one file of a project, with line numbers.",
            json!({"project": project, "path": path("The file"),
                "from": {"type": "integer", "description": "First line (default 1)"},
                "lines": {"type": "integer", "description": "How many lines (default 300)"},
                "draft": {"type": "string", "description": "Optional: read the file as it is in this draft"}}),
            json!(["project", "path"]),
        ),
        tool(
            "search",
            "Find a piece of text in a project's files (exact text, capitals don't matter).",
            json!({"project": project, "text": {"type": "string", "description": "The text to find"},
                "path": path("Optional: only this file or folder")}),
            json!(["project", "text"]),
        ),
    ];
    if ask_runner(state, "can_edit", &json!({}), Duration::from_secs(2)).await.is_ok() {
        out.extend(crate::drafts::tools(&project));
    }
    out
}

/// Ask the runner; its error text is meant for the agent.
pub async fn ask_runner(state: &AppState, tool: &str, args: &Value, wait: Duration) -> Result<String, String> {
    let Some((url, token)) = state.neighbours.projects.as_ref().or(state.neighbours.runner.as_ref()) else {
        return Err("no projects are set up to read".into());
    };
    let r = state
        .http
        .post(format!("{}/code/{tool}", url.trim_end_matches('/')))
        .bearer_auth(token)
        .json(args)
        .timeout(wait)
        .send()
        .await
        .map_err(|_| "the projects didn't answer".to_string())?;
    let ok = r.status().is_success();
    let v: Value = r.json().await.map_err(|_| "the runner's answer was unreadable".to_string())?;
    let text = v["text"].as_str().or(v["error"]["message"].as_str()).unwrap_or("").to_string();
    if ok {
        Ok(text)
    } else {
        Err(text)
    }
}

// ───────────────────────── in the runner: git, read-only ─────────────────────────

pub fn folder() -> PathBuf {
    std::env::var_os("HYDRAI_PROJECTS_DIR").map_or_else(|| FOLDER.into(), PathBuf::from)
}

/// Projects by name: `<name>` (a clone) or `<name>.git` (a bare one).
pub(crate) fn projects(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let git = [e.path().join(".git"), e.path()].into_iter().find(|p| p.join("HEAD").is_file())?;
            Some((name.strip_suffix(".git").unwrap_or(&name).to_string(), git))
        })
        .filter(|(n, _)| n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)))
        .collect();
    out.sort();
    out
}

/// A file or folder inside the project: no way up, no options, no git magic.
pub(crate) fn clean_path(args: &Value) -> Result<Option<String>, String> {
    let Some(p) = args["path"].as_str().map(|p| p.trim().trim_start_matches("./").trim_matches('/')) else {
        return Ok(None);
    };
    if p.is_empty() || p == "." {
        return Ok(None);
    }
    let bad =
        p.len() > 400 || p.starts_with(['-', ':']) || p.contains(['\0', '\n', '*', '?', '[', '\\']) || p.split('/').any(|s| s == "..");
    if bad {
        return Err("that path can't be used; give a path inside the project".into());
    }
    Ok(Some(p.to_string()))
}

/// Files that usually hold secrets stay out even when someone committed them.
pub(crate) fn secret_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let example = [".example", ".sample", ".template"].iter().any(|e| name.ends_with(e));
    !example
        && (name == ".env"
            || name.starts_with(".env.")
            || name.ends_with(".env")
            || [".pem", ".key", ".p12", ".pfx", ".kdbx", ".jks"].iter().any(|e| name.ends_with(e))
            || ["id_rsa", "id_ed25519", "id_ecdsa", ".netrc", ".pgpass", ".npmrc", "auth.json"].contains(&name.as_str())
            || name.contains("credentials")
            || name.starts_with("secrets."))
}

/// The same rule for git's own file filter (used where git prints many files).
pub(crate) const NOT_SECRET: &[&str] = &[
    ":(exclude,icase,glob)**/.env",
    ":(exclude,icase,glob)**/.env.*",
    ":(exclude,icase,glob)**/*.env",
    ":(exclude,icase,glob)**/*.pem",
    ":(exclude,icase,glob)**/*.key",
    ":(exclude,icase,glob)**/*.p12",
    ":(exclude,icase,glob)**/*.pfx",
    ":(exclude,icase,glob)**/*.kdbx",
    ":(exclude,icase,glob)**/*.jks",
    ":(exclude,icase,glob)**/id_rsa",
    ":(exclude,icase,glob)**/id_ed25519",
    ":(exclude,icase,glob)**/id_ecdsa",
    ":(exclude,icase,glob)**/.netrc",
    ":(exclude,icase,glob)**/.pgpass",
    ":(exclude,icase,glob)**/.npmrc",
    ":(exclude,icase,glob)**/auth.json",
    ":(exclude,icase,glob)**/*credentials*",
    ":(exclude,icase,glob)**/secrets.*",
];

/// Hide keys and tokens that ended up in the code anyway.
pub(crate) fn mask(text: &str) -> String {
    const STARTS: &[&str] = &[
        "sk-",
        "sk_live_",
        "rk_live_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "hyd_",
        "hyt_",
        "xoxb-",
        "xoxp-",
        "xapp-",
        "AKIA",
        "ASIA",
        "AIza",
        "tskey-",
        "hf_",
        "eyJ",
        "npm_",
        "dop_v1_",
    ];
    let word = |c: char| c.is_ascii_alphanumeric() || "-_".contains(c);
    // A Telegram bot token: digits, a colon, then 35 characters.
    let bot = |w: &str, after: &str| {
        (8..=10).contains(&w.len())
            && w.bytes().all(|b| b.is_ascii_digit())
            && after
                .strip_prefix(':')
                .is_some_and(|r| r.chars().take_while(|c| word(*c)).count() >= 35)
    };
    let mut out = String::with_capacity(text.len());
    let mut in_key = false;
    for line in text.split_inclusive('\n') {
        if line.contains("PRIVATE KEY-----") {
            in_key = line.contains("BEGIN") && !line.contains("END");
            out.push_str("[hidden private key]\n");
            continue;
        }
        if in_key {
            continue;
        }
        let mut rest = line;
        while !rest.is_empty() {
            let end = rest.find(|c| !word(c)).unwrap_or(rest.len());
            let (w, after) = rest.split_at(end);
            if bot(w, after) {
                out.push_str("[hidden]");
                rest = after[1..].trim_start_matches(word);
                continue;
            }
            if w.len() >= 20 && STARTS.iter().any(|s| w.starts_with(s)) {
                out.push_str("[hidden]");
            } else {
                out.push_str(w);
            }
            let sep = after.find(word).unwrap_or(after.len());
            out.push_str(&after[..sep]);
            rest = &after[sep..];
        }
    }
    out
}

async fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let mut child = Command::new("git")
        // Nothing from outside or from the project may change what git does.
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", "/nonexistent")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("LC_ALL", "C.UTF-8")
        .args([
            "--no-pager",
            "-c",
            "safe.directory=*",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=false",
        ])
        .args(["-c", "log.showSignature=false", "--git-dir"])
        .arg(repo)
        .args(args)
        .current_dir(repo)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "git is not installed in the runner".to_string())?;
    let mut buf = Vec::new();
    let mut stdout = child.stdout.take().expect("stdout is piped").take(MAX_READ);
    let read = async {
        let _ = stdout.read_to_end(&mut buf).await;
        drop(stdout); // a longer answer is cut here; git then stops by itself
        child.wait().await
    };
    let status = tokio::time::timeout(TIMEOUT, read)
        .await
        .map_err(|_| "that took too long; ask for less".to_string())?
        .map_err(|e| e.to_string())?;
    // `git grep` ends with 1 when it found nothing.
    if buf.is_empty() && !status.success() && status.code() != Some(1) {
        return Err("git found nothing there; check the name".into());
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub(crate) fn cut(text: String, how: &str) -> String {
    if text.chars().count() <= MAX_TEXT {
        return text;
    }
    let t: String = text.chars().take(MAX_TEXT).collect();
    format!("{t}\n[cut here; {how}]")
}

/// A file's lines with their numbers: the part that was asked for.
pub(crate) fn numbered(path: &str, text: &str, args: &Value) -> String {
    let from = args["from"].as_u64().unwrap_or(1).max(1) as usize;
    let n = args["lines"].as_u64().unwrap_or(300).clamp(1, 1000) as usize;
    // Masked before it is cut, so half a private key can't slip through.
    let t = mask(text);
    let total = t.lines().count();
    let body: Vec<String> = t
        .lines()
        .enumerate()
        .skip(from - 1)
        .take(n)
        .map(|(i, l)| format!("{:>5}  {l}", i + 1))
        .collect();
    cut(format!("{path}, {total} lines\n{}", body.join("\n")), "ask for fewer lines")
}

/// Run one tool on the projects in `dir`.
pub async fn run(dir: &Path, tool: &str, args: &Value) -> Result<String, String> {
    let all = projects(dir);
    let names: Vec<&str> = all.iter().map(|(n, _)| n.as_str()).collect();
    if tool == "projects" {
        return Ok(names.join("\n"));
    }
    let name = args["project"].as_str().unwrap_or("");
    let Some((_, repo)) = all.iter().find(|(n, _)| n == name) else {
        return Err(format!("no project \"{name}\"; projects: {}", names.join(", ")));
    };
    let path = clean_path(args)?;
    if path.as_deref().is_some_and(secret_file) {
        return Err("that file may hold secrets, so it is not shown".into());
    }
    let here = path.as_deref().map(|p| format!(":(literal){p}")).unwrap_or_else(|| ":/".into());
    let mut spec = vec!["--", here.as_str()];
    spec.extend(NOT_SECRET);
    let text = match tool {
        "history" => {
            let since = format!("--since={} days ago", args["days"].as_u64().unwrap_or(7).clamp(1, 3650));
            let mut a = vec![
                "log",
                "-n",
                "100",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--stat=100",
                "--date=iso",
                &since,
            ];
            a.extend(["--format=%n%h  %ad%n%B", "HEAD"]);
            a.extend(&spec);
            let t = git(repo, &a).await?;
            if t.trim().is_empty() {
                "No changes in that time.".into()
            } else {
                cut(t, "ask for fewer days or one path")
            }
        }
        "change" => {
            let c = args["commit"].as_str().unwrap_or("").trim();
            if !(4..=40).contains(&c.len()) || !c.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err("give a commit id from code_history".into());
            }
            // Only commits that are part of this project's current history.
            let commit = format!("{c}^{{commit}}");
            let id = git(repo, &["rev-parse", "--verify", "--quiet", &commit]).await?;
            let id = id.trim();
            if id.is_empty() || git(repo, &["branch", "--contains", id, "--format=x"]).await?.trim().is_empty() {
                return Err("no such commit in this project".into());
            }
            let mut a = vec!["show", "--no-color", "--no-ext-diff", "--no-textconv", "--date=iso"];
            a.extend(["--stat=100", "--patch", "--format=%h  %ad%n%B", id]);
            a.extend(&spec);
            cut(git(repo, &a).await?, "ask for one path")
        }
        "files" => {
            let folder = path.as_deref().map(|p| format!("{p}/"));
            let mut a = vec!["ls-tree", "-r", "--name-only", "HEAD", "--"];
            a.extend(folder.as_deref());
            let t = git(repo, &a).await?;
            let keep: Vec<&str> = t.lines().filter(|f| !secret_file(f)).collect();
            cut(keep.join("\n"), "ask for one folder")
        }
        "read" => {
            let p = path.as_deref().ok_or("which file?")?;
            let spec = format!("HEAD:{p}");
            if git(repo, &["cat-file", "-t", &spec]).await?.trim() != "blob" {
                return Err("that is a folder; use code_files".into());
            }
            let t = git(repo, &["cat-file", "blob", &spec]).await?;
            if t.contains('\0') {
                return Err("that is not a text file".into());
            }
            numbered(p, &t, args)
        }
        "search" => {
            let q = args["text"].as_str().unwrap_or("");
            if q.trim().is_empty() || q.len() > 200 || q.contains(['\n', '\0']) {
                return Err("give one line of text to find".into());
            }
            let mut a = vec![
                "grep",
                "-n",
                "-I",
                "-i",
                "-F",
                "--no-color",
                "--no-textconv",
                "-m",
                "20",
                "-e",
                q,
                "HEAD",
            ];
            a.extend(&spec);
            let t = git(repo, &a).await?;
            if t.is_empty() {
                "Not found.".into()
            } else {
                let lines: Vec<String> = t
                    .lines()
                    .take(200)
                    .map(|l| l.strip_prefix("HEAD:").unwrap_or(l).chars().take(300).collect())
                    .collect();
                cut(lines.join("\n"), "search for something more exact")
            }
        }
        _ => return Err(format!("no tool code_{tool}")),
    };
    Ok(mask(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_masked() {
        let t = "a = \"sk-ant-abcdefghijklmnop123\"\nb sk-short\nbot 8123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsawQ!\n";
        let m = mask(t);
        assert_eq!(m, "a = \"[hidden]\"\nb sk-short\nbot [hidden]!\n");
        let k = "x\n-----BEGIN PRIVATE KEY-----\nMIIabc\n-----END PRIVATE KEY-----\ny\n";
        assert_eq!(mask(k), "x\n[hidden private key]\n[hidden private key]\ny\n");
        assert_eq!(mask("héllo wörld → ok"), "héllo wörld → ok");
    }

    #[test]
    fn secret_files_and_odd_paths_are_refused() {
        for f in [
            ".env",
            "a/.env.local",
            "b/prod.env",
            "c/x.PEM",
            "google-credentials.json",
            "secrets.yaml",
        ] {
            assert!(secret_file(f), "{f}");
        }
        for f in [".env.example", "src/keyboard.rs", "src/secret_field.rs", "environment.md"] {
            assert!(!secret_file(f), "{f}");
        }
        for p in ["../x", "a/../../b", "-rf", ":(top)x", "a*"] {
            assert!(clean_path(&json!({"path": p})).is_err(), "{p}");
        }
        assert_eq!(clean_path(&json!({"path": "/src/"})).unwrap().as_deref(), Some("src"));
    }
}
