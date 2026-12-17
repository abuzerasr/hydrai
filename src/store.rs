//! Durable data. `PgStore` for real use, `MemStore` for tests.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::Row;
use uuid::Uuid;

use crate::crypto;
use crate::model::*;

/// Resource kinds the database accepts (see the migrations' resources_kind_check).
pub const RESOURCE_KINDS: &[&str] = &["blend", "mcp", "agent", "channel", "link", "wake", "project", "change", "desk"];

#[async_trait]
pub trait Store: Send + Sync {
    async fn key_by_hash(&self, hash: &str) -> Result<Option<ApiKey>>;
    async fn providers(&self) -> Result<Vec<Provider>>;
    async fn route(&self, name: &str) -> Result<Option<Route>>;
    async fn routes(&self) -> Result<Vec<Route>>;
    async fn log_request(&self, log: RequestLog) -> Result<()>;

    async fn create_provider(&self, p: NewProvider) -> Result<Provider>;
    async fn delete_provider(&self, id: Uuid) -> Result<bool>;
    async fn update_provider(&self, id: Uuid, patch: ProviderPatch) -> Result<bool>;
    async fn create_key(&self, k: NewKey, hash: &str, prefix: &str) -> Result<ApiKey>;
    async fn keys(&self) -> Result<Vec<ApiKey>>;
    async fn update_key(&self, id: Uuid, patch: KeyPatch) -> Result<bool>;
    async fn delete_key(&self, id: Uuid) -> Result<bool>;
    async fn upsert_route(&self, r: Route) -> Result<()>;
    async fn delete_route(&self, name: &str) -> Result<bool>;
    async fn usage(&self, days: i64) -> Result<Vec<UsageRow>>;
    async fn audit(&self, action: &str, detail: serde_json::Value) -> Result<()>;
    async fn prune_logs(&self, older_than_days: i64) -> Result<u64>;
    /// Newest first; `before` is a log id for paging.
    async fn recent_requests(&self, limit: i64, before: Option<i64>) -> Result<Vec<LogEntry>>;
    async fn stats(&self, hours: i64) -> Result<Stats>;

    async fn resources(&self, kind: &str) -> Result<Vec<Resource>>;
    async fn resource(&self, kind: &str, name: &str) -> Result<Option<Resource>>;
    async fn put_resource(&self, r: Resource) -> Result<()>;
    async fn delete_resource(&self, kind: &str, name: &str) -> Result<bool>;

    /// The last `limit` messages of a channel chat, oldest first.
    async fn conversation(&self, channel: &str, chat: &str, limit: i64) -> Result<Vec<(String, String)>>;
    async fn remember(&self, channel: &str, chat: &str, role: &str, content: &str) -> Result<()>;
    async fn forget(&self, channel: &str, chat: &str) -> Result<()>;

    // ── Money & limits ──
    /// Token totals since `since`, grouped by day, key, source, provider and model. Failed requests left out.
    async fn spend_rows(&self, since: DateTime<Utc>, key: Option<Uuid>) -> Result<Vec<SpendRow>>;
    /// Billing override ("paid" | "plan" | "free") and price overrides, by provider name.
    async fn provider_money(&self) -> Result<HashMap<String, ProviderMoney>>;
    async fn set_provider_money(&self, id: Uuid, m: ProviderMoney) -> Result<bool>;
    /// Budgets of every key (a JSON list each).
    async fn key_budgets(&self) -> Result<HashMap<Uuid, serde_json::Value>>;
    async fn set_key_budgets(&self, id: Uuid, budgets: serde_json::Value) -> Result<bool>;
    async fn setting(&self, key: &str) -> Result<Option<serde_json::Value>>;
    async fn put_setting(&self, key: &str, value: serde_json::Value) -> Result<()>;
    /// A secret setting, stored encrypted. `None` removes it.
    async fn secret_setting(&self, key: &str) -> Result<Option<String>>;
    async fn put_secret_setting(&self, key: &str, value: Option<&str>) -> Result<()>;
}

/// Tokens of one group of requests (see `Store::spend_rows`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpendRow {
    pub day: String,
    pub key_id: Option<Uuid>,
    pub source: Option<String>,
    pub provider: Option<String>,
    pub model: String,
    pub requests: i64,
    pub input: i64,
    pub output: i64,
    pub cached: i64,
}

/// How a provider is paid for, and prices that override the built-in list.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProviderMoney {
    pub billing: Option<String>,
    #[serde(default)]
    pub prices: serde_json::Value,
}

// ───────────────────────── Postgres ─────────────────────────

pub struct PgStore {
    pool: PgPool,
    secret_key: [u8; 32],
}

