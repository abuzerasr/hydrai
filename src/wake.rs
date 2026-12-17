//! Waking a cloud AI app: the hub speaks first, the app answers.
//!
//! Normally an app calls Hydrai. With MCP Events the app's owner tells one of
//! its chats (a ChatGPT Work chat or a Dot) to watch for `message.created`;
//! the app then subscribes at the front door with a callback address and a
//! signing secret. Hydrai sends a message there, signed the Standard Webhooks
//! way, and the chat answers through the `answer_message` tool.
//!
//! A callback may only be a public https address: every connection goes to an
//! address that was checked first, and redirects are refused.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use crate::app::AppState;
use crate::crypto::constant_time_eq;
use crate::model::{ApiKey, Resource};

pub const EVENT: &str = "message.created";
pub const ANSWER_TOOL: &str = "answer_message";
const KIND: &str = "wake";
const LIFE: i64 = 7 * 24 * 3600;
const MIN_LIFE: i64 = 3600;
/// A callback that passed its check isn't asked again for this long.
const CHECKED_SECS: i64 = 24 * 3600;
const PER_APP: usize = 10;
const KEPT: Duration = Duration::from_secs(3600);
const MAX_TEXT: usize = 20_000;

/// A message on its way: which app may answer it, and the answer.
struct Sent {
    key: Uuid,
    at: Instant,
    tell: watch::Sender<Option<String>>,
}

#[derive(Default)]
pub struct Wake {
    sent: Mutex<HashMap<String, Sent>>,
    /// Tests only: callbacks on this computer, without https.
    local: bool,
}

impl Wake {
    pub fn with_local_callbacks() -> Self {
        Wake {
            local: true,
            ..Wake::default()
        }
    }
}

pub fn definitions() -> Value {
    json!({"events": [{
        "name": EVENT,
        "description": "Another of the owner's AI agents, or the owner, sent this chat a message through Hydrai. Answer it with the answer_message tool.",
        "delivery": ["webhook"],
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        "payloadSchema": {"type": "object", "additionalProperties": false, "required": ["message_id", "from", "text"], "properties": {
            "message_id": {"type": "string", "description": "Give this to answer_message"},
            "from": {"type": "string", "description": "Who sent it"},
            "text": {"type": "string"}}}
    }]})
}

pub fn answer_tool() -> Value {
    json!({
        "name": ANSWER_TOOL, "title": "Answer a message",
        "description": "Send your answer to a message that reached you as a message.created event from Hydrai. One answer per message.",
        "inputSchema": {"type": "object", "required": ["message_id", "text"], "properties": {
            "message_id": {"type": "string", "description": "The message_id of the event"},
            "text": {"type": "string", "description": "Your complete answer"},
            "files": crate::files::param_schema("Pictures or other files that belong to your answer, also ones you just made. Whoever asked can't see this chat: a file reaches them only if you put it here.")}},
        "_meta": {"openai/fileParams": ["files"]},
        "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
    })
}

// ───────────────────────── callbacks ─────────────────────────

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_multicast()
                || a.is_broadcast()
                || a.is_documentation()
                || o[0] == 0
                || o[0] >= 240
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 192 && o[1] == 88 && o[2] == 99)
                || (o[0] == 198 && (18..20).contains(&o[1])))
        }
        IpAddr::V6(a) => match a.to_ipv4_mapped() {
            Some(v4) => public_ip(v4.into()),
            None => {
                let s = a.segments();
                // Ordinary internet addresses, minus tunnels and test ranges.
                (s[0] & 0xe000) == 0x2000
                    && !(s[0] == 0x2001 && s[1] < 0x200)
                    && !(s[0] == 0x2001 && s[1] == 0xdb8)
                    && s[0] != 0x2002
                    && !(s[0] == 0x3fff && s[1] < 0x1000)
            }
        },
    }
}

fn callback_url(url: &str, local: bool) -> Option<reqwest::Url> {
    let u = reqwest::Url::parse(url).ok().filter(|_| url.len() <= 8000)?;
    let clean = u.username().is_empty() && u.password().is_none() && u.fragment().is_none() && u.host_str().is_some();
    (clean && (local || (u.scheme() == "https" && u.port_or_known_default() == Some(443)))).then_some(u)
}

