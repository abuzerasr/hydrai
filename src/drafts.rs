//! Drafts: changes to a project that an agent prepared, for the owner to look at.
//!
//! A draft is one commit on top of the project, kept in its own repository
//! (`/drafts/<project>.git`). The project itself stays read-only, so nothing
//! here can reach it, let alone put a change live. Files are written straight
//! into git's storage: there is no working folder, and nothing from a project
//! or a draft is run here.
//!
//! For a project from the Projects page, `projects.rs` tests a draft and puts
//! it live after the owner's yes. For a folder the owner filled by hand, tests
//! are run by a checker outside Hydrai, if there is one. Hydrai
//! leaves a note in `/drafts/wanted/<project>-<commit>`; the checker writes
//! `/projects/checks/<project>-<commit>` (first line `passed` or `failed`,
//! then the output), a folder only it can write to.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::code::{clean_path, cut, mask, numbered, projects, secret_file, NOT_SECRET, PREFIX};

const FOLDER: &str = "/drafts";
const MAX_FILE: usize = 400_000;
/// New drafts in 24 hours, for all agents together (HYDRAI_DRAFTS_PER_DAY).
const PER_DAY: usize = 5;
/// How long one `check` call waits for the tests.
pub const CHECK_WAIT: Duration = Duration::from_secs(400);

pub(crate) static ONE_EDIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn folder() -> PathBuf {
    std::env::var_os("HYDRAI_DRAFTS_DIR").map_or_else(|| FOLDER.into(), PathBuf::from)
}

pub fn is_ours(tool: &str, args: &Value) -> bool {
    matches!(tool, "edit" | "draft" | "check" | "can_edit") || (tool == "read" && args["draft"].as_str().is_some_and(|d| !d.is_empty()))
}

/// The tools that need a drafts folder.
pub fn tools(project: &Value) -> Vec<Value> {
    let draft = json!({"type": "string", "description": "The draft's name: small letters, digits and dashes, like bigger-text"});
    let tool = |name: &str, text: &str, read_only: bool, props: Value, required: Value| {
        json!({"name": format!("{PREFIX}{name}"), "description": text,
            "inputSchema": {"type": "object", "properties": props, "required": required},
            "annotations": {"readOnlyHint": read_only, "destructiveHint": false, "openWorldHint": false}})
    };
    vec![
        tool(
            "edit",
            "Change one file in a draft (a copy apart from the project; nothing goes live). A new draft name starts a new draft. Replaces old_text, which must be in the file exactly once, with new_text. For a new file leave old_text out.",
            false,
            json!({"project": project, "draft": draft,
                "about": {"type": "string", "description": "One plain sentence: what this draft does"},
                "path": {"type": "string", "description": "The file"},
                "old_text": {"type": "string", "description": "The exact text to replace, without line numbers"},
                "new_text": {"type": "string", "description": "What to put there"},
                "delete": {"type": "boolean", "description": "True: remove the whole file instead"}}),
            json!(["project", "draft", "about", "path"]),
        ),
        tool(
            "draft",
            "Show everything a draft changes. Without a draft name: list the project's drafts.",
            true,
            json!({"project": project, "draft": draft}),
            json!(["project"]),
        ),
        tool(
            "check",
            "Run the project's tests on a draft and wait for the result. Takes minutes, so call it once, when the draft is finished.",
            false,
            json!({"project": project, "draft": draft}),
            json!(["project", "draft"]),
        ),
    ]
}

/// A project's drafts, with the project's own files readable behind them.
pub(crate) struct Repo {
    pub dir: PathBuf,
    pub project: PathBuf,
}

impl Repo {
    pub async fn git(&self, args: &[&str], input: Option<&str>, index: Option<&Path>) -> Result<String, String> {
        let out = self.git_bytes(args, input, index, &[], Duration::from_secs(20)).await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    pub async fn git_bytes(
        &self,
        args: &[&str],
        input: Option<&str>,
        index: Option<&Path>,
        env: &[(&str, &str)],
        wait: Duration,
    ) -> Result<Vec<u8>, String> {
        let mut c = Command::new("git");
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", "/nonexistent")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C.UTF-8")
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", self.project.join("objects"))
            .envs(["AUTHOR", "COMMITTER"].iter().flat_map(|w| {
                [
                    (format!("GIT_{w}_NAME"), "Hydrai draft"),
                    (format!("GIT_{w}_EMAIL"), "draft@hydrai.invalid"),
                ]
            }))
            .args(["--no-pager", "-c", "safe.directory=*", "-c", "core.quotePath=false"])
            .args(["-c", "core.hooksPath=/dev/null", "-c", "gc.auto=0", "--git-dir"])
            .arg(&self.dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(i) = index {
            c.env("GIT_INDEX_FILE", i);
        }
        c.envs(env.iter().copied());
        let mut child = c.spawn().map_err(|_| "git is not installed in the runner".to_string())?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let input = input.unwrap_or("").to_string();
        let work = async move {
            let write = async move {
                let _ = stdin.write_all(input.as_bytes()).await;
            };
            tokio::join!(write, child.wait_with_output()).1
        };
        let out = tokio::time::timeout(wait, work)
            .await
            .map_err(|_| "that took too long".to_string())?
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err("git could not do that; check the names".into());
        }
        Ok(out.stdout)
    }

