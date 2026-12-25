use std::collections::HashMap;

use rusqlite::{Connection, params};

use crate::sync;

/// Single employee contact record returned by directory search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmployeeMatch {
    pub first_name: String,
    pub surname: String,
    pub first_name_norm: String,
    pub surname_norm: String,
    pub mobile: Option<String>,
    pub extension: Option<String>,
    pub department: Option<String>,
    pub hide_mobile: bool,
}

/// Auto-detected directory lookup query type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedQuery {
    Extension(String),
    Mobile(String),
    Name(Vec<String>),
    Unrecognized,
}

/// Classify an incoming user query automatically as a name/surname, extension,
/// or mobile number lookup without requiring explicit search flags.
pub fn parse_query(raw: &str) -> ParsedQuery {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedQuery::Unrecognized;
    }

    if trimmed.chars().any(char::is_alphabetic) {
        let tokens: Vec<String> = trimmed
            .split_whitespace()
            .map(sync::normalize_name)
            .filter(|t| !t.is_empty())
            .collect();

        if tokens.is_empty() || !tokens.iter().any(|t| t.chars().any(char::is_alphanumeric)) {
            return ParsedQuery::Unrecognized;
        }
        return ParsedQuery::Name(tokens);
    }

    if !trimmed
        .chars()
        .all(|c| c.is_ascii_digit() || c.is_ascii_whitespace() || matches!(c, '+' | '-' | '(' | ')'))
    {
        return ParsedQuery::Unrecognized;
    }

    let has_plus = trimmed.starts_with('+');
    // Reject '+' anywhere after the leading prefix.
    if trimmed.chars().skip(usize::from(has_plus)).any(|c| c == '+') {
        return ParsedQuery::Unrecognized;
    }

    let digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return ParsedQuery::Unrecognized;
    }

    if !has_plus
        && trimmed
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_ascii_whitespace())
        && (2..=5).contains(&digits.len())
    {
        return ParsedQuery::Extension(digits);
    }

    let is_mobile_shape = (!has_plus && digits.len() == 9)
        || (!has_plus && digits.starts_with("00") && digits.len() >= 9)
        || (!has_plus && digits.len() == 11 && digits.starts_with("48"))
        || (has_plus && digits.len() >= 7);

    if is_mobile_shape && let Some(normalized) = sync::normalize_mobile(trimmed) {
        return ParsedQuery::Mobile(normalized);
    }

    ParsedQuery::Unrecognized
}

/// Search the `employees` table according to `query`, enforcing GDPR visibility flags.
pub fn search_employees(
    conn: &Connection,
    query: &ParsedQuery,
) -> Result<Vec<EmployeeMatch>, rusqlite::Error> {
    match query {
        ParsedQuery::Unrecognized => Ok(Vec::new()),
        ParsedQuery::Extension(ext) => {
            let mut stmt = conn.prepare(
                "SELECT first_name, surname, first_name_norm, surname_norm,
                        mobile, extension, department, hide_mobile
                 FROM employees
                 WHERE hide_entirely = 0 AND extension = ?1
                 ORDER BY surname_norm ASC, first_name_norm ASC, id ASC",
            )?;
            let rows = stmt.query_map([ext], row_to_match)?;
            rows.collect()
        }
        ParsedQuery::Mobile(mobile) => {
            // Exclude rows with `hide_mobile = 1` so hidden numbers cannot be reverse-looked up.
            let mut stmt = conn.prepare(
                "SELECT first_name, surname, first_name_norm, surname_norm,
                        mobile, extension, department, hide_mobile
                 FROM employees
                 WHERE hide_entirely = 0 AND hide_mobile = 0 AND mobile = ?1
                 ORDER BY surname_norm ASC, first_name_norm ASC, id ASC",
            )?;
            let rows = stmt.query_map([mobile], row_to_match)?;
            rows.collect()
        }
        ParsedQuery::Name(tokens) => search_by_name(conn, tokens),
    }
}

