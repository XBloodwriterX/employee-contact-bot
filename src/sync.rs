use std::fmt;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};

/// Summary of a directory sync run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncStats {
    pub total_rows: usize,
}

/// Errors that can occur while parsing or syncing the directory CSV.
#[derive(Debug)]
pub enum SyncError {
    Io(std::io::Error),
    Db(rusqlite::Error),
    Csv(String),
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "failed to read CSV file: {err}"),
            Self::Db(err) => write!(f, "database error during sync: {err}"),
            Self::Csv(msg) => write!(f, "invalid CSV data: {msg}"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<std::io::Error> for SyncError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<rusqlite::Error> for SyncError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Db(err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EmployeeRow {
    first_name: String,
    surname: String,
    first_name_norm: String,
    surname_norm: String,
    mobile: Option<String>,
    extension: Option<String>,
    department: Option<String>,
    hide_mobile: bool,
    hide_entirely: bool,
}

/// Replace the `employees` table contents atomically with records parsed from a CSV file.
pub fn sync_from_csv_file(conn: &mut Connection, path: &Path) -> Result<SyncStats, SyncError> {
    let content = fs::read_to_string(path)?;
    sync_from_csv_str(conn, &content)
}

/// Replace the `employees` table contents atomically with records parsed from CSV text.
pub fn sync_from_csv_str(conn: &mut Connection, csv_content: &str) -> Result<SyncStats, SyncError> {
    let rows = parse_csv_employees(csv_content)?;
    let synced_at = current_unix_timestamp().to_string();

    let tx = conn.transaction()?;
    tx.execute("DELETE FROM employees", [])?;

    {
        let mut stmt = tx.prepare(
            "INSERT INTO employees (
                first_name, surname, first_name_norm, surname_norm,
                mobile, extension, department, hide_mobile, hide_entirely, synced_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;

        for row in &rows {
            stmt.execute(params![
                row.first_name,
                row.surname,
                row.first_name_norm,
                row.surname_norm,
                row.mobile,
                row.extension,
                row.department,
                i64::from(row.hide_mobile),
                i64::from(row.hide_entirely),
                synced_at,
            ])?;
        }
    }

    tx.commit()?;

    Ok(SyncStats {
        total_rows: rows.len(),
    })
}

/// Strip Polish (and common Latin) diacritics and lowercase for normalized search.
pub fn normalize_name(input: &str) -> String {
    input
        .trim()
        .chars()
        .flat_map(|c| match c {
            'ą' | 'Ą' => ['a', '\0'],
            'ć' | 'Ć' => ['c', '\0'],
            'ę' | 'Ę' => ['e', '\0'],
            'ł' | 'Ł' => ['l', '\0'],
            'ń' | 'Ń' => ['n', '\0'],
            'ó' | 'Ó' => ['o', '\0'],
            'ś' | 'Ś' => ['s', '\0'],
            'ź' | 'Ź' | 'ż' | 'Ż' => ['z', '\0'],
            other => {
                let mut lower = other.to_lowercase();
                [lower.next().unwrap_or(other), '\0']
            }
        })
        .filter(|&c| c != '\0')
        .collect()
}

/// Normalize a mobile phone number into E.164 (`+48...` for 9-digit / `0048` Polish numbers).
pub fn normalize_mobile(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut digits = String::with_capacity(trimmed.len());
    let has_plus = trimmed.starts_with('+');
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        }
    }

    if digits.is_empty() {
        return None;
    }

    if has_plus {
        Some(format!("+{digits}"))
    } else if let Some(rest) = digits.strip_prefix("00") {
        Some(format!("+{rest}"))
    } else if digits.len() == 9 {
        Some(format!("+48{digits}"))
    } else {
        Some(format!("+{digits}"))
    }
}

fn parse_csv_employees(csv_content: &str) -> Result<Vec<EmployeeRow>, SyncError> {
    let records = parse_csv_records(csv_content)?;
    if records.is_empty() {
        return Err(SyncError::Csv("CSV input is empty (missing header row)".to_string()));
    }

    let headers: Vec<String> = records[0]
        .iter()
        .map(|h| h.trim().trim_start_matches('\u{feff}').to_lowercase())
        .collect();

    let col = |name: &str| -> Option<usize> { headers.iter().position(|h| h == name) };

    let first_name_idx = col("first_name")
        .ok_or_else(|| SyncError::Csv("missing required column 'first_name'".to_string()))?;
    let surname_idx = col("surname")
        .ok_or_else(|| SyncError::Csv("missing required column 'surname'".to_string()))?;
    let mobile_idx = col("mobile");
    let extension_idx = col("extension");
    let department_idx = col("department");
    let hide_mobile_idx = col("hide_mobile");
    let hide_entirely_idx = col("hide_entirely");

    let mut rows = Vec::with_capacity(records.len().saturating_sub(1));

    for (i, record) in records.iter().enumerate().skip(1) {
        let line_no = i + 1;
        if record.len() != headers.len() {
            return Err(SyncError::Csv(format!(
                "line {line_no}: expected {} columns, found {}",
                headers.len(),
                record.len()
            )));
        }

        let first_name = record[first_name_idx].trim().to_string();
        let surname = record[surname_idx].trim().to_string();
        if first_name.is_empty() || surname.is_empty() {
            return Err(SyncError::Csv(format!(
                "line {line_no}: first_name and surname must not be empty"
            )));
        }

        let mobile = mobile_idx.and_then(|idx| normalize_mobile(&record[idx]));
        let extension = extension_idx
            .map(|idx| record[idx].trim().to_string())
            .filter(|v| !v.is_empty());
        let department = department_idx
            .map(|idx| record[idx].trim().to_string())
            .filter(|v| !v.is_empty());
        let hide_mobile = hide_mobile_idx
            .map(|idx| parse_bool_flag(&record[idx], line_no, "hide_mobile"))
            .transpose()?
            .unwrap_or(false);
        let hide_entirely = hide_entirely_idx
            .map(|idx| parse_bool_flag(&record[idx], line_no, "hide_entirely"))
            .transpose()?
            .unwrap_or(false);

        rows.push(EmployeeRow {
            first_name_norm: normalize_name(&first_name),
            surname_norm: normalize_name(&surname),
            first_name,
            surname,
            mobile,
            extension,
            department,
            hide_mobile,
            hide_entirely,
        });
    }

    Ok(rows)
}

fn parse_bool_flag(raw: &str, line_no: usize, column: &str) -> Result<bool, SyncError> {
    match raw.trim().to_lowercase().as_str() {
        "" | "0" | "false" | "no" | "nie" | "f" | "n" => Ok(false),
        "1" | "true" | "yes" | "tak" | "t" | "y" => Ok(true),
        other => Err(SyncError::Csv(format!(
            "line {line_no}: invalid boolean '{other}' in column '{column}'"
        ))),
    }
}

fn parse_csv_records(input: &str) -> Result<Vec<Vec<String>>, SyncError> {
    let mut records = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' if field.is_empty() => {
                    in_quotes = true;
                }
                ',' => {
                    row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    if !(row.len() == 1 && row[0].is_empty()) {
                        records.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    if !(row.len() == 1 && row[0].is_empty()) {
                        records.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                _ => field.push(ch),
            }
        }
    }

    if in_quotes {
        return Err(SyncError::Csv("unterminated quoted field".to_string()));
    }

    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        records.push(row);
    }

    Ok(records)
}

