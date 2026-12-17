//! Per-key limits: requests per minute and tokens per day.
//! Counters live in Valkey so several Hydrai copies share them.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::Result;
use async_trait::async_trait;
use chrono::{Timelike, Utc};
use redis::aio::ConnectionManager;
use uuid::Uuid;

use crate::model::ApiKey;

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Allow,
    /// Refused; seconds until the caller may retry.
    Deny {
        reason: &'static str,
        retry_after: u64,
    },
}

#[async_trait]
pub trait Limiter: Send + Sync {
    /// Count this request and say whether it may go ahead.
    async fn check(&self, key: &ApiKey) -> Result<Verdict>;
    /// Record tokens after a response finished.
    async fn add_tokens(&self, key_id: Uuid, tokens: i64) -> Result<()>;
}

fn minute_bucket() -> (i64, u64) {
    let now = Utc::now();
    (now.timestamp() / 60, 60 - now.second() as u64)
}

fn day_bucket() -> (String, u64) {
    let now = Utc::now();
    let secs_left = 86_400 - now.num_seconds_from_midnight() as u64;
    (now.format("%Y%m%d").to_string(), secs_left)
}

pub struct ValkeyLimiter {
    conn: ConnectionManager,
}

impl ValkeyLimiter {
    pub async fn connect(url: &str) -> Result<Self> {
        let client = redis::Client::open(url)?;
        Ok(ValkeyLimiter {
            conn: ConnectionManager::new(client).await?,
        })
    }
}

#[async_trait]
impl Limiter for ValkeyLimiter {
    async fn check(&self, key: &ApiKey) -> Result<Verdict> {
        let mut c = self.conn.clone();
        if let Some(limit) = key.daily_token_limit {
            let (day, left) = day_bucket();
            let used: Option<i64> = redis::cmd("GET")
                .arg(format!("hydrai:tok:{}:{day}", key.id))
                .query_async(&mut c)
                .await?;
            if used.unwrap_or(0) >= limit {
                return Ok(Verdict::Deny {
                    reason: "daily token limit reached",
                    retry_after: left,
                });
            }
        }
        if let Some(limit) = key.rpm_limit {
            let (minute, left) = minute_bucket();
            let k = format!("hydrai:rpm:{}:{minute}", key.id);
            let (n,): (i64,) = redis::pipe()
                .atomic()
                .incr(&k, 1)
                .expire(&k, 120)
                .ignore()
                .query_async(&mut c)
                .await?;
            if n > limit {
                return Ok(Verdict::Deny {
                    reason: "requests per minute limit reached",
                    retry_after: left,
                });
            }
        }
        Ok(Verdict::Allow)
    }

    async fn add_tokens(&self, key_id: Uuid, tokens: i64) -> Result<()> {
        if tokens <= 0 {
            return Ok(());
        }
        let mut c = self.conn.clone();
        let (day, _) = day_bucket();
        let k = format!("hydrai:tok:{key_id}:{day}");
        let _: () = redis::pipe()
            .atomic()
            .incr(&k, tokens)
            .ignore()
            .expire(&k, 172_800)
            .ignore()
            .query_async(&mut c)
            .await?;
        Ok(())
    }
}

/// In-process limiter for tests and single-copy runs.
#[derive(Default)]
pub struct MemLimiter {
    rpm: Mutex<HashMap<(Uuid, i64), i64>>,
    tokens: Mutex<HashMap<(Uuid, String), i64>>,
}

#[async_trait]
impl Limiter for MemLimiter {
    async fn check(&self, key: &ApiKey) -> Result<Verdict> {
        if let Some(limit) = key.daily_token_limit {
            let (day, left) = day_bucket();
            if *self.tokens.lock().unwrap().get(&(key.id, day)).unwrap_or(&0) >= limit {
                return Ok(Verdict::Deny {
                    reason: "daily token limit reached",
                    retry_after: left,
                });
            }
        }
        if let Some(limit) = key.rpm_limit {
            let (minute, left) = minute_bucket();
            let mut g = self.rpm.lock().unwrap();
            let n = g.entry((key.id, minute)).or_insert(0);
            *n += 1;
            if *n > limit {
                return Ok(Verdict::Deny {
                    reason: "requests per minute limit reached",
                    retry_after: left,
                });
            }
        }
        Ok(Verdict::Allow)
    }

    async fn add_tokens(&self, key_id: Uuid, tokens: i64) -> Result<()> {
        let (day, _) = day_bucket();
        *self.tokens.lock().unwrap().entry((key_id, day)).or_insert(0) += tokens.max(0);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(rpm: Option<i64>, tokens: Option<i64>) -> ApiKey {
        ApiKey {
            rpm_limit: rpm,
            daily_token_limit: tokens,
            ..ApiKey::internal(Uuid::new_v4(), "t")
        }
    }

    #[tokio::test]
    async fn rpm_limit_denies_after_n_requests() {
        let l = MemLimiter::default();
        let k = key(Some(2), None);
        assert_eq!(l.check(&k).await.unwrap(), Verdict::Allow);
        assert_eq!(l.check(&k).await.unwrap(), Verdict::Allow);
        assert!(matches!(l.check(&k).await.unwrap(), Verdict::Deny { .. }));
    }

    #[tokio::test]
    async fn token_limit_denies_once_used_up() {
        let l = MemLimiter::default();
        let k = key(None, Some(100));
        assert_eq!(l.check(&k).await.unwrap(), Verdict::Allow);
        l.add_tokens(k.id, 100).await.unwrap();
        assert!(matches!(
            l.check(&k).await.unwrap(),
            Verdict::Deny {
                reason: "daily token limit reached",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn no_limits_means_always_allowed() {
        let l = MemLimiter::default();
        let k = key(None, None);
        for _ in 0..50 {
            assert_eq!(l.check(&k).await.unwrap(), Verdict::Allow);
        }
    }
}