fn signing_key(secret: &str) -> Option<Vec<u8>> {
    let k = B64.decode(secret.strip_prefix("whsec_")?).ok()?;
    (24..=64).contains(&k.len()).then_some(k)
}

fn signature(key: &[u8], id: &str, time: i64, body: &str) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(format!("{id}.{time}.{body}").as_bytes());
    format!("v1,{}", B64.encode(m.finalize().into_bytes()))
}

/// A client for one address from outside: it connects only where the check
/// looked, and follows no redirect by itself.
pub(crate) async fn public_client(state: &AppState, url: &str, time: Duration) -> Result<(reqwest::Url, reqwest::Client), &'static str> {
    let local = state.wake.local;
    let u = callback_url(url, local).ok_or("invalid_url")?;
    let host = u.host_str().unwrap_or("").trim_matches(['[', ']']).to_string();
    let port = u.port_or_known_default().unwrap_or(443);
    let found: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| "unreachable")?
        .collect();
    if found.is_empty() || (!local && !found.iter().all(|a| public_ip(a.ip()))) {
        return Err("address_not_allowed");
    }
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(time)
        .resolve_to_addrs(&host, &found)
        .build()
        .map_err(|_| "unreachable")?;
    Ok((u, http))
}

/// One signed request. Connects only to addresses that were checked as public.
async fn post(state: &AppState, sub: &str, url: &str, secret: &str, id: &str, body: &Value) -> Result<(u16, String), &'static str> {
    let key = signing_key(secret).ok_or("invalid_secret")?;
    let (u, http) = public_client(state, url, Duration::from_secs(10)).await?;
    let (body, time) = (body.to_string(), Utc::now().timestamp());
    let r = http
        .post(u)
        .header("content-type", "application/json")
        .header("webhook-id", id)
        .header("webhook-timestamp", time.to_string())
        .header("webhook-signature", signature(&key, id, time, &body))
        .header("x-mcp-subscription-id", sub)
        .body(body)
        .send()
        .await
        .map_err(|e| if e.is_timeout() { "timeout" } else { "unreachable" })?;
    let status = r.status().as_u16();
    let mut text = Vec::new();
    let mut r = r;
    while let Ok(Some(c)) = r.chunk().await {
        text.extend_from_slice(&c);
        if text.len() > 4096 {
            break;
        }
    }
    Ok((status, String::from_utf8_lossy(&text).into_owned()))
}

async fn check_callback(state: &AppState, sub: &str, url: &str, secret: &str) -> Result<(), &'static str> {
    let (id, challenge) = (Uuid::new_v4().simple().to_string(), Uuid::new_v4().simple().to_string());
    let body = json!({"type": "verification", "challenge": challenge});
    let (status, text) = post(state, sub, url, secret, &format!("msg_verification_{id}"), &body).await?;
    let back = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
    if (200..300).contains(&status) && back["challenge"].as_str().is_some_and(|c| constant_time_eq(c, &challenge)) {
        Ok(())
    } else {
        Err("challenge_failed")
    }
}

// ───────────────────────── subscriptions ─────────────────────────

type RpcError = (i64, String, Value);

fn bad(text: &str) -> RpcError {
    (-32602, text.into(), Value::Null)
}

fn sub_id(key: &ApiKey, url: &str) -> String {
    let h = Sha256::digest(format!("{}\n{url}\n{EVENT}", key.id));
    format!("sub_{}", h.iter().take(16).map(|b| format!("{b:02x}")).collect::<String>())
}

/// The callback address of a request for our one event.
fn asked(params: &Value) -> Result<&str, RpcError> {
    if params["name"] != EVENT {
        return Err(bad("no such event"));
    }
    if params["arguments"].as_object().is_some_and(|a| !a.is_empty()) {
        return Err(bad("this event takes no arguments"));
    }
    params["delivery"]["url"].as_str().ok_or_else(|| bad("delivery.url is required"))
}

fn until(r: &Resource) -> i64 {
    r.spec["until"].as_i64().unwrap_or(0)
}

async fn subscriptions(state: &AppState, key: Uuid) -> Vec<Resource> {
    let id = key.to_string();
    let mut all = state.store.resources(KIND).await.unwrap_or_default();
    all.retain(|r| r.str("key") == Some(&id) && until(r) > Utc::now().timestamp());
    all
}

