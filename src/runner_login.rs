//! Signing a CLI in from the dashboard, so nobody needs a terminal.
//!
//! The runner starts the CLI's own sign-in in a pseudo-terminal (`script`),
//! reads the link (and for Codex the one-time code) it prints, and hands them
//! to Hydrai. For Claude, the code the browser shows afterwards is typed back
//! in; Gemini works the same way once its menu is answered in advance
//! (settings.json picks "Sign in with Google", NO_BROWSER prints the link).
//!
//! Nothing here sees a password: the person signs in on the provider's own
//! page; the CLI stores its login in the runner's home folder as usual.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};

/// A sign-in left open longer than this is stopped.
const OPEN_FOR: Duration = Duration::from_secs(15 * 60);
/// How long to wait for the CLI to print its link.
const LINK_WAIT: Duration = Duration::from_secs(25);
/// How long to wait for the CLI to finish after the code is typed in.
const FINISH_WAIT: Duration = Duration::from_secs(40);

struct Open {
    child: Child,
    stdin: ChildStdin,
    output: Arc<Mutex<String>>,
    started: Instant,
}

#[derive(Default, Clone)]
pub struct Logins {
    open: Arc<tokio::sync::Mutex<HashMap<String, Open>>>,
}

/// The CLI's own sign-in command, run in a wide terminal so links aren't wrapped.
fn command_for(cli: &str, bin: &str) -> Option<String> {
    let run = match cli {
        "claude" => format!("{bin} auth login"),
        "codex" => format!("{bin} login --device-auth"),
        // Gemini has no login command: it asks on first start. Pick Google
        // sign-in in its settings (keeping any other settings) so it goes
        // straight to the link and the "Enter the authorization code" prompt.
        "gemini" => {
            return Some(format!(
                "stty cols 4000 rows 50 2>/dev/null; mkdir -p \"$HOME/.gemini\" && node -e '{GEMINI_PICK}' && NO_BROWSER=true exec {bin}"
            ))
        }
        _ => return None,
    };
    Some(format!("stty cols 4000 rows 50 2>/dev/null; exec {run}"))
}

/// Sets security.auth.selectedType = "oauth-personal" in ~/.gemini/settings.json
/// unless a sign-in type is already chosen. No single quotes (it sits in '…').
const GEMINI_PICK: &str = r#"const f=require("path").join(process.env.HOME,".gemini","settings.json"),fs=require("fs");let s={};try{s=JSON.parse(fs.readFileSync(f,"utf8"))}catch(e){}s.security=s.security||{};s.security.auth=s.security.auth||{};if(!s.security.auth.selectedType){s.security.auth.selectedType="oauth-personal";fs.writeFileSync(f,JSON.stringify(s,null,2))}"#;

/// Where Gemini keeps its Google sign-in.
fn gemini_creds() -> std::path::PathBuf {
    std::path::Path::new(&std::env::var("HOME").unwrap_or_else(|_| "/home/node".into())).join(".gemini/oauth_creds.json")
}

fn modified(p: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Terminal colour and cursor codes out; links kept.
fn plain(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // CSI: ESC [ ... final byte
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: ESC ] ... BEL or ESC \  (hyperlinks: keep the text part)
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' {
                        chars.next();
                        break;
                    }
                }
                out.push(' ');
            }
            _ => {}
        }
    }
    out
}

/// The sign-in link, and Codex's one-time code, once the CLI has printed them.
pub fn read_prompt(cli: &str, raw: &str) -> Option<(String, Option<String>)> {
    let text = plain(raw);
    let urls: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '<' || c == '>')
        .filter(|w| w.starts_with("https://"))
        .collect();
    match cli {
        "claude" => urls
            .iter()
            .find(|u| u.contains("oauth") || u.contains("authorize"))
            .map(|u| (u.to_string(), None)),
        "gemini" => urls
            .iter()
            .find(|u| u.starts_with("https://accounts.google.com/") && u.contains("oauth2"))
            .map(|u| (u.to_string(), None)),
        _ => {
            let url = urls.iter().find(|u| u.contains("device"))?;
            let code = text.split_whitespace().find(|w| {
                let parts: Vec<&str> = w.split('-').collect();
                parts.len() == 2
                    && parts
                        .iter()
                        .all(|p| (4..=6).contains(&p.len()) && p.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
            })?;
            Some((url.to_string(), Some(code.to_string())))
        }
    }
}

