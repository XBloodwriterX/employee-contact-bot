use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::signal;
use tokio::sync::watch;
use tracing::{error, info};

use crate::config::Config;
use crate::db;
use crate::service::PolicyConfig;
use crate::state::AppState;
use crate::sync;
use crate::telegram;

/// Response payload returned by the `/health` endpoint.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct HealthResponse {
    pub status: &'static str,
    pub service: &'static str,
    pub version: &'static str,
}

/// Build the Axum application router with all registered routes and shared state.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .with_state(state)
}

async fn health_handler(State(state): State<AppState>) -> (StatusCode, Json<HealthResponse>) {
    (
        StatusCode::OK,
        Json(HealthResponse {
            status: "ok",
            service: state.service_name,
            version: state.version,
        }),
    )
}

/// Bind the TCP listener and run both the Axum `/health` server and the `teloxide`
/// long-polling dispatcher until a shutdown signal is received.
pub async fn run(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    let addr = config.socket_addr()?;
    let bot = telegram::build_bot(&config)?;
    let mut conn = db::init_db(&config.db_path)?;

    let pruned = prune_expired_audit_logs(&conn, config.audit_retention_days)?;
    if pruned > 0 {
        info!(pruned, "initial audit log pruning completed");
    }

    if let Some(csv_path) = &config.directory_csv_path {
        let stats = sync::sync_from_csv_file(&mut conn, Path::new(csv_path))?;
        info!(
            path = %csv_path,
            total_rows = stats.total_rows,
            "initial directory sync completed"
        );
    }

    let db = Arc::new(Mutex::new(conn));

    spawn_periodic_maintenance(
        Arc::clone(&db),
        config.directory_csv_path.as_ref().map(PathBuf::from),
        config.sync_interval_secs,
        config.audit_retention_days,
    );

    let policy = PolicyConfig::from(&config);
    let state = AppState::new(db, policy);
    let app = build_router(state.clone());

    let listener = TcpListener::bind(addr).await?;
    info!(%addr, "listening for incoming HTTP requests");

    let mut dispatcher = telegram::build_dispatcher(bot, state);
    let tg_shutdown = dispatcher.shutdown_token();

    let (tx, mut rx_axum) = watch::channel(false);
    let shutdown_tx = Arc::new(tx);
    let mut rx_tg = shutdown_tx.subscribe();

    info!("starting Telegram long-polling dispatcher");
    let tg_task = tokio::spawn(async move {
        dispatcher.dispatch().await;
    });

    let shutdown_tx_sig = Arc::clone(&shutdown_tx);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = shutdown_tx_sig.send(true);
    });

    tokio::spawn(async move {
        while !*rx_tg.borrow() {
            if rx_tg.changed().await.is_err() {
                return;
            }
        }
        for _ in 0..20 {
            match tg_shutdown.shutdown() {
                Ok(fut) => {
                    fut.await;
                    return;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    });

    let serve_result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            while !*rx_axum.borrow() {
                if rx_axum.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;

    let _ = shutdown_tx.send(true);
    let _ = tg_task.await;
    serve_result?;

    Ok(())
}

fn spawn_periodic_maintenance(
    db: Arc<Mutex<rusqlite::Connection>>,
    csv_path: Option<PathBuf>,
    sync_interval_secs: u64,
    audit_retention_days: u32,
) {
    let (active_csv_path, interval_secs) = match (csv_path, sync_interval_secs) {
        (Some(path), secs) if secs > 0 => (Some(path), secs),
        _ => (None, 3600),
    };

    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
        // Skip the immediate first tick since initial sync/pruning already ran at startup.
        interval.tick().await;

        loop {
            interval.tick().await;
            let db_clone = Arc::clone(&db);
            let path_clone = active_csv_path.clone();

            let result = tokio::task::spawn_blocking(move || -> Result<(Option<sync::SyncStats>, usize), String> {
                let mut conn = db_clone
                    .lock()
                    .map_err(|_| "database mutex poisoned".to_string())?;
                let stats = match &path_clone {
                    Some(path) => Some(
                        sync::sync_from_csv_file(&mut conn, path).map_err(|err| err.to_string())?,
                    ),
                    None => None,
                };
                let pruned = prune_expired_audit_logs(&conn, audit_retention_days)
                    .map_err(|err| err.to_string())?;
                Ok((stats, pruned))
            })
            .await;

            match result {
                Ok(Ok((Some(stats), pruned))) => info!(
                    path = %active_csv_path.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
                    total_rows = stats.total_rows,
                    pruned,
                    "periodic directory sync and audit pruning completed"
                ),
                Ok(Ok((None, pruned))) if pruned > 0 => info!(
                    pruned,
                    "periodic audit log pruning completed"
                ),
                Ok(Ok((None, _))) => {}
                Ok(Err(err)) => error!(%err, "periodic maintenance task failed"),
                Err(err) => error!(%err, "periodic maintenance task panicked"),
            }
        }
    });
}

fn prune_expired_audit_logs(
    conn: &rusqlite::Connection,
    retention_days: u32,
) -> Result<usize, rusqlite::Error> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    let retention_secs = i64::from(retention_days).saturating_mul(86_400);
    db::prune_audit_logs(conn, now.saturating_sub(retention_secs))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => info!("received Ctrl+C, shutting down"),
        _ = terminate => info!("received SIGTERM, shutting down"),
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn health_endpoint_returns_ok_json() {
        let app = build_router(AppState::in_memory().unwrap());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], "ok");
        assert_eq!(json["service"], "employee-contact-bot");
        assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
    }

    #[tokio::test]
    async fn unknown_route_returns_not_found() {
        let app = build_router(AppState::in_memory().unwrap());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/does-not-exist")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