pub async fn subscribe(state: &AppState, key: &ApiKey, params: &Value) -> Result<Value, RpcError> {
    let store = |e: anyhow::Error| (-32603, format!("could not save it: {e}"), Value::Null);
    let url = asked(params)?;
    let d = &params["delivery"];
    if d["mode"] != "webhook" {
        return Err(bad("only webhook delivery is supported"));
    }
    let secret = d["secret"].as_str().filter(|s| signing_key(s).is_some());
    let secret = secret.ok_or_else(|| bad("delivery.secret must be whsec_ and 24 to 64 bytes in base64"))?;
    let refused = |why: &str| {
        tracing::warn!(app = %key.name, why, "the callback of a chat failed its check");
        (-32015, "CallbackEndpointError".to_string(), json!({"reason": why}))
    };
    if callback_url(url, state.wake.local).is_none() {
        return Err(refused("invalid_url"));
    }
    let (id, now) = (sub_id(key, url), Utc::now().timestamp());
    let old = state.store.resource(KIND, &id).await.map_err(store)?;
    if old.is_none() && subscriptions(state, key.id).await.len() >= PER_APP {
        return Err(bad("this app already has the most chats Hydrai can wake"));
    }
    let checked = old
        .as_ref()
        .and_then(|o| o.spec["checked"].as_i64())
        .filter(|t| now - t < CHECKED_SECS);
    let checked = match checked {
        Some(t) => t,
        None => {
            check_callback(state, &id, url, secret).await.map_err(refused)?;
            now
        }
    };
    let life = d["ttlMs"]
        .as_i64()
        .or(params["ttlMs"].as_i64())
        .map_or(LIFE, |ms| (ms / 1000).clamp(MIN_LIFE, LIFE));
    let since = old.as_ref().and_then(|o| o.spec["since"].as_i64()).unwrap_or(now);
    state
        .store
        .put_resource(Resource {
            kind: KIND.into(),
            name: id.clone(),
            spec: json!({"key": key.id, "url": url, "since": since, "until": now + life, "checked": checked}),
            secrets: BTreeMap::from([("signing".to_string(), secret.to_string())]),
            enabled: true,
        })
        .await
        .map_err(store)?;
    tracing::info!(app = %key.name, "a chat can now be woken");
    let before = DateTime::<Utc>::from_timestamp(now + life, 0).unwrap_or_else(|| Utc::now() + TimeDelta::seconds(life));
    Ok(json!({"id": id, "refreshBefore": before.to_rfc3339_opts(SecondsFormat::Secs, true), "cursor": null, "truncated": false}))
}

pub async fn unsubscribe(state: &AppState, key: &ApiKey, params: &Value) -> Result<Value, RpcError> {
    let id = sub_id(key, asked(params)?);
    state
        .store
        .delete_resource(KIND, &id)
        .await
        .map_err(|e| (-32603, e.to_string(), Value::Null))?;
    tracing::info!(app = %key.name, "a chat stopped listening");
    Ok(json!({}))
}

// ───────────────────────── messages ─────────────────────────

/// Send `text` to the app's newest listening chat and wait for its answer.
pub async fn ask(state: &AppState, key: Uuid, from: &str, text: &str, wait: Duration) -> Result<String, String> {
    // A full job may have a list of files under it.
    if text.trim().is_empty() || text.chars().count() > MAX_TEXT + 2000 {
        return Err(format!("write a message of at most {MAX_TEXT} characters"));
    }
    let chats = subscriptions(state, key).await;
    let chat = chats
        .iter()
        .max_by_key(|r| r.spec["since"].as_i64())
        .ok_or("no chat of this app is listening yet")?;
    let id = format!("msg_{}", Uuid::new_v4().simple());
    let (tell, mut answer) = watch::channel(None);
    {
        let mut sent = state.wake.sent.lock().unwrap();
        sent.retain(|_, s| s.at.elapsed() < KEPT);
        sent.insert(
            id.clone(),
            Sent {
                key,
                at: Instant::now(),
                tell,
            },
        );
    }
    let event = json!({"eventId": id, "name": EVENT, "cursor": null,
        "timestamp": Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        "data": {"message_id": id, "from": from, "text": text}});
    let (url, secret) = (chat.str("url").unwrap_or(""), chat.secret("signing").unwrap_or(""));
    let mut last = String::new();
    for pause in [0, 2, 8] {
        tokio::time::sleep(Duration::from_secs(pause)).await;
        match post(state, &chat.name, url, secret, &id, &event).await {
            Ok((200..=299, _)) => {
                last.clear();
                break;
            }
            Ok((410, _)) => {
                let _ = state.store.delete_resource(KIND, &chat.name).await;
                return Err("that chat stopped listening".into());
            }
            Ok((s, _)) => last = format!("status {s}"),
            Err(why) => last = why.into(),
        }
        if last == "status 413" {
            break;
        }
    }
    if !last.is_empty() {
        return Err(format!("the app didn't take the message ({last})"));
    }
    tracing::info!("a message was delivered to a chat");
    let got = tokio::time::timeout(wait, answer.wait_for(Option::is_some))
        .await
        .map(|r| r.ok().and_then(|v| v.clone()));
    match got {
        Ok(Some(text)) => Ok(text),
        _ => Err("the app took the message, but its chat has not answered yet".into()),
    }
}

