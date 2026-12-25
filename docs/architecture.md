# Architecture - Telegram Employee Bot

## Overview
The bot handles private Telegram messages from verified employees whose mobile numbers appear in the synced directory allowlist, returning colleague contact details (`first_name`, `surname`, `mobile`, `extension`, and `department` only for disambiguating duplicate full names).

## Design Principles
- **Sync, not Source**: Read-only periodic sync from an Excel/CSV directory snapshot into SQLite.
- **Privacy by Design**: One-time Telegram "Share Contact" verification matched against `employees.mobile` with anti-spoofing (`contact.user_id == sender.id`), re-checked against the directory on every query so removed employees lose access immediately. Audit logs never store outbound reply bodies. Per-employee GDPR flags (`hide_mobile`, `hide_entirely`) control directory visibility.
- **Resilience**: Per-sender rate limiting (30 queries/day, burst 5 queries/min) with warning log alerts, and 90-day audit log retention with automatic pruning.

## Components
- **Bot Engine**: Rust + `teloxide` (`Dispatcher` via long polling) running concurrently with Axum (`GET /health`).
- **Database**: SQLite (`employees`, `telegram_users`, `audit_logs`), synced atomically from a local CSV file.
- **Transport**: Telegram Bot API (`getUpdates` long polling; works behind internal firewalls without public inbound ports).
- **Deployment**: Docker container on company internal server.

## Query Handling
- Automatically detects: Extension (2–5 digits), Mobile (`+48...`, `0048...`, 9-digit Polish numbers), Name/Surname.
- Matching: Case-insensitive, Polish diacritic-insensitive prefix matching, supporting first-name/surname in either order.
- Commands: `/start`, `/help`, `POMOC`, `HELP` (help commands do not consume query rate limits).
- Reply: Compact format preserving Polish diacritics; up to 3 matches (with `+N more, be more specific`) and `Brak wyników` when no match is found.
