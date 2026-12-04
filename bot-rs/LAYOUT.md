# Layout

## Changes since milestone A

All additive; nothing that was there changed its signature.

- `lifecycle::Lifecycle` is built by the container at boot (was an instance) and has
  `set_runtime(Arc<dyn RuntimeStatus>)`: **WP2** implements `RuntimeStatus` (gateway ready,
  `last_known(user)`, `since_tick`) and hands it over at startup; /health reads it.
- `routes::shell` (new): the HTTP pieces for **WP3/WP7** routes, see "HTTP routes" below.
- `localtime::LocalTime` (service) and the functions of localtime.ts.
- `alerts::Problem: From<DiscordError>` and `From<laravel::Error>` (owned), so `?` works in
  `Background::run` work.
- `config::otel_env`, `config::session_settings`, `config::VARIABLES`.
- Builds: `-j 2` (`.cargo/config.toml`).

One Rust module per Node module (`bot/src/<x>.ts` → `src/<x>.rs`), grouped in `lib.rs` by the
package that owns it. A module that is still `//! Port of `x.ts`: WPn. Not ported yet.` belongs
to that package; only its owner fills it in.

| Package | Node modules → Rust modules |
|---|---|
| WP1 foundations | alerts, background, channels, clock, config, db/db.ts → `db`, db/schema.ts → `models`, discord → `discord` (+ `discord::errors`, `discord::rest`), json, lifecycle, localtime, metrics, verify, the health half of app.ts → `routes::health`, runtime.ts → `app.rs`, test/*.ts → `testing` |
| WP1 additions (no Node module) | `outbound` (the one HTTP boundary), `rng` (the one random source), `settings` (the typed `settings` table accessor) |
| WP2 runtime core | gateway, jobs, leadership, live, presence, scheduler, shutdown; main.ts → `src/main.rs` |
| WP3 interactions | hub, interactions, jokes, memes, memeshame, panels, polls, roasts, snooze, ui; the routes half of app.ts → `routes::*` |
| WP4 rooms, stats | activity, attendance, cleanup, games, nights, voice |
| WP5/WP6 game night | gamenight, late, spontaneous, streaks |
| WP7 feeds, news | downtime, news, newscard, newsfeeds, reddit |
| WP8 audio, voice | botvoice, clips, edgetoken, jingles, lines, opusogg, tts, voiceconn, voicelink, voices |

`reference/spike/` holds the spike's gateway, interactions and voice code (twilight, songbird):
outside the build, for WP2 and WP8b to start from. Their crate versions are in `SPIKE.md`.

## Shared files

`lib.rs`, `app.rs`, `Cargo.toml`: one-line additions, in your package's section. In `app.rs`
services go in `with_services` under `// ---- WPn`, ticks in `with_ticks`, routes in
`with_routing`. Build every service from the container (`app.resolve`) so tests can swap it.

## Rules (PLAN.md), and where each lives

- **Time**: only `crate::clock::Clock` (`now_ms`, `now_iso`, `now`, `sleep`, `timeout`). No
  `laravel::now()`, `tokio::time`, `SystemTime` or `Instant` elsewhere (the `testing` module
  is the documented exception). Resolve it: `(*app.resolve::<Clock>().await?).clone()`.
- **Randomness**: only `crate::rng::Rng` (mulberry32; `Rng::for_test(name)` is the Node
  harness's seed for a scenario, so the same picks come out).
- **HTTP**: only through `dyn Outbound` (`outbound.rs`). Discord only through `dyn DiscordApi`;
  never twilight types in a signature. Its errors are `DiscordError` with discord.ts's texts.
- **Claim, then act**: claims are `settings::claim` / `merge_if` / `replace_if` or a conditional
  `UPDATE … RETURNING`; never retry a POST (`Rest` already doesn't).
- **Leader-only** work runs under advisory lock 4242002 (`db::LEADER_LOCK`); migrations under
  4242001 (`db::MIGRATION_LOCK`).
- **Background**: `Background::run(label, fut)` (counted, drained at shutdown, failures alert).
  Plain fire-and-forget uses `laravel::task::spawn` (keeps the app context), never `tokio::spawn`.
- **jsonb**: write the JS-stringified text, `{text}::jsonb` with `json::json_text(&value)`.
  Postgres keeps numeric scale (`3.0` ≠ `3`), and the recordings hash the stored text.
- **citext** columns: compare with `= {x}::citext`.
- **Models** (`src/models`): one per table, generated from `db/schema.ts`. Columns named
  `created_at` / `updated_at` are fields `created` / `updated` with `#[column("created_at")]`,
  because the framework stamps fields of those names itself. Composite keys: the framework
  allows one `#[key]`, so the first key column carries it and the model says so; write those
  tables with `db::query!`.
- **Settings**: `settings::get/put/claim/replace/merge_if/replace_if/append_id/delete/like`.
- **Config**: `AppConfig` from the container; `config::with_overrides` / `players` /
  `allowed_mentions` / `quiet` for the per-request overrides.
- **Secrets**: `config::Secret` (redacted Debug); never log `expose()`.

## HTTP routes (`routes::shell`)

Fastify's answers, which app.rs's middleware already gives every route: unknown route or wrong
method → Fastify's 404 JSON; a trailing slash is another path; a body over 1 MiB → 500
`{ "error": TOO_LARGE }`; any Host is served. In a handler:

```rust
async fn ingest(request: Request) -> Response {
    let url = request.uri().to_string();
    let result = async {
        let (parts, body) = body_text(request).await?;          // the body first (1 MiB)
        let auth = parts.headers.get("authorization").and_then(|v| v.to_str().ok());
        if !authorized(auth, config.ingest_secret.expose()) { return Ok(nope()); }
        // ... RouteError::BadRequest(reason) for a body that isn't what the route takes
        Ok(json_response(&value, 200))
    }.await;
    boundary("POST", &url, result).await                        // 500 { error }, reported if ours
}
```

## Tests: the harness (`src/testing`)

A Node test file `bot/test/<f>.test.ts` becomes `tests/<f>.rs`, and its scenarios are compared
with `bot/test/__recordings__/<f>.test.json` (the calls Discord got, in order, and the
database end state).

```rust
#[test]
fn file() {
    Harness::run("<f>.test.json", Options { db: true, tables: vec!["settings"], ..Options::default() }, async |h| {
        h.scenario("describe > the exact it() name", async |s| {
            let api = s.service::<dyn DiscordApi>().await;
            // act; assert on s.calls(), s.logs(), the database
            Ok(())
        }).await;
        h.not_ported("another it() name", "why (which package)");
        h.stand_in("an unported it()", "why", async |s| { /* its DB writes only */ Ok(()) }).await;
    });
}
```

- Scenario names must equal the recording's keys exactly: `describe > it`, and a repeated name
  gets ` #2`. Keep Node's order: the database is per FILE (only `tables` are emptied between
  scenarios), so a skipped scenario that wrote rows needs a `stand_in`, or every later one differs.
- `Options`: `db` (a database of its own), `env` (on top of `testEnv`), `discord` (`Stub`: the
  first fake id, routes, an answer function), `clock` (`Live`, `At(iso)` frozen, `Test` manual),
  `tables`.
- In a scenario: `service::<T>()`, `calls()`, `answer_with`, `config()`, `logs()`,
  `set_time`, `advance` (wakes sleepers), `settle`, `race` (as Node's declared races).
- The run writes `tests/__recordings__/<f>.test.json` (Node's format) and prints
  `same / declared / not ported / different` per file; a difference fails the test.
- `tests/recordings.allowed.json`: declared differences, `{ "<file>": { "<scenario>": "why" } }`.
  Every entry is listed in the WP's report.
