//! Channels: people talk to a model, blend or agent from the apps they use.
//!
//! A channel is a `resources` row of kind `channel`:
//! `{"type": "telegram", "model": "smart"}` or `{"type": "slack", "agent": "helper"}`,
//! plus optional `instructions`, `memory` (messages remembered per chat),
//! `allowed_users`, `rpm` and `daily_tokens`.
//!
//! Types: telegram (webhook or polling), slack (Events API), discord
//! (slash commands), whatsapp (Cloud API), webchat (a chat bubble for any
//! website, or a full page), webhook (your own app: POST text, get a reply).
//! Every incoming request is checked with that platform's own signature or
//! secret; replies go out with the platform's bot token.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::app::AppState;
use crate::crypto;
use crate::limits::Verdict;
use crate::model::{ApiKey, Resource};
use crate::{agents, proxy};

const TYPES: &[&str] = &["telegram", "slack", "discord", "whatsapp", "webchat", "webhook"];
const DEFAULT_MEMORY: i64 = 20;
const MAX_TEXT: usize = 8000;
const SORRY: &str = "Sorry, I couldn't answer just now. Please try again in a moment.";

fn kind(ch: &Resource) -> &str {
    ch.str("type").unwrap_or("")
}

// ───────────────────────── setup ─────────────────────────

pub fn validate(spec: &Value) -> Result<(), String> {
    let t = spec["type"].as_str().unwrap_or("");
    if !TYPES.contains(&t) {
        return Err(format!("type must be one of: {}", TYPES.join(", ")));
    }
    let has = |f: &str| spec[f].as_str().is_some_and(|s| !s.is_empty());
    if spec["helper"] == true {
        // The setup helper changes Hydrai: only in Telegram, only for named people.
        if t != "telegram" {
            return Err("the setup helper answers only in Telegram".into());
        }
        if has("model") || has("agent") {
            return Err("a helper channel answers with the helper, not a model or agent".into());
        }
        if spec["allowed_users"].as_array().map_or(true, |u| u.is_empty()) {
            return Err("the setup helper changes settings: name the Telegram users who may use it".into());
        }
    } else if has("model") == has("agent") {
        return Err("a channel answers with a model or an agent: set one of them".into());
    }
    if spec["mine"] == true {
        // "Only me" lets the channel use the owner's subscriptions: only where the
        // app itself says who is writing, and only for named people.
        if matches!(t, "webchat" | "webhook") {
            return Err("only a chat app (Telegram, Slack, Discord, WhatsApp) can be just for you".into());
        }
        if spec["allowed_users"].as_array().map_or(true, |u| u.is_empty()) {
            return Err("a channel just for you needs your own user name or id in allowed_users".into());
        }
    }
    match t {
        "telegram" if !matches!(spec["mode"].as_str(), None | Some("webhook") | Some("polling")) => {
            return Err("mode must be webhook or polling".into());
        }
        "discord" => {
            if !has("application_id") || !has("public_key") {
                return Err("discord needs application_id and public_key (from the Discord developer portal)".into());
            }
            if hex::decode(spec["public_key"].as_str().unwrap()).map_or(true, |k| k.len() != 32) {
                return Err("public_key must be the 64-character hex key from Discord".into());
            }
        }
        "whatsapp" if !has("phone_number_id") => {
            return Err("whatsapp needs phone_number_id (from Meta's WhatsApp setup page)".into());
        }
        _ => {}
    }
    if let Some(m) = spec.get("memory") {
        if m.as_i64().map_or(true, |m| !(0..=200).contains(&m)) {
            return Err("memory must be 0–200 messages".into());
        }
    }
    Ok(())
}

/// Secrets Hydrai makes itself, so the owner never has to invent them.
pub fn prepare(spec: &Value, secrets: &mut BTreeMap<String, String>) {
    let mut ensure = |name: &str| {
        secrets
            .entry(name.to_string())
            .or_insert_with(|| crypto::new_api_key().replace("hyd_", ""));
    };
    match spec["type"].as_str() {
        Some("telegram") => ensure("webhook_secret"),
        Some("whatsapp") => ensure("verify_token"),
        Some("webhook") => ensure("token"),
        _ => {}
    }
}

fn public_url(ch: &Resource) -> Option<String> {
    ch.str("public_url")
        .map(str::to_string)
        .or_else(|| std::env::var("HYDRAI_PUBLIC_URL").ok().filter(|s| !s.is_empty()))
        .map(|u| u.trim_end_matches('/').to_string())
}

/// After a channel is saved: point the platform at Hydrai, or start polling.
/// Returns a plain note when something still needs doing.
pub async fn on_saved(state: &AppState, ch: &Resource) -> Option<String> {
    stop_poller(state, &ch.name);
    if !ch.enabled {
        return None;
    }
    let result = match kind(ch) {
        "telegram" => setup_telegram(state, ch).await,
        "discord" => setup_discord(state, ch).await,
        _ => Ok(()),
    };
    match result {
        Ok(()) => None,
        Err(e) => {
            tracing::warn!(channel = %ch.name, error = %e, "channel setup needs attention");
            Some(e)
        }
    }
}

