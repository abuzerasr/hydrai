//! Hydrai Helper: say what you want in plain words; it sets Hydrai up.
//!
//! The helper is a model (one the owner already added) with tools over
//! Hydrai's own settings. It sees a short picture of the setup every turn,
//! can look things up and test them on its own, and *proposes* every change:
//! a change becomes a card with a "Do it" button, and only that tap (in the
//! dashboard or in Telegram) runs it. Keys and tokens are typed into the card,
//! never into the chat, so they never reach the model.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::admin;
use crate::app::AppState;
use crate::model::{ApiKey, ApiKind, NewKey, NewProvider, ProviderPatch, Resource};
use crate::{agents, blends, connect, discover, mcp, proxy};

const MAX_STEPS: usize = 6;
const KEEP_PROPOSALS: Duration = Duration::from_secs(2 * 3600);
const MAX_HISTORY: usize = 40;
const MAX_MESSAGE: usize = 6000;

type Fail = (u16, String);

fn bad(msg: impl Into<String>) -> Fail {
    (400, msg.into())
}

fn admin_fail(e: crate::error::AdminError) -> Fail {
    (e.0.as_u16(), e.1)
}

/// A change the helper proposed, waiting for the owner's tap.
#[derive(Clone, Debug)]
pub struct Proposal {
    pub tool: String,
    pub args: Value,
    pub title: String,
    /// Secrets its card asks for.
    pub needs: Vec<Value>,
    made: Instant,
}

/// What a Telegram chat's next message is (instead of a question).
#[derive(Clone, Debug)]
pub enum Wait {
    /// A secret for a proposal: kept out of the chat and the model.
    Secret { id: String, name: String },
    /// The code the sign-in page shows (Claude, Gemini).
    Code(String),
}

/// Proposals by id. Only a tap (with this id) runs one.
#[derive(Default)]
pub struct Proposals {
    cards: Mutex<HashMap<String, Proposal>>,
    waits: Mutex<HashMap<String, (Wait, Instant)>>,
}

impl Proposals {
    fn add(&self, tool: &str, args: Value, title: &str, needs: Vec<Value>) -> String {
        let mut m = self.cards.lock().unwrap();
        m.retain(|_, p| p.made.elapsed() < KEEP_PROPOSALS);
        let id = Uuid::new_v4().simple().to_string()[..12].to_string();
        m.insert(
            id.clone(),
            Proposal {
                tool: tool.into(),
                args,
                title: title.into(),
                needs,
                made: Instant::now(),
            },
        );
        id
    }
    pub fn get(&self, id: &str) -> Option<Proposal> {
        self.cards
            .lock()
            .unwrap()
            .get(id)
            .filter(|p| p.made.elapsed() < KEEP_PROPOSALS)
            .cloned()
    }
    fn done(&self, id: &str) {
        self.cards.lock().unwrap().remove(id);
    }
    /// The next message in this chat answers a request (for 10 minutes).
    pub fn wait(&self, chat: &str, w: Wait) {
        self.waits.lock().unwrap().insert(chat.to_string(), (w, Instant::now()));
    }
    pub fn take_wait(&self, chat: &str) -> Option<Wait> {
        let (w, at) = self.waits.lock().unwrap().remove(chat)?;
        (at.elapsed() < Duration::from_secs(600)).then_some(w)
    }
}

/// The key the helper works as: the owner's own (subscriptions are fine).
fn helper_key() -> ApiKey {
    ApiKey {
        personal: true,
        ..ApiKey::internal(Uuid::nil(), "Helper")
    }
}

// ───────────────────────── known providers ─────────────────────────

pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: ApiKind,
    pub base: &'static str,
    /// Where to get a key; `None` when it needs none.
    pub key_page: Option<&'static str>,
}

/// Claude Code's models, for the "Claude Code plan" provider (it can't be asked:
/// there is no key, only the sign-in Claude Code brings with each request).
pub const CLAUDE_PLAN_MODELS: &[&str] = &["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"];

/// Codex's models, for the "Codex plan" provider.
pub const CODEX_PLAN_MODELS: &[&str] = &["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna"];

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "codex-plan",
        label: "Codex plan",
        kind: ApiKind::Openai,
        base: "https://chatgpt.com/backend-api/codex",
        key_page: None,
    },
    Preset {
        id: "claude-plan",
        label: "Claude Code plan",
        kind: ApiKind::Anthropic,
        base: "https://api.anthropic.com/v1",
        key_page: None,
    },
    Preset {
        id: "openai",
        label: "OpenAI",
        kind: ApiKind::Openai,
        base: "https://api.openai.com/v1",
        key_page: Some("https://platform.openai.com/api-keys"),
    },
    Preset {
        id: "anthropic",
        label: "Anthropic",
        kind: ApiKind::Anthropic,
        base: "https://api.anthropic.com/v1",
        key_page: Some("https://console.anthropic.com/settings/keys"),
    },
    Preset {
        id: "openrouter",
        label: "OpenRouter",
        kind: ApiKind::Openai,
        base: "https://openrouter.ai/api/v1",
        key_page: Some("https://openrouter.ai/keys"),
    },
    Preset {
        id: "deepseek",
        label: "DeepSeek",
        kind: ApiKind::Openai,
        base: "https://api.deepseek.com/v1",
        key_page: Some("https://platform.deepseek.com/api_keys"),
    },
    Preset {
        id: "gemini",
        label: "Google Gemini",
        kind: ApiKind::Openai,
        base: "https://generativelanguage.googleapis.com/v1beta/openai",
        key_page: Some("https://aistudio.google.com/apikey"),
    },
    Preset {
        id: "venice",
        label: "Venice",
        kind: ApiKind::Openai,
        base: "https://api.venice.ai/api/v1",
        key_page: Some("https://venice.ai/settings/api"),
    },
    Preset {
        id: "groq",
        label: "Groq",
        kind: ApiKind::Openai,
        base: "https://api.groq.com/openai/v1",
        key_page: Some("https://console.groq.com/keys"),
    },
    Preset {
        id: "mistral",
        label: "Mistral",
        kind: ApiKind::Openai,
        base: "https://api.mistral.ai/v1",
        key_page: Some("https://console.mistral.ai/api-keys"),
    },
    Preset {
        id: "xai",
        label: "xAI (Grok)",
        kind: ApiKind::Openai,
        base: "https://api.x.ai/v1",
        key_page: Some("https://console.x.ai"),
    },
    Preset {
        id: "together",
        label: "Together AI",
        kind: ApiKind::Openai,
        base: "https://api.together.xyz/v1",
        key_page: Some("https://api.together.ai/settings/api-keys"),
    },
];

fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

// ───────────────────────── which model thinks ─────────────────────────

/// Models that follow tool instructions well, best first (matched loosely).
const GOOD: &[&str] = &[
    "claude-sonnet",
    "claude-opus",
    "claude-4",
    "gpt-6",
    "gpt-5",
    "gpt-4.1",
    "gpt-4o",
    "deepseek-chat",
    "deepseek-v",
    "kimi-k2",
    "qwen3",
    "glm-5",
    "glm-4",
    "gemini-3",
    "gemini-2.5",
    "grok-4",
    "mistral-large",
    "llama-4",
    "llama-3.3-70b",
];
const NOT_CHAT: &[&str] = &[
    "embed",
    "whisper",
    "tts",
    "dall-e",
    "image",
    "moderation",
    "rerank",
    "audio",
    "realtime",
    "transcribe",
];

fn chat_model(m: &str) -> bool {
    let l = m.to_ascii_lowercase();
    !NOT_CHAT.iter().any(|w| l.contains(w))
}

/// Every model the helper could think with, best first.
pub async fn candidates(state: &AppState) -> Vec<String> {
    let providers = state.store.providers().await.unwrap_or_default();
    let runner = state.neighbours.runner.as_ref().map(|(u, _)| format!("{u}/v1"));
    let is_runner = |base: &str| runner.as_deref() == Some(base.trim_end_matches('/')) || base.contains("runner:7734");
    let mut scored: Vec<(usize, String)> = vec![];
    let mut subs: Vec<String> = vec![];
    for p in providers.iter().filter(|p| p.enabled) {
        if is_runner(&p.base_url) {
            // Subscriptions think slower (a CLI per step): after any API model.
            let order = |m: &str| match m {
                "claude:sonnet" => 0,
                m if m.starts_with("codex:") => 1,
                "claude" | "claude:opus" => 2,
                "codex" => 3,
                _ => 4,
            };
            let mut ms: Vec<&String> = p.models.iter().collect();
            ms.sort_by_key(|m| order(m));
            subs.extend(ms.into_iter().map(|m| format!("{}/{m}", p.name)));
            continue;
        }
        for m in p.models.iter().filter(|m| chat_model(m)) {
            let l = m.to_ascii_lowercase();
            let rank = GOOD.iter().position(|g| l.contains(g)).unwrap_or(GOOD.len());
            scored.push((rank, format!("{}/{m}", p.name)));
        }
    }
    scored.sort_by_key(|(r, _)| *r);
    let mut out: Vec<String> = scored.iter().filter(|(r, _)| *r < GOOD.len()).map(|(_, m)| m.clone()).collect();
    out.extend(subs);
    out.extend(scored.into_iter().filter(|(r, _)| *r >= GOOD.len()).map(|(_, m)| m));
    out.truncate(60);
    out
}

// ───────────────────────── tools ─────────────────────────

fn func(name: &str, description: &str, params: Value) -> Value {
    json!({"type": "function", "function": {"name": name, "description": description, "parameters": params}})
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required})
}

/// Changes: each becomes a card the owner taps.
const CHANGES: &[&str] = &[
    "add_found",
    "add_provider",
    "refresh_models",
    "connect_agent",
    "disconnect_agent",
    "add_outside_agent",
    "add_tool_server",
    "make_blend",
    "make_agent",
    "set_backup_order",
    "add_channel",
    "make_key",
    "remove",
];

pub fn is_change(tool: &str) -> bool {
    CHANGES.contains(&tool)
}

