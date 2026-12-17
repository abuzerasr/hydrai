//! Money & limits: what each request cost, who spent it, and budgets per key.
//!
//! Costs are worked out from the request log (tokens × price), so history
//! gets a price too and nothing extra is written per request.
//! Three kinds of provider:
//! - paid: an API key billed per token (real money);
//! - plan: a subscription (Claude Max, ChatGPT Plus): no bill per token, so
//!   the cost shown is what the same tokens would cost on the API;
//! - free: costs nothing (venice-web, local models).

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::app::AppState;
use crate::model::{ApiKey, Provider};
use crate::proxy::Target;
use crate::store::{ProviderMoney, SpendRow};

// ───────────────────────── Prices ─────────────────────────

/// US dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    /// Input read from the prompt cache.
    pub cached: f64,
    /// Not an official list price: the closest one known. Shown as "≈".
    pub estimate: bool,
}

const fn p(input: f64, output: f64, cached: f64) -> Price {
    Price {
        input,
        output,
        cached,
        estimate: false,
    }
}
const fn est(input: f64, output: f64, cached: f64) -> Price {
    Price {
        input,
        output,
        cached,
        estimate: true,
    }
}

/// Built-in list prices. First match wins, so specific names come first.
/// Anthropic: official API prices (2026-11). OpenAI GPT-6, DeepSeek, Gemini 4:
/// estimates (edit them per provider in the dashboard).
const PRICES: &[(&str, Price)] = &[
    ("fable-5-2", p(8.0, 40.0, 0.20)),
    ("mythos-5-2", p(8.0, 40.0, 0.20)),
    ("fable-5", p(10.0, 50.0, 1.0)),
    ("mythos-5", p(10.0, 50.0, 1.0)),
    ("opus-5-5", p(4.0, 20.0, 0.20)),
    ("opus-5", p(5.0, 25.0, 0.50)),
    ("opus-4", p(5.0, 25.0, 0.50)),
    ("opus", p(4.0, 20.0, 0.20)),
    ("sonnet-5-5", p(2.0, 10.0, 0.10)),
    ("sonnet-5", p(2.0, 10.0, 0.20)),
    ("sonnet-4", p(3.0, 15.0, 0.30)),
    ("sonnet", p(2.0, 10.0, 0.10)),
    ("haiku-5-5", p(0.10, 0.50, 0.01)),
    ("haiku-4", p(1.0, 5.0, 0.10)),
    ("haiku", p(0.10, 0.50, 0.01)),
    ("gpt-5.4-mini", p(0.75, 4.50, 0.075)),
    ("gpt-5.4", p(2.50, 15.0, 0.25)),
    ("gpt-5.5", p(5.0, 30.0, 0.50)),
    ("mini", est(0.75, 4.50, 0.075)),
    ("luna", est(0.75, 4.50, 0.075)),
    ("gpt-", est(5.0, 30.0, 0.50)),
    ("codex", est(5.0, 30.0, 0.50)),
    ("deepseek", est(0.28, 0.42, 0.028)),
    ("gemini-4-neon", est(3.0, 15.0, 0.30)),
];

/// The model name as prices know it: runner names (`claude:opus`) mapped,
/// provider prefixes dropped.
fn price_name(model: &str) -> String {
    let m = model.to_ascii_lowercase();
    let m = m.rsplit('/').next().unwrap_or(&m).to_string();
    match m.as_str() {
        "claude" | "claude-code" => "claude-opus-5-5".into(),
        _ => match m.split_once(':') {
            Some(("claude" | "claude-code", rest)) => format!("claude-{rest}"),
            Some(("codex", rest)) if !rest.is_empty() => rest.to_string(),
            Some(("codex", _)) => "codex".into(),
            Some(("gemini", rest)) if !rest.is_empty() => rest.to_string(),
            _ => m,
        },
    }
}

