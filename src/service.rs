use rusqlite::{Connection, OptionalExtension, params};
use tracing::{info, warn};

use crate::config::Config;
use crate::query;
use crate::sync;

/// Runtime rate-limit and audit-retention policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyConfig {
    pub rate_limit_per_minute: u32,
    pub rate_limit_per_day: u32,
    pub audit_retention_days: u32,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            rate_limit_per_minute: 5,
            rate_limit_per_day: 30,
            audit_retention_days: 90,
        }
    }
}

impl From<&Config> for PolicyConfig {
    fn from(cfg: &Config) -> Self {
        Self {
            rate_limit_per_minute: cfg.rate_limit_per_minute,
            rate_limit_per_day: cfg.rate_limit_per_day,
            audit_retention_days: cfg.audit_retention_days,
        }
    }
}

/// Transport-agnostic incoming message events processed by the bot service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncomingEvent {
    CommandStart {
        telegram_user_id: i64,
    },
    CommandHelp {
        telegram_user_id: i64,
    },
    SharedContact {
        telegram_user_id: i64,
        contact_user_id: Option<i64>,
        phone_number: String,
    },
    TextQuery {
        telegram_user_id: i64,
        text: String,
    },
}

/// Action the Telegram transport layer should perform in response to an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotAction {
    Reply { text: String },
    ReplyRequestContact { text: String },
    ReplyRemoveKeyboard { text: String },
    Ignore,
}

enum AuthStatus {
    Authorized(String),
    Unverified,
    Revoked,
}

/// Classify raw incoming text into a bot command (`/start`, `/help`, `POMOC`, `HELP`)
/// or a directory search query.
pub fn classify_text_event(telegram_user_id: i64, raw_text: &str) -> IncomingEvent {
    let trimmed = raw_text.trim();
    if let Some(first_token) = trimmed.split_whitespace().next()
        && first_token.starts_with('/')
    {
        let cmd = first_token
            .split('@')
            .next()
            .unwrap_or(first_token)
            .to_lowercase();
        match cmd.as_str() {
            "/start" => return IncomingEvent::CommandStart { telegram_user_id },
            "/help" => return IncomingEvent::CommandHelp { telegram_user_id },
            _ => {}
        }
    }

    match trimmed.to_lowercase().as_str() {
        "pomoc" | "help" => IncomingEvent::CommandHelp { telegram_user_id },
        _ => IncomingEvent::TextQuery {
            telegram_user_id,
            text: raw_text.to_string(),
        },
    }
}

/// Process a single incoming event against SQLite directory, verification state,
/// rate limits, and audit logging.
pub fn handle_event(
    conn: &mut Connection,
    policy: PolicyConfig,
    now: i64,
    event: IncomingEvent,
) -> Result<BotAction, rusqlite::Error> {
    match event {
        IncomingEvent::SharedContact {
            telegram_user_id,
            contact_user_id,
            phone_number,
        } => handle_shared_contact(conn, now, telegram_user_id, contact_user_id, &phone_number),
        IncomingEvent::CommandStart { telegram_user_id } => {
            match check_authorized_mobile(conn, telegram_user_id)? {
                AuthStatus::Authorized(_) => Ok(BotAction::Reply {
                    text: query::format_help().to_string(),
                }),
                AuthStatus::Unverified | AuthStatus::Revoked => {
                    Ok(BotAction::ReplyRequestContact {
                        text: "Aby korzystać z firmowej książki telefonicznej, potwierdź swój numer telefonu przyciskiem poniżej.".to_string(),
                    })
                }
            }
        }
        IncomingEvent::CommandHelp { telegram_user_id } => {
            match check_authorized_mobile(conn, telegram_user_id)? {
                AuthStatus::Authorized(_) => Ok(BotAction::Reply {
                    text: query::format_help().to_string(),
                }),
                AuthStatus::Unverified => Ok(BotAction::ReplyRequestContact {
                    text: "Aby korzystać z bota, najpierw potwierdź swój numer telefonu przyciskiem poniżej.".to_string(),
                }),
                AuthStatus::Revoked => Ok(BotAction::Reply {
                    text: "Brak uprawnień. Jeśli Twój numer się zmienił, użyj /start aby ponownie się zweryfikować.".to_string(),
                }),
            }
        }
        IncomingEvent::TextQuery {
            telegram_user_id,
            text,
        } => match check_authorized_mobile(conn, telegram_user_id)? {
            AuthStatus::Unverified => Ok(BotAction::ReplyRequestContact {
                text: "Aby wyszukiwać kontakty, najpierw potwierdź swój numer telefonu przyciskiem poniżej.".to_string(),
            }),
            AuthStatus::Revoked => Ok(BotAction::Reply {
                text: "Brak uprawnień. Jeśli Twój numer się zmienił, użyj /start aby ponownie się zweryfikować.".to_string(),
            }),
            AuthStatus::Authorized(sender_mobile) => {
                handle_authorized_query(conn, policy, now, telegram_user_id, &sender_mobile, &text)
            }
        },
    }
}