/// At start-up: resume polling for Telegram channels that use it.
pub async fn start_all(state: &AppState) {
    for ch in state.store.resources("channel").await.unwrap_or_default() {
        if ch.enabled && kind(&ch) == "telegram" && ch.str("mode") == Some("polling") {
            start_poller(state, ch);
        }
    }
}

// ───────────────────────── the shared brain ─────────────────────────

/// A stable id per channel, so its usage and limits stay together.
fn channel_key(ch: &Resource) -> ApiKey {
    let digest = Sha256::digest(format!("hydrai-channel:{}", ch.name));
    let mut key = ApiKey::internal(Uuid::from_slice(&digest[..16]).unwrap_or_default(), &format!("channel {}", ch.name));
    key.rpm_limit = Some(ch.spec["rpm"].as_i64().unwrap_or(30));
    // A public web chat gets a daily cap unless the owner sets one.
    key.daily_token_limit = ch.spec["daily_tokens"].as_i64().or((kind(ch) == "webchat").then_some(200_000));
    // Just for the owner (named users only, checked in validate): may use subscriptions.
    key.personal = ch.spec["mine"] == true && ch.spec["allowed_users"].as_array().is_some_and(|u| !u.is_empty());
    key
}

pub(crate) fn allowed(ch: &Resource, ids: &[&str]) -> bool {
    match ch.spec["allowed_users"].as_array() {
        Some(list) if !list.is_empty() => list.iter().any(|u| {
            let u = u.as_str().map(str::to_string).unwrap_or_else(|| u.to_string());
            ids.iter()
                .any(|id| !id.is_empty() && u.trim_start_matches('@').eq_ignore_ascii_case(id.trim_start_matches('@')))
        }),
        _ => true,
    }
}