/// Price of `model` on `provider`: the provider's own override (by model, or
/// `*` for all its models) first, then the built-in list.
pub fn price(model: &str, overrides: &Value) -> Option<Price> {
    let custom = |v: &Value| -> Option<Price> {
        let input = v["input"].as_f64()?;
        let output = v["output"].as_f64().unwrap_or(input);
        Some(Price {
            input,
            output,
            cached: v["cached"].as_f64().unwrap_or(input),
            estimate: false,
        })
    };
    if let Some(c) = overrides
        .get(model)
        .and_then(custom)
        .or_else(|| overrides.get("*").and_then(custom))
    {
        return Some(c);
    }
    let name = price_name(model);
    PRICES.iter().find(|(k, _)| name.contains(k)).map(|(_, p)| *p)
}

/// Dollars for these tokens. `input` includes `cached`.
pub fn cost(p: &Price, input: i64, output: i64, cached: i64) -> f64 {
    let cached = cached.clamp(0, input.max(0));
    ((input - cached) as f64 * p.input + cached as f64 * p.cached + output as f64 * p.output) / 1_000_000.0
}

// ───────────────────────── Billing ─────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Billing {
    Paid,
    Plan,
    Free,
}

impl Billing {
    fn parse(s: &str) -> Option<Billing> {
        match s {
            "paid" => Some(Billing::Paid),
            "plan" => Some(Billing::Plan),
            "free" => Some(Billing::Free),
            _ => None,
        }
    }
}

/// How a provider is paid for: the owner's choice, else worked out.
pub fn billing(p: &Provider, m: Option<&ProviderMoney>) -> Billing {
    if let Some(b) = m.and_then(|m| m.billing.as_deref()).and_then(Billing::parse) {
        return b;
    }
    if p.personal || crate::proxy::is_pass_through(p) || crate::responses::is_codex_plan(p) {
        return Billing::Plan;
    }
    let u = p.base_url.to_ascii_lowercase();
    let local = [
        "venice-web",
        ":3456",
        "localhost",
        "127.0.0.1",
        "host.docker.internal",
        "ollama",
        ":11434",
        ":1234",
    ];
    if local.iter().any(|h| u.contains(h)) {
        return Billing::Free;
    }
    Billing::Paid
}

/// Which subscription a plan request uses up: "claude", "codex", "gemini".
pub fn plan_family(provider: &str, model: &str) -> String {
    let m = model.to_ascii_lowercase();
    if ["claude", "opus", "sonnet", "haiku", "fable", "mythos"]
        .iter()
        .any(|k| m.contains(k))
    {
        "claude".into()
    } else if ["gpt", "codex", "o3", "o4"].iter().any(|k| m.contains(k)) {
        "codex".into()
    } else if m.contains("gemini") {
        "gemini".into()
    } else {
        provider.to_string()
    }
}

/// Everything needed to price log rows, loaded once per question.
pub struct Book {
    providers: HashMap<String, (Billing, Value)>,
}

impl Book {
    pub async fn load(state: &AppState) -> anyhow::Result<Book> {
        let money = state.store.provider_money().await?;
        let providers = state
            .store
            .providers()
            .await?
            .iter()
            .map(|p| {
                let m = money.get(&p.name);
                (p.name.clone(), (billing(p, m), m.map(|m| m.prices.clone()).unwrap_or(json!({}))))
            })
            .collect();
        Ok(Book { providers })
    }

    pub fn billing(&self, provider: Option<&str>) -> Billing {
        // A provider not stored (since deleted): the sign-in pass-throughs
        // (claude-plan, codex-plan) use a subscription; others were paid for.
        match provider.and_then(|p| {
            self.providers
                .get(p)
                .map(|(b, _)| *b)
                .or(p.ends_with("-plan").then_some(Billing::Plan))
        }) {
            Some(b) => b,
            None => Billing::Paid,
        }
    }