/// A job for an agent that is such a chat (`connect: "app"`).
pub async fn send(state: &AppState, agent: &Resource, from: &str, task: &str) -> Result<String, String> {
    let key = agent
        .str("key")
        .and_then(|k| Uuid::parse_str(k).ok())
        .ok_or("this agent has no app")?;
    let on = state.store.keys().await.map_err(|e| e.to_string())?;
    if !on.iter().any(|k| k.id == key && k.is_usable(Utc::now())) {
        return Err(format!("{}: its app is disconnected", agent.name));
    }
    ask(state, key, from, task, crate::outside::JOB_TIMEOUT)
        .await
        .map_err(|e| format!("{}: {e}", agent.name))
}

/// How many chats of this app listen right now.
pub async fn listening(state: &AppState, key: Uuid) -> usize {
    subscriptions(state, key).await.len()
}

/// The app's answer. Saying it twice is fine; another app's message isn't.
pub async fn answer(state: &AppState, key: &ApiKey, args: &Value) -> Result<String, String> {
    let id = args["message_id"].as_str().unwrap_or("").trim();
    let mine = |s: &&Sent| s.key == key.id && s.at.elapsed() < KEPT;
    let gone = "no such message; messages can be answered for an hour";
    if state
        .wake
        .sent
        .lock()
        .unwrap()
        .get(id)
        .filter(mine)
        .ok_or(gone)?
        .tell
        .borrow()
        .is_some()
    {
        return Ok("This message already has your answer.".into());
    }
    let files = crate::files::from_app(state, &args["files"]).await?;
    let text: String = args["text"].as_str().unwrap_or("").trim().chars().take(MAX_TEXT).collect();
    if text.is_empty() && files.is_empty() {
        return Err("text is required".into());
    }
    let text = crate::files::with_links(state, &text, &files).await;
    let sent = state.wake.sent.lock().unwrap();
    sent.get(id).filter(mine).ok_or(gone)?.tell.send_replace(Some(text));
    Ok(match files.len() {
        0 => "Delivered.".into(),
        n => format!("Delivered with {n} file(s)."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_like_standard_webhooks() {
        // The example from the Standard Webhooks documentation.
        let key = signing_key("whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw").unwrap();
        assert_eq!(
            signature(&key, "msg_p5jXN8AQM9LWM0D4loKWxJek", 1614265330, r#"{"test": 2432232314}"#),
            "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE="
        );
        assert!(signing_key("whsec_c2hvcnQ=").is_none() && signing_key("plain").is_none());
    }

    #[test]
    fn callbacks_are_public_https_only() {
        for bad in [
            "http://a.example/x",
            "https://a.example:8443/x",
            "https://u@a.example/",
            "https://a.example/#f",
            "ftp://a",
            "",
        ] {
            assert!(callback_url(bad, false).is_none(), "{bad}");
        }
        assert!(callback_url("https://chatgpt.com/cb/1", false).is_some());
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "100.121.1.1",
            "169.254.169.254",
            "192.168.1.1",
            "172.17.0.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
            "2002::1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "104.18.32.47", "2606:4700::1111"] {
            assert!(public_ip(ip.parse().unwrap()), "{ip}");
        }
    }
}