/// Answer one message in one chat, with that chat's memory.
pub async fn answer(state: &AppState, ch: &Resource, chat: &str, who: &str, text: &str) -> Result<String, String> {
    let text: String = text.trim().chars().take(MAX_TEXT).collect();
    let command = text.split_whitespace().next().unwrap_or("").split('@').next().unwrap_or("");
    if command == "/reset" || command == "/new" {
        let _ = state.store.forget(&ch.name, chat).await;
        return Ok("Okay, starting fresh.".into());
    }
    if command == "/start" {
        return Ok(ch.str("greeting").unwrap_or("Hi! Ask me anything.").to_string());
    }
    let key = channel_key(ch);
    match state.limiter.check(&key).await {
        Ok(Verdict::Deny { .. }) => return Ok("I'm getting a lot of messages right now. Please try again in a minute.".into()),
        Ok(Verdict::Allow) => {}
        Err(e) => tracing::warn!(error = %e, "limit check failed; allowing message"),
    }
    let memory = ch.spec["memory"].as_i64().unwrap_or(DEFAULT_MEMORY);
    let history = if memory > 0 {
        state.store.conversation(&ch.name, chat, memory).await.unwrap_or_default()
    } else {
        vec![]
    };
    state.emit(json!({"type": "channel", "phase": "in", "channel": ch.name, "via": kind(ch), "who": who, "text": clip(&text)}));
    let started = std::time::Instant::now();
    let reply = if let Some(agent) = ch.str("agent") {
        let task = if history.is_empty() {
            text.clone()
        } else {
            let past: Vec<String> = history
                .iter()
                .map(|(r, c)| format!("{}: {c}", if r == "user" { "User" } else { "You" }))
                .collect();
            format!("Conversation so far:\n{}\n\nNew message from the user: {text}", past.join("\n"))
        };
        agents::run_named(state, &key, agent, &task, &format!("{} via {}", who, kind(ch)), None).await
    } else {
        let model = ch.str("model").unwrap_or_default();
        let mut messages = Vec::new();
        if let Some(i) = ch.str("instructions") {
            messages.push(json!({"role": "system", "content": i}));
        }
        for (role, content) in &history {
            messages.push(json!({"role": role, "content": content}));
        }
        messages.push(json!({"role": "user", "content": text}));
        proxy::complete(state, &key, &HeaderMap::new(), json!({"messages": messages}), model)
            .await
            .map(|a| a["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string())
    };
    match &reply {
        Ok(r) => {
            if memory > 0 {
                let _ = state.store.remember(&ch.name, chat, "user", &text).await;
                let _ = state.store.remember(&ch.name, chat, "assistant", r).await;
            }
            state.emit(
                json!({"type": "channel", "phase": "out", "channel": ch.name, "via": kind(ch), "who": who,
                "text": clip(r), "ms": started.elapsed().as_millis() as u64}),
            );
        }
        Err(e) => {
            tracing::warn!(channel = %ch.name, error = %e, "channel reply failed");
            state.emit(json!({"type": "channel", "phase": "error", "channel": ch.name, "via": kind(ch), "who": who, "text": clip(e)}));
        }
    }
    reply
}

fn clip(s: &str) -> String {
    let mut out: String = s.chars().take(280).collect();
    if s.chars().count() > 280 {
        out.push('…');
    }
    out
}

/// Long replies split into pieces a platform accepts, at line breaks when possible.
pub fn split(text: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in text.split_inclusive('\n') {
        if cur.chars().count() + line.chars().count() > max && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        if line.chars().count() > max {
            let chars: Vec<char> = line.chars().collect();
            for piece in chars.chunks(max) {
                out.push(piece.iter().collect());
            }
        } else {
            cur.push_str(line);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push("…".into());
    }
    out
}

async fn load(state: &AppState, name: &str) -> Option<Resource> {
    match state.store.resource("channel", name).await {
        Ok(Some(c)) if c.enabled => Some(c),
        _ => None,
    }
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "no such channel").into_response()
}

fn hmac_hex(secret: &str, data: &[u8]) -> String {
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    m.update(data);
    hex::encode(m.finalize().into_bytes())
}

/// `POST /hooks/{channel}`: every platform's incoming messages.
pub async fn hook(State(state): State<AppState>, Path(name): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(ch) = load(&state, &name).await else { return not_found() };
    match kind(&ch) {
        "telegram" => telegram_hook(state, ch, &headers, &body),
        "slack" => slack_hook(state, ch, &headers, &body),
        "discord" => discord_hook(state, ch, &headers, &body),
        "whatsapp" => whatsapp_hook(state, ch, &headers, &body),
        "webhook" => webhook_hook(state, ch, &headers, &body).await,
        _ => not_found(),
    }
}

/// `GET /hooks/{channel}`: WhatsApp's one-time address check.
pub async fn verify(State(state): State<AppState>, Path(name): Path<String>, Query(q): Query<BTreeMap<String, String>>) -> Response {
    let Some(ch) = load(&state, &name).await else { return not_found() };
    let token_ok = matches!((q.get("hub.verify_token"), ch.secret("verify_token")), (Some(a), Some(b)) if crypto::constant_time_eq(a, b));
    if kind(&ch) == "whatsapp" && q.get("hub.mode").map(String::as_str) == Some("subscribe") && token_ok {
        return q.get("hub.challenge").cloned().unwrap_or_default().into_response();
    }
    StatusCode::FORBIDDEN.into_response()
}

// ───────────────────────── Telegram ─────────────────────────

fn tg_url(ch: &Resource, method: &str) -> Option<String> {
    let token = ch.secret("bot_token")?;
    Some(format!(
        "{}/bot{token}/{method}",
        ch.str("api_base").unwrap_or("https://api.telegram.org")
    ))
}

pub(crate) async fn tg(state: &AppState, ch: &Resource, method: &str, body: Value) -> Result<Value, String> {
    let url = tg_url(ch, method).ok_or("add the bot token from @BotFather")?;
    let resp = state
        .http
        .post(url)
        .json(&body)
        .timeout(Duration::from_secs(40))
        .send()
        .await
        .map_err(|e| {
            // The token is in the address: never let it reach a message.
            proxy::redact(&proxy::describe(e), ch.secret("bot_token"))
        })?;
    let v: Value = resp.json().await.map_err(|_| "Telegram sent an unreadable answer".to_string())?;
    if v["ok"] != true {
        return Err(format!("Telegram: {}", v["description"].as_str().unwrap_or("error")));
    }
    Ok(v["result"].clone())
}

async fn setup_telegram(state: &AppState, ch: &Resource) -> Result<(), String> {
    if ch.secret("bot_token").is_none() {
        return Err("add the bot token from @BotFather".into());
    }
    if ch.str("mode") == Some("polling") {
        tg(state, ch, "deleteWebhook", json!({})).await?;
        start_poller(state, ch.clone());
        return Ok(());
    }
    let base =
        public_url(ch).ok_or("Telegram needs Hydrai's public https address: set public_url (or HYDRAI_PUBLIC_URL), or use polling mode")?;
    tg(
        state,
        ch,
        "setWebhook",
        json!({"url": format!("{base}/hooks/{}", ch.name), "secret_token": ch.secret("webhook_secret"),
            "allowed_updates": ["message", "callback_query"], "drop_pending_updates": false}),
    )
    .await
    .map(|_| ())
}

fn telegram_hook(state: AppState, ch: Resource, headers: &HeaderMap, body: &[u8]) -> Response {
    let sent = headers
        .get("x-telegram-bot-api-secret-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !ch.secret("webhook_secret").is_some_and(|s| crypto::constant_time_eq(sent, s)) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Ok(update) = serde_json::from_slice::<Value>(body) {
        tokio::spawn(async move { telegram_update(&state, &ch, &update).await });
    }
    StatusCode::OK.into_response()
}

async fn telegram_update(state: &AppState, ch: &Resource, update: &Value) {
    if update["callback_query"].is_object() && crate::projects::tapped(state, ch, &update["callback_query"]).await {
        return;
    }
    crate::projects::seen_owner(state, ch, &update["message"]).await;
    if ch.spec["helper"] == true {
        return crate::helper_tg::update(state, ch, update).await;
    }
    let msg = &update["message"];
    let Some(text) = msg["text"].as_str().or_else(|| msg["caption"].as_str()) else {
        return;
    };
    let chat = msg["chat"]["id"].as_i64().unwrap_or(0);
    let from_id = msg["from"]["id"].as_i64().map(|i| i.to_string()).unwrap_or_default();
    let username = msg["from"]["username"].as_str().unwrap_or("");
    // In groups, answer only "/ask …" or replies to the bot.
    let private = msg["chat"]["type"] == "private";
    let to_bot = msg["reply_to_message"]["from"]["is_bot"] == true;
    let text = match text.strip_prefix("/ask") {
        Some(rest) => rest.split_once(' ').map(|x| x.1).unwrap_or("").to_string(),
        None if private || to_bot => text.to_string(),
        None => return,
    };
    if text.trim().is_empty() {
        return;
    }
    let reply = if !allowed(ch, &[&from_id, username]) {
        if !private {
            return; // don't announce ourselves in groups
        }
        "This bot is private.".to_string()
    } else {
        let _ = tg(state, ch, "sendChatAction", json!({"chat_id": chat, "action": "typing"})).await;
        let who = if username.is_empty() {
            from_id.clone()
        } else {
            format!("@{username}")
        };
        answer(state, ch, &chat.to_string(), &who, &text)
            .await
            .unwrap_or_else(|_| SORRY.into())
    };
    for part in split(&reply, 4000) {
        send_md(state, ch, json!({"chat_id": chat}), &part).await;
    }
}

/// Send a markdown text as Telegram HTML (bold, italic, code); if Telegram
/// doesn't take the HTML, send it again as plain text.
pub(crate) async fn send_md(state: &AppState, ch: &Resource, mut body: Value, text: &str) {
    let plain = body.clone();
    body["text"] = json!(crate::tg_format::html(text));
    body["parse_mode"] = json!("HTML");
    if tg(state, ch, "sendMessage", body).await.is_ok() {
        return;
    }
    let mut body = plain;
    body["text"] = json!(text);
    if let Err(e) = tg(state, ch, "sendMessage", body).await {
        tracing::warn!(channel = %ch.name, error = %e, "telegram send failed");
    }
}

fn stop_poller(state: &AppState, name: &str) {
    if let Some(h) = state.pollers.lock().unwrap().remove(name) {
        h.abort();
    }
}

fn start_poller(state: &AppState, ch: Resource) {
    let name = ch.name.clone();
    let st = state.clone();
    let task = tokio::spawn(async move {
        let mut offset: i64 = 0;
        loop {
            match tg(
                &st,
                &ch,
                "getUpdates",
                json!({"offset": offset, "timeout": 30, "allowed_updates": ["message", "callback_query"]}),
            )
            .await
            {
                Ok(updates) => {
                    for u in updates.as_array().into_iter().flatten() {
                        offset = offset.max(u["update_id"].as_i64().unwrap_or(0) + 1);
                        let (st2, ch2, u2) = (st.clone(), ch.clone(), u.clone());
                        tokio::spawn(async move { telegram_update(&st2, &ch2, &u2).await });
                    }
                }
                Err(e) => {
                    tracing::warn!(channel = %ch.name, error = %e, "telegram polling failed; retrying");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    });
    if let Some(old) = state.pollers.lock().unwrap().insert(name, task.abort_handle()) {
        old.abort();
    }
}

// ───────────────────────── Slack ─────────────────────────

fn slack_signed(ch: &Resource, headers: &HeaderMap, body: &[u8]) -> bool {
    let (Some(secret), Some(ts), Some(sig)) = (
        ch.secret("signing_secret"),
        headers.get("x-slack-request-timestamp").and_then(|v| v.to_str().ok()),
        headers.get("x-slack-signature").and_then(|v| v.to_str().ok()),
    ) else {
        return false;
    };
    let fresh = ts.parse::<i64>().is_ok_and(|t| (chrono::Utc::now().timestamp() - t).abs() <= 300);
    let mut base = format!("v0:{ts}:").into_bytes();
    base.extend_from_slice(body);
    fresh && crypto::constant_time_eq(sig, &format!("v0={}", hmac_hex(secret, &base)))
}

fn slack_hook(state: AppState, ch: Resource, headers: &HeaderMap, body: &[u8]) -> Response {
    if !slack_signed(&ch, headers, body) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if v["type"] == "url_verification" {
        return Json(json!({"challenge": v["challenge"]})).into_response();
    }
    // Slack re-sends when we are slow; the first delivery is already being answered.
    if headers.contains_key("x-slack-retry-num") {
        return StatusCode::OK.into_response();
    }
    let ev = v["event"].clone();
    let is_dm = ev["type"] == "message" && ev["channel_type"] == "im";
    if v["type"] != "event_callback" || !(is_dm || ev["type"] == "app_mention") || !ev["bot_id"].is_null() || !ev["subtype"].is_null() {
        return StatusCode::OK.into_response();
    }
    tokio::spawn(async move {
        let channel = ev["channel"].as_str().unwrap_or("").to_string();
        let user = ev["user"].as_str().unwrap_or("").to_string();
        let thread = ev["thread_ts"].as_str().or_else(|| ev["ts"].as_str()).unwrap_or("").to_string();
        // Drop the "<@U123>" mention of the bot itself.
        let raw = ev["text"].as_str().unwrap_or("");
        let text = raw
            .split_whitespace()
            .filter(|w| !(w.starts_with("<@") && w.ends_with('>')))
            .collect::<Vec<_>>()
            .join(" ");
        let chat = if is_dm { channel.clone() } else { format!("{channel}:{thread}") };
        let reply = if allowed(&ch, &[&user]) {
            answer(&state, &ch, &chat, &user, &text).await.unwrap_or_else(|_| SORRY.into())
        } else {
            "This assistant is private.".into()
        };
        let mut msg = json!({"channel": channel, "text": reply});
        if !is_dm {
            msg["thread_ts"] = json!(thread);
        }
        let url = format!("{}/chat.postMessage", ch.str("api_base").unwrap_or("https://slack.com/api"));
        let sent = state
            .http
            .post(url)
            .bearer_auth(ch.secret("bot_token").unwrap_or(""))
            .json(&msg)
            .send()
            .await;
        match sent {
            Ok(r) => {
                let v: Value = r.json().await.unwrap_or_default();
                if v["ok"] != true {
                    tracing::warn!(channel = %ch.name, error = %v["error"], "slack send failed");
                }
            }
            Err(e) => tracing::warn!(channel = %ch.name, error = %proxy::describe(e), "slack send failed"),
        }
    });
    StatusCode::OK.into_response()
}

// ───────────────────────── Discord ─────────────────────────

fn discord_api(ch: &Resource) -> &str {
    ch.str("api_base").unwrap_or("https://discord.com/api/v10")
}

async fn setup_discord(state: &AppState, ch: &Resource) -> Result<(), String> {
    let token = ch
        .secret("bot_token")
        .ok_or("add the bot token from the Discord developer portal")?;
    let app = ch.str("application_id").unwrap_or_default();
    let commands = json!([
        {"name": "ask", "description": "Ask the assistant", "options": [{"type": 3, "name": "question", "description": "Your question", "required": true}]},
        {"name": "reset", "description": "Start a new conversation"}
    ]);
    let r = state
        .http
        .put(format!("{}/applications/{app}/commands", discord_api(ch)))
        .header("authorization", format!("Bot {token}"))
        .json(&commands)
        .send()
        .await
        .map_err(proxy::describe)?;
    if !r.status().is_success() {
        let code = r.status().as_u16();
        return Err(format!(
            "Discord refused the /ask command ({code}): {}",
            r.text().await.unwrap_or_default().chars().take(200).collect::<String>()
        ));
    }
    let base = public_url(ch).ok_or("set public_url (or HYDRAI_PUBLIC_URL) so you can paste the Interactions address into Discord")?;
    tracing::info!(channel = %ch.name, url = %format!("{base}/hooks/{}", ch.name), "discord: paste this as the Interactions Endpoint URL");
    Ok(())
}

fn discord_signed(ch: &Resource, headers: &HeaderMap, body: &[u8]) -> bool {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let (Some(sig), Some(ts)) = (
        headers
            .get("x-signature-ed25519")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| hex::decode(s).ok()),
        headers.get("x-signature-timestamp").and_then(|v| v.to_str().ok()),
    ) else {
        return false;
    };
    let Some(key) = ch
        .str("public_key")
        .and_then(|k| hex::decode(k).ok())
        .and_then(|k| <[u8; 32]>::try_from(k).ok())
        .and_then(|k| VerifyingKey::from_bytes(&k).ok())
    else {
        return false;
    };
    let Ok(sig) = <[u8; 64]>::try_from(sig) else { return false };
    let mut msg = ts.as_bytes().to_vec();
    msg.extend_from_slice(body);
    key.verify(&msg, &Signature::from_bytes(&sig)).is_ok()
}

fn discord_hook(state: AppState, ch: Resource, headers: &HeaderMap, body: &[u8]) -> Response {
    if !discord_signed(&ch, headers, body) {
        return (StatusCode::UNAUTHORIZED, "bad signature").into_response();
    }
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match v["type"].as_i64() {
        Some(1) => return Json(json!({"type": 1})).into_response(),
        Some(2) => {}
        _ => return Json(json!({"type": 4, "data": {"content": "I only answer /ask."}})).into_response(),
    }
    let user = v["member"]["user"]["id"]
        .as_str()
        .or_else(|| v["user"]["id"].as_str())
        .unwrap_or("")
        .to_string();
    let name = v["member"]["user"]["username"]
        .as_str()
        .or_else(|| v["user"]["username"].as_str())
        .unwrap_or("")
        .to_string();
    let chat = format!("{}:{user}", v["channel_id"].as_str().unwrap_or("dm"));
    let command = v["data"]["name"].as_str().unwrap_or("");
    if !allowed(&ch, &[&user, &name]) {
        return Json(json!({"type": 4, "data": {"content": "This assistant is private.", "flags": 64}})).into_response();
    }
    let text = if command == "reset" {
        "/reset".to_string()
    } else {
        v["data"]["options"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|o| o["name"] == "question")
            .and_then(|o| o["value"].as_str())
            .unwrap_or("")
            .to_string()
    };
    let token = v["token"].as_str().unwrap_or("").to_string();
    tokio::spawn(async move {
        let reply = answer(&state, &ch, &chat, &name, &text).await.unwrap_or_else(|_| SORRY.into());
        let parts = split(&reply, 1900);
        let url = format!(
            "{}/webhooks/{}/{token}",
            discord_api(&ch),
            ch.str("application_id").unwrap_or_default()
        );
        let first = state
            .http
            .patch(format!("{url}/messages/@original"))
            .json(&json!({"content": parts[0]}))
            .send()
            .await;
        if let Err(e) = first {
            tracing::warn!(channel = %ch.name, error = %proxy::describe(e), "discord reply failed");
        }
        for p in &parts[1..] {
            let _ = state.http.post(&url).json(&json!({"content": p})).send().await;
        }
    });
    // "Thinking…" now; the answer replaces it.
    Json(json!({"type": 5})).into_response()
}

// ───────────────────────── WhatsApp ─────────────────────────

fn whatsapp_hook(state: AppState, ch: Resource, headers: &HeaderMap, body: &[u8]) -> Response {
    let sig = headers.get("x-hub-signature-256").and_then(|v| v.to_str().ok()).unwrap_or("");
    let Some(secret) = ch.secret("app_secret") else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !crypto::constant_time_eq(sig, &format!("sha256={}", hmac_hex(secret, body))) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut incoming = Vec::new();
    for e in v["entry"].as_array().into_iter().flatten() {
        for c in e["changes"].as_array().into_iter().flatten() {
            for m in c["value"]["messages"].as_array().into_iter().flatten() {
                if let (Some(from), Some(text)) = (m["from"].as_str(), m["text"]["body"].as_str()) {
                    incoming.push((from.to_string(), text.to_string()));
                }
            }
        }
    }
    for (from, text) in incoming {
        let (state, ch) = (state.clone(), ch.clone());
        tokio::spawn(async move {
            let reply = if allowed(&ch, &[&from]) {
                answer(&state, &ch, &from, &from, &text).await.unwrap_or_else(|_| SORRY.into())
            } else {
                "This assistant is private.".into()
            };
            let url = format!(
                "{}/{}/messages",
                ch.str("api_base").unwrap_or("https://graph.facebook.com/v21.0"),
                ch.str("phone_number_id").unwrap_or_default()
            );
            for part in split(&reply, 4000) {
                let body = json!({"messaging_product": "whatsapp", "to": from, "type": "text", "text": {"body": part}});
                if let Err(e) = state
                    .http
                    .post(&url)
                    .bearer_auth(ch.secret("access_token").unwrap_or(""))
                    .json(&body)
                    .send()
                    .await
                {
                    tracing::warn!(channel = %ch.name, error = %proxy::describe(e), "whatsapp send failed");
                }
            }
        });
    }
    StatusCode::OK.into_response()
}

// ───────────────────────── your own app (webhook) ─────────────────────────

async fn webhook_hook(state: AppState, ch: Resource, headers: &HeaderMap, body: &[u8]) -> Response {
    let sent = crate::auth::presented_key(headers).unwrap_or_default();
    if !ch.secret("token").is_some_and(|t| crypto::constant_time_eq(&sent, t)) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "send the channel token as a Bearer header"})),
        )
            .into_response();
    }
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "send JSON: {\"text\": \"...\", \"chat\": \"optional id\"}"})),
        )
            .into_response();
    };
    let Some(text) = v["text"].as_str().filter(|t| !t.trim().is_empty()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "text is required"}))).into_response();
    };
    let chat = v["chat"].as_str().unwrap_or("default").chars().take(128).collect::<String>();
    let who = v["user"].as_str().unwrap_or("someone").chars().take(64).collect::<String>();
    match answer(&state, &ch, &chat, &who, text).await {
        Ok(reply) => Json(json!({"reply": reply, "chat": chat})).into_response(),
        Err(_) => (StatusCode::BAD_GATEWAY, Json(json!({"error": SORRY}))).into_response(),
    }
}