    /// (billing, dollars or `None` when no price is known, the price used).
    pub fn price_row(&self, r: &SpendRow) -> (Billing, Option<f64>, Option<Price>) {
        let b = self.billing(r.provider.as_deref());
        if b == Billing::Free {
            return (b, Some(0.0), None);
        }
        let none = json!({});
        let over = r
            .provider
            .as_deref()
            .and_then(|p| self.providers.get(p))
            .map(|(_, v)| v)
            .unwrap_or(&none);
        let pr = price(&r.model, over);
        (b, pr.map(|p| cost(&p, r.input, r.output, r.cached)), pr)
    }
}

// ───────────────────────── Summary ─────────────────────────

fn start_of_day(now: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0).unwrap()
}
fn start_of_month(now: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0).unwrap()
}

#[derive(Default, Serialize, Clone)]
struct Sum {
    paid_usd: f64,
    plan_usd: f64,
    requests: i64,
    free_requests: i64,
    input: i64,
    output: i64,
    cached: i64,
}

impl Sum {
    fn add(&mut self, r: &SpendRow, b: Billing, usd: Option<f64>) {
        match b {
            Billing::Paid => self.paid_usd += usd.unwrap_or(0.0),
            Billing::Plan => self.plan_usd += usd.unwrap_or(0.0),
            Billing::Free => self.free_requests += r.requests,
        }
        self.requests += r.requests;
        self.input += r.input;
        self.output += r.output;
        self.cached += r.cached;
    }
}

/// The Money page: totals for today / 7 days / this month, a day chart, and
/// breakdowns by key, provider and model over `days`.
pub async fn summary(state: &AppState, days: i64) -> anyhow::Result<Value> {
    let now = Utc::now();
    let days = days.clamp(1, 366);
    let since = (now - chrono::Duration::days(days - 1)).min(start_of_month(now));
    let since = start_of_day(since);
    let rows = state.store.spend_rows(since, None).await?;
    let book = Book::load(state).await?;
    let keys: HashMap<Uuid, String> = state.store.keys().await?.into_iter().map(|k| (k.id, k.name)).collect();

    let today = now.format("%Y-%m-%d").to_string();
    let week_from = (now - chrono::Duration::days(6)).format("%Y-%m-%d").to_string();
    let month_from = start_of_month(now).format("%Y-%m-%d").to_string();
    let range_from = (now - chrono::Duration::days(days - 1)).format("%Y-%m-%d").to_string();

    let (mut t_day, mut t_week, mut t_month, mut t_range) = (Sum::default(), Sum::default(), Sum::default(), Sum::default());
    let mut by_day: std::collections::BTreeMap<String, Sum> = Default::default();
    let mut by_key: HashMap<String, (Option<Uuid>, Sum)> = HashMap::new();
    let mut by_provider: HashMap<String, (Billing, Sum)> = HashMap::new();
    let mut by_model: HashMap<(String, String), (Billing, Option<Price>, Sum)> = HashMap::new();
    let mut by_plan: HashMap<String, Sum> = HashMap::new();
    let mut unpriced: HashSet<String> = HashSet::new();

    for r in &rows {
        let (b, usd, pr) = book.price_row(r);
        if usd.is_none() {
            unpriced.insert(r.model.clone());
        }
        if r.day == today {
            t_day.add(r, b, usd);
        }
        if r.day >= week_from {
            t_week.add(r, b, usd);
        }
        if r.day >= month_from {
            t_month.add(r, b, usd);
        }
        if r.day < range_from {
            continue;
        }
        t_range.add(r, b, usd);
        by_day.entry(r.day.clone()).or_default().add(r, b, usd);
        let who = match (r.key_id.and_then(|k| keys.get(&k)), &r.source) {
            (Some(n), _) => n.clone(),
            (None, Some(s)) => s.clone(),
            (None, None) => "(deleted key)".into(),
        };
        by_key.entry(who).or_insert((r.key_id, Sum::default())).1.add(r, b, usd);
        let prov = r.provider.clone().unwrap_or_else(|| "(none)".into());
        by_provider.entry(prov.clone()).or_insert((b, Sum::default())).1.add(r, b, usd);
        by_model
            .entry((prov.clone(), r.model.clone()))
            .or_insert((b, pr, Sum::default()))
            .2
            .add(r, b, usd);
        if b == Billing::Plan {
            by_plan.entry(plan_family(&prov, &r.model)).or_default().add(r, b, usd);
        }
    }

    let sort = |v: &mut Vec<Value>| {
        v.sort_by(|a, b| {
            let w = |x: &Value| x["paid_usd"].as_f64().unwrap_or(0.0) + x["plan_usd"].as_f64().unwrap_or(0.0);
            w(b).partial_cmp(&w(a))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b["requests"].as_i64().cmp(&a["requests"].as_i64()))
        })
    };
    let mut keys_out: Vec<Value> = by_key
        .into_iter()
        .map(|(name, (id, s))| {
            let mut v = serde_json::to_value(s).unwrap();
            v["name"] = json!(name);
            v["key_id"] = json!(id);
            v
        })
        .collect();
    sort(&mut keys_out);
    let mut prov_out: Vec<Value> = by_provider
        .into_iter()
        .map(|(name, (b, s))| {
            let mut v = serde_json::to_value(s).unwrap();
            v["provider"] = json!(name);
            v["billing"] = json!(b);
            v
        })
        .collect();
    sort(&mut prov_out);
    let mut model_out: Vec<Value> = by_model
        .into_iter()
        .map(|((prov, model), (b, pr, s))| {
            let mut v = serde_json::to_value(s).unwrap();
            v["provider"] = json!(prov);
            v["model"] = json!(model);
            v["billing"] = json!(b);
            v["price"] = json!(pr);
            v
        })
        .collect();
    sort(&mut model_out);
    let plans_out: Value = by_plan
        .into_iter()
        .map(|(k, s)| (k, serde_json::to_value(s).unwrap()))
        .collect::<serde_json::Map<_, _>>()
        .into();
    let mut unpriced: Vec<String> = unpriced.into_iter().collect();
    unpriced.sort();

    Ok(json!({
        "days": days,
        "today": t_day,
        "week": t_week,
        "month": t_month,
        "range": t_range,
        "by_day": by_day.into_iter().map(|(d, s)| { let mut v = serde_json::to_value(s).unwrap(); v["day"] = json!(d); v }).collect::<Vec<_>>(),
        "by_key": keys_out,
        "by_provider": prov_out,
        "by_model": model_out,
        "by_plan": plans_out,
        "unpriced": unpriced,
    }))
}