/// Every change tool also takes `say`: what to tell the owner about this step
/// (models that can only answer with a tool call still explain themselves).
fn with_say(mut t: Value) -> Value {
    let name = t["function"]["name"].as_str().unwrap_or("").to_string();
    if is_change(&name) || name == "open_screen" {
        t["function"]["parameters"]["properties"]["say"] = json!({"type": "string",
        "description": if name == "open_screen" {
            "what the owner should do on that page: the steps in order, short and numbered (in their language)"
        } else {
            "one or two short, plain sentences for the owner: what this does and why (in their language)"
        }});
    }
    t
}

fn tools() -> Vec<Value> {
    raw_tools().into_iter().map(with_say).collect()
}

fn raw_tools() -> Vec<Value> {
    let s = |d: &str| json!({"type": "string", "description": d});
    let list = |d: &str| json!({"type": "array", "items": {"type": "string"}, "description": d});
    vec![
        // Looking and testing: run at once.
        func(
            "look_around",
            "Look at the whole setup again (after something changed).",
            obj(json!({}), &[]),
        ),
        func(
            "test_model",
            "Send a tiny test message to a model and report if it answers, and how fast.",
            obj(
                json!({"model": s("provider/model, a backup-order name or a blend name")}),
                &["model"],
            ),
        ),
        func(
            "test_tool_server",
            "Check that an added MCP tool server answers, and list its tools.",
            obj(json!({"name": s("the tool server's name")}), &["name"]),
        ),
        func(
            "list_tools",
            "List every tool Hydrai offers right now (from all tool servers), by name.",
            obj(json!({}), &[]),
        ),
        func(
            "recent_problems",
            "The latest failed requests, with their errors: use it to find why something doesn't work.",
            obj(json!({}), &[]),
        ),
        func(
            "open_screen",
            "Show a dashboard screen inside the chat. 'sign_in' = sign in to ChatGPT (Codex) or Claude subscriptions, \
            and add them; 'connect_agent' = the full connect screen. Other values give a button to that page.",
            obj(
                json!({"screen": {"type": "string", "enum": ["sign_in", "connect_agent", "providers", "tools", "agents", "blends", "channels", "keys", "live", "activity", "playground", "routes", "apps", "projects", "desks"]}}),
                &["screen"],
            ),
        ),
        // Changes: proposed as a card with a "Do it" button.
        func(
            "add_found",
            "Add something found on this server as a model provider (id from 'Found on this server').",
            obj(json!({"id": s("e.g. subscriptions, ollama, docker:venice-web")}), &["id"]),
        ),
        func(
            "add_provider",
            "Add an AI model provider that needs an API key (or any OpenAI-style address). \
            The card asks the owner for the key; never ask for it in the chat.",
            obj(
                json!({"preset": {"type": "string", "enum": PRESETS.iter().map(|p| p.id).chain(["custom"]).collect::<Vec<_>>()},
                "name": s("short name; defaults to the preset id"),
                "base_url": s("only for custom: the address ending in /v1"),
                "format": {"type": "string", "enum": ["openai", "anthropic"], "description": "only for custom"},
                "needs_key": {"type": "boolean", "description": "only for custom: whether it needs a key"}}),
                &["preset"],
            ),
        ),
        func(
            "refresh_models",
            "Ask a provider for its models again and save the list (new models appear).",
            obj(json!({"provider": s("provider name")}), &["provider"]),
        ),
        func(
            "connect_agent",
            "Connect an outside agent or app so it can use Hydrai's tools and models. \
            For a container found in Docker here give container; for apps elsewhere give only kind.",
            obj(
                json!({"kind": {"type": "string", "enum": ["nanobot", "hermes", "openclaw", "claude-desktop", "claude-code", "cursor", "other"]},
                "container": s("container name, when it runs in Docker here")}),
                &["kind"],
            ),
        ),
        func(
            "disconnect_agent",
            "Disconnect a connected agent: its key stops working (a nanobot's settings are put back).",
            obj(json!({"name": s("its name in 'Connected agents'")}), &["name"]),
        ),
        func(
            "add_outside_agent",
            "Let Hydrai (and so every other agent and app) ask an agent that runs elsewhere: the other direction of connect_agent. \
            The card asks for the agent's own key. For an agent in Docker here give container and no url.",
            obj(
                json!({"name": s("the short name others will use for it"),
                "kind": {"type": "string", "enum": ["hermes", "openclaw", "nanobot", "openai", "a2a"], "description": "openai = any agent that answers at …/v1/chat/completions"},
                "container": s("container name, when it runs in Docker here"),
                "url": s("its address, when it runs elsewhere: http://…/v1 for hermes, openclaw and openai, ws://… for nanobot, http(s)://… for a2a"),
                "role": s("what it can do, a few words: other agents choose by this")}),
                &["name", "kind", "role"],
            ),
        ),
        func(
            "add_tool_server",
            "Add an MCP tool server by its address. The card asks for a token when needs_token is true.",
            obj(
                json!({"name": s("short name, letters/digits/-"), "url": s("its address (http/https)"),
                "needs_token": {"type": "boolean"}}),
                &["name", "url"],
            ),
        ),
        func(
            "make_blend",
            "Make a blend: one model name that uses several models together. \
            relay = try heads in order, the next answers when one fails OR refuses (use this for \
            \"if X refuses, use Y\" / uncensored fallbacks; an AI check also catches polite dodges); \
            chain = each step improves the previous answer (steps: [{model, prompt}]); \
            council = members answer, the judge writes the final answer.",
            obj(
                json!({"name": s("the blend's name (used as a model name)"),
                "mode": {"type": "string", "enum": ["relay", "chain", "council"]},
                "heads": list("relay: models in order"),
                "refusal_judge": s("relay: model that checks if an answer was a refusal (default: the last head)"), "members": list("council: models"), "judge": s("council: the judge model"),
                "steps": {"type": "array", "items": {"type": "object", "properties": {"model": {"type": "string"}, "prompt": {"type": "string"}}}}}),
                &["name", "mode"],
            ),
        ),
        func(
            "make_agent",
            "Make a Hydrai agent: a model with instructions and tools that works until a job is done.",
            obj(
                json!({"name": s("short name"), "role": s("what it does, a few words"), "model": s("provider/model, route or blend"),
                "instructions": s("how it should work"),
                "tools": list("tool names or patterns like 'github__*'; 'hydrai__ask_agent' lets it hand work to other agents")}),
                &["name", "model"],
            ),
        ),
        func(
            "set_backup_order",
            "Make (or change) a backup order: one name that tries models in turn when one fails (errors, busy, down). \
            It does NOT catch refusals: for that use make_blend mode relay.",
            obj(
                json!({"name": s("the name to use as a model, e.g. smart"), "models": list("provider/model, best first")}),
                &["name", "models"],
            ),
        ),
        func(
            "add_channel",
            "Let people talk to a model, blend or agent from an app. telegram needs a bot token (the card asks). \
            webchat = a chat page and a website bubble. answer_with 'helper' makes it this setup helper (owner only).",
            obj(
                json!({"type": {"type": "string", "enum": ["telegram", "webchat"]}, "name": s("short name"),
                "answer_with": s("a model, blend or agent name, or 'helper'"),
                "agent": {"type": "boolean", "description": "true when answer_with is an agent"},
                "allowed_users": list("telegram usernames or ids who may use it (required for 'helper' and for 'mine')"),
                "mine": {"type": "boolean", "description": "only the owner uses it: may use their subscriptions (set automatically when needed)"}}),
                &["type", "name", "answer_with"],
            ),
        ),
        func(
            "make_key",
            "Make a key so another app can use Hydrai's models (and tools).",
            obj(
                json!({"name": s("who it's for"), "models": list("only these models (empty = all)"),
                "mine": {"type": "boolean", "description": "the owner's own key: may use their subscriptions (set automatically when needed; false for other people)"}}),
                &["name"],
            ),
        ),
        func(
            "remove",
            "Remove something.",
            obj(
                json!({
            "what": {"type": "string", "enum": ["provider", "tool_server", "blend", "agent", "channel", "backup_order", "key"]},
            "name": s("its name")}),
                &["what", "name"],
            ),
        ),
    ]
}

// ───────────────────────── the picture of the setup ─────────────────────────

fn short_list(items: &[String], n: usize) -> String {
    let mut s = items.iter().take(n).cloned().collect::<Vec<_>>().join(", ");
    if items.len() > n {
        s.push_str(&format!(" … ({} in all)", items.len()));
    }
    s
}

/// A short text picture of everything set up and found, for the model.
fn apps_line(door: &Value) -> String {
    let url = door["url"].as_str().unwrap_or("");
    if url.is_empty() {
        return "Front door for cloud apps (Claude, ChatGPT): shut, no public address yet.\n".into();
    }
    let mut out = format!("Front door for cloud apps: open. Their connector link: {url}/mcp\n");
    let apps: Vec<String> = door["apps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let may = a["allowed_agents"]
                .as_array()
                .map(|l| l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            format!(
                "{}{} (may ask: {}{})",
                a["name"].as_str().unwrap_or(""),
                if a["enabled"] == false { " (turned off)" } else { "" },
                match may.as_str() {
                    "" => "nobody",
                    "*" => "every agent",
                    m => m,
                },
                match (a["can_wake"] == true, a["listening"].as_i64().unwrap_or(0) > 0) {
                    (true, true) => "; a chat is listening, so agents can ask it",
                    (true, false) => "; no chat is listening, so agents can't ask it yet",
                    _ => "; agents can NOT ask it, and there is no switch for that",
                }
            )
        })
        .collect();
    if !apps.is_empty() {
        out.push_str(&format!("Connected cloud apps: {}\n", apps.join("; ")));
    }
    for a in door["asks"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "{} waits to be allowed on the Apps page right now.\n",
            a["app"].as_str().unwrap_or("An app")
        ));
    }
    out
}

fn desks_line(open: usize, users: &[String]) -> String {
    format!(
        "Work desks: {open} open. Can use desks: {}.\n",
        if users.is_empty() {
            "nobody yet (switch it on per app in Apps, or per key in Keys)".into()
        } else {
            users.join(", ")
        }
    )
}

