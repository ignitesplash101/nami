use std::env;
use std::net::SocketAddr;
use std::sync::Arc;

use nami_core::config::load_config;
use nami_server::logging::{emit_json_log, install_tracing_subscriber};
use nami_server::{background_warm, build_production_state, build_router};
use serde_json::{Map, Value};
use tokio::net::TcpListener;

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!("Failed to install Ctrl+C handler: {err}");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::warn!("Failed to install SIGTERM handler: {err}");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }

    emit_json_log("INFO", "nami.server", "shutdown signal received", None);
}

#[tokio::main]
async fn main() {
    let config = match load_config() {
        Ok(cfg) => cfg,
        Err(err) => {
            emit_json_log(
                "ERROR",
                "nami.server",
                &format!("Failed to load configuration: {err}"),
                None,
            );
            std::process::exit(1);
        }
    };
    install_tracing_subscriber(&config.log_level);

    let state = match build_production_state(config.clone()) {
        Ok(st) => st,
        Err(err) => {
            emit_json_log(
                "ERROR",
                "nami.server",
                &format!("Failed to initialize server state: {err}"),
                None,
            );
            std::process::exit(1);
        }
    };

    let port: u16 = env::var("PORT")
        .ok()
        .and_then(|raw| raw.trim().parse::<u16>().ok())
        .unwrap_or(8080);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));

    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(err) => {
            emit_json_log(
                "ERROR",
                "nami.server",
                &format!("Failed to bind {addr}: {err}"),
                None,
            );
            std::process::exit(1);
        }
    };

    // Spawn background warm ONLY after port bind succeeds so startup probes
    // respond immediately while caches warm concurrently.
    let warm_deps = Arc::clone(&state.deps);
    tokio::spawn(background_warm(warm_deps));

    let mut extra = Map::new();
    extra.insert("addr".to_string(), Value::String(addr.to_string()));
    extra.insert(
        "environment".to_string(),
        Value::String(config.environment.clone()),
    );
    emit_json_log("INFO", "nami.server", "nami-server listening", Some(extra));

    let router = build_router(state);
    let result = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;
    nami_server::mcp::drain_discovery_audits().await;
    if let Err(err) = result {
        emit_json_log(
            "ERROR",
            "nami.server",
            &format!("HTTP server terminated with error: {err}"),
            None,
        );
        std::process::exit(1);
    }
}