fn search_by_name(
    conn: &Connection,
    tokens: &[String],
) -> Result<Vec<EmployeeMatch>, rusqlite::Error> {
    match tokens {
        [] => Ok(Vec::new()),
        [t0] => {
            let pat0 = prefix_like(t0);
            let mut stmt = conn.prepare(
                "SELECT first_name, surname, first_name_norm, surname_norm,
                        mobile, extension, department, hide_mobile
                 FROM employees
                 WHERE hide_entirely = 0
                   AND (surname_norm LIKE ?1 ESCAPE '\\' OR first_name_norm LIKE ?1 ESCAPE '\\')
                 ORDER BY (surname_norm = ?2) DESC,
                          (surname_norm LIKE ?1 ESCAPE '\\') DESC,
                          surname_norm ASC,
                          first_name_norm ASC,
                          id ASC",
            )?;
            let rows = stmt.query_map(params![pat0, t0], row_to_match)?;
            rows.collect()
        }
        [t0, t1] => {
            let pat0 = prefix_like(t0);
            let pat1 = prefix_like(t1);
            let mut stmt = conn.prepare(
                "SELECT first_name, surname, first_name_norm, surname_norm,
                        mobile, extension, department, hide_mobile
                 FROM employees
                 WHERE hide_entirely = 0
                   AND (
                       (first_name_norm LIKE ?1 ESCAPE '\\' AND surname_norm LIKE ?2 ESCAPE '\\')
                       OR (surname_norm LIKE ?1 ESCAPE '\\' AND first_name_norm LIKE ?2 ESCAPE '\\')
                   )
                 ORDER BY surname_norm ASC, first_name_norm ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![pat0, pat1], row_to_match)?;
            rows.collect()
        }
        many => {
            let left_first = prefix_like(&many[0]);
            let left_rest = prefix_like(&many[1..].join(" "));
            let right_rest = prefix_like(&many[..many.len() - 1].join(" "));
            let right_last = prefix_like(&many[many.len() - 1]);

            let mut stmt = conn.prepare(
                "SELECT first_name, surname, first_name_norm, surname_norm,
                        mobile, extension, department, hide_mobile
                 FROM employees
                 WHERE hide_entirely = 0
                   AND (
                       (first_name_norm LIKE ?1 ESCAPE '\\' AND surname_norm LIKE ?2 ESCAPE '\\')
                       OR (surname_norm LIKE ?1 ESCAPE '\\' AND first_name_norm LIKE ?2 ESCAPE '\\')
                       OR (first_name_norm LIKE ?3 ESCAPE '\\' AND surname_norm LIKE ?4 ESCAPE '\\')
                       OR (surname_norm LIKE ?3 ESCAPE '\\' AND first_name_norm LIKE ?4 ESCAPE '\\')
                   )
                 ORDER BY surname_norm ASC, first_name_norm ASC, id ASC",
            )?;
            let rows = stmt.query_map(
                params![left_first, left_rest, right_rest, right_last],
                row_to_match,
            )?;
            rows.collect()
        }
    }
}

fn row_to_match(row: &rusqlite::Row<'_>) -> Result<EmployeeMatch, rusqlite::Error> {
    let hide_mobile_int: i64 = row.get(7)?;
    Ok(EmployeeMatch {
        first_name: row.get(0)?,
        surname: row.get(1)?,
        first_name_norm: row.get(2)?,
        surname_norm: row.get(3)?,
        mobile: row.get(4)?,
        extension: row.get(5)?,
        department: row.get(6)?,
        hide_mobile: hide_mobile_int != 0,
    })
}

fn escape_like(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            other => escaped.push(other),
        }
    }
    escaped
}

fn prefix_like(token: &str) -> String {
    format!("{}%", escape_like(token))
}

/// Format directory search matches into a compact Telegram message preserving
/// Polish diacritics, disambiguating identical full names by department, and
/// capping displayed entries to 3 lines.
pub fn format_matches(matches: &[EmployeeMatch]) -> String {
    if matches.is_empty() {
        return "Brak wyników".to_string();
    }

    // Count across ALL matches before truncating to 3 so disambiguation still
    // triggers when duplicates fall across or within the visible slice.
    let mut full_name_counts: HashMap<(&str, &str), usize> = HashMap::new();
    for m in matches {
        *full_name_counts
            .entry((m.first_name_norm.as_str(), m.surname_norm.as_str()))
            .or_insert(0) += 1;
    }

    let mut lines = Vec::with_capacity(matches.len().min(3));
    for m in matches.iter().take(3) {
        let mut line = format!("{} {}", m.first_name, m.surname);
        let is_duplicate = full_name_counts
            .get(&(m.first_name_norm.as_str(), m.surname_norm.as_str()))
            .copied()
            .unwrap_or(0)
            > 1;

        if is_duplicate && let Some(dept) = &m.department {
            line.push_str(&format!(" ({dept})"));
        }

        if !m.hide_mobile && let Some(mobile) = &m.mobile {
            line.push_str(&format!(", kom {mobile}"));
        }

        if let Some(ext) = &m.extension {
            line.push_str(&format!(", wew {ext}"));
        }

        lines.push(line);
    }

    let mut reply = lines.join("\n");
    if matches.len() > 3 {
        reply.push_str(&format!("\n+{} more, be more specific", matches.len() - 3));
    }
    reply
}