// ───────────────────────── web chat ─────────────────────────

/// Which websites may embed this chat. The chat's own page always may.
fn origin_ok(ch: &Resource, headers: &HeaderMap) -> Option<String> {
    let origin = headers.get("origin").and_then(|v| v.to_str().ok())?;
    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    let own = origin.split_once("://").map(|x| x.1) == Some(host);
    let listed = ch.spec["allowed_origins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o.as_str())
        .any(|o| o == "*" || o.trim_end_matches('/') == origin);
    (own || listed).then(|| origin.to_string())
}

fn cors(mut r: Response, origin: &str) -> Response {
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(origin) {
        h.insert("access-control-allow-origin", v);
    }
    h.insert("access-control-allow-methods", HeaderValue::from_static("POST, OPTIONS"));
    h.insert("access-control-allow-headers", HeaderValue::from_static("content-type"));
    h.insert("vary", HeaderValue::from_static("origin"));
    r
}

pub async fn preflight(State(state): State<AppState>, Path(name): Path<String>, headers: HeaderMap) -> Response {
    let Some(ch) = load(&state, &name).await.filter(|c| kind(c) == "webchat") else {
        return not_found();
    };
    match origin_ok(&ch, &headers) {
        Some(o) => cors(StatusCode::NO_CONTENT.into_response(), &o),
        None => StatusCode::FORBIDDEN.into_response(),
    }
}

pub async fn webchat(State(state): State<AppState>, Path(name): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(ch) = load(&state, &name).await.filter(|c| kind(c) == "webchat") else {
        return not_found();
    };
    let Some(origin) = origin_ok(&ch, &headers) else {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "this website may not use this chat"}))).into_response();
    };
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    let session = v["session"].as_str().unwrap_or("");
    let text = v["text"].as_str().unwrap_or("").trim();
    if !(8..=64).contains(&session.len()) || !session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || text.is_empty() {
        return cors(
            (StatusCode::BAD_REQUEST, Json(json!({"error": "session and text are required"}))).into_response(),
            &origin,
        );
    }
    // One visitor can't use up the whole channel.
    let digest = Sha256::digest(format!("hydrai-visitor:{name}:{session}"));
    let mut visitor = ApiKey::internal(Uuid::from_slice(&digest[..16]).unwrap_or_default(), "visitor");
    visitor.rpm_limit = Some(ch.spec["visitor_rpm"].as_i64().unwrap_or(6));
    if let Ok(Verdict::Deny { .. }) = state.limiter.check(&visitor).await {
        return cors(
            Json(json!({"reply": "You're sending messages quickly. Give it a minute."})).into_response(),
            &origin,
        );
    }
    let r = match answer(&state, &ch, &format!("web:{session}"), "web visitor", text).await {
        Ok(reply) => Json(json!({"reply": reply})).into_response(),
        Err(_) => Json(json!({"reply": SORRY})).into_response(),
    };
    cors(r, &origin)
}

