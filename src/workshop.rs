//! `hydrai projects`: keeps the copies of the owner's projects, for agents to
//! read, and the drafts of changes. It is the only part that talks to the git
//! host. Hydrai sends the access token along with each job; it is given to git
//! through the environment and never written down here.
//!
//! It runs nothing from a project. Only `push` and `undo` change anything
//! outside, and Hydrai asks for those only after the owner's yes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::drafts::{self, Repo, ONE_EDIT};

const LONG: Duration = Duration::from_secs(300);
/// Hands the token to git from the environment, so it is in no file and no process list.
const HELPER: &str = "credential.helper=!f() { echo \"username=$HYDRAI_GIT_USER\"; echo \"password=$HYDRAI_GIT_TOKEN\"; }; f";

#[derive(Clone)]
pub struct Workshop {
    pub token: Arc<String>,
    pub projects: PathBuf,
    pub drafts: PathBuf,
    /// Ways git may reach a host; tests use a folder.
    pub protocols: &'static str,
}

pub fn valid_branch(b: &str) -> bool {
    (1..=100).contains(&b.len())
        && b.chars().all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c))
        && !b.starts_with(['-', '/', '.'])
        && !b.contains("..")
        && !b.ends_with(['/', '.'])
        && !b.ends_with(".lock")
}

pub fn valid_name(n: &str) -> bool {
    (1..=40).contains(&n.len())
        && n.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && n.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
}

impl Workshop {
    fn bare(&self, name: &str) -> PathBuf {
        self.projects.join(format!("{name}.git"))
    }

    async fn remote(&self, repo: &Repo, args: &[&str], a: &Value) -> Result<(), String> {
        let mut all = vec!["-c", "credential.helper=", "-c", HELPER, "-c", "http.followRedirects=initial"];
        all.extend(args);
        let env = [
            (
                "HYDRAI_GIT_USER",
                a["user"].as_str().filter(|u| !u.is_empty()).unwrap_or("x-access-token"),
            ),
            ("HYDRAI_GIT_TOKEN", a["token"].as_str().unwrap_or("")),
            ("GIT_ALLOW_PROTOCOL", self.protocols),
        ];
        repo.git_bytes(&all, None, None, &env, LONG).await.map(|_| ())
    }

    /// Bring the copy up to date. Answers with the newest commit.
    async fn sync(&self, a: &Value) -> Result<String, String> {
        let (name, url, branch) = names(a)?;
        let dir = self.bare(name);
        let repo = Repo {
            dir: dir.clone(),
            project: dir.clone(),
        };
        if !dir.join("HEAD").is_file() {
            std::fs::create_dir_all(&dir).map_err(|_| "the projects folder can't be written to".to_string())?;
            repo.git(&["init", "-q", "--bare", "--template="], None, None).await?;
        }
        let spec = format!("+refs/heads/{branch}:refs/heads/{branch}");
        self.remote(&repo, &["fetch", "-q", "--no-tags", "--no-write-fetch-head", "--", url, &spec], a)
            .await
            .map_err(|_| format!("couldn't get the branch \"{branch}\" from that address; check the address, the branch and the token"))?;
        let head = format!("refs/heads/{branch}");
        repo.git(&["symbolic-ref", "HEAD", &head], None, None).await?;
        Ok(repo.git(&["rev-parse", "HEAD"], None, None).await?.trim().to_string())
    }