    /// The draft's commit, if there is such a draft.
    pub async fn tip(&self, draft: &str) -> Option<String> {
        let r = format!("refs/heads/{draft}");
        let id = self.git(&["rev-parse", "--verify", "--quiet", &r], None, None).await.ok()?;
        Some(id.trim().to_string()).filter(|s| !s.is_empty())
    }

    /// Mode and text of a file in a commit. None: no such file.
    async fn file(&self, commit: &str, path: &str) -> Result<Option<(String, String)>, String> {
        let literal = format!(":(literal){path}");
        let line = self.git(&["ls-tree", "--full-tree", commit, "--", &literal], None, None).await?;
        let Some(line) = line.lines().next() else {
            return Ok(None);
        };
        let mut w = line.split_whitespace();
        let (mode, kind, id) = (w.next().unwrap_or(""), w.next().unwrap_or(""), w.next().unwrap_or(""));
        if kind != "blob" || !mode.starts_with("100") {
            return Err("that is not an ordinary file".into());
        }
        let text = self.git(&["cat-file", "blob", id], None, None).await?;
        if text.contains(['\0', '\u{fffd}']) {
            return Err("that is not a text file".into());
        }
        Ok(Some((mode.into(), text)))
    }
}

fn draft_name(args: &Value) -> Result<&str, String> {
    let d = args["draft"].as_str().unwrap_or("").trim();
    let fine =
        (1..=40).contains(&d.len()) && d.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-') && !d.starts_with('-');
    fine.then_some(d)
        .ok_or_else(|| "give the draft a short name: small letters, digits and dashes".into())
}

fn per_day() -> usize {
    std::env::var("HYDRAI_DRAFTS_PER_DAY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(PER_DAY)
}

/// The drafts of one project (made when there are none yet).
pub(crate) async fn open(dir: &Path, drafts: &Path, name: &str) -> Result<Repo, String> {
    let all = projects(dir);
    let Some((_, project)) = all.iter().find(|(n, _)| n == name) else {
        let names: Vec<&str> = all.iter().map(|(n, _)| n.as_str()).collect();
        return Err(format!("no project \"{name}\"; projects: {}", names.join(", ")));
    };
    let repo = Repo {
        dir: drafts.join(format!("{name}.git")),
        project: project.clone(),
    };
    if !repo.dir.join("HEAD").is_file() {
        std::fs::create_dir_all(&repo.dir).map_err(|_| "the drafts folder can't be written to".to_string())?;
        repo.git(&["init", "-q", "--bare", "--template="], None, None).await?;
    }
    Ok(repo)
}

/// Run one drafts tool on the projects in `dir`, with drafts kept in `drafts`.
pub async fn run(dir: &Path, drafts: &Path, tool: &str, args: &Value) -> Result<String, String> {
    if !drafts.is_dir() {
        return Err("drafts are not turned on here".into());
    }
    if tool == "can_edit" {
        return Ok("yes".into());
    }
    let name = args["project"].as_str().unwrap_or("");
    let _one = ONE_EDIT.lock().await;
    let repo = open(dir, drafts, name).await?;
    if tool == "draft" && args["draft"].as_str().unwrap_or("").is_empty() {
        let list = [
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)  %(committerdate:iso)  %(subject)",
            "refs/heads/",
        ];
        let t = repo.git(&list, None, None).await?;
        return Ok(if t.trim().is_empty() { "No drafts yet.".into() } else { mask(&t) });
    }
    let draft = draft_name(args)?;
    let tip = repo.tip(draft).await;
    if tool == "edit" {
        return edit(&repo, draft, tip, args).await.map(|t| mask(&t));
    }
    let tip = tip.ok_or_else(|| format!("no draft \"{draft}\" in {name}"))?;
    let text = match tool {
        "read" => {
            let p = clean_path(args)?.ok_or("which file?")?;
            if secret_file(&p) {
                return Err("that file may hold secrets, so it is not shown".into());
            }
            let (_, t) = repo.file(&tip, &p).await?.ok_or("no such file in this draft")?;
            numbered(&p, &t, args)
        }
        "draft" => {
            let parent = format!("{tip}^");
            let mut a = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--stat=100", "--patch"];
            a.extend([parent.as_str(), tip.as_str(), "--", ":/"]);
            a.extend(NOT_SECRET);
            let about = repo.git(&["log", "-1", "--format=%s", &tip], None, None).await?;
            cut(
                format!("{about}\n{}", repo.git(&a, None, None).await?),
                "read single files with code_read and the draft's name",
            )
        }
        "check" => {
            drop(_one); // others may go on editing while the tests run
            return check(dir, drafts, &format!("{name}-{tip}"), CHECK_WAIT).await;
        }
        _ => return Err(format!("no tool code_{tool}")),
    };
    Ok(mask(&text))
}