fn base_of(headers: &HeaderMap, ch: &Resource) -> String {
    public_url(ch).unwrap_or_else(|| {
        let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("localhost:7733");
        let proto = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).unwrap_or("http");
        format!("{proto}://{host}")
    })
}

/// The chat bubble: one script tag on any allowed website.
pub async fn widget(State(state): State<AppState>, Path(name): Path<String>, headers: HeaderMap) -> Response {
    let Some(ch) = load(&state, &name).await.filter(|c| kind(c) == "webchat") else {
        return not_found();
    };
    let cfg = json!({
        "endpoint": format!("{}/chat/{}/message", base_of(&headers, &ch), ch.name),
        "title": ch.str("title").unwrap_or("Ask us anything"),
        "greeting": ch.str("greeting").unwrap_or("Hi! How can I help?"),
        "color": ch.str("color").unwrap_or("#0b7a68"),
        "key": format!("hydrai-chat-{}", ch.name),
    });
    let js = WIDGET_JS.replace("__CONFIG__", &cfg.to_string());
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        js,
    )
        .into_response()
}

/// A full-page chat, for a plain link.
pub async fn page(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(ch) = load(&state, &name).await.filter(|c| kind(c) == "webchat") else {
        return not_found();
    };
    let title = ch.str("title").unwrap_or("Chat");
    let esc = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{esc}</title><style>html,body{{margin:0;height:100%;background:#eef1ef}}</style></head>\
         <body data-hydrai-full><script src=\"/chat/{}/widget.js\" data-full></script></body></html>",
        ch.name
    );
    let mut r = axum::response::Html(html).into_response();
    r.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'",
        ),
    );
    r
}

