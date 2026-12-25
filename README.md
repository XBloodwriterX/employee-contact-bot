# employee-contact-bot

Internal Telegram employee contact lookup bot built in Rust using `teloxide`, `axum`, and `rusqlite`.

## Features
- **Telegram Long Polling (`teloxide`)**: Runs behind company firewalls without requiring a public webhook endpoint, alongside an Axum `GET /health` endpoint.
- **Contact-Based Employee Allowlist**: Employees verify once in private chat via Telegram's **Share Contact** button (`request_contact`). Verification checks anti-spoofing (`contact.user_id == sender.id`) and matches the normalized phone number against the synced directory. Access is re-checked against `employees` on every query.
- **Auto-Detected Lookups**:
  - **Extension** (2–5 digits, e.g. `1001`)
  - **Mobile** (`601234567`, `0048601234567`, `+48601234567`)
  - **Name / Surname** (case- and Polish-diacritic-insensitive prefix matching, either order)
  - **Help**: `/start`, `/help`, `POMOC`, `HELP`
- **GDPR Flags & Privacy**: Supports `hide_mobile` and `hide_entirely` directory flags, excludes reply bodies from audit logs, and prunes audit records after the configured retention period.
- **Rate Limiting**: Enforces per-sender burst (`5/min`) and daily (`30/day`) query quotas.

## Environment Variables

| Variable | Default | Description |
| --- | --- | --- |
| `TELEGRAM_BOT_TOKEN` | *(required, fallback `TELOXIDE_TOKEN`)* | Telegram Bot API token |
| `TELOXIDE_API_URL` | `https://api.telegram.org` | Optional custom Telegram Bot API base URL |
| `HOST` | `0.0.0.0` | HTTP `/health` bind host |
| `PORT` | `7878` | HTTP `/health` bind port |
| `DB_PATH` | `data/directory.db` | SQLite database file path |
| `DIRECTORY_CSV_PATH` | *(unset)* | Optional path to employee directory CSV to sync |
| `SYNC_INTERVAL_SECS` | `300` | Periodic CSV sync interval in seconds (`0` disables periodic CSV sync) |
| `RATE_LIMIT_PER_MINUTE` | `5` | Max queries per sender per 60 seconds (`> 0`) |
| `RATE_LIMIT_PER_DAY` | `30` | Max queries per sender per 24 hours (`> 0`) |
| `AUDIT_RETENTION_DAYS` | `90` | Days to retain `audit_logs` (`> 0`) |

## Directory CSV Format

Required columns: `first_name`, `surname`  
Optional columns: `mobile`, `extension`, `department`, `hide_mobile`, `hide_entirely`

Boolean flags accept `true`/`false`, `1`/`0`, `yes`/`no`, `tak`/`nie` (or blank for `false`). See [data/directory.debug.csv](data/directory.debug.csv) for a sample fixture.

## Development

```bash
# Run all unit and integration tests
cargo test --offline

# Run the bot locally (using the debug directory fixture)
TELEGRAM_BOT_TOKEN=your-token DIRECTORY_CSV_PATH=data/directory.debug.csv cargo run
```

## Docker

```bash
# Build the production image
docker build -t employee-contact-bot .

# Run with persistent SQLite storage and optional read-only CSV directory sync
docker run -d \
  --name employee-contact-bot \
  -p 7878:7878 \
  -e TELEGRAM_BOT_TOKEN=your-token \
  -e DIRECTORY_CSV_PATH=/app/directory.csv \
  -v employee-contact-data:/app/data \
  -v "$(pwd)/data/directory.debug.csv:/app/directory.csv:ro" \
  employee-contact-bot
```