    async fn run(&self, op: &str, a: &Value) -> Result<Value, String> {
        let name = a["project"].as_str().unwrap_or("");
        if !valid_name(name) {
            return Err("that project name can't be used".into());
        }
        let _one = ONE_EDIT.lock().await;
        if op == "sync" {
            return Ok(json!({"commit": self.sync(a).await?}));
        }
        if op == "remove" {
            std::fs::remove_dir_all(self.bare(name)).ok();
            std::fs::remove_dir_all(self.drafts.join(format!("{name}.git"))).ok();
            return Ok(json!({}));
        }
        let repo = drafts::open(&self.projects, &self.drafts, name).await?;
        let draft = a["draft"].as_str().unwrap_or("");
        let branch_ref = format!("refs/heads/{draft}");
        match op {
            "info" => info(&repo, draft).await,
            "drop" => {
                if repo.tip(draft).await.is_some() {
                    repo.git(&["update-ref", "-d", &branch_ref], None, None).await?;
                }
                Ok(json!({}))
            }
            // Which files are different (and which are gone) between two commits.
            "between" => {
                let (from, to) = (commit(a, "from")?, commit(a, "to")?);
                let diff = |filter: &'static str| {
                    let repo = &repo;
                    async move {
                        let t = repo
                            .git(&["diff", "--no-renames", "--name-only", filter, from, to], None, None)
                            .await?;
                        Ok::<_, String>(t.lines().map(str::to_string).collect::<Vec<_>>())
                    }
                };
                Ok(json!({"changed": diff("--diff-filter=ACDMT").await?, "gone": diff("--diff-filter=D").await?}))
            }
            // Put the draft on top of the newest version, if that moved.
            "rebase" => {
                let main = self.sync(a).await?;
                let tip = repo.tip(draft).await.ok_or("that draft is gone")?;
                let parent = format!("{tip}^");
                if repo.git(&["rev-parse", &parent], None, None).await?.trim() != main {
                    let tree = repo
                        .git(&["merge-tree", "--write-tree", &main, &tip], None, None)
                        .await
                        .map_err(|_| {
                            "the project changed in the meantime and this draft no longer fits; ask for the change again".to_string()
                        })?;
                    let about = repo.git(&["log", "-1", "--format=%B", &tip], None, None).await?;
                    let new = repo
                        .git(&["commit-tree", tree.trim(), "-p", &main], Some(about.trim()), None)
                        .await?;
                    repo.git(&["update-ref", &branch_ref, new.trim()], None, None).await?;
                }
                info(&repo, draft).await
            }
            "push" => {
                let (_, url, branch) = names(a)?;
                // Never forced: if someone else was faster, the host says no.
                let spec = format!("{}:refs/heads/{branch}", commit(a, "commit")?);
                self.remote(&repo, &["push", "-q", "--no-verify", "--", url, &spec], a)
                    .await
                    .map_err(|_| "the git host refused the change; check that the token may write".to_string())?;
                self.sync(a).await.ok();
                Ok(json!({}))
            }
            "undo" => {
                let (_, url, branch) = names(a)?;
                let (bad, main) = (commit(a, "commit")?, self.sync(a).await?);
                if main != bad {
                    return Err("something newer was added after it, so it was not undone by itself".into());
                }
                let before = repo.git(&["rev-parse", &format!("{bad}^^{{tree}}")], None, None).await?;
                let about = format!("Undo: {}", repo.git(&["log", "-1", "--format=%s", bad], None, None).await?.trim());
                let new = repo.git(&["commit-tree", before.trim(), "-p", bad], Some(&about), None).await?;
                let spec = format!("{}:refs/heads/{branch}", new.trim());
                self.remote(&repo, &["push", "-q", "--no-verify", "--", url, &spec], a)
                    .await
                    .map_err(|_| "the git host refused to take it back".to_string())?;
                self.sync(a).await.ok();
                Ok(json!({}))
            }
            _ => Err(format!("no job \"{op}\"")),
        }
    }

    /// A commit's files as a tar, under `work/`.
    async fn tar(&self, a: &Value) -> Result<Vec<u8>, String> {
        let name = a["project"].as_str().unwrap_or("");
        let repo = drafts::open(&self.projects, &self.drafts, name).await?;
        let args = ["archive", "--format=tar", "--prefix=work/", commit(a, "commit")?];
        let t = repo
            .git_bytes(&args, None, None, &[], LONG)
            .await
            .map_err(|_| "that version is gone".to_string())?;
        if t.len() > crate::test_box::MAX_TAR {
            return Err("the project is too big for the test box (40 MB)".into());
        }
        Ok(t)
    }
}

