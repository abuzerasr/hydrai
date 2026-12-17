//! Settings from environment variables. Secrets come only from the environment.

use anyhow::{bail, Context, Result};

#[derive(Clone)]
pub struct Config {
    pub bind: String,
    pub port: u16,
    /// The front door for cloud AI apps listens here (see `door.rs`).
    pub door_port: u16,
    pub database_url: String,
    pub valkey_url: String,
    /// 32 bytes, used to encrypt provider secrets at rest.
    pub secret_key: [u8; 32],
    pub admin_token: String,
    pub log_retention_days: i64,
    pub max_body_bytes: usize,
}

impl std::fmt::Debug for Config {
    // Never print secrets, even in debug output.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("bind", &self.bind)
            .field("port", &self.port)
            .field("log_retention_days", &self.log_retention_days)
            .field("max_body_bytes", &self.max_body_bytes)
            .finish_non_exhaustive()
    }
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let secret_b64 = var("HYDRAI_SECRET_KEY").context("HYDRAI_SECRET_KEY is required (32 random bytes, base64)")?;
        let secret_key = crate::crypto::parse_secret_key(&secret_b64)?;
        let admin_token = var("HYDRAI_ADMIN_TOKEN").context("HYDRAI_ADMIN_TOKEN is required")?;
        if admin_token.len() < 24 {
            bail!("HYDRAI_ADMIN_TOKEN must be at least 24 characters");
        }
        Ok(Config {
            bind: var("HYDRAI_BIND").unwrap_or_else(|| "0.0.0.0".into()),
            port: var("HYDRAI_PORT")
                .map(|p| p.parse())
                .transpose()
                .context("HYDRAI_PORT")?
                .unwrap_or(7733),
            door_port: var("HYDRAI_DOOR_LISTEN")
                .map(|p| p.parse())
                .transpose()
                .context("HYDRAI_DOOR_LISTEN")?
                .unwrap_or(7744),
            database_url: var("HYDRAI_DATABASE_URL").context("HYDRAI_DATABASE_URL is required")?,
            valkey_url: var("HYDRAI_VALKEY_URL").context("HYDRAI_VALKEY_URL is required")?,
            secret_key,
            admin_token,
            log_retention_days: var("HYDRAI_LOG_RETENTION_DAYS")
                .map(|d| d.parse())
                .transpose()
                .context("HYDRAI_LOG_RETENTION_DAYS")?
                .unwrap_or(90),
            max_body_bytes: var("HYDRAI_MAX_BODY_MB")
                .map(|d| d.parse::<usize>())
                .transpose()
                .context("HYDRAI_MAX_BODY_MB")?
                .unwrap_or(20)
                * 1024
                * 1024,
        })
    }
}
