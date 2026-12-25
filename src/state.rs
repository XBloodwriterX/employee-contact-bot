use std::sync::{Arc, Mutex};

use rusqlite::Connection;

use crate::db;
use crate::service::PolicyConfig;

/// Shared application state passed to Axum route handlers and Telegram dispatch handlers.
#[derive(Clone)]
pub struct AppState {
    pub service_name: &'static str,
    pub version: &'static str,
    pub db: Arc<Mutex<Connection>>,
    pub policy: PolicyConfig,
}

impl AppState {
    /// Create a new `AppState` backed by the given shared SQLite connection and policy.
    pub fn new(db: Arc<Mutex<Connection>>, policy: PolicyConfig) -> Self {
        Self {
            service_name: env!("CARGO_PKG_NAME"),
            version: env!("CARGO_PKG_VERSION"),
            db,
            policy,
        }
    }

    /// Create an `AppState` backed by an initialized in-memory SQLite database.
    pub fn in_memory() -> Result<Self, rusqlite::Error> {
        let conn = db::init_in_memory()?;
        Ok(Self::new(Arc::new(Mutex::new(conn)), PolicyConfig::default()))
    }
}
