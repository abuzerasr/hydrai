//! Dashboard endpoints for Money & limits, and the alerts that go to Telegram.

use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::app::AppState;
use crate::error::AdminError;
use crate::money::{self, Budget};
use crate::store::ProviderMoney;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/money", get(summary))
        .route("/limits", get(limits))
        .route("/money/budgets", get(all_budgets))
        .route("/money/providers", get(provider_list))
        .route("/money/settings", get(get_settings).put(put_settings))
        .route("/money/alerts/test", post(test_alert))
        .route("/keys/{id}/budgets", put(put_budgets))
        .route("/providers/{id}/money", put(put_provider_money))
}

#[derive(Deserialize)]
struct Days {
    days: Option<i64>,
}

async fn summary(State(s): State<AppState>, Query(q): Query<Days>) -> Result<Json<Value>, AdminError> {
    Ok(Json(money::summary(&s, q.days.unwrap_or(30)).await?))
}

#[derive(Deserialize)]
struct Fresh {
    fresh: Option<bool>,
}

async fn limits(State(s): State<AppState>, Query(q): Query<Fresh>) -> Json<Value> {
    Json(crate::plans::limits(&s, q.fresh.unwrap_or(false)).await)
}

/// Every key with its budgets and how much of each is used.
async fn all_budgets(State(s): State<AppState>) -> Result<Json<Value>, AdminError> {
    let keys = s.store.keys().await?;
    let budgets = s.store.key_budgets().await?;
    let mut out = Vec::new();
    for k in keys {
        let list: Vec<Budget> = budgets
            .get(&k.id)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let used = money::budget_use(&s, k.id, &list).await?;
        out.push(json!({"key_id": k.id, "name": k.name, "personal": k.personal, "enabled": k.enabled, "budgets": used}));
    }
    Ok(Json(json!(out)))
}

/// Each provider: how it is paid for (set or guessed) and its own prices.
async fn provider_list(State(s): State<AppState>) -> Result<Json<Value>, AdminError> {
    let money = s.store.provider_money().await?;
    let out: Vec<Value> = s
        .store
        .providers()
        .await?
        .into_iter()
        .map(|p| {
            let m = money.get(&p.name);
            json!({
                "id": p.id, "name": p.name, "models": p.models,
                "billing": money::billing(&p, m),
                "billing_set": m.and_then(|m| m.billing.clone()),
                "prices": m.map(|m| m.prices.clone()).unwrap_or(json!({})),
            })
        })
        .collect();
    Ok(Json(json!(out)))
}