// ───────────────────────── Budgets ─────────────────────────

/// One limit on a key. `scope`: "all" (everything not free), "paid", "plan",
/// "plan:claude" / "plan:codex" / …, or "provider:<name>".
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Budget {
    pub scope: String,
    /// "day" (since 00:00 UTC), "week" (last 7 days) or "month" (this calendar month).
    pub period: String,
    /// Dollars (for plans: what the tokens would cost on the API).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd: Option<f64>,
    /// Share of the plan's weekly limit this key may use (plan scopes only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pct: Option<f64>,
    /// "stop" (refuse) or "free" (send it to a free model instead).
    #[serde(default = "stop")]
    pub on_limit: String,
}

fn stop() -> String {
    "stop".into()
}

/// Checks budgets before they are saved; plain words for the dashboard.
pub fn validate(budgets: &[Budget]) -> Result<(), String> {
    for b in budgets {
        let scope_ok = matches!(b.scope.as_str(), "all" | "paid" | "plan")
            || b.scope.strip_prefix("plan:").is_some_and(|f| !f.is_empty())
            || b.scope.strip_prefix("provider:").is_some_and(|f| !f.is_empty());
        if !scope_ok {
            return Err(format!("unknown budget scope \"{}\"", b.scope));
        }
        if !matches!(b.period.as_str(), "day" | "week" | "month") {
            return Err("a budget's period is day, week or month".into());
        }
        if b.usd.is_none() && b.pct.is_none() {
            return Err("a budget needs dollars or a percentage".into());
        }
        if b.usd.is_some_and(|u| u.is_nan() || u < 0.0) || b.pct.is_some_and(|p| !(0.0..=100.0).contains(&p)) {
            return Err("dollars must be 0 or more; percentages 0–100".into());
        }
        if b.pct.is_some() && !b.scope.starts_with("plan:") {
            return Err("a percentage limit needs one plan (Claude, Codex…)".into());
        }
        if !matches!(b.on_limit.as_str(), "stop" | "free") {
            return Err("at the limit Hydrai can stop, or switch to a free model".into());
        }
    }
    Ok(())
}