impl PgStore {
    pub async fn connect(url: &str, secret_key: [u8; 32]) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .connect(url)
            .await
            .context("connecting to Postgres")?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("running database migrations")?;
        Ok(PgStore { pool, secret_key })
    }

    fn row_to_key(r: &sqlx::postgres::PgRow) -> ApiKey {
        ApiKey {
            id: r.get("id"),
            name: r.get("name"),
            prefix: r.get("prefix"),
            enabled: r.get("enabled"),
            rpm_limit: r.get("rpm_limit"),
            daily_token_limit: r.get("daily_token_limit"),
            allowed_models: r.get("allowed_models"),
            allowed_tools: r.get("allowed_tools"),
            allowed_agents: r.get("allowed_agents"),
            expires_at: r.get("expires_at"),
            created_at: r.get("created_at"),
            personal: r.get("personal"),
            source: None,
        }
    }

    fn row_to_provider(&self, r: &sqlx::postgres::PgRow) -> Result<Provider> {
        let secret: Option<Vec<u8>> = r.get("secret");
        let kind: String = r.get("kind");
        Ok(Provider {
            id: r.get("id"),
            name: r.get("name"),
            kind: ApiKind::parse(&kind).context("unknown provider kind in database")?,
            base_url: r.get("base_url"),
            api_key: secret.map(|s| crypto::decrypt(&self.secret_key, &s)).transpose()?,
            models: r.get("models"),
            enabled: r.get("enabled"),
            personal: r.get("personal"),
        })
    }
}

impl PgStore {
    fn row_to_resource(&self, r: &sqlx::postgres::PgRow) -> Result<Resource> {
        let secret: Option<Vec<u8>> = r.get("secret");
        let secrets = match secret {
            Some(s) => serde_json::from_str(&crypto::decrypt(&self.secret_key, &s)?)?,
            None => Default::default(),
        };
        Ok(Resource {
            kind: r.get("kind"),
            name: r.get("name"),
            spec: r.get("spec"),
            secrets,
            enabled: r.get("enabled"),
        })
    }
}

const KEY_COLS: &str =
    "id, name, prefix, enabled, rpm_limit, daily_token_limit, allowed_models, allowed_tools, expires_at, created_at, personal, allowed_agents";