fn current_unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_in_memory;

    #[test]
    fn normalizes_polish_diacritics_and_mobiles() {
        assert_eq!(normalize_name("Łukasz"), "lukasz");
        assert_eq!(normalize_name("Żółć-Śliwińska"), "zolc-sliwinska");
        assert_eq!(normalize_mobile("601 234 567"), Some("+48601234567".to_string()));
        assert_eq!(normalize_mobile("0048601234567"), Some("+48601234567".to_string()));
        assert_eq!(normalize_mobile("+48 601-234-567"), Some("+48601234567".to_string()));
        assert_eq!(normalize_mobile("   "), None);
    }

    #[test]
    fn syncs_debug_csv_with_10_rows() {
        let mut conn = init_in_memory().expect("in-memory db should initialize");
        let debug_csv = include_str!("../data/directory.debug.csv");

        let stats = sync_from_csv_str(&mut conn, debug_csv).expect("debug CSV should sync");
        assert_eq!(stats.total_rows, 10);

        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM employees", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 10);

        let (norm_first, norm_last, mobile): (String, String, Option<String>) = conn
            .query_row(
                "SELECT first_name_norm, surname_norm, mobile FROM employees WHERE extension = '1002'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(norm_first, "lukasz");
        assert_eq!(norm_last, "sliwinski");
        assert_eq!(mobile.as_deref(), Some("+48602345678"));
    }

    #[test]
    fn failed_sync_preserves_existing_directory() {
        let mut conn = init_in_memory().unwrap();
        let valid_csv = "first_name,surname,mobile,extension,department\nJan,Kowalski,+48601234567,1001,IT\n";
        sync_from_csv_str(&mut conn, valid_csv).unwrap();

        let bad_csv = "first_name,surname,mobile\n,NoFirstName,601234567\n";
        assert!(sync_from_csv_str(&mut conn, bad_csv).is_err());

        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM employees", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn parses_optional_privacy_flags_and_rejects_invalid_booleans() {
        let mut conn = init_in_memory().unwrap();
        let csv = "\
first_name,surname,mobile,extension,department,hide_mobile,hide_entirely
Jan,Kowalski,+48601234567,1001,IT,true,false
Anna,Nowak,+48602345678,1002,HR,nie,tak
Piotr,Kowal,+48603456789,1003,Ops,,0
";
        let stats = sync_from_csv_str(&mut conn, csv).unwrap();
        assert_eq!(stats.total_rows, 3);

        let flags: Vec<(String, i64, i64)> = conn
            .prepare("SELECT first_name, hide_mobile, hide_entirely FROM employees ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();

        assert_eq!(
            flags,
            vec![
                ("Jan".to_string(), 1, 0),
                ("Anna".to_string(), 0, 1),
                ("Piotr".to_string(), 0, 0),
            ]
        );

        let bad_csv = "\
first_name,surname,hide_mobile
Jan,Kowalski,maybe
";
        let err = sync_from_csv_str(&mut conn, bad_csv).unwrap_err();
        assert!(err.to_string().contains("hide_mobile"));
    }
}