impl Logins {
    /// Start (or restart) the sign-in for `cli` and return what to show.
    pub async fn start(&self, cli: &str, bin: &str) -> Result<Value, String> {
        let cmd = command_for(cli, bin).ok_or_else(|| format!("{cli} signs in only in a terminal"))?;
        let mut open = self.open.lock().await;
        if let Some(mut old) = open.remove(cli) {
            let _ = old.child.kill().await;
        }
        open.retain(|_, o| o.started.elapsed() < OPEN_FOR);
        let mut child = Command::new("script")
            .args(["-qfec", &cmd, "/dev/null"])
            .env("BROWSER", "/bin/true") // nothing to open here; the dashboard shows the link
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("couldn't start the sign-in: {e}"))?;
        let stdin = child.stdin.take().ok_or("no input to the sign-in")?;
        let mut stdout = child.stdout.take().ok_or("no output from the sign-in")?;
        let output = Arc::new(Mutex::new(String::new()));
        let sink = output.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = stdout.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        });
        let deadline = Instant::now() + LINK_WAIT;
        let found = loop {
            if let Some(p) = read_prompt(cli, &output.lock().unwrap()) {
                break Some(p);
            }
            if Instant::now() > deadline || child.try_wait().ok().flatten().is_some() {
                break None;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        let Some((url, code)) = found else {
            let _ = child.kill().await;
            let said = plain(&output.lock().unwrap()).split_whitespace().collect::<Vec<_>>().join(" ");
            return Err(format!(
                "the sign-in didn't show a link: {}",
                said.chars().take(300).collect::<String>()
            ));
        };
        open.insert(
            cli.to_string(),
            Open {
                child,
                stdin,
                output,
                started: Instant::now(),
            },
        );
        Ok(json!({"cli": cli, "url": url, "code": code, "paste_code": cli == "claude" || cli == "gemini"}))
    }

    /// Type the code from the browser into Claude's sign-in and wait for it to finish.
    pub async fn finish(&self, cli: &str, code: &str) -> Result<Value, String> {
        let code = code.trim();
        if code.is_empty() || code.len() > 512 || code.chars().any(char::is_control) {
            return Err("that doesn't look like a sign-in code".into());
        }
        let mut open = self.open.lock().await;
        let o = open.get_mut(cli).ok_or("start the sign-in again: it isn't open any more")?;
        let before = o.output.lock().unwrap().len();
        let creds_before = if cli == "gemini" { modified(&gemini_creds()) } else { None };
        o.stdin.write_all(format!("{code}\r").as_bytes()).await.map_err(|e| e.to_string())?;
        o.stdin.flush().await.map_err(|e| e.to_string())?;
        let deadline = Instant::now() + FINISH_WAIT;
        loop {
            if let Ok(Some(status)) = o.child.try_wait() {
                let said = plain(&o.output.lock().unwrap()[before..]);
                open.remove(cli);
                return if status.success() {
                    Ok(json!({"done": true}))
                } else {
                    Err(format!(
                        "sign-in failed: {}",
                        said.split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(300)
                            .collect::<String>()
                    ))
                };
            }
            // Gemini doesn't quit after signing in: it opens its chat screen.
            // The sign-in file appearing (or changing) means it worked.
            if cli == "gemini" {
                let now = modified(&gemini_creds());
                if now.is_some() && now != creds_before {
                    let _ = o.child.kill().await;
                    open.remove(cli);
                    return Ok(json!({"done": true}));
                }
                let said = plain(&o.output.lock().unwrap()[before..]).to_lowercase();
                if said.contains("invalid_grant") || said.contains("failed to authenticate") || said.contains("authentication failed") {
                    let _ = o.child.kill().await;
                    open.remove(cli);
                    return Err("Google didn't accept that code. Start the sign-in again and paste the newest code.".into());
                }
            }
            if Instant::now() > deadline {
                // Still running: it may be fine; the status shows whether the login landed.
                return Ok(json!({"done": false}));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_claude_link_from_terminal_output() {
        let raw = "\u{1b}[2mOpening browser to sign in…\u{1b}[0m\r\nIf the browser didn't open, visit:\r\n\u{1b}]8;;https://claude.ai/oauth/authorize?code=true&client_id=abc&state=xyz\u{1b}\\https://claude.ai/oauth/authorize?code=true&client_id=abc&state=xyz\u{1b}]8;;\u{1b}\\\r\nPaste code here if prompted > ";
        let (url, code) = read_prompt("claude", raw).unwrap();
        assert_eq!(url, "https://claude.ai/oauth/authorize?code=true&client_id=abc&state=xyz");
        assert_eq!(code, None);
        assert!(read_prompt("claude", "Opening browser…").is_none());
    }

    #[test]
    fn reads_the_codex_link_and_code() {
        let raw = "Follow these steps to sign in with ChatGPT using device code authorization:\r\n1. Open this link in your browser and sign in to your account\r\n   \u{1b}[94mhttps://auth.openai.com/codex/device\u{1b}[0m\r\n2. Enter this one-time code \u{1b}[90m(expires in 15 minutes)\u{1b}[0m\r\n   \u{1b}[94mABCD-12345\u{1b}[0m\r\n";
        let (url, code) = read_prompt("codex", raw).unwrap();
        assert_eq!(url, "https://auth.openai.com/codex/device");
        assert_eq!(code.as_deref(), Some("ABCD-12345"));
        // The link alone is not enough: the code is what the person types.
        assert!(read_prompt("codex", "https://auth.openai.com/codex/device").is_none());
    }

    #[test]
    fn all_three_sign_in_from_the_dashboard() {
        assert!(command_for("claude", "claude").unwrap().ends_with("exec claude auth login"));
        assert!(command_for("codex", "codex").unwrap().ends_with("exec codex login --device-auth"));
        let g = command_for("gemini", "gemini").unwrap();
        assert!(g.contains("oauth-personal") && g.ends_with("NO_BROWSER=true exec gemini"));
        assert!(!GEMINI_PICK.contains('\''), "it is wrapped in single quotes");
        assert!(command_for("opencode", "opencode").is_none());
    }

    #[test]
    fn reads_the_gemini_link() {
        let raw = "\u{1b}[<uPlease visit the following URL to authorize the application:\r\nhttps://accounts.google.com/o/oauth2/v2/auth?redirect_uri=https%3A%2F%2Fcodeassist.google.com%2Fauthcode&access_type=offline&response_type=code&client_id=abc\r\nEnter the authorization code: ";
        let (url, code) = read_prompt("gemini", raw).unwrap();
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?redirect_uri="));
        assert!(url.ends_with("client_id=abc"));
        assert_eq!(code, None);
        assert!(read_prompt("gemini", "Waiting for auth...").is_none());
    }
}
