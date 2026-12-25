# Current Sprint - Telegram Employee Bot

## Tasks
- [x] Implement Rust/Axum base server (`/health` and graceful shutdown).
- [x] Implement SQLite sync logic for directory (with `hide_mobile` and `hide_entirely` flags).
- [x] Implement Telegram bot (`teloxide` long polling) and one-time Share Contact allowlist verification.
- [x] Implement query parser, matching engine, and compact formatter.
- [x] Implement rate limiting (5/min, 30/day) and 90-day audit logging with pruning.
- [x] Prepare Dockerfile.