async fn edit(repo: &Repo, draft: &str, tip: Option<String>, args: &Value) -> Result<String, String> {
    let path = clean_path(args)?.ok_or("which file?")?;
    if secret_file(&path) || path.split('/').any(|s| s.eq_ignore_ascii_case(".git")) {
        return Err("that file can't be changed here".into());
    }
    let about = args["about"]
        .as_str()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if about.is_empty() {
        return Err("say in one sentence what this draft does (about)".into());
    }
    let about: String = about.chars().take(200).collect();
    let project = Repo {
        dir: repo.project.clone(),
        project: repo.project.clone(),
    };
    let (from, base) = match &tip {
        Some(t) => {
            let parent = format!("{t}^");
            (
                t.clone(),
                repo.git(&["rev-parse", "--verify", &parent], None, None).await?.trim().to_string(),
            )
        }
        None => {
            let recent = repo
                .git(&["for-each-ref", "--format=%(authordate:unix)", "refs/heads/"], None, None)
                .await?;
            let day_ago = chrono::Utc::now().timestamp() - 86_400;
            if recent.lines().filter(|t| t.parse().unwrap_or(0) > day_ago).count() >= per_day() {
                return Err(format!(
                    "the limit of {} new drafts a day is reached; go on tomorrow or use an existing draft",
                    per_day()
                ));
            }
            let head = project.git(&["rev-parse", "--verify", "HEAD^{commit}"], None, None).await?;
            (head.trim().to_string(), head.trim().to_string())
        }
    };
    let was = repo.file(&from, &path).await?;
    let (old, new) = (args["old_text"].as_str().unwrap_or(""), args["new_text"].as_str());
    // What the agent saw masked must not be written back as the mask.
    let hidden = |t: &str| t.matches("[hidden").count();
    if hidden(new.unwrap_or("")) > hidden(old) {
        return Err("[hidden] stands for a secret you can't see; leave that line as it is".into());
    }
    let text = match (&was, args["delete"] == true) {
        (None, true) => return Err("no such file".into()),
        (Some(_), true) => None,
        (None, false) if old.is_empty() => Some(new.ok_or("new_text is missing")?.to_string()),
        (None, false) => return Err("no such file; leave old_text out to make a new one".into()),
        (Some(_), false) if old.is_empty() => return Err("that file exists already; give the old_text to replace".into()),
        (Some((_, t)), false) => match t.matches(old).count() {
            1 => Some(t.replacen(old, new.ok_or("new_text is missing")?, 1)),
            0 => return Err("old_text is not in the file; copy it exactly, without line numbers".into()),
            n => return Err(format!("old_text is in the file {n} times; give more lines around it")),
        },
    };
    if text.as_ref().is_some_and(|t| t.len() > MAX_FILE) {
        return Err("the file would get too big".into());
    }
    let index = repo.dir.join(format!("index-{}", uuid::Uuid::new_v4().simple()));
    let made = async {
        repo.git(&["read-tree", &from], None, Some(&index)).await?;
        let line = match &text {
            Some(t) => {
                let id = repo.git(&["hash-object", "-w", "--stdin"], Some(t), None).await?;
                let mode = was.as_ref().map_or("100644", |(m, _)| m);
                format!("{mode} {}\t{path}\n", id.trim())
            }
            None => format!("0 {}\t{path}\n", "0".repeat(40)),
        };
        repo.git(&["update-index", "--index-info"], Some(&line), Some(&index)).await?;
        let tree = repo.git(&["write-tree"], None, Some(&index)).await?;
        repo.git(&["commit-tree", tree.trim(), "-p", &base], Some(&about), None).await
    }
    .await;
    let _ = std::fs::remove_file(&index);
    let commit = made?;
    let r = format!("refs/heads/{draft}");
    repo.git(&["update-ref", &r, commit.trim()], None, None).await?;
    Ok(format!("Saved in draft \"{draft}\": {path}. Not live."))
}

async fn check(dir: &Path, drafts: &Path, id: &str, wait: Duration) -> Result<String, String> {
    let checks = dir.join("checks");
    if !checks.is_dir() {
        return Ok("No tests are set up here. Say clearly that the draft was not tested.".into());
    }
    let (note, result) = (drafts.join("wanted").join(id), checks.join(id));
    let end = tokio::time::Instant::now() + wait;
    if !result.is_file() {
        std::fs::create_dir_all(drafts.join("wanted"))
            .and_then(|_| std::fs::write(&note, ""))
            .map_err(|_| "the tests could not be started".to_string())?;
    }
    while !result.is_file() {
        if tokio::time::Instant::now() >= end {
            return Ok("The tests are still running. Say so; code_check with the same draft shows the result later.".into());
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let _ = std::fs::remove_file(&note);
    let t = std::fs::read_to_string(&result).map_err(|_| "the test result was unreadable".to_string())?;
    let (first, rest) = t.split_once('\n').unwrap_or((&t, ""));
    // The end of the output is what explains a failure.
    let skip = rest.chars().count().saturating_sub(8000);
    let tail: String = rest.chars().skip(skip).collect();
    Ok(mask(&format!(
        "Tests {}.\n{tail}",
        if first.trim() == "passed" { "passed" } else { "FAILED" }
    )))
}
