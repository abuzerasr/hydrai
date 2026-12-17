//! Live limits: how much of each subscription is used (Claude, Codex), the
//! money left at pay-per-use providers, and venice-web's free counters.
//! Read at most every few minutes and kept in memory.

use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::app::AppState;
use crate::money::{billing, Billing};

const FRESH: Duration = Duration::from_secs(180);
static CACHE: LazyLock<Mutex<Option<(Instant, Value)>>> = LazyLock::new(|| Mutex::new(None));

fn read_json(path: &str) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Claude plan use, read with Claude Code's saved sign-in under `home`.
pub async fn claude_usage(http: &reqwest::Client, home: &str) -> Value {
    let Some(c) = read_json(&format!("{home}/.claude/.credentials.json")) else {
        return json!({"signed_in": false});
    };
    let o = &c["claudeAiOauth"];
    let Some(token) = o["accessToken"].as_str() else {
        return json!({"signed_in": false});
    };
    let r = http
        .get("https://api.anthropic.com/api/oauth/usage")
        .bearer_auth(token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("user-agent", "claude-cli")
        .send()
        .await;
    let d: Value = match r {
        Ok(r) if r.status().is_success() => r.json().await.unwrap_or_default(),
        Ok(r) => return json!({"signed_in": true, "error": format!("Claude answered {}", r.status().as_u16())}),
        Err(_) => return json!({"signed_in": true, "error": "Claude didn't answer"}),
    };
    let pct = |w: &Value| w["utilization_precise"].as_f64().or_else(|| w["utilization"].as_f64());
    let ex = &d["extra_usage"];
    json!({
        "signed_in": true,
        "plan": o["subscriptionType"].as_str().unwrap_or(""),
        "five_hour_pct": pct(&d["five_hour"]),
        "five_hour_resets": d["five_hour"]["resets_at"],
        "week_pct": pct(&d["seven_day"]),
        "week_resets": d["seven_day"]["resets_at"],
        "extra": if ex["is_enabled"] == true {
            json!({"used_usd": ex["used_credits"], "limit_usd": ex["monthly_limit"]})
        } else { Value::Null },
    })
}

/// ChatGPT (Codex) plan use, read with Codex's saved sign-in under `home`.
pub async fn codex_usage(http: &reqwest::Client, home: &str) -> Value {
    let Some(a) = read_json(&format!("{home}/.codex/auth.json")) else {
        return json!({"signed_in": false});
    };
    let t = &a["tokens"];
    let Some(token) = t["access_token"].as_str() else {
        return json!({"signed_in": false});
    };
    let r = http
        .get("https://chatgpt.com/backend-api/wham/usage")
        .bearer_auth(token)
        .header("chatgpt-account-id", t["account_id"].as_str().unwrap_or(""))
        .header("user-agent", "codex_cli_rs")
        .send()
        .await;
    let d: Value = match r {
        Ok(r) if r.status().is_success() => r.json().await.unwrap_or_default(),
        Ok(r) => return json!({"signed_in": true, "error": format!("ChatGPT answered {}", r.status().as_u16())}),
        Err(_) => return json!({"signed_in": true, "error": "ChatGPT didn't answer"}),
    };
    let rl = &d["rate_limit"];
    let when = |w: &Value| {
        w["reset_at"]
            .as_i64()
            .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
            .map(|t| t.to_rfc3339())
    };
    json!({
        "signed_in": true,
        "plan": d["plan_type"].as_str().unwrap_or(""),
        "five_hour_pct": rl["primary_window"]["used_percent"].as_f64(),
        "five_hour_resets": when(&rl["primary_window"]),
        "week_pct": rl["secondary_window"]["used_percent"].as_f64(),
        "week_resets": when(&rl["secondary_window"]),
        "limit_reached": rl["limit_reached"],
    })
}

/// Money left at one pay-per-use provider, when its API says.
async fn balance(http: &reqwest::Client, base: &str, key: &str) -> Option<Value> {
    let b = base.trim_end_matches('/');
    if b.contains("api.venice.ai") {
        let d: Value = http
            .get(format!("{b}/api_keys/rate_limits"))
            .bearer_auth(key)
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        let bal = &d["data"]["balances"];
        return Some(json!({"usd": bal["USD"].as_f64(), "diem": bal["DIEM"].as_f64()}));
    }
    if b.contains("api.deepseek.com") {
        let d: Value = http
            .get("https://api.deepseek.com/user/balance")
            .bearer_auth(key)
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        let usd = d["balance_infos"]
            .as_array()?
            .iter()
            .find(|i| i["currency"] == "USD")
            .and_then(|i| i["total_balance"].as_str()?.parse::<f64>().ok());
        return Some(json!({"usd": usd}));
    }
    if b.contains("openrouter.ai") {
        let d: Value = http
            .get("https://openrouter.ai/api/v1/credits")
            .bearer_auth(key)
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        let left = d["data"]["total_credits"].as_f64()? - d["data"]["total_usage"].as_f64().unwrap_or(0.0);
        return Some(json!({"usd": left}));
    }
    None
}

/// venice-web's free counters for today (chats, pictures left).
async fn web_limits(http: &reqwest::Client, base: &str) -> Option<Value> {
    let d: Value = http
        .get(format!("{}/web-limits", base.trim_end_matches('/')))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    let left = |k: &str| d[k]["remaining"].as_i64();
    Some(json!({"chats_left": left("chat"), "pictures_left": left("image")}))
}

async fn fetch(state: &AppState) -> Value {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap_or_default();
    // Plans: from the runner, which holds the sign-ins.
    let plans = match state.neighbours.runner.clone() {
        Some((url, token)) => match http.get(format!("{url}/usage")).bearer_auth(token).send().await {
            Ok(r) if r.status().is_success() => r.json::<Value>().await.unwrap_or_default(),
            _ => json!({}),
        },
        None => json!({}),
    };
    // Balances and free counters, all providers at once.
    let money = state.store.provider_money().await.unwrap_or_default();
    let providers = state.store.providers().await.unwrap_or_default();
    let jobs = providers.into_iter().filter(|p| p.enabled).map(|p| {
        let http = http.clone();
        let b = billing(&p, money.get(&p.name));
        async move {
            let v = match b {
                Billing::Paid => match p.api_key.as_deref() {
                    Some(k) => balance(&http, &p.base_url, k).await,
                    None => None,
                },
                Billing::Free if p.base_url.contains("venice-web") || p.base_url.contains(":3456") => web_limits(&http, &p.base_url).await,
                _ => None,
            };
            v.map(|mut v| {
                v["provider"] = json!(p.name);
                v["billing"] = json!(b);
                v
            })
        }
    });
    let balances: Vec<Value> = futures_util::future::join_all(jobs).await.into_iter().flatten().collect();
    json!({"plans": plans, "balances": balances, "fetched_at": chrono::Utc::now().to_rfc3339()})
}

/// Plans + balances, at most a few minutes old. `fresh` reads them again now.
pub async fn limits(state: &AppState, fresh: bool) -> Value {
    if !fresh {
        if let Some((at, v)) = CACHE.lock().unwrap().as_ref() {
            if at.elapsed() < FRESH {
                return v.clone();
            }
        }
    }
    let v = fetch(state).await;
    *CACHE.lock().unwrap() = Some((Instant::now(), v.clone()));
    v
}

/// Just the plans part (claude / codex → week_pct …), for budgets.
pub async fn cached_or_fetch(state: &AppState) -> Value {
    limits(state, false).await["plans"].clone()
}