fn scope_matches(scope: &str, b: Billing, family: &str, provider: &str) -> bool {
    match scope {
        "all" => b != Billing::Free,
        "paid" => b == Billing::Paid,
        "plan" => b == Billing::Plan,
        s => match (s.strip_prefix("plan:"), s.strip_prefix("provider:")) {
            (Some(f), _) => b == Billing::Plan && f == family,
            (_, Some(p)) => p == provider,
            _ => false,
        },
    }
}

fn period_start(period: &str, now: DateTime<Utc>) -> DateTime<Utc> {
    match period {
        "day" => start_of_day(now),
        "month" => start_of_month(now),
        _ => now - chrono::Duration::days(7),
    }
}

/// How far one budget is used: dollars spent, and the share of the plan's week.
#[derive(Clone, Debug, Serialize)]
pub struct BudgetUse {
    #[serde(flatten)]
    pub budget: Budget,
    pub spent_usd: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_pct: Option<f64>,
    /// 0–1+ of whichever limit is closest.
    pub fraction: f64,
    pub reached: bool,
}

fn budgets_of(raw: Option<&Value>) -> Vec<Budget> {
    raw.and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
}

/// Budgets of one key with how much of each is used.
pub async fn budget_use(state: &AppState, key_id: Uuid, budgets: &[Budget]) -> anyhow::Result<Vec<BudgetUse>> {
    if budgets.is_empty() {
        return Ok(vec![]);
    }
    let now = Utc::now();
    let earliest = budgets.iter().map(|b| period_start(&b.period, now)).min().unwrap_or(now);
    let earliest = earliest.min(now - chrono::Duration::days(7));
    let mine = state.store.spend_rows(start_of_day(earliest), Some(key_id)).await?;
    let book = Book::load(state).await?;
    // For "% of the plan": everyone's plan use this week, and the plan's own %.
    let needs_pct = budgets.iter().any(|b| b.pct.is_some());
    let (all_week, plans) = if needs_pct {
        let all = state.store.spend_rows(start_of_day(now - chrono::Duration::days(7)), None).await?;
        (all, crate::plans::cached_or_fetch(state).await)
    } else {
        (vec![], json!({}))
    };
    let week_from = (now - chrono::Duration::days(7)).format("%Y-%m-%d").to_string();

    let mut out = Vec::new();
    for b in budgets {
        let from = period_start(&b.period, now).format("%Y-%m-%d").to_string();
        let sum_rows = |rows: &[SpendRow], from: &str| -> f64 {
            rows.iter()
                .filter(|r| r.day.as_str() >= from)
                .filter_map(|r| {
                    let (bill, usd, _) = book.price_row(r);
                    let prov = r.provider.as_deref().unwrap_or("");
                    scope_matches(&b.scope, bill, &plan_family(prov, &r.model), prov).then_some(usd.unwrap_or(0.0))
                })
                .sum()
        };
        let spent = sum_rows(&mine, &from);
        let mut used_pct = None;
        if let (Some(_), Some(family)) = (b.pct, b.scope.strip_prefix("plan:")) {
            let account = plans[family]["week_pct"].as_f64();
            let total = sum_rows(&all_week, &week_from);
            let me = sum_rows(&mine, &week_from);
            if let Some(acc) = account {
                used_pct = Some(if total > 0.0 { me / total * acc } else { 0.0 });
            }
        }
        let f_usd = b.usd.map(|u| if u > 0.0 { spent / u } else { f64::INFINITY });
        let f_pct = match (b.pct, used_pct) {
            (Some(p), Some(u)) => Some(if p > 0.0 { u / p } else { f64::INFINITY }),
            _ => None,
        };
        let fraction = f_usd.into_iter().chain(f_pct).fold(0.0_f64, f64::max);
        out.push(BudgetUse {
            budget: b.clone(),
            spent_usd: spent,
            used_pct,
            fraction,
            reached: fraction >= 1.0,
        });
    }
    Ok(out)
}