/// Return concise Polish help instructions for the bot.
pub fn format_help() -> &'static str {
    "Wyszukiwarka kontaktów pracowniczych.\n\
     Wyślij wiadomość, aby znaleźć współpracownika:\n\
     • Imię i/lub nazwisko (dowolna kolejność, bez polskich znaków, np. Kowalski, jan kow)\n\
     • Numer wewnętrzny (2-5 cyfr, np. 1001)\n\
     • Numer komórkowy (np. 601234567 lub +48601234567)\n\
     Komendy: /help, POMOC, HELP"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_in_memory;
    use crate::sync::sync_from_csv_str;

    fn seed_debug_db() -> Connection {
        let mut conn = init_in_memory().unwrap();
        let debug_csv = include_str!("../data/directory.debug.csv");
        sync_from_csv_str(&mut conn, debug_csv).unwrap();
        conn
    }

    #[test]
    fn parses_extension_mobile_name_and_unrecognized_queries() {
        assert_eq!(parse_query("1001"), ParsedQuery::Extension("1001".into()));
        assert_eq!(parse_query(" 12 "), ParsedQuery::Extension("12".into()));
        assert_eq!(parse_query("12345"), ParsedQuery::Extension("12345".into()));
        assert_eq!(parse_query("1"), ParsedQuery::Unrecognized);
        assert_eq!(parse_query("123456"), ParsedQuery::Unrecognized);

        assert_eq!(
            parse_query("601 234 567"),
            ParsedQuery::Mobile("+48601234567".into())
        );
        assert_eq!(
            parse_query("0048601234567"),
            ParsedQuery::Mobile("+48601234567".into())
        );
        assert_eq!(
            parse_query("+48 601-234-567"),
            ParsedQuery::Mobile("+48601234567".into())
        );

        assert_eq!(
            parse_query("Łukasz Śliwiński"),
            ParsedQuery::Name(vec!["lukasz".into(), "sliwinski".into()])
        );
        assert_eq!(parse_query("%"), ParsedQuery::Unrecognized);
        assert_eq!(parse_query("   "), ParsedQuery::Unrecognized);
        assert_eq!(parse_query("123+456789"), ParsedQuery::Unrecognized);
    }

    #[test]
    fn searches_extensions_and_mobiles_against_debug_csv() {
        let conn = seed_debug_db();

        let ext_matches = search_employees(&conn, &parse_query("1001")).unwrap();
        assert_eq!(
            format_matches(&ext_matches),
            "Jan Kowalski, kom +48601234567, wew 1001"
        );

        let no_mobile = search_employees(&conn, &parse_query("1010")).unwrap();
        assert_eq!(format_matches(&no_mobile), "Ewa Zielińska, wew 1010");

        for mob in ["601 234 567", "0048601234567", "+48601234567"] {
            let matches = search_employees(&conn, &parse_query(mob)).unwrap();
            assert_eq!(
                format_matches(&matches),
                "Jan Kowalski, kom +48601234567, wew 1001"
            );
        }
    }

    #[test]
    fn searches_names_with_diacritic_insensitivity_and_order_flexibility() {
        let conn = seed_debug_db();

        for q in ["lukasz", "sliw", "Śliwiński Łukasz", "sliwinski luk"] {
            let matches = search_employees(&conn, &parse_query(q)).unwrap();
            assert_eq!(
                format_matches(&matches),
                "Łukasz Śliwiński, kom +48602345678, wew 1002",
                "failed for query {q}"
            );
        }

        let zuk = search_employees(&conn, &parse_query("Zuk")).unwrap();
        assert_eq!(
            format_matches(&zuk),
            "Anna Żukowska, kom +48603456789, wew 1003"
        );

        let cwik = search_employees(&conn, &parse_query("ćwik")).unwrap();
        assert_eq!(
            format_matches(&cwik),
            "Piotr Ćwikliński, kom +48604567890, wew 1004"
        );

        for q in ["Jan Kowalski", "Kowalski Jan", "k jan"] {
            let matches = search_employees(&conn, &parse_query(q)).unwrap();
            assert_eq!(
                format_matches(&matches),
                "Jan Kowalski, kom +48601234567, wew 1001",
                "failed for query {q}"
            );
        }
    }

    #[test]
    fn blocks_sql_like_wildcard_injection() {
        let conn = seed_debug_db();
        for payload in ["%", "_", "a%", "k_w"] {
            let matches = search_employees(&conn, &parse_query(payload)).unwrap();
            assert_eq!(format_matches(&matches), "Brak wyników", "for {payload}");
        }
    }

    #[test]
    fn disambiguates_duplicate_names_and_caps_at_three_results() {
        let conn = seed_debug_db();
        let nowak = search_employees(&conn, &parse_query("Marek Nowak")).unwrap();
        assert_eq!(
            format_matches(&nowak),
            "Marek Nowak (IT), kom +48606789012, wew 1006\n\
             Marek Nowak (Produkcja), kom +48607890123, wew 1007"
        );

        let mut many_conn = init_in_memory().unwrap();
        let csv = "\
first_name,surname,mobile,extension,department
Adam,Kowalski,+48600000001,1001,IT
Bartosz,Kowalski,+48600000002,1002,HR
Cezary,Kowalski,+48600000003,1003,Ops
Damian,Kowalski,+48600000004,1004,Sales
Eryk,Kowalski,+48600000005,1005,Legal
";
        sync_from_csv_str(&mut many_conn, csv).unwrap();

        let matches = search_employees(&many_conn, &parse_query("Kowalski")).unwrap();
        assert_eq!(matches.len(), 5);
        assert_eq!(
            format_matches(&matches),
            "Adam Kowalski, kom +48600000001, wew 1001\n\
             Bartosz Kowalski, kom +48600000002, wew 1002\n\
             Cezary Kowalski, kom +48600000003, wew 1003\n\
             +2 more, be more specific"
        );
    }

    #[test]
    fn enforces_hide_mobile_and_hide_entirely_privacy_flags() {
        let mut conn = init_in_memory().unwrap();
        let csv = "\
first_name,surname,mobile,extension,department,hide_mobile,hide_entirely
Jan,Kowalski,+48601234567,1001,IT,true,false
Anna,Nowak,+48602345678,1002,HR,false,true
Piotr,Wiśniewski,+48603456789,1003,Ops,false,false
";
        sync_from_csv_str(&mut conn, csv).unwrap();

        // Hidden mobile must not appear in name/extension results and cannot be reverse-looked-up.
        let by_name = search_employees(&conn, &parse_query("Kowalski")).unwrap();
        assert_eq!(format_matches(&by_name), "Jan Kowalski, wew 1001");

        let by_ext = search_employees(&conn, &parse_query("1001")).unwrap();
        assert_eq!(format_matches(&by_ext), "Jan Kowalski, wew 1001");

        let reverse_hidden_mobile = search_employees(&conn, &parse_query("+48601234567")).unwrap();
        assert!(reverse_hidden_mobile.is_empty());

        // Entirely hidden employee must not appear in any lookup.
        for q in ["Nowak", "1002", "+48602345678"] {
            let res = search_employees(&conn, &parse_query(q)).unwrap();
            assert!(res.is_empty(), "hidden employee leaked for {q}");
        }

        // Visible employee still works normally.
        let visible = search_employees(&conn, &parse_query("Wiśniewski")).unwrap();
        assert_eq!(
            format_matches(&visible),
            "Piotr Wiśniewski, kom +48603456789, wew 1003"
        );
    }

    #[test]
    fn supports_multi_word_name_queries() {
        let mut conn = init_in_memory().unwrap();
        let csv = "\
first_name,surname,mobile,extension,department
Anna Maria,Kowalska-Nowak,+48601111222,1011,HR
";
        sync_from_csv_str(&mut conn, csv).unwrap();

        let matches = search_employees(&conn, &parse_query("Anna Maria Kowalska")).unwrap();
        assert_eq!(
            format_matches(&matches),
            "Anna Maria Kowalska-Nowak, kom +48601111222, wew 1011"
        );
    }
}
