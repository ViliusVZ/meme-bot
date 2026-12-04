# Parity: the Node QA scripts against the Rust test bot

The live half of "done" (rust-migration/PLAN.md): the QA scripts in `bot/scripts` (INVENTORY §5.2),
run against the Rust bot on the test bot slot (`meme-bot-dev`, `/bot-dev`). The recordings prove the
code; these prove the deployed bot against real Discord, real Postgres and the real admin routes.
The parity runner (the CI and deploy worker) fills in the results as packages land on the trunk.

## How to run

- **Test bot only.** The scripts default to it (`target.py`); never set `BOT=prod`. `qa_guard.require_idle()`
  stays: it refuses while anyone is in voice, a real night is on, or it's near 17:00.
- **Which bot is on the slot:** `curl -s https://srv2140520.hstgr.cloud/bot-dev/health` → `version` is
  the commit. The Rust bot is there after every trunk push (`bot-rs.yml`); `bot-rs/deploy/README.md`
  has the way back to Node.
- **Secrets:** the scripts read `bot/.env.qa` (gitignored, in the owner's checkout). Copy it into
  your worktree's `bot/` for the run and delete it afterwards.
- **Run from `bot/`:** `PYTHONIOENCODING=utf-8 python scripts/<script>.py`. Drills and anything that
  stops a container pause host-watch themselves; otherwise `ssh vps sudo host-watch pause 30m`
  first and `resume` after.
- **Logs:** `ssh vps app-logs meme-bot-dev [since]`.

## Scripts, what they need, results

Every script except `soak_watch.py` and `qa_stats.py` calls `qa_guard.require_idle()`, which reads
voice states through `/admin/discord`: nothing below runs until WP3 brings that route.
"`/admin/gamenight` X" means that action of the route; the route's actions come from several packages.

| Script | Needs | Uses | Status |
|---|---|---|---|
| `soak_watch.py` | WP2 | `/health`, docker stats, the journal | **ran** 4 Dec (see results) |
| `qa_drills.py` | WP2; WP3 (guard); WP5 for `all-connections` (`tick`), `handover`, `stop-*`, `restart-loop` (`plan`, `reset`, `tick`) | `/health`, `/admin/gamenight`, SQL, deploy-app | **lock-lost passed** 4 Dec (guard by hand); the rest wait for WP3 + WP5 |
| `qa_soak_force.py` | WP2, WP3 (`/admin/recap`, guard), WP5 (`plan reset tick`) | `/health`, `/admin/recap`, `/admin/gamenight` | waits for WP5 |
| `qa_stats.py` | WP4 (`stats`) | `/admin/gamenight stats` with stand-ins | waits for WP4 |
| `qa_rooms.py` | WP3 (guard), WP4 (`room rooms`) | `/admin/gamenight` | waits for WP4 |
| `qa_timing.py` | WP3, WP4 (`room rooms`), WP5 (`plan reset vote`) | `/admin/gamenight` | waits for WP5 |
| `qa_all.py` | WP3 (polls: `poll-render poll-vote`), WP4 (`room rooms`), WP5 (`plan vote copy late reset tick`) | `/admin/gamenight` | waits for WP5 |
| `qa_maybe_matrix.py` | WP3, WP5 (`plan vote copy reset tick`) | `/admin/gamenight`, reads cards back | waits for WP5 |
| `qa_slowpoke.py` | WP3, WP5 (`plan vote`) | `/admin/discord`, `/admin/gamenight` | waits for WP5 |
| `qa_leaveby.py` | WP3, WP5 (`plan vote`) | `/admin/gamenight` | waits for WP5 |
| `qa_late_ui.py` | WP3, WP5 (`plan tick vote`, late) | `/admin/gamenight` | waits for WP5 |
| `qa_admin_timing.py` | WP3, WP5 (`copy plan reset vote`) | `/admin/gamenight` | waits for WP5 |
| `qa_spontaneous.py` | WP3, WP6 (`lobby reset`) | `/admin/gamenight` | waits for WP6 |
| `qa_baseline.sh` | everything above | runs every suite, tap timings, memory | last, at the parity run |

Tools, not checks (run when needed, no result to record): `reset_gamenight.py` (WP5 `reset`),
`setup_test_server.py`, `roles.py`, `dc.py` (WP3 `/admin/discord`), `sql.py` (SQL only).
`capture_discord_errors.py` writes Node test fixtures. `export_d1.py`, `import-d1.ts` and
`encode_jingles.py` don't apply to the port.

Not covered by any script, checked by hand on the test bot: `/admin/voicedrill` and
`/admin/ghostcall` (WP8, WP6), `/admin/news` and the writer routes (WP7), `/ingest` and
`/admin/refresh-memes` (WP3), one real button press through `/interactions` (WP3; SPIKE open risk 4).

## Results

| Date (UTC) | Trunk | Script | Result | Notes |
|---|---|---|---|---|
| 2026-12-04 17:25 | 401a14c | WP3 checks (`qa_all.py`'s poll section, `require_idle()`, `/admin/discord`, auth, `tap`, `tick`, `/admin/refresh-memes`) | 17 passed, 0 failed | `require_idle()` now runs through `/admin/discord`. Redraw: 27 memes, none failed; before the admin routes lost the framework's 30 s limit (4549c31) it answered 503. `tick` ran all 17 jobs, no errors. |
| 2026-12-04 16:05 | 48251e2 | `qa_drills.py lock-lost` | 4 passed, 0 failed | stepped down → took over in 3 s. `require_idle()` replaced by a manual check (`/health` not busy, gateway voice snapshot 0 in voice) because `/admin/discord` isn't there yet. Production's connections (2, same pids) and its leader-lock pid were unchanged before and after. |
| 2026-12-04 16:00 | 48251e2 | `qa_drills.py all-connections` | terminated the test bot's backends; stopped at `/admin/gamenight tick` (404) | production unchanged, as above. Rerun with WP5. |
| 2026-12-04 16:06 | 48251e2 | `soak_watch.py --minutes 5 --every 30` | 10 samples, no problems | leader, gateway up, clock ≤ 33 s every sample; memory 31.1 → 31.2 MB (its own measure; `docker stats` says ~25 MiB). A real soak (hours) goes with the parity run. |

Measured on the test slot (4 Dec, 48251e2, gateway up, idle): about 25 MiB and 0.1–1.6 % CPU
(production Node: 110 MiB). Blue/green handover Node → Rust 147 ms, Rust → Rust 242 ms, one gateway
at a time; SIGTERM → gateway closed (1000) → stepped down in 0.15 s, exit 0 in 3 s.

## Side by side: Node and Rust on the same input

The recordings compare the Rust code with the Node code in-process, against a fake Discord, a test
database and a moved clock. The side-by-side runs both deployed images on the test slot, one after
the other, through the same admin-route sequence, and diffs what each left in the test server and
in the database.

**How a run goes** (a script, `bot-rs/parity/sidebyside.py`, to build when WP3 and the first
`/admin/gamenight` actions land):

1. Pick a scenario: one quiet, self-cleaning QA script (`qa_all.py`, `qa_maybe_matrix.py`, …) or a
   short list of admin calls, always on far-future QA days.
2. Put the Node image on the slot (`deploy-app`, the way back), wait for `leader`. Record T0 and a
   normalized dump of the tables the scenario touches (rows for the QA days only).
3. Run the scenario. Capture every message created after T0 in the test server's channels through
   `/admin/discord` (content, embeds, components, flags, `allowed_mentions` as seen by Discord),
   the database rows for the QA days, and the admin routes' answers.
4. Clean up (the scripts remove what they made; `reset` the QA days).
5. The same with the Rust image (re-run the last `bot-rs.yml` deploy, or `deploy-app` by hand).
6. Normalize (snowflakes → first-seen order, timestamps → offsets from T0, ids inside `custom_id`s
   → placeholders) and diff. Differences the plan allows (`tests/recordings.allowed.json`, the RNG
   exception) are applied before the diff.

First calibrate on Node against Node: whatever differs between two Node runs is noise to normalize.

**What it catches that the recordings don't:**
- Discord's own answers: a card Discord rejects (component or embed limits, a bad emoji, a
  `custom_id` over 100 characters), or edits that land differently on a real message.
- Real Postgres: citext comparisons, constraints, `ON CONFLICT` races, statement timeouts, and the
  migrations on the real test-bot schema instead of a freshly built one.
- The deployed shape: env parsing from the real `config.env`/`secrets.env`, the HTTP layer behind
  Caddy (status codes and bodies of the admin routes, auth, the body limit, trusted hosts: this is
  what the first deploy's 400 would have been caught by), and the real clock and scheduler.
- Behaviours with no test (INVENTORY §5.3), which no recording covers.
- Which bot does a thing first when timing matters (the minute tick against an admin call), within
  the limits of running one after the other.

**What it won't catch:** voice audio (nobody listens), people clicking (the `tap` action stands in),
and anything random unless both bots draw the same sequence.

**Cost:** about 3 to 4 hours to build and calibrate, and about 10 minutes of slot time per scenario
(two switches of about 10 s each plus the scripts). It needs WP3's `/admin/discord` to read the
messages back, so it is built when WP3 lands.
