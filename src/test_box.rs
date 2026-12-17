//! The closed box a change is tested in: a throwaway container made by the
//! docker helper. It gets the files and one command, and nothing else: no
//! folders of this machine, no Docker socket, no keys, no extra rights, and
//! limits on memory, processor and time. Tests run without any network.
//!
//! Only preparing a box (downloading what the project needs, with the
//! project's own code, not an agent's) has the internet.

use std::time::Duration;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::docker_helper::{enc, tar_files, Docker, TarFile};

pub const MAX_TAR: usize = 40 << 20;
const LABEL: &str = "hydrai.box";
const REPO: &str = "hydrai-box";

/// What to run. Travels in a header; the files are the request's body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub image: String,
    pub command: String,
    pub memory_gb: u64,
    pub minutes: u64,
    /// Files that are in the prepared box but no longer in the project.
    #[serde(default)]
    pub remove: Vec<String>,
    /// Keep the result as the prepared box with this name. Only then there is a network.
    #[serde(default)]
    pub save: Option<String>,
}

pub fn saved_image(name: &str) -> String {
    format!("{REPO}:{}", name.to_ascii_lowercase())
}

pub fn valid_image(i: &str) -> bool {
    !i.is_empty()
        && i.len() <= 200
        && i.starts_with(|c: char| c.is_ascii_alphanumeric())
        && i.chars().all(|c| c.is_ascii_alphanumeric() || "./:@-_".contains(c))
}

fn free_gb() -> u64 {
    let info = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let kb = info
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok());
    kb.map_or(u64::MAX, |k| k >> 20)
}

async fn have(docker: &Docker, image: &str) -> Result<Option<String>> {
    let (status, v) = docker.json("GET", &format!("/images/{}/json", enc(image)), None).await?;
    Ok((status == 200).then(|| v["Id"].as_str().unwrap_or("").to_string()))
}

/// Boxes left behind by a restart.
pub async fn clean(docker: &Docker) {
    let filter = enc(&json!({"label": [LABEL]}).to_string());
    if let Ok((200, Value::Array(all))) = docker.json("GET", &format!("/containers/json?all=1&filters={filter}"), None).await {
        for c in all {
            let id = c["Id"].as_str().unwrap_or("");
            docker.json("DELETE", &format!("/containers/{id}?force=1&v=1"), None).await.ok();
        }
    }
}

pub fn is_box(c: &Value) -> bool {
    c["Labels"][LABEL].is_string()
}

