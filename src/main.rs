use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use base64::Engine;
use rand::RngCore;
use tracing_subscriber::EnvFilter;

use hydrai::app::{self, AppState};
use hydrai::config::Config;
use hydrai::limits::ValkeyLimiter;
use hydrai::store::{PgStore, Store};

fn print_new_secrets() {
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    let mut token = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut token);
    println!("HYDRAI_SECRET_KEY={}", base64::engine::general_purpose::STANDARD.encode(key));
    println!("HYDRAI_ADMIN_TOKEN={}", hex::encode(token));
    let mut runner = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut runner);
    println!("HYDRAI_RUNNER_TOKEN={}", hex::encode(runner));
}

/// Used by the container health check (the image has no curl).
async fn healthcheck() -> Result<()> {
    let port = std::env::var("HYDRAI_PORT").unwrap_or_else(|_| "7733".into());
    let resp = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}/healthz"))
        .timeout(Duration::from_secs(3))
        .send()
        .await?;
    anyhow::ensure!(resp.status().is_success(), "unhealthy: {}", resp.status());
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

#[tokio::main]
async fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("gen-secrets") => {
            print_new_secrets();
            return Ok(());
        }
        Some("healthcheck") => return healthcheck().await,
        Some("runner") => {
            tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::try_from_env("HYDRAI_LOG").unwrap_or_else(|_| EnvFilter::new("hydrai=info,warn")))
                .init();
            return hydrai::runner::serve().await;
        }
        Some("docker-helper") => {
            tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::try_from_env("HYDRAI_LOG").unwrap_or_else(|_| EnvFilter::new("hydrai=info,warn")))
                .init();
            return hydrai::docker_helper::serve().await;
        }
        Some("projects") => {
            tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::try_from_env("HYDRAI_LOG").unwrap_or_else(|_| EnvFilter::new("hydrai=info,warn")))
                .init();
            return hydrai::workshop::serve().await;
        }
        Some("--version") | Some("version") => {
            println!("hydrai {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => {}
    }

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_env("HYDRAI_LOG").unwrap_or_else(|_| EnvFilter::new("hydrai=info,warn")))
        .init();

    let cfg = Config::from_env()?;
    let store = Arc::new(PgStore::connect(&cfg.database_url, cfg.secret_key).await?);
    let limiter = Arc::new(ValkeyLimiter::connect(&cfg.valkey_url).await?);
    let state = AppState::new(store.clone(), limiter, cfg.admin_token.clone());
    hydrai::channels::start_all(&state).await;
    tokio::spawn(hydrai::money_api::alert_loop(state.clone()));

    tokio::spawn(hydrai::projects::keep(state.clone()));

    // Stay on the networks of model servers running in Docker here.
    let keeper = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(120));
        loop {
            tick.tick().await;
            hydrai::discover::keep_docker_providers(&keeper).await;
        }
    });

    // New models of the AI subscriptions are added by themselves, every 6 hours.
    let finder = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(6 * 3600));
        loop {
            tick.tick().await;
            hydrai::discover::add_new_subscription_models(&finder).await;
        }
    });

    // Delete request logs past the retention window, every 6 hours.
    let retention = cfg.log_retention_days;
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(6 * 3600));
        loop {
            tick.tick().await;
            match store.prune_logs(retention).await {
                Ok(n) if n > 0 => tracing::info!(deleted = n, "pruned old request logs"),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "log pruning failed"),
            }
        }
    });

    hydrai::desks::keep_tidy(state.clone());
    // Files between agents are kept for a day.
    let files = state.files.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(900));
        loop {
            tick.tick().await;
            files.prune().await;
        }
    });

    // The front door has its own port and its own few addresses: whoever can
    // reach it can't reach the dashboard, the models or the keys.
    let door = tokio::net::TcpListener::bind(format!("{}:{}", cfg.bind, cfg.door_port)).await?;
    let door_app = hydrai::door::router(state.clone());
    tokio::spawn(async move {
        if let Err(e) = axum::serve(door, door_app).await {
            tracing::error!(error = %e, "the front door stopped");
        }
    });

    let addr = format!("{}:{}", cfg.bind, cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(%addr, version = env!("CARGO_PKG_VERSION"), "hydrai is listening");
    axum::serve(listener, app::router(state, cfg.max_body_bytes))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}