fn check_authorized_mobile(
    conn: &Connection,
    telegram_user_id: i64,
) -> Result<AuthStatus, rusqlite::Error> {
    let stored_mobile: Option<String> = conn
        .query_row(
            "SELECT mobile FROM telegram_users WHERE telegram_user_id = ?1",
            [telegram_user_id],
            |row| row.get(0),
        )
        .optional()?;

    let Some(mobile) = stored_mobile else {
        return Ok(AuthStatus::Unverified);
    };

    let still_in_directory: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM employees WHERE mobile = ?1)",
        [&mobile],
        |row| row.get(0),
    )?;

    if still_in_directory {
        Ok(AuthStatus::Authorized(mobile))
    } else {
        conn.execute(
            "DELETE FROM telegram_users WHERE telegram_user_id = ?1",
            [telegram_user_id],
        )?;
        warn!(
            telegram_user_id,
            "revoked telegram access: mobile removed from directory"
        );
        Ok(AuthStatus::Revoked)
    }
}

fn handle_shared_contact(
    conn: &mut Connection,
    now: i64,
    telegram_user_id: i64,
    contact_user_id: Option<i64>,
    phone_number: &str,
) -> Result<BotAction, rusqlite::Error> {
    if contact_user_id != Some(telegram_user_id) {
        warn!(
            telegram_user_id,
            contact_user_id,
            "contact verification rejected: shared contact does not belong to sender"
        );
        return Ok(BotAction::ReplyRequestContact {
            text: "Udostępnij własny numer telefonu za pomocą przycisku poniżej.".to_string(),
        });
    }

    let normalized_mobile = sync::normalize_mobile(phone_number);
    let exists_in_directory = match &normalized_mobile {
        Some(mobile) => conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM employees WHERE mobile = ?1)",
            [mobile],
            |row| row.get::<_, bool>(0),
        )?,
        None => false,
    };

    let Some(mobile) = normalized_mobile.filter(|_| exists_in_directory) else {
        conn.execute(
            "DELETE FROM telegram_users WHERE telegram_user_id = ?1",
            [telegram_user_id],
        )?;
        warn!(
            telegram_user_id,
            "contact verification rejected: mobile not in directory"
        );
        return Ok(BotAction::ReplyRemoveKeyboard {
            text: "Brak uprawnień. Twój numer nie znajduje się w firmowej książce telefonicznej."
                .to_string(),
        });
    };

    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM telegram_users WHERE mobile = ?1 AND telegram_user_id != ?2",
        params![mobile, telegram_user_id],
    )?;
    tx.execute(
        "INSERT INTO telegram_users (telegram_user_id, mobile, verified_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(telegram_user_id) DO UPDATE SET
             mobile = excluded.mobile,
             verified_at = excluded.verified_at",
        params![telegram_user_id, mobile, now],
    )?;
    tx.commit()?;

    info!(telegram_user_id, "verified telegram employee account");

    Ok(BotAction::ReplyRemoveKeyboard {
        text: "Zweryfikowano! Możesz teraz wyszukiwać kontakty (wpisz imię, nazwisko, numer wew. lub tel.). Wpisz POMOC lub /help, aby zobaczyć instrukcję.".to_string(),
    })
}

