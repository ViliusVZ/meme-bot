# Laravel for Rust feasibility spike (meme bot)

Status: **in progress**. Items are filled in as they finish.

| # | Item | Verdict | Evidence | Notes |
|---|------|---------|----------|-------|
| 1 | Skeleton + `/health` | works | `cd bot-rs && ./lowprio.cmd cargo test --test health`; `cargo run --release` then `curl localhost:8000/health` | see numbers below |
| 2 | Postgres ORM on existing schema | works with caveats | `bot-rs migrate --force` then `bot-rs spike:db` (against a copy of the dev schema) | adoption migration, jsonb struct, bigint, text/citext keys, upsert, transactions all run; citext needs a `::citext` cast (case-sensitive otherwise); multi-statement SQL needs `.unprepared()` |
| 3 | Long-lived work, minute job, queues, shutdown | pending | | |
| 4 | Discord gateway + REST + button | pending | | |
| 5 | Voice | pending | | |
| 6 | Testing with fake clock + fake Discord | pending | | |
| 7 | Deploy shape | pending | | |

## Versions

- rustc 1.100.1 (2026-11-25), cargo 1.100.1, edition 2024
- `laravel-rust = "=0.2.0"` (crates.io; same as `laravel/rust-framework` branch `0.x` at 6156f0e), `default-features = false, features = ["database-postgres"]` (no Inertia/MiniJinja)

## Item 1 numbers (Windows 11, 8 of 16 cores, below-normal priority)

- cold `cargo build` (dev): 58 s; cold `cargo build --release`: 107 s
- warm rebuild after touching one app file: 3 s dev, 2.4 s release
- release binary: 25.2 MB (Windows .exe, not stripped)
- idle memory after boot: 19.8 MB working set, 17.9 MB private