/// What budgets allow for one request: targets to skip (with the reason) and
/// a free target to use instead when a budget says so.
#[derive(Default, Debug)]
pub struct Gate {
    pub blocked: HashMap<usize, String>,
    pub fallback: Option<Target>,
}

struct Cached {
    at: Instant,
    budgets: HashMap<Uuid, Value>,
}

static BUDGETS: LazyLock<Mutex<Option<Cached>>> = LazyLock::new(|| Mutex::new(None));
type UseCache = HashMap<Uuid, (Instant, Vec<BudgetUse>)>;
static USE: LazyLock<Mutex<UseCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));
const FRESH: Duration = Duration::from_secs(15);

/// Forget cached budgets (after the owner changed them).
pub fn reset_cache() {
    *BUDGETS.lock().unwrap() = None;
    USE.lock().unwrap().clear();
}

async fn key_budgets(state: &AppState, key: Uuid) -> Vec<Budget> {
    {
        let g = BUDGETS.lock().unwrap();
        if let Some(c) = g.as_ref().filter(|c| c.at.elapsed() < FRESH) {
            return budgets_of(c.budgets.get(&key));
        }
    }
    let all = state.store.key_budgets().await.unwrap_or_default();
    let mine = budgets_of(all.get(&key));
    *BUDGETS.lock().unwrap() = Some(Cached {
        at: Instant::now(),
        budgets: all,
    });
    mine
}

async fn key_use(state: &AppState, key: Uuid, budgets: &[Budget]) -> Vec<BudgetUse> {
    if let Some((at, u)) = USE.lock().unwrap().get(&key) {
        if at.elapsed() < FRESH {
            return u.clone();
        }
    }
    let u = budget_use(state, key, budgets).await.unwrap_or_default();
    USE.lock().unwrap().insert(key, (Instant::now(), u.clone()));
    u
}

/// Check `targets` against the key's budgets. Fast when a key has none.
pub async fn gate(state: &AppState, key: &ApiKey, targets: &[Target]) -> Gate {
    let budgets = key_budgets(state, key.id).await;
    if budgets.is_empty() {
        return Gate::default();
    }
    let reached: Vec<BudgetUse> = key_use(state, key.id, &budgets).await.into_iter().filter(|u| u.reached).collect();
    if reached.is_empty() {
        return Gate::default();
    }
    let money = state.store.provider_money().await.unwrap_or_default();
    let mut gate = Gate::default();
    let mut wants_free = false;
    for (i, t) in targets.iter().enumerate() {
        let b = billing(&t.provider, money.get(&t.provider.name));
        let fam = plan_family(&t.provider.name, &t.model);
        if let Some(u) = reached.iter().find(|u| scope_matches(&u.budget.scope, b, &fam, &t.provider.name)) {
            gate.blocked.insert(
                i,
                format!(
                    "{}: this key reached its {} budget ({})",
                    t.provider.name,
                    u.budget.period,
                    describe(&u.budget)
                ),
            );
            wants_free |= u.budget.on_limit == "free";
        }
    }
    let all_blocked = gate.blocked.len() == targets.len();
    if wants_free && all_blocked {
        gate.fallback = free_target(state, &money).await;
    }
    gate
}

fn describe(b: &Budget) -> String {
    match (b.usd, b.pct) {
        (Some(u), Some(p)) => format!("${u:.2} or {p}% of the plan"),
        (Some(u), None) => format!("${u:.2}"),
        (None, Some(p)) => format!("{p}% of the plan"),
        _ => "limit".into(),
    }
}