fn handle_authorized_query(
    conn: &Connection,
    policy: PolicyConfig,
    now: i64,
    telegram_user_id: i64,
    sender_mobile: &str,
    query_text: &str,
) -> Result<BotAction, rusqlite::Error> {
    let minute_cutoff = now.saturating_sub(60);
    let day_cutoff = now.saturating_sub(86_400);

    let minute_count: u32 = conn.query_row(
        "SELECT COUNT(*) FROM audit_logs
         WHERE sender_mobile = ?1 AND rate_limited = 0 AND created_at > ?2",
        params![sender_mobile, minute_cutoff],
        |row| row.get(0),
    )?;

    let day_count: u32 = conn.query_row(
        "SELECT COUNT(*) FROM audit_logs
         WHERE sender_mobile = ?1 AND rate_limited = 0 AND created_at > ?2",
        params![sender_mobile, day_cutoff],
        |row| row.get(0),
    )?;

    if minute_count >= policy.rate_limit_per_minute || day_count >= policy.rate_limit_per_day {
        warn!(
            telegram_user_id,
            sender_mobile = %sender_mobile,
            minute_count,
            day_count,
            "rate limit exceeded - admin alert"
        );
        insert_audit_log(conn, telegram_user_id, sender_mobile, query_text, 0, true, now)?;
        return Ok(BotAction::Reply {
            text: "Przekroczono limit zapytań. Spróbuj ponownie później.".to_string(),
        });
    }

    let parsed = query::parse_query(query_text);
    let matches = query::search_employees(conn, &parsed)?;
    let result_count = i64::try_from(matches.len()).unwrap_or(i64::MAX);
    // Audit logs intentionally exclude outbound reply bodies for privacy.
    insert_audit_log(
        conn,
        telegram_user_id,
        sender_mobile,
        query_text,
        result_count,
        false,
        now,
    )?;

    Ok(BotAction::Reply {
        text: query::format_matches(&matches),
    })
}

