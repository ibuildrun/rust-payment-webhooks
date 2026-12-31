use std::sync::Arc;

use rust_payment_webhooks::build_router;
use rust_payment_webhooks::config::Config;
use rust_payment_webhooks::metrics::Metrics;
use rust_payment_webhooks::state::AppState;
use rust_payment_webhooks::store::Ledger;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .with_ansi(false)
        .init();

    let cfg = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    let state = AppState {
        ledger: Arc::new(Ledger::new()),
        secret: Arc::new(cfg.webhook_secret.into_bytes()),
        metrics: Arc::new(Metrics::new()),
        max_body_bytes: cfg.max_body_bytes,
    };
    let app = build_router(state);
    let listener = match TcpListener::bind(&cfg.bind_addr).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("cannot bind {}: {err}", cfg.bind_addr);
            std::process::exit(1);
        }
    };
    tracing::info!(addr = %cfg.bind_addr, "payment webhook service listening");
    if let Err(err) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        eprintln!("server error: {err}");
        std::process::exit(1);
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received");
}
