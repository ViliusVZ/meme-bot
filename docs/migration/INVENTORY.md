# Meme bot (`bot/`): inventory for the Rust rewrite

Source: `bot/` at `origin/main` 1e5feca. Everything below was read from code; "unknown" says where I looked.
No values of secrets appear here. Line numbers are `bot/src/<file>.ts`.

Stack today: Node 24, TypeScript, Effect 4.1.4 (services and layers), Drizzle 1.0-rc5 on Postgres (`@effect/sql-pg`), `@discordjs/ws` 2 (gateway), own REST client over Effect HttpClient (`@discordjs/rest` is in `package.json` but not imported by `src/`), `@discordjs/voice` 0.19.2 + DAVE, `opusscript`, `prism-media`, `fast-xml-parser`, Effect `HttpRouter` on `node:http`. The top-level README mentions Fastify, but no Fastify code is left; `app.ts` copies Fastify's error, 404 and HEAD behaviour on purpose.

Sections: [1 Modules](#1-modules) · [2 Behaviours](#2-behaviours) · [3 Contracts](#3-contracts-that-must-not-change) · [4 Time and concurrency](#4-time-and-concurrency) · [5 Testing](#5-testing) · [6 Work packages](#6-work-packages)

---

## 1. Modules

`bot/src` has 59 files and 16,299 lines. "Deps" means internal imports; `config`, `db/db`, `db/schema` and `clock` are left out when the file also uses most of the shared base. "Tests" means the `bot/test/*.test.ts` files that import the module directly; many more modules are covered indirectly through `runtime` and `app`.

| File | Lines | Purpose | Deps (internal) | Tests |
|---|---|---|---|---|
| main.ts | 83 | Process entry: migrations → HTTP server → leadership loop → wait for signal or stall → ordered shutdown; 35 s hard exit; crash alerts | alerts, app, leadership, runtime, shutdown | (none) |
| runtime.ts | 131 | Layer graph (all services), logfmt logger, optional OTLP | everything | http, interruption, jokes, metrics, news, overrides, paths, resilience, shutdown, spontaneous |
| config.ts | 216 | Env parsing, `AppConfig`, per-call overrides (`quiet`, `players`), `allowedMentions` | – | config + 14 others |
| clock.ts | 9 | `nowSec`, `nowIso` (ISO with ms, `Z`) | – | activity, flows, live, starts, time |
| json.ts | 8 | `jsonText` = JSON.stringify | – | – |
| lifecycle.ts | 28 | `leader`, `shuttingDown` flags for /health | – | leadership, shutdown |
| shutdown.ts | 36 | Ordered shutdown steps | background, lifecycle | shutdown |
| metrics.ts | 41 | OTLP counters and histograms | – | http, metrics |
| background.ts | 57 | Tracked fire-and-forget fibers; failure → alert; drain on shutdown | alerts, metrics | alerts, config, interruption, live-clock, metrics, shutdown |
| verify.ts | 27 | Ed25519 signature check of interactions | – | (through http) |
| localtime.ts | 82 | Europe/Vilnius wall time ↔ unix (DST two-pass), poll hour per weekday, weekday names | config | flows, paths, time |
| db/db.ts | 104 | Pg pool, Drizzle, migrations under an advisory lock | config | db, migrations + 25 |
| db/schema.ts | 542 | Drizzle tables (see §3.1) | – | most |
| discord.ts | 370 | REST client v10: retries, typed errors, webhooks, multipart voice messages | channels, json, metrics | discord, discord-errors, config, + |
| channels.ts | 61 | In-memory guild channel cache fed by the gateway | – | discord, gateway, presence |
| alerts.ts | 166 | Owner DMs: dedupe, burst cap, gateway watchdog | discord, metrics, presence | alerts + 10 |
| gateway.ts | 216 | `@discordjs/ws` connection, intents, event dispatch | alerts, channels, presence, voicelink | gateway, leadership |
| presence.ts | 136 | In-memory voice state per user, activities, change PubSub | clock | presence + 16 |
| leadership.ts | 122 | Postgres advisory-lock leader election and the leader's term | botvoice, gateway, lifecycle, live, scheduler | leadership, shutdown |
| scheduler.ts | 136 | `Ticker`: minute loop, exact start timers, stall watchdog | alerts, gamenight, jobs | leadership, resilience, starts, ticker |
| jobs.ts | 216 | Ordered minute jobs, 60 s limit each; daily meme post; meme recaps | most feature services | flows, interruption, memes, metrics, news, paths, ticker, time-driven, traces |
| live.ts | 226 | Leader-only voice event loop (moves, playing, timers) | activity, alerts, background, botvoice, gamenight, late, presence, spontaneous, voice | botvoice, early, leadership, live-clock, live, time-driven |
| app.ts | 653 | HTTP routes: /interactions, /ingest, /admin/*, /news/*, /jokes, /health; slash command list | most | http, jokes, news, overrides, paths, resilience, spontaneous |
| interactions.ts | 551 | `custom_id` routing, slash commands, 3-second answers | most | interactions + 11 |
| ui.ts | 188 | Meme, joke, leaderboard and stats message layouts | discord, jokes, memes | (through interactions/jobs) |
| hub.ts | 157 | /help guide, pinned HQ panel, games manager | botvoice, games | hub |
| panels.ts | 107 | Private (ephemeral) copies of cards kept in sync for 14 min | discord | panels, time-driven |
| memes.ts | 228 | Meme pool, votes, streaks, leaderboard, recap claims | – | flows, interactions, memes, paths |
| reddit.ts | 204 | Meme pool refill from r/ProgrammerHumor (feeds, embed or devvit) | alerts, memes, newsfeeds | embed, reddit, time-driven |
| jokes.ts | 206 | Morning joke stock, daily post, votes | localtime, memes, ui | jokes |
| memeshame.ts | 169 | 19:00 call-out of people who stopped voting on memes | localtime, memes, roasts | flows, interruption, paths, time-driven |
| games.ts | 61 | Game list (citext names, emoji, plays) | – | flows |
| nights.ts | 41 | Night row lookup, `isOver` | localtime | flows, maybe-matrix, paths, playnow, ticker, time-driven, time |
| gamenight.ts | 3208 | The game-night planner: card, votes, stages, holds, deadlines, nudges, roasts, ghost calls, showing up, Coming?, starts, rendering | almost all | 16 files |
| snooze.ts | 148 | Snooze of the automatic daily card | alerts, localtime, memes, nights | flows |
| roasts.ts | 243 | Roast lines and the shared no-repeat bag (`draw`) | – | flows, roasts, streaks |
| streaks.ts | 327 | Late-answer streak lines, streak breaks | localtime, roasts | streaks |
| attendance.ts | 160 | `night_attendance` rows, late slips (ETA) | discord, voice | flows, interruption, paths |
| late.ts | 191 | Latecomer watch after the start, late-slip actions | alerts, attendance, botvoice, gamenight, voice | botvoice, early, flows, interruption, live-clock, paths |
| voice.ts | 457 | Game voice rooms: open, move, archive, delete, events kept alive | alerts, channels, games, presence | discord-errors, flows, interruption, live-clock, paths |
| spontaneous.ts | 1024 | Lobby question, unplanned sessions, pull-in, early birds, game names | alerts, botvoice, gamenight, games, lines, presence, voice | botvoice, coming, early, interruption, live-clock, spontaneous |
| activity.ts | 442 | Voice segments, stats panel, weekly/monthly/yearly recaps | games, memes, spontaneous | activity, botvoice, early, interruption, live-clock, spontaneous |
| polls.ts | 226 | /poll polls with secret votes | panels | flows, interactions, paths |
| cleanup.ts | 155 | 03:00 sweep of #game-night | localtime, memes, nights | interruption, paths, time-driven |
| news.ts | 1027 | WoW news v2: collect, filter, ripen, queue for the outside writer, post cards | alerts, background, downtime, newscard, newsfeeds | interruption, news |
| newscard.ts | 209 | News rules (hotness, age), write-up checking, card layout | newsfeeds | downtime, news |
| newsfeeds.ts | 347 | Reddit readers: RSS feeds, embed widget, Devvit relay; pacing | config | embed, news |
| downtime.ts | 694 | WoW Forever EU downtime cards and reminders | background, botvoice, lines, newscard, newsfeeds, presence | downtime |
| botvoice.ts | 575 | **Voice-only.** Bot joins voice, speaks lines and jingles, early-bird beep | alerts, clips, jingles, lines, presence, roasts, tts, voiceconn, voicelink, voices | botvoice, downtime, interruption, leadership, live-clock |
| voicelink.ts | 119 | **Voice-only.** Adapter between our gateway and `@discordjs/voice` | – | botvoice, gateway |
| voiceconn.ts | 94 | **Voice-only.** Join and play via `@discordjs/voice` + DAVE | opusogg, voicelink | botvoice, downtime |
| clips.ts | 55 | **Voice-only.** TTS clip cache (`voice_clips`) | lines, tts | botvoice |
| jingles.ts | 3 | **Voice-only.** Two base64 WebM Opus jingles | – | – |
| lines.ts | 311 | Spoken lines and markup; also `comingLine` (text) and `spokenName` (used by ghost calls) | voices | botvoice, tts |
| voices.ts | 72 | Edge/Gemini voice lists, casting pools | – | tts |
| tts.ts | 277 | Edge read-aloud WebSocket TTS + Gemini TTS fallback; `pcm` for voicemails | edgetoken, opusogg | botvoice, calls, downtime, tts |
| edgetoken.ts | 179 | `Sec-MS-GEC` token (port of `edge-tts` drm.py) | – | tts |
| opusogg.ts | 178 | PCM → Ogg Opus (opusscript), WebM → PCM | – | tts |

Other code in the repo: `trio-relay/` is a Devvit app (`src/server/server.ts`) that serves `POST /external/read` to the bot's `REDDIT_SOURCE=devvit` reader. It is a separate deployable and stays out of the port. `bot/scripts/` holds the QA scripts and gates (§5). `bot/drizzle/` holds 22 migrations.

---

## 2. Behaviours

Each statement can be tested. Constants are given as `NAME value`. "Trio" means the configured `PLAYERS`, unless a statement says override players. Times are Europe/Vilnius (`TIMEZONE`) unless marked UTC. **⚑** marks a contradiction or a rule that looks accidental.

### 2.1 Game night: stages (gamenight.ts)

- One row per local day (`game_nights.day` PK). Stages: `ask → game → time → set`, or `off`. Every stage change is a compare-and-set: `UPDATE … SET stage=to, stage_at=now WHERE stage=from` (`advance`). Moving off `ask` also clears `paused_until`.
- **Automatic card:** the minute job `start` calls `startNight()`. It posts today's card only when the local hour equals `pollHourOf(day)` (`GAME_POLL_HOUR` 17, or `GAME_POLL_HOUR_WEEKEND` 14 on Saturday and Sunday), no row exists yet and the day isn't snoozed.
- **/playtoday and 🎮 Play today** (`startNight(user)`) work at any hour and ignore snooze. They insert the row with `started_by=user` and count as that user's ✅ yes and "any time".
- **📅 Plan a day** (`plan:{day}`) works for today through today+6. It is idempotent: a day that already has a card answers "**{when}** already has a poll" with a link.
- A post that fails keeps the row with `message_id NULL`. The `retry` job (`retryCards`) reposts `ask` cards for today and later. A card someone deleted (edit returns NotFound) sets `message_id NULL` and gets reposted the same way.
- On a new card, `streaks.claimBreaks(day)` runs, and the card shows streak-break lines as `-# 🏅 …`.
- When a planned card starts (`started_by` set), the bot sends a loud nudge to the other two: "🎮 <@by> wants to play tonight|on {Weekday}! Are you in? ⬆️".
- **ask:** answers are ✅ yes, 🤔 maybe and ❌ no. It moves `ask→game` only when every player answered yes. When everyone has answered and someone said no, the night goes `off` and the "no" voters are roasted.
- **One-tap card (ask stage):** the buttons `pick:now`, `pick:{unix}` (3 usual times), `pick:any`, `game:{name}` and `custom` answer yes and pick a time or game in one tap (`commitYes`).
- `commitYes` also casts a game vote for `assumedGame` (`usualGame`): over the last 21 days of started nights, the top game when it has at least 2 nights and at least 60 % share.
- **game:** most votes wins once everyone has voted. On a tie, `renudged='split'` is set once and the bot nudges "🔁 Split vote! … re-vote until two of you agree ⬆️". Votes stay open and the picks are revealed.
- `STEP_WAIT` 15 min: a game or time step with at least one pick closes with the picks it has once `stage_at` is 15 min old (`closeStep`). Those who didn't pick "go with the group" (`gn:group:{day}`).
- **time:** each player taps the earliest time they can start; start = max(latest pick, now). 🏁 leave-by is the `until` vote. The time is locked only if `firstLeaveBy − start ≥ 3600` (`fit`). Otherwise the bot nudges once per distinct clash key `{leaver}@{leaveBy}/{lateFrom}` ("⚠️ The times don't fit together yet").
- Players with `pick:any` ("any time") are left out of the time fit.
- **set:** `lockIn` creates a Discord scheduled event and posts "🎉 [@pings] it's on! {emoji} **G** at <t:t> (<t:R>)". It pings the players other than the actor who aren't in voice; when nobody is pinged, the post is SILENT.
- When the locked start is ≤ now, the night starts at once (`startNow`).
- Time options: future day → 16:00–21:00 on the hour. Today → `first = ceil((stage_at+45 min)/30 min)·30 min`, then +0, +1, +2, +4, +6 half-hours; past slots are dropped; with fewer than 3 left, the list is rebuilt from now. Voted times are always kept. At most 8 buttons.
- Quick row (today only): `soon:{0|15|30|60}` are "Now", "In 15 min", "In 30 min" and "In 1 h", each rounded up to the next 5 min.
- Custom time parse: `^(\d{1,2})(?:\s*[:.h]?\s*(\d{2}))?$`. An hour < 6 means the next calendar day when the time is not today or already past.
- Custom time errors: earlier than now+120 s → "**HH:MM** has already passed ⏰"; today and more than 18 h ahead → "That's a bit far out…".
- **Leave-by:** must be at least now+1 h ("Leaving by **X** doesn't leave time to play 😅"), and at least 1 h after the start.
- **Secrecy:** `ask` votes are secret until everyone has answered, but are shown as soon as there is any maybe. `game` votes are secret until everyone has voted. `time` votes are secret until everyone has voted, but are shown when there is a clash. Once a night is decided, all picks are revealed (`revealOff`).
- **"All together or not at all"** (owner, header): anyone bailing (🚪 `out`, or 😴 on a late slip) calls the night off for everyone, even after the start, and they get roasted.
- `out` more than 4 h after the start → "That game night is already history 🕰️".
- **Reopen** (`reopen`, off cards of today or later only) resets every night column and deletes the day's votes and attendance (`clearDay`). It counts as the reopener's yes and sends a loud nudge to the others.
- **⚡ Ready now** (`readynow`): a set night, not started, starting today. Each tap counts for `READY_FOR` 30 min, and being in voice counts too. When all players are ready, the night starts at once ("⚡ Everyone's ready: starting now!").
- **Running late** (`late:{5|15|30|60}` on the set card) before the start: `start_at = GREATEST(planned_start, max ETA, now+60)`, and `planned_start` keeps the original. Tapping the same ETA again undoes it. A moved start PATCHes the event start (and the end if needed) and posts "⏰ <@u> is running … late, so we start at **X**".
- **Switch game** (`switch:{game}`) on a set night changes the game. If the night has started, it opens the new room and moves players from the old night rooms into it.
- `nights.isOver`: a day ≥ today is never over. A past day in a stage other than `time` is over. A `time` stage stays open until day 00:00 + 30 h (06:00 the next day).
- `closeStale` (job `close`) closes past open cards. The ghosts are blamed only when `now − stage_at ≥ 1 h` (`fair`); otherwise the close note is "Not everyone was in. Maybe tomorrow 🫡" (ask) or "The day ended before we agreed. Maybe tomorrow 🫡".
- A tap on a card whose day is over closes it and answers "That poll has closed. Start a new one with **/playtoday** 🎮".

### 2.2 Holds and maybes

- `HOLDS [2h, 1h]`: when everyone has answered, nobody said no, nobody is paused and `maybes < 2`, the night is put on hold until `awakeTime(now + HOLDS[maybes])`. That is a compare-and-set of `maybes+1` and `paused_until`. The bot posts a no-ping nudge "🤔 … aren't sure yet, so tonight is on hold until …".
- When the hold ends (`resumeNight`, from `maintain`): `paused_until=NULL`, `stage_at=now`, and `warned` and `renudged` are cleared. The `maybe` ask votes are deleted and their users are stored in `gn:wasmaybe:{day}`. Those users get a loud nudge: "⏰ Decision time…" (first hold) or "⏰ Final call…" (`finalCall` = `maybes ≥ 2`).
- On the final call, "maybe" is refused ("No more maybes: this is the final call. ✅ In or ✖️ out?"), and a maybe still standing counts as a ghost (`culprits`).
- Deadline after a hold: `AFTER_HOLD` 1 h (`deadlineFor`: +1 h in the ask stage when `maybes>0`, else +3 h).
- A ✖️ always beats a maybe (help text). Saying no clears that player's time vote and "any time".

### 2.3 Deadlines, reminders, call-offs

- `VOTE_WINDOW` 3 h from `stage_at` (or 1 h after a hold).
- A day planned ahead gets at least that day's 12:00 local.
- `awakeTime` moves any deadline or hold end that falls between 00:00 and `MORNING` 09:30 to 09:30.
- Reminders run only when the local hour is ≥ 9 (`awake`). **⚑** `MORNING` is 09:30 but reminders start at 09:00.
- **Re-nudge** (`RENUDGE_AFTER` 3600): ask stage, missing voters, `t − stage_at ≥ 1 h`, `renudged ≠ stage` → CAS → `chase(missing, "⏳ still waiting on you: are you in tonight|on X? ⬆️")`.
- **Last call** (`WARN_BEFORE` 30 min): `t ≥ deadline − 30 min` and `warned ≠ stage` → CAS → `chase(missing, "⏳ Last call: N min to vote, or game night's off and you get roasted 🔥 ⬆️")`.
- During a split (game stage, everyone voted) the warning is "⏳ Still split: N min for two of you to agree…". At the deadline, a split night goes off with "🤷 We couldn't agree on a game in time. Maybe tomorrow 🫡" and nobody is roasted.
- At the deadline with missing voters: `callNightOff(who)` → `off`, `roast={who, stage}`, `roast_due=awakeTime(now)`.
- `chase` appends the streak lines (`> line`) and records `chases` rows.
- **Nudges:** at most one live nudge per night (`nudge_id`); the previous one is deleted first. A nudge skips players who are "sitting with others in voice" and replies to the card.
- A nudge is "loud" (users in `allowed_mentions`) only when someone must act tonight. Otherwise it goes out with no mentions and the SILENT flag 1<<12.
- `callNightOff` also starts ghost calls (§2.6) and tells spontaneous that the night changed.
- REASON labels are `no` "❌ said no", `ghost` "👻 didn't vote in time" and `out` "🚪 bailed".

### 2.4 Roasts (roasts.ts, gamenight `postRoastOf`, job `roasts`)

- Posted once: CAS `roasted_at=now WHERE stage='off' AND roast IS NOT NULL AND roasted_at IS NULL AND roast_due<=now`. A failed post resets `roasted_at`.
- Format: "🔥 **{What} is off** · {blame}" (or "🔥 **Nobody's in, so {what} is off**"), then "\n> {line}". It pings all players and replies to the card. `gn:roastmsg:{day}` = `{id, content}`.
- Roasts posted between 00:00 and 09:30 wait until 09:30 (`roast_due`).
- When the night comes back (late yes on a ghost call, or showing up), the roast title gets struck through: regex `/\*\*([^*\n]+ is off)\*\*/` → `~~$1~~` (`strikeRoast`).
- Lines: 3+ culprits → family `trio` (15 lines). 2 culprits → `duo` (13 lines + the pair's own 3). 1 culprit → `solo` (30 lines + their own 13). Placeholders `{who} {a} {b} {V} {K} {L}` become mentions.
- **No-repeat bag** `draw(family, all, fits)`: runs in one transaction with `SELECT … FOR UPDATE` on `roast_bags`. It drops queued lines no longer in the family and takes the first queued line that fits. If none fits, it reshuffles the whole family with Fisher–Yates on the seeded `Random`, never opening a cycle with `last_line`.
- Bag families: `solo duo trio memes late:{two|four|seven|habit|broken} voice:{start|late|early|lobby} voice:cast:{lang}`.
- The bags store line **text**, so ported line text must match byte for byte, or the bags restart.
- Hard-coded Discord user ids V, K and L live in roasts.ts, memeshame.ts, streaks.ts and lines.ts. L is also the default of `GHOST_CALLS`.

### 2.5 "Coming?" pings (gamenight `calledIn`, `comingGone`)

- Fires when exactly two players have been in one voice channel for ≥ `SETTLE` 30 s, the third hasn't answered no, the night isn't `set`, and the Lobby question isn't dismissed or undone.
- Sent once per night per third player: claim `gn:called:{day}:{third}`.
- Message: `comingLine` "🎧 <@third>, A and B are in <#ch>[ for {emoji} **G**]. Coming?". It pings the third only and replies to the card.
- Buttons: `gn:{day}:coming:{0|15|30|60}:{third}`, `gn:{day}:comingat:{third}` (modal) and `gn:{day}:nottonight:{third}`.
- Only the asked player can answer ("That one's for <@asked> 🙂"). They answer once, claim `gn:answered:{day}:{user}` ("You've already answered that one 🙂").
- "Coming" answers count as yes plus a time vote (a time ≤ now also counts as ready). The bot posts a SILENT line "🏃 <@u> is on the way." or "⏰ <@u>: there by HH:MM.".
- "Not tonight" counts as an ask no and adds the user to `gn:nottonight:{day}`. The bot posts a SILENT line "😴 <@u> is out tonight." (id in `gn:outlines:{day}`) and calls the night off **without** a roast. If the night later comes back, that line is struck through.
- When neither of the two is in voice any more and the third hasn't answered, the message is edited to "🎧 <@third>, {names} were in <#ch> until HH:MM." and its buttons are removed (`gone`).
- Once a room opens (`pointComing`), the Coming? message is edited to point at that room.

### 2.6 Ghost calls (gamenight "GHOST CALLS", job `calls`)

- Owner rule (30 Nov): when a night is called off **today**, each blamed ghost listed in `GHOST_CALLS` gets a "call". Claim `gn:calls:{day}:{user}` = `{n:0, next:now}`.
- Each round, every `CALL_EVERY` 15 min, has 7 steps: rings 0–4 `RING_GAP` 5 s apart, step 5 is a voicemail, step 6 is the question with `gn:{day}:call:yes` ✅ "I'm in" and `gn:{day}:call:no` ❌ "Not tonight".
- Each step is a CAS on the settings JSON (`n`, `step`, `done IS NULL`). A new round deletes the previous round's rings and moves `q` to `oldQ`. Voicemails stay.
- The calls go by DM. If the DM is rejected (DiscordRejected), the user's calls move to #game-night: one question per round with a mention, no rings and no voicemail.
- Voicemail: `Tts.pcm(line, castPool("en")[(n−1) % len])`. Audio under 0.25 s counts as a failure. The audio is encoded to Ogg Opus and sent as a Discord voice message (flag 8192, waveform). On any failure the text is sent instead: "🎙️ Voicemail from Klodas: “{line}”".
- Stops:
  - at midnight: "📞 N missed call(s). Game night is over for today.";
  - on an answer;
  - when the user joins another player in voice (counts as yes, "voice").
- Late yes (`lateYes`) reopens the night at its roast stage. If other players were also blamed, it stays off and says why. If it reopens, it strikes the roast and posts "📞 <@u> finally answered: in! Game night is back on. <@o1> <@o2> ⬆️".
- Late no records an ask no.
- A round abandoned mid-way (last step older than `STALE` 20 s and not running in this process) is resumed by the minute job.
- **⚑** `runningRounds` is a per-process in-memory Set, and rounds run with `forkDetach`, so they are **not** tracked by Background and are not drained on shutdown.
- `/admin/ghostcall` (test bot only): one test round with the prefix "[test, ignore] ", key `gn:calls:test-{day}:{user}`; or, with `channel`, only round 1's voicemail.

### 2.7 Showing up in voice (gamenight `showedUp`, `early`, spontaneous `early`)

- Owner rule "showing up is an answer". **⚑** The code requires **all** players in one channel ("a no or a not tonight never shrinks who has to be there"), while the header says "everyone who hasn't said no".
- Condition: all players have been in the same channel ≥ `SETTLE` 30 s (since = max open `voice_segments.started_at` in that channel). In that case the night is on **now**, whatever its stage, even `off`.
- Exceptions:
  - `gn:hangout:{day}` set;
  - the Lobby question was dismissed or undone (`leftAlone`);
  - ≥ 2 players shown playing a different known game.
- A set but not-started night starts early (`claimStart` with `early=t`).
- Game choice, in order:
  1. the card's game;
  2. the strict leader of the game votes;
  3. a game ≥ 2 players are playing (Discord activity);
  4. an open game room's game;
  5. `usualGame`;
  6. otherwise nothing happens.
- Effects: CAS to `set` with `start_at=t`. The previous state is stored in `gn:showed:{day}` (`{prev, showed, how, line}`). A night that was off gets its roast and out-lines struck through.
- The bot posts a SILENT head line: "🎧 Everyone's here, so game night is on: {emoji} **G**{why}." or, when the night was off, "🎧 Called off? Apparently not: …". Buttons: `gn:{day}:hangout` 🛋️ and up to 2 `gn:{day}:switch:{game}`.
- `hangout` restores `prev`, edits the line to "🛋️ Just hanging out. The card is open again.", sends rooms' players back to the Lobby and sets `gn:hangout:{day}`.
- `gn:invoice:{day}` (constant `IN_VOICE`, gamenight.ts:1956) holds who the card last showed in voice. When that set changes, the card is refreshed so its "-# 🎧 In voice now: …" line stays current.
- Spontaneous "early" (a locked night within 3 h, all here for 30 s) starts the night early.

### 2.8 Starts, late slips and grace (gamenight `claimStart`/`startReminder`, late.ts, attendance.ts)

- `claimStart`: uninterruptible CAS `reminded=true [start_at=early] WHERE stage='set' AND reminded=false AND start_at=n.start_at`. On failure the claim is released (`reminded=false`, `start_at` restored) and an alert is sent ("the start ping" or "the early start").
- **Grace:** for an early start or `start − stage_at < 600`, `gn:grace:{day}` = `{until: start+600}`.
- `startReminder`:
  - opens the room (`openRoom(game, emoji, {day, move:false})`) and sleeps until the exact second;
  - PATCHes the event to status 2 (active) in parallel;
  - moves the Lobby into the room and marks everyone already there arrived;
  - pings only the players missing (minus `skip`); the post is SILENT if nobody is pinged;
  - calls `botVoice.nightStarted`.
- After the claim: games.plays += 1, `spontaneous.absorb(day, game)` (an unplanned session of the same game is merged in and uncounted), refreshCard.
- Missed starts: the `maintain` job claims set, unreminded nights with `start_at` in [now−30 min, now].
- **late.watch** (job `late` + every Lobby join): nights `set`, `reminded`, `start_at ∈ (now−3h, now]` (`WATCH_FOR` 3 h) that have an open room. For each configured player:
  - in the room → arrived (`arrived_at=start_at` if within grace, else now) and the slip is edited. Outside grace, `botVoice.latecomer(mins)` plays.
  - in the Lobby → moved to the room and marked arrived.
  - otherwise, outside grace, after `LATE_AFTER` 10 min (or 10 min after their ETA) → claim a `late` row and post a slip that pings them only.
- The voice lookup uses Presence first, then REST. On an error the player is skipped ("never act on a guess").
- **⚑** late.ts and live.ts use the configured trio, not admin override players.
- Slip buttons `late:{day}:{user}:{5|15|30|out}`. Only the owner may tap ("That's not your late slip 😄"). `out` → state `absent` + `bailFromSlip`, so the night goes off for everyone and they are roasted.
- ETA: `declare` → state `eta`, `eta=now+mins·60`, and the slip is edited or posted (replying to the card).
- Slip states render as:
  - arrived: green, "✅ <@u> made it[, N min late][ (right on their ETA 👏) | 🐢]". 👏 means arrived ≤ eta+120 s; 🐢 means ≥ 20 min late.
  - eta: "🏃 … ETA …".
  - late: "⏰ <@u> we've started **G** in <#room>. Running late?".
  - Container accent 0xfee75c.
- After a bail, the slips are retired: "🚪 <@u> bailed, so game night's off. Roast below 🔥" or "~~⏰ Running late?~~ Never mind <@u>, game night's off 🫡".
- Events: `createEvent` with end = min(leave-by, start+3 h), start ≥ now+60 s, end ≥ start+15 min, privacy 2, entity_type 3 (external), location "Terrible Trio 🔊".
- While a room is occupied and `event_end − now ≤ 10 min` (`EVENT_MARGIN`), the end is extended to now+30 min (`EVENT_EXTEND`).
- When the room is archived, the event is ended (status 3). A bail ends a live event or deletes a future one.

### 2.9 Voice rooms (voice.ts)

- `openRoom(game)` reuses the newest row for that game: an open one, or an archived one moved back (reset `archived_at`, `pulled=[]`, `created_at=now`). It first checks that the channel still exists (GET; 404 → row forgotten).
- New room: uninterruptible placeholder row `pending:{game lower}`, then `POST /guilds/{g}/channels` `{name "{emoji|🎮} {game}"[:100], type 2, parent VOICE_CATEGORY_ID, bitrate 96000}`, then the row id is updated. A concurrent opener polls 20 × 700 ms (RoomStillCreating). Placeholders older than 5 min are dropped.
- Channel order: Lobby, the new room, then the rest by position (PATCH guild channels).
- `move` (default true) moves every player in the Lobby into the room via `PATCH /guilds/{g}/members/{u} {channel_id}`.
- Wrap-up: an empty room is archived at `last_seen + EMPTY_GRACE 15 min`, or `created_at + NEVER_JOINED_GRACE 60 min` if nobody ever joined. It moves to the category "🗄️ Recent games" (type 4, created at position 99 when needed, deleted when empty).
- Archived rooms are deleted after `ARCHIVE_TTL` 3 days. Joining an archived room revives it.
- `maintainRooms` (job `rooms`) does all of the above every minute, plus the event extension. It skips everything when the voice lookup fails.
- `roomLine` texts and `roomPicker` (select `room:open`, button `room:other` → modal `room:other` field `value`).

### 2.10 Spoken lines, casting, jingles (botvoice.ts, lines.ts, voices.ts) — voice-only

- Owner timing rule: connection ready → `READY_GAP` 3 s → sounds → `LEAVE_GAP` 3 s → leave. Further limits:
  - `READY_WITHIN` 10 s or the visit is given up;
  - `VISIT_CAP` 30 s from join to leave;
  - leave at once when the channel empties (not on drills);
  - one visit at a time;
  - queued items older than `FRESH_FOR` 20 s are dropped;
  - items for the same channel are merged into one visit.
- Leader only. The queue runs inside the term, and the bot leaves voice on term end and on startup.
- Toggle: `settings.bot_voice {on, by}`, default `BOT_VOICE` ("on"). It is the 🔇 button `hub:voice` on the HQ panel.
- Moments:
  1. Night start: the `night` jingle plus a START line (always contains `{game}`). It waits until ≥ 2 players are in the room, for up to 3 h.
  2. Latecomer: a LATE line with `{who}` and "{mins} minutes".
  3. Lobby question: a LOBBY line.
  4. Early bird: exactly one player alone in the Lobby or the night's room, before a set night ≤ 3 h away, alone for a random 4–9 min (`BIRD_MIN`/`BIRD_MAX`). Plays the `beep` and an EARLY line. Once per person per night (claim `lone_birds`).
- Each spoken line is also written in #game-night as "🔊 {room}: “{words}”" plus "*{English}*" for foreign spans (no mentions).
- Markup: `‹lt›`, `⟦xx:…⟧` (xx in de es it pl ja fr; the English is registered with `tr`), `‖` (hand-over), and a leading `[slow|fast|whisper|shout|gemini: dir]`. Rates: slow −12 %, fast +12 %, others 0, capped at +15 % to fit `TALK_CAP` 10 s at 12 letters/s.
- Casting: each piece takes a voice of its own language from the bag `voice:cast:{lang}`. A hand-over picks the most contrasting voice. If a voice gives no audio, `safeVoice(lang)` is used instead.
- Gemini lines: the voice is chosen once and stored in `settings.voice:gemini:{sha256(style\ntext)[0..24]}` (a voice name, or `"edge"` if Gemini's reading was > 15 s). They are made ahead by the `voice` job, at most 4 per minute, within `GEMINI_DAILY` 20 per UTC day.
- Speech failures send at most one alert per 6 h ("making the bot's speech").
- Downtime lines (`DOWNTIME.soon|now|later|players|realms`) are spoken where most players are.

### 2.11 Gemini clips and TTS (tts.ts, clips.ts)

- Edge: one WebSocket per line to the unofficial read-aloud endpoint, with SSML. Format `webm-24khz-16bit-mono-opus`. Timeouts: 15 s for synthesis, 5 s to open.
- If Edge fails, the line goes to Gemini (voice `Charon`) when `GEMINI_API_KEY` is set and `spare !== false`.
- `gemini:<Name>` voices always go to Gemini, with the style prompt `"{style}: {text}"`.
- Gemini budget: `settings.gemini_tts_budget {day (UTC), used}`. A 429 marks the day used up. Readings longer than 15 s are refused ("too long").
- Clip cache: `voice_clips.key = sha256(voice\ntext[\nrate|pitch|volume|style])` (hex), insert on conflict do nothing.

### 2.12 Downtime lines (downtime.ts)

Full rules in my notes; the contract summary is in §3.5. Key statements:
- Every minute (in the background, one at a time): the launcher notice (always), Blizzard forum notices from `news_stories` (`reason='downtime notice'`, last 24 h), realm status every 2 min, and the forum burst every 2 min, backing off to 30 min while failing.
- A burst = ≥ `BURST` 3 threads matching `BURST_TITLE` created within 15 min, the last one ≤ 1 h old.
- One `downtimes` row per downtime. Its card is claimed (`message_id='posting'`) and posted once **not silent**, mentioning the trio (`allowed_mentions.users`). Edits happen only when the rendered text changes, and notify nobody.
- Reminder: once, 1 h before a planned start, when the card went out ≥ 75 min before the start. Between 00:00 and 08:00 local, with nobody in voice, it goes out SILENT with no mentions.
- A downtime closes when:
  - the notice is gone → back, or cancelled if it hadn't started yet;
  - all realms are online;
  - end+15 min has passed, unless a realm is still down;
  - a Blizzard post gave no times → 6 h;
  - players have been quiet for 1 h (forum source).
- A notice whose own end has passed never creates a card. A burst within 1 h after a downtime ended counts as its aftermath and creates nothing.

### 2.13 Stats and recaps (activity.ts)

- Voice tracking (`track`, transactional): one open segment per user (unique partial index). A segment is extended if seen within `GAP` 150 s in the same channel; otherwise it is closed and a new one opened (`game` = the room's game).
- Calls: intervals with ≥ 2 players in one channel, merged across channels when the gap is ≤ `CALL_GAP` 180 s.
- Stats panel: `st:{week|month|year|all}:{offset}[:share]`, offset clamped to [−520, 0], accent 0x3498db. Ephemeral unless shared ("-# 📣 Shared by @u"). Weeks run Monday–Sunday.
- Recaps (job `recaps`): local hour ≥ 10. Monday → week, the 1st → month, 1 January → year. Claim `recaps.period = games-{kind}:{period start day}`. A quiet period (no calls, no nights) keeps the claim and posts nothing. A failed post releases the claim.
- Recap messages contain "recap ·", which the 03:00 cleanup uses to keep them (§2.21).

### 2.14 Streaks (streaks.ts)

- A card counts as late for a player when the player was a ghost in its roast, or (cards from `TRACKED_FROM` "2026-11-16" on) was chased on it. For older cards: any non-maybe vote more than 1 h after its stage opened.
- Standing: streak = consecutive late cards from the newest (a reminder being sent now counts); window = the last `WINDOW` 14 cards.
- Tier: `seven` ≥ 7, `four` ≥ 4, `two` ≥ 2, `habit` (≥ 6 cards in the window and at least half late), else none. The line is drawn from `late:{tier}` and appended to chases, only for players not yet chased on that card.
- Broken streak: the newest card was on time and the streak before it was ≥ 2. Recorded once in `streak_breaks (user, broken_on)` and shown on the next card as "-# 🏅 line".
- Meme voting streaks (memes.ts `bumpStreak`) are separate: per UTC day, +1 if the last vote was yesterday, else 1. A streak is alive if the last vote was today or yesterday. Only the first ("new") vote on a daily meme counts.

### 2.15 Memes (memes.ts, reddit.ts, jobs.ts)

- Pool refill (job `refill`, run in the background):
  - due when `now − lastOk ≥ 6 h`, or when it's past today's `POST_HOUR_UTC` and the last success was before that;
  - waits 10 min after a failed try;
  - stores `settings.reddit_refill {ok, tried}` in unix **ms**;
  - alerts only if no success in 12 h.
- Daily post (job `meme`), UTC hour ≥ `POST_HOUR_UTC` 10, not while refilling. It posts yesterday's (UTC) best: `published` on that day, ordered by `rank`, 5 candidates.
- The post is claimed (`post_kind='daily'`, unique `one_daily_per_day`) and then posted to `CHANNEL_ID`. A thread "💬 {title}"[:100] is opened with auto-archive 1440.
- Votes: `v:{id}:{fire|lol|dead|mid}`. Tapping the same kind again removes the vote; another kind switches it. Weights: 🔥 +3, 😂 +2, 💀 +2, 🗑️ −1.
- /meme: a random unposted meme `published` in [now−7 d, now−1 d) (UTC days), claimed as `request`.
- Recaps (job `meme-recaps`): Sunday UTC hour ≥ 18 posts "Meme of the Week" (`week:{utc day}`); the 1st UTC hour ≥ 9 posts the previous month's "Hall of Fame · {Month YYYY}" (`month:YYYY-MM`). Claimed in `recaps`; "no votes" releases the claim.

### 2.16 Meme shame (memeshame.ts, job `meme-shame`)

- Local hour ≥ 19, once a day (claim `meme-shame:{day}` in `recaps`). Looks at the last `WINDOW` 5 daily memes posted at least 6 h ago (it needs at least 3).
- A slacker skipped the last 3 in a row, or voted on ≤ 1 of the 5.
- Cooldown: at most once per 3 days per person (`recaps.period LIKE 'meme-shamed:{user}:%'`).
- The post goes to `CHANNEL_ID` as a reply to the latest meme: "😐 {line}". The line comes from the `memes` bag, with `{who}`, `{n}` and `{since}` (`<t:x:D>` or "forever").
- **⚑** If a post fails, the day claim is released but the per-user claim (`meme-shamed:{user}:{day}`) stays. That person is then skipped on the retry and suppressed for 3 days without having been called out.

### 2.17 News (news.ts, newscard.ts, newsfeeds.ts)

- Off without `NEWS_CHANNEL_ID`. A run every `EVERY` 1 h (`news_run.tried`), in the background. Only one run at a time (in-memory flag).
- The first run marks everything as `old` and posts nothing.
- Pipeline:
  1. **Collect:** each subreddit's day top and hot lists, plus the Blizzard blue-tracker RSS. Forum topics are read via `{topic}.json`. Forever = category 360; if the JSON fails, the `\bforever\b` regex decides. Running topics are re-read for 14 days for new dated sections.
  2. **Filter** (`notHot`): ≤ 36 h old (Blizzard 48 h); not pinned; `top_rank ≤ bar` (bar = clamp 2..10 of month count/days, default 5) or climbing ≥ 3 places in hot within 2·bar.
  3. **Merge:** crossposts by `sameTitle`, looking back 7 days.
  4. **Ripen:** ≥ 40 comments or ≥ 2 h old. **⚑** The header says 3 h; `RIPE_AGE` is 2 h. At most 6 Reddit threads read per run.
- The writer (a scheduled Claude agent outside this repo):
  - `GET /news/queue` returns up to 3 ready stories, best first;
  - `POST /news/article` posts one card;
  - cap `NEWS_DAILY_POSTS` 3 per local day;
  - claim `state='posted', message_id='posting'`, released on a Discord error (502).
- `newscard.check` cleans the text (no mentions, links or markdown) and enforces `LIMITS` headline 80, what 350, why 250, line 200, take 160; two or three takes. With fewer than 5 comments, the mood is forced to "no clear reaction yet".
- Card: components v2, accent 0x148eff, **with sound** (owner, 20 Nov), no mentions. **⚑** The news header says "silent"; `SILENT` is exported but unused by `card`.
- Alerts:
  - 24 h without a good collect → `alerts.failed("collecting WoW news")`, once per outage;
  - 24 h of ready stories while the writer never asked → `alerts.failed("writing up WoW news")`.
- Pruning: stories in states old, watch, skip or dropped not seen for 14 days are deleted.
- Backtest (test bot, `NEWS_BACKTEST_POST`): builds the queues of the past days in `news_cache`; the writer can post backtest cards marked "backtest · {weekday} {day}".
- `news_items` (legacy, news v1) is still in the schema but no file in `src/` reads or writes it.

### 2.18 Morning joke (jokes.ts, job `joke`)

- Due at 09:00 Monday–Friday and 10:30 on weekends (local). Off without `JOKE_CHANNEL_ID`. More than 2 h late (`LATE_MS`) → skipped for the day.
- Claim: `UPDATE jokes SET day, posted_at WHERE id = (oldest by added_at, id with day IS NULL FOR UPDATE SKIP LOCKED)`. Unique `one_joke_per_day`. A failed post gives the joke back.
- An empty stock is logged once per day (in memory).
- Stock API: `STOCK_TARGET` 6, `RECENT` 60, `MAX_TEXT` 600, lang en|lt, theme and form each 1–40 characters. A repeat is detected by `norm` (NFKD, marks removed, lowercase, non-alphanumerics → space) → 409.
- Votes `joke:{id}:{kind}` use the same toggle rule as memes.

### 2.19 Polls (polls.ts)

- Created from the modal `poll:new` (fields `question`, `options`). Options: one per line, trimmed, ≤ 80 characters, deduplicated, at most 10. Fewer than 2 → "👍 Yes" / "👎 No".
- One vote each. Tapping your own choice again removes it. Trio only.
- Votes are secret until all players have voted. Then a unique leader closes the poll (CAS `closed_at IS NULL`, `result = "win:{option}"`). A tie leaves the poll open, revealed, for a re-vote.
- 🔒 Close: needs ≥ 2 votes and a unique leader; refusal texts in §3.2.
- Private copies via panels (`poll:{id}`).

### 2.20 Snooze (snooze.ts)

- `settings.snooze {until, by, span}`. `until` is the first local day the automatic card is back. Spans: 3 days, a week, or a month, counted from the next card that would be due (today if the poll hour isn't over and there's no card yet, else tomorrow).
- Only the automatic card sleeps; 🎮 Play today and 📅 Plan a day still work.
- Snoozing replaces the old snooze. Wake deletes the key. Both announce in #game-night, mentioning the other players.

### 2.21 Cleanup sweep (cleanup.ts, job `cleanup`)

- At 03:00 local, once per day (claim `cleanup:{day}` in `recaps`): deletes the bot's own messages in `GAME_CHANNEL_ID` created before today 03:00.
- Kept:
  - pinned messages;
  - messages whose components JSON contains `"recap ·"`;
  - card and nudge ids of live nights;
  - late slips of live nights.
- A live night is: day ≥ today; an open stage not over; or `set` and still going (not started and in the future, started < 30 min ago, or a room for the day still open).
- Messages younger than 13.5 days are bulk-deleted (2–100 per call); older ones one by one, ignoring errors. Afterwards `game_nights.message_id` and `nudge_id` that pointed at deleted messages are set to NULL.
- Catch-up: once per night (claim `cleanup:after:{day}`), a past `set` night that has ended since 03:00 gets the same sweep.
- "Only you can see this" messages are never in the channel.

### 2.22 Spontaneous play (spontaneous.ts)

- Lobby question:
  - triggered by 2+ players in the Lobby for `GATHER_AFTER` 30 s with no night on;
  - posts "### 🎮 Playing something?" in **GAME_CHANNEL_ID**, SILENT, with buttons `lob:{id}:g:{game}` (3 recent games), `lob:{id}:other` and `lob:{id}:chill`.
  - **⚑** The header says it is asked in the Lobby's chat (the code moved it to #game-night on 19–20 Nov), and says "no answer in 10 min keeps it quiet", while `PROMPT_TTL` is 6 h.
- Answering a game opens its room and moves the Lobby into it. With Discord activity known, the bot offers to learn the alias (`lob:{id}:alias`).
- With `PRESENCES`: 2+ players playing the same known game → straight to its room (`autoMove`). Unknown shared names wait for the writer (`/news/names`, `/news/name`); at most `NAMES_WAITING` 10 are listed.
- A locked night within 3 h owns the Lobby. Instead of the question, the night's card appears ("you're early", `lob:{id}:g:{game}` "Open the room" / `lob:{id}:chill`). All present for 30 s → early start.
- Sessions:
  - (day, game) when 2+ are in a game room that isn't serving a started planned night;
  - after `LINE_AFTER` 2 min with someone missing, a SILENT line "🎮 {names} is|are in **G** → <#ch>";
  - after `COUNT_AFTER` 10 min together, the session counts (plays+1, stats);
  - it ends `END_GRACE` 15 min after the room is idle or archived, and the line becomes "🎮 {names} played **G** for {minutes}";
  - a planned night of the same game absorbs it.
- Pull-in: a Lobby joiner, while exactly one game room has players in it, is moved in once (`rooms.pulled`). The bot posts "👋 Pulled <@u> in…" with ↩️ `lob:back:{users}`.
- Notes with ↩️ are deleted after `NOTE_TTL` 2 min (`fleeting`).
- `goBack` moves users back to the Lobby and marks the prompt undone (`UNDO_QUIET` 60 s).
- Owner rule: "Nothing here pings or notifies anyone, and everything it posts it tidies away again."
- `ready_rooms`: two players playing the same game before anyone is in voice → the room is opened ahead, silently, once per (day, game).

### 2.23 Presence and gateway (presence.ts, gateway.ts, live.ts)

- Intents: GUILDS (1<<0) | GUILD_VOICE_STATES (1<<7), plus GUILD_PRESENCES (1<<8) when `PRESENCES=1`. Close code 4014 with presences on → stop asking for presences and alert "connecting with the presence intent".
- Presence is only ever in memory: user → voice channel, and activity names of type 0 (Playing). It is "not ready" until a GUILD_CREATE snapshot arrives. Callers then fall back to `GET /guilds/{g}/voice-states/{u}` (404 → not in voice).
- live.ts (leader only) handles one queue, in order: Moved, Playing, Heartbeat, WrapUpDue, LobbyDue, BirdDue, Resync, Stop. Moves of players (or stand-ins at term start) trigger:
  - `voice.leftRoom`;
  - a late watch on a Lobby join;
  - `activity.track`;
  - `checkRooms`;
  - spontaneous `react` and gamenight `early`;
  - `earlyBird`.
- While anyone is in voice, a 1-min heartbeat runs. Timers fire at the computed due time + 500 ms.

### 2.24 Alerts (alerts.ts)

- DMs to `ALERT_USER_ID` (none on the test bot). Dedupe key = `what` + first detail line (digits → `#`, 160 characters). The same key within 3 h is held and counted.
- At most 5 DMs per 10 min; the rest are held and counted on the next DM.
- DM format: "🚨 **{what}** failed{ · ctx}{again}\n```\n{detail ≤ 6 lines, 1200 chars}\n```\n-# {app} · <t:sec:f> · logs: `ssh vps app-logs {app} 1h`", with `allowed_mentions {parse: []}`.
- Gateway watchdog (job `gateway`): not ready for ≥ 5 min → one alert per outage ("staying connected to Discord").
- Process-level alerts: an unhandled rejection → "something in the background (unhandled)"; an uncaught exception → "the bot itself (crashed; Docker restarts it)", then exit(1) after 2 s.

### 2.25 Leadership and blue-green handover (leadership.ts, main.ts, shutdown.ts, deploy/compose.yml)

- Two containers (`{APP}-blue`, `{APP}-green`) run at once during a deploy. Both serve HTTP, since interactions are stateless against the DB; **only the leader** runs the minute jobs, the gateway, live voice and bot voice.
- Leader = holder of `pg_try_advisory_lock(4242002)` on a dedicated connection (TCP keepalive 10 s). Retried every 1 s. Once held, `SELECT 1` runs every 1 s with a 2 s timeout; a failure means LockLost → the term ends; 2 s before trying again.
- Term start order: `setLeader(true)` → `live.watch` → `botVoice.run` → `ticker.run` (forked) → `gateway.hold(resync)`.
- Term end order: `setLeader(false)` → close speech → close gateway → close clock and live voice together.
- Shutdown:
  1. `/health` → 503;
  2. interrupt the leader term (≤ 15 s) while sleeping 3 s, so Caddy moves traffic;
  3. close the HTTP server (in-flight requests finish);
  4. drain background work ≤ 20 s;
  5. close the pool.
- Hard exit after 35 s. Docker `stop_grace_period` 40 s.
- The deploy waits while `/health.busy` is true: a player is in voice, or a night started within 15 min.
- Migrations run under `pg_advisory_lock(4242001)` before the server starts.

### 2.26 Health and metrics

- `/health` (§3.4). Docker HEALTHCHECK every 5 s: `wget http://127.0.0.1:3000/health`.
- Metrics are exported over OTLP only when `OTLP_URL` is set: taps, tap_duration, jobs_run, jobs_failed, job_duration, discord_calls{outcome}, alerts_sent, alerts_held{repeat|burst}, background_in_flight.
- Interaction log line: "interaction|slow interaction {ms} ms {custom_id or /cmd} {username} {panel|public|}". Slow means > 1500 ms. Over 3000 ms → alert. The QA scripts grep this line.

### 2.27 Admin routes

Listed in §3.4. Two rules apply to all of them: "quiet" admin actions suppress every notification (`allowed_mentions {parse: []}`), and `players` substitutes stand-in user ids. The test-bot-only routes check `APP_NAME` starts with `meme-bot-dev`.

### 2.28 Hub and help (hub.ts)

- `/help` and ❓ show the guide privately. The pinned HQ panel in #game-night is the same guide plus the 🔇 toggle. `/admin/gamenight {action:"hub"}` finds the pinned bot message (author = app id, with components), PATCHes it, or posts and pins a new one.
- **⚑** The guide text states rules as numbers (17:00/14:00, 3 h vote, 30 min last call, 2 h + 1 h hold, 15 min room wrap-up, 3-day archive, 10 min late slip). These must be kept in sync with the constants by hand.
- Games manager: `games:add` (button → modal field `value`, ≤ 60 characters) and `games:remove` (select, the 25 least played).

### 2.29 Private copies (panels.ts)

- Every tap on a card or poll by a trio member gets an ephemeral copy rendered for them (their picks highlighted). Tracked rows: `panels (message_id, card, user_id, token, tapped_at)`.
- For `LIFE` 14 min after the latest tap, every change to the card PATCHes each live copy via `webhooks/{app}/{token}/messages/@original`, with `flags & ~EPHEMERAL`. Syncs for one card are serialised (in-memory semaphore per card). A failed edit drops the row.
- Copy ids come from the tapped message (when the tap was on a copy) or from `GET @original` after a new copy is created.

---

## 3. Contracts that must not change

### 3.1 Database

Postgres with extension `citext`. Migrations: `bot/drizzle/<timestamp>_<name>/migration.sql` (22 folders, split on `--> statement-breakpoint`), tracked in schema `drizzle`, table `__drizzle_migrations`. Seed (migration SQL): 8 games — World of Warcraft ⚔️, R.E.P.O. 📦, Phasmophobia 👻, Demonologist 😈, Palworld 🐑, Enshrouded 🌫️, RuneScape: Dragonwilds 🐉, Counter-Strike 2 🔫 — with added_at `2026-11-03`; and the alias `World of Warcraft: Forever → World of Warcraft`, added only when `game_nights` is non-empty. Dropped by migrations: `tiebreaks`. `roast_bags` is emptied by one migration. A port must either keep running the Drizzle migrations or adopt the final schema with the `drizzle.__drizzle_migrations` rows intact.

Type notes: `unix` = `bigint` (mode number, unix **seconds**); ISO text = `nowIso()` "YYYY-MM-DDTHH:MM:SS.mmmZ"; days are text "YYYY-MM-DD". Mixed on purpose: `memes`, `votes`, `polls`, `jokes`, `recaps` and `game_night_votes.voted_at` use ISO text, while the newer tables use unix seconds.

| Table | Columns (type, null, default) | Keys and indexes |
|---|---|---|
| memes | id text; title text NN; image text NN; link text NN; author text NN; published text NN (ISO UTC); rank int; ingested_at text NN; post_kind text ('daily'\|'request'); day text; posted_at text; requested_by text; channel_id text; message_id text | PK id; UNIQUE `one_daily_per_day`(day) WHERE post_kind='daily'; idx `memes_posted`(posted_at) WHERE post_kind IS NOT NULL; idx `memes_pool`(published) WHERE post_kind IS NULL |
| votes | meme_id text NN → memes.id; user_id text NN; kind text NN (fire\|lol\|dead\|mid); voted_at text NN | PK (meme_id,user_id); idx `votes_user`(user_id) |
| users | user_id text; name text; streak int NN 0; best_streak int NN 0; last_vote_day text | PK user_id |
| recaps | period text; posted_at text NN | PK period (also the generic once-per-period claim table) |
| game_nights | day text; stage text NN (ask\|game\|time\|set\|off); message_id; game; start_at unix; event_id; reminded bool NN false; note; nudge_id; started_by; stage_at unix; renudged text; conflict text; event_end unix; warned text; roast jsonb `{who:{[user]: "no"\|"ghost"\|"out"}, stage}`; roast_due unix; roasted_at unix; planned_start unix; maybes int NN 0; paused_until unix | PK day |
| game_night_votes | day text NN; stage text NN (ask: yes\|no\|maybe · game: name · time: unix or "now"-derived unix · until: unix · ready); user_id text NN; choice text NN; voted_at text NN (ISO) | PK (day,stage,user_id) |
| panels | message_id text; card text NN (`gn:{day}`\|`poll:{id}`); user_id text NN; token text NN; tapped_at unix NN | PK message_id; idx `panels_card`(card) |
| games | name citext; emoji text; added_by text; added_at text NN; plays int NN 0; seq int GENERATED ALWAYS AS IDENTITY | PK name |
| roast_bags | pool text; queue jsonb NN (array of line strings); last_line text; updated_at timestamptz NN now() | PK pool |
| chases | day text NN; user_id text NN; at unix NN | PK (day,user_id) |
| streak_breaks | user_id text NN; broken_on text NN; card_day text NN; streak int NN; line text NN | PK (user_id,broken_on); idx `streak_breaks_card`(card_day) |
| settings | key text; value jsonb NN; updated_at timestamptz NN now() | PK key (key patterns below) |
| polls | id int GENERATED BY DEFAULT AS IDENTITY; question text NN; options jsonb NN (string[]); created_by NN; created_at text NN; closed_at text; result text (`win:{option}`); channel_id; message_id | PK id |
| poll_votes | poll_id int NN → polls.id; user_id text NN; choice int NN (index); voted_at text NN | PK (poll_id,user_id) |
| rooms | channel_id text (or `pending:{game lower}`); game citext NN; day text; created_by text; created_at unix NN; last_seen unix; archived_at unix; pulled jsonb NN `[]` | PK channel_id |
| night_attendance | day text NN; user_id text NN; state text NN (arrived\|late\|eta\|absent); eta unix; message_id text; arrived_at unix; roast text | PK (day,user_id) |
| voice_segments | id int identity; user_id NN; channel_id NN; game text; started_at unix NN; last_seen unix NN; ended_at unix; open bool NN true | PK id; UNIQUE `voice_segments_one_open`(user_id) WHERE open; idx `voice_segments_time`(started_at) |
| lobby_prompts | id int identity; current bool NN true; created_at unix NN; state text NN (open\|picked\|dismissed\|expired\|failed\|undone\|moved); message_id; posted_at unix; by text; game citext; activity text; ended_at unix | PK id; UNIQUE `lobby_prompts_current`(current) WHERE current |
| sessions | day NN; game citext NN; channel_id NN; started_at unix NN; active_since unix; idle_since unix; together_secs int NN 0; who jsonb NN `[]`; message_id (`posting` while sending); line text; counted bool NN false; finished bool NN false; absorbed bool NN false | PK (day,game) |
| night_cards | prompt_id int (= lobby_prompts.id); day NN; start_at unix NN | PK prompt_id |
| fleeting | message_id text; channel_id NN; delete_at unix NN | PK message_id |
| game_aliases | activity citext; game citext NN; added_by text (user id or "writer") | PK activity |
| ready_rooms | day NN; game citext NN; at unix NN | PK (day,game) |
| activity_guesses | activity citext; game citext; answered bool NN false; at unix NN | PK activity |
| news_items | (legacy v1, unused by src) topic_id int PK; title, link NN; excerpt NN ''; section; published_at, seen_at unix NN; state NN; summary; last_post, told_post int NN 0; message_id; posted_at unix; updated_day | PK topic_id |
| news_stories | id text (`reddit:{t3_id}`\|`blizzard:{topic}`\|`blizzard:{topic}/{post}`\|`blizzard:{topic}#{YYYY-MM-DD}`); source NN (reddit\|blizzard); sub NN; title NN; link NN; url NN ''; body NN ''; created_at, first_seen, last_seen unix NN; top_rank, best_rank, hot_rank, prev_hot_rank int; prev_at unix; state NN (old\|watch\|candidate\|skip\|queued\|ready\|posted\|dropped); reason; verdict jsonb; score int; same_as; official; comments int; writeup jsonb (Writeup); material jsonb (Prepared); write_tries int NN 0; write_first unix; message_id (`posting`); posted_at unix | PK id |
| news_cache | key text; value jsonb NN; at unix NN | PK key |
| voice_clips | key text; voice NN; text NN; audio bytea NN; engine NN (edge\|gemini); created_at unix NN | PK key |
| lone_birds | day NN; user_id NN; at unix NN | PK (day,user_id) |
| downtimes | key text (`notice:{start\|hash36}`\|`realms:{t−t%600}`\|`forum:{topicId}`); source NN (launcher\|blizzard\|forum\|realms); state NN (open\|back\|cancelled); closed_by (notice\|realms\|time\|quiet); notice; link; thread; reports int; quote; realms text (comma list); realms_down bool NN false; start_at, end_at, back_at unix; created_at, last_seen unix NN; message_id (`posting`); posted_at unix; rendered text; reminder_id (`posting`) | PK key |
| jokes | id int GENERATED ALWAYS AS IDENTITY; text NN; norm NN; lang NN (en\|lt); theme NN; form NN; added_at text NN; day text; posted_at text; channel_id; message_id | PK id; UNIQUE `jokes_norm`(norm); UNIQUE `one_joke_per_day`(day); idx `jokes_stock`(added_at) WHERE day IS NULL |
| joke_votes | joke_id int NN → jokes.id; user_id NN; kind NN; voted_at text NN | PK (joke_id,user_id) |

**`settings` keys** (value is jsonb):

| Key | Value | Writer |
|---|---|---|
| `snooze` | `{until:"YYYY-MM-DD", by:userId, span?:"3d"\|"week"\|"month"}` | snooze.ts |
| `bot_voice` | `{on:boolean, by?:userId}` | botvoice.ts |
| `gemini_tts_budget` | `{day:"YYYY-MM-DD" (UTC), used:number}` | tts.ts |
| `voice:gemini:{sha256(style\ntext) hex[0..24]}` | `"<gemini:Name>"` voice string, or `"edge"` | botvoice.ts |
| `reddit_refill` | `{ok:unixMs, tried:unixMs}` | reddit.ts |
| `news_run` | `{ok:unixS, tried:unixS, since?:unixS, alerted?:unixS}` | news.ts |
| `news_levels` | `{[sub]:{bar:number, at:unixS}}` | news.ts |
| `news_topics` | `{[topicId]:{forever:bool, running:bool, link:string, at:unixS}}` | news.ts |
| `news_writer` | `{heard?:unixS, waiting?:unixS, alerted?:unixS}` | news.ts |
| `downtime_replay` | `{notice?:string, topics?:[{id,title,created_at,posts_count,slug,text?}], realms?:[{name,online}]}` (test bot) | downtime.ts |
| `gn:showed:{day}` | `{prev:{stage,game,start_at,note,stage_at}, showed:userId[], how:"card"\|"playing"\|"usual"…, line?:messageId}` | gamenight |
| `gn:any:{day}` | `userId[]` (any-time) | gamenight |
| `gn:gamerow:{day}` | `true` (show game buttons on the ask card) | gamenight |
| `gn:hangout:{day}` | `true` | gamenight |
| `gn:called:{day}:{user}` | `{at, message_id?, two?:userId[], channel?, gone?:bool}` | gamenight |
| `gn:group:{day}` | `userId[]` (went with the group) | gamenight |
| `gn:invoice:{day}` | `userId[]`: who today's card last showed in voice (constant `IN_VOICE`) | gamenight |
| `gn:roastmsg:{day}` | `{id:messageId, content:string}` | gamenight |
| `gn:wasmaybe:{day}` | `userId[]` | gamenight |
| `gn:nottonight:{day}` | `userId[]` | gamenight |
| `gn:answered:{day}:{user}` | `{what:string}` | gamenight |
| `gn:outlines:{day}` | `{[userId]:messageId}` | gamenight |
| `gn:grace:{day}` | `{until:unixS}` | gamenight, read by late.ts |
| `gn:settled:{day}` | `{at:unixS}` | gamenight |
| `gn:calls:{day}:{user}` and `gn:calls:test-{day}:{user}` | `{n, next, step, stepAt, via:"dm"\|"channel", ch, rings:id[], q, oldQ, vm:id[], done:null\|"yes"\|"no"\|"voice"\|"midnight"\|"test", test?}` | gamenight (CAS via JSON fields, `jsonb_set` appends) |

**`recaps.period` claim patterns:** `week:{utcDay}`, `month:{YYYY-MM}`, `games-{week|month|year}:{localDay}`, `meme-shame:{day}`, `meme-shamed:{user}:{day}`, `cleanup:{day}`, `cleanup:after:{day}`.

**`news_cache` keys:** `backtest:sheet`, `bt:month:{sub}:{day}`, `bt:week:{sub}:{day}`, `bt:blue:{day}`, `bt:forum:v3:{link}`, `bt:thread:v2:{id}`, `bt:article:{url}`, `bt:posted:{day}:{id}` `{message_id ("posting" while claimed), headline, writeup}`, `bt:skipped:{day}:{id}` `{reason, at}`.

**Placeholder `"posting"`:** `news_stories.message_id`, `sessions.message_id`, `downtimes.message_id`/`reminder_id` and `bt:posted:*` hold "posting" between the claim and the stored id. Any reader must treat it as "claimed, no message yet".

### 3.2 Discord

**Message components and `custom_id` patterns** (matched by prefix in `interactions.tapOf`, in this order):

| Pattern | Kind | Handler and notes |
|---|---|---|
| `v:{memeId}:{fire\|lol\|dead\|mid}` | button | meme vote (anyone) |
| `joke:{id}:{fire\|lol\|dead\|mid}` | button | joke vote (id digits, kind valid) |
| `gn:{day}:{action}[:{rest joined by ":"}]` | button, select, modal | game night; actions: `yes no maybe pick:{now\|any\|unix} diffgame game[:{name}] suggest time:{unix} custom soon:{0\|15\|30\|60} until leaveby out late:{5\|15\|30\|60} readynow hangout switch:{game} coming:{min}:{who} comingat[:{who}] nottonight:{who} reopen call:{yes\|no}`. `game` select sends its value in `values[0]`. Buttons `suggest custom leaveby comingat` open modals. Game names can contain ":"; custom_ids are cut to 100 characters |
| `hub:{play\|plan\|room\|snooze\|poll\|games\|stats\|help\|voice}` | button | HQ panel / help |
| `snz:{3d\|week\|month\|wake}` | button | snooze panel |
| `st:{week\|month\|year\|all}:{offset}[:share]` | button | stats panel |
| `late:{day}:{owner}:{5\|15\|30\|out}` | button | late slip |
| `lob:{id}:g:{game}` · `lob:{id}:other` · `lob:{id}:chill` · `lob:{id}:alias` · `lob:back:{userIds comma}[:{roomId}]` | button | Lobby question / notes |
| `room:other` | button → modal (field `value`) | open a room by name |
| `room:open` | select | open a room for a listed game |
| `plan:{YYYY-MM-DD}` | button | plan picker |
| `games:add` (button → modal field `value`), `games:remove` (select) | | games manager |
| `tb:*` | button | retired: "Tiebreakers are retired 🔁 …" |
| `poll:new` | modal (fields `question`, `options`) | create poll |
| `poll:{id}:{index\|close}` | button | poll vote |
| link buttons | style 5 | "Reddit" (meme link), 📅 "Event" `https://discord.com/events/{guild}/{event_id}` |
| anything else | | ephemeral "That button is from an older version of me. Try **/help** 🤖" |

**Modals:** `gn:{day}:suggest` (title "Suggest a game", field `value` ≤ 60), `gn:{day}:custom` ("Pick your own start time", `value` ≤ 5), `gn:{day}:comingat:{who}` ("When can you be there?", `value` ≤ 5; the handler sends `"HH:MM|{who}"`), `gn:{day}:until` ("When do you have to leave?", `value` ≤ 5, not required, prefilled), `poll:new`, `room:other` ("Open a game room", `value` ≤ 60), `games:add` ("Add a game", `value` ≤ 60). The modal parser accepts `components[0]` and newer `component`.

**Interaction responses:** 1 Pong, 4 Message, 5 DeferredMessage, 6 DeferredUpdate, 7 UpdateMessage, 8 Autocomplete (unused), 9 Modal. A tap on a private copy (message flags & 64) answers 7. A first tap on a public card answers 4 with an ephemeral private copy. Slow work goes to Background, and the deferred reply is edited afterwards. Errors → 200 with the ephemeral "Something went wrong on my end 🤕 Try again in a moment.". Trio-only refusal: "This one's for the trio 😅".

**Slash commands** (registered via `PUT /applications/{app}/guilds/{guild}/commands` from `/admin/register`): `meme`; `top` (string option `period`: week\|month\|all); `stats` (user option `user`); `hall-of-fame`; `playtoday`; `plan`; `snooze`; `poll`; `games`; `room`; `gamestats`; `help`. Descriptions are verbatim in `app.ts` COMMANDS. Trio only: playtoday, plan, snooze, poll, games, room. Unknown → "Unknown command 🤔".

**Message flags:** components v2 `1<<15`, SILENT (suppress notifications) `1<<12`, EPHEMERAL `64`, voice message `8192`. Every card is components v2: container type 17 with `accent_color`, text 10, action row 1, button 2, select 3, text input 4, section 9, thumbnail 11, gallery 12, divider 14.

**Messages the bot finds again by content or structure** (a rename breaks these):
- Cleanup keeps messages whose `JSON.stringify(components)` contains `recap ·` (stats recaps, `activity.ts`), and the pinned ones.
- The HQ panel is found among pins (`GET /channels/{gc}/pins`, either an array or `{items:[{message}]}`) as the first message with `author.id == DISCORD_APP_ID` and non-empty `components`.
- The roast message is restruck by regex `/\*\*([^*\n]+ is off)\*\*/` on the stored `gn:roastmsg` content.
- `scripts/reset_gamenight.py` finds a day's cards and late slips by the day inside their button custom_ids, and finds nudges and pings because they reply to a card.
- Recaps of memes are found by `recaps` rows, not by content. Message ids stored in tables: `game_nights.message_id/nudge_id/event_id`, `night_attendance.message_id`, `memes`, `jokes`, `polls`, `sessions`, `downtimes`, `news_stories`, `lobby_prompts`, `fleeting`, `panels`, plus the settings keys above.
- `downtimes.rendered` holds the card text, compared before editing.
- Discord timestamps used in text: `<t:{unix}:t|f|F|D|R>`.

**Gateway:** `@discordjs/ws`, one shard, intents `GUILDS | GUILD_VOICE_STATES [| GUILD_PRESENCES]`. Events used: READY (bot user id), GUILD_CREATE (our guild: channels, voice_states, presences; `unavailable` → invalidate), GUILD_DELETE, CHANNEL_CREATE/UPDATE/DELETE, VOICE_STATE_UPDATE, VOICE_SERVER_UPDATE, PRESENCE_UPDATE. Sends op 4 Voice State Update (voice join and leave). Resumed → presence revalidate; Closed → invalidate. Connect timeout 30 s, backoff 2 s doubling to 60 s. Only the leader holds the gateway.

**REST** (base `https://discord.com/api/v10`, UA `DiscordBot (https://github.com/ViliusVZ/meme-bot, 3.0)`, `Authorization: Bot …`):
- `POST /channels/{c}/messages` (JSON, or multipart `payload_json` + `files[0]` for voice messages);
- `PATCH|DELETE /channels/{c}/messages/{m}`;
- `POST /channels/{c}/messages/bulk-delete`;
- `GET /channels/{c}/messages?limit=100&before=`;
- `POST /channels/{c}/messages/{m}/threads`;
- `GET /channels/{c}/pins`; `PUT /channels/{c}/pins/{m}`;
- `GET|PATCH|DELETE /channels/{c}`;
- `GET|POST|PATCH /guilds/{g}/channels`;
- `PATCH /guilds/{g}/members/{u}` (move);
- `GET /guilds/{g}/voice-states/{u}`;
- `POST|PATCH|DELETE /guilds/{g}/scheduled-events[/{id}]`;
- `PUT /applications/{app}/guilds/{g}/commands`;
- `POST /users/@me/channels` (DM);
- `GET /users/@me`;
- interaction webhooks, without a bot token: `POST /webhooks/{app}/{token}`, `GET|PATCH /webhooks/{app}/{token}/messages/@original`.

**Retry rules (must be kept):** at most 4 attempts, 10 s per attempt. 429 is always retried after `retry_after` (default 1 s, cap 10 s) + 100 ms. 5xx and network errors are retried with 300 ms·2ⁿ, **except POST, which is never retried on 5xx or network errors** (a repost would duplicate the message). Webhooks: up to 4 attempts, 400 ms·n, on 404, 429, 5xx or no answer.

Typed errors: NotFound (404, with Discord `code`), Rejected (other 4xx, with error tree), Unavailable (after retries), Unexpected (unreadable 2xx). An event counts as "finished" on 404 or when the error tree contains `INVALID_END_BY_STATUS`. The bot's own channel changes update the channel cache.

### 3.3 Environment variables

| Name | Required | Default | Secret | Notes |
|---|---|---|---|---|
| DATABASE_URL | yes | – | **yes** | db.env on the server |
| DISCORD_TOKEN | yes | – | **yes** | |
| DISCORD_PUBLIC_KEY | yes | – | no | Ed25519 hex |
| DISCORD_APP_ID | yes | – | no | |
| INGEST_SECRET | yes | – | **yes** | bearer for /ingest |
| ADMIN_SECRET | yes | – | **yes** | bearer for /admin/* |
| GUILD_ID, CHANNEL_ID (memes), GAME_CHANNEL_ID, LOBBY_CHANNEL_ID, VOICE_CATEGORY_ID | yes | – | no | |
| PLAYERS | yes | – | no | comma-separated user ids, "the trio" |
| PORT | no | 3000 | no | |
| SUBREDDIT | no | ProgrammerHumor | no | |
| POST_HOUR_UTC | no | 10 | no | |
| GHOST_CALLS | no | one hard-coded user id (L) | no | digits only; `none` → empty |
| TIMEZONE | no | Europe/Vilnius | no | |
| GAME_POLL_HOUR / GAME_POLL_HOUR_WEEKEND | no | 17 / 14 | no | |
| ALERT_USER_ID | no | – | no | unset → no DMs (test bot) |
| PRESENCES | no | off | no | `1` → presence intent |
| GEMINI_API_KEY | no | – | **yes** | TTS fallback |
| NEWS_CHANNEL_ID | no | – | no | unset → news and downtime off |
| NEWS_SUBREDDITS | no | wowforever,classicwow,wow | no | `r/` prefix stripped |
| NEWS_DAILY_POSTS | no | 3 | no | |
| NEWS_AUDIENCE | no | constant in config.ts | no | |
| NEWS_WRITER_KEY | no | – | **yes** | unset → /news/* and /jokes* answer 404 |
| NEWS_BACKTEST_POST | no | off | no | `1` on the test bot only |
| REDDIT_SOURCE | no | feeds | no | feeds\|embed\|devvit (anything else → feeds) |
| REDDIT_API_URL | no | – | no | Devvit relay URL |
| REDDIT_API_TOKEN | no | – | **yes** | |
| BOT_VOICE | no | (`on` enables) | no | toggle default |
| JOKE_CHANNEL_ID | no | – | no | unset → no joke |
| APP_NAME | no | meme-bot | no | compose sets `{APP}-blue/green`; `meme-bot-dev*` = test bot |
| REVISION | no | dev | no | image build arg; shown in /health |
| OTLP_URL | no | – | no | metrics and traces export |

All required variables are validated together, and empty counts as missing. Test-only: `TEST_DATABASE_URL`, `JITTER=1`. Script-only: `BOT=prod`, plus the `.env.qa` admin secrets. Non-env config: `newsRedditGapMs` 65 000 (0 in tests). Server files: `db.env`, `config.env` (from `deploy/{dev,prod}.env`), `secrets.env` (secrets only, on the server).

### 3.4 HTTP routes

Router: case-sensitive, a trailing slash is a different path, body limit 1 MiB. Bodies over the limit → 500 `{"error":"FastifyError [FST_ERR_CTP_BODY_TOO_LARGE]: Request body is too large"}` (no alert). HEAD is answered for every GET. Unknown route → 404 `{"message":"Route {M}:{url} not found","error":"Not Found","statusCode":404}`. Handler failures → 500 `{"error": text}` (Discord errors prefixed "Error: ") plus an alert. Bad JSON shape → 400 `{"error"}`. Bad bearer → 401 text `nope`. Bearer checks are constant-time on `Bearer {secret}`. Requests run to completion even when the client hangs up. Bearer routes read the body **before** checking the token.

| Route | Auth | Input | Does |
|---|---|---|---|
| GET /health | – | – | 503 `{ok:false, shuttingDown:true}` while shutting down; 503 `{ok:false, db}` if `SELECT 1` fails; else 200 `{ok, leader, clock (s since last tick), gateway, background (in flight), uptime, version, busy}` |
| GET / | – | – | text `Klodas Vandamas 🥋` |
| POST /interactions | Ed25519 (`x-signature-ed25519`, `x-signature-timestamp`; sig must be 128 hex) | Discord interaction | 401 `bad signature`; else the interaction answer as JSON |
| POST /ingest | INGEST_SECRET | `{memes:[Incoming], post_daily?}` | ingest the pool; optionally the daily post → `{ingested, daily}` |
| POST /admin/discord | ADMIN | `{method, path, body}` | raw REST passthrough (errors → `{error}`) |
| POST /admin/register | ADMIN | – | register slash commands |
| POST /admin/refresh-memes | ADMIN | – | re-render every posted meme → `{updated, failed[]}` |
| POST /admin/recap | ADMIN | `{period: "month"\|other}` | monthly or weekly meme recap now |
| POST /admin/news | ADMIN | `{downtime?}` \| `{backtest:"sheet"\|{days}}` \| `{}` | downtime replay (test bot; else 404), backtest sheet (text/markdown or `{sheet:null}`), start backtest, or one news run |
| POST /admin/mark-posted | ADMIN | `{ids[]}` | insert stub memes as already posted |
| POST /admin/ghostcall | ADMIN | `{user, channel?}` | test bot only (else 403 `test bot only, with a user`) |
| POST /admin/voicedrill | ADMIN | `{kind: late\|start, channel=Lobby, game="World of Warcraft", user, mins=12}` | test bot only (else 403) → `{queued}` |
| POST /admin/gamenight | ADMIN | `{action, …}` | actions: `start tick joke(t) tap(user,channel,message,custom_id) stats(players,track,t\|recaps\|kind,offset) lobby(players,t,where\|answer\|minute,change) precise(within=120) watch reset(day) plan(user,day) room(game,emoji,user) rooms late(day,user,clicker,choice) poll-vote(poll,user,choice) alert-test(user) poll-render(poll,user) copy(day,user) hub(message?) vote(day,user,choice,value)`; else 400 `{error:"action?"}`. `start tick precise watch plan late poll-vote vote` run quiet; `stats lobby` use stand-in players; `where` may use the literal `"LOBBY"` |
| GET /news/queue?day= | NEWS_WRITER_KEY | day `YYYY-MM-DD` optional | queue (§2.17); bad day → 400 `{error:"day: YYYY-MM-DD"}`; refusals `{error}` with their status |
| POST /news/article | NEWS_WRITER_KEY | `{id, day?, skip}` \| `{id, day?, headline, what, mood{label,line,takes}, why}` | 404, 409, 400, 502 refusals (texts in news.ts `refuse`) → `{posted:true, message_id}` \| `{skipped:true}` |
| GET /news/names | NEWS_WRITER_KEY | – | `{games, waiting:[{name, first_seen}]}` |
| POST /news/name | NEWS_WRITER_KEY | `{name, game\|null, reason?}` | 400, 404, 409 or ok |
| GET /jokes/stock | NEWS_WRITER_KEY | – | `{in_stock, target, need, recent[]}` |
| POST /jokes | NEWS_WRITER_KEY | `{text, lang, theme, form}` | `{ok:true,id}`; 400/409 `{error}` |

The writer routes answer 404 (unknown-route body) when `NEWS_WRITER_KEY` is unset. Caddy prefixes are outside the repo: `scripts/soak_watch.py` reads `/bot-dev/health`, so the proxy strips a path prefix. Its configuration is in the server repo, not read here.

### 3.5 External services

| Service | Endpoint | Auth | Limits and pacing | Failure handling |
|---|---|---|---|---|
| Discord REST | §3.2 | bot token | Discord rate limits (429 honoured) | retries in §3.2; typed errors |
| Discord gateway | `@discordjs/ws` | bot token | 1 shard | reconnect backoff; alert after 5 min down |
| Discord voice | `@discordjs/voice` 0.19.2 + `@snazzah/davey` (DAVE) | gateway op 4 | one visit at a time | visit failure → one alert |
| Reddit memes (feeds) | `GET https://www.reddit.com/r/{SUBREDDIT}/top/.rss?t=week&limit=100`, UA `discord-meme-bot/3.0 (daily top post)` | none | 20 s timeout; 4 attempts 1, 2, 4 s; 429 → `x-ratelimit-reset`+2 s, cap 1 min | log; alert only if no success in 12 h |
| Reddit news (feeds) | `/r/{sub}/top/.rss?t=day&limit=25`, `hot/.rss?limit=25`, `top/.rss?t=week&limit=100`, `top/.rss?t=month&limit=100`, thread `/comments/{id}/.rss?sort=top&limit=60`; UA `meme-bot/3.0 (the WoW news of a three-person Discord server; https://github.com/ViliusVZ/meme-bot)` | none | **one request at a time process-wide, ≥ 65 s after the previous ended**; 20 s timeout | per-feed failure recorded in the run |
| Reddit embed (bridge) | `…/.embed?limit=25&t=day`, `hot/.embed?limit=25`, `top/.embed?limit=100&t=week`, thread `.embed?limit=60&sort=top`; month unsupported (501) | none | same pacing | owner wants it gone once Devvit works |
| Devvit relay (trio-relay) | `POST {REDDIT_API_URL}` body `{listings:[{sub,kind,limit}]}` or `{threads:[{sub,id,limit:60}]}` | `Authorization: bearer {REDDIT_API_TOKEN}` | 30 s; no pacing | missing URL or token → 503-style error |
| Blizzard blue tracker | `https://eu.forums.blizzard.com/en/wow/groups/blizzard-tracker/posts.rss` | none (UA = Discord UA) | hourly; 20 s | run records failure |
| Blizzard forum JSON | `{FORUM}/t/{slug}/{topic}[/{n}].json`, `{FORUM}/t/{id}.json`, `{FORUM}/c/wow-forever/359/l/latest.json` | none | 15 s | null, logged |
| Blizzard/Wowhead articles | any https `*.blizzard.com`, `*.wowhead.com` page | none | 15 s, first 6000 characters of `<article\|main\|body>` | null |
| Battle.net launcher notice | `https://breaking-news.support.blizzard.com/service/wow-forever/live/eu/en-gb` | none | every minute; 15 s | null = no answer, `""` = no notice |
| WoW realm status | `POST https://worldofwarcraft.blizzard.com/en-gb/graphql` with a persisted query (sha256 `e890f42a…9999c67`, var `compoundRegionGameVersionSlug:"forever-eu"`) | none | every 2 min; 30 min after a failure | logged once until it works again |
| Edge read-aloud TTS | `wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1?TrustedClientToken=…&ConnectionId=…&Sec-MS-GEC=…&Sec-MS-GEC-Version=2-143.0.3650.75` with Edge-extension headers | public token + computed `Sec-MS-GEC` | 15 s per line | TtsUnavailable → Gemini spare or line skipped |
| Gemini TTS | `POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash-tts:generateContent`, header `x-goog-api-key` | GEMINI_API_KEY | 20 lines per UTC day (own budget); 15 s; > 15 s of audio refused | 429 → day marked used |
| OTLP collector | `OTLP_URL` | – | – | optional |
| Outside writer (Claude agent) | calls *us*: /news/*, /jokes* | NEWS_WRITER_KEY | hourly-ish | alert after 24 h of silence |
| GitHub meme fetcher | calls *us*: POST /ingest | INGEST_SECRET | – | – |

### 3.6 Files on disk and static assets

- No files are read or written at runtime: the container is `read_only` with only `/tmp` as tmpfs. Static audio lives in code (`jingles.ts`, base64 WebM Opus made by `scripts/encode_jingles.py`). Every line pool is in code (roasts.ts, streaks.ts, memeshame.ts, lines.ts, gamenight.ts ring, call and voicemail lines, spontaneous.ts, news, downtime).
- Image: `node:24-alpine`; contents are `dist/`, `node_modules`, `drizzle/` (migrations are read at startup) and `package.json`; `USER node`; port 3000.
- Deploy: `bot/deploy/compose.yml` (blue/green, journald logging, `mem_limit 1g`, `pids_limit 256`, `cap_drop ALL`, `no-new-privileges`, `stop_grace_period 40s`), `deploy/dev.env`, `deploy/prod.env` (non-secret config). The deploy script itself is `host/deploy-app.sh` in the server repo (not read).
- Test fixtures: `bot/test/fixtures/` (RSS, embed JS, Discord error answers in `discord-errors/*.json`), `bot/test/__recordings__/*.test.json` (37 files).

---

## 4. Time and concurrency

### 4.1 Periodic work

All of it runs on the **leader only**, inside the leader's term.

| What | Cadence | Gate | Source |
|---|---|---|---|
| Minute tick | Immediately at term start (catch-up), then at each minute boundary +50 ms; never overlapping | – | scheduler.ts |
| Exact start timers | Armed on every tick for set nights with `start_at ≤ now+120 s`; one fiber per `{day}@{start_at}`; wakes 10 s before, then `claimStart` sleeps to the exact second | key held 5 min after | scheduler.ts, gamenight `startAt` |
| Stall watchdog | Every 30 s | tick running ≥ 5 min → alert "the clock (minute jobs)", then a 2 s wait and a self-shutdown | scheduler.ts, main.ts |
| Jobs (in this order, each limited to 60 s; a failure → alert, and the next job still runs) | every tick | | jobs.ts |
| 1 `refill` | – | due per §2.15; runs in background | reddit.ts |
| 2 `meme` | – | UTC hour ≥ 10 | jobs.ts |
| 3 `joke` | – | 09:00 weekdays, 10:30 weekends, local; until +2 h | jokes.ts |
| 4 `meme-recaps` | – | Sunday UTC hour ≥ 18; 1st UTC hour ≥ 9 | jobs.ts |
| 5 `close` | – | past-day open cards | gamenight |
| 6 `start` | – | poll hour, not snoozed | gamenight |
| 7 `retry` | – | ask cards without a message | gamenight |
| 8 `maintain` | – | holds, deadlines, reminders (local hour ≥ 9), settle finished cards, missed starts, early birds | gamenight |
| 9 `calls` | – | ghost-call rounds every 15 min | gamenight |
| 10 `roasts` | – | `roast_due ≤ now` | gamenight |
| 11 `late` | – | started nights within 3 h | late.ts |
| 12 `rooms` | – | archive, delete, revive, extend events | voice.ts |
| 13 `spontaneous` | – | fleeting notes, prompt expiry (6 h), session wrap-up | spontaneous.ts |
| 14 `wow-news` | – | hourly (`news_run.tried`), background | news.ts |
| 15 `downtime` | – | every minute, background, one at a time | downtime.ts |
| 16 `recaps` | – | local hour ≥ 10; Monday, 1st, 1 Jan | activity.ts |
| 17 `cleanup` | – | local hour ≥ 3, once a day, plus catch-up | cleanup.ts |
| 18 `meme-shame` | – | local hour ≥ 19, once a day | memeshame.ts |
| 19 `gateway` | – | gateway down ≥ 5 min → one alert | alerts.ts |
| 20 `voice` | – | Gemini prewarm (≤ 4 per minute) | botvoice.ts |
| Live voice loop | Event-driven, plus a 1-min heartbeat while anyone is in voice and timers (room wrap-up, Lobby/early due, bird due) at due + 500 ms | leader | live.ts |
| Ghost-call steps | 5 s gaps inside a round (detached fiber) | per process | gamenight |
| Leader lock ping | every 1 s, 2 s timeout | – | leadership.ts |
| Panels sync | on each card change, serialised per card | – | panels.ts |

Every "once a day" or "once per period" job is idempotent through a DB claim, not through the clock. A restart, a second copy or a repeated tick must not post twice; `qa_soak_force.py` checks exactly this.

### 4.2 Claim in the database, then act

The pattern (architecture §15 in comments): the claim and the post run **uninterruptibly**; a failed post releases the claim; the stored id is the last step.

| Claim | Mechanism | Released on failure? |
|---|---|---|
| Night row | `INSERT game_nights … ON CONFLICT DO NOTHING`; then `UPDATE … SET message_id WHERE message_id IS NULL` (losing a race deletes our own message) | no (the retry job reposts) |
| Stage moves | `UPDATE … WHERE stage = from` (`advance`); `maybes`/`paused_until`, `warned`, `renudged`, `conflict` each CAS on the previous value | – |
| Start | `UPDATE reminded=true [start_at] WHERE stage='set' AND reminded=false AND start_at=?` | yes (`reminded=false`, `start_at` restored) |
| Roast | `UPDATE roasted_at=now WHERE … roasted_at IS NULL AND roast_due<=now` | yes |
| Daily or requested meme | `UPDATE memes SET post_kind … WHERE id=? AND post_kind IS NULL` + unique `one_daily_per_day` | yes (`unclaim`) |
| Once-per-period posts | `INSERT recaps(period)` (meme recaps, stats recaps, meme-shame, cleanup, cleanup catch-up) | yes, except the meme-shame per-user claim (⚑ §2.16) and quiet stats recaps (kept on purpose) |
| Morning joke | `UPDATE jokes SET day … WHERE id=(SELECT … FOR UPDATE SKIP LOCKED)` + unique day | yes |
| News card | `UPDATE news_stories SET state='posted', message_id='posting' WHERE state='ready'` | yes (back to ready, 502) |
| Backtest card | `INSERT news_cache bt:posted:… ON CONFLICT DO NOTHING` | yes (delete) |
| Downtime card and reminder | `UPDATE downtimes SET message_id|reminder_id='posting' WHERE … IS NULL` | yes |
| Session line | `sessions.message_id='posting'`; `counted` and `finished` are CAS | yes |
| Lobby prompt | unique `lobby_prompts_current`; state CAS open→picked/dismissed/expired… | state `failed` |
| Late slip | `INSERT night_attendance state='late' ON CONFLICT DO NOTHING` / `UPDATE eta→late WHERE message_id IS NULL` | yes |
| Room creation | placeholder row `pending:{game}` | yes (delete) |
| One-shot markers | `INSERT … ON CONFLICT DO NOTHING` on `lone_birds`, `ready_rooms`, `chases`, `streak_breaks`; settings `claimSetting` for `gn:called`, `gn:answered`, `gn:calls` | ready_rooms: yes |
| Ghost-call steps | CAS on settings JSON fields `n`, `step`, `done`; `jsonb_set` appends message ids | – |
| Poll close | `UPDATE polls SET closed_at WHERE closed_at IS NULL` | – |
| Pull-in | CAS append to `rooms.pulled` | – |
| Name placement | `activity_guesses` CAS waiting→answered | – |
| Roast bag | transaction with `SELECT … FOR UPDATE` | – |
| Migrations | `pg_advisory_lock(4242001)` | – |
| Leadership | `pg_try_advisory_lock(4242002)` on a dedicated connection | lock is lost when the connection dies |

### 4.3 Startup and shutdown order

- **Startup** (main.ts): load and validate config → build layers → run migrations under lock 4242001 → HTTP server on `0.0.0.0:PORT` (followers serve interactions too) → fork the leadership loop → wait for a stall or a signal.
- **Term start:** leader flag on → live voice loop → bot-voice queue (leaves any voice first) → ticker (forked; catch-up tick) → gateway hold (snapshot → resync of live).
- **Term end:** leader flag off → speech scope closes (bot leaves voice) → gateway closes (presence and channels invalidated) → clock and live voice close together. Running start timers finish; sleeping ones stand down.
- **Shutdown:** see §2.25. `/health` 503 first, so Caddy (health-checked) drains traffic during the 3 s sleep.

### 4.4 State that lives only in memory

None of this survives a restart or a leader change. The port must either recreate it from the DB on start, or accept the same losses.

- **presence.ts:** user → voice channel, activities, ready/known flags. Rebuilt from GUILD_CREATE.
- **channels.ts:** the guild channel cache.
- **alerts.ts:** dedupe map (3 h), burst window, DM channel cache, gateway-down-since, presence-refused flag (gateway.ts).
- **background.ts:** the in-flight fiber set (drained at shutdown).
- **lifecycle.ts:** leader and shutting-down flags.
- **scheduler.ts:** armed start timers, last tick time (`/health.clock`), stall flag.
- **live.ts:** event queue, heartbeat, wrap-up, lobby and bird timers.
- **gamenight.ts:** `runningRounds` (ghost-call rounds running in this process; ⚑ detached, not drained).
- **panels.ts:** per-card semaphores.
- **reddit.ts:** refill-running fiber and the last-ok memory (merged with the DB once per process).
- **newsfeeds.ts:** the process-wide Reddit pacing gate (65 s).
- **news.ts:** `running` and `testing` flags.
- **downtime.ts:** `busy` flag, `forumNext`/`forumWait` back-off, `realmsNext`, `realmsBroken`, the set of threads already read for a quote. A restart asks the sources again at once (accepted in comments).
- **jokes.ts:** "empty stock logged today".
- **botvoice.ts:** queue, active flag, lone-bird candidate, deferred night start (`startLater`, up to 3 h), room names, known cached clip keys, last synth alert time.
- **voicelink.ts:** library adapter state and outbound payload queue.

---

## 5. Testing

### 5.1 Harness (bot/test)

- **Runner:** vitest 5 + `@effect/vitest` (`it.effect`). 47 `*.test.ts` files with 554 `it`/`test` declarations; with `.each` and loops, at least **1000** tests run (floor in `scripts/gates.json`). The brief's figure of 109 test files doesn't match what's in `bot/test` (I counted with `ls test/*.test.ts`).
- **Database:** `pg.ts` connects to a real Postgres (`TEST_DATABASE_URL` or `bot/.env.test`). Each file gets a throwaway schema `t_{time}_{rand}` with every migration applied (`"public".` rewritten, `search_path={schema},public`, citext in public). Tables are emptied per test (`tables`), with optional `setup` and `seed`. The schema is dropped at the end.
- **fx.ts** `harness(o)`: builds the real app layer (`appLayerFor`) fresh per test with:
  - the outbound HTTP stub: Discord answers per test via `h.override`, shared `routes` (`noVoiceState`, `lobbyOnly`, `channelExists`), and ids handed out from `firstId`;
  - a seeded `Random` (sha1 of the test name), so shuffles and bags replay;
  - a clock: frozen at a time and moved by `h.setTime`, `"test"` (TestClock), or live;
  - a logfmt logger captured in `h.logs`;
  - fake voice connector and TTS layers (`voice`, `tts` options);
  - `h.settle`, which waits for background work (fails `StillRunning` after 10 s);
  - `h.race`, which declares racy spots.
  `h.provide` runs a test Effect with all of this.
- **Recorder** (`recorder.ts`): every outbound call (method, URL, canonical body hash) in order, plus a DB dump at the end of each test, written to `test/__recordings__/{file}.test.json`. Panel PATCHes to `@original` are an unordered group. `maskNow` hides timestamps. Allowed deviations are listed with reasons in `test/recordings.allowed.json`.
- **Assertion ledger** `test/assertions.ledger.json`: for every test, the ordered list of `expect…` matchers; `scripts/assertions.mjs --check` fails if any existing test's assertions changed, shrank or were reordered.
- **Gates** (`scripts/gates.sh`, plan 05 `verification.md`):
  - G1: types (tsc with the Effect language service);
  - G2: tests ≥ floor, no `.only` or `.skip`;
  - G3: `qcov.py`, every DB query site executed (283 sites);
  - G4: `recordings.mjs`, recordings identical to the `baseline` tag and HEAD;
  - G5: assertion ledger;
  - G6: `leftovers.mjs`, promise-style leftovers and import cycles.
  The recordings and the ledger are the strongest port oracle: they pin the exact Discord calls, bodies and DB end state for ~550 scenarios.

### 5.2 QA scripts (bot/scripts, run by hand against the test bot)

`target.py` picks the bot (test unless `BOT=prod`); admin secrets come from `.env.qa`. `dc.py` uses `/admin/discord`; `sql.py` runs SQL on the bot's DB. `qa_guard.require_idle()` refuses to run unless nobody is in voice, no real night is on and it's not around 17:00. QA nights use far-future days and clean up only what they made.

| Script | Checks |
|---|---|
| qa_all.py | End to end through quiet admin routes: dedupe and planning, ask, game (split re-vote), time, start, polls, rooms, late |
| qa_maybe_matrix.py | Every maybe/yes/no combination in every round, changes of mind during holds, each deadline kind; reads cards back from Discord |
| qa_timing.py | Starts land on the dot; rooms wrap up 15 min after the last person leaves |
| qa_slowpoke.py | A planned night to lock-in with three different start times |
| qa_leaveby.py | 🏁 leave-by flows (setup, state, vote), paired with real clicks |
| qa_late_ui.py | Late handling: setup of a started night with slips, ticks, state, an off card for 🔄 Reopen |
| qa_rooms.py | Room lifecycle with nobody in voice (archive → delete, never joined, deleted by hand) |
| qa_spontaneous.py | Lobby question, rooms, unplanned session lines and counting, with simulated time and stand-ins |
| qa_stats.py | Voice tracking and the stats panel with stand-ins `qa-1..3` |
| qa_drills.py | Fault drills (lock lost, handover, …) on the running test bot |
| qa_soak_force.py | Forces each scheduled thing: it happens exactly once, forcing again does nothing, a container restart neither loses nor repeats it; then hundreds of ticks |
| soak_watch.py | Polls `/bot-dev/health` every 30 s during a soak |
| qa_admin_timing.py | Round-trip times of the admin tap routes |
| qa_baseline.sh | Runs every suite on the test bot and collects result lines, tap timings (log grep) and memory |
| capture_discord_errors.py | Captures real Discord error bodies into `test/fixtures/discord-errors/` |
| setup_test_server.py, roles.py, reset_gamenight.py | Test server layout, one-off role cleanup, wipe given days (cards found by day in custom_ids, nudges by reply) |
| export_d1.py, import-d1.ts | Historic Cloudflare D1 → Postgres migration (not needed for the port) |
| encode_jingles.py | Builds `jingles.ts` |

### 5.3 Behaviours with no test

Found by grepping test files for the feature's custom_id, function or text. Many are covered only by the live QA scripts.

- `gn:{day}:switch:{game}` (switch game on a set or started night): no test, no QA script found.
- `gn:{day}:diffgame` and `gn:{day}:suggest` (game suggestion modal on the card): no test.
- Games manager `games:add` / `games:remove` (hub): no test (hub.test only renders the panel).
- `plan:{day}` (plan picker taps) and the `/plan` command: not found in tests (`qa_leaveby.py` plans through the admin route).
- `/admin/discord` passthrough: no test.
- "Older version" fallback answer and unknown slash command: no test (`tb:` retired answer is tested).
- Meme-shame failure path (⚑ per-user claim kept): only time-driven and interruption tests of the happy path.
- Cleanup bulk delete of more than 100 messages, the 13.5-day split and the catch-up sweep: a single path in `paths.test.ts` / `flows`; the >100 pagination is untested.
- News card with sound vs SILENT: tested only through recordings; downtime night-time SILENT reminder: covered in downtime.test (reminder tests exist), but not the "nobody in voice" branch specifically (unknown; looked at test titles only).
- Gateway 4014 → presences off: covered (`gateway.test.ts`). OTLP export: metrics.test only checks counters.
- `REDDIT_SOURCE=devvit` live answer shape: only parsing tests (`embed.test.ts`, `reddit.test.ts`); trio-relay has no tests in this repo.
- Edge TTS protocol against the real endpoint: only offline (token vectors, frame parsing); voice playback (`@discordjs/voice`) is always faked.
- Leader handover under real blue-green: `leadership.test` (3 cases) and `qa_drills.py` only.

---

## 6. Work packages

Dependency order. Sizes: S ≤ 1 day, M 2–4 days, L 1–2 weeks, XL > 2 weeks, for one worker who knows Rust and the framework. "Done" = the named recordings and ledger entries pass against the Rust bot. Since the TS tests drive services in-process, done means a Rust test port of those test files producing the same `__recordings__` call sequences, bodies and DB end state, plus the listed QA scripts passing against the Rust test bot.

| # | Package | Modules | Needs | Done when | Size |
|---|---|---|---|---|---|
| 1 | **Foundations** | config, clock, json, localtime, db/db + migrations (run the existing Drizzle SQL and keep `drizzle.__drizzle_migrations`), db/schema, discord (REST client: retries, POST-no-retry, typed errors, webhooks, multipart), verify, alerts, background, metrics, lifecycle; HTTP skeleton (`/health`, `/`, 404/HEAD/body-limit/bearer semantics); **test harness** (throwaway schema per file, fake Discord with recorder in the same JSON format, frozen/test clock, seeded RNG that reproduces the TS shuffle sequence, log capture) | – | config, db, migrations, discord, discord-errors, alerts, http (non-interaction parts), metrics, time, starts (clock parts) | L |
| 2 | **Runtime core** | leadership, scheduler (Ticker + exact timers + stall watchdog), jobs runner (order, 60 s limit), shutdown, main, gateway, channels, presence, live (event loop shell) | 1 | leadership, ticker, resilience, shutdown, gateway, presence, live, live-clock (loop parts); `qa_drills.py`, `qa_soak_force.py` restart parts | L |
| 3 | **Interactions and small features** | interactions router + slash commands + `/admin/register`, panels, ui, hub, memes, reddit, newsfeeds (needed by reddit's embed and devvit sources), jokes, polls, snooze, roasts (bag), memeshame, `/ingest`, `/jokes*`, `/admin/refresh-memes`, `/admin/mark-posted`, `/admin/recap` | 1, 2 | interactions, memes, reddit, embed, jokes, panels, hub, roasts, overrides; poll and snooze parts of flows and paths | L |
| 4 | **Rooms, attendance, stats, cleanup** | voice (rooms), attendance, activity, cleanup, nights, games | 1–3 | activity, discord-errors (room parts), flows and paths (room, recap and cleanup parts), time-driven (cleanup), `qa_rooms.py`, `qa_stats.py`, `qa_timing.py` (rooms) | M |
| 5 | **Game-night core** | gamenight: stages, votes, secrecy, holds and maybes, deadlines, nudges, chases, roasts, call-off, reopen, ready now, running late, events, starts and grace, rendering of all cards and private copies, plan picker, modals; streaks; late | 1–4 | flows, paths, maybe-matrix, time, playnow, starts, ticker, streaks, traces, time-driven (night parts), interruption (night parts); `qa_all.py`, `qa_maybe_matrix.py`, `qa_slowpoke.py`, `qa_leaveby.py`, `qa_late_ui.py`, `qa_timing.py` | XL |
| 6 | **Showing up, Coming?, ghost calls, spontaneous play** | gamenight `showedUp`/`calledIn`/`comingGone`/ghost calls (text path; voicemail audio from WP8 when present, else the text fallback), spontaneous, live wiring of early/lobby/pull-in, text helpers from lines.ts (`spokenName`, `comingLine`), `/news/names`, `/news/name`, `/admin/gamenight lobby\|ghostcall` | 2, 4, 5 | readtheroom, coming, calls, early, spontaneous, live-clock, interruption (spontaneous parts); `qa_spontaneous.py` | L |
| 7 | **News and downtime** | newscard, news (collect, filter, ripen, queue, article, backtest), downtime (sources, cards, reminders), `/news/queue`, `/news/article`, `/admin/news` | 1–3 (newsfeeds), 2 (jobs, background) | news, downtime (text parts), embed | L |
| 8 | **Voice playback (optional, can be left out)** | voicelink, voiceconn (Discord voice + DAVE), botvoice, tts (Edge WebSocket + Sec-MS-GEC, Gemini), edgetoken, opusogg (Ogg Opus encode, WebM→PCM), clips, jingles, voices, spoken pools in lines; ghost-call voicemail audio; `/admin/voicedrill`; downtime spoken lines | 2, 5, 6 | botvoice, tts, downtime (spoken parts), calls (voicemail audio), leadership (leave voice on term end) | L (XL if a DAVE-capable voice stack must be written) |

**Leaving WP8 out:** `botVoice.say`/moments become no-ops, and `enabled` is effectively false. The voicemail falls back to its text line (already the code's failure path). `/admin/voicedrill` answers 403 or `{queued:false}`. The `voice` job does nothing. The `bot_voice` setting and the 🔇 toggle can stay (the HQ panel shows it), and `voice_clips`, `lone_birds` and `settings.voice:gemini:*` stay unused.

**Riskiest packages:**
1. **WP5 game-night core.** 3,200 lines of interlocking rules: CAS state machine, holds and deadlines with `awakeTime`, secrecy, nudge loudness and SILENT, and the exact card texts and button layouts that the recordings pin byte for byte. Most owner rules live here.
2. **WP2 runtime core.** At-most-once posting across blue/green depends on the advisory-lock term, the uninterruptible claim → post → record regions, the shutdown order and catch-up ticks. A port that lets a claim be interrupted, or retries a POST on 5xx, posts twice.
3. **WP6 showing up / spontaneous.** Driven by in-memory presence and timers (30 s settle, due + 500 ms timers, 1-min heartbeat), with many "never ping" rules and tidy-up claims. Hard to test without the seeded clock and RNG.
4. **WP8 voice.** Needs Discord voice with DAVE end-to-end encryption plus an unofficial Edge TTS protocol (a token algorithm ported from Python). Rust support for DAVE is unknown (not checked); that is why WP8 is separate.
5. **WP1 harness parity.** The recordings depend on the seeded RNG sequence (Effect `Random` seeded from sha1 of the test name, Fisher–Yates draws) and on canonical body hashing. If Rust can't reproduce the shuffle sequence, every bag-dependent recording (roasts, voice casting) needs a declared exception.