#[async_trait]
impl Store for PgStore {
    async fn key_by_hash(&self, hash: &str) -> Result<Option<ApiKey>> {
        let row = sqlx::query(&format!("select {KEY_COLS} from api_keys where key_hash = $1"))
            .bind(hash)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(Self::row_to_key))
    }

    async fn providers(&self) -> Result<Vec<Provider>> {
        let rows = sqlx::query("select id, name, kind, base_url, secret, models, enabled, personal from providers order by created_at")
            .fetch_all(&self.pool)
            .await?;
        // One provider whose secret can't be read (e.g. HYDRAI_SECRET_KEY changed)
        // must not take every other provider down with it.
        Ok(rows
            .iter()
            .filter_map(|r| match self.row_to_provider(r) {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, "skipping provider whose row could not be read");
                    None
                }
            })
            .collect())
    }

    async fn route(&self, name: &str) -> Result<Option<Route>> {
        let row = sqlx::query("select name, targets from routes where name = $1")
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|r| Route {
            name: r.get("name"),
            targets: r.get("targets"),
        }))
    }

    async fn routes(&self) -> Result<Vec<Route>> {
        let rows = sqlx::query("select name, targets from routes order by name")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| Route {
                name: r.get("name"),
                targets: r.get("targets"),
            })
            .collect())
    }

    async fn log_request(&self, l: RequestLog) -> Result<()> {
        sqlx::query(
            "insert into requests (key_id, outlet, model, provider, upstream_model, status, latency_ms, input_tokens, output_tokens, attempts, error, tried, tried_errors, source, cached_tokens)
             values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)",
        )
        .bind(l.key_id)
        .bind(l.outlet)
        .bind(&l.model)
        .bind(&l.provider)
        .bind(&l.upstream_model)
        .bind(l.status)
        .bind(l.latency_ms)
        .bind(l.input_tokens)
        .bind(l.output_tokens)
        .bind(l.attempts)
        .bind(&l.error)
        .bind(&l.tried)
        .bind(&l.tried_errors)
        .bind(&l.source)
        .bind(l.cached_tokens)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn create_provider(&self, p: NewProvider) -> Result<Provider> {
        let id = Uuid::new_v4();
        let secret = p.api_key.as_deref().map(|k| crypto::encrypt(&self.secret_key, k)).transpose()?;
        sqlx::query("insert into providers (id, name, kind, base_url, secret, models, personal) values ($1,$2,$3,$4,$5,$6,$7)")
            .bind(id)
            .bind(&p.name)
            .bind(p.kind.as_str())
            .bind(&p.base_url)
            .bind(secret)
            .bind(&p.models)
            .bind(p.personal)
            .execute(&self.pool)
            .await?;
        Ok(Provider {
            id,
            name: p.name,
            kind: p.kind,
            base_url: p.base_url,
            api_key: p.api_key,
            models: p.models,
            enabled: true,
            personal: p.personal,
        })
    }

    async fn delete_provider(&self, id: Uuid) -> Result<bool> {
        Ok(sqlx::query("delete from providers where id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected()
            > 0)
    }

    async fn update_provider(&self, id: Uuid, p: ProviderPatch) -> Result<bool> {
        let secret = match &p.api_key {
            Some(Some(k)) => Some(crypto::encrypt(&self.secret_key, k)?),
            _ => None,
        };
        Ok(sqlx::query(
            "update providers set enabled = coalesce($2, enabled), base_url = coalesce($3, base_url),
                    models = coalesce($4, models), secret = case when $5 then $6 else secret end,
                    personal = coalesce($7, personal)
             where id = $1",
        )
        .bind(id)
        .bind(p.enabled)
        .bind(&p.base_url)
        .bind(&p.models)
        .bind(p.api_key.is_some())
        .bind(secret)
        .bind(p.personal)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    async fn create_key(&self, k: NewKey, hash: &str, prefix: &str) -> Result<ApiKey> {
        let id = Uuid::new_v4();
        let row = sqlx::query(&format!(
            "insert into api_keys (id, name, key_hash, prefix, rpm_limit, daily_token_limit, allowed_models, allowed_tools, expires_at, personal, allowed_agents)
             values ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) returning {KEY_COLS}"
        ))
        .bind(id)
        .bind(&k.name)
        .bind(hash)
        .bind(prefix)
        .bind(k.rpm_limit)
        .bind(k.daily_token_limit)
        .bind(&k.allowed_models)
        .bind(&k.allowed_tools)
        .bind(k.expires_at)
        .bind(k.personal)
        .bind(&k.allowed_agents)
        .fetch_one(&self.pool)
        .await?;
        Ok(Self::row_to_key(&row))
    }

    async fn keys(&self) -> Result<Vec<ApiKey>> {
        let rows = sqlx::query(&format!("select {KEY_COLS} from api_keys order by created_at"))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(Self::row_to_key).collect())
    }

    async fn update_key(&self, id: Uuid, k: KeyPatch) -> Result<bool> {
        Ok(sqlx::query(
            "update api_keys set name = coalesce($2, name), enabled = coalesce($3, enabled),
                    rpm_limit = case when $4 then $5 else rpm_limit end,
                    daily_token_limit = case when $6 then $7 else daily_token_limit end,
                    allowed_models = coalesce($8, allowed_models),
                    expires_at = case when $9 then $10 else expires_at end,
                    allowed_tools = coalesce($11, allowed_tools),
                    personal = coalesce($12, personal),
                    allowed_agents = coalesce($13, allowed_agents)
             where id = $1",
        )
        .bind(id)
        .bind(&k.name)
        .bind(k.enabled)
        .bind(k.rpm_limit.is_some())
        .bind(k.rpm_limit.flatten())
        .bind(k.daily_token_limit.is_some())
        .bind(k.daily_token_limit.flatten())
        .bind(&k.allowed_models)
        .bind(k.expires_at.is_some())
        .bind(k.expires_at.flatten())
        .bind(&k.allowed_tools)
        .bind(k.personal)
        .bind(&k.allowed_agents)
        .execute(&self.pool)
        .await?
        .rows_affected()
            > 0)
    }

    async fn delete_key(&self, id: Uuid) -> Result<bool> {
        Ok(sqlx::query("delete from api_keys where id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected()
            > 0)
    }

    async fn upsert_route(&self, r: Route) -> Result<()> {
        sqlx::query("insert into routes (name, targets) values ($1, $2) on conflict (name) do update set targets = excluded.targets")
            .bind(&r.name)
            .bind(&r.targets)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn delete_route(&self, name: &str) -> Result<bool> {
        Ok(sqlx::query("delete from routes where name = $1")
            .bind(name)
            .execute(&self.pool)
            .await?
            .rows_affected()
            > 0)
    }

    async fn usage(&self, days: i64) -> Result<Vec<UsageRow>> {
        let rows = sqlx::query(
            "select to_char(date_trunc('day', r.ts), 'YYYY-MM-DD') as day, k.name as key_name, r.model,
                    count(*) as requests, count(*) filter (where r.status >= 400) as errors,
                    coalesce(sum(r.input_tokens), 0)::bigint as input_tokens, coalesce(sum(r.output_tokens), 0)::bigint as output_tokens
             from requests r left join api_keys k on k.id = r.key_id
             where r.ts > now() - make_interval(days => $1::int)
             group by 1, 2, 3 order by 1 desc, 4 desc",
        )
        .bind(days as i32)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| UsageRow {
                day: r.get("day"),
                key_name: r.get("key_name"),
                model: r.get("model"),
                requests: r.get("requests"),
                errors: r.get("errors"),
                input_tokens: r.get("input_tokens"),
                output_tokens: r.get("output_tokens"),
            })
            .collect())
    }

    async fn audit(&self, action: &str, detail: serde_json::Value) -> Result<()> {
        sqlx::query("insert into audit_log (action, detail) values ($1, $2)")
            .bind(action)
            .bind(detail)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn prune_logs(&self, older_than_days: i64) -> Result<u64> {
        sqlx::query("delete from conversations where ts < now() - make_interval(days => $1::int)")
            .bind(older_than_days as i32)
            .execute(&self.pool)
            .await?;
        Ok(
            sqlx::query("delete from requests where ts < now() - make_interval(days => $1::int)")
                .bind(older_than_days as i32)
                .execute(&self.pool)
                .await?
                .rows_affected(),
        )
    }

    async fn recent_requests(&self, limit: i64, before: Option<i64>) -> Result<Vec<LogEntry>> {
        let rows = sqlx::query(
            "select r.id, r.ts, r.key_id, coalesce(k.name, r.source) as key_name, r.outlet, r.model, r.provider, r.upstream_model, r.status,
                    r.latency_ms, r.input_tokens, r.output_tokens, r.attempts, r.error, r.tried, r.tried_errors, r.source
             from requests r left join api_keys k on k.id = r.key_id
             where ($2::bigint is null or r.id < $2)
             order by r.id desc limit $1",
        )
        .bind(limit)
        .bind(before)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| LogEntry {
                id: r.get("id"),
                ts: r.get("ts"),
                key_id: r.get("key_id"),
                key_name: r.get("key_name"),
                outlet: r.get("outlet"),
                model: r.get("model"),
                provider: r.get("provider"),
                upstream_model: r.get("upstream_model"),
                status: r.get("status"),
                latency_ms: r.get("latency_ms"),
                input_tokens: r.get("input_tokens"),
                output_tokens: r.get("output_tokens"),
                attempts: r.get("attempts"),
                error: r.get("error"),
                tried: r.get("tried"),
                tried_errors: r.get("tried_errors"),
                source: r.get("source"),
            })
            .collect())
    }

    async fn stats(&self, hours: i64) -> Result<Stats> {
        let h = hours as i32;
        let t = sqlx::query(
            "select count(*) as requests, count(*) filter (where status >= 400) as errors,
                    coalesce(sum(input_tokens), 0)::bigint as input_tokens, coalesce(sum(output_tokens), 0)::bigint as output_tokens,
                    count(*) filter (where status < 400 and cardinality(tried) > 0) as rescued,
                    (percentile_cont(0.5) within group (order by latency_ms) filter (where status < 400))::float8 as p50,
                    (select count(*) from requests where ts > now() - make_interval(hours => $1 * 2)
                                                     and ts <= now() - make_interval(hours => $1)) as prev
             from requests where ts > now() - make_interval(hours => $1)",
        )
        .bind(h)
        .fetch_one(&self.pool)
        .await?;

        let series = sqlx::query(
            "select to_char(h at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:00:00\"Z\"') as t,
                    count(r.id) as requests, count(r.id) filter (where r.status >= 400) as errors,
                    coalesce(sum(r.input_tokens + r.output_tokens), 0)::bigint as tokens
             from generate_series(date_trunc('hour', now()) - make_interval(hours => $1 - 1), date_trunc('hour', now()), interval '1 hour') h
             left join requests r on r.ts >= h and r.ts < h + interval '1 hour'
             group by h order by h",
        )
        .bind(h)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| StatPoint {
            t: r.get("t"),
            requests: r.get("requests"),
            errors: r.get("errors"),
            tokens: r.get("tokens"),
        })
        .collect();

        // A provider's failures come from `tried` (fallback saved the request)
        // plus requests where it was the last one tried and the answer was an error.
        let providers = sqlx::query(
            "with recent as (select * from requests where ts > now() - make_interval(hours => $1)),
             ok as (select provider as name, count(*) as ok,
                           (percentile_cont(0.5) within group (order by latency_ms))::float8 as p50, max(ts) as last_ok
                    from recent where status < 400 and provider is not null group by provider),
             failed as (select name, count(*) as failed from recent, unnest(tried) as name group by name),
             last_err as (select distinct on (name) name, err as error, ts as at
                          from recent, unnest(tried, tried_errors) as t(name, err)
                          where err is not null order by name, ts desc)
             select coalesce(ok.name, failed.name) as name, coalesce(ok.ok, 0) as ok, coalesce(failed.failed, 0) as failed,
                    ok.p50, ok.last_ok, last_err.error as last_error, last_err.at as last_failed
             from ok full join failed on failed.name = ok.name
             left join last_err on last_err.name = coalesce(ok.name, failed.name)",
        )
        .bind(h)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| ProviderStat {
            name: r.get("name"),
            ok: r.get("ok"),
            failed: r.get("failed"),
            p50_ms: r.get("p50"),
            last_ok: r.get("last_ok"),
            last_error: r.get("last_error"),
            last_failed: r.get("last_failed"),
        })
        .collect();

        let apps = sqlx::query(
            "select r.key_id, coalesce(k.name, r.source) as key_name, count(*) as requests, count(*) filter (where r.status >= 400) as errors,
                    coalesce(sum(r.input_tokens + r.output_tokens), 0)::bigint as tokens
             from requests r left join api_keys k on k.id = r.key_id
             where r.ts > now() - make_interval(hours => $1)
             group by 1, 2 order by 3 desc",
        )
        .bind(h)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|r| AppStat {
            key_id: r.get("key_id"),
            key_name: r.get("key_name"),
            requests: r.get("requests"),
            errors: r.get("errors"),
            tokens: r.get("tokens"),
        })
        .collect();

        Ok(Stats {
            hours,
            requests: t.get("requests"),
            errors: t.get("errors"),
            input_tokens: t.get("input_tokens"),
            output_tokens: t.get("output_tokens"),
            rescued: t.get("rescued"),
            p50_ms: t.get("p50"),
            prev_requests: t.get("prev"),
            series,
            providers,
            apps,
        })
    }

    async fn resources(&self, kind: &str) -> Result<Vec<Resource>> {
        let rows = sqlx::query("select kind, name, spec, secret, enabled from resources where kind = $1 order by created_at")
            .bind(kind)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .iter()
            .filter_map(|r| match self.row_to_resource(r) {
                Ok(x) => Some(x),
                Err(e) => {
                    tracing::warn!(error = %e, "skipping a {kind} whose row could not be read");
                    None
                }
            })
            .collect())
    }

    async fn resource(&self, kind: &str, name: &str) -> Result<Option<Resource>> {
        let row = sqlx::query("select kind, name, spec, secret, enabled from resources where kind = $1 and name = $2")
            .bind(kind)
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
        row.map(|r| self.row_to_resource(&r)).transpose()
    }

    async fn put_resource(&self, r: Resource) -> Result<()> {
        let secret = if r.secrets.is_empty() {
            None
        } else {
            Some(crypto::encrypt(&self.secret_key, &serde_json::to_string(&r.secrets)?)?)
        };
        sqlx::query(
            "insert into resources (kind, name, spec, secret, enabled) values ($1,$2,$3,$4,$5)
             on conflict (kind, name) do update set spec = excluded.spec, secret = excluded.secret,
                    enabled = excluded.enabled, updated_at = now()",
        )
        .bind(&r.kind)
        .bind(&r.name)
        .bind(&r.spec)
        .bind(secret)
        .bind(r.enabled)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn delete_resource(&self, kind: &str, name: &str) -> Result<bool> {
        Ok(sqlx::query("delete from resources where kind = $1 and name = $2")
            .bind(kind)
            .bind(name)
            .execute(&self.pool)
            .await?
            .rows_affected()
            > 0)
    }

    async fn conversation(&self, channel: &str, chat: &str, limit: i64) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query(
            "select role, content from (select id, role, content from conversations where channel = $1 and chat = $2
             order by id desc limit $3) x order by id",
        )
        .bind(channel)
        .bind(chat)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(|r| (r.get("role"), r.get("content"))).collect())
    }

    async fn remember(&self, channel: &str, chat: &str, role: &str, content: &str) -> Result<()> {
        sqlx::query("insert into conversations (channel, chat, role, content) values ($1,$2,$3,$4)")
            .bind(channel)
            .bind(chat)
            .bind(role)
            .bind(content)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn forget(&self, channel: &str, chat: &str) -> Result<()> {
        sqlx::query("delete from conversations where channel = $1 and chat = $2")
            .bind(channel)
            .bind(chat)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn spend_rows(&self, since: DateTime<Utc>, key: Option<Uuid>) -> Result<Vec<SpendRow>> {
        let rows = sqlx::query(
            "select to_char(date_trunc('day', ts), 'YYYY-MM-DD') as day, key_id, source, provider,
                    coalesce(upstream_model, model) as model, count(*) as requests,
                    coalesce(sum(input_tokens), 0)::bigint as input, coalesce(sum(output_tokens), 0)::bigint as output,
                    coalesce(sum(cached_tokens), 0)::bigint as cached
             from requests where ts >= $1 and status < 400 and ($2::uuid is null or key_id = $2)
             group by 1, 2, 3, 4, 5",
        )
        .bind(since)
        .bind(key)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| SpendRow {
                day: r.get("day"),
                key_id: r.get("key_id"),
                source: r.get("source"),
                provider: r.get("provider"),
                model: r.get("model"),
                requests: r.get("requests"),
                input: r.get("input"),
                output: r.get("output"),
                cached: r.get("cached"),
            })
            .collect())
    }

    async fn provider_money(&self) -> Result<HashMap<String, ProviderMoney>> {
        let rows = sqlx::query("select name, billing, prices from providers")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                (
                    r.get::<String, _>("name"),
                    ProviderMoney {
                        billing: r.get("billing"),
                        prices: r.get("prices"),
                    },
                )
            })
            .collect())
    }

    async fn set_provider_money(&self, id: Uuid, m: ProviderMoney) -> Result<bool> {
        let prices = if m.prices.is_object() { m.prices } else { serde_json::json!({}) };
        let r = sqlx::query("update providers set billing = $2, prices = $3 where id = $1")
            .bind(id)
            .bind(m.billing)
            .bind(prices)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }

    async fn key_budgets(&self) -> Result<HashMap<Uuid, serde_json::Value>> {
        let rows = sqlx::query("select id, budgets from api_keys").fetch_all(&self.pool).await?;
        Ok(rows.iter().map(|r| (r.get("id"), r.get("budgets"))).collect())
    }

    async fn set_key_budgets(&self, id: Uuid, budgets: serde_json::Value) -> Result<bool> {
        let r = sqlx::query("update api_keys set budgets = $2 where id = $1")
            .bind(id)
            .bind(budgets)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }

    async fn setting(&self, key: &str) -> Result<Option<serde_json::Value>> {
        Ok(sqlx::query_scalar("select value from settings where key = $1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?)
    }

    async fn put_setting(&self, key: &str, value: serde_json::Value) -> Result<()> {
        sqlx::query(
            "insert into settings (key, value) values ($1, $2)
             on conflict (key) do update set value = excluded.value, updated_at = now()",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn secret_setting(&self, key: &str) -> Result<Option<String>> {
        use base64::Engine;
        let Some(v) = self.setting(&format!("secret:{key}")).await? else {
            return Ok(None);
        };
        let Some(b) = v["enc"].as_str() else { return Ok(None) };
        let blob = base64::engine::general_purpose::STANDARD.decode(b)?;
        Ok(Some(crypto::decrypt(&self.secret_key, &blob)?))
    }

    async fn put_secret_setting(&self, key: &str, value: Option<&str>) -> Result<()> {
        use base64::Engine;
        let k = format!("secret:{key}");
        match value {
            None => {
                sqlx::query("delete from settings where key = $1")
                    .bind(&k)
                    .execute(&self.pool)
                    .await?;
                Ok(())
            }
            Some(v) => {
                let enc = base64::engine::general_purpose::STANDARD.encode(crypto::encrypt(&self.secret_key, v)?);
                self.put_setting(&k, serde_json::json!({"enc": enc})).await
            }
        }
    }
}

// ───────────────────────── In memory (tests) ─────────────────────────

#[derive(Default)]
pub struct MemStore {
    inner: Mutex<MemInner>,
}

#[derive(Default)]
struct MemInner {
    providers: Vec<Provider>,
    keys: Vec<(String, ApiKey)>,
    routes: Vec<Route>,
    pub logs: Vec<RequestLog>,
    resources: Vec<Resource>,
    chats: Vec<(String, String, String, String)>,
    money: HashMap<String, ProviderMoney>,
    budgets: HashMap<Uuid, serde_json::Value>,
    settings: HashMap<String, serde_json::Value>,
}

impl MemStore {
    pub fn logs(&self) -> Vec<RequestLog> {
        self.inner.lock().unwrap().logs.clone()
    }
}

#[async_trait]
impl Store for MemStore {
    async fn key_by_hash(&self, hash: &str) -> Result<Option<ApiKey>> {
        Ok(self
            .inner
            .lock()
            .unwrap()
            .keys
            .iter()
            .find(|(h, _)| h == hash)
            .map(|(_, k)| k.clone()))
    }
    async fn providers(&self) -> Result<Vec<Provider>> {
        Ok(self.inner.lock().unwrap().providers.clone())
    }
    async fn route(&self, name: &str) -> Result<Option<Route>> {
        Ok(self.inner.lock().unwrap().routes.iter().find(|r| r.name == name).cloned())
    }
    async fn routes(&self) -> Result<Vec<Route>> {
        Ok(self.inner.lock().unwrap().routes.clone())
    }
    async fn log_request(&self, log: RequestLog) -> Result<()> {
        self.inner.lock().unwrap().logs.push(log);
        Ok(())
    }
    async fn create_provider(&self, p: NewProvider) -> Result<Provider> {
        let prov = Provider {
            id: Uuid::new_v4(),
            name: p.name,
            kind: p.kind,
            base_url: p.base_url,
            api_key: p.api_key,
            models: p.models,
            enabled: true,
            personal: p.personal,
        };
        self.inner.lock().unwrap().providers.push(prov.clone());
        Ok(prov)
    }
    async fn delete_provider(&self, id: Uuid) -> Result<bool> {
        let mut g = self.inner.lock().unwrap();
        let n = g.providers.len();
        g.providers.retain(|p| p.id != id);
        Ok(g.providers.len() != n)
    }
    async fn update_provider(&self, id: Uuid, patch: ProviderPatch) -> Result<bool> {
        let mut g = self.inner.lock().unwrap();
        let Some(p) = g.providers.iter_mut().find(|p| p.id == id) else {
            return Ok(false);
        };
        if let Some(e) = patch.enabled {
            p.enabled = e;
        }
        if let Some(u) = patch.base_url {
            p.base_url = u;
        }
        if let Some(k) = patch.api_key {
            p.api_key = k;
        }
        if let Some(m) = patch.models {
            p.models = m;
        }
        if let Some(x) = patch.personal {
            p.personal = x;
        }
        Ok(true)
    }
    async fn create_key(&self, k: NewKey, hash: &str, prefix: &str) -> Result<ApiKey> {
        let key = ApiKey {
            id: Uuid::new_v4(),
            name: k.name,
            prefix: prefix.into(),
            enabled: true,
            rpm_limit: k.rpm_limit,
            daily_token_limit: k.daily_token_limit,
            allowed_models: k.allowed_models,
            allowed_tools: k.allowed_tools,
            allowed_agents: k.allowed_agents,
            expires_at: k.expires_at,
            created_at: Utc::now(),
            personal: k.personal,
            source: None,
        };
        self.inner.lock().unwrap().keys.push((hash.into(), key.clone()));
        Ok(key)
    }
    async fn keys(&self) -> Result<Vec<ApiKey>> {
        Ok(self.inner.lock().unwrap().keys.iter().map(|(_, k)| k.clone()).collect())
    }
    async fn update_key(&self, id: Uuid, patch: KeyPatch) -> Result<bool> {
        let mut g = self.inner.lock().unwrap();
        let Some((_, k)) = g.keys.iter_mut().find(|(_, k)| k.id == id) else {
            return Ok(false);
        };
        if let Some(n) = patch.name {
            k.name = n;
        }
        if let Some(e) = patch.enabled {
            k.enabled = e;
        }
        if let Some(r) = patch.rpm_limit {
            k.rpm_limit = r;
        }
        if let Some(d) = patch.daily_token_limit {
            k.daily_token_limit = d;
        }
        if let Some(a) = patch.allowed_models {
            k.allowed_models = a;
        }
        if let Some(t) = patch.allowed_tools {
            k.allowed_tools = t;
        }
        if let Some(a) = patch.allowed_agents {
            k.allowed_agents = a;
        }
        if let Some(x) = patch.expires_at {
            k.expires_at = x;
        }
        if let Some(x) = patch.personal {
            k.personal = x;
        }
        Ok(true)
    }
    async fn delete_key(&self, id: Uuid) -> Result<bool> {
        let mut g = self.inner.lock().unwrap();
        let n = g.keys.len();
        g.keys.retain(|(_, k)| k.id != id);
        Ok(g.keys.len() != n)
    }
    async fn upsert_route(&self, r: Route) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        g.routes.retain(|x| x.name != r.name);
        g.routes.push(r);
        Ok(())
    }
    async fn delete_route(&self, name: &str) -> Result<bool> {
        let mut g = self.inner.lock().unwrap();
        let n = g.routes.len();
        g.routes.retain(|r| r.name != name);
        Ok(g.routes.len() != n)
    }
    async fn usage(&self, _days: i64) -> Result<Vec<UsageRow>> {
        let g = self.inner.lock().unwrap();
        Ok(g.logs
            .iter()
            .map(|l| UsageRow {
                day: Utc::now().format("%Y-%m-%d").to_string(),
                key_name: None,
                model: l.model.clone(),
                requests: 1,
                errors: (l.status >= 400) as i64,
                input_tokens: l.input_tokens,
                output_tokens: l.output_tokens,
            })
            .collect())
    }
    async fn audit(&self, _action: &str, _detail: serde_json::Value) -> Result<()> {
        Ok(())
    }
    async fn prune_logs(&self, _older_than_days: i64) -> Result<u64> {
        Ok(0)
    }
    async fn recent_requests(&self, limit: i64, before: Option<i64>) -> Result<Vec<LogEntry>> {
        let g = self.inner.lock().unwrap();
        Ok(g.logs
            .iter()
            .enumerate()
            .rev()
            .map(|(i, l)| LogEntry {
                id: i as i64 + 1,
                ts: Utc::now(),
                key_id: l.key_id,
                key_name: g
                    .keys
                    .iter()
                    .find(|(_, k)| Some(k.id) == l.key_id)
                    .map(|(_, k)| k.name.clone())
                    .or(l.source.clone()),
                outlet: l.outlet.to_string(),
                model: l.model.clone(),
                provider: l.provider.clone(),
                upstream_model: l.upstream_model.clone(),
                status: l.status,
                latency_ms: l.latency_ms,
                input_tokens: l.input_tokens,
                output_tokens: l.output_tokens,
                attempts: l.attempts,
                error: l.error.clone(),
                tried: l.tried.clone(),
                tried_errors: l.tried_errors.clone(),
                source: l.source.clone(),
            })
            .filter(|e| before.map_or(true, |b| e.id < b))
            .take(limit.max(0) as usize)
            .collect())
    }

    async fn stats(&self, hours: i64) -> Result<Stats> {
        let g = self.inner.lock().unwrap();
        let mut s = Stats {
            hours,
            ..Default::default()
        };
        for l in &g.logs {
            s.requests += 1;
            s.errors += (l.status >= 400) as i64;
            s.input_tokens += l.input_tokens;
            s.output_tokens += l.output_tokens;
            s.rescued += (l.status < 400 && !l.tried.is_empty()) as i64;
            let mut bump = |name: &str, ok: bool| {
                if let Some(p) = s.providers.iter_mut().find(|p| p.name == name) {
                    p.ok += ok as i64;
                    p.failed += !ok as i64;
                } else {
                    s.providers.push(ProviderStat {
                        name: name.to_string(),
                        ok: ok as i64,
                        failed: !ok as i64,
                        p50_ms: None,
                        last_ok: None,
                        last_error: None,
                        last_failed: None,
                    });
                }
            };
            for t in &l.tried {
                bump(t, false);
            }
            if let (Some(p), true) = (&l.provider, l.status < 400) {
                bump(p, true);
            }
            for (t, e) in l.tried.iter().zip(&l.tried_errors) {
                if let Some(p) = s.providers.iter_mut().find(|p| &p.name == t) {
                    p.last_error = Some(e.clone());
                    p.last_failed = Some(Utc::now());
                }
            }
        }
        Ok(s)
    }

    async fn resources(&self, kind: &str) -> Result<Vec<Resource>> {
        Ok(self
            .inner
            .lock()
            .unwrap()
            .resources
            .iter()
            .filter(|r| r.kind == kind)
            .cloned()
            .collect())
    }
    async fn resource(&self, kind: &str, name: &str) -> Result<Option<Resource>> {
        Ok(self
            .inner
            .lock()
            .unwrap()
            .resources
            .iter()
            .find(|r| r.kind == kind && r.name == name)
            .cloned())
    }
    async fn put_resource(&self, r: Resource) -> Result<()> {
        // Same rule as the database's check constraint.
        anyhow::ensure!(
            RESOURCE_KINDS.contains(&r.kind.as_str()),
            "resources_kind_check: unknown kind {}",
            r.kind
        );
        let mut g = self.inner.lock().unwrap();
        g.resources.retain(|x| !(x.kind == r.kind && x.name == r.name));
        g.resources.push(r);
        Ok(())
    }
    async fn delete_resource(&self, kind: &str, name: &str) -> Result<bool> {
        let mut g = self.inner.lock().unwrap();
        let n = g.resources.len();
        g.resources.retain(|x| !(x.kind == kind && x.name == name));
        Ok(g.resources.len() != n)
    }
    async fn conversation(&self, channel: &str, chat: &str, limit: i64) -> Result<Vec<(String, String)>> {
        let g = self.inner.lock().unwrap();
        let all: Vec<_> = g
            .chats
            .iter()
            .filter(|c| c.0 == channel && c.1 == chat)
            .map(|c| (c.2.clone(), c.3.clone()))
            .collect();
        let skip = all.len().saturating_sub(limit.max(0) as usize);
        Ok(all.into_iter().skip(skip).collect())
    }
    async fn remember(&self, channel: &str, chat: &str, role: &str, content: &str) -> Result<()> {
        self.inner
            .lock()
            .unwrap()
            .chats
            .push((channel.into(), chat.into(), role.into(), content.into()));
        Ok(())
    }
    async fn forget(&self, channel: &str, chat: &str) -> Result<()> {
        self.inner.lock().unwrap().chats.retain(|c| !(c.0 == channel && c.1 == chat));
        Ok(())
    }

    async fn spend_rows(&self, _since: DateTime<Utc>, key: Option<Uuid>) -> Result<Vec<SpendRow>> {
        let day = Utc::now().format("%Y-%m-%d").to_string();
        let g = self.inner.lock().unwrap();
        let mut out: Vec<SpendRow> = Vec::new();
        for l in g.logs.iter().filter(|l| l.status < 400 && (key.is_none() || l.key_id == key)) {
            let model = l.upstream_model.clone().unwrap_or_else(|| l.model.clone());
            let row = match out
                .iter_mut()
                .find(|r| r.key_id == l.key_id && r.source == l.source && r.provider == l.provider && r.model == model)
            {
                Some(r) => r,
                None => {
                    out.push(SpendRow {
                        day: day.clone(),
                        key_id: l.key_id,
                        source: l.source.clone(),
                        provider: l.provider.clone(),
                        model,
                        ..Default::default()
                    });
                    out.last_mut().unwrap()
                }
            };
            row.requests += 1;
            row.input += l.input_tokens;
            row.output += l.output_tokens;
            row.cached += l.cached_tokens;
        }
        Ok(out)
    }

    async fn provider_money(&self) -> Result<HashMap<String, ProviderMoney>> {
        Ok(self.inner.lock().unwrap().money.clone())
    }

    async fn set_provider_money(&self, id: Uuid, m: ProviderMoney) -> Result<bool> {
        let mut g = self.inner.lock().unwrap();
        let Some(name) = g.providers.iter().find(|p| p.id == id).map(|p| p.name.clone()) else {
            return Ok(false);
        };
        g.money.insert(name, m);
        Ok(true)
    }

    async fn key_budgets(&self) -> Result<HashMap<Uuid, serde_json::Value>> {
        Ok(self.inner.lock().unwrap().budgets.clone())
    }

    async fn set_key_budgets(&self, id: Uuid, budgets: serde_json::Value) -> Result<bool> {
        let mut g = self.inner.lock().unwrap();
        if !g.keys.iter().any(|(_, k)| k.id == id) {
            return Ok(false);
        }
        g.budgets.insert(id, budgets);
        Ok(true)
    }

    async fn setting(&self, key: &str) -> Result<Option<serde_json::Value>> {
        Ok(self.inner.lock().unwrap().settings.get(key).cloned())
    }

    async fn put_setting(&self, key: &str, value: serde_json::Value) -> Result<()> {
        self.inner.lock().unwrap().settings.insert(key.to_string(), value);
        Ok(())
    }

    async fn secret_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .inner
            .lock()
            .unwrap()
            .settings
            .get(&format!("secret:{key}"))
            .and_then(|v| v.as_str().map(str::to_string)))
    }

    async fn put_secret_setting(&self, key: &str, value: Option<&str>) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        match value {
            None => g.settings.remove(&format!("secret:{key}")),
            Some(v) => g.settings.insert(format!("secret:{key}"), serde_json::json!(v)),
        };
        Ok(())
    }
}