fn names(a: &Value) -> Result<(&str, &str, &str), String> {
    let (name, url) = (a["project"].as_str().unwrap_or(""), a["url"].as_str().unwrap_or(""));
    let branch = a["branch"].as_str().unwrap_or("main");
    if !valid_name(name) || !valid_branch(branch) || url.is_empty() || url.starts_with('-') {
        return Err("that name, address or branch can't be used".into());
    }
    Ok((name, url, branch))
}

fn commit<'a>(a: &'a Value, k: &str) -> Result<&'a str, String> {
    a[k].as_str()
        .filter(|c| c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "that is not a commit".into())
}

async fn info(repo: &Repo, draft: &str) -> Result<Value, String> {
    let tip = repo.tip(draft).await.ok_or("that draft is gone")?;
    let parent = format!("{tip}^");
    let base = repo.git(&["rev-parse", &parent], None, None).await?;
    let about = repo.git(&["log", "-1", "--format=%s", &tip], None, None).await?;
    let stat = repo.git(&["diff", "--no-renames", "--numstat", &parent, &tip], None, None).await?;
    let files: Vec<Value> = stat
        .lines()
        .filter_map(|l| {
            let mut w = l.splitn(3, '\t');
            let n = |s: Option<&str>| s.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            let (add, del) = (n(w.next()), n(w.next()));
            Some(json!({"path": w.next()?, "add": add, "del": del}))
        })
        .collect();
    Ok(json!({"commit": tip, "base": base.trim(), "about": about.trim(), "files": files}))
}

fn allowed(w: &Workshop, headers: &HeaderMap) -> bool {
    use subtle::ConstantTimeEq;
    let got = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    !w.token.is_empty() && got.as_bytes().ct_eq(w.token.as_bytes()).into()
}

fn err(status: StatusCode, text: impl Into<String>) -> Response {
    (status, Json(json!({"error": {"message": text.into()}}))).into_response()
}

async fn h_code(State(w): State<Workshop>, headers: HeaderMap, UrlPath(tool): UrlPath<String>, Json(args): Json<Value>) -> Response {
    if !allowed(&w, &headers) {
        return err(StatusCode::UNAUTHORIZED, "token required");
    }
    match code(&w.projects, &w.drafts, &tool, &args).await {
        Ok(text) => Json(json!({"text": text})).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// One `hydrai__code_*` tool, reading or drafting.
pub async fn code(projects: &Path, drafts: &Path, tool: &str, args: &Value) -> Result<String, String> {
    if drafts::is_ours(tool, args) {
        drafts::run(projects, drafts, tool, args).await
    } else {
        crate::code::run(projects, tool, args).await
    }
}

async fn h_project(State(w): State<Workshop>, headers: HeaderMap, UrlPath(op): UrlPath<String>, Json(args): Json<Value>) -> Response {
    if !allowed(&w, &headers) {
        return err(StatusCode::UNAUTHORIZED, "token required");
    }
    if op == "tar" {
        return match w.tar(&args).await {
            Ok(t) => ([("content-type", "application/x-tar")], t).into_response(),
            Err(e) => err(StatusCode::BAD_REQUEST, e),
        };
    }
    match w.run(&op, &args).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

pub fn router(w: Workshop) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/code/{tool}", post(h_code))
        .route("/project/{op}", post(h_project))
        .with_state(w)
}

pub async fn serve() -> anyhow::Result<()> {
    let token = std::env::var("HYDRAI_PROJECTS_TOKEN").unwrap_or_default();
    anyhow::ensure!(token.len() >= 16, "HYDRAI_PROJECTS_TOKEN must be set (16+ characters)");
    let w = Workshop {
        token: Arc::new(token),
        projects: crate::code::folder(),
        drafts: drafts::folder(),
        protocols: "https:http",
    };
    let listener = tokio::net::TcpListener::bind("0.0.0.0:7736").await?;
    tracing::info!("projects are served on :7736");
    axum::serve(listener, router(w)).await?;
    Ok(())
}