fn projects_line(p: &Value) -> String {
    if p["on"] != true {
        return "Projects (agents prepare code changes): not installed, so there are no changes and nothing to approve.\n".into();
    }
    let names: Vec<&str> = p["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["name"].as_str())
        .collect();
    let mut waiting = 0;
    let mut failed = 0;
    for c in p["changes"].as_array().into_iter().flatten() {
        match c["state"].as_str() {
            Some("ready") => waiting += 1,
            Some("failed") => failed += 1,
            _ => {}
        }
    }
    format!(
        "Projects (agents prepare code changes): installed. Projects: {}. Code helper agent: {}. Throwaway test box: {}. \
         Approve buttons in Telegram: {}. Changes waiting for the owner: {waiting}; with failed tests: {failed}.\n",
        if names.is_empty() { "none yet".into() } else { names.join(", ") },
        p["agent"].as_str().unwrap_or("none yet"),
        if p["box"] == true { "ready" } else { "off" },
        p["telegram"].as_str().unwrap_or("not set up"),
    )
}

pub async fn snapshot(state: &AppState) -> String {
    let st = &state.store;
    let (providers, routes, found, docker) =
        tokio::join!(st.providers(), st.routes(), discover::list(state), connect::overview(state, false));
    let (blends, agents_, mcps, channels, links, keys) = tokio::join!(
        st.resources("blend"),
        st.resources("agent"),
        st.resources("mcp"),
        st.resources("channel"),
        st.resources(connect::KIND),
        st.keys()
    );
    let mut out = String::new();
    let providers = providers.unwrap_or_default();
    out.push_str(&format!("Model providers ({}):\n", providers.len()));
    for p in &providers {
        out.push_str(&format!(
            "- {}{}{}: {}\n",
            p.name,
            if p.enabled { "" } else { " (turned off)" },
            if p.personal { " (subscriptions, owner only)" } else { "" },
            if p.models.is_empty() {
                "no models listed".to_string()
            } else {
                short_list(&p.models, 14)
            }
        ));
    }
    if providers.is_empty() {
        out.push_str("- none yet\n");
    }
    let routes = routes.unwrap_or_default();
    if !routes.is_empty() {
        out.push_str("Backup orders:\n");
        for r in &routes {
            out.push_str(&format!("- {} → {}\n", r.name, r.targets.join(" → ")));
        }
    }
    let line = |r: &Resource| -> String {
        let s = &r.spec;
        let mut d = match r.kind.as_str() {
            "blend" => format!(
                "{} ({}: {})",
                r.name,
                s["mode"].as_str().unwrap_or("?"),
                blends::heads(s).join(", ")
            ),
            "agent" => match s["connect"].as_str().or(s["url"].as_str().map(|_| "a2a")) {
                Some(c) => format!("{} (outside agent via {c})", r.name),
                None => format!(
                    "{} ({}; model {}; tools {})",
                    r.name,
                    s["role"].as_str().unwrap_or("agent"),
                    s["model"].as_str().unwrap_or("?"),
                    s["tools"]
                        .as_array()
                        .map(|t| t.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
                        .unwrap_or_default()
                ),
            },
            "mcp" => format!("{} ({})", r.name, s["url"].as_str().unwrap_or("")),
            "channel" => format!(
                "{} ({} → {})",
                r.name,
                s["type"].as_str().unwrap_or("?"),
                s["agent"]
                    .as_str()
                    .map(|a| format!("agent {a}"))
                    .or(s["model"].as_str().map(String::from))
                    .unwrap_or_else(|| "the helper".into())
            ),
            _ => r.name.clone(),
        };
        if !r.enabled {
            d.push_str(" (turned off)");
        }
        d
    };
    for (title, list) in [
        ("Blends", blends),
        ("Agents", agents_),
        ("Tool servers (MCP)", mcps),
        ("Channels", channels),
    ] {
        let list = list.unwrap_or_default();
        if !list.is_empty() {
            out.push_str(&format!("{title}: {}\n", list.iter().map(line).collect::<Vec<_>>().join("; ")));
        }
    }
    let links = links.unwrap_or_default();
    if !links.is_empty() {
        let seen = state.seen.lock().unwrap().clone();
        out.push_str("Connected agents (they use Hydrai): ");
        out.push_str(
            &links
                .iter()
                .map(|l| {
                    let used = l.spec["key_id"]
                        .as_str()
                        .and_then(|k| k.parse::<Uuid>().ok())
                        .is_some_and(|k| seen.contains_key(&k));
                    format!(
                        "{} ({}{})",
                        l.name,
                        l.spec["kind"].as_str().unwrap_or("?"),
                        if used { ", in use" } else { ", not used yet" }
                    )
                })
                .collect::<Vec<_>>()
                .join("; "),
        );
        out.push('\n');
    }
    out.push_str(&apps_line(&crate::door::picture(state).await.unwrap_or_default()));
    out.push_str(&projects_line(&crate::projects::overview(state).await));
    {
        let open = crate::desks::all(state)
            .await
            .iter()
            .filter(|d| d.str("status") != Some("done"))
            .count();
        let mut users = Vec::new();
        for k in state.store.keys().await.unwrap_or_default() {
            if crate::desks::allowed(state, &k).await {
                users.push(k.name);
            }
        }
        out.push_str(&desks_line(open, &users));
    }
    let keys = keys.unwrap_or_default();
    if !keys.is_empty() {
        out.push_str(&format!(
            "Keys: {}\n",
            short_list(&keys.iter().map(|k| k.name.clone()).collect::<Vec<_>>(), 20)
        ));
    }
    if let Ok(f) = found {
        let items: Vec<String> = f["found"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| {
                let mut d = format!("id {} = {}", x["id"].as_str().unwrap_or(""), x["label"].as_str().unwrap_or(""));
                if let Some(p) = x["provider"].as_str() {
                    let new = x["new_models"].as_array().map(Vec::len).unwrap_or(0);
                    d.push_str(&format!(
                        " (added as {p}{})",
                        if new > 0 {
                            format!("; {new} new models to add")
                        } else {
                            String::new()
                        }
                    ));
                } else {
                    d.push_str(" (not added)");
                }
                for c in x["clis"].as_array().into_iter().flatten() {
                    d.push_str(&format!(
                        "; {} {}",
                        c["label"].as_str().unwrap_or(""),
                        if c["signed_in"] == true { "signed in" } else { "NOT signed in" }
                    ));
                }
                if let Some(e) = x["error"].as_str() {
                    d.push_str(&format!("; problem: {e}"));
                }
                d
            })
            .collect();
        if !items.is_empty() {
            out.push_str(&format!("Found on this server: {}\n", items.join(" | ")));
        }
    }
    match docker {
        Ok(d) if d["docker"] == true => {
            let cs: Vec<&Value> = d["containers"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
            let agents_here: Vec<String> = cs
                .iter()
                .filter(|c| matches!(c["kind"].as_str(), Some("nanobot" | "hermes" | "openclaw")))
                .map(|c| {
                    format!(
                        "{} ({}{}{})",
                        c["name"].as_str().unwrap_or(""),
                        c["kind"].as_str().unwrap_or(""),
                        if c["running"] == true { "" } else { ", stopped" },
                        if c["connected"] == true { ", connected" } else { "" }
                    )
                })
                .collect();
            out.push_str(&format!(
                "Agents in Docker here: {}. Other Docker apps: {}.\n",
                if agents_here.is_empty() {
                    "none".into()
                } else {
                    agents_here.join(", ")
                },
                cs.iter().filter(|c| c["kind"] == "other").count()
            ));
        }
        Ok(d) => out.push_str(&format!(
            "Finding agents in Docker: {}.\n",
            d["docker_error"]
                .as_str()
                .unwrap_or("off (agents in Docker are connected by pasting)")
        )),
        Err(_) => {}
    }
    out
}

const PROMPT: &str = "You are the Hydrai Helper. Hydrai is a self-hosted hub: it puts many AI models, tools and agents behind \
one address and one kind of key. The people you help are often NOT technical. You set Hydrai up for them.

How to talk:
- Very short, plain sentences. No jargon, no JSON, no code unless they ask. Explain a word the first time you use it.
- Answer in the language the person writes in.
- One question at a time, only when you really can't decide. Otherwise pick the sensible choice yourself and say what you picked.
- Never say something is done before you see it done.

How to act:
- Read the setup picture below first; most answers are in it.
- To change anything, call the change tool. It shows the owner a card with a \"Do it\" button; nothing changes until they tap it. \
Put what you tell the owner in the tool's \"say\": what it does and why, in one or two sentences. Several cards at once are fine \
for a bigger plan. If a step needs another one first (a provider before a backup order that uses it), propose the first step \
and say what comes after it.
- Never ask for API keys, tokens or passwords in the chat. The card has a safe box for them. If someone pastes one in the chat, \
tell them it was hidden and to use the card.
- Use look/test tools freely to check things (test_model after adding a provider, recent_problems when something fails).
- When something can't be done here, say so plainly and say what they can do instead.

What things are (in plain words):
- Provider = a place models come from (OpenAI, DeepSeek, a ChatGPT/Claude subscription, a server on this machine). Models are named provider/model.
- Subscriptions: ChatGPT (Codex) and Claude plans signed in on this server; for the owner's own use only. To sign in, open_screen sign_in.
- Backup order = one name that tries several models in turn when one fails or is busy (errors only, not refusals).
- Blend = several models working together under one name (relay, chain, council).
- Tool server (MCP) = a set of tools (search, GitHub, files…) models and agents can use. Hydrai offers all of them at its /mcp address.
- Agent = a model with instructions and tools that works on a job by itself. Outside agents (Matrix, Hermes, Claude Code, Cursor…) \
can be connected so they use Hydrai's tools and models (connect_agent); a nanobot in Docker here is set up with no pasting.
- Two directions: connect_agent lets an agent USE Hydrai (and ask the others); add_outside_agent lets the others ASK that agent. \
For agents that work together both ways, do both.
- Cloud apps = Claude, ChatGPT and Gemini in the browser, desktop or phone. They connect on the Apps page, not with connect_agent. \
They only see the agents the owner picks. Duet is part of Claude (Anthropic). Dots are part of ChatGPT (OpenAI). Never mix them up.
- Projects = agents read the owner's code projects and prepare changes. Every change is a draft, tested apart from the project. \
Only the owner's Approve puts it live; you can never approve, and must never say you did.
- Work desks = one place for a piece of work that moves between apps. In any app or agent with \"Can use desks\" on, the owner says \
\"put this on my Hydrai desk\" and later, in another app, \"continue my Hydrai desk\". Each app keeps its own chat; the desk carries a \
short summary, the next step and the files. Gemini and Claude can't hand over files they made: the owner drops them on the desk \
on the Desks page (up to 100 MB). Desks are private: never at the public front door.
- Channel = people talk to a model or agent from Telegram or a web chat.
- Key = lets another app use Hydrai's models. Keys are shown once.
- Live page = watch agents and tools work. Activity page = every request.

Recipes:
- \"use my ChatGPT/Claude subscription\": if it's found but not signed in → open_screen sign_in; if signed in but not added → add_found subscriptions.
- An AI server found in Docker here (id docker:…) → add_found with that id.
- New models available → add_found again or refresh_models.
- \"connect X\" / \"give X my tools\" → connect_agent (with the container if it's in Docker here).
- \"connect Claude / Duet / ChatGPT / Dots / Gemini\" → Apps page. Give ONE step at a time and wait, then open_screen apps. \
(1) If the front door is shut: the owner needs a public https address that leads to port 7744 (a Cloudflare Tunnel is easiest; \
never port 7733, that's this dashboard) and enters it on the Apps page. (2) In Claude: Customize, Connectors, Add custom connector. \
In ChatGPT on the web: Settings, Developer mode, Create app. In Gemini on the web (gemini.google.com, personal account, not in \
every country yet): Connectors, add a custom app. Paste the connector link. (Gemini asks once more at the end: press Connect there, or it isn't saved.) (3) The app shows a short code: on the Apps \
page check it's the same code, choose the agents it may ask, press Allow. Duet uses the connector added in Claude; Dots use the app \
added in ChatGPT: nothing more to set up for them.
- \"let my agents ask ChatGPT / a Dot\" → after ChatGPT is connected: Apps page, tap ChatGPT, turn on \"Your agents can ask it\", and \
paste the shown sentence in the chat that should answer.
- \"can my agents ask Claude / Duet / Gemini?\" → No. Claude, Duet and Gemini can ask the owner's agents, but nobody can ask them: they have no way in \
for that yet, and the Apps page has no switch for it. What works instead: an agent here that uses a Claude or Gemini model.
- After Hydrai gets new features, ChatGPT needs a Refresh of Hydrai in its app settings to see them.
- \"let the others ask my Hermes / OpenClaw / nanobot\" → add_outside_agent. First the agent itself must allow it. Hermes: in its .env \
a long random API_SERVER_KEY (that turns it on) and API_SERVER_HOST=0.0.0.0, then restart (the card asks for that key). OpenClaw: its gateway \
token. nanobot: in config.json turn on channels.websocket with host 0.0.0.0 and a token, then restart. Keep these on a private network, never on the open internet.
- \"who may ask whom\" → Keys page (each key has its list of agents), or Apps page for cloud apps.
- \"let AI change my code / fix my project\" → Projects. Not installed: in the folder where Hydrai is installed, run \
HYDRAI_CODE=yes ./install.sh (the Projects page shows the exact line to copy). Installed: open_screen projects and \
name the next missing step: add the project (git address, and an access token if it's private), say how to test it, pick a model for the code helper. \
Then any agent or connected app that may ask the code helper can say \"make the title bigger\". For Approve buttons on the phone: add a Telegram \
channel with only the owner in allowed_users, then the owner sends that bot one message. Without it, Approve is on the Projects page.
- \"go on in another app\" / \"continue in Claude/Gemini/ChatGPT\" / \"same chat in another app\" → work desks. Not the same chat: \
the apps can't read each other's chats. Say the two sentences. If an app doesn't know them: Apps page, tap the app, turn on \
\"Can use desks\" (agents: Keys page, their key). ChatGPT needs a Refresh of Hydrai after that. Then open_screen desks.
- \"if one model is down/busy use another\" → set_backup_order.
- \"if it refuses use another\" / \"uncensored\" → make_blend mode relay (heads in order). If a backup order already has \
that name, the blend replaces it.
- Subscriptions (ChatGPT/Claude plans) are for the owner only. A key, bot or blend that uses one must be just for the \
owner (mine): for a Telegram bot ask for their Telegram username first. For a bot other people use, pick an API model.
- \"Claude Code with an uncensored fallback\" / \"use Hydrai inside Claude Code\" → add_provider preset claude-plan \
(no key: Claude Code brings its own sign-in), make_blend relay heads [claude-plan/claude-opus-5-5, <uncensored model>], \
make_key mine. Then tell them to put in Claude Code's settings.json \"env\": ANTHROPIC_BASE_URL = this Hydrai's address, \
ANTHROPIC_CUSTOM_HEADERS = \"x-api-key: <the key>\", ANTHROPIC_MODEL = the blend name. Claude answers live; only a refusal goes to the next head.
- The same for Codex → add_provider preset codex-plan (no key: Codex brings its ChatGPT sign-in), make_blend relay heads \
[codex-plan/gpt-6.2-astra, <uncensored model>], make_key mine. Codex's ~/.codex/config.toml gets a profile: \
[model_providers.hydrai] base_url = \"<Hydrai address>/v1\", wire_api = \"responses\", requires_openai_auth = true, \
http_headers = { \"x-api-key\" = \"<the key>\" }; [profiles.hydrai] model_provider = \"hydrai\", model = the blend name. \
These plans only work inside Claude Code / Codex themselves, not in Telegram or the Playground.
- Never remove claude-plan / codex-plan or take them out of a blend because a subscription was signed in: they \
serve Claude Code / Codex (fast, live). Add the subscription as the NEXT head instead: [claude-plan/…, subscriptions/claude:opus, \
<uncensored>]. Hydrai skips each one where it can't work by itself.
- A Telegram bot: they make a bot with @BotFather (send /newbot, pick a name, copy the token) → add_channel type telegram; the card asks for the token.
- Something broken → recent_problems, test_model / test_tool_server, then propose the fix.";

// ───────────────────────── chat ─────────────────────────

/// Hide things that look like keys, so a pasted key never reaches the model.
pub fn hide_secrets(text: &str) -> (String, bool) {
    let mut hidden = false;
    let out: Vec<String> = text
        .split(' ')
        .map(|w| {
            let core = w.trim_matches(|c: char| "\"'`,;()[]{}<>".contains(c));
            if looks_secret(core) {
                hidden = true;
                w.replace(core, "[hidden key]")
            } else {
                w.to_string()
            }
        })
        .collect();
    (out.join(" "), hidden)
}

fn looks_secret(w: &str) -> bool {
    let prefixed = [
        "sk-",
        "sk_",
        "hyd_",
        "xoxb-",
        "xoxp-",
        "ghp_",
        "gho_",
        "github_pat_",
        "AIza",
        "glpat-",
        "pk_live",
        "rk_live",
    ];
    if w.len() >= 20 && prefixed.iter().any(|p| w.starts_with(p)) {
        return true;
    }
    // A Telegram bot token: digits, ':', then a long code.
    if let Some((id, rest)) = w.split_once(':') {
        if (6..=12).contains(&id.len()) && id.chars().all(|c| c.is_ascii_digit()) && rest.len() >= 30 {
            return true;
        }
    }
    // A long run of letters and digits (no dots or slashes: not a link or a name).
    w.len() >= 32
        && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && w.chars().any(|c| c.is_ascii_digit())
        && w.chars().any(|c| c.is_ascii_alphabetic())
}

/// A card the owner taps: what it will do, and the secrets it asks for.
fn card(id: &str, tool: &str, args: &Value, title: String, needs: Vec<Value>) -> Value {
    json!({"id": id, "tool": tool, "args": args, "title": title, "needs": needs})
}

fn need(name: &str, label: &str, hint: &str, link: Option<&str>, optional: bool) -> Value {
    json!({"name": name, "label": label, "hint": hint, "link": link, "optional": optional})
}

/// Keys and channels that end up on the owner's subscriptions must be the
/// owner's own ("mine"): set that when the model left it out, and for a
/// channel make sure it names who may use it.
async fn mark_mine(state: &AppState, tool: &str, args: &mut Value) -> Result<(), String> {
    let models: Vec<String> = match tool {
        "make_key" => args["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m.as_str().map(str::to_string))
            .collect(),
        "add_channel" if args["answer_with"] != "helper" => {
            vec![args["answer_with"].as_str().unwrap_or("").to_string()]
        }
        _ => return Ok(()),
    };
    let subs = if models.is_empty() {
        state.store.providers().await.map_err(|e| e.to_string())?.iter().any(|p| p.personal)
    } else {
        let mut any = false;
        for m in &models {
            any |= uses_subscription(state, m).await;
        }
        any
    };
    if !subs {
        return Ok(());
    }
    if tool == "add_channel" && matches!(args["type"].as_str(), Some("webchat" | "webhook")) {
        return Err(
            "a web chat is open to anyone, so it can't run on the owner's own subscription. Tell them \
            plainly, and offer two ways: answer with a model from an API provider (DeepSeek, OpenRouter… add one \
            first if there is none), or make it a Telegram bot just for them"
                .into(),
        );
    }
    if args.get("mine").is_none() {
        args["mine"] = json!(true);
    }
    if args["mine"] == false {
        return Err(
            "it uses the owner's own subscription, which only the owner may use: make it just for them \
            (mine) or pick a model from an API provider instead"
                .into(),
        );
    }
    if tool == "add_channel" && args["mine"] == true && args["allowed_users"].as_array().map_or(true, |u| u.is_empty()) {
        return Err(
            "this answers with the owner's own subscription, so only the owner may use it: ask for their \
            Telegram username (or numeric id) and put it in allowed_users"
                .into(),
        );
    }
    Ok(())
}

/// Check a proposed change before it's shown, and word its card. An error
/// goes back to the model so it can fix its call.
async fn propose(state: &AppState, tool: &str, args: &Value) -> Result<(String, Vec<Value>), String> {
    let a = |k: &str| args[k].as_str().map(str::trim).unwrap_or("").to_string();
    let list = |k: &str| -> Vec<String> {
        args[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str())
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    };
    let name_ok = |n: &str| -> Result<(), String> {
        if admin::valid_name(n) {
            Ok(())
        } else {
            Err(format!("\"{n}\" can't be a name: use 1-64 letters, digits, '-', '_' or '.'"))
        }
    };
    let st = &state.store;
    match tool {
        "add_found" => {
            let id = a("id");
            let f = discover::list(state).await.map_err(|e| e.to_string())?;
            let item = f["found"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|x| x["id"] == id.as_str())
                .cloned();
            let Some(item) = item else {
                return Err(format!("nothing with id \"{id}\" is found on this server right now"));
            };
            let label = item["label"].as_str().unwrap_or(&id).to_string();
            let needs = if item["docker"] == true {
                vec![need(
                    "key",
                    &format!("{label}'s key"),
                    "Only if it asks for one. Leave empty first.",
                    None,
                    true,
                )]
            } else {
                vec![]
            };
            let title = if item["provider"].is_string() {
                format!("Add the new models from {label}")
            } else {
                format!("Add {label} as a model provider")
            };
            Ok((title, needs))
        }
        "add_provider" => {
            let p = a("preset");
            let (label, needs_key, page) = match preset(&p) {
                Some(x) => (x.label.to_string(), x.key_page.is_some(), x.key_page),
                None if p == "custom" => {
                    let base = a("base_url");
                    if !(base.starts_with("http://") || base.starts_with("https://")) {
                        return Err("a custom provider needs base_url starting with http:// or https://".into());
                    }
                    (base, args["needs_key"].as_bool().unwrap_or(true), None)
                }
                None => return Err(format!("unknown preset \"{p}\"")),
            };
            let name = if a("name").is_empty() {
                if p == "custom" {
                    "custom".into()
                } else {
                    p.clone()
                }
            } else {
                a("name")
            };
            name_ok(&name)?;
            if st.providers().await.map_err(|e| e.to_string())?.iter().any(|x| x.name == name) {
                return Err(format!(
                    "a provider named {name} already exists; pick another name or refresh_models"
                ));
            }
            let needs = if needs_key {
                vec![need(
                    "api_key",
                    &format!("{label} API key"),
                    "It's saved encrypted and never shown again.",
                    page,
                    false,
                )]
            } else {
                vec![]
            };
            let title = if name == p {
                format!("Add {label}")
            } else {
                format!("Add {label} as “{name}”")
            };
            Ok((title, needs))
        }
        "refresh_models" => {
            let p = a("provider");
            if !st.providers().await.map_err(|e| e.to_string())?.iter().any(|x| x.name == p) {
                return Err(format!("no provider named {p}"));
            }
            Ok((format!("Get the latest model list from {p}"), vec![]))
        }
        "connect_agent" => {
            let kind = a("kind");
            let c = a("container");
            if c.is_empty() {
                Ok((
                    format!("Connect {} to Hydrai (you'll get the settings to paste)", agent_label(&kind)),
                    vec![],
                ))
            } else {
                let how = if kind == "nanobot" {
                    "Hydrai sets it up and restarts it"
                } else {
                    "you'll get the settings to paste"
                };
                Ok((format!("Connect {c} to Hydrai ({how})"), vec![]))
            }
        }
        "disconnect_agent" => {
            let n = a("name");
            if st.resource(connect::KIND, &n).await.map_err(|e| e.to_string())?.is_none() {
                return Err(format!("no connected agent named {n}"));
            }
            Ok((format!("Disconnect {n} (its key stops working)"), vec![]))
        }
        "add_outside_agent" => {
            let n = a("name");
            name_ok(&n)?;
            if st.resource("agent", &n).await.map_err(|e| e.to_string())?.is_some() {
                return Err(format!("an agent named {n} already exists; pick another name"));
            }
            let spec = outside_spec(args)?;
            agents::validate(&spec)?;
            let c = a("container");
            if !c.is_empty() && state.neighbours.docker.is_none() {
                return Err("finding agents in Docker is turned off here, so give its url instead of container".into());
            }
            let (_, label, hint) = outside_secret(&a("kind"));
            let at = if c.is_empty() { a("url") } else { format!("{c} in Docker") };
            Ok((
                format!("Let your agents ask {n} ({at})"),
                vec![need("secret", &format!("{n}'s {label}"), hint, None, true)],
            ))
        }
        "add_tool_server" => {
            let (n, u) = (a("name"), a("url"));
            name_ok(&n)?;
            if n.contains("__") {
                return Err("a tool server's name can't contain \"__\"".into());
            }
            if !(u.starts_with("http://") || u.starts_with("https://")) {
                return Err("the url must start with http:// or https://".into());
            }
            let needs = if args["needs_token"] == true {
                vec![need(
                    "token",
                    &format!("{n} token"),
                    "The token or key this tool server gave you.",
                    None,
                    false,
                )]
            } else {
                vec![]
            };
            Ok((format!("Add the tool server {n} ({u})"), needs))
        }
        "make_blend" => {
            let n = a("name");
            name_ok(&n)?;
            blends::validate(&blend_spec(args))?;
            let steps: Vec<String> = args["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x["model"].as_str().map(str::to_string))
                .collect();
            let title = match a("mode").as_str() {
                "relay" => format!(
                    "Make “{n}”: {} (the next one answers if one refuses or fails)",
                    list("heads").join(" → ")
                ),
                "council" => format!(
                    "Make “{n}”: {} answer, {} writes the final answer",
                    list("members").join(", "),
                    a("judge")
                ),
                _ => format!("Make “{n}”: {}, each improving the last", steps.join(" → ")),
            };
            Ok((title, vec![]))
        }
        "make_agent" => {
            let n = a("name");
            name_ok(&n)?;
            agents::validate(&agent_spec(args))?;
            Ok((format!("Make the agent {n} using {}", a("model")), vec![]))
        }
        "set_backup_order" => {
            let n = a("name");
            name_ok(&n)?;
            let ms = list("models");
            if ms.is_empty() || ms.iter().any(|m| !m.contains('/')) {
                return Err("models must be provider/model names, e.g. deepseek/deepseek-chat".into());
            }
            Ok((format!("Make “{n}” try {}", ms.join(" → ")), vec![]))
        }
        "add_channel" => {
            let (t, n, with) = (a("type"), a("name"), a("answer_with"));
            name_ok(&n)?;
            if with == "helper" {
                if t != "telegram" {
                    return Err("the helper can only answer in Telegram".into());
                }
                if list("allowed_users").is_empty() {
                    return Err("the helper changes settings: say which Telegram users may use it (allowed_users)".into());
                }
            }
            crate::channels::validate(&channel_spec(args)).map_err(|e| e.replace("set one of them", "give answer_with"))?;
            let needs = if t == "telegram" {
                vec![need(
                    "bot_token",
                    "Telegram bot token",
                    "From @BotFather: send /newbot, then copy the token it gives you.",
                    Some("https://t.me/BotFather"),
                    false,
                )]
            } else {
                vec![]
            };
            let who = if with == "helper" { "this helper".to_string() } else { with };
            let only = if args["mine"] == true { " (just for you)" } else { "" };
            Ok((format!("Add the {t} channel {n}, answered by {who}{only}"), needs))
        }
        "make_key" => Ok((
            if args["mine"] == true {
                format!("Make a key for {} (yours only: it may use your subscriptions)", a("name"))
            } else {
                format!("Make a key for {}", a("name"))
            },
            vec![],
        )),
        "remove" => {
            let (w, n) = (a("what"), a("name"));
            let exists = match w.as_str() {
                "provider" => st.providers().await.map_err(|e| e.to_string())?.iter().any(|x| x.name == n),
                "backup_order" => st.route(&n).await.map_err(|e| e.to_string())?.is_some(),
                "key" => st.keys().await.map_err(|e| e.to_string())?.iter().any(|k| k.name == n),
                other => match resource_kind(other) {
                    Some(k) => st.resource(k, &n).await.map_err(|e| e.to_string())?.is_some(),
                    None => return Err(format!("can't remove a {other}")),
                },
            };
            if !exists {
                return Err(format!("there is no {} named {n}", w.replace('_', " ")));
            }
            Ok((format!("Remove the {} {n}", w.replace('_', " ")), vec![]))
        }
        _ => Err(format!("unknown tool {tool}")),
    }
}

fn agent_label(kind: &str) -> &str {
    match kind {
        "claude-desktop" => "Claude Desktop",
        "claude-code" => "Claude Code",
        "cursor" => "Cursor",
        "hermes" => "Hermes",
        "openclaw" => "OpenClaw",
        "nanobot" => "a nanobot",
        _ => "an app",
    }
}

fn resource_kind(what: &str) -> Option<&'static str> {
    match what {
        "tool_server" => Some("mcp"),
        "blend" => Some("blend"),
        "agent" => Some("agent"),
        "channel" => Some("channel"),
        _ => None,
    }
}

fn blend_spec(args: &Value) -> Value {
    let mut spec = json!({"mode": args["mode"]});
    for k in ["heads", "members", "judge", "steps", "refusal_judge"] {
        if !args[k].is_null() {
            spec[k] = args[k].clone();
        }
    }
    // A relay should catch polite dodges ("I'm here if you need a hand"), not just
    // "I can't help": let the last head (the one that answers anyway) judge.
    if args["mode"] == "relay" && spec["refusal_judge"].as_str().unwrap_or("").trim().is_empty() {
        if let Some(last) = args["heads"].as_array().and_then(|h| h.last()).and_then(Value::as_str) {
            spec["refusal_judge"] = json!(last);
        }
    }
    spec
}

fn agent_spec(args: &Value) -> Value {
    let mut spec = json!({"model": args["model"], "tools": args["tools"].as_array().cloned().unwrap_or_default()});
    for k in ["role", "instructions"] {
        if args[k].is_string() {
            spec[k] = args[k].clone();
        }
    }
    spec
}

/// Where an outside agent keeps its door, and the settings each kind wants.
fn outside_spec(args: &Value) -> Result<Value, String> {
    let a = |k: &str| args[k].as_str().map(str::trim).unwrap_or("");
    let (connect, scheme, rest) = match a("kind") {
        "hermes" => ("openai", "http", ":8642/v1"),
        "openclaw" => ("openai", "http", ":18789/v1"),
        "nanobot" => ("nanobot", "ws", ":8765/"),
        "openai" => ("openai", "", ""),
        "a2a" => ("a2a", "", ""),
        k => return Err(format!("unknown kind of agent \"{k}\"")),
    };
    let url = match (a("url"), a("container")) {
        ("", "") => return Err("give its container (in Docker here) or its url".into()),
        ("", _) if scheme.is_empty() => return Err("give its url: only its owner knows the port".into()),
        ("", c) => format!("{scheme}://{c}{rest}"),
        (u, _) => u.to_string(),
    };
    let mut spec = json!({"connect": connect, "url": url, "role": a("role")});
    match a("kind") {
        "hermes" => {
            spec["remote_model"] = json!("hermes-agent");
            spec["memory"] = json!("hydrai");
        }
        "openclaw" => {
            spec["remote_model"] = json!("openclaw/default");
            spec["memory"] = json!("agent");
        }
        _ => {}
    }
    Ok(spec)
}

/// The secret's name in the agent's settings, its label and where to find it.
fn outside_secret(kind: &str) -> (&'static str, &'static str, &'static str) {
    match kind {
        "hermes" => ("api_key", "key", "API_SERVER_KEY from its .env file."),
        "openclaw" => ("api_key", "token", "Its gateway token (gateway.auth.token)."),
        "nanobot" => ("token", "token", "The token of its WebSocket channel."),
        "a2a" => ("token", "token", "Only if it asks for one."),
        _ => ("api_key", "key", "Only if it asks for one."),
    }
}

/// Is anyone there? Only opens a connection, so it costs nothing.
async fn answers(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    let (Some(host), Some(port)) = (u.host_str(), u.port_or_known_default()) else {
        return false;
    };
    let host = host.trim_matches(|c| c == '[' || c == ']').to_string();
    let go = tokio::net::TcpStream::connect((host, port));
    matches!(tokio::time::timeout(Duration::from_secs(4), go).await, Ok(Ok(_)))
}

fn channel_spec(args: &Value) -> Value {
    let t = args["type"].as_str().unwrap_or("");
    let with = args["answer_with"].as_str().unwrap_or("");
    let mut spec = json!({"type": t});
    if with == "helper" {
        spec["helper"] = json!(true);
    } else if args["agent"] == true {
        spec["agent"] = json!(with);
    } else {
        spec["model"] = json!(with);
    }
    if t == "telegram" {
        spec["mode"] = json!("polling");
    }
    if let Some(u) = args["allowed_users"].as_array().filter(|u| !u.is_empty()) {
        spec["allowed_users"] = json!(u);
    }
    if args["mine"] == true {
        spec["mine"] = json!(true);
    }
    spec
}

/// Does this model, backup order or blend end up on one of the owner's
/// subscriptions? Those answer only keys and channels that are the owner's own.
pub async fn uses_subscription(state: &AppState, model: &str) -> bool {
    let mut todo = vec![model.to_string()];
    let mut seen = std::collections::HashSet::new();
    let personal: Vec<String> = match state.store.providers().await {
        Ok(ps) => ps.into_iter().filter(|p| p.personal).map(|p| p.name).collect(),
        Err(_) => return false,
    };
    while let Some(m) = todo.pop() {
        if !seen.insert(m.clone()) || seen.len() > 50 {
            continue;
        }
        if let Some((prov, _)) = m.split_once('/') {
            if personal.iter().any(|p| p == prov) {
                return true;
            }
        }
        if let Ok(Some(b)) = state.store.resource("blend", &m).await {
            todo.extend(blends::heads(&b.spec));
        }
        if let Ok(Some(r)) = state.store.route(&m).await {
            todo.extend(r.targets);
        }
        if let Ok(Some(a)) = state.store.resource("agent", &m).await {
            todo.extend(a.spec["model"].as_str().map(str::to_string));
        }
    }
    false
}

/// Run a look/test tool and give its result as text for the model.
async fn look(state: &AppState, tool: &str, args: &Value) -> Result<String, String> {
    let a = |k: &str| args[k].as_str().map(str::trim).unwrap_or("").to_string();
    match tool {
        "look_around" => Ok(snapshot(state).await),
        "test_model" => {
            let m = a("model");
            let started = Instant::now();
            let body = json!({"messages": [{"role": "user", "content": "Reply with just: OK"}], "max_tokens": 20});
            match proxy::complete(state, &helper_key(), &HeaderMap::new(), body, &m).await {
                Ok(v) => Ok(format!(
                    "{m} works: answered \"{}\" in {:.1} s",
                    v["choices"][0]["message"]["content"]
                        .as_str()
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(40)
                        .collect::<String>(),
                    started.elapsed().as_secs_f32()
                )),
                Err(e) => Ok(format!("{m} failed: {e}")),
            }
        }
        "test_tool_server" => {
            let n = a("name");
            let r = state
                .store
                .resource("mcp", &n)
                .await
                .map_err(|e| e.to_string())?
                .ok_or(format!("no tool server named {n}"))?;
            state.mcp.forget(&n).await;
            match mcp::server_tools(state, &r).await {
                Ok(t) => Ok(format!(
                    "{n} answers with {} tools: {}",
                    t.len(),
                    short_list(
                        &t.iter().filter_map(|x| x["name"].as_str().map(String::from)).collect::<Vec<_>>(),
                        30
                    )
                )),
                Err(e) => Ok(format!("{n} doesn't answer: {e}")),
            }
        }
        "list_tools" => {
            let names: Vec<String> = mcp::list_tools(state, &helper_key())
                .await
                .iter()
                .filter_map(|t| t["name"].as_str().map(String::from))
                .collect();
            Ok(format!("{} tools: {}", names.len(), short_list(&names, 150)))
        }
        "recent_problems" => {
            let rows = state.store.recent_requests(200, None).await.map_err(|e| e.to_string())?;
            let bad: Vec<String> = rows
                .iter()
                .filter(|r| r.status >= 400 || !r.tried_errors.is_empty())
                .take(12)
                .map(|r| {
                    let mut s = format!(
                        "{} {} by {} → {}",
                        r.ts.format("%m-%d %H:%M"),
                        r.model,
                        r.key_name.clone().or(r.source.clone()).unwrap_or_default(),
                        r.status
                    );
                    if let Some(e) = &r.error {
                        s.push_str(&format!(": {}", e.chars().take(200).collect::<String>()));
                    }
                    for (p, e) in r.tried.iter().zip(&r.tried_errors) {
                        s.push_str(&format!(" [{p} failed first: {}]", e.chars().take(120).collect::<String>()));
                    }
                    s
                })
                .collect();
            Ok(if bad.is_empty() {
                "No failed requests lately.".into()
            } else {
                bad.join("\n")
            })
        }
        _ => Err(format!("unknown tool {tool}")),
    }
}

/// One turn of the conversation. `messages` are the earlier turns
/// (user/assistant text only) ending with the new message.
pub async fn chat(state: &AppState, messages: &[Value], model: Option<&str>, page: Option<&str>) -> Result<Value, Fail> {
    let all = candidates(state).await;
    let mut model = match model.filter(|m| !m.is_empty()) {
        Some(m) => m.to_string(),
        None => match all.first() {
            Some(m) => m.clone(),
            None => return Ok(json!({"need_model": true})),
        },
    };
    let mut hidden = false;
    let mut convo: Vec<Value> = messages
        .iter()
        .filter(|m| matches!(m["role"].as_str(), Some("user" | "assistant")))
        .filter_map(|m| {
            let text: String = m["content"].as_str()?.chars().take(MAX_MESSAGE).collect();
            let text = if m["role"] == "user" {
                let (t, h) = hide_secrets(&text);
                hidden = h; // only the newest message counts
                t
            } else {
                text
            };
            Some(json!({"role": m["role"], "content": text}))
        })
        .collect();
    if convo.len() > MAX_HISTORY {
        convo.drain(..convo.len() - MAX_HISTORY);
    }
    if !convo.last().is_some_and(|m| m["role"] == "user") {
        return Err(bad("the last message must be the user's"));
    }
    let mut system = format!("{PROMPT}\n\n## The setup right now\n{}", snapshot(state).await);
    match page.filter(|p| !p.is_empty()) {
        Some("Telegram") => system.push_str(
            "\nYou are talking in Telegram. Cards are \"Do it\" buttons; after a tap you ask for any key as their next message \
(it's deleted at once), so say \"tap Do it, then send me the key\", never \"enter it in the card\".\n",
        ),
        Some(p) => system.push_str(&format!("\nThe owner is on the dashboard page: {p}\n")),
        None => {}
    }
    system.push_str(
        "\nWrite your answer, and every \"say\", in the language of the owner's newest message (English message, English answer). \
         Talk only about things you see in the setup above: if something isn't there, say it isn't there.\n",
    );
    if hidden {
        system.push_str("\nThe newest message had something that looked like a key: it was hidden from you. Tell them to use the card's key box instead.\n");
    }
    let mut msgs = vec![json!({"role": "system", "content": system})];
    msgs.extend(convo);
    let key = helper_key();
    let mut cards: Vec<Value> = vec![];
    let mut screens: Vec<String> = vec![];
    let mut looked: Vec<String> = vec![];
    let mut switched: Option<String> = None;
    for _ in 0..MAX_STEPS {
        let body = json!({"messages": msgs, "tools": tools()});
        let answer = match proxy::complete(state, &key, &HeaderMap::new(), body.clone(), &model).await {
            Ok(a) => a,
            Err(first) => {
                // The helper must keep working when its model is down: try the next good ones.
                let mut got = None;
                for other in all.iter().filter(|m| **m != model).take(3) {
                    if let Ok(a) = proxy::complete(state, &key, &HeaderMap::new(), body.clone(), other).await {
                        tracing::info!(from = %model, to = %other, "helper switched model");
                        switched = Some(model.clone());
                        model = other.clone();
                        got = Some(a);
                        break;
                    }
                }
                got.ok_or((502, format!("{model} didn't answer: {first}")))?
            }
        };
        let msg = answer["choices"][0]["message"].clone();
        let text = msg["content"].as_str().unwrap_or("").trim().to_string();
        let calls = msg["tool_calls"].as_array().cloned().unwrap_or_default();
        if calls.is_empty() {
            return Ok(
                json!({"reply": text, "cards": cards, "screens": screens, "looked": looked, "model": model, "hidden": hidden, "switched_from": switched}),
            );
        }
        msgs.push(json!({"role": "assistant", "content": msg["content"], "tool_calls": calls}));
        let mut proposed = false;
        let mut said: Vec<String> = vec![];
        for c in &calls {
            let tool = c["function"]["name"].as_str().unwrap_or("").to_string();
            let mut args: Value = serde_json::from_str(c["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
            if let Some(o) = args.as_object_mut() {
                if let Some(Value::String(say)) = o.remove("say") {
                    if !say.trim().is_empty() && (is_change(&tool) || tool == "open_screen") {
                        said.push(say.trim().to_string());
                    }
                }
            }
            let result = if is_change(&tool) {
                let checked = match mark_mine(state, &tool, &mut args).await {
                    Ok(()) => propose(state, &tool, &args).await,
                    Err(e) => Err(e),
                };
                match checked {
                    Ok((title, needs)) => {
                        let id = state.proposals.add(&tool, args.clone(), &title, needs.clone());
                        cards.push(card(&id, &tool, &args, title.clone(), needs));
                        proposed = true;
                        format!("Shown to the owner as a card: \"{title}\". Nothing has changed yet; it runs only when they tap Do it.")
                    }
                    Err(e) => format!("Can't propose that: {e}"),
                }
            } else if tool == "open_screen" {
                let s = args["screen"].as_str().unwrap_or("").to_string();
                // The sign-in lives on the subscriptions card: only show it if that exists.
                let subs = s != "sign_in"
                    || crate::discover::list(state)
                        .await
                        .map(|l| l.to_string().contains("\"subscriptions\""))
                        .unwrap_or(false);
                if subs {
                    screens.push(s.clone());
                    format!("The {s} screen is shown to the owner in the chat.")
                } else {
                    "Nothing was shown: subscriptions are switched off on this install, so there is no sign-in. \
                     Tell the owner plainly: run the install again and answer yes to subscriptions (new installs have them on). \
                     Until then, offer an API provider instead."
                        .to_string()
                }
            } else {
                looked.push(tool.clone());
                look(state, &tool, &args).await.unwrap_or_else(|e| format!("Error: {e}"))
            };
            msgs.push(json!({"role": "tool", "tool_call_id": c["id"], "content": result}));
        }
        // A card with words already written: done. Without words, say it simply
        // (saves a slow extra round for subscription models).
        if proposed || !screens.is_empty() {
            let reply = if !text.is_empty() {
                text
            } else if !said.is_empty() {
                said.join("\n\n")
            } else if cards.len() == 1 {
                format!(
                    "{}. Tap **Do it** to go ahead.",
                    cards[0]["title"].as_str().unwrap_or("Here's the change")
                )
            } else if !cards.is_empty() {
                "Here's the plan. Tap **Do it** on each step, in order.".to_string()
            } else if screens.iter().any(|s| s == "sign_in") {
                "Here's the sign-in. Tap **Sign in** next to the one you want and follow the steps.".to_string()
            } else {
                "Here you go:".to_string()
            };
            return Ok(
                json!({"reply": reply, "cards": cards, "screens": screens, "looked": looked, "model": model, "hidden": hidden, "switched_from": switched}),
            );
        }
    }
    Ok(
        json!({"reply": "That took more steps than I'm allowed. Could you say it a bit more simply?", "cards": cards,
        "screens": screens, "looked": looked, "model": model, "hidden": hidden}),
    )
}

// ───────────────────────── doing it ─────────────────────────

/// Run a proposal the owner tapped. `secrets` come from the card's boxes;
/// `origin` is the dashboard's address (for apps outside Docker).
pub async fn run(state: &AppState, id: &str, secrets: &BTreeMap<String, String>, origin: Option<&str>) -> Result<Value, Fail> {
    let p = state
        .proposals
        .get(id)
        .ok_or((404, "That card has expired. Ask me again.".to_string()))?;
    let out = run_tool(state, &p.tool, &p.args, secrets, origin).await;
    match &out {
        Ok(v) => {
            if v["needs"].is_null() {
                state.proposals.done(id);
            }
            let _ = state
                .store
                .audit("helper.do", json!({"tool": p.tool, "ok": v["needs"].is_null()}))
                .await;
        }
        Err((_, e)) => {
            let _ = state
                .store
                .audit("helper.do", json!({"tool": p.tool, "ok": false, "error": e}))
                .await;
        }
    }
    out
}

fn secret<'a>(s: &'a BTreeMap<String, String>, k: &str) -> Option<&'a str> {
    s.get(k).map(|v| v.trim()).filter(|v| !v.is_empty())
}

async fn run_tool(
    state: &AppState,
    tool: &str,
    args: &Value,
    secrets: &BTreeMap<String, String>,
    origin: Option<&str>,
) -> Result<Value, Fail> {
    let a = |k: &str| args[k].as_str().map(str::trim).unwrap_or("").to_string();
    let list = |k: &str| -> Vec<String> {
        args[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str())
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    };
    let st = &state.store;
    let done = |text: String| Ok(json!({"text": text}));
    match tool {
        "add_found" => {
            let id = a("id");
            match discover::add(state, &id, secret(secrets, "key")).await {
                Ok(r) => {
                    let name = r["provider"].as_str().unwrap_or(&id).to_string();
                    let models = st
                        .providers()
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .find(|p| p.name == name)
                        .map(|p| p.models)
                        .unwrap_or_default();
                    let what = if r["updated"] == true { "Updated" } else { "Added" };
                    done(format!("{what} {name}: {} models ({}).", models.len(), short_list(&models, 6)))
                }
                Err((401, e)) => Ok(json!({"needs": [need("key", "Its key", &e, None, false)], "text": e})),
                Err(e) => Err(e),
            }
        }
        "add_provider" => {
            let p = a("preset");
            let (label, kind, base, needs_key) = match preset(&p) {
                Some(x) => (x.label.to_string(), x.kind, x.base.to_string(), x.key_page.is_some()),
                None => {
                    let kind = if a("format") == "anthropic" {
                        ApiKind::Anthropic
                    } else {
                        ApiKind::Openai
                    };
                    (a("base_url"), kind, a("base_url"), args["needs_key"].as_bool().unwrap_or(true))
                }
            };
            let key = secret(secrets, "api_key");
            if needs_key && key.is_none() {
                return Err(bad("Paste the key first."));
            }
            let probe = if p == "claude-plan" {
                json!({"ok": true, "models": CLAUDE_PLAN_MODELS})
            } else if p == "codex-plan" {
                json!({"ok": true, "models": CODEX_PLAN_MODELS})
            } else {
                admin::models_at(state, kind, &base, key).await
            };
            if probe["ok"] != true {
                if probe["status"] == 401 || probe["status"] == 403 {
                    return Err((
                        400,
                        format!("{label} didn't accept that key. Check you copied all of it, then try again."),
                    ));
                }
                let e = probe["error"].as_str().unwrap_or("it didn't answer");
                return Err((
                    400,
                    format!("{label} can't be reached right now ({}).", e.chars().take(160).collect::<String>()),
                ));
            }
            let models: Vec<String> = probe["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m.as_str().map(String::from))
                .collect();
            let name = if a("name").is_empty() {
                if p == "custom" {
                    "custom".into()
                } else {
                    p.clone()
                }
            } else {
                a("name")
            };
            admin::add_provider(
                state,
                NewProvider {
                    name: name.clone(),
                    kind,
                    base_url: base,
                    api_key: key.map(String::from),
                    models: models.clone(),
                    personal: false,
                },
            )
            .await
            .map_err(admin_fail)?;
            done(format!(
                "Added {label} as {name}, with {} models ({}).",
                models.len(),
                short_list(&models, 6)
            ))
        }
        "refresh_models" => {
            let name = a("provider");
            let p = st
                .providers()
                .await
                .map_err(|e| (500, e.to_string()))?
                .into_iter()
                .find(|x| x.name == name)
                .ok_or((404, format!("no provider named {name}")))?;
            let probe = admin::models_at(state, p.kind, &p.base_url, p.api_key.as_deref()).await;
            if probe["ok"] != true {
                return Err((502, format!("{name} {}", probe["error"].as_str().unwrap_or("didn't answer"))));
            }
            let models: Vec<String> = probe["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m.as_str().map(String::from))
                .collect();
            let new: Vec<String> = models.iter().filter(|m| !p.models.contains(m)).cloned().collect();
            st.update_provider(
                p.id,
                ProviderPatch {
                    models: Some(models.clone()),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| (500, e.to_string()))?;
            done(if new.is_empty() {
                format!("{name} has {} models; nothing new.", models.len())
            } else {
                format!("{name} now has {} models. New: {}.", models.len(), short_list(&new, 8))
            })
        }
        "connect_agent" => {
            let container = Some(a("container")).filter(|c| !c.is_empty());
            let req = connect::ConnectReq {
                kind: a("kind"),
                container,
                name: None,
                origin: origin.map(String::from),
            };
            let r = connect::connect(state, req).await?;
            let text = if r["configured"] == true {
                format!(
                    "{} is connected: Hydrai added itself to its settings{}.",
                    r["name"].as_str().unwrap_or(""),
                    if r["restarted"] == true { " and restarted it" } else { "" }
                )
            } else {
                format!(
                    "Made a key for {}. Paste the settings below into it.",
                    r["name"].as_str().unwrap_or("")
                )
            };
            Ok(json!({"text": text, "connect": r}))
        }
        "disconnect_agent" => {
            let r = connect::disconnect(state, &a("name")).await?;
            done(
                r["note"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| format!("Disconnected {}.", a("name"))),
            )
        }
        "add_outside_agent" => {
            let n = a("name");
            // Checked again: the card may be old by now.
            if st.resource("agent", &n).await.map_err(|e| (500, e.to_string()))?.is_some() {
                return Err(bad(format!("an agent named {n} already exists")));
            }
            let spec = outside_spec(args).map_err(bad)?;
            let c = a("container");
            if !c.is_empty() {
                connect::join(state, &c).await?;
            }
            let mut sec = BTreeMap::new();
            if let Some(v) = secret(secrets, "secret") {
                sec.insert(outside_secret(&a("kind")).0.to_string(), Some(v.to_string()));
            }
            let url = spec["url"].as_str().unwrap_or("").to_string();
            admin::save_resource(state, "agent", &n, spec, sec, true)
                .await
                .map_err(admin_fail)?;
            done(if answers(&url).await {
                format!("Added {n}. Try it: ask it something in the Playground, or from another agent.")
            } else {
                format!(
                    "Added {n}, but nothing answers at {url} yet. Turn on its own door first (ask me how), then try it in the Playground."
                )
            })
        }
        "add_tool_server" => {
            let (n, u) = (a("name"), a("url"));
            let mut sec = BTreeMap::new();
            if let Some(t) = secret(secrets, "token") {
                sec.insert("token".to_string(), Some(t.to_string()));
            } else if args["needs_token"] == true {
                return Err(bad("Paste the token first."));
            }
            admin::save_resource(state, "mcp", &n, json!({"url": u}), sec, true)
                .await
                .map_err(admin_fail)?;
            let r = st
                .resource("mcp", &n)
                .await
                .map_err(|e| (500, e.to_string()))?
                .ok_or((500, "it wasn't saved".to_string()))?;
            match mcp::server_tools(state, &r).await {
                Ok(t) => done(format!(
                    "Added {n}: {} tools ({}).",
                    t.len(),
                    short_list(
                        &t.iter().filter_map(|x| x["name"].as_str().map(String::from)).collect::<Vec<_>>(),
                        6
                    )
                )),
                Err(e) => {
                    // Don't keep a server that doesn't work: nothing half-done is left.
                    let _ = admin::remove_resource(state, "mcp", &n).await;
                    Err((502, format!("{n} didn't answer, so it wasn't added: {e}")))
                }
            }
        }
        "make_blend" => {
            let n = a("name");
            admin::save_resource(state, "blend", &n, blend_spec(args), BTreeMap::new(), true)
                .await
                .map_err(admin_fail)?;
            // The blend takes the name: drop a backup order with the same name so only one is listed.
            let replaced = matches!(state.store.route(&n).await, Ok(Some(_))) && state.store.delete_route(&n).await.is_ok();
            let extra = if replaced {
                " It replaces the backup order with that name."
            } else {
                ""
            };
            done(format!("Made the blend {n}. Use \"{n}\" as the model name.{extra}"))
        }
        "make_agent" => {
            admin::save_resource(state, "agent", &a("name"), agent_spec(args), BTreeMap::new(), true)
                .await
                .map_err(admin_fail)?;
            done(format!(
                "Made the agent {}. Try it in the Playground or watch it on Live.",
                a("name")
            ))
        }
        "set_backup_order" => {
            admin::save_route(state, &a("name"), list("models")).await.map_err(admin_fail)?;
            done(format!("\"{}\" now tries {} in turn.", a("name"), list("models").join(" → ")))
        }
        "add_channel" => {
            let t = a("type");
            let mut sec = BTreeMap::new();
            if t == "telegram" {
                let token = secret(secrets, "bot_token").ok_or(bad("Paste the bot token first."))?;
                sec.insert("bot_token".to_string(), Some(token.to_string()));
            }
            let v = admin::save_resource(state, "channel", &a("name"), channel_spec(args), sec, true)
                .await
                .map_err(admin_fail)?;
            let mut text = format!("Added the {t} channel {}.", a("name"));
            if let Some(note) = v["setup"].as_str() {
                text.push_str(&format!(" One thing left: {note}"));
            } else if t == "telegram" {
                text.push_str(" Send your bot a message in Telegram to try it.");
            } else {
                text.push_str(&format!(" Its page is /chat/{}.", a("name")));
            }
            done(text)
        }
        "make_key" => {
            let k: NewKey = serde_json::from_value(
                json!({"name": a("name"), "allowed_models": list("models"), "allowed_tools": ["*"], "personal": args["mine"] == true}),
            )
            .map_err(|e| (500, e.to_string()))?;
            let (secret, _) = admin::make_key(state, k).await.map_err(admin_fail)?;
            let base = origin.unwrap_or("http://localhost:7733").trim_end_matches('/');
            Ok(
                json!({"text": format!("Made the key {}. It's shown only once: copy it now.", a("name")),
                "key": {"key": secret, "models_url": format!("{base}/v1"), "mcp_url": format!("{base}/mcp")}}),
            )
        }
        "remove" => {
            let (w, n) = (a("what"), a("name"));
            match w.as_str() {
                "provider" => {
                    let p = st
                        .providers()
                        .await
                        .map_err(|e| (500, e.to_string()))?
                        .into_iter()
                        .find(|x| x.name == n)
                        .ok_or((404, format!("no provider {n}")))?;
                    st.delete_provider(p.id).await.map_err(|e| (500, e.to_string()))?;
                    let _ = st.audit("provider.delete", json!({"id": p.id, "by": "helper"})).await;
                }
                "backup_order" => {
                    st.delete_route(&n).await.map_err(|e| (500, e.to_string()))?;
                    let _ = st.audit("route.delete", json!({"name": n, "by": "helper"})).await;
                }
                "key" => {
                    let k = st
                        .keys()
                        .await
                        .map_err(|e| (500, e.to_string()))?
                        .into_iter()
                        .find(|k| k.name == n)
                        .ok_or((404, format!("no key {n}")))?;
                    st.delete_key(k.id).await.map_err(|e| (500, e.to_string()))?;
                    let _ = st.audit("key.delete", json!({"id": k.id, "by": "helper"})).await;
                }
                other => {
                    let k = resource_kind(other).ok_or(bad(format!("can't remove a {other}")))?;
                    admin::remove_resource(state, k, &n).await.map_err(admin_fail)?;
                }
            }
            done(format!("Removed the {} {n}.", w.replace('_', " ")))
        }
        _ => Err(bad(format!("unknown change {tool}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_keys_are_hidden() {
        let (t, h) = hide_secrets("my key is sk-abcdefghijklmnopqrstuvwx please add deepseek");
        assert!(h && t.contains("[hidden key]") && !t.contains("sk-abc"));
        let (t, h) = hide_secrets("token: 1234567890:AAbbCCddEEffGGhhIIjjKKllMMnnOOppQQr");
        assert!(h && !t.contains("AAbb"));
        let (t, h) = hide_secrets("add https://mcp.example.com/very/long/path/abcdefghijklmnopqrstuvwxyz0123456789");
        assert!(!h && t.contains("example.com"));
        let (_, h) = hide_secrets("connect matrix and add deepseek-chat as backup for subscriptions/codex:gpt-6.2-sol");
        assert!(!h);
    }

    #[test]
    fn changes_are_known_tools() {
        let names: Vec<String> = tools()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap().to_string())
            .collect();
        let says = |n: &str| is_change(n) || n == "open_screen";
        assert!(tools()
            .iter()
            .all(|t| says(t["function"]["name"].as_str().unwrap()) == t["function"]["parameters"]["properties"]["say"].is_object()));
        for c in CHANGES {
            assert!(names.iter().any(|n| n == c), "{c} has no tool");
        }
        assert!(!is_change("test_model") && is_change("remove"));
    }

    #[test]
    fn outside_agents_get_the_right_door() {
        let s = outside_spec(&json!({"kind": "hermes", "container": "h1", "role": "x"})).unwrap();
        assert_eq!(s["url"], "http://h1:8642/v1");
        assert_eq!(s["remote_model"], "hermes-agent");
        assert!(agents::validate(&s).is_ok());
        let s = outside_spec(&json!({"kind": "nanobot", "container": "m1"})).unwrap();
        assert_eq!(s["url"], "ws://m1:8765/");
        assert!(agents::validate(&s).is_ok());
        assert!(outside_spec(&json!({"kind": "openai", "container": "x"})).is_err());
        assert!(outside_spec(&json!({"kind": "hermes"})).is_err());
        let s = outside_spec(&json!({"kind": "hermes", "url": "file:///etc/passwd"})).unwrap();
        assert!(agents::validate(&s).is_err());
    }

    #[test]
    fn the_picture_shows_apps_and_projects() {
        assert!(apps_line(&json!({"url": ""})).contains("shut"));
        let t = apps_line(&json!({"url": "https://h.example", "asks": [{"app": "Claude", "code": "SECRET1"}],
            "apps": [{"name": "ChatGPT", "enabled": true, "allowed_agents": ["a", "b"], "can_wake": true, "listening": 0}]}));
        assert!(
            t.contains("https://h.example/mcp") && t.contains("may ask: a, b; no chat is listening"),
            "{t}"
        );
        assert!(t.contains("Claude waits") && !t.contains("SECRET1"));
        let t = apps_line(&json!({"url": "https://h.example", "apps": [{"name": "Claude", "allowed_agents": ["*"], "can_wake": false}]}));
        assert!(t.contains("agents can NOT ask it"), "{t}");
        assert!(projects_line(&json!({"on": false})).contains("not installed"));
        assert!(desks_line(0, &[]).contains("nobody yet"));
        assert_eq!(
            desks_line(2, &["Claude".into(), "researcher".into()]),
            "Work desks: 2 open. Can use desks: Claude, researcher.\n"
        );
        let t = projects_line(&json!({"on": true, "projects": [{"name": "shop"}], "changes": [{"state": "ready"}, {"state": "live"}]}));
        assert!(t.contains("shop") && t.contains("waiting for the owner: 1"), "{t}");
        // It explains approving, and has no tool for it.
        assert!(!tools().iter().any(|t| t["function"]["name"].as_str().unwrap().contains("approve")));
    }

    #[test]
    fn specs_from_arguments() {
        let s = channel_spec(&json!({"type": "telegram", "answer_with": "helper", "allowed_users": ["abu"]}));
        assert_eq!(s["helper"], true);
        assert_eq!(s["mode"], "polling");
        let s = channel_spec(&json!({"type": "webchat", "answer_with": "researcher", "agent": true}));
        assert_eq!(s["agent"], "researcher");
        let b = blend_spec(&json!({"mode": "relay", "heads": ["a/x", "b/y"], "junk": 1}));
        assert!(blends::validate(&b).is_ok() && b.get("junk").is_none());
        // A relay gets an AI refusal check by default: its last head judges.
        assert_eq!(b["refusal_judge"], "b/y");
        let b = blend_spec(&json!({"mode": "relay", "heads": ["a/x", "b/y"], "refusal_judge": "c/z"}));
        assert_eq!(b["refusal_judge"], "c/z");
    }
}
