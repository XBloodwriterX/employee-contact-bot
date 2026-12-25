use std::fs;
use std::path::Path;

use rusqlite::Connection;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS employees (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    first_name TEXT NOT NULL,
    surname TEXT NOT NULL,
    first_name_norm TEXT NOT NULL,
    surname_norm TEXT NOT NULL,
    mobile TEXT,
    extension TEXT,
    department TEXT,
    hide_mobile INTEGER NOT NULL DEFAULT 0,
    hide_entirely INTEGER NOT NULL DEFAULT 0,
    synced_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_employees_mobile ON employees(mobile);
CREATE INDEX IF NOT EXISTS idx_employees_extension ON employees(extension);
CREATE INDEX IF NOT EXISTS idx_employees_name_norm ON employees(surname_norm, first_name_norm);

CREATE TABLE IF NOT EXISTS telegram_users (
    telegram_user_id INTEGER PRIMARY KEY,
    mobile TEXT NOT NULL,
    verified_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_telegram_users_mobile ON telegram_users(mobile);

CREATE TABLE IF NOT EXISTS audit_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    telegram_user_id INTEGER NOT NULL,
    sender_mobile TEXT NOT NULL,
    query_text TEXT NOT NULL,
    result_count INTEGER NOT NULL,
    rate_limited INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_audit_logs_mobile_created ON audit_logs(sender_mobile, created_at);
CREATE INDEX IF NOT EXISTS idx_audit_logs_created ON audit_logs(created_at);
"#;

/// Open (or create) the SQLite database at `path`, creating parent directories
/// if needed, and ensure the directory, verification, and audit schemas exist.
pub fn init_db(path: &str) -> Result<Connection, rusqlite::Error> {
    if path != ":memory:"
        && let Some(parent) = Path::new(path).parent()
        && !parent.as_os_str().is_empty()
        && let Err(err) = fs::create_dir_all(parent)
    {
        return Err(rusqlite::Error::InvalidPath(
            format!("{path}: {err}").into(),
        ));
    }

    let conn = Connection::open(path)?;
    conn.execute_batch(SCHEMA_SQL)?;
    ensure_employee_privacy_columns(&conn)?;
    Ok(conn)
}

/// Create an initialized in-memory SQLite database (primarily for tests).
pub fn init_in_memory() -> Result<Connection, rusqlite::Error> {
    init_db(":memory:")
}

/// Delete audit log entries older than `cutoff_ts` (Unix seconds).
pub fn prune_audit_logs(conn: &Connection, cutoff_ts: i64) -> Result<usize, rusqlite::Error> {
    conn.execute("DELETE FROM audit_logs WHERE created_at < ?1", [cutoff_ts])
}

/// Idempotently add GDPR privacy columns to pre-existing `employees` tables.
fn ensure_employee_privacy_columns(conn: &Connection) -> Result<(), rusqlite::Error> {
    let mut stmt = conn.prepare("PRAGMA table_info(employees)")?;
    let columns: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<_, _>>()?;

    if !columns.iter().any(|col| col == "hide_mobile") {
        conn.execute(
            "ALTER TABLE employees ADD COLUMN hide_mobile INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !columns.iter().any(|col| col == "hide_entirely") {
        conn.execute(
            "ALTER TABLE employees ADD COLUMN hide_entirely INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initializes_all_tables_and_columns() {
        let conn = init_in_memory().expect("in-memory db should initialize");

        for table in ["employees", "telegram_users", "audit_logs"] {
            let exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(exists, 1, "expected table {table} to exist");
        }
    }

    #[test]
    fn migrates_legacy_employees_table_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE employees (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                first_name TEXT NOT NULL,
                surname TEXT NOT NULL,
                first_name_norm TEXT NOT NULL,
                surname_norm TEXT NOT NULL,
                mobile TEXT,
                extension TEXT,
                department TEXT,
                synced_at TEXT NOT NULL
            );",
        )
        .unwrap();

        conn.execute_batch(SCHEMA_SQL).unwrap();
        ensure_employee_privacy_columns(&conn).unwrap();
        // Second pass must remain a no-op without error.
        ensure_employee_privacy_columns(&conn).unwrap();

        let mut stmt = conn.prepare("PRAGMA table_info(employees)").unwrap();
        let cols: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(cols.contains(&"hide_mobile".to_string()));
        assert!(cols.contains(&"hide_entirely".to_string()));
    }

    #[test]
    fn prunes_audit_logs_older_than_cutoff() {
        let conn = init_in_memory().unwrap();
        conn.execute(
            "INSERT INTO audit_logs (telegram_user_id, sender_mobile, query_text, result_count, rate_limited, created_at)
             VALUES (1, '+48601234567', 'old', 1, 0, 100),
                    (1, '+48601234567', 'boundary', 1, 0, 200),
                    (1, '+48601234567', 'new', 1, 0, 300)",
            [],
        )
        .unwrap();

        let deleted = prune_audit_logs(&conn, 200).unwrap();
        assert_eq!(deleted, 1);

        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 2);
    }
}
