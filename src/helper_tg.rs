//! The setup helper in Telegram: the same helper as the dashboard's, with
//! buttons for "Do it". A key it needs is asked for as the next message, then
//! that message is deleted at once; it never reaches the model.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::app::AppState;
use crate::channels::{allowed, send_md, split, tg};
use crate::helper::{self, Wait};
use crate::model::Resource;

const MEMORY: i64 = 20;

async fn say(state: &AppState, ch: &Resource, chat: i64, text: &str) {
    for part in split(text, 4000) {
        send_md(state, ch, json!({"chat_id": chat}), &part).await;
    }
}

async fn buttons(state: &AppState, ch: &Resource, chat: i64, text: &str, rows: Value) {
    send_md(state, ch, json!({"chat_id": chat, "reply_markup": {"inline_keyboard": rows}}), text).await;
}

fn origin() -> Option<String> {
    std::env::var("HYDRAI_PUBLIC_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .or(Some("http://localhost:7733".into()))
}

/// What to paste into an app that was connected (Telegram has no Copy cards).
fn paste_text(r: &Value) -> String {
    let (url, key) = (r["mcp_url"].as_str().unwrap_or(""), r["key"].as_str().unwrap_or(""));
    match r["kind"].as_str() {
        Some("claude-code") => {
            format!("Run this once in a terminal:\nclaude mcp add --transport http hydrai {url} --header \"Authorization: Bearer {key}\"")
        }
        _ => format!("Add an MCP server in its settings:\nAddress: {url}\nHeader: Authorization: Bearer {key}"),
    }
}

/// Run a tapped proposal and tell the chat how it went.
async fn run(state: &AppState, ch: &Resource, chat: i64, id: &str, secrets: &BTreeMap<String, String>) {
    match helper::run(state, id, secrets, origin().as_deref()).await {
        Ok(v) => {
            if let Some(n) = v["needs"].as_array().and_then(|n| n.first()) {
                let name = n["name"].as_str().unwrap_or("key").to_string();
                state.proposals.wait(&chat.to_string(), Wait::Secret { id: id.into(), name });
                say(
                    state,
                    ch,
                    chat,
                    &format!(
                        "{}\nSend it as your next message; I'll delete it right away.",
                        v["text"].as_str().unwrap_or("")
                    ),
                )
                .await;
                return;
            }
            let mut text = format!("✅ {}", v["text"].as_str().unwrap_or("Done."));
            if v["connect"]["configured"] == false {
                text.push_str(&format!("\n\n{}", paste_text(&v["connect"])));
            }
            if let Some(k) = v["key"].as_object() {
                text.push_str(&format!(
                    "\n\nKey: {}\nModels address: {}\nTools (MCP) address: {}",
                    k["key"].as_str().unwrap_or(""),
                    k["models_url"].as_str().unwrap_or(""),
                    k["mcp_url"].as_str().unwrap_or("")
                ));
            }
            say(state, ch, chat, &text).await;
            let _ = state
                .store
                .remember(
                    &ch.name,
                    &chat.to_string(),
                    "assistant",
                    &format!("(Done: {})", v["text"].as_str().unwrap_or("")),
                )
                .await;
        }
        Err((_, e)) => {
            // The card is still there: let them try again (with another key).
            if state.proposals.get(id).is_some() {
                buttons(
                    state,
                    ch,
                    chat,
                    &format!("❌ {e}"),
                    json!([[{"text": "Try again", "callback_data": format!("h:{id}")}]]),
                )
                .await;
            } else {
                say(state, ch, chat, &format!("❌ {e}")).await;
            }
        }
    }
}

async fn sign_in(state: &AppState, ch: &Resource, chat: i64, cli: &str, code: Option<&str>) {
    match crate::discover::sign_in(state, cli, code).await {
        Ok(v) if code.is_some() => {
            let ok = v["done"] == true;
            say(
                state,
                ch,
                chat,
                if ok {
                    "✅ Signed in. Ask me to add your subscription models."
                } else {
                    "That code didn't work. Tap sign in again."
                },
            )
            .await;
        }
        Ok(v) => {
            let url = v["url"].as_str().unwrap_or("");
            let text = match (v["code"].as_str(), v["paste_code"] == true) {
                (Some(c), _) => format!("1. Open: {url}\n2. Enter this code there: {c}\n3. Approve, then tell me \"done\"."),
                (None, true) => {
                    state.proposals.wait(&chat.to_string(), Wait::Code(cli.to_string()));
                    format!("1. Open: {url}\n2. Approve, then send me the code the page shows.")
                }
                _ => format!("Open: {url}"),
            };
            say(state, ch, chat, &text).await;
        }
        Err((_, e)) => say(state, ch, chat, &format!("❌ {e}")).await,
    }
}

async fn tapped(state: &AppState, ch: &Resource, cq: &Value) {
    let from = cq["from"]["id"].as_i64().map(|i| i.to_string()).unwrap_or_default();
    let user = cq["from"]["username"].as_str().unwrap_or("");
    let chat = cq["message"]["chat"]["id"].as_i64().unwrap_or(0);
    let data = cq["data"].as_str().unwrap_or("");
    let ok = allowed(ch, &[&from, user]);
    let _ = tg(
        state,
        ch,
        "answerCallbackQuery",
        json!({"callback_query_id": cq["id"], "text": if ok { "" } else { "Not allowed" }}),
    )
    .await;
    if !ok || chat == 0 {
        return;
    }
    // One tap only: take the buttons away.
    let _ = tg(
        state,
        ch,
        "editMessageReplyMarkup",
        json!({"chat_id": chat, "message_id": cq["message"]["message_id"], "reply_markup": {"inline_keyboard": []}}),
    )
    .await;
    if let Some(id) = data.strip_prefix("h:") {
        let Some(p) = state.proposals.get(id) else {
            return say(state, ch, chat, "That card has expired. Ask me again.").await;
        };
        // Required secrets are asked for first; optional ones only if needed.
        if let Some(n) = p.needs.iter().find(|n| n["optional"] != true) {
            state.proposals.wait(
                &chat.to_string(),
                Wait::Secret {
                    id: id.into(),
                    name: n["name"].as_str().unwrap_or("key").into(),
                },
            );
            let mut text = format!(
                "Send me the {} now. I'll delete your message right away.",
                n["label"].as_str().unwrap_or("key")
            );
            if let Some(h) = n["hint"].as_str() {
                text.push_str(&format!("\n{h}"));
            }
            if let Some(l) = n["link"].as_str() {
                text.push_str(&format!("\nGet it here: {l}"));
            }
            return say(state, ch, chat, &text).await;
        }
        let _ = tg(state, ch, "sendChatAction", json!({"chat_id": chat, "action": "typing"})).await;
        run(state, ch, chat, id, &BTreeMap::new()).await;
    } else if let Some(cli) = data.strip_prefix("s:") {
        sign_in(state, ch, chat, cli, None).await;
    }
}

/// One Telegram update for a helper channel.
pub async fn update(state: &AppState, ch: &Resource, u: &Value) {
    if u["callback_query"].is_object() {
        return tapped(state, ch, &u["callback_query"]).await;
    }
    let msg = &u["message"];
    let Some(text) = msg["text"].as_str() else { return };
    // Only in a private chat with someone it's meant for.
    if msg["chat"]["type"] != "private" {
        return;
    }
    let chat = msg["chat"]["id"].as_i64().unwrap_or(0);
    let from = msg["from"]["id"].as_i64().map(|i| i.to_string()).unwrap_or_default();
    if !allowed(ch, &[&from, msg["from"]["username"].as_str().unwrap_or("")]) {
        return say(state, ch, chat, "This bot is private.").await;
    }
    let chat_s = chat.to_string();
    // Keys and codes have no spaces and aren't commands: anything else
    // means they moved on, so the wait ends and the message is a message.
    let looks_like_key = !text.trim().is_empty() && !text.trim().starts_with('/') && !text.trim().contains(char::is_whitespace);
    if let Some(w) = state.proposals.take_wait(&chat_s).filter(|_| looks_like_key) {
        // A key or code: off the screen at once, never into the chat memory.
        let _ = tg(
            state,
            ch,
            "deleteMessage",
            json!({"chat_id": chat, "message_id": msg["message_id"]}),
        )
        .await;
        let _ = tg(state, ch, "sendChatAction", json!({"chat_id": chat, "action": "typing"})).await;
        match w {
            Wait::Secret { id, name } => {
                let secrets = BTreeMap::from([(name, text.trim().to_string())]);
                run(state, ch, chat, &id, &secrets).await;
            }
            Wait::Code(cli) => sign_in(state, ch, chat, &cli, Some(text.trim())).await,
        }
        return;
    }
    let command = text.split_whitespace().next().unwrap_or("");
    if command == "/start" {
        return say(state, ch, chat, "Hi! I set up Hydrai for you. Tell me what you want, like \"use my ChatGPT subscription\", \"connect my Matrix bot\" or \"why isn't DeepSeek working?\"").await;
    }
    if command == "/reset" || command == "/new" {
        let _ = state.store.forget(&ch.name, &chat_s).await;
        return say(state, ch, chat, "Okay, starting fresh.").await;
    }
    let _ = tg(state, ch, "sendChatAction", json!({"chat_id": chat, "action": "typing"})).await;
    let mut messages: Vec<Value> = state
        .store
        .conversation(&ch.name, &chat_s, MEMORY)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(r, c)| json!({"role": r, "content": c}))
        .collect();
    let (clean, _) = helper::hide_secrets(text);
    messages.push(json!({"role": "user", "content": text}));
    state.emit(json!({"type": "channel", "phase": "in", "channel": ch.name, "via": "telegram", "who": from, "text": clean.chars().take(280).collect::<String>()}));
    let r = match helper::chat(state, &messages, ch.str("helper_model"), Some("Telegram")).await {
        Ok(r) => r,
        Err((_, e)) => return say(state, ch, chat, &format!("❌ {e}")).await,
    };
    if r["need_model"] == true {
        return buttons(state, ch, chat, "I need an AI to think with first. Sign in to a subscription, or add a provider in the dashboard.",
            json!([[{"text": "Sign in to ChatGPT", "callback_data": "s:codex"}, {"text": "Sign in to Claude", "callback_data": "s:claude"}], [{"text": "Sign in to Gemini", "callback_data": "s:gemini"}]])).await;
    }
    let reply = r["reply"].as_str().unwrap_or("").to_string();
    // The model only ever saw the message with keys hidden; remember it that way.
    let _ = state.store.remember(&ch.name, &chat_s, "user", &clean).await;
    let _ = state.store.remember(&ch.name, &chat_s, "assistant", &reply).await;
    if !reply.is_empty() {
        say(state, ch, chat, &reply).await;
    }
    for c in r["cards"].as_array().into_iter().flatten() {
        let mut t = format!("📋 {}", c["title"].as_str().unwrap_or(""));
        if let Some(n) = c["needs"].as_array().and_then(|n| n.iter().find(|n| n["optional"] != true)) {
            t.push_str(&format!(
                "\n(I'll ask for the {} after you tap.)",
                n["label"].as_str().unwrap_or("key")
            ));
        }
        buttons(
            state,
            ch,
            chat,
            &t,
            json!([[{"text": "✅ Do it", "callback_data": format!("h:{}", c["id"].as_str().unwrap_or(""))}]]),
        )
        .await;
    }
    for s in r["screens"].as_array().into_iter().flatten().filter_map(|s| s.as_str()) {
        match s {
            "sign_in" => {
                buttons(
                    state,
                    ch,
                    chat,
                    "Sign in to a subscription:",
                    json!([[{"text": "ChatGPT (Codex)", "callback_data": "s:codex"}, {"text": "Claude", "callback_data": "s:claude"}, {"text": "Gemini", "callback_data": "s:gemini"}]]),
                )
                .await
            }
            other => {
                say(
                    state,
                    ch,
                    chat,
                    &format!("That's on the dashboard's {} page.", other.replace('_', " ")),
                )
                .await
            }
        }
    }
    state.emit(json!({"type": "channel", "phase": "out", "channel": ch.name, "via": "telegram", "who": from, "text": reply.chars().take(280).collect::<String>()}));
}