const WIDGET_JS: &str = include_str!("webchat.js");

// ───────────────────────── status, for the dashboard ─────────────────────────

/// What the owner needs to finish setup, and whether it works.
pub async fn status(state: &AppState, ch: &Resource, headers: &HeaderMap) -> Value {
    let base = base_of(headers, ch);
    let hook = format!("{base}/hooks/{}", ch.name);
    let mut items: Vec<Value> = Vec::new();
    let mut problem: Option<String> = None;
    let item = |label: &str, value: &str, copy: bool| json!({"label": label, "value": value, "copy": copy});
    match kind(ch) {
        "telegram" => match tg(state, ch, "getMe", json!({})).await {
            Ok(me) => {
                items.push(item("Bot", &format!("@{}", me["username"].as_str().unwrap_or("?")), false));
                if ch.str("mode") == Some("polling") {
                    let running = state.pollers.lock().unwrap().contains_key(&ch.name);
                    items.push(item(
                        "Mode",
                        if running { "Polling — listening" } else { "Polling — stopped" },
                        false,
                    ));
                    if !running && ch.enabled {
                        problem = Some("Polling is not running. Save the channel again to start it.".into());
                    }
                } else {
                    let info = tg(state, ch, "getWebhookInfo", json!({})).await.unwrap_or_default();
                    let url = info["url"].as_str().unwrap_or("");
                    items.push(item("Webhook", if url.is_empty() { "not set" } else { url }, false));
                    if let Some(e) = info["last_error_message"].as_str() {
                        problem = Some(format!("Telegram's last delivery failed: {e}"));
                    } else if url.is_empty() {
                        problem = Some("No webhook yet: set a public address, or switch to polling.".into());
                    }
                }
            }
            Err(e) => problem = Some(e),
        },
        "slack" => {
            items.push(item("Event Subscriptions → Request URL", &hook, true));
            items.push(item("Bot events", "app_mention, message.im", false));
            items.push(item("Bot scopes", "app_mentions:read, chat:write, im:history", false));
            if ch.secret("bot_token").is_none() || ch.secret("signing_secret").is_none() {
                problem = Some("Add the bot token (xoxb-…) and the signing secret.".into());
            }
        }
        "discord" => {
            items.push(item("Interactions Endpoint URL", &hook, true));
            items.push(item("Commands", "/ask, /reset", false));
            if ch.secret("bot_token").is_none() {
                problem = Some("Add the bot token so Hydrai can register /ask.".into());
            }
        }
        "whatsapp" => {
            items.push(item("Callback URL", &hook, true));
            items.push(item("Verify token", ch.secret("verify_token").unwrap_or(""), true));
            items.push(item("Webhook field", "messages", false));
            if ch.secret("access_token").is_none() || ch.secret("app_secret").is_none() {
                problem = Some("Add the access token and the app secret from Meta.".into());
            }
        }
        "webhook" => {
            let token = ch.secret("token").unwrap_or("");
            items.push(item("Address", &hook, true));
            items.push(item("Token", token, true));
            items.push(item(
                "Try it",
                &format!("curl -s {hook} -H 'Authorization: Bearer {token}' -H 'content-type: application/json' -d '{{\"text\":\"Hello\",\"chat\":\"user-42\"}}'"),
                true,
            ));
        }
        "webchat" => {
            items.push(item(
                "Put this on your website",
                &format!("<script src=\"{base}/chat/{}/widget.js\" async></script>", ch.name),
                true,
            ));
            items.push(item("Or share the page", &format!("{base}/chat/{}", ch.name), true));
            if ch.spec["allowed_origins"].as_array().is_none_or_empty() {
                problem = Some("Add your website's address to allowed_origins, or the bubble only works on the chat page.".into());
            }
        }
        _ => {}
    }
    json!({"ok": problem.is_none(), "items": items, "problem": problem})
}

