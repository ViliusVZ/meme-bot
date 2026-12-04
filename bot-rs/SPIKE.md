# Laravel for Rust feasibility spike (meme bot)

Date: 2026-12-04. Branch `laravel-rust`, folder `bot-rs/`. Everything below was compiled and run on
this branch unless a row says otherwise. Live Discord checks used the test bot (Klodas Testamas,
"Bot Test Lab") only, with its Node container stopped for about 4 minutes and host-watch paused.

## Verdicts

| # | Item | Verdict | Evidence (reproduce from `bot-rs/`) | Notes |
|---|------|---------|-------------------------------------|-------|
| 1 | Skeleton + `/health` JSON with version | **works** | `./lowprio.cmd cargo test --test health`; `cargo run --release`, then `curl localhost:8000/health` returns `{"ok":true,"version":"0.1.0","framework":"0.2.0"}` | Numbers below. No Inertia/MiniJinja (`default-features = false`). |
| 2 | ORM on the bot's existing Postgres schema | **works with caveats** | `bot-rs migrate --force` then `bot-rs spike:db`, against a copy of the dev schema (`meme_bot_spike_rs`) and an empty DB (`meme_bot_spike_rs_fresh`) | Adoption migration records itself without touching existing tables, and builds the full schema on an empty DB. jsonb (struct and `serde_json::Value`), bigint (`i64`), text primary key, identity column, upsert, and transactions all work. **citext comparisons are case-sensitive unless you cast** (see cheat sheet). |
| 3 | Long-lived work, minute job, queues/workflows backend, shutdown | **works with caveats** | gateway = tick `discord-gateway` in `src/app.rs`; minute job = tick `vote-card` (tested in `tests/discord.rs`); `QUEUE_CONNECTION=database bot-rs spike:db` then `bot-rs queue:work --stop-when-empty` runs `jobs::MarkSetting` from Postgres | No Redis needed: the queue and the workflow store both run on Postgres. Caveats: the scheduler is a **separate process** (cron/`schedule:work`), not part of `serve`. App code **cannot observe shutdown**, so the gateway listens for SIGTERM/Ctrl+C itself. Graceful shutdown was **not proven live** (no Linux box; Ctrl+C couldn't be delivered from this harness on Windows). |
| 4 | Discord gateway + REST + button + click | **works with caveats** | live run: `SPIKE_ROUTES=true` + the test bot token, `POST /spike/card`; `cargo test --test discord` | Live: gateway READY in about 2 s, VOICE_STATE_UPDATE received, card with a button posted over REST, then edited over REST. **A real click was not received**: nobody was there to press it, and I may not use the owner's account. The Node bot gets clicks over **HTTP** (`POST /interactions`, Ed25519). The Rust endpoint answers with type 7 (update message) and was proven with signed test requests. The gateway click handler compiles but was never triggered. |
| 5 | Voice: join, play Ogg/Opus, leave, DAVE | **works with caveats** | live run: `POST /spike/voice` → `{"clip_bytes":6356,"outcome":"joined in 577ms, ... left; total 2.12s"}`; debug log shows `davey::session: Created key package`, `External sender set`, `Created pending group` | songbird 0.6.1 with twilight negotiated `aead_aes256_gcm_rtpsize` **and DAVE** (MLS key package and external sender, through `davey`). It played a 1.5 s Ogg Opus clip from Playable to End in 1.50 s and left cleanly. The clip came from our own Rust port of `opusogg.ts`. Caveats: **the bot was alone in the channel**, so the MLS commit/welcome with human members was never exercised. **Nobody listened**, so audibility is unconfirmed. WebM Opus (Edge TTS, jingles) is enabled (`symphonia` `mkv`) but untested. |
| 6 | Test with fake clock + fake Discord recorder | **works with caveats** | `./lowprio.cmd cargo test --test discord` (4 tests) | `app.travel_to` / `app.travel` + `app.tick("vote-card")` + `app.swap_as(Arc<dyn DiscordApi>)` with a recording fake. Caveat: `travel` moves `laravel::now()` only. **`task::sleep` is a real tokio sleep**, unlike Effect's TestClock. DB tests need `refresh_database`, whose role needs CREATEDB (`meme_bot_test` doesn't have it; CI's service container does). |
| 7 | Deploy shape | **written, not built** | `bot-rs/Dockerfile`, proposal below | No Docker on this PC, and no builds on the VPS. The image's first real build is its first CI run. The env it uses was run locally (`SERVER_HOST=0.0.0.0 SERVER_PORT=3000 ...` → healthy on :3000). |

## Versions (pinned)

- rustc / cargo **1.100.1** (2026-11-25), edition 2024, `rust-version = "1.99"` (the framework's minimum)
- `laravel-rust = "=0.2.0"` from crates.io (= `laravel/rust-framework` branch `0.x` at `6156f0e`, 2026-12-03), `default-features = false, features = ["database-postgres"]`
- `twilight-gateway`, `twilight-http`, `twilight-model` **0.17** (0.18 exists, but songbird 0.6.1 is built on 0.17, and the two must match)
- `songbird = "0.6.1"`, `default-features = false, features = ["driver", "gateway", "twilight", "rustls", "tungstenite"]` → pulls `davey 0.1.5` (DAVE), `opus2 0.4` (libopus), `symphonia 0.5.5`
- `symphonia 0.5` features `ogg`, `mkv`; `ed25519-dalek 2`; `async-trait 0.1`; `opus2 0.4`
- Postgres 18 (the VPS's), via the SSH tunnel `ssh -L 55433:127.0.0.1:5432 vps`

## Item 1 numbers (Windows 11, 8 of 16 cores, below-normal priority)

| | |
|---|---|
| cold `cargo build` (dev), framework only | 58 s |
| cold `cargo build --release`, framework only | 107 s |
| warm rebuild after touching one app file | 3 s dev, 2.4 s release |
| release binary, framework only / with twilight + songbird + libopus | 25.2 MB / 43.0 MB (Windows .exe, unstripped) |
| idle memory after boot (no gateway) | 19.8 MB working set, 17.9 MB private (19.4 MB with prod env) |
| cold `cargo build --release`, everything (framework + twilight + songbird/DAVE + libopus via CMake) | 188 s |

Linux binary size and container memory are not measured (no Docker/WSL here). Expect a smaller
stripped ELF binary. The Node bot uses about 50 MB.

Build-priority helper: `lowprio.cmd <cmd>` runs a command at below-normal priority (children
inherit it), and `.cargo/config.toml` caps jobs at 8. libopus needs CMake: on this PC, put the copy
bundled with VS Build Tools on PATH
(`C:\Program Files (x86)\Microsoft Visual Studio\18\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin`).

## Crate choices

- **twilight (0.17)** over serenity (0.12.5). The Node bot is built from separate low-level pieces:
  `@discordjs/ws` for the gateway, `@discordjs/rest` for REST, and its own adapter for voice.
  twilight matches that shape: a `Shard` you drive in your own loop (which runs inside a framework
  tick), a stateless `twilight_http::Client`, plain model types, and no cache or framework imposed.
  serenity's `Client` wants to own the event loop and the process. songbird supports both. The
  catch: songbird 0.6.1 pins twilight 0.17, so upgrading twilight waits on songbird.
- **songbird 0.6.1** for voice. It's the only maintained Rust Discord voice library, and it ships
  DAVE through `davey`, the same author's library family as `@snazzah/davey`, which the Node bot
  uses. Without DAVE, Discord now refuses voice to clients.
- **opus2 (libopus, static, built with CMake)** for encoding Gemini PCM into Ogg Opus. It is
  already in the tree because of songbird. Its `backend-mousiki` feature is a pure-Rust fallback
  if CMake ever becomes a problem.
- **ed25519-dalek 2** for the `/interactions` signature check.

## Cheat sheet for port workers (all verified by compiling in this spike)

### App, routes, config/env
```rust
// src/app.rs
laravel::db::migrations!(fn migrations = "database/migrations");
Application::configure()
    .with_migrations(migrations())
    .with_services(|app| { /* see container */ })
    .with_ticks(|ticks, _| { /* see long-lived work */ })
    .with_routing(|routing, config| {
        routing.routes(routes::health::routes);               // no prefix, no middleware group
        routing.routes(|route| { route.post("/interactions", interactions::store); });
        if config.section::<DiscordConfig>().spike_routes { routing.routes(routes::spike::routes); }
    })
```
- `.web()` adds sessions/CSRF and `.api()` adds an `/api` prefix. The bot needs neither: use `.routes()`.
- Handlers are plain `async fn`s with extractors: `Request`, `Inject<T>`, `Json<T>`, `Params<T>`.
  `Json(json!({...}))` responds. `laravel::abort_with(401, "msg")` builds an error; `.or_abort(404)?` works on `Option`.
- Raw body for signatures: `request.content().or_abort(400)?` returns the exact bytes. Headers:
  `request.header("x-signature-ed25519")`.
- Config sections:
  ```rust
  #[derive(Clone, Debug, Section)]
  pub struct DiscordConfig {
      #[env("DISCORD_TOKEN")] pub token: Option<String>,
      #[env("CHANNEL_ID")] pub channel_id: Option<u64>,            // "" parses as None
      #[env("SPIKE_ROUTES", default = false)] pub spike_routes: bool,
  }
  let c = laravel::config().section::<DiscordConfig>().clone();
  ```
  `.env` is read automatically, and the shell's environment wins. Validation is strict: a bad value
  stops startup (for example `SERVER_SHUTDOWN_TIMEOUT=20s` is rejected; it takes whole seconds, `20`).
- Production env: `SERVER_HOST=0.0.0.0 SERVER_PORT=3000 APP_ENV=production APP_DEBUG=false LOG_CHANNEL=stderr`.
  `DATABASE_URL` is the same name the VPS's `db.env` already uses. `APP_NAME` from compose is harmless.

### Service container
```rust
.with_services(|app| {
    app.instance(Voice::default());                               // Inject<Voice>
    app.singleton_as(async |app| {                                // Inject<dyn DiscordApi>
        let c = app.config().section::<DiscordConfig>();
        Ok(Arc::new(Twilight { http: Arc::new(twilight_http::Client::new(c.token.clone().unwrap_or_default())), app_id: c.app_id.unwrap_or(1) }) as Arc<dyn DiscordApi>)
    });
})
```
Trait contracts need `#[async_trait]` on the trait and each impl. Use `Inject<dyn DiscordApi>` in
handlers, ticks and jobs. Deref with `&*api`, not `&**api`.

### Models and queries
```rust
#[model]                       // table = snake plural of the struct name; override: #[model(table = "x")]
pub struct GameNight {
    #[key] pub day: String,    // text primary key: you supply it on create
    pub start_at: Option<i64>, // bigint
    pub roast: Option<Roast>,  // jsonb: Roast derives Clone, Debug, PartialEq, Serialize, Deserialize, db::Json
    #[default] pub maybes: i32,// DB default: may be omitted in create!
}
#[model] pub struct Setting { #[key] pub key: String, pub value: serde_json::Value, #[default] pub updated_at: Timestamp }
#[model] pub struct Game { #[key] pub name: String, /* citext */ #[default] pub seq: i32 /* GENERATED ALWAYS AS IDENTITY */ }

create!(GameNight { day: day, stage: "vote", start_at: Some(4_070_995_200_i64) }).await?;
GameNight::find(day.to_owned()).await?;                       // find takes the key type (String), not &str
GameNight::query().filter(GameNight::day.eq(day)).delete().await?;
update!(GameNight::query().filter(GameNight::day.eq(day)) { stage: "called_off" }).await?;   // bulk update
Setting::upsert(row!([Setting { key: "k", value: json!({"n": 1}) }]), [Setting::key], [Setting::value]).await?;
Game::query().filter(db::raw!("name = {lookup}::citext")).get().await?;    // see citext below
```
- **citext:** a `String` binds as `text`, and `citext = text` compares as text, so it's
  case-sensitive. `Game::name.eq("phasmophobia")` matched 0 rows; with `db::raw!("name = {x}::citext")`
  it matched 1. Every citext lookup the Node bot does (games, aliases, activities) needs the cast.
  Reading and writing citext into `String` works.
- Upsert refreshes `updated_at` on conflict by itself.
- `laravel::now().to_string()` prints `2026-12-04T14:15:42.03+00:00[UTC]` (a zoned time). Format explicitly when the string matters.

### Transactions
```rust
db::transaction(async |_tx| {
    update!(GameNight::query().filter(GameNight::day.eq(day)) { stage: "called_off" }).await?;
    Err(laravel::abort_with(500, "roll it back"))   // any Err rolls back
}).await;
```
Model calls inside the closure join the transaction automatically. The spike read
`Some("called_off")` inside the transaction and `Some("vote")` after the rollback. Nested calls
become savepoints. A `task::spawn` inside a transaction can't query.

### Migrations (adopting the Node bot's database)
- Delete the skeleton's `create_users_table` migration: the bot already has `users` and `sessions`
  tables. Keep `laravel::cache::tables!()` and `laravel::queue::tables!()` (no name clashes: `cache`,
  `cache_locks`, `jobs`, `failed_jobs`, `job_batches`). Add `laravel::workflow::tables!()` if you use workflows.
- `database/migrations/2026_12_04_000000_adopt_drizzle_schema.rs`: if `public.game_nights` exists, it
  only records itself; otherwise it runs `database/baseline.sql` (`pg_dump -s -n public` of dev,
  plus `CREATE EXTENSION IF NOT EXISTS citext`).
- Multi-statement SQL: `tx.query(sql).statement()` fails ("cannot insert multiple commands into a
  prepared statement"). Use `tx.query(sql).unprepared()`.
- pg_dump 18 writes `\restrict` / `\unrestrict` psql meta-lines. Strip them, or `unprepared` fails.
- `migrate` creates its own `migrations` table and leaves `drizzle.__drizzle_migrations` alone.
  Run `bot-rs migrate --force` once (it asks for confirmation when `APP_ENV=production`).
  **It takes no lock**, unlike the Node bot's advisory-locked migrator. Run it as a deploy step,
  not on startup of both colours.
- `migrate:fresh` drops every table in the DB. Never point it at the shared server.

### Long-lived work (the gateway), every-minute jobs, shutdown
```rust
.with_ticks(|ticks, _| {
    ticks.every(5.seconds(), gateway::run).name("discord-gateway").immediately().when(|host| host.is_server());
    ticks.every(1.minutes(), crate::night::post_vote_card).name("vote-card").when(|host| host.is_server());
})
pub async fn run(voice: Inject<Voice>, api: Inject<dyn DiscordApi>) -> laravel::Result<()> { /* loop on shard.next_event */ }
```
- A **tick** is the framework's only in-process repeating hook. A tick whose callback never returns
  is a long-lived task: if it returns or errors, it reruns one interval later (a free reconnect
  loop). Ticks run in `serve` and `queue:work`, never in other commands or tests. Use
  `.when(|h| h.is_server())` so `queue:work` doesn't open a second gateway.
- **The scheduler (`#[schedule::tasks]`) is not in-process.** It runs only as `schedule:run` from
  cron or `schedule:work`, in a separate process that has no gateway. Time-of-day jobs that need the
  gateway or voice (the bot's 03:00 cleanup is fine; game-night starts that move people in voice
  are not) must be minute ticks that check the clock themselves, as `night::post_vote_card` does.
  The scheduler evaluates times in UTC only.
- **Shutdown:** on SIGTERM the server stops accepting connections and waits up to
  `SERVER_SHUTDOWN_TIMEOUT` (default 20) for background work, which includes a running tick. Then it
  drops the tick's future. **App code cannot await "shutdown began"**: the framework's handle is
  crate-private (`Internals::shutdown`). So the gateway runs its own
  `tokio::signal` listener (ctrl_c plus unix SIGTERM), leaves voice, sends a close frame, drains for
  up to 3 s, and returns. Keep compose's `stop_grace_period: 40s` above the timeout.
- `task::background(fut)` is for fire-and-forget work that shutdown should wait for.
  `task::spawn` is not waited for. Use `laravel::task::sleep(1.seconds())`, not `std::thread::sleep`.

### Queues and workflows (backend = Postgres, no Redis)
```rust
#[derive(Queueable)] pub struct MarkSetting { pub key: String }
#[job] impl MarkSetting { async fn handle(self) -> laravel::Result<()> { /* models work here */ Ok(()) } }
MarkSetting { key: "spike_job".into() }.dispatch().await?;     // no trait import needed
```
- `QUEUE_CONNECTION=database` keeps jobs in the `jobs` table and needs a worker, `bot-rs queue:work`:
  a second process or container. Verified: dispatch wrote a row, and the worker ran it in 24.7 ms.
- Workflows (docs, not run here): `WORKFLOW_STORE=database` + `workflow::tables!()` migration +
  the same queue worker (it needs delayed jobs, which `database` supports).
- Jobs and workflows run in the worker process, so they have no gateway. Anything that needs voice
  or the gateway must stay in the server process. REST calls from jobs are fine.
- In tests, the queue is `sync` and workflows use `memory` (`src/testing.rs`).

### Tests
```rust
#[laravel::test]
async fn the_vote_card_goes_out_once_at_five_in_vilnius(app: Application) -> laravel::Result<()> {
    let discord = Arc::new(FakeDiscord::default());                 // records calls, like recorder.ts
    app.swap_as(Arc::clone(&discord) as Arc<dyn DiscordApi>);
    app.travel_to("2026-12-04T14:59:00Z".parse::<Timestamp>()?);    // 16:59 Vilnius
    app.tick("vote-card").await?;                                    // ticks run only when asked
    app.travel(1.minutes());
    app.tick("vote-card").await?;
    assert_eq!(*discord.calls.lock().unwrap(), ["post 100 night:vote Are we playing tonight (2026-12-04)?"]);
    Ok(())
}
app.post("/interactions").header("x-signature-ed25519", &sig).header("x-signature-timestamp", &ts).body(body).await
    .assert_ok().assert_json(json!({ "type": 7, ... }));
```
- `#[laravel::test]` needs `pub mod testing;` in `lib.rs`, with `create()`/`configure()` (see `src/testing.rs`).
  Test env goes in `.with_envs([...])` there.
- **The clock:** `travel`, `travel_to`, `freeze_time` and `travel_back` move `laravel::now()` only.
  `task::sleep` is `tokio::time::sleep`. Code that waits (reminder delays, "hold for 2 s") needs
  injectable waits or tokio's paused time, which this spike did not try. This is the biggest gap
  against the Node tests' `TestClock`.
- `refresh_database()` gives each test its own database copy (`<db>_1`, ...) and needs a role with
  CREATEDB. CI's `postgres:18` service has it. The local `meme_bot_test` role doesn't, so local DB
  tests need a role with CREATEDB.

### Where the docs were wrong, silent or surprising
1. No documented way for app code to learn that shutdown began. Tasks have to catch signals themselves.
2. The scheduler is cron-driven only. Nothing says `serve` won't run it. Ticks are the in-process alternative.
3. citext isn't mentioned, and typed `eq` on a citext column is silently case-sensitive.
4. The skeleton's default `users`/`sessions` migration collides with the bot's tables.
5. The obvious raw-SQL call in migrations (`statement()`) can't run a multi-statement file. Use `unprepared()` (documented in `database.md`, not in `migrations.md`).
6. `laravel::error::fail` (used inside the framework) is private. Apps use `laravel::abort_with`.
7. Duration env vars take whole seconds (`20`), not `20s`.
8. `migrate` takes no lock (documented), while the Node migrator does. It matters with blue/green.
9. rustc 1.100.1 hit an incremental-compilation ICE once ("unstable fingerprints"). `cargo clean -p bot-rs` fixed it.
10. The framework moves fast: 2,411 commits since 2026-10-05. Pin `=0.2.0` and upgrade deliberately (`docs/upgrade.md` ships in the crate).

## Deploy shape (proposal; nothing changed in CI or on the server)

- **Image:** `bot-rs/Dockerfile`, multi-stage. Stage 1 is `rust:1.100-slim-trixie` with cmake,
  dependencies cached in their own layer, then the app, then `strip`. The runtime stage is
  `debian:trixie-slim` with `ca-certificates`, a non-root user, `SERVER_HOST=0.0.0.0`,
  `SERVER_PORT=3000`, and a bash `/dev/tcp` health check on `/health`. It runs unchanged under the
  existing compose: read-only root, tmpfs `/tmp`, no capabilities, journald logs. It writes no files.
- **CI:** a new `.github/workflows/bot-rs.yml` with `paths: ["bot-rs/**", ...]`, so it never
  overlaps `bot.yml` (whose filter is `bot/**` and `.github/workflows/bot.yml`; this branch only
  touches `bot-rs/` and doesn't trigger it).
  - The test job: `cargo test --locked` against a `postgres:18` service (it has CREATEDB, which
    `refresh_database` needs), with `Swatinem/rust-cache` and `cmake` from apt.
  - The build job: `docker/build-push-action` with `cache-from/to: type=gha`, pushed to
    `ghcr.io/viliusvz/meme-bot-rs:<sha12>`. Expect about 4 to 6 minutes cold on a 4-core runner
    (local cold release build with everything: 188 s on 8 cores).
  - Deploy: the same `.github/actions/deploy` with `app: meme-bot-dev` first. The image name
    differs; the app folder, `config.env`, `secrets.env`, `db.env` and Caddy route stay.
- **Migrations:** run `bot-rs migrate --force` as its own step before switching colours, through the
  deploy gate (a new `gate migrate <app> <image>` verb that runs the image once with the app's env
  files), because the framework's `migrate` isn't locked. The first run against prod only records
  the adoption migration plus the cache and job tables.
- **Blue/green and the gateway:** during a deploy both colours run for a few seconds. The Node
  bot's `leadership.ts` keeps one leader with a Postgres session advisory lock, on a connection of
  its own. Only the leader holds the gateway and runs timers; both serve HTTP. The Rust port needs
  the same, because the framework has nothing for it. The tick should loop on
  `pg_try_advisory_lock` on a dedicated sqlx connection, and own the gateway and minute ticks only
  while it holds the lock. `/health` should report `leader` and `busy` as today (the prod deploy
  waits on `busy`).
- **Queue worker:** only if the port uses queued jobs or workflows: a second service in the same
  compose running `bot-rs queue:work` (same image, different `command`). Ticks are gated to
  `is_server()`, so the worker opens no gateway.
- **Rollout:** run `bot-rs` as `meme-bot-dev` (the test bot) for a while. Switch prod by pointing
  `bot.yml`'s deploy at the new image, or retire `bot.yml` once the port is done. There is no data
  migration: the Rust app reads the same tables.

## Open risks, most serious first

1. **Voice with people in the channel is unproven.** DAVE negotiated and a clip played, but the bot
   was alone, so the MLS commit/welcome that adds human members never ran, and nobody heard the
   audio. One 5-minute test with a person in the test lobby (listen for the chime, watch the log
   for `davey` commit/welcome lines) settles it. Before porting the voice features, test a WebM Opus
   jingle too. songbird ties twilight to 0.17 and davey to 0.1.5, and fixes for Discord's
   DAVE changes have to come from that one project.
2. **Blue/green leadership and shutdown must be hand-built.** The framework has no leader election,
   no shutdown signal for app code, and no in-process scheduler. Two colours (or the server plus a
   worker) would each run the gateway and every timer. The advisory-lock leader plus the
   signal-aware gateway tick is about 150 lines, but it's the riskiest code in the port and it was
   not run on Linux with a real SIGTERM here.
3. **The test suite doesn't port one-to-one.** 109 Node test files lean on Effect's TestClock
   moving sleeps and timeouts. Laravel's `travel` moves only `now()`. Unless the port is written
   so that waits are ticks or injected, timing tests will be slow or flaky. DB tests need a role with
   CREATEDB.
4. **No live click yet.** Production clicks come through the HTTP `/interactions` endpoint (tested
   with signed requests only). The real endpoint can't be tested from a PC without pointing the
   test app's interactions URL somewhere else. First deploy to `meme-bot-dev` and press a button.
5. **The image was never built.** No Docker here. libopus needs cmake in the builder. Linux binary
   size and memory are unmeasured.
6. **Beta framework churn.** Version 0.2.0, about 2,400 commits in two months. Pin it exactly, and
   expect breaking changes between 0.x releases during a 16k-line port.
7. **citext and other silent SQL differences.** Each citext lookup needs `::citext`. Review every
   Drizzle query that relied on Postgres types rather than on Drizzle.

## Housekeeping

- Throwaway DBs on the VPS Postgres, owned by `meme_bot_test`: `meme_bot_spike_rs` (dev schema
  copy, no data) and `meme_bot_spike_rs_fresh`. Drop them when the spike is done:
  `docker exec postgres psql -U postgres -c "drop database meme_bot_spike_rs" -c "drop database meme_bot_spike_rs_fresh"`.
- The spike card posted in the test server's `#daily-memes` was deleted. The test bot container
  `meme-bot-dev-blue` is back up and healthy, and host-watch is resumed. The test app's
  interactions URL was never changed.
- Local secrets live only in `bot-rs/.env` (gitignored): the test bot token and the spike DB URL.