/// The model to switch to when a budget says "free": the owner's choice
/// (setting `money.free_model`, "provider/model"), else the first free provider's first model.
pub async fn free_target(state: &AppState, money: &HashMap<String, ProviderMoney>) -> Option<Target> {
    let providers = state.store.providers().await.ok()?;
    if let Some(spec) = state
        .store
        .setting("money.free_model")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(str::to_string))
    {
        if let Some((pn, m)) = spec.split_once('/') {
            if let Some(p) = providers.iter().find(|p| p.enabled && p.name == pn) {
                return Some(Target {
                    provider: p.clone(),
                    model: m.to_string(),
                });
            }
        }
    }
    providers
        .iter()
        .filter(|p| p.enabled && billing(p, money.get(&p.name)) == Billing::Free)
        .find_map(|p| {
            p.models.first().map(|m| Target {
                provider: p.clone(),
                model: m.clone(),
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_known_models_and_runner_names() {
        let none = json!({});
        assert_eq!(price("claude-opus-5-5", &none).unwrap().input, 4.0);
        assert_eq!(price("claude:opus", &none).unwrap().input, 4.0);
        assert_eq!(price("claude", &none).unwrap().output, 20.0);
        assert_eq!(price("claude:sonnet", &none).unwrap().input, 2.0);
        assert_eq!(price("claude-haiku-4-5", &none).unwrap().input, 1.0);
        assert_eq!(price("claude-sonnet-4-6", &none).unwrap().output, 15.0);
        assert!(price("gpt-6.2-sol", &none).unwrap().estimate);
        assert!(price("totally-unknown", &none).is_none());
        // An override wins, and "*" covers every model of the provider.
        let o = json!({"my-model": {"input": 1.5, "output": 2.5}, "*": {"input": 9.0}});
        assert_eq!(price("my-model", &o).unwrap().output, 2.5);
        assert_eq!(price("other", &o).unwrap().input, 9.0);
    }

    #[test]
    fn cached_input_is_cheaper() {
        let p = price("claude-opus-5-5", &json!({})).unwrap();
        // 1M input of which 900k cached, 10k output.
        let c = cost(&p, 1_000_000, 10_000, 900_000);
        assert!((c - (0.1 * 4.0 + 0.9 * 0.20 + 0.01 * 20.0)).abs() < 1e-9, "{c}");
    }

    #[test]
    fn plan_families() {
        assert_eq!(plan_family("subscriptions", "claude:opus"), "claude");
        assert_eq!(plan_family("codex-plan", "gpt-6.2-sol"), "codex");
        assert_eq!(plan_family("x", "gemini-4-neon"), "gemini");
    }

    #[test]
    fn budgets_are_checked_before_saving() {
        let ok = Budget {
            scope: "plan:claude".into(),
            period: "day".into(),
            usd: Some(2.0),
            pct: None,
            on_limit: "free".into(),
        };
        assert!(validate(std::slice::from_ref(&ok)).is_ok());
        assert!(validate(&[Budget {
            pct: Some(2.0),
            usd: None,
            ..ok.clone()
        }])
        .is_ok());
        assert!(validate(&[Budget {
            scope: "all".into(),
            pct: Some(2.0),
            usd: None,
            ..ok.clone()
        }])
        .is_err());
        assert!(validate(&[Budget { usd: None, ..ok.clone() }]).is_err());
        assert!(validate(&[Budget {
            period: "year".into(),
            ..ok.clone()
        }])
        .is_err());
        assert!(validate(&[Budget {
            on_limit: "explode".into(),
            ..ok
        }])
        .is_err());
    }

    #[test]
    fn scopes() {
        assert!(scope_matches("all", Billing::Plan, "claude", "x"));
        assert!(!scope_matches("all", Billing::Free, "x", "x"));
        assert!(scope_matches("plan:claude", Billing::Plan, "claude", "subscriptions"));
        assert!(!scope_matches("plan:claude", Billing::Plan, "codex", "codex-plan"));
        assert!(scope_matches("provider:venice", Billing::Paid, "venice", "venice"));
    }
}