async fn put_budgets(State(s): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<Vec<Budget>>) -> Result<StatusCode, AdminError> {
    money::validate(&b).map_err(AdminError::bad)?;
    if !s.store.set_key_budgets(id, json!(b)).await? {
        return Err(AdminError::not_found());
    }
    money::reset_cache();
    s.store.audit("key.budgets", json!({"id": id, "budgets": b})).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn put_provider_money(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(m): Json<ProviderMoney>,
) -> Result<StatusCode, AdminError> {
    if m.billing.as_deref().is_some_and(|b| !matches!(b, "paid" | "plan" | "free")) {
        return Err(AdminError::bad("billing is paid, plan or free"));
    }
    if let Some(o) = m.prices.as_object() {
        for (model, p) in o {
            let ok = |k: &str| p.get(k).map_or(true, |v| v.as_f64().is_some_and(|x| (0.0..10_000.0).contains(&x)));
            if p["input"].as_f64().is_none() || !ok("output") || !ok("cached") {
                return Err(AdminError::bad(format!(
                    "{model}: give input (and output, cached) in dollars per million tokens"
                )));
            }
        }
    } else if !m.prices.is_null() {
        return Err(AdminError::bad("prices: one entry per model"));
    }
    if !s.store.set_provider_money(id, m.clone()).await? {
        return Err(AdminError::not_found());
    }
    money::reset_cache();
    s.store
        .audit("provider.money", json!({"id": id, "billing": m.billing, "prices": m.prices}))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ───────────────────────── Settings & alerts ─────────────────────────

fn default_alerts() -> Value {
    json!({"enabled": true, "plan_pct": 80, "balance_usd": 5, "budget_pct": 80})
}

async fn alerts_config(s: &AppState) -> Value {
    let mut a = default_alerts();
    if let Some(Value::Object(o)) = s.store.setting("alerts").await.ok().flatten() {
        for (k, v) in o {
            a[k] = v;
        }
    }
    a
}

async fn get_settings(State(s): State<AppState>) -> Result<Json<Value>, AdminError> {
    let free = s.store.setting("money.free_model").await?;
    let chat = s.store.setting("alerts.chat_id").await?;
    let token = s.store.secret_setting("alerts.bot_token").await?;
    let recent = s.store.setting("alerts.recent").await?.unwrap_or(json!([]));
    let auto_free = money::free_target(&s, &s.store.provider_money().await?)
        .await
        .map(|t| format!("{}/{}", t.provider.name, t.model));
    Ok(Json(json!({
        "free_model": free,
        "free_model_now": auto_free,
        "alerts": alerts_config(&s).await,
        "telegram": {"connected": token.is_some() && chat.is_some(), "chat_id": chat},
        "recent_alerts": recent,
    })))
}

#[derive(Deserialize)]
struct SettingsPatch {
    #[serde(default)]
    free_model: Option<Value>,
    #[serde(default)]
    alerts: Option<Value>,
    #[serde(default)]
    telegram: Option<TelegramPatch>,
}

#[derive(Deserialize)]
struct TelegramPatch {
    bot_token: Option<String>,
    chat_id: Option<Value>,
    #[serde(default)]
    remove: bool,
}

async fn put_settings(State(s): State<AppState>, Json(p): Json<SettingsPatch>) -> Result<StatusCode, AdminError> {
    if let Some(f) = p.free_model {
        match f.as_str() {
            Some(spec) if spec.contains('/') => s.store.put_setting("money.free_model", json!(spec)).await?,
            Some("") | None => s.store.put_setting("money.free_model", Value::Null).await?,
            Some(_) => return Err(AdminError::bad("pick the free model as provider/model")),
        }
    }
    if let Some(Value::Object(o)) = p.alerts {
        let mut a = alerts_config(&s).await;
        for (k, v) in o {
            match k.as_str() {
                "enabled" if v.is_boolean() => a[k] = v,
                "plan_pct" | "budget_pct" if v.as_f64().is_some_and(|x| (1.0..=100.0).contains(&x)) => a[k] = v,
                "balance_usd" if v.as_f64().is_some_and(|x| x >= 0.0) => a[k] = v,
                _ => return Err(AdminError::bad(format!("alerts: {k} has a wrong value"))),
            }
        }
        s.store.put_setting("alerts", a).await?;
    }
    if let Some(t) = p.telegram {
        if t.remove {
            s.store.put_secret_setting("alerts.bot_token", None).await?;
            s.store.put_setting("alerts.chat_id", Value::Null).await?;
        } else {
            if let Some(tok) = t.bot_token.filter(|t| !t.trim().is_empty()) {
                if !tok.contains(':') || tok.len() > 200 {
                    return Err(AdminError::bad("that doesn't look like a Telegram bot token (from @BotFather)"));
                }
                s.store.put_secret_setting("alerts.bot_token", Some(tok.trim())).await?;
            }
            if let Some(c) = t.chat_id {
                let id = c.as_i64().or_else(|| c.as_str().and_then(|x| x.trim().parse().ok()));
                let Some(id) = id else {
                    return Err(AdminError::bad("chat id is a number"));
                };
                s.store.put_setting("alerts.chat_id", json!(id)).await?;
            }
        }
    }
    s.store.audit("money.settings", json!({})).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Send `text` to the owner's Telegram, when alerts are connected.
async fn telegram(s: &AppState, text: &str) -> Result<(), String> {
    let token = s
        .store
        .secret_setting("alerts.bot_token")
        .await
        .ok()
        .flatten()
        .ok_or("Telegram isn't connected")?;
    let chat = s
        .store
        .setting("alerts.chat_id")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_i64())
        .ok_or("no chat id")?;
    let r = s
        .http
        .post(format!("https://api.telegram.org/bot{token}/sendMessage"))
        .json(&json!({"chat_id": chat, "text": text, "disable_web_page_preview": true}))
        .send()
        .await
        .map_err(|_| "Telegram didn't answer".to_string())?;
    if r.status().is_success() {
        Ok(())
    } else {
        let v: Value = r.json().await.unwrap_or_default();
        Err(format!("Telegram said: {}", v["description"].as_str().unwrap_or("error")))
    }
}

async fn test_alert(State(s): State<AppState>) -> Result<Json<Value>, AdminError> {
    telegram(
        &s,
        "✅ Hydrai alerts work. You'll hear from me when a plan, balance or budget runs low.",
    )
    .await
    .map_err(AdminError::bad)?;
    Ok(Json(json!({"sent": true})))
}

fn until(iso: Option<&str>) -> String {
    let Some(t) = iso.and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()) else {
        return String::new();
    };
    let s = (t.timestamp() - chrono::Utc::now().timestamp()).max(0);
    if s >= 86_400 {
        format!(" · resets in {}d {}h", s / 86_400, s % 86_400 / 3600)
    } else {
        format!(" · resets in {}h {}m", s / 3600, s % 3600 / 60)
    }
}

fn plan_label(name: &str) -> String {
    match name {
        "claude" => "Claude".into(),
        "codex" => "ChatGPT (Codex)".into(),
        n => n.to_string(),
    }
}

/// What deserves an alert right now: (id that says "already told", text).
async fn findings(s: &AppState) -> Vec<(String, String)> {
    let cfg = alerts_config(s).await;
    if cfg["enabled"] == false {
        return vec![];
    }
    let plan_pct = cfg["plan_pct"].as_f64().unwrap_or(80.0);
    let bal_min = cfg["balance_usd"].as_f64().unwrap_or(5.0);
    let bud_pct = cfg["budget_pct"].as_f64().unwrap_or(80.0) / 100.0;
    let day = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mut out = Vec::new();

    let lim = crate::plans::limits(s, true).await;
    if let Some(plans) = lim["plans"].as_object() {
        for (name, p) in plans {
            for (win, label) in [("week", "weekly"), ("five_hour", "5-hour")] {
                let Some(pct) = p[format!("{win}_pct")].as_f64() else { continue };
                if pct >= plan_pct {
                    let resets = p[format!("{win}_resets")].as_str();
                    out.push((
                        format!("plan:{name}:{win}:{}", resets.unwrap_or(&day)),
                        format!("⚠️ {} {label} limit at {pct:.0}%{}", plan_label(name), until(resets)),
                    ));
                }
            }
        }
    }
    for b in lim["balances"].as_array().into_iter().flatten() {
        if let Some(usd) = b["usd"].as_f64().filter(|u| *u < bal_min) {
            let prov = b["provider"].as_str().unwrap_or("?");
            out.push((format!("bal:{prov}:{day}"), format!("💸 {prov}: only ${usd:.2} left")));
        }
    }
    let keys = s.store.keys().await.unwrap_or_default();
    let all = s.store.key_budgets().await.unwrap_or_default();
    for k in keys {
        let list: Vec<Budget> = all
            .get(&k.id)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        for (i, u) in money::budget_use(s, k.id, &list).await.unwrap_or_default().iter().enumerate() {
            let what = match (u.budget.usd, u.budget.pct) {
                (Some(d), _) => format!("${d:.2}/{}", u.budget.period),
                (None, Some(p)) => format!("{p}% of the plan per {}", u.budget.period),
                _ => continue,
            };
            let when = if u.budget.period == "month" {
                day[..7].to_string()
            } else {
                day.clone()
            };
            if u.reached {
                let then = if u.budget.on_limit == "free" {
                    "switched to the free model"
                } else {
                    "stopped"
                };
                out.push((
                    format!("budhit:{}:{i}:{when}", k.id),
                    format!("🛑 {} reached its {what} budget: {then}", k.name),
                ));
            } else if u.fraction >= bud_pct {
                out.push((
                    format!("bud:{}:{i}:{when}", k.id),
                    format!("⚠️ {} used {:.0}% of its {what} budget", k.name, u.fraction * 100.0),
                ));
            }
        }
    }
    out
}

/// Every 10 minutes: look for low plans, balances and budgets; tell the owner once each.
pub async fn alert_loop(state: AppState) {
    let mut tick = tokio::time::interval(Duration::from_secs(600));
    loop {
        tick.tick().await;
        let found = findings(&state).await;
        if found.is_empty() {
            continue;
        }
        let mut sent = state.store.setting("alerts.sent").await.ok().flatten().unwrap_or(json!({}));
        let mut recent = state.store.setting("alerts.recent").await.ok().flatten().unwrap_or(json!([]));
        let now = chrono::Utc::now();
        let mut changed = false;
        for (id, text) in found {
            if sent.get(&id).is_some() {
                continue;
            }
            let _ = telegram(&state, &text).await;
            sent[&id] = json!(now.to_rfc3339());
            if let Some(a) = recent.as_array_mut() {
                a.insert(0, json!({"ts": now.to_rfc3339(), "text": text}));
                a.truncate(20);
            }
            changed = true;
        }
        if changed {
            // Forget ids older than 9 days so the list stays small.
            if let Some(o) = sent.as_object_mut() {
                o.retain(|_, v| {
                    v.as_str()
                        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                        .is_some_and(|t| now.signed_duration_since(t).num_days() < 9)
                });
            }
            let _ = state.store.put_setting("alerts.sent", sent).await;
            let _ = state.store.put_setting("alerts.recent", recent).await;
        }
    }
}