trait NoneOrEmpty {
    fn is_none_or_empty(&self) -> bool;
}

impl NoneOrEmpty for Option<&Vec<Value>> {
    fn is_none_or_empty(&self) -> bool {
        self.map_or(true, |v| v.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_replies_split_cleanly() {
        assert_eq!(split("short", 10), vec!["short"]);
        let parts = split("aaaa\nbbbb\ncccc", 10);
        assert_eq!(parts, vec!["aaaa\nbbbb\n", "cccc"]);
        assert!(split(&"x".repeat(25), 10).iter().all(|p| p.chars().count() <= 10));
    }

    #[test]
    fn channel_specs_are_checked() {
        assert!(validate(&json!({"type": "telegram", "model": "m"})).is_ok());
        assert!(validate(&json!({"type": "telegram"})).is_err());
        assert!(validate(&json!({"type": "telegram", "model": "m", "agent": "a"})).is_err());
        assert!(validate(&json!({"type": "fax", "model": "m"})).is_err());
        // "Just for me" needs a chat app and named people.
        assert!(validate(&json!({"type": "telegram", "model": "m", "mine": true})).is_err());
        assert!(validate(&json!({"type": "webchat", "model": "m", "mine": true, "allowed_users": ["a"]})).is_err());
        assert!(validate(&json!({"type": "telegram", "model": "m", "mine": true, "allowed_users": ["@abu"]})).is_ok());
        assert!(validate(&json!({"type": "discord", "model": "m", "application_id": "1", "public_key": "zz"})).is_err());
        assert!(validate(&json!({"type": "whatsapp", "agent": "a"})).is_err());
        assert!(validate(&json!({"type": "webchat", "model": "m", "memory": 500})).is_err());
    }

    #[test]
    fn allow_lists_match_ids_and_usernames() {
        let ch = Resource {
            kind: "channel".into(),
            name: "c".into(),
            spec: json!({"allowed_users": ["@Abu", 12345]}),
            secrets: Default::default(),
            enabled: true,
        };
        assert!(allowed(&ch, &["999", "abu"]));
        assert!(allowed(&ch, &["12345", ""]));
        assert!(!allowed(&ch, &["1", "eve"]));
    }
}