fn insert_audit_log(
    conn: &Connection,
    telegram_user_id: i64,
    sender_mobile: &str,
    query_text: &str,
    result_count: i64,
    rate_limited: bool,
    created_at: i64,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO audit_logs (
            telegram_user_id, sender_mobile, query_text, result_count, rate_limited, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            telegram_user_id,
            sender_mobile,
            query_text,
            result_count,
            i64::from(rate_limited),
            created_at
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_in_memory;
    use crate::sync::sync_from_csv_str;

    fn seed_db() -> Connection {
        let mut conn = init_in_memory().unwrap();
        let debug_csv = include_str!("../data/directory.debug.csv");
        sync_from_csv_str(&mut conn, debug_csv).unwrap();
        conn
    }

    fn verify_user(conn: &mut Connection, tg_id: i64, mobile: &str, now: i64) {
        let action = handle_event(
            conn,
            PolicyConfig::default(),
            now,
            IncomingEvent::SharedContact {
                telegram_user_id: tg_id,
                contact_user_id: Some(tg_id),
                phone_number: mobile.to_string(),
            },
        )
        .unwrap();
        assert!(matches!(action, BotAction::ReplyRemoveKeyboard { .. }));
    }

    #[test]
    fn classifies_commands_and_queries() {
        assert_eq!(
            classify_text_event(1, "/start"),
            IncomingEvent::CommandStart {
                telegram_user_id: 1
            }
        );
        assert_eq!(
            classify_text_event(1, "/start@EmployeeBot payload"),
            IncomingEvent::CommandStart {
                telegram_user_id: 1
            }
        );
        assert_eq!(
            classify_text_event(1, "/help@EmployeeBot"),
            IncomingEvent::CommandHelp {
                telegram_user_id: 1
            }
        );
        assert_eq!(
            classify_text_event(1, "  POMOC "),
            IncomingEvent::CommandHelp {
                telegram_user_id: 1
            }
        );
        assert_eq!(
            classify_text_event(1, "Help"),
            IncomingEvent::CommandHelp {
                telegram_user_id: 1
            }
        );
        assert_eq!(
            classify_text_event(1, "Kowalski"),
            IncomingEvent::TextQuery {
                telegram_user_id: 1,
                text: "Kowalski".to_string()
            }
        );
    }

    #[test]
    fn unverified_user_prompts_for_contact_without_leaking_directory() {
        let mut conn = seed_db();
        let policy = PolicyConfig::default();

        let start = handle_event(
            &mut conn,
            policy,
            1_000,
            IncomingEvent::CommandStart {
                telegram_user_id: 42,
            },
        )
        .unwrap();
        assert!(matches!(start, BotAction::ReplyRequestContact { .. }));

        let query = handle_event(
            &mut conn,
            policy,
            1_001,
            IncomingEvent::TextQuery {
                telegram_user_id: 42,
                text: "Kowalski".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(query, BotAction::ReplyRequestContact { .. }));

        let audit_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(audit_count, 0);
    }

    #[test]
    fn rejects_spoofed_and_unknown_contacts() {
        let mut conn = seed_db();
        let policy = PolicyConfig::default();

        // Contact with None user_id or mismatched user_id must be rejected.
        for contact_user_id in [None, Some(999)] {
            let res = handle_event(
                &mut conn,
                policy,
                1_000,
                IncomingEvent::SharedContact {
                    telegram_user_id: 42,
                    contact_user_id,
                    phone_number: "+48601234567".to_string(),
                },
            )
            .unwrap();
            assert!(matches!(res, BotAction::ReplyRequestContact { .. }));
        }

        // Unknown phone number must be rejected and remove keyboard.
        let unknown = handle_event(
            &mut conn,
            policy,
            1_001,
            IncomingEvent::SharedContact {
                telegram_user_id: 42,
                contact_user_id: Some(42),
                phone_number: "+48999999999".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(unknown, BotAction::ReplyRemoveKeyboard { text } if text.contains("Brak uprawnień")));

        let verified_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM telegram_users", [], |r| r.get(0))
            .unwrap();
        assert_eq!(verified_count, 0);
    }

    #[test]
    fn verified_user_can_query_and_audit_log_omits_reply_body() {
        let mut conn = seed_db();
        let policy = PolicyConfig::default();
        verify_user(&mut conn, 100, "601 234 567", 1_000);

        let reply = handle_event(
            &mut conn,
            policy,
            1_010,
            IncomingEvent::TextQuery {
                telegram_user_id: 100,
                text: "Śliwiński".to_string(),
            },
        )
        .unwrap();
        assert_eq!(
            reply,
            BotAction::Reply {
                text: "Łukasz Śliwiński, kom +48602345678, wew 1002".to_string()
            }
        );

        let (sender_mobile, query_text, result_count, rate_limited, created_at): (
            String,
            String,
            i64,
            i64,
            i64,
        ) = conn
            .query_row(
                "SELECT sender_mobile, query_text, result_count, rate_limited, created_at FROM audit_logs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(sender_mobile, "+48601234567");
        assert_eq!(query_text, "Śliwiński");
        assert_eq!(result_count, 1);
        assert_eq!(rate_limited, 0);
        assert_eq!(created_at, 1_010);
    }

    #[test]
    fn reverifying_on_new_telegram_account_revokes_previous_account() {
        let mut conn = seed_db();
        let policy = PolicyConfig::default();

        verify_user(&mut conn, 100, "+48601234567", 1_000);
        verify_user(&mut conn, 200, "+48601234567", 1_100);

        // Old Telegram account must no longer be authorized.
        let old_res = handle_event(
            &mut conn,
            policy,
            1_200,
            IncomingEvent::TextQuery {
                telegram_user_id: 100,
                text: "1002".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(old_res, BotAction::ReplyRequestContact { .. }));

        // New Telegram account must work.
        let new_res = handle_event(
            &mut conn,
            policy,
            1_201,
            IncomingEvent::TextQuery {
                telegram_user_id: 200,
                text: "1001".to_string(),
            },
        )
        .unwrap();
        assert_eq!(
            new_res,
            BotAction::Reply {
                text: "Jan Kowalski, kom +48601234567, wew 1001".to_string()
            }
        );
    }

    #[test]
    fn removing_employee_from_csv_revokes_access_immediately() {
        let mut conn = seed_db();
        let policy = PolicyConfig::default();
        verify_user(&mut conn, 100, "+48601234567", 1_000);

        // Sync new CSV without Jan Kowalski (+48601234567).
        let updated_csv = "\
first_name,surname,mobile,extension,department
Łukasz,Śliwiński,+48602345678,1002,Finanse
";
        sync_from_csv_str(&mut conn, updated_csv).unwrap();

        let res = handle_event(
            &mut conn,
            policy,
            1_100,
            IncomingEvent::TextQuery {
                telegram_user_id: 100,
                text: "1002".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(res, BotAction::Reply { text } if text.contains("Brak uprawnień")));

        let remaining_users: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM telegram_users WHERE telegram_user_id = 100",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining_users, 0);
    }

    #[test]
    fn help_commands_work_without_consuming_rate_limit_quota() {
        let mut conn = seed_db();
        let policy = PolicyConfig {
            rate_limit_per_minute: 2,
            rate_limit_per_day: 5,
            audit_retention_days: 90,
        };
        verify_user(&mut conn, 100, "+48601234567", 1_000);

        for raw in ["POMOC", "HELP", "/help", "/help@MyBot"] {
            let ev = classify_text_event(100, raw);
            let res = handle_event(&mut conn, policy, 1_010, ev).unwrap();
            assert_eq!(
                res,
                BotAction::Reply {
                    text: query::format_help().to_string()
                }
            );
        }

        let audit_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(audit_count, 0);
    }

    #[test]
    fn enforces_burst_and_daily_rate_limits_with_window_recovery() {
        let mut conn = seed_db();
        let policy = PolicyConfig::default();
        verify_user(&mut conn, 100, "+48601234567", 1_000);

        // 5 allowed queries within a minute.
        for i in 0..5 {
            let res = handle_event(
                &mut conn,
                policy,
                10_000 + i,
                IncomingEvent::TextQuery {
                    telegram_user_id: 100,
                    text: "1001".to_string(),
                },
            )
            .unwrap();
            assert_eq!(
                res,
                BotAction::Reply {
                    text: "Jan Kowalski, kom +48601234567, wew 1001".to_string()
                }
            );
        }

        // 6th within the same minute must be rate-limited.
        let blocked = handle_event(
            &mut conn,
            policy,
            10_010,
            IncomingEvent::TextQuery {
                telegram_user_id: 100,
                text: "1001".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(blocked, BotAction::Reply { text } if text.contains("Przekroczono limit")));

        // 60 seconds after the last allowed burst query (10_004 + 60 = 10_064), all 5 expired -> allowed again.
        let recovered = handle_event(
            &mut conn,
            policy,
            10_064,
            IncomingEvent::TextQuery {
                telegram_user_id: 100,
                text: "1001".to_string(),
            },
        )
        .unwrap();
        assert_eq!(
            recovered,
            BotAction::Reply {
                text: "Jan Kowalski, kom +48601234567, wew 1001".to_string()
            }
        );

        // Continue issuing allowed queries spaced by 65s until 30 total allowed in the day.
        // We already have 6 allowed queries (5 in burst + 1 recovered). Issue 24 more.
        let mut ts = 10_130;
        for _ in 0..24 {
            let res = handle_event(
                &mut conn,
                policy,
                ts,
                IncomingEvent::TextQuery {
                    telegram_user_id: 100,
                    text: "1001".to_string(),
                },
            )
            .unwrap();
            assert!(matches!(res, BotAction::Reply { text } if text.contains("Jan Kowalski")));
            ts += 65;
        }

        // 31st allowed attempt within 24h must be blocked by daily limit.
        let daily_blocked = handle_event(
            &mut conn,
            policy,
            ts,
            IncomingEvent::TextQuery {
                telegram_user_id: 100,
                text: "1001".to_string(),
            },
        )
        .unwrap();
        assert!(
            matches!(daily_blocked, BotAction::Reply { text } if text.contains("Przekroczono limit"))
        );

        // Even after another blocked attempt, blocked rows (rate_limited = 1) must not extend the window.
        let after_24h = ts + 86_401;
        let next_day_ok = handle_event(
            &mut conn,
            policy,
            after_24h,
            IncomingEvent::TextQuery {
                telegram_user_id: 100,
                text: "1001".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(next_day_ok, BotAction::Reply { text } if text.contains("Jan Kowalski")));
    }
}