/// Run one job on the files in `tar` (all under `work/`).
pub async fn run(docker: &Docker, job: &Job, tar: Vec<u8>) -> Result<Value> {
    if !valid_image(&job.image) {
        bail!("that image name can't be used");
    }
    if let Some(s) = &job.save {
        if !valid_image(s) || s.contains(['/', ':', '@']) {
            bail!("that name can't be used");
        }
    }
    let (memory, minutes) = (job.memory_gb.clamp(1, 64), job.minutes.clamp(1, 120));
    if have(docker, &job.image).await?.is_none() {
        if job.image.starts_with(&format!("{REPO}:")) {
            return Ok(json!({"missing": true}));
        }
        let (name, tag) = match job.image.rsplit_once(':') {
            Some((n, t)) if !t.contains('/') => (n, t),
            _ => (job.image.as_str(), "latest"),
        };
        let pull = format!("/images/create?fromImage={}&tag={}", enc(name), enc(tag));
        docker
            .call_for("POST", &pull, "application/json", vec![], Duration::from_secs(1200))
            .await?;
        if have(docker, &job.image).await?.is_none() {
            bail!("the image {} couldn't be downloaded; check its name", job.image);
        }
    }
    let mut waited = 0;
    while free_gb() < memory {
        if waited >= 600 {
            bail!("this server has less than {memory} GB of free memory, so the tests were not started");
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
        waited += 10;
    }
    let start = "cd /work || exit 1; while IFS= read -r f; do rm -f -- \"$f\"; done </hydrai-remove; exec /bin/sh /hydrai-run";
    let spec = json!({
        "Image": job.image,
        "Entrypoint": ["/bin/sh", "-c"],
        "Cmd": [start],
        "User": "0:0",
        "Tty": true,
        "Env": ["CI=1", "NO_COLOR=1", "TERM=dumb"],
        "Labels": {LABEL: "1"},
        "Healthcheck": {"Test": ["NONE"]},
        "HostConfig": {
            "NetworkMode": if job.save.is_some() { "bridge" } else { "none" },
            "CapDrop": ["ALL"],
            "CapAdd": ["CHOWN", "DAC_OVERRIDE", "FOWNER", "SETGID", "SETUID"],
            "SecurityOpt": ["no-new-privileges"],
            "Memory": memory << 30,
            "MemorySwap": memory << 30,
            "NanoCpus": 2_000_000_000u64,
            "PidsLimit": 1024,
            "LogConfig": {"Type": "json-file", "Config": {"max-size": "1m", "max-file": "1"}},
        },
    });
    let c = docker.ok_json("POST", "/containers/create", Some(spec)).await?;
    let id = c["Id"].as_str().unwrap_or("").to_string();
    let out = in_container(docker, &id, job, tar, minutes).await;
    docker.json("DELETE", &format!("/containers/{id}?force=1&v=1"), None).await.ok();
    out
}

async fn in_container(docker: &Docker, id: &str, job: &Job, tar: Vec<u8>, minutes: u64) -> Result<Value> {
    let plain = TarFile {
        data: vec![],
        mode: 0o644,
        uid: 0,
        gid: 0,
    };
    let remove: String = job.remove.iter().filter(|f| !f.contains('\n')).map(|f| format!("{f}\n")).collect();
    let run = format!("{}\n", job.command.replace('\r', ""));
    let ours = tar_files(&[("hydrai-remove", remove.as_bytes(), &plain), ("hydrai-run", run.as_bytes(), &plain)]);
    for t in [tar, ours] {
        let path = format!("/containers/{id}/archive?path=%2F");
        let (status, e) = docker
            .call_for("PUT", &path, "application/x-tar", t, Duration::from_secs(300))
            .await?;
        if status >= 300 {
            bail!("couldn't put the files in the box: {}", String::from_utf8_lossy(&e).trim());
        }
    }
    docker.ok_json("POST", &format!("/containers/{id}/start"), None).await?;
    let wait = docker
        .call_for(
            "POST",
            &format!("/containers/{id}/wait"),
            "application/json",
            vec![],
            Duration::from_secs(minutes * 60),
        )
        .await;
    let code = match &wait {
        Ok((200, b)) => serde_json::from_slice::<Value>(b).ok().and_then(|v| v["StatusCode"].as_i64()),
        _ => None,
    };
    if code.is_none() {
        docker.json("POST", &format!("/containers/{id}/kill"), None).await.ok();
    }
    let logs = format!("/containers/{id}/logs?stdout=1&stderr=1&tail=3000");
    let (_, text) = docker.call("GET", &logs, "application/json", vec![]).await.unwrap_or_default();
    let mut text = String::from_utf8_lossy(&text).replace('\r', "");
    let over = text.chars().count().saturating_sub(40_000);
    text = text.chars().skip(over).collect();
    let state = docker
        .json("GET", &format!("/containers/{id}/json"), None)
        .await
        .map(|r| r.1)
        .unwrap_or_default();
    if state["State"]["OOMKilled"] == true {
        text.push_str("\n[stopped: it needed more memory than the limit]");
    }
    if code.is_none() {
        text.push_str(&format!("\n[stopped: it took longer than {minutes} minutes]"));
    }
    let passed = code == Some(0);
    if let (true, Some(name)) = (passed, &job.save) {
        let old = have(docker, &saved_image(name)).await?;
        let commit = format!("/commit?container={id}&repo={REPO}&tag={}", enc(&name.to_ascii_lowercase()));
        let (status, e) = docker
            .call_for("POST", &commit, "application/json", b"{}".to_vec(), Duration::from_secs(600))
            .await?;
        if status >= 300 {
            bail!("couldn't keep the prepared box: {}", String::from_utf8_lossy(&e).trim());
        }
        if let Some(old) = old {
            docker.json("DELETE", &format!("/images/{old}"), None).await.ok();
        }
    }
    Ok(json!({"passed": passed, "output": text}))
}
