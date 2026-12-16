# Switching production from the Node bot to the Rust bot

The runbook for the switch. It is preparation only: nothing here has been run against production.
Everything marked **tried** was done on the test bot (`meme-bot-dev`) or on a scratch copy of
production's schema. Everything marked **argued** is read from the code of both bots and has not been
run.

Production today: `meme-bot`, Node, image `ghcr.io/viliusvz/meme-bot:1e5feca90aa5` (both colours,
green running), deployed by `bot.yml` on `main`.

## 1. Configuration: names the Rust bot reads vs production's files

Names only, no values. Production's folder `/srv/apps/meme-bot/` holds `config.env` (written by
every deploy from `bot/deploy/prod.env`; the two lists match), `secrets.env` and `db.env` (both
written by hand, never by a deploy).

| Name | Production has it in | Rust reads it |
|---|---|---|
| DISCORD_APP_ID, DISCORD_PUBLIC_KEY, GUILD_ID, CHANNEL_ID, GAME_CHANNEL_ID, LOBBY_CHANNEL_ID, VOICE_CATEGORY_ID, PLAYERS, SUBREDDIT, POST_HOUR_UTC, TIMEZONE, GAME_POLL_HOUR, GAME_POLL_HOUR_WEEKEND, ALERT_USER_ID, PRESENCES, NEWS_CHANNEL_ID, NEWS_SUBREDDITS, REDDIT_SOURCE, NEWS_DAILY_POSTS, BOT_VOICE, JOKE_CHANNEL_ID | config.env | yes, same names |
| DISCORD_TOKEN, ADMIN_SECRET, INGEST_SECRET, GEMINI_API_KEY, NEWS_WRITER_KEY | secrets.env | yes, same names |
| REDDIT_MAILBOX_MESSAGES (16 Dec) | config.env | yes |
| REDDIT_MAILBOX_URL (16 Dec, the mailbox's webhook) | secrets.env | yes |
| DATABASE_URL | db.env | yes |
| APP_NAME | the compose file (`${APP}-blue` / `-green`) | yes; the Rust compose sets it the same way |
| PORT | Node's compose (`3000`) | no: the Rust image listens on 3000 from its own `SERVER_PORT` (Dockerfile) |
| REVISION | Node: image build arg | Rust: image build arg (`/health` `version`) |
| OTLP_URL, OTEL_* | not set | optional; unset means no exporter, as now |
| NEWS_AUDIENCE, NEWS_BACKTEST_POST, GHOST_CALLS, REDDIT_API_TOKEN, REDDIT_API_URL | not set | optional, with the same defaults as Node's `config.ts` |
| APP_ENV, APP_DEBUG, LOG_CHANNEL, SERVER_HOST, SERVER_PORT, SERVER_SHUTDOWN_TIMEOUT, CACHE_STORE, QUEUE_CONNECTION | — | set in the Rust image (Dockerfile); none needs a production file |

So no file in `/srv/apps/meme-bot/` needs changing. The deploy's `config` step keeps writing
`bot/deploy/prod.env`, and the hand-written files are read unchanged.

Notes:
- `QUEUE_CONNECTION=database` is set in the image, but the bot queues nothing. The framework's
  queue is never started, and no queue table is used.
- `SERVER_SHUTDOWN_TIMEOUT=35` (the framework's own hard stop) sits under the compose's
  `stop_grace_period: 40s`. The bot's own shutdown (`shutdown.rs`) ends long before that, and
  **tried** shows exit 0 in 3 s.

## 2. What `bot-rs db:migrate` does to production

**Tried on a scratch copy of production's schema** (4 Dec):
1. `pg_dump --schema-only` of production's database, as production's role, with
   `default_transaction_read_only=on` (33 tables). Plus the rows of `drizzle.__drizzle_migrations`
   (migration hashes, no user data), because the adopt step reads them.
2. Restored into a scratch database `rs_switch_scratch`, created by the test role
   `meme_bot_rs_test`.
3. `bot-rs db:migrate` run against it. Afterwards the scratch database was dropped and the dumps
   deleted.

The run: `2 migration(s) ran` (the framework's own bookkeeping for these two files). A second run:
`0 migration(s) ran`. Every statement it sends, in order:

| Step | Statement | On production |
|---|---|---|
| lock | `pg_advisory_lock(4242001)` on a connection of its own, released when it ends | the lock Node's startup migrator takes too (`db.ts`), so the two never migrate at once; the leader lock is 4242002 |
| framework | `CREATE TABLE migrations (id serial, migration varchar(255), batch int)`, then a read of it | **new table** |
| adopt | `CREATE SCHEMA IF NOT EXISTS drizzle` | no-op ("already exists, skipping") |
| adopt | `CREATE TABLE IF NOT EXISTS drizzle.__drizzle_migrations (…)` | no-op |
| adopt | `ALTER TABLE drizzle.__drizzle_migrations ADD COLUMN IF NOT EXISTS name …, ADD COLUMN IF NOT EXISTS applied_at …` | no-op (both columns exist) |
| adopt | 22 × `UPDATE drizzle.__drizzle_migrations SET name = $1 WHERE hash = $2 AND name IS NULL` | 0 rows (every row has its name) |
| adopt | 22 × `SELECT count(*) FROM drizzle.__drizzle_migrations WHERE hash = $1` | all 22 found, so no Drizzle SQL runs |
| cache | `CREATE TABLE cache (key varchar(255) PRIMARY KEY, value text, expiration timestamp)` + index on expiration | **new table** |
| cache | `CREATE TABLE cache_locks (key varchar(255) PRIMARY KEY, owner varchar(255), expiration timestamp)` + index on expiration | **new table** |
| framework | `INSERT INTO migrations` × 2 | 2 rows in the new table |

Schema diff before → after: only those three tables, their sequence, keys and indexes. No
existing table, column, row or index changes, and `drizzle.__drizzle_migrations` still holds the
same 22 rows.

**Does Node still run afterwards?** Yes. Node's startup migrator (Drizzle) checks the same 22
hashes and finds them all, and it never looks at the three new tables. **Tried** on the test bot:
the way back put the Node image on `meme-bot-dev`, whose database had been through this migrate,
and it came up healthy in 8.3 s (README, "the way back").

## 3. The handover during the Node ↔ Rust overlap

A deploy is blue/green. The new colour starts, passes `/health` through Caddy, and only then does
the old colour get SIGTERM. For a few seconds both are up.

| What | Tried / argued | How it goes |
|---|---|---|
| Leader lock (advisory lock 4242002) | **tried**: Node → Rust 147 ms and Rust → Rust 242 ms on the test bot (4 Dec) | Both bots take the same session lock (`leadership.ts` `LEADER_LOCK = 4_242_002`, `db.rs` `LEADER_LOCK`). The new copy asks every 1 s. The old copy releases the lock when it steps down on SIGTERM, or when its connection dies. Only the lock holder runs the gateway, the minute clock and live voice. |
| Gateway session | **tried**: one gateway at a time in the handovers above; SIGTERM closes it with 1000 | The new leader identifies afresh. Nothing resumes the old copy's session, and there is no shared session state to hand over. Presence comes back from the new copy's GUILD_CREATE. |
| Clicks and slash commands during the overlap | **argued** | Both colours serve `/interactions` (Caddy `lb_policy first`), and either answers any tap: state is in Postgres and nothing is per-process. Taps are verified with the same public key. |
| Minute jobs in flight | **argued**, and covered by the interruption tests (1007 Node scenarios, `interruption.rs` every sequence) | The old leader's term ends: the minute stops, and a job cut off mid-sequence finishes its protected claim → post → record region in a task of its own, or leaves nothing done. The new leader runs a minute at once on taking over, then just past every minute (`scheduler.rs`, the same 50 ms as `scheduler.ts`). A minute run by both copies is harmless: every once-a-day or once-a-night thing is a claim row in Postgres (recaps periods, `game_nights.reminded`/`warned`/`renudged`, `memes.post_kind`, the news claims). |
| Exact start timers | **argued** | A timer armed by the old leader that is still sleeping stands down at once (`Running::close`); a start already under way runs to the end. The new leader arms its own (lookahead 120 s), and the start is claimed in the database (`reminded`), so it happens once. |
| Live voice | **argued** | Only the leader is in voice. The old copy leaves when it steps down, and the new one joins when something asks it to speak. A line being spoken when the switch happens is cut off. |
| The Node bot's `jobs`/queue | n/a | Neither bot has one. |

## 4. Slash commands and the interactions endpoint

- Same Discord application (DISCORD_APP_ID), same public key (DISCORD_PUBLIC_KEY from config.env),
  and the same URL: Caddy's `/bot/*` goes to `meme-bot-blue|green:3000` whichever image runs there.
  Nothing changes in the Developer Portal.
- Neither bot registers commands on startup. Both register only on `POST /admin/register` (a guild
  PUT). The commands stay as registered until someone calls it. **Tried** on the test guild (5 Dec):
  `/admin/register` on the Rust bot registered the same 12 commands (meme, top, stats,
  hall-of-fame, playtoday, plan, poll, games, room, gamestats, help, snooze), and Discord kept every
  command id. The only change was /help's description ("How to use Meme Bot 3000" became "How to
  use Klodas Vandamas", which is Node's current text too, `app.ts` COMMANDS): that guild's
  registration predated the rename. There's no need to re-register at the switch.

## 5. The change set (one commit)

1. `.github/workflows/bot-rs.yml`: un-comment `deploy-prod`, and copy bot.yml's "Wait until nobody
   is playing" step into it, with a `skip_busy_wait` input. The Rust `/health` reports `busy`
   (WP1).
2. `.github/workflows/bot.yml`: delete its `deploy-prod` job, in the same commit.
3. Set the repository variable `RS_PROD_ENABLED=true` (`PROD_ENABLED` is already true).

Branches: `bot-rs.yml` runs on pushes to `laravel-rust`; `bot.yml` runs on pushes to `main`. The
commit must reach both branches together (land it on `laravel-rust` and merge or cherry-pick it
onto `main` before anything else is pushed to `main` under `bot/**`). Otherwise the next Node
push to `main` deploys Node over the Rust bot.

The switch itself is then the first `bot-rs.yml` run with that commit: test → image → migrate on
the test bot → deploy the test bot → wait until not busy → migrate production → blue/green.

## 6. Checks right after the switch

```sh
curl -fsS https://srv2140520.hstgr.cloud/bot/health   # ok, leader true, gateway true, version = the commit
ssh vps app-logs meme-bot 10m                       # "leader: took over", no ERROR lines
ssh vps 'docker ps --format "{{.Names}} {{.Image}} {{.Status}}" | grep meme-bot-'
```

- `/health` reports `leader: true`, `gateway: true`, `clock` counting, `busy` false.
- One of us taps a meme vote button and runs `/meme` (the first real click: see risks).
- The next minute's log line (`app::scheduler: minute … ms {…}`) appears once a minute.
- host-watch reports no problems (`sudo host-watch status`).

## 7. The way back

One command on the VPS:

```sh
sudo -u deploy deploy-app meme-bot ghcr.io/viliusvz/meme-bot:1e5feca90aa5
```

That is blue/green back onto the last Node image (8.3 s on the test bot). The migrations in §2
only add things, so the Node bot runs on the database as the Rust bot left it. Afterwards, revert
the change-set commit, so the next push doesn't deploy Rust again.

## 8. Open risks

- **Voice with a person in the room.** DAVE was proven on the test bot with the bot alone in the
  channel. songbird/davey created its key package, set the external sender and made a pending
  group, then spoke, and the clips played to the end. With nobody else there, Discord sends no MLS
  commit or welcome, so the group transition to a second member has never been seen. The first
  game night in voice is the test.
- **A real button click.** Every tap path is covered by the harness against Node's recordings,
  and the test bot answers the signed endpoint. But no person has clicked a button on the Rust
  bot. The first click after the switch is the test (§6). Narrowed on 4 Dec (22:57 UTC): Discord
  re-verified the test bot's interactions endpoint through `PATCH /applications/@me`. A URL that
  can't answer was refused (`APPLICATION_INTERACTIONS_ENDPOINT_URL_INVALID`), and the Rust endpoint
  under a new spelling was accepted (then the original was restored). The log shows the two real,
  Discord-signed `type 1` pings answered at 22:57:51 and 22:57:54. So a real Discord signature
  passes the Rust check and a bad one is refused; what's left is a person's tap on a component.
- **The cut-off job's statement.** When a minute job is cut off at 60 s, Node cancels its query;
  Rust drops the job and the statement runs on until it ends. It is bounded by `statement_timeout
  = 30s`, which is set on every pool connection (`config/database.rs`) and is shorter than the
  60 s cut-off. So a stuck job holds at most one of the 10 pool connections, for at most 30 s, and
  cut-offs in later minutes can't pile up. Left as is.
- **Log format.** The container logs through the framework's formatter (`2026-…Z  INFO target:
  message key=value`), not Node's logfmt (`level=INFO message="…"`). The phrases the owner greps for
  are whole on one line, but a grep that relies on `message="` or `level=` must change. Also, in the
  drills every line carried `tick{tick="leadership"}` (shutdown and gateway lines too): the leadership
  span is entered wider than its tick. Cosmetic; a grep on the span name matches more than it should.
