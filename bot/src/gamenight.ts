// Daily game-night planner: one card per day that walks through three stages.
//   ask  → "Are we playing today?" (needs every player to say yes). Not sure? 🤔 Maybe: once
//          everyone's answered and nobody said no, it's on hold for 2 h and the unsure are asked
//          again; one more maybe holds it 1 h more, then it's a final yes or no
//   game → pick a game (once everyone's voted, most votes wins; on a split the picks are revealed
//          and everyone re-votes until two agree)
//   time → everyone picks the earliest time they can start; we start at the latest of those, and
//          only if everyone gets an hour together before the first 🏁 leave-by. Today's card has a
//          ⚡ quick row (Now · In 15 min · In 30 min · In 1 h): an ordinary pick, worked out at the
//          tap. Once everyone's picked and the latest pick is now or past, it starts on the spot
//   set  → locked in: Discord event + one ping now; at start a voice room opens (voice.ts) and
//          latecomers are handled (late.ts). The start pings only who isn't in the room yet, and
//          all three of us here early starts it early (⚔️ early birds, spontaneous.ts says when),
//          and so do all three tapping ⚡ Ready now on the card (each tap counts for 30 min).
//          We play all together or not at all: anyone bailing, even after the start, calls it off
//          for everyone (and gets roasted)
//   off  → someone bailed, or the day ended before we agreed (🔄 reopen works the same day)
//
// 🔥 Every vote has a deadline (voteDeadline: 3 h, smart about nights and planned days). Votes stay
// secret until everyone's in or the deadline hits; a ❌ no alone doesn't end anything early. If the
// night falls through (someone said no, didn't vote in time, or bailed with 🚪), it's called off
// and the culprits get roasted (roasts.ts), 30 min after a warning to anyone who hasn't voted.
//
// One row per local (Europe/Vilnius) day. Its PRIMARY KEY is the only thing that decides whether
// a poll gets posted, so the 17:00 job, /playtoday and retries can never produce two polls.
import { and, eq, gt, gte, inArray, isNull, lte, ne, or, sql } from "drizzle-orm";
import { Cause, Clock, Context, DateTime, Duration, Effect, Fiber, Layer, Match, Result, Schema } from "effect";
import { AppConfig, allowedMentions, players as theTrio } from "./config.js";
import { Db, type DbError, type Tx as DbTx } from "./db/db.js";
import { Roasts } from "./roasts.js";
import { Streaks } from "./streaks.js";
import type { AppServices } from "./runtime.js";
import { Discord, type DiscordError } from "./discord.js";
import { Games } from "./games.js";
import { Nights } from "./nights.js";
import { Attendances } from "./attendance.js";
import { calendar, localAt, pollHourOf, wallToUnixIn, weekdayOf } from "./localtime.js";
import { Alerts } from "./alerts.js";
import { Panels, type Mine } from "./panels.js";
import { Snoozes } from "./snooze.js";
import { Voice } from "./voice.js";
import { Spontaneous, names, type Where } from "./spontaneous.js";
import { Presence } from "./presence.js";
import { BotVoice } from "./botvoice.js";
import { PCM_RATE, Tts, TtsUnavailable } from "./tts.js";
import { encodeOggOpus } from "./opusogg.js";
import { castPool } from "./voices.js";
import { jsonText } from "./json.js";
import { nowIso, nowSec as currentSec } from "./clock.js";
import { comingLine, spokenName } from "./lines.js";
import { gameNights, gameNightVotes, games as gameTable, nightAttendance, rooms, settings, voiceSegments, type Reason, type Stage } from "./db/schema.js";
import { EPHEMERAL, IS_COMPONENTS_V2 } from "./discord.js";
import type { Night } from "./nights.js";

export type { Night } from "./nights.js";

export type Votes = Record<string, string>; // user id → choice
/** What to tell the clicker privately, and whether the card should be re-rendered. */
export type Outcome = { notice?: string; update: boolean; clear?: boolean; settle?: boolean };

const OPEN: Stage[] = ["ask", "game", "time"];
const COLORS: Record<Stage, number> = { ask: 0x5865f2, game: 0x57f287, time: 0xfee75c, set: 0xeb459e, off: 0x4f545c };
const HALF_HOUR = 1800;
const LEAD = 45 * 60; // first suggested start is at least this far out
const RENUDGE_AFTER = 3600;
/** 🎧 Everyone who hasn't said no in one voice room this long → the night is on (the Lobby's own wait). */
export const SETTLE = 30;
/** A game or time step that has had this long, with at least one pick, closes with the picks it has. */
export const STEP_WAIT = 15 * 60;
const VOTE_WINDOW = 3 * 3600; // a vote that isn't complete this long after it opened calls the night off
const WARN_BEFORE = 30 * 60; // "last call" to whoever hasn't voted
const HOLDS = [2 * 3600, 3600]; // 🤔 how long each maybe puts "are we playing?" on hold; after the last, it's yes or no
const AFTER_HOLD = 3600; // once a hold is up, the unsure get this long to answer
const ANSWER: Record<string, string> = { yes: "✅", maybe: "🤔", no: "❌" };
const MORNING = { hour: 9, minute: 30 }; // nothing gets decided or posted between midnight and this

const mention = (id: string) => `<@${id}>`;
const ts = (sec: number, style: string) => `<t:${sec}:${style}>`;
const ROOM_EARLY = 10; // a night's room opens this many seconds before the start, so the moves land on the dot
const SILENT = 1 << 12; // SUPPRESS_NOTIFICATIONS: no sound, no badge
const ok: Outcome = { update: true };
const say = (notice: string, update = false): Outcome => ({ notice, update });

// ---------------------------------------------------------------- time

/** Where and when: the bot's time zone and the current unix second (pure helpers take it). */
export type When = { readonly zone: string; readonly now: number };
const when = Effect.gen(function* () {
  return { zone: (yield* AppConfig).timezone, now: yield* currentSec } as When;
});
const localOf = (w: When, sec = w.now) => localAt(w.zone, sec * 1000);
const today = (w: When) => localOf(w).day;

const clock = (w: When, sec: number) => localOf(w, sec).hm;
/** A Discord timestamp: just the time if it's today, else the date too. */
const stamp = (w: When, sec: number) => ts(sec, localOf(w, sec).day === today(w) ? "t" : "f");

/** "18:30", or "🌙 00:30" for after midnight. */
function timeLabel(w: When, sec: number, day: string) {
  const l = localOf(w, sec);
  return l.day === day ? l.hm : `🌙 ${l.hm}`;
}

/**
 * Start-time presets, generated from when the time stage began: three half-hour steps from the
 * earliest sensible start, then two hourly ones (14:00 → 15:00 15:30 16:00 17:00 18:00;
 * 17:00 → 18:00 18:30 19:00 20:00 21:00). Past times are dropped; if the stage has dragged on
 * so long that few remain, they're regenerated from now. A night planned for a later day gets
 * that day's afternoon/evening on the hour (16:00 … 21:00). Times anyone voted for (including
 * custom ones) are always offered so others can join them.
 */
export function timeOptionsFor(w: When, n: Night, v: Votes) {
  const t = w.now;
  let presets: number[];
  if (n.day > today(w)) {
    const [y, m, d] = n.day.split("-").map(Number);
    presets = [16, 17, 18, 19, 20, 21].map((h) => wallToUnixIn(w.zone, y, m, d, h, 0));
  } else {
    const build = (base: number) => {
      const first = Math.ceil((base + LEAD) / HALF_HOUR) * HALF_HOUR;
      return [0, 1, 2, 4, 6].map((k) => first + k * HALF_HOUR);
    };
    presets = build(n.stage_at ?? t).filter((s) => s > t);
    if (presets.length < 3) presets = build(t);
  }
  // every time someone voted for keeps its button (so it can be joined, or tapped to take back),
  // also once it has passed (a ⚡ Now pick means "from now on"); presets fill the rest, up to 8 buttons
  const voted = [...new Set(Object.values(v).map(Number).filter((s) => Number.isFinite(s)))];
  const room = Math.max(0, 8 - voted.length);
  return [...new Set([...voted, ...presets.filter((p) => !voted.includes(p)).slice(0, room)])].sort((a, b) => a - b);
}

/**
 * Parses "20", "20:15", "2015", "20.15" or "20h15" typed into the custom-time box, as a time on
 * the night's day. Early-morning hours (before 06:00) mean after midnight that night.
 */
export function parseTimeFor(w: When, raw: string, day = today(w)): number | string {
  const m = raw.trim().match(/^(\d{1,2})(?:\s*[:.h]?\s*(\d{2}))?$/i);
  if (!m || +m[1] > 23 || +(m[2] ?? 0) > 59) return "Couldn't read that time. Try something like **20:30**.";
  const [y, mo, d] = day.split("-").map(Number);
  const isToday = day === today(w);
  let t = wallToUnixIn(w.zone, y, mo, d, +m[1], +(m[2] ?? 0));
  if (+m[1] < 6 && (!isToday || t < w.now)) {
    // the small hours after the night: same wall time on the next calendar day (DST-safe)
    const next = calendar(y, mo, d, 1);
    t = wallToUnixIn(w.zone, next.y, next.m, next.d, +m[1], +(m[2] ?? 0));
  }
  if (t < w.now + 120) return `**${clock(w, t)}** has already passed ⏰`;
  if (isToday && t > w.now + 18 * 3600) return "That's a bit far out. Pick a time in the next 18 hours.";
  return t;
}

/** The least time we must all get together, or the night doesn't fit. */
export const MIN_TOGETHER = 3600;

export type Fit = {
  ready: boolean; // everyone has picked a start time
  start: number | null; // latest start picked so far (bumped to `floor`, now, if that has passed)
  end: number | null; // earliest leave-by, if anyone set one
  // lateFrom is the latest pick; `bumped` means even that has passed, so we start at `start`
  conflict: { leaver: string; leaveBy: number; late: string[]; lateFrom: number; bumped: boolean } | null;
};

/**
 * Do the picks fit? We start at the latest "earliest start" (so everyone can make it) and must
 * get at least MIN_TOGETHER before the first person has to leave. A conflict names who has to
 * leave and who can't start in time, so they can sort it out. No dice and no rock-paper-scissors:
 * nobody gets voted into a time they can't make.
 */
export function fit(ps: ReadonlyArray<string>, starts: Votes, untils: Votes, floor: number): Fit {
  const picked = ps.filter((p) => starts[p]);
  const latestPick = picked.length ? Math.max(...picked.map((p) => Number(starts[p]))) : null;
  const start = latestPick === null ? null : Math.max(floor, latestPick);
  const limits = ps.filter((p) => untils[p]).map((p) => ({ p, t: Number(untils[p]) }));
  limits.sort((a, b) => a.t - b.t);
  const first = limits[0];
  const conflict =
    start !== null && first && first.t - start < MIN_TOGETHER
      ? {
          leaver: first.p,
          leaveBy: first.t,
          late: picked.filter((p) => Number(starts[p]) === latestPick),
          lateFrom: latestPick!,
          bumped: start > latestPick!,
        }
      : null;
  return { ready: picked.length === ps.length, start, end: first?.t ?? null, conflict };
}

/** ⚡ The quick row on today's time card: Now, or that many minutes from the tap, rounded up to the next 5. */
const QUICK = [0, 15, 30, 60];
const quickPick = (w: When, mins: number) => (mins === 0 ? w.now : Math.ceil((w.now + mins * 60) / 300) * 300);

/** ⚡ Ready now on a locked-in night counts this long (after that, they may have left). */
const READY_FOR = 30 * 60;

/** A time belongs to a night if it's on that day or in the small hours after it. */
function onNightDay(w: When, day: string, t: number) {
  const [y, mo, d] = day.split("-").map(Number);
  const dayStart = wallToUnixIn(w.zone, y, mo, d, 0, 0);
  return t >= dayStart && t <= dayStart + 30 * 3600;
}

/** Unix seconds for MORNING on the local day of `t`. */
function morningOf(w: When, t: number) {
  const l = localOf(w, t);
  return wallToUnixIn(w.zone, l.y, l.m, l.d, MORNING.hour, MORNING.minute);
}

/** Moves a time out of the small hours (00:00 until MORNING) to MORNING. */
function awakeTime(w: When, t: number) {
  return t < morningOf(w, t) ? morningOf(w, t) : t;
}

/**
 * When the current stage's vote closes: 3 h after it opened (an hour after a 🤔 hold is up), but a
 * night planned for a later day gets until at least noon on the day itself, and nothing closes in
 * the small hours (it waits until 09:30, after the 09:00 last call).
 */
export function deadlineFor(w: When, n: Pick<Night, "day" | "stage_at"> & Partial<Pick<Night, "stage" | "maybes">>) {
  const opened = n.stage_at ?? w.now;
  let t = opened + (n.stage === "ask" && n.maybes ? AFTER_HOLD : VOTE_WINDOW);
  if (n.day > localOf(w, opened).day) {
    const [y, m, d] = n.day.split("-").map(Number);
    t = Math.max(t, wallToUnixIn(w.zone, y, m, d, 12, 0));
  }
  return awakeTime(w, t);
}

/** After the last hold it's yes or no: no more maybes. */
const finalCall = (n: Night) => n.stage === "ask" && n.maybes >= HOLDS.length && !n.paused_until;

const closeNote = (stage: Stage) => (stage === "ask" ? "Not everyone was in. Maybe tomorrow 🫡" : "The day ended before we agreed. Maybe tomorrow 🫡");

const REASON: Record<Reason, string> = { no: "❌ said no", ghost: "👻 didn't vote in time", out: "🚪 bailed" };

function blame(who: Record<string, Reason>) {
  return Object.entries(who)
    .map(([u, r]) => `${mention(u)} ${REASON[r]}`)
    .join(" · ");
}

function tally(ps: ReadonlyArray<string>, v: Votes) {
  const counts = new Map<string, number>();
  for (const p of ps) if (v[p]) counts.set(v[p], (counts.get(v[p]) ?? 0) + 1);
  return counts;
}

// ---------------------------------------------------------------- storage

/**
 * Vote buckets: one per stage, plus "until" for optional 🏁 leave-by times (unix seconds) and
 * "ready" for ⚡ Ready now on a locked-in night (its voted_at is when).
 */
type VoteStage = Stage | "until" | "ready";

const votes = Effect.fnUntraced(function* (day: string, stage: VoteStage) {
  const db = yield* Db;
  const r = yield* db
    .select({ user_id: gameNightVotes.user_id, choice: gameNightVotes.choice })
    .from(gameNightVotes)
    .where(and(eq(gameNightVotes.day, day), eq(gameNightVotes.stage, stage)));
  return Object.fromEntries(r.map((v) => [v.user_id, v.choice])) as Votes;
});

const vote = Effect.fnUntraced(function* (day: string, stage: VoteStage, user: string, choice: string) {
  const db = yield* Db;
  yield* db
    .insert(gameNightVotes)
    .values({ day, stage, user_id: user, choice, voted_at: yield* nowIso })
    .onConflictDoUpdate({
      target: [gameNightVotes.day, gameNightVotes.stage, gameNightVotes.user_id],
      set: { choice: sql`excluded.choice`, voted_at: sql`excluded.voted_at` },
    });
});

const unvote = Effect.fnUntraced(function* (day: string, stage: VoteStage, user: string) {
  const db = yield* Db;
  yield* db.delete(gameNightVotes).where(and(eq(gameNightVotes.day, day), eq(gameNightVotes.stage, stage), eq(gameNightVotes.user_id, user)));
});

/** Who tapped ⚡ Ready now in the last READY_FOR, in the trio's order. */
/** Who tapped ⚡ Ready now (or ⚡ Now) in the last READY_FOR. */
const readyTaps = Effect.fnUntraced(function* (day: string) {
  const db = yield* Db;
  const t = yield* currentSec;
  const r = yield* db
    .select({ user_id: gameNightVotes.user_id, voted_at: gameNightVotes.voted_at })
    .from(gameNightVotes)
    .where(and(eq(gameNightVotes.day, day), eq(gameNightVotes.stage, "ready")));
  return r.filter((v) => Date.parse(v.voted_at) / 1000 > t - READY_FOR).map((v) => v.user_id);
});
const readyNow = Effect.fnUntraced(function* (day: string) {
  const db = yield* Db;
  const t = yield* currentSec;
  const r = yield* db
    .select({ user_id: gameNightVotes.user_id, voted_at: gameNightVotes.voted_at })
    .from(gameNightVotes)
    .where(and(eq(gameNightVotes.day, day), eq(gameNightVotes.stage, "ready")));
  const fresh = r.filter((v) => Date.parse(v.voted_at) / 1000 > t - READY_FOR).map((v) => v.user_id);
  // sitting in voice is ready too
  const here = yield* inVoiceNow();
  return (yield* theTrio).filter((p) => fresh.includes(p) || here.includes(p));
});

/** Compare-and-set on the stage, so concurrent clicks can only advance a night once. */
const advance = Effect.fnUntraced(function* (day: string, from: Stage, to: Stage, set: { game?: string; start_at?: number; note?: string | null } = {}) {
  const db = yield* Db;
  const r = yield* db
    .update(gameNights)
    .set({
      stage: to,
      stage_at: yield* currentSec,
      ...(set.game != null ? { game: set.game } : {}),
      ...(set.start_at != null ? { start_at: set.start_at } : {}),
      ...(set.note != null ? { note: set.note } : {}),
      ...(from === "ask" ? { paused_until: null } : {}),
    })
    .where(and(eq(gameNights.day, day), eq(gameNights.stage, from)))
    .returning({ day: gameNights.day });
  return r.length > 0;
});

/** Who sinks the night if the vote closed now: no-votes (asking stage) plus anyone who hasn't voted. */
const culprits = Effect.fnUntraced(function* (n: Night) {
  const v = yield* votes(n.day, n.stage);
  const ps = yield* theTrio;
  const any = n.stage === "time" ? yield* anyTime(n.day) : [];
  const who: Record<string, Reason> = {};
  for (const p of ps) {
    if (any.includes(p)) continue; // ✅ any time: answered
    // on the final call a maybe that slipped in isn't an answer
    if (!v[p] || (v[p] === "maybe" && finalCall(n))) who[p] = "ghost";
    else if (n.stage === "ask" && v[p] === "no") who[p] = "no";
  }
  return { who, missing: ps.filter((p) => who[p] === "ghost") };
});

/** The day's night row vanished under us (reset by hand, say): that night's work stops, the others go on. */
export class NightGone extends Schema.TaggedError<NightGone>()("NightGone", { day: Schema.String }) {
  override get message() {
    return `no game night for ${this.day}`;
  }
}

/** The day's night, which must be there. */
const nightOf = Effect.fnUntraced(function* (day: string) {
  const n = yield* (yield* Nights).get(day);
  if (!n) return yield* new NightGone({ day });
  return n;
});

/**
 * Stage changes only edit the card, which doesn't notify anyone. When a stage needs someone's
 * input, ping them once; the previous nudge is deleted so the channel stays tidy.
 */
/**
 * 🔔 `loud`: only when the people named have to do something tonight or would otherwise miss it (the
 * first question's reminder, last and final call, someone starting or reopening tonight). Everything
 * else is silent, the names as text without a ping.
 */
const nudge = (day: string, who: ReadonlyArray<string>, content: string, loud = true) => Effect.uninterruptible(nudgeOnce(day, who, content, loud)); // post → its id (§15)
const nudgeOnce = Effect.fnUntraced(function* (day: string, everyone: ReadonlyArray<string>, content: string, loud: boolean) {
  const config = yield* AppConfig;
  const db = yield* Db;
  const n = yield* nightOf(day);
  yield* clearNudge(n);
  // nobody to chase: the line stands on its own (it still makes its sound; it just pings nobody)
  if (!everyone.length) {
    const m = yield* (yield* Discord).createMessage(config.gameChannelId, {
      content,
      allowed_mentions: { parse: [] },
      message_reference: n.message_id ? { message_id: n.message_id, fail_if_not_exists: false } : undefined,
    });
    yield* db.update(gameNights).set({ nudge_id: m.id }).where(eq(gameNights.day, day));
    return;
  }
  // 🎧 never chase someone who's sitting in voice with the others: being there is the answer
  const sitting = yield* withOthers();
  const who = everyone.filter((p) => !sitting.includes(p));
  if (!who.length) return;
  const m = yield* (yield* Discord).createMessage(config.gameChannelId, {
    content: `${who.map(mention).join(" ")} ${content}`,
    allowed_mentions: loud ? yield* allowedMentions(who) : { parse: [] },
    ...(loud ? {} : { flags: SILENT }),
    message_reference: n.message_id ? { message_id: n.message_id, fail_if_not_exists: false } : undefined,
  });
  yield* db.update(gameNights).set({ nudge_id: m.id }).where(eq(gameNights.day, day));
});

const clearNudge = Effect.fnUntraced(function* (n: Night) {
  if (!n.nudge_id) return;
  const config = yield* AppConfig;
  const db = yield* Db;
  yield* (yield* Discord).deleteMessage(config.gameChannelId, n.nudge_id).pipe(Effect.ignore);
  yield* db.update(gameNights).set({ nudge_id: null }).where(and(eq(gameNights.day, n.day), eq(gameNights.nudge_id, n.nudge_id)));
});

/**
 * 🐌 A reminder to whoever hasn't answered (re-nudge, last call): the same ping, plus an extra roast
 * for a repeat offender (streaks.ts) on their first reminder of the card; then they count as chased.
 */
const chase = Effect.fnUntraced(function* (day: string, who: ReadonlyArray<string>, content: string) {
  const streaks = yield* Streaks;
  const extra = yield* streaks.extras(day, who);
  yield* nudge(day, who, `${content}${extra.map((l) => `\n> ${l}`).join("")}`, true);
  yield* streaks.chased(day, who);
});

// ---------------------------------------------------------------- 🤫 secret ballots
// The card is the same for everyone, so it can't highlight *your* picks. Clicking it answers with
// your own private copy (render with a viewer): same buttons, your picks highlighted, and clicks
// on it update it in place while the public card follows along.
// While a vote runs, the card shows only who has voted, never what. No counts either: in a group
// of three they'd give picks away. Each voter gets a private receipt instead. Picks are revealed
// once everyone has answered (a split game vote stays revealed while you re-vote), or every start
// time is in.

/** Is this stage's vote still secret? Once revealed it stays revealed (a time clash sets `conflict`). */
const secret = Effect.fnUntraced(function* (n: Night) {
  const ps = yield* theTrio;
  if (n.stage === "ask") {
    if (n.maybes) return false; // a 🤔 hold only starts once everyone's answered
    const v = yield* votes(n.day, "ask");
    return !ps.every((p) => v[p]);
  }
  if (n.stage === "game") {
    const v = yield* votes(n.day, "game");
    return !ps.every((p) => v[p]);
  }
  if (n.stage === "time") {
    if (n.conflict) return false;
    const v = yield* votes(n.day, "time");
    return !ps.every((p) => v[p]);
  }
  return false;
});

/** "👻 **Phasmophobia** ← @a @b · 🔫 **Valorant** ← @c", or null if nobody voted. */
const gameVotesLine = Effect.fnUntraced(function* (day: string) {
  const v = yield* votes(day, "game");
  const by = new Map<string, string[]>();
  for (const p of yield* theTrio) if (v[p]) by.set(v[p], [...(by.get(v[p]) ?? []), p]);
  // one game and nobody disputing it: nothing to show
  if (by.size < 2) return null;
  const label = yield* (yield* Games).label;
  return [...by]
    .sort((a, b) => b[1].length - a[1].length)
    .map(([g, us]) => `**${label(g)}** ← ${us.map(mention).join(" ")}`)
    .join(" · ");
});

/** "@a 18:00 · @b 19:00 (🏁 22:00) · @c no pick", or null if nobody picked anything. */
const timeVotesLine = Effect.fnUntraced(function* (day: string) {
  const w = yield* when;
  const v = yield* votes(day, "time");
  const until = yield* votes(day, "until");
  const ps = yield* theTrio;
  if (!ps.some((p) => v[p] || until[p])) return null;
  const any = yield* anyTime(day);
  const ask = yield* votes(day, "ask");
  // 🤔 a maybe, asked again after the hold, and no answer: say so rather than "no pick"
  const wasMaybe = ((yield* getSetting(WAS_MAYBE(day))) as string[] | undefined) ?? [];
  const notTonight = ((yield* getSetting(NOT_TONIGHT(day))) as string[] | undefined) ?? [];
  return ps
    .map((p) => {
      const start = v[p]
        ? `**${timeLabel(w, Number(v[p]), day)}**`
        : any.includes(p)
          ? "any time"
          : ask[p] === "no" && notTonight.includes(p)
            ? "😴 not tonight"
            : ask[p] === "no"
              ? "❌ no"
              : !ask[p] && wasMaybe.includes(p)
                ? "🤔 Maybe, then no answer"
                : "no pick";
      return `${mention(p)} ${start}${until[p] ? ` (🏁 ${timeLabel(w, Number(until[p]), day)})` : ""}`;
    })
    .join(" · ");
});

/** A night that ended without playing reveals whatever was voted before it stopped. */
const revealOff = Effect.fnUntraced(function* (day: string) {
  const game = yield* gameVotesLine(day);
  const time = yield* timeVotesLine(day);
  const lines = [...(game ? [`🕹️ ${game}`] : []), ...(time ? [`🕐 ${time}`] : [])];
  if (!lines.length) {
    // it never got past "are we playing?": who was in, who wasn't, who never answered
    const v = yield* votes(day, "ask");
    const ps = yield* theTrio;
    const wasMaybe = ((yield* getSetting(WAS_MAYBE(day))) as string[] | undefined) ?? [];
    const notTonight = ((yield* getSetting(NOT_TONIGHT(day))) as string[] | undefined) ?? [];
    const said = (p: string) =>
      v[p] === "no" && notTonight.includes(p)
        ? `${mention(p)} 😴 not tonight`
        : !v[p] && wasMaybe.includes(p)
          ? `${mention(p)} 🤔 Maybe, then no answer`
          : `${ANSWER[v[p]] ?? "⏳"} ${mention(p)}`;
    if (ps.some((p) => v[p])) lines.push(ps.map(said).join("　"));
  }
  return lines.length ? [text(`-# 🗳️ How everyone voted\n${lines.map((l) => `-# ${l}`).join("\n")}`)] : [];
});

// ---------------------------------------------------------------- flow

export type StartResult = { started: boolean; day: string; message_id: string | null; stage: Stage };


/**
 * Posts the card for a day (today by default) if there isn't one yet. `by` is the player who ran
 * /playtoday or planned the day (their "yes" counts straight away); without it this is the 17:00
 * schedule, which only acts in the poll hour. Either way the INSERT OR IGNORE on the day decides
 * who wins, so a day planned in advance is never posted again by the schedule.
 */
export const openNight = Effect.fnUntraced(function* (by?: string, anyHour = false, forDay?: string) {
  const config = yield* AppConfig;
  const db = yield* Db;
  const discord = yield* Discord;
  const nights = yield* Nights;
  const alerts = yield* Alerts;
  const w = yield* when;
  const { day: todayIs, hour } = localOf(w);
  const day = forDay ?? todayIs;
  if (day < todayIs) return { skipped: "that day is over" };
  const found = yield* nights.get(day);
  if (!found && !by && !anyHour) {
    if (hour !== pollHourOf(day, config.gamePollHour, config.gamePollHourWeekend)) return { skipped: "not poll hour" };
    // 😴 someone snoozed planning: no automatic card (starting one by hand still works)
    if (yield* (yield* Snoozes).isSnoozed(day)) return { skipped: "snoozed" };
  }
  // claim → post → record is never cut short (architecture §15); a failed post keeps the claim
  const posted: StartResult = yield* Effect.uninterruptible(
    Effect.gen(function* () {
      let n = found;
      if (!n) {
        yield* db.insert(gameNights).values({ day, stage: "ask", reminded: false, started_by: by ?? null, stage_at: yield* currentSec }).onConflictDoNothing();
        n = yield* nightOf(day);
      }
      // whoever starts or plans the night is in (also when retrying a claim whose post failed). Only the
      // one who claimed it: someone tapping at the same moment is pointed at the card like anyone later
      if (by && n.started_by === by && n.stage === "ask" && !n.message_id) {
        // whoever starts it is in: any time, for the usual game (the one-tap card's ✅ Yes, any time)
        yield* commitYes(n, by);
        yield* setAnyTime(day, by, true);
      }
      // already posted, or someone else's card: just point at it
      if (n.message_id || n.stage !== "ask") return { started: false, day, message_id: n.message_id, stage: n.stage };
      // otherwise the day is claimed but not posted yet (fresh claim, or an earlier post failed): post it
      return yield* Effect.gen(function* () {
        // 🏅 a streak the last card broke is said once, on this one
        yield* (yield* Streaks).claimBreaks(day);
        const msg = yield* discord.createMessage(config.gameChannelId, yield* renderCard(day));
        // only the first writer stores its message; a racing duplicate deletes itself
        const set = yield* db
          .update(gameNights)
          .set({ message_id: msg.id })
          .where(and(eq(gameNights.day, day), isNull(gameNights.message_id)))
          .returning({ day: gameNights.day });
        if (!set.length) {
          yield* discord.deleteMessage(config.gameChannelId, msg.id).pipe(Effect.ignore);
          const again = yield* nightOf(day);
          return { started: false, day, message_id: again.message_id, stage: again.stage };
        }
        return { started: true, day, message_id: msg.id, stage: "ask" as Stage };
      }).pipe(
        // keep the claim (so the daily job can't post a second poll); the next minute (retryUnposted) or /playtoday retries
        Effect.tapError((e) => alerts.failed("posting the game-night card", e, day)),
      );
    }),
  );
  if (posted.started && by) {
    // someone kicked it off by hand: the other two hear about it (the daily card is expected)
    const tonight = day === todayIs ? "tonight" : `on ${weekdayOf(day)}`;
    yield* nudge(day, (yield* theTrio).filter((p) => p !== by), `🎮 ${mention(by)} wants to play ${tonight}! Are you in? ⬆️`, true).pipe(
      Effect.catch((e) => alerts.failed("the “wants to play” ping", e, day)),
    );
  }
  return posted;
});

/** A claimed day whose card failed to post (today's or a planned one): try again. */
export const retryCards = Effect.gen(function* () {
  const db = yield* Db;
  const days = yield* db
    .select({ day: gameNights.day })
    .from(gameNights)
    .where(and(isNull(gameNights.message_id), eq(gameNights.stage, "ask"), gte(gameNights.day, today(yield* when))));
  for (const { day } of days) yield* openNight(undefined, true, day);
  return days.map((d) => d.day);
});

/** Re-render every open card (after the game list changes, say). */
export const refreshCards = Effect.gen(function* () {
  const db = yield* Db;
  const open = yield* db
    .select({ day: gameNights.day })
    .from(gameNights)
    .where(and(gte(gameNights.day, today(yield* when)), inArray(gameNights.stage, OPEN)));
  for (const { day } of open) yield* refreshCard(day);
});

/** Cards left open past their time get closed so their buttons stop working. */
export const closeStaleCards = Effect.gen(function* () {
  const db = yield* Db;
  const nights = yield* Nights;
  const open = yield* db
    .select({ day: gameNights.day, stage: gameNights.stage })
    .from(gameNights)
    .where(and(sql`${gameNights.day} < ${today(yield* when)}`, inArray(gameNights.stage, OPEN)));
  const stale: string[] = [];
  for (const n of open) if (yield* nights.isOver(n)) stale.push(n.day);
  for (const day of stale) yield* closeCard(day);
  return stale;
});

/**
 * Closes a card that's past its time. From the minute job it re-renders the card itself; from a click
 * (`rerender` false) the stage is already flipped and the reply shows the closed card, so this
 * only tidies the nudge.
 */
const closeCard = Effect.fnUntraced(function* (day: string, rerender = true) {
  const n = yield* (yield* Nights).get(day);
  if (!n) return;
  if (rerender) {
    if (!OPEN.includes(n.stage)) return;
    // the day ran out: anyone who had an hour to vote and didn't (or said no) still gets roasted,
    // in the morning; a vote that only just opened closes quietly
    const { who } = yield* culprits(n);
    const fair = (yield* currentSec) - (n.stage_at ?? 0) >= RENUDGE_AFTER;
    if (!(yield* callNightOff(n, fair ? who : {}, fair && Object.keys(who).length ? undefined : closeNote(n.stage)))) return;
    yield* refreshCard(day);
    return;
  }
  yield* clearNudge(n);
});

/**
 * Call the night off (once: compare-and-set on the stage), with the culprits recorded for the roast.
 * The roast posts right away, or at 09:30 if it happened in the small hours. With nobody to
 * blame (say, the day simply ended) it just closes.
 */
const callNightOff = Effect.fnUntraced(function* (n: Night, who: Record<string, Reason>, note?: string) {
  const db = yield* Db;
  const anyone = Object.keys(who).length > 0;
  const line = note ?? (anyone ? `🔥 Called off: ${blame(who)}.` : closeNote(n.stage));
  if (!(yield* advance(n.day, n.stage, "off", { note: line }))) return false;
  if (anyone) {
    const w = yield* when;
    yield* db
      .update(gameNights)
      .set({ roast: { who, stage: n.stage }, roast_due: awakeTime(w, w.now), roasted_at: null })
      .where(eq(gameNights.day, n.day));
  }
  yield* clearNudge(yield* nightOf(n.day));
  // an early-bird card for this night in the Lobby goes with it
  yield* (yield* Spontaneous).nightChanged(n.day).pipe(Effect.catch((e) => Effect.logInfo(`early-bird card after call-off ${errorText(e)}`)));
  // 📞 whoever sank it by not voting (and is on the list) starts getting called
  yield* startCalls(n, who).pipe(Effect.catch((e) => Effect.logWarning(`📞 calls not started ${errorText(e)}`)));
  return true;
});

// ---------------------------------------------------------------- 📞 calling a ghost
// 30 Nov, the owner: "lionixity just for the love of god can't vote in time. can bot start calling
// her on discord directly, whenever she fails to vote in time? once every 15 minutes until she
// votes". A bot can't ring anyone, so every 15 minutes it fakes a phone call in her DMs: five
// ringing messages 5 s apart (her phone buzzes like a call), a voicemail (a real Discord voice
// message: Klodas telling her game night is waiting), then the question with ✅ / ❌. A new round
// clears the last one's rings and question; the voicemails pile up. It starts when the night is
// called off with her as a ghost and stops when she answers, joins the other two in voice, or at
// midnight. DMs closed: one call per round in #game-night instead (no rings, no voicemail).
//
// Every step of a round is claimed in the database before it's sent (compare-and-set on `step`),
// so a restart or a second copy never sends a step twice; a round whose runner died is picked up
// where it stopped by the next minute.

const CALLS = (day: string, user: string) => `gn:calls:${day}:${user}`;
const CALL_EVERY = 15 * 60;
const RING_GAP = Duration.seconds(5);
/** A round's steps: rings 0-4, the voicemail (5), the question (6). */
const RINGS = 5;
const VOICEMAIL = 5;
const QUESTION = 6;
const STEPS = 7;
/** A round whose last step is older than this has lost its runner (a restart): the minute picks it up. */
const STALE = 20;

/**
 * A call series: `n` rounds started, the next due at `next`; `step` steps of the current round done
 * (claimed at `stepAt`); `ch` the DM (or #game-night once DMs are refused); `rings` and `q` the
 * current round's messages (they go at the next round), `vm` the voicemails (they stay).
 */
type Calls = {
  n: number;
  next: number;
  step?: number;
  stepAt?: number;
  via?: "dm" | "channel";
  ch?: string;
  rings?: string[];
  q?: string;
  /** The last round's question: still there to tap while the phone rings, deleted when the new one comes. */
  oldQ?: string;
  vm?: string[];
  done?: string;
  test?: boolean;
};

/** The ringing: five short messages, so her phone buzzes like a call. */
export const RING_LINES = ["📞 Klodas is calling…", "📞 ring… ring…", "📳 bzzz… bzzz…", "📞 Incoming call: GAME NIGHT", "📞 ring… ring… ring…"];

/** What each round's question says, more desperate as it goes ({others}: the other two, by name). */
export const CALL_LINES = [
  "Game night got called off: you didn't vote in time. {others} are still up for it. Are you in?",
  "It's me again. {others} are waiting. Are you in?",
  "Hello? This is the game night bot. {others} miss you. In or out?",
  "One button. That's all it takes. In or out?",
  "This is getting awkward for both of us. Just tap something.",
  "I will keep calling until midnight. I have nothing else to do.",
  "Still here. Still calling. Please, for the love of god, tap a button.",
];

/** 🎙️ The voicemails, said by Klodas in a clear English voice; more desperate with each round ({name}, {others}). */
export const VOICEMAIL_LINES = [
  "Hi {name}, it's Klodas. Game night is waiting on your vote. Open Discord and tap a button.",
  "{name}, Klodas again. {others} are sitting in voice, staring at the wall. Just tap I'm in.",
  "Hello, this is Klodas from game night. Your vote is very important to us. Please tap a button.",
  "{name}. It's me, the game night bot. I'm not angry. I'm just disappointed. Tap something.",
  "This is your fifth missed call from Klodas. Game night is still waiting, {name}.",
  "{name}, I told {others} you were coming. Please don't make me a liar. Tap I'm in.",
  "Breaking news. Local legend {name} ignores the game night bot for over an hour. More at eleven.",
  "{name}, I've started talking to myself. Please come back. One tap.",
  "It's Klodas. I will keep calling until midnight. I have no other hobbies, {name}.",
  "{name}. Please. One tap. That's all. For the love of god.",
];

const othersOf = Effect.fnUntraced(function* (user: string) {
  const names = (yield* theTrio).filter((p) => p !== user).map(spokenName);
  return names.join(" and ") || "the others";
});
const pick = (pool: ReadonlyArray<string>, round: number) => pool[Math.min(Math.max(round, 1), pool.length) - 1]!;

const callButtons = (day: string) => [
  {
    type: 1,
    components: [
      { type: 2, style: 3, label: "I'm in", emoji: { name: "✅" }, custom_id: `gn:${day}:call:yes` },
      { type: 2, style: 4, label: "Not tonight", emoji: { name: "❌" }, custom_id: `gn:${day}:call:no` },
    ],
  },
];

/** Round `n`'s question ("📞 Call 3 · …"); in #game-night it names her first. */
const callText = Effect.fnUntraced(function* (user: string, n: number, inChannel: boolean) {
  const line = pick(CALL_LINES, n).replace("{others}", yield* othersOf(user));
  return `📞 **Call ${n}** · ${inChannel ? `${mention(user)} ` : ""}${line}\n-# A new call every 15 minutes until you answer, or midnight.`;
});

/** The voicemail's words for round `n`. */
export const voicemailLine = (n: number, name: string, others: string) => pick(VOICEMAIL_LINES, n).replaceAll("{name}", name).replaceAll("{others}", others);

/** A voice message's waveform: up to 256 loudness bytes (0-255) across the clip, base64. */
export function waveformOf(pcm: Int16Array) {
  const buckets = Math.max(1, Math.min(256, Math.floor(pcm.length / 240)));
  const size = Math.max(1, Math.floor(pcm.length / buckets));
  const rms: number[] = [];
  for (let b = 0; b < buckets; b++) {
    let sum = 0;
    for (let i = b * size; i < Math.min(pcm.length, (b + 1) * size); i++) sum += pcm[i]! * pcm[i]!;
    rms.push(Math.sqrt(sum / size));
  }
  const top = Math.max(1, ...rms);
  return Buffer.from(rms.map((r) => Math.round((r / top) * 255))).toString("base64");
}

/** 🎙️ Round `n`'s voicemail in the DM: a voice message, or (no audio, or Discord refuses it) the line as text. */
const sendVoicemail = Effect.fnUntraced(function* (ch: string, user: string, n: number) {
  const discord = yield* Discord;
  const line = voicemailLine(n, spokenName(user), yield* othersOf(user));
  const voices = castPool("en");
  const voice = voices[(n - 1) % voices.length]!;
  const sent = yield* Effect.result(
    Effect.gen(function* () {
      const pcm = yield* (yield* Tts).pcm(line, voice);
      if (pcm.length < PCM_RATE / 4) return yield* new TtsUnavailable({ engine: "edge", detail: "too short" });
      const ogg = yield* encodeOggOpus(pcm, PCM_RATE);
      return yield* discord.createVoiceMessage(ch, ogg, Math.round((pcm.length / PCM_RATE) * 10) / 10, waveformOf(pcm));
    }),
  );
  if (Result.isSuccess(sent)) return sent.success.id;
  yield* Effect.logInfo(`📞 voicemail as text (${errorText(sent.failure)})`);
  return (yield* discord.createMessage(ch, { content: `🎙️ Voicemail from Klodas: “${line}”`, allowed_mentions: { parse: [] } })).id;
});

const appendId = (key: string, field: "rings" | "vm", id: string) =>
  Effect.flatMap(Db, (db) =>
    db
      .update(settings)
      .set({ value: sql`jsonb_set(${settings.value}, ${`{${field}}`}::text[], coalesce(${settings.value}->${field}, '[]'::jsonb) || to_jsonb(${id}::text))` })
      .where(eq(settings.key, key)),
  );

/** One step of round `n`, sent. Gives back the message id, and whether DMs turned out to be closed. */
const sendStep = Effect.fnUntraced(function* (key: string, day: string, user: string, c: Calls, step: number, prefix: string) {
  const discord = yield* Discord;
  const config = yield* AppConfig;
  const n = c.n;
  // #game-night (DMs closed): only the question, naming her
  if (c.via === "channel") {
    if (step !== QUESTION) return null;
    const m = yield* discord.createMessage(config.gameChannelId, { content: yield* callText(user, n, true), components: callButtons(day), allowed_mentions: yield* allowedMentions([user]) });
    yield* Effect.flatMap(Db, (db) => db.update(settings).set({ value: sql`jsonb_set(${settings.value}, '{q}', to_jsonb(${m.id}::text)) - 'oldQ'` }).where(eq(settings.key, key)));
    if (c.oldQ) yield* discord.deleteMessage(config.gameChannelId, c.oldQ).pipe(Effect.catch((e) => Effect.logInfo(`📞 old call delete ${errorText(e)}`)));
    return m.id;
  }
  let ch = c.ch;
  if (!ch) {
    const opened = yield* Effect.result(discord.createDm(user));
    if (Result.isFailure(opened)) return yield* opened.failure;
    ch = opened.success.id;
    yield* Effect.flatMap(Db, (db) => db.update(settings).set({ value: sql`jsonb_set(${settings.value}, '{ch}', to_jsonb(${ch}::text))` }).where(eq(settings.key, key)));
  }
  if (step < RINGS) {
    const m = yield* discord.createMessage(ch, { content: `${step === 0 ? prefix : ""}${RING_LINES[step]!}`, allowed_mentions: { parse: [] } });
    yield* appendId(key, "rings", m.id);
    return m.id;
  }
  if (step === VOICEMAIL) {
    const id = yield* sendVoicemail(ch, user, n);
    yield* appendId(key, "vm", id);
    return id;
  }
  const m = yield* discord.createMessage(ch, { content: yield* callText(user, n, false), components: callButtons(day), allowed_mentions: { parse: [] } });
  yield* Effect.flatMap(Db, (db) => db.update(settings).set({ value: sql`jsonb_set(${settings.value}, '{q}', to_jsonb(${m.id}::text)) - 'oldQ'` }).where(eq(settings.key, key)));
  if (c.oldQ) yield* discord.deleteMessage(ch, c.oldQ).pipe(Effect.catch((e) => Effect.logInfo(`📞 old question delete ${errorText(e)}`)));
  return m.id;
});

/** Claim the next step of the current round (compare-and-set): the step number, or null if it isn't ours. */
const claimStep = Effect.fnUntraced(function* (key: string, c: Calls, t: number) {
  const db = yield* Db;
  const s = c.step ?? 0;
  if (s >= STEPS) return null;
  const r = yield* db
    .update(settings)
    .set({ value: sql`${settings.value} || ${jsonText({ step: s + 1, stepAt: t })}::jsonb` })
    .where(and(eq(settings.key, key), sql`(${settings.value}->>'n')::int = ${c.n}`, sql`coalesce((${settings.value}->>'step')::int, 0) = ${s}`, sql`${settings.value}->>'done' IS NULL`))
    .returning({ key: settings.key });
  return r.length ? s : null;
});

/** Rounds being worked by this copy (so the minute doesn't start a second runner for one). */
const runningRounds = new Set<string>();

/** Work a round's steps until it's done, she answers, or a step isn't ours. */
const runRound = (key: string, day: string, user: string, prefix = "") =>
  Effect.gen(function* () {
    for (;;) {
      const c = (yield* getSetting(key)) as Calls | undefined;
      if (!c || c.done) return;
      const t = yield* currentSec;
      const s = yield* claimStep(key, c, t);
      if (s === null) return;
      const sent = yield* Effect.result(sendStep(key, day, user, c, s, prefix));
      if (Result.isFailure(sent)) {
        const e = sent.failure;
        // DMs closed (Discord refuses): the series moves to #game-night, starting with this round's question
        if (e._tag === "DiscordRejected" && c.via !== "channel") {
          yield* Effect.logInfo(`📞 can't DM ${user} (${e.status}): calling in game night instead`);
          yield* Effect.flatMap(Db, (db) =>
            db.update(settings).set({ value: sql`${settings.value} || ${jsonText({ via: "channel", step: QUESTION })}::jsonb` }).where(eq(settings.key, key)),
          );
          continue;
        }
        yield* Effect.logWarning(`📞 call ${c.n} step ${s} to ${user} not sent ${errorText(e)}`);
      } else {
        // she answered while this step was on its way: a ring (or a question) sent after the answer goes too
        const after = (yield* getSetting(key)) as Calls | undefined;
        if (after?.done && (s < RINGS || s === QUESTION) && sent.success)
          yield* (yield* Discord).deleteMessage(after.via === "channel" ? (yield* AppConfig).gameChannelId : (after.ch ?? ""), sent.success).pipe(Effect.ignore);
      }
      if (s < RINGS - 1) yield* Effect.sleep(RING_GAP);
    }
  }).pipe(
    Effect.ensuring(Effect.sync(() => runningRounds.delete(key))),
    Effect.catchCause((cause) => Effect.logWarning(`📞 round for ${user} stopped ${errorText(Cause.squash(cause))}`)),
  );

/** Start (or pick up) a round's runner in the background, once per copy. */
const workRound = Effect.fnUntraced(function* (key: string, day: string, user: string, prefix = "") {
  if (runningRounds.has(key)) return;
  runningRounds.add(key);
  yield* Effect.forkDetach(runRound(key, day, user, prefix), { startImmediately: true });
});

/** A new round: claimed first (one per 15 minutes, whoever asks), the last round's rings and question deleted, then worked. */
const newRound = Effect.fnUntraced(function* (key: string, day: string, user: string, c: Calls, t: number) {
  const db = yield* Db;
  const fresh: Calls = { ...c, n: c.n + 1, next: t + CALL_EVERY, step: c.via === "channel" ? QUESTION : 0, stepAt: t, rings: [] };
  delete fresh.q;
  if (c.q) fresh.oldQ = c.q;
  const claimed = yield* db
    .update(settings)
    .set({ value: fresh })
    .where(and(eq(settings.key, key), sql`(${settings.value}->>'n')::int = ${c.n}`, sql`${settings.value}->>'done' IS NULL`))
    .returning({ key: settings.key });
  if (!claimed.length) return false;
  const discord = yield* Discord;
  for (const id of c.rings ?? [])
    yield* discord.deleteMessage(c.via === "channel" ? (yield* AppConfig).gameChannelId : (c.ch ?? ""), id).pipe(Effect.catch((e) => Effect.logInfo(`📞 old call delete ${errorText(e)}`)));
  yield* workRound(key, day, user);
  return true;
});

/** Start calling the listed ghosts of a night just called off (today only; once per person and night). */
const startCalls = Effect.fnUntraced(function* (n: Night, who: Record<string, Reason>) {
  const config = yield* AppConfig;
  const w = yield* when;
  if (n.day !== today(w)) return;
  for (const [p, why] of Object.entries(who))
    if (why === "ghost" && config.ghostCalls.includes(p)) {
      const c: Calls = { n: 0, next: w.now };
      if (yield* claimSetting(CALLS(n.day, p), c)) yield* Effect.logInfo(`📞 calling ${p} for ${n.day}`);
    }
});

/** The series ends: the rings go, the question loses its buttons and says why (a tap already did that). */
const endCalls = Effect.fnUntraced(function* (key: string, done: string, said: string | null) {
  const db = yield* Db;
  const config = yield* AppConfig;
  // compare-and-set: only one ending wins (a tap and the minute job at once)
  const r = yield* db
    .update(settings)
    .set({ value: sql`${settings.value} || ${jsonText({ done })}::jsonb` })
    .where(and(eq(settings.key, key), sql`${settings.value}->>'done' IS NULL`))
    .returning({ value: settings.value });
  if (!r.length) return false;
  const c = r[0]!.value as Calls;
  const discord = yield* Discord;
  const ch = c.via === "channel" ? config.gameChannelId : (c.ch ?? "");
  for (const id of c.rings ?? []) yield* discord.deleteMessage(ch, id).pipe(Effect.catch((e) => Effect.logInfo(`📞 ring delete ${errorText(e)}`)));
  const q = c.q ?? c.oldQ;
  if (said !== null && q)
    yield* discord.editMessage(ch, q, { content: said, components: [], allowed_mentions: { parse: [] } }).pipe(Effect.catch((e) => Effect.logInfo(`📞 last call edit ${errorText(e)}`)));
  return true;
});

/** ⏱️ Minute job: rounds that are due, rounds that lost their runner, and series that end (voice with the others, midnight). */
const callGhosts = Effect.gen(function* () {
  const db = yield* Db;
  const presence = yield* Presence;
  const w = yield* when;
  const day = today(w);
  const rows = yield* db.select().from(settings).where(sql`${settings.key} LIKE 'gn:calls:%'`);
  const done: Record<string, string> = {};
  for (const row of rows) {
    const c = row.value as Calls;
    if (c.done) continue;
    const [, , d, user] = row.key.split(":");
    if (!d || !user) continue;
    // it never carries into the next day
    if (d < day) {
      if (yield* endCalls(row.key, "midnight", `📞 ${c.n} missed call${c.n === 1 ? "" : "s"}. Game night is over for today.`)) done[user] = "midnight";
      continue;
    }
    if (d > day) continue;
    // in voice with one of the other two: that's an "I'm in"
    const at = yield* presence.lastKnown(user);
    if (at) {
      const withThem: string[] = [];
      for (const p of yield* theTrio) if (p !== user && (yield* presence.lastKnown(p)) === at) withThem.push(p);
      if (withThem.length) {
        done[user] = `voice: ${yield* answerCall(d, user, true, "voice")}`;
        continue;
      }
    }
    if (w.now >= c.next) {
      if (yield* newRound(row.key, d, user, c, w.now)) done[user] = `call ${c.n + 1}`;
    } else if ((c.step ?? STEPS) < STEPS && w.now - (c.stepAt ?? 0) > STALE && !runningRounds.has(row.key)) {
      // a round left half-done (a restart): on from where it stopped
      yield* workRound(row.key, d, user);
      done[user] = `call ${c.n}, from step ${c.step}`;
    }
  }
  return done;
});

/**
 * Her answer to a call (a tap, or joining the others in voice): "I'm in" puts the night back on if
 * the other two said yes (it reopens at the step she sank), else it's noted and the night stays
 * off; "Not tonight" is noted and the roast stays. The series ends either way (the rest of a round
 * isn't sent). Gives back what her question now says.
 */
const answerCall = Effect.fnUntraced(function* (day: string, user: string, yes: boolean, how: "tap" | "voice" = "tap") {
  const key = CALLS(day, user);
  const c = (yield* getSetting(key)) as Calls | undefined;
  if (!c || c.done) return "📞 This call has ended.";
  const w = yield* when;
  if (day !== today(w)) {
    yield* endCalls(key, "midnight", "📞 Game night is over for today.");
    return "📞 Game night is over for today.";
  }
  // the round stops here, before anything else happens
  const said0 = how === "voice" ? "voice" : yes ? "yes" : "no";
  const r = yes ? yield* lateYes(day, user) : yield* lateNo(day, user);
  const said =
    r.kind === "on"
      ? how === "voice"
        ? "🎧 You joined them in voice: that counts as I'm in. Game night is back on!"
        : "✅ You're in! Game night is back on: see #game-night."
      : r.kind === "off"
        ? `✅ Noted, you're in. But the night stays off: ${r.why}.`
        : r.kind === "no"
          ? "😴 Noted: not tonight. The roast stands."
          : "📞 Game night has already moved on.";
  // a tap edits its own message (the interaction answer); joining voice edits the question here
  yield* endCalls(key, said0, how === "voice" ? said : null);
  return said;
});

/** "I'm in", late: back on if nothing else sank the night. */
const lateYes = Effect.fnUntraced(function* (day: string, user: string) {
  const db = yield* Db;
  const config = yield* AppConfig;
  const w = yield* when;
  const n = yield* nightOf(day);
  if (n.stage !== "off") return { kind: "moved" as const };
  const roast = n.roast as { who?: Record<string, Reason>; stage?: Stage } | null;
  const stage = roast?.stage && OPEN.includes(roast.stage) ? roast.stage : "ask";
  const ps = yield* theTrio;
  const others = ps.filter((p) => p !== user);
  // what else sank it: anyone else on the roast, or a no on the first question
  const ask = yield* votes(day, "ask");
  const sank = roast?.who ?? {};
  const blockers = others.filter((p) => sank[p] || ask[p] === "no");
  if (stage === "ask" || !ask[user]) yield* vote(day, "ask", user, "yes");
  if (blockers.length) {
    yield* refreshCard(day);
    const why = blockers.map((p) => `${spokenName(p)} ${ask[p] === "no" || sank[p] === "no" ? "said no" : sank[p] === "out" ? "bailed" : "didn't answer either"}`).join(", ");
    return { kind: "off" as const, why };
  }
  // back at the step she sank (compare-and-set: only from off)
  const back = yield* db
    .update(gameNights)
    .set({ stage, stage_at: w.now, note: null, paused_until: null, ...(n.roasted_at ? {} : { roast: null, roast_due: null }) })
    .where(and(eq(gameNights.day, day), eq(gameNights.stage, "off")))
    .returning({ day: gameNights.day });
  if (!back.length) return { kind: "moved" as const };
  yield* strikeRoast(day);
  const ctx = yield* Effect.context<Needs>();
  const now: Later = (e) => Effect.ignore(Effect.provideContext(e, ctx));
  if (stage === "game") {
    // she goes with the others' pick
    if (!(yield* closeStep(yield* nightOf(day), [user]))) yield* commitYes(yield* nightOf(day), user);
  } else if (stage === "time") yield* setAnyTime(day, user, true);
  yield* settle(day, user, now);
  yield* refreshCard(day);
  yield* (yield* Discord)
    .createMessage(config.gameChannelId, {
      content: `📞 ${mention(user)} finally answered: in! Game night is back on. ${others.map(mention).join(" ")} ⬆️`,
      allowed_mentions: yield* allowedMentions(others),
    })
    .pipe(Effect.catch((e) => Effect.logInfo(`📞 back-on line ${errorText(e)}`)));
  return { kind: "on" as const };
});

/** "Not tonight", late: noted (her ❌ on the card), the night and the roast stay as they are. */
const lateNo = Effect.fnUntraced(function* (day: string, user: string) {
  const n = yield* nightOf(day);
  if (n.stage !== "off") return { kind: "moved" as const };
  yield* vote(day, "ask", user, "no");
  yield* refreshCard(day);
  return { kind: "no" as const };
});

/**
 * 🧪 The test bot only: one full round to `user` ("[test, ignore]" on its first ring), then the
 * series stops; with `channel`, only round 1's voicemail, posted there (no DM).
 */
const testCall = Effect.fnUntraced(function* (user: string, channel?: string) {
  if (channel) return { voicemail: yield* sendVoicemail(channel, user, 1) };
  const w = yield* when;
  const key = CALLS(`test-${today(w)}`, user);
  yield* Effect.flatMap(Db, (db) => db.delete(settings).where(eq(settings.key, key)));
  yield* putSetting(key, { n: 1, next: w.now + 24 * 3600, step: 0, stepAt: w.now, rings: [] } satisfies Calls);
  yield* Effect.forkDetach(
    Effect.andThen(runRound(key, today(w), user, "[test, ignore] "), Effect.flatMap(Db, (db) => db.update(settings).set({ value: sql`${settings.value} || '{"done":"test"}'::jsonb` }).where(eq(settings.key, key)))),
    { startImmediately: true },
  );
  return { started: key };
});

/**
 * Re-render a card in place (used outside interactions, where we can't reply with an update), and
 * everyone's private copies of it with it. If someone deleted the card by hand, forget it: an "are
 * we playing?" card then gets reposted by the next minute, and later stages simply stop trying to
 * edit it. `mine` is the panel a tap just answered, so its notice survives the sync.
 */
export const refreshCard = Effect.fnUntraced(function* (day: string, mine?: Mine) {
  const config = yield* AppConfig;
  const db = yield* Db;
  const n = yield* (yield* Nights).get(day);
  if (!n) return;
  if (n.message_id) {
    const id = n.message_id;
    yield* (yield* Discord)
      .editMessage(config.gameChannelId, id, yield* renderCard(day))
      .pipe(Effect.catchTag("DiscordNotFound", () => db.update(gameNights).set({ message_id: null }).where(and(eq(gameNights.day, day), eq(gameNights.message_id, id)))));
  }
  yield* syncCopies(day, mine);
});

/** Bring everyone's private copies of a day's card up to date (panels.ts). */
export const syncCopies = Effect.fnUntraced(function* (day: string, mine?: Mine) {
  const ctx = yield* Effect.context<Effect.Services<ReturnType<typeof renderCard>>>();
  yield* (yield* Panels).sync(`gn:${day}`, (user, notice) => renderCard(day, user, notice).pipe(Effect.provideContext(ctx)), mine);
});


/** Slow side effects of a tap (pings, the event): handed to whoever answers the tap, to run after it. */
type Later = (effect: Effect.Effect<unknown, DbError | DiscordError | NightGone, Needs>) => Effect.Effect<void>;
/** The same, as callers of the service see it: the work they're handed has its services already. */
export type Deferred = (effect: Effect.Effect<unknown, DbError | DiscordError | NightGone>) => Effect.Effect<void>;

/**
 * A player clicked something. Slow side effects (events, pings) go through `later` so the
 * interaction can be answered within Discord's 3 seconds.
 */
export const actOn = Effect.fnUntraced(function* (day: string, user: string, action: string, value: string | undefined, later: Later) {
  const db = yield* Db;
  const nights = yield* Nights;
  const w = yield* when;
  const n = yield* nights.get(day);
  if (!n) return say("This poll has vanished 🫥");
  const ps = yield* theTrio;
  if (!ps.includes(user)) return say("This one's for the trio 😅");
  if (OPEN.includes(n.stage) && (yield* nights.isOver(n))) {
    // close in the background; the reply below already shows the closed card
    yield* later(closeCard(day, false));
    yield* advance(day, n.stage, "off", { note: closeNote(n.stage) });
    return say("That poll has closed. Start a new one with **/playtoday** 🎮", true);
  }

  // null: the tap changed something, so the night moves forward if the votes allow it
  const outcome: Outcome | null = yield* Match.value(action).pipe(
    Match.whenOr("yes", "no", "maybe", () =>
      Effect.gen(function* () {
        // an out-of-date panel: say where things stand instead of silently jumping ahead
        if (n.stage !== "ask")
          return say(n.stage === "off" ? "Game night's off 🫡 Changed your mind? Tap 🔄 Reopen on the card." : "Everyone's answered already, we're past that step 🙂", true);
        if (action === "maybe" && finalCall(n)) return say("No more maybes: this is the final call. ✅ In or ✖️ out?", true);
        if (action === "yes") {
          // ✅ a plain yes (a card in the older shape): the old three steps follow, as before
          yield* vote(day, "ask", user, "yes");
          return null;
        }
        // a maybe or a no takes back a start you'd picked
        yield* vote(day, "ask", user, action);
        yield* unvote(day, "time", user);
        yield* setAnyTime(day, user, false);
        return null;
      }),
    ),
    Match.when("pick", () =>
      Effect.gen(function* () {
        // ⚡ the one-tap card: a time (or ⚡ Now, or ✅ any time) is a yes, the game shown, free from then
        if (n.stage === "off") return say("Game night's off 🫡 Changed your mind? Tap 🔄 Reopen on the card.", true);
        if (n.stage === "set") return say(`The time's already set: **${timeLabel(w, n.start_at!, day)}** ⏰`, true);
        if (value === "any") {
          yield* commitYes(n, user);
          yield* unvote(day, "time", user);
          yield* setAnyTime(day, user, true);
          return null;
        }
        const t = value === "now" ? w.now : Number(value);
        if (!Number.isFinite(t)) return ok;
        if (value !== "now" && t < w.now + 60) return say(`**${clock(w, t)}** has already passed ⏰ Tap ⚡ Now or a later time.`, true);
        const until = (yield* votes(day, "until"))[user];
        if (until && Number(until) - t < MIN_TOGETHER) return say(`You have to leave by **${timeLabel(w, Number(until), day)}**: that start leaves you under an hour.`, true);
        yield* commitYes(n, user);
        yield* setAnyTime(day, user, false);
        yield* vote(day, "time", user, String(t));
        // ⚡ Now is ready now too: a later start can still begin early with everyone ready
        if (value === "now") yield* vote(day, "ready", user, "yes");
        return null;
      }),
    ),
    Match.when("diffgame", () =>
      Effect.gen(function* () {
        // 🎮 the game in question: the card shows the games, and the game step's rule settles it
        if (n.stage !== "ask" && n.stage !== "game") return say(n.game ? `The game's already picked: **${n.game}** 🎮` : "Game night's off 🫡", true);
        yield* putSetting(GAME_ROW(day), true);
        return say("🎮 Pick the game. Most votes wins.", true);
      }),
    ),
    Match.when("game", () =>
      Effect.gen(function* () {
        if (n.stage !== "game" && n.stage !== "ask") return say(n.stage === "off" ? "Game night's off 🫡" : n.game ? `The game's already picked: **${n.game}** 🎮` : "We're not picking games yet 🙂", true);
        if (!value) return ok;
        // on the one-tap card a game is a yes too (your start stays as it was, or any time)
        if (n.stage === "ask") {
          if ((yield* votes(day, "ask"))[user] !== "yes") yield* vote(day, "ask", user, "yes");
          if (!(yield* votes(day, "time"))[user]) yield* setAnyTime(day, user, true);
        }
        yield* vote(day, "game", user, value);
        return null;
      }),
    ),
    Match.when("suggest", () =>
      Effect.gen(function* () {
        if (n.stage !== "game") return say("Game picking is already over for today.", true);
        const name = yield* (yield* Games).add(value ?? "", user);
        if (!name) return say("Give the game a name 🙃");
        yield* vote(day, "game", user, name);
        return null;
      }),
    ),
    Match.whenOr("time", "custom", "soon", () =>
      Effect.gen(function* () {
        // ⌨️ "Other time" on the one-tap card: a yes, the game shown, free from the time typed
        if (n.stage === "ask" || n.stage === "game") {
          const t = action === "custom" ? parseTimeFor(w, value ?? "", day) : action === "soon" ? quickPick(w, Number(value)) : Number(value);
          if (typeof t === "string") return say(t);
          if (!Number.isFinite(t)) return ok;
          if (action === "custom" && t < w.now + 60) return say(`**${clock(w, t)}** has already passed ⏰ Tap ⚡ Now or a later time.`, true);
          yield* commitYes(n, user);
          yield* setAnyTime(day, user, false);
          yield* vote(day, "time", user, String(t));
          return null;
        }
        if (n.stage !== "time")
          return say(n.stage === "set" ? `The time's already set: **${timeLabel(w, n.start_at!, day)}** ⏰` : n.stage === "off" ? "Game night's off 🫡" : "We're not picking times yet 🙂", true);
        // ⚡ the quick row is today's only; a quick pick is worked out now and stored like any other
        if (action === "soon" && day !== today(w)) return say("⚡ The quick picks are for tonight's card. Pick a time below 🙂", true);
        const t =
          action === "custom" ? parseTimeFor(w, value ?? "", day) : action === "soon" ? (QUICK.includes(Number(value)) ? quickPick(w, Number(value)) : NaN) : Number(value);
        if (typeof t === "string") return say(t);
        if (!Number.isFinite(t)) return ok;
        const v = yield* votes(day, "time");
        const mine = v[user];
        // clicking your current pick again takes it back (also once it has passed)
        if (action === "time" && mine === String(t)) {
          yield* unvote(day, "time", user);
          return null;
        }
        // someone's pick that has passed can still be joined (it means "from now on"), as can ⚡ Now
        const joining = action === "time" && Object.values(v).includes(String(t));
        if (action !== "soon" && !joining) {
          if (!onNightDay(w, day, t)) return say("That time isn't on this game night's day 🤔", true);
          if (t < w.now + 60) return say(`**${clock(w, t)}** has already passed ⏰ Pick a later time.`, true);
        }
        const until = (yield* votes(day, "until"))[user];
        if (until && Number(until) - t < MIN_TOGETHER) {
          return say(
            `You said you have to leave by **${timeLabel(w, Number(until), day)}**, so starting at **${timeLabel(w, t, day)}** leaves you under an hour. Change your 🏁 leave-by first if that's moved.`,
          );
        }
        yield* vote(day, "time", user, String(t));
        yield* setAnyTime(day, user, false);
        return null;
      }),
    ),
    Match.when("until", () =>
      Effect.gen(function* () {
        // 🏁 optional "I have to leave by…"; an empty form clears it
        if (n.stage !== "time") return say("Time picking is already over for this night.", true);
        if (!(value ?? "").trim()) {
          yield* unvote(day, "until", user);
          return null;
        }
        const t = parseTimeFor(w, value ?? "", day);
        if (typeof t === "string") return say(t);
        if (!onNightDay(w, day, t)) return say("That time isn't on this game night's day 🤔");
        if (t < w.now + MIN_TOGETHER) return say(`Leaving by **${clock(w, t)}** doesn't leave time to play 😅 Pick a later time, or tap 🚪 I'm out.`);
        const start = (yield* votes(day, "time"))[user];
        if (start && t - Number(start) < MIN_TOGETHER) {
          return say(
            `Your start is **${timeLabel(w, Number(start), day)}**, so a leave-by of **${timeLabel(w, t, day)}** is under an hour of play. Pick an earlier start first, or a later leave-by.`,
          );
        }
        yield* vote(day, "until", user, String(t));
        return null;
      }),
    ),
    Match.when("out", () =>
      Effect.gen(function* () {
        if (n.stage === "set" && (n.start_at ?? 0) < w.now - 4 * 3600) return say("That game night is already history 🕰️");
        if (n.stage === "off" || n.stage === "ask") return ok;
        // all of us or none of us: a bail calls it off for everyone, even after the start
        if (yield* callNightOff(n, { [user]: "out" })) yield* later(afterBail(n));
        return ok;
      }),
    ),
    Match.when("late", () =>
      Effect.gen(function* () {
        // ⏰ "I'll be late by…" on the locked-in card
        if (n.stage !== "set") return say(n.stage === "off" ? "Game night's off, no need to hurry 🫡" : "Nothing's locked in yet, so you can't be late 😄 Pick a later time instead.");
        const mins = Number(value);
        if (![5, 15, 30, 60].includes(mins)) return ok;
        return yield* runningLate(n, user, mins, later);
      }),
    ),
    Match.when("readynow", () =>
      Effect.gen(function* () {
        // ⚡ on a locked-in night: all three ready and it starts now (a tap counts for READY_FOR)
        if (n.stage !== "set") return say(n.stage === "off" ? "Game night's off 🫡" : "Nothing's locked in yet: tap ⚡ Now on the card instead 🙂", true);
        if (n.reminded || n.start_at! <= w.now) return say("It's already on 🎮", true);
        if (day !== today(w)) return say(`That night is on ${weekdayOf(day)} 🙂`, true);
        if ((yield* readyTaps(day)).includes(user)) {
          yield* unvote(day, "ready", user);
          return say("✅ Taken back: you're not marked ready any more.", true);
        }
        yield* vote(day, "ready", user, "yes");
        // read again after our own tap, so two last taps at once can't both miss the third
        const ready = yield* readyNow(day);
        const waiting = ps.filter((p) => !ready.includes(p));
        if (!waiting.length) {
          yield* later(claimStart(n, undefined, w.now, "voice", undefined, [user]));
          return say("⚡ Everyone's ready: starting now!", true);
        }
        return say(`⚡ You're ready. When ${waiting.map(mention).join(" & ")} ${waiting.length > 1 ? "tap" : "taps"} it too, we start now (your tap counts for 30 min).`, true);
      }),
    ),
    Match.when("hangout", () =>
      Effect.gen(function* () {
        yield* hangOut(day);
        return say("🛋️ Just hanging out, then. The card is back where it was, and I won't start it again just because you're here today.", false);
      }),
    ),
    Match.when("switch", () =>
      Effect.gen(function* () {
        if (n.stage !== "set" || !value) return say("Nothing to switch 🙂", true);
        const switched = yield* switchGame(n, value).pipe(Effect.as(true), Effect.catchTag("RoomStillCreating", () => Effect.succeed(false)));
        if (!switched) return say("😵 The room is still being made. Try again in a moment.", true);
        return say(`🔁 Switched to **${value}**.`, false);
      }),
    ),
    Match.whenOr("coming", "comingat", () =>
      Effect.gen(function* () {
        // "coming?" is for the one who was asked: anyone else's tap changes nothing.
        // coming:<min>:<who> (0 = on my way), or comingat:<who> with "HH:MM|<who>" from its form
        const [m, to] = action === "comingat" ? ["", (value ?? "").split("|")[1]] : (value ?? "0").split(":");
        const asked = yield* askedOn(day, to);
        if (asked && asked !== user) return say(`That one's for ${mention(asked)} 🙂`);
        // a full yes with a time, exactly as if picked on the card: now, now + N, or the time typed
        let t: number;
        if (action === "comingat") {
          const typed = parseTimeFor(w, (value ?? "").split("|")[0], day);
          if (typeof typed === "string") return say(typed);
          if (typed < w.now + 60) return say(`**${clock(w, typed)}** has already passed ⏰ Tap 🏃 On my way, or a later time.`);
          t = typed;
        } else t = w.now + Number(m || 0) * 60;
        if (!(yield* claimSetting(ANSWERED(day, user), { what: action === "comingat" ? `at:${t}` : `coming:${m}` }))) return { ...say("You've already answered that one 🙂"), clear: true };
        const open = OPEN.includes(n.stage);
        if (open) {
          yield* commitYes(n, user);
          yield* setAnyTime(day, user, false);
          yield* vote(day, "time", user, String(t));
          if (t <= w.now) yield* vote(day, "ready", user, "yes");
        } else if ((yield* votes(day, "ask"))[user] !== "yes") yield* vote(day, "ask", user, "yes");
        const config = yield* AppConfig;
        const at = timeLabel(w, t, day);
        yield* (yield* Discord).createMessage(config.gameChannelId, {
          content: t <= w.now ? `🏃 ${mention(user)} is on the way.` : `⏰ ${mention(user)}: there by ${at}.`,
          flags: SILENT,
          allowed_mentions: { parse: [] },
        });
        if (open) yield* later(refreshCard(day));
        // a private answer on any stage (never the card: the message isn't a card); the night settles as from the card
        return { notice: t <= w.now ? "🏃 Told them you're on the way." : `⏰ Told them: there by ${at}.`, update: false, clear: true, settle: open };
      }),
    ),
    Match.when("nottonight", () =>
      Effect.gen(function* () {
        const asked = yield* askedOn(day, value || undefined);
        if (asked && asked !== user) return say(`That one's for ${mention(asked)} 🙂`);
        if (!(yield* claimSetting(ANSWERED(day, user), { what: "nottonight" }))) return { ...say("You've already answered that one 🙂"), clear: true };
        // a no without the roast: the two play, and nobody chases you tonight
        yield* vote(day, "ask", user, "no");
        const said = ((yield* getSetting(NOT_TONIGHT(day))) as string[] | undefined) ?? [];
        if (!said.includes(user)) yield* putSetting(NOT_TONIGHT(day), [...said, user]);
        const config = yield* AppConfig;
        const line = yield* (yield* Discord).createMessage(config.gameChannelId, { content: `😴 ${mention(user)} is out tonight.`, flags: SILENT, allowed_mentions: { parse: [] } });
        const lines = ((yield* getSetting(NOT_TONIGHT_LINES(day))) as Record<string, string> | undefined) ?? {};
        yield* putSetting(NOT_TONIGHT_LINES(day), { ...lines, [user]: line.id });
        // the question is closed: the night is off, without a roast (a hold ends with it; nothing at midnight)
        if (OPEN.includes(n.stage)) yield* callNightOff(n, {}, `😴 ${mention(user)} is out tonight.`);
        // the card says it too ("😴 not tonight"); after the answer, so the tap stays quick
        yield* later(refreshCard(day));
        return { notice: "😴 Got it. Have a good night.", update: false, clear: true };
      }),
    ),
    Match.when("reopen", () =>
      Effect.gen(function* () {
        // changed your mind after a cancel? Start that day's poll over (same card, fresh votes)
        if (n.stage !== "off") return ok;
        if (day < today(w)) return say("That day is over 🕰️ Start a new one with **/playtoday**.");
        const r = yield* db
          .update(gameNights)
          .set({
            stage: "ask",
            stage_at: w.now,
            game: null,
            start_at: null,
            event_id: null,
            event_end: null,
            reminded: false,
            note: null,
            conflict: null,
            renudged: null,
            warned: null,
            started_by: user,
            maybes: 0,
            paused_until: null,
            // a roast still waiting for the morning is dropped: they made up
            roast: null,
            roast_due: null,
            roasted_at: null,
            planned_start: null,
          })
          .where(and(eq(gameNights.day, day), eq(gameNights.stage, "off")))
          .returning({ day: gameNights.day });
        if (!r.length) return ok; // someone else reopened it a moment ago
        yield* db.transaction((tx) => clearDay(tx, day));
        yield* vote(day, "ask", user, "yes");
        const tonight = day === today(w) ? "tonight" : `on ${weekdayOf(day)}`;
        yield* later(nudge(day, ps.filter((p) => p !== user), `🔄 ${mention(user)} reopened game night. Are you in ${tonight}? ⬆️`, true));
        return null;
      }),
    ),
    Match.orElse(() => Effect.succeed(say("That button is from an older version of me. Try **/playtoday** 🤖"))),
  );
  if (outcome && !outcome.settle) return outcome;
  const before = n.stage;
  yield* settle(day, user, later);
  const after = yield* nightOf(day);
  const notice = outcome?.notice ?? (yield* whatHappened(n, after, user, action, value));
  return outcome ? outcome : { update: true, ...(notice ? { notice } : {}) };
});

/**
 * One private line about what a tap did, when the card alone doesn't say it: ⚡ Now that locked a
 * later start, or the answer that closed a vote somebody had said no to.
 */
const whatHappened = Effect.fnUntraced(function* (before: Night, after: Night, user: string, action: string, value: string | undefined) {
  const w = yield* when;
  const ps = yield* theTrio;
  if (after.stage === "set" && before.stage !== "set" && action === "pick" && value === "now" && after.start_at! > w.now + 60) {
    const v = yield* votes(after.day, "time");
    const last = ps.filter((p) => p !== user && Number(v[p]) === after.start_at);
    const who = last.length ? `${last.map(spokenName).join(" and ")} can from ${timeLabel(w, after.start_at!, after.day)}` : `the start is ${timeLabel(w, after.start_at!, after.day)}`;
    return `⚡ You're ready now, but ${who}, so it's on at ${timeLabel(w, after.start_at!, after.day)}. Everyone in voice sooner and it starts on the spot.`;
  }
  if (after.stage === "off" && before.stage !== "off") {
    const ask = yield* votes(after.day, "ask");
    const noes = ps.filter((p) => p !== user && ask[p] === "no");
    if (!noes.length || ask[user] === "no") return undefined;
    const mine = (yield* votes(after.day, "time"))[user];
    const in_ = mine ? `in for ${timeLabel(w, Number(mine), after.day)}` : "in";
    return `You were ${in_}, but ${noes.map(spokenName).join(" and ")} said no, so tonight's off.`;
  }
  return undefined;
});

/**
 * ⏰ Running late. Before the start we wait for everyone (all together or not at all), so the start
 * moves to whoever arrives last: the planned start plus the biggest delay. Tapping your delay again
 * takes it back (and the start moves back). Once the night has started it's an ETA on your slip.
 */
const runningLate = Effect.fnUntraced(function* (n: Night, user: string, mins: number, later: Later) {
  const db = yield* Db;
  const attendances = yield* Attendances;
  const w = yield* when;
  const t = w.now;
  if (n.start_at! < t - 3 * 3600) return say("That game night is already history 🕰️");
  if (n.reminded) {
    const said = yield* attendances.declare(n.day, user, mins);
    yield* later(refreshCard(n.day)); // "🏃 @a ~17:08" on the card
    return say(said);
  }
  const planned = n.planned_start ?? n.start_at!;
  const eta = planned + mins * 60;
  const mine = (yield* attendances.etas(n.day))[user];
  const undo = mine === eta;
  yield* attendances.expect(n.day, user, undo ? null : eta);
  // one statement over every ETA on record, so two taps at once can't leave the start too early;
  // and never in the past (taking it back after the planned time means: start now)
  const latest = sql`(SELECT MAX(${nightAttendance.eta}) FROM ${nightAttendance} WHERE ${nightAttendance.day} = ${n.day} AND ${nightAttendance.state} = 'eta')`;
  const moved = yield* db
    .update(gameNights)
    .set({ start_at: sql`GREATEST(${planned}::bigint, COALESCE(${latest}, 0), ${t + 60}::bigint)`, planned_start: planned })
    .where(and(eq(gameNights.day, n.day), eq(gameNights.stage, "set"), eq(gameNights.reminded, false)))
    .returning({ start: gameNights.start_at });
  if (!moved.length) return say(yield* attendances.declare(n.day, user, mins)); // it started a moment ago
  const start = moved[0].start!;
  const at = (x: number) => timeLabel(w, x, n.day);
  if (start !== n.start_at) yield* later(startMoved(n, start, user, undo ? null : mins));
  if (undo) return say(`✅ Taken back: you'll be on time.${start !== n.start_at ? ` Start's back to **${at(start)}**.` : ""}`, true);
  return say(
    start !== n.start_at
      ? `⏰ Got it. We wait for you: the start moved to **${at(start)}** and the others know.`
      : `⏰ Got it, you'll be there at **${at(eta)}**. The start stays at **${at(start)}** (someone's even later).`,
    true,
  );
});

const isoAt = (sec: number) => DateTime.formatIso(DateTime.makeUnsafe(sec * 1000));

/** The start moved because someone's late (or isn't any more): the event follows, the others hear. */
const startMoved = Effect.fnUntraced(function* (n: Night, start: number, user: string, mins: number | null) {
  const config = yield* AppConfig;
  const db = yield* Db;
  const discord = yield* Discord;
  const alerts = yield* Alerts;
  const w = yield* when;
  const at = (x: number) => timeLabel(w, x, n.day);
  if (n.event_id && n.event_end) {
    // (no end: the event's already over, nothing to move)
    const evStart = Math.max(start, w.now + 60);
    const evEnd = Math.max(n.event_end, evStart + 15 * 60);
    yield* discord
      .editEvent(n.event_id, { scheduled_start_time: isoAt(evStart), scheduled_end_time: isoAt(evEnd) })
      .pipe(Effect.catch((e) => alerts.failed("moving the Discord event", e, n.day)));
    yield* db.update(gameNights).set({ event_end: evEnd }).where(eq(gameNights.day, n.day));
  }
  // a leave-by that now leaves under an hour together is worth a heads-up
  const ps = yield* theTrio;
  const until = yield* votes(n.day, "until");
  const end = Object.values(until).length ? Math.min(...Object.values(until).map(Number)) : null;
  const leavers = end === null ? [] : ps.filter((p) => Number(until[p]) === end);
  const tight =
    end !== null && end - start < MIN_TOGETHER
      ? `\n-# ⚠️ That leaves ${Math.max(0, Math.round((end - start) / 60))} min before ${leavers.map(mention).join(" & ")} ${leavers.length > 1 ? "have" : "has"} to leave (${at(end)}).`
      : "";
  const others = ps.filter((p) => p !== user);
  const content =
    mins === null
      ? `✅ ${mention(user)} will be on time after all: we start at **${at(start)}** ${ts(start, "R")}${tight}`
      : `⏰ ${mention(user)} is running ${mins === 60 ? "an hour" : `${mins} min`} late, so we start at **${at(start)}** ${ts(start, "R")} instead of ${at(n.start_at!)}${tight}`;
  yield* discord.createMessage(config.gameChannelId, {
    content,
    allowed_mentions: yield* allowedMentions(others),
    message_reference: n.message_id ? { message_id: n.message_id, fail_if_not_exists: false } : undefined,
  });
  // an early-bird card in the Lobby shows the new start
  yield* (yield* Spontaneous).nightChanged(n.day).pipe(Effect.catch((e) => Effect.logInfo(`early-bird card after a moved start ${errorText(e)}`)));
});

/** Moves the night forward if the votes allow it. */
const settle = (day: string, actor: string, later: Later) => Effect.uninterruptible(settleOnce(day, actor, later)); // a stage's claim → what it hands on (§15)
const settleOnce = Effect.fnUntraced(function* (day: string, actor: string, later: Later) {
  // one tap can answer every step: each step whose answers are already in goes by on its own
  for (let i = 0; i < 3; i++) {
    const before = (yield* nightOf(day)).stage;
    yield* settleStep(day, actor, later);
    const after = (yield* nightOf(day)).stage;
    if (after === before || after === "set" || after === "off") return;
  }
});
const settleStep = Effect.fnUntraced(function* (day: string, actor: string, later: Later) {
  const db = yield* Db;
  const n = yield* nightOf(day);
  const ps = yield* theTrio;

  if (n.stage === "ask") {
    const v = yield* votes(day, "ask");
    if (ps.every((p) => v[p] === "yes") && (yield* advance(day, "ask", "game"))) {
      // only ask what nobody has answered yet
      const g = yield* votes(day, "game");
      if (!ps.every((p) => g[p])) yield* later(nudge(day, ps, "✅ Everyone's in! What are we playing? ⬆️"));
    } else if (ps.every((p) => v[p]) && ps.some((p) => v[p] === "no")) {
      // everyone answered and somebody said no (a maybe can't save it): the votes come out, and so do the roasts
      const who = Object.fromEntries(ps.filter((p) => v[p] === "no").map((p) => [p, "no" as Reason]));
      if (yield* callNightOff(n, who)) yield* later(postRoastOf(day));
    } else if (ps.every((p) => v[p]) && !n.paused_until && n.maybes < HOLDS.length) {
      yield* hold(n, ps.filter((p) => v[p] === "maybe"), later);
    }
    return;
  }

  if (n.stage === "game") {
    // nothing is decided until everyone's voted (or the deadline calls it off)
    const v = yield* votes(day, "game");
    if (!ps.every((p) => v[p])) return;
    const counts = tally(ps, v);
    const top = Math.max(...counts.values());
    const tied = [...counts].filter(([, c]) => c === top).map(([g]) => g);
    if (tied.length === 1) {
      const winner = tied[0];
      if (yield* advance(day, "game", "time", { game: winner })) {
        const tv = yield* votes(day, "time");
        const any = yield* anyTime(day);
        if (!ps.every((p) => tv[p] || any.includes(p)))
          yield* later(nudge(day, ps, `🗳️ Everyone's voted: ${yield* (yield* Games).emojiFor(winner)} **${winner}** it is! When can you start? ⬆️`));
      }
    } else {
      // a split: the picks are revealed (everyone's voted) and it stays open for a re-vote; one
      // ping per night about it
      const claimed = yield* db
        .update(gameNights)
        .set({ renudged: "split" })
        .where(and(eq(gameNights.day, day), eq(gameNights.stage, "game"), or(isNull(gameNights.renudged), ne(gameNights.renudged, "split"))))
        .returning({ day: gameNights.day });
      if (claimed.length) yield* later(nudge(day, ps, "🔁 Split vote! Everyone picked something different. Talk it out and re-vote until two of you agree ⬆️"));
    }
    return;
  }

  if (n.stage === "time") {
    // picks that have all passed (everyone on ⚡ Now, say) mean: start now
    const t = (yield* when).now;
    // ✅ "any time" goes with whatever the others pick (all of them on any time: it starts when they show up, or ⚡ Now)
    const any = yield* anyTime(day);
    const pickers = ps.filter((p) => !any.includes(p));
    if (!pickers.length) return;
    const f = fit(pickers, yield* votes(day, "time"), yield* votes(day, "until"), t);
    if (!f.ready) return;
    if (f.conflict) {
      // ping the people involved once per distinct clash (not on every click)
      const key = `${f.conflict.leaver}@${f.conflict.leaveBy}/${f.conflict.lateFrom}`;
      const claimed = yield* db
        .update(gameNights)
        .set({ conflict: key })
        .where(and(eq(gameNights.day, day), or(isNull(gameNights.conflict), ne(gameNights.conflict, key))))
        .returning({ day: gameNights.day });
      const who = [...new Set([f.conflict.leaver, ...f.conflict.late])].filter((p) => p !== actor);
      if (claimed.length && who.length) {
        yield* later(nudge(day, who, "⚠️ The times don't fit together yet. Take a look ⬆️"));
      }
      return;
    }
    if (yield* advance(day, "time", "set", { start_at: f.start! })) yield* later(f.start! <= t ? startNow(day, actor) : lockIn(day, actor));
  }
});

// ---------------------------------------------------------------- 🤔 maybe

/** Everyone's answered, nobody said no, but someone isn't sure: put the answer on hold (once per round). */
const hold = Effect.fnUntraced(function* (n: Night, unsure: ReadonlyArray<string>, later: Later) {
  const db = yield* Db;
  const w = yield* when;
  const until = awakeTime(w, w.now + HOLDS[n.maybes]);
  const claimed = yield* db
    .update(gameNights)
    .set({ maybes: n.maybes + 1, paused_until: until })
    .where(and(eq(gameNights.day, n.day), eq(gameNights.stage, "ask"), isNull(gameNights.paused_until), eq(gameNights.maybes, n.maybes)))
    .returning({ day: gameNights.day });
  if (!claimed.length) return;
  // one line, led by whoever isn't sure; nobody is pinged (the unsure get their ping when it's up)
  yield* later(
    nudge(n.day, [], `🤔 ${unsure.map(mention).join(" & ")} ${unsure.length > 1 ? "aren't" : "isn't"} sure yet, so tonight is on hold until ${stamp(w, until)} (${ts(until, "R")}). Then I'll ask again ⬆️`),
  );
});

/** The night is set: create a Discord event and ping everyone once. */
const lockIn = (day: string, actor?: string) => Effect.uninterruptible(lockInOnce(day, actor)); // the event → its id → the ping (§15)
const lockInOnce = Effect.fnUntraced(function* (day: string, actor?: string) {
  const config = yield* AppConfig;
  const discord = yield* Discord;
  const games = yield* Games;
  const n = yield* nightOf(day);
  const ps = yield* theTrio;
  yield* clearNudge(n);
  yield* createEvent(n);
  const isToday = day === today(yield* when);
  // not whoever's tap locked it, nor anyone already sitting in voice (they're there)
  const here = yield* inVoiceNow();
  const ping = ps.filter((p) => p !== actor && !here.includes(p));
  const group = ((yield* getSetting(WITH_GROUP(day))) as string[] | undefined) ?? [];
  const groupLine = group.length ? `\n-# ${names(group)} didn't pick, so ${group.length > 1 ? "they go" : "goes"} with the group. Late? The 🏃 buttons on the card move the start.` : "";
  yield* discord.createMessage(config.gameChannelId, {
    content: `🎉 ${ping.length ? `${ping.map(mention).join(" ")} ` : ""}it's on! ${yield* games.emojiFor(n.game!)} **${n.game}** ${isToday ? "at" : "on"} ${ts(n.start_at!, isToday ? "t" : "f")} (${ts(n.start_at!, "R")})${groupLine}`,
    allowed_mentions: ping.length ? yield* allowedMentions(ping) : { parse: [] },
    ...(ping.length ? {} : { flags: SILENT }),
    message_reference: n.message_id ? { message_id: n.message_id, fail_if_not_exists: false } : undefined,
  });
});

/**
 * ⚡ Locked in with a start that is now (everyone on Now, or picks that have all passed): no "it's
 * on" ping, the night just starts: the event, then the usual start, pinging only who isn't in voice.
 */
const startNow = (day: string, actor?: string) => Effect.uninterruptible(startNowOnce(day, actor)); // the event → the start's own claim (§15)
const startNowOnce = Effect.fnUntraced(function* (day: string, actor?: string) {
  yield* clearNudge(yield* nightOf(day));
  yield* createEvent(yield* nightOf(day));
  yield* claimStart(yield* nightOf(day), undefined, undefined, "voice", undefined, actor ? [actor] : []);
});

/** The night's Discord event; a failure is reported and the night goes on without one. */
const createEvent = Effect.fnUntraced(function* (n: Night) {
  const db = yield* Db;
  const discord = yield* Discord;
  const games = yield* Games;
  const alerts = yield* Alerts;
  const day = n.day;
  yield* Effect.gen(function* () {
    const start = n.start_at! * 1000;
    const until = Object.values(yield* votes(day, "until")).map(Number);
    const end = until.length ? Math.min(...until) * 1000 : start + 3 * 3600e3;
    const evStart = Math.max(start, (yield* Clock.currentTimeMillis) + 60e3);
    const evEnd = Math.max(end, evStart + 15 * 60e3);
    const ev = yield* discord.createEvent({
      name: `${yield* games.emojiFor(n.game!)} ${n.game}`,
      description: `Terrible Trio game night: ${n.game}. Planned by Klodas Vandamas.`,
      privacy_level: 2,
      entity_type: 3,
      entity_metadata: { location: "Terrible Trio 🔊" },
      scheduled_start_time: DateTime.formatIso(DateTime.makeUnsafe(evStart)),
      scheduled_end_time: DateTime.formatIso(DateTime.makeUnsafe(evEnd)),
    });
    yield* db.update(gameNights).set({ event_id: ev.id, event_end: Math.floor(evEnd / 1000) }).where(eq(gameNights.day, day));
    yield* refreshCard(day);
  }).pipe(Effect.catch((e) => alerts.failed("creating the Discord event", e, day))); // the night still happens; the card just has no event link
});

// ---------------------------------------------------------------- 🔥 bails and roasts

/**
 * Someone bailed: ends the night's Discord event (deleted if it hadn't started, marked ended if it
 * had), retires everyone's late slips, and posts the roast.
 */
const afterBail = Effect.fnUntraced(function* (n: Night) {
  const discord = yield* Discord;
  if (n.event_id) {
    const live = n.reminded || (n.start_at ?? Infinity) <= (yield* currentSec);
    yield* (live ? Effect.asVoid(discord.editEvent(n.event_id, { status: 3 })) : discord.deleteEvent(n.event_id)).pipe(Effect.ignore);
  }
  const alerts = yield* Alerts;
  yield* (yield* Attendances).retireSlips(n.day).pipe(Effect.catch((e) => alerts.failed("tidying the late slips", e, n.day)));
  yield* postRoastOf(n.day);
});

/** A late slip's 😴: same as 🚪, the whole night is off. */
export const bailOn = Effect.fnUntraced(function* (day: string, user: string) {
  const n = yield* (yield* Nights).get(day);
  if (n?.stage !== "set") return false;
  if (!(yield* callNightOff(n, { [user]: "out" }))) return false;
  yield* refreshCard(day);
  yield* afterBail(n);
  return true;
});

/** Post a night's roast if it's due (exactly once: claimed in the database first). */
export const postRoastOf = (day: string) =>
  // claim → post is never cut short (architecture §15); a failed post gives the claim back
  Effect.uninterruptible(
    Effect.gen(function* () {
      const config = yield* AppConfig;
      const db = yield* Db;
      const w = yield* when;
      const claimed = yield* db
        .update(gameNights)
        .set({ roasted_at: w.now })
        .where(and(eq(gameNights.day, day), eq(gameNights.stage, "off"), sql`${gameNights.roast} IS NOT NULL`, isNull(gameNights.roasted_at), lte(gameNights.roast_due, w.now)))
        .returning();
      const n = claimed[0];
      if (!n?.roast) return false;
      const roast = n.roast;
      const ps = yield* theTrio;
      const culprits = Object.keys(roast.who);
      const isToday = n.day === today(w);
      const whose = isToday ? "tonight's" : `${weekdayOf(n.day)}'s`;
      yield* Effect.gen(function* () {
        const what =
          roast.stage === "set" && n.game ? `${yield* (yield* Games).emojiFor(n.game)} ${n.game} ${isToday ? "tonight" : `on ${weekdayOf(n.day)}`}` : `${whose} game night`;
        const head =
          culprits.length >= ps.length && ps.every((p) => roast.who[p])
            ? `🔥 **Nobody's in, so ${what} is off**`
            : `🔥 **${what[0].toUpperCase()}${what.slice(1)} is off** · ${blame(roast.who)}`;
        const content = `${head}\n> ${yield* (yield* Roasts).next(culprits)}`;
        const m = yield* (yield* Discord).createMessage(config.gameChannelId, {
          content,
          // everyone hears it's off; the culprits are named in it
          allowed_mentions: yield* allowedMentions(ps),
          message_reference: n.message_id ? { message_id: n.message_id, fail_if_not_exists: false } : undefined,
        });
        yield* putSetting(ROAST_MSG(day), { id: m.id, content });
      }).pipe(Effect.tapError(() => db.update(gameNights).set({ roasted_at: null }).where(eq(gameNights.day, day)))); // the next minute retries
      return true;
    }),
  );

/** Every minute: roasts that were held for the morning. */
export const dueRoastsNow = Effect.gen(function* () {
  const db = yield* Db;
  const now = yield* currentSec;
  const due = yield* db
    .select({ day: gameNights.day })
    .from(gameNights)
    .where(and(eq(gameNights.stage, "off"), sql`${gameNights.roast} IS NOT NULL`, isNull(gameNights.roasted_at), lte(gameNights.roast_due, now)));
  const posted: string[] = [];
  for (const { day } of due) if (yield* postRoastOf(day)) posted.push(day);
  return posted;
});

/** A hold is up: the maybes are cleared and those players asked again, with an hour to answer. */
const resumeNight = (n: Night) => Effect.uninterruptible(resumeOnce(n)); // the claim → the card → the ping (§15)
const resumeOnce = Effect.fnUntraced(function* (n: Night) {
  const db = yield* Db;
  const ps = yield* theTrio;
  const now = yield* currentSec;
  const unsure = yield* db.transaction((tx) =>
    Effect.gen(function* () {
      const claimed = yield* tx
        .update(gameNights)
        .set({ paused_until: null, stage_at: now, warned: null, renudged: null })
        .where(and(eq(gameNights.day, n.day), eq(gameNights.stage, "ask"), eq(gameNights.paused_until, n.paused_until!)))
        .returning({ day: gameNights.day });
      if (!claimed.length) return null;
      const gone = yield* tx
        .delete(gameNightVotes)
        .where(and(eq(gameNightVotes.day, n.day), eq(gameNightVotes.stage, "ask"), eq(gameNightVotes.choice, "maybe")))
        .returning({ user: gameNightVotes.user_id });
      // in player order, like every other ping (the delete returns rows in any order)
      return ps.filter((p) => gone.some((g) => g.user === p));
    }),
  );
  if (!unsure) return false;
  if (!unsure.length) {
    // nobody left to ask (they answered meanwhile): no "decision time" to nobody
    yield* refreshCard(n.day);
    return true;
  }
  const was = ((yield* getSetting(WAS_MAYBE(n.day))) as string[] | undefined) ?? [];
  yield* putSetting(WAS_MAYBE(n.day), [...new Set([...was, ...unsure])]);
  yield* refreshCard(n.day);
  const w = yield* when;
  const fresh = yield* nightOf(n.day);
  const by = stamp(w, deadlineFor(w, fresh));
  const tonight = n.day === today(w) ? "tonight" : `on ${weekdayOf(n.day)}`;
  yield* nudge(
    n.day,
    unsure,
    finalCall(fresh)
      ? `⏰ Final call: are you in ${tonight}? It's ✅ or ✖️ now, no more maybes. Answer by ${by} ⬆️`
      : `⏰ Decision time: are you in ${tonight}? Still not sure? 🤔 Maybe once more gives you 1 more hour. Answer by ${by} ⬆️`,
    true,
  );
  return true;
});

/** An error as today's `String(e)` printed it (the minute job's result names failures with it). */
const errorText = (e: unknown) => (e instanceof Error && "_tag" in e && String(e._tag).startsWith("Discord") ? `Error: ${e.message}` : String(e));

/**
 * Every minute: keep open cards fresh (drops start times that just passed), ping
 * anyone who's left a stage waiting for an hour (once per stage), and ping the squad when a
 * locked-in night starts.
 */
const SETTLED = (day: string) => `gn:settled:${day}`;

/**
 * 🗄️ Is this night over? A started night is over once its rooms have wrapped up (everyone left for a
 * while; voice.ts archives them) and it's been 30 min since the start, or once its day is past. A
 * called-off night is settled the morning after (its 🔄 Reopen is for the same day only).
 */
const nightOver = Effect.fnUntraced(function* (n: Night, t: number) {
  const db = yield* Db;
  const w = yield* when;
  if (n.stage === "off") return n.day < today(w);
  if (n.stage !== "set" || !n.reminded) return false;
  if (n.day < today(w)) return true;
  if ((n.start_at ?? t) > t - 1800) return false;
  const open = yield* db.select({ id: rooms.channel_id }).from(rooms).where(and(eq(rooms.day, n.day), isNull(rooms.archived_at)));
  return open.length === 0;
});

/**
 * Every minute (and so at start-up): each card whose night is over is re-rendered once, into its
 * finished record (no buttons). Older cards still voting are closed by closeStaleCards first.
 */
export const settleCards = Effect.gen(function* () {
  const db = yield* Db;
  const t = yield* currentSec;
  const cards = yield* db
    .select()
    .from(gameNights)
    .where(and(inArray(gameNights.stage, ["set", "off"]), sql`${gameNights.message_id} IS NOT NULL`));
  const done: string[] = [];
  for (const n of cards) {
    if (yield* getSetting(SETTLED(n.day))) continue;
    if (!(yield* nightOver(n, t))) continue;
    yield* refreshCard(n.day);
    yield* putSetting(SETTLED(n.day), { at: t });
    done.push(n.day);
  }
  return done;
});

export const maintainAll = Effect.gen(function* () {
  const db = yield* Db;
  const alerts = yield* Alerts;
  const w = yield* when;
  const t = w.now;
  const done: Record<string, unknown> = {};
  const open = yield* db
    .select()
    .from(gameNights)
    .where(and(gte(gameNights.day, today(w)), inArray(gameNights.stage, OPEN), sql`${gameNights.message_id} IS NOT NULL`));

  // 🗄️ a card must not outlive its night: settled once (an edit, so nobody is notified)
  const settled = yield* settleCards.pipe(Effect.catch((e) => Effect.as(alerts.failed("settling finished game-night cards", e), [] as string[])));
  if (settled.length) done.settled = settled;

  // reminders wait for daytime: nobody gets pinged about a poll between midnight and 09:00
  const awake = localOf(w).hour >= 9;
  for (const n of open) {
    // one night's trouble (say, a card deleted by hand) must not hold up the others
    yield* maintainNight(n, t, awake, done).pipe(
      Effect.catch((e) =>
        Effect.andThen(alerts.failed("game-night upkeep", e, n.day), Effect.sync(() => void (done[`failed ${n.day}`] = errorText(e).slice(0, 120)))),
      ),
    );
  }

  // a start the timer missed (say, the bot was restarting at that moment): catch up within 30 min
  const due = yield* db
    .select()
    .from(gameNights)
    .where(and(eq(gameNights.stage, "set"), eq(gameNights.reminded, false), lte(gameNights.start_at, t)));
  for (const n of due) if (n.start_at! >= t - 1800 && (yield* claimStart(n))) done.reminded = n.day;
  // ⚔️ everyone's here early: the minute sees it too (live.ts usually first; the claim makes it once)
  const early = yield* earlyBirds();
  if (early.started) done.early = early.started;
  return done;
});

/**
 * ⚔️ Early birds: all three of us here before a locked-in night (spontaneous.ts decides): the night
 * starts now. `where` is who's where (live.ts gives it; the minute reads Presence, and does nothing
 * without a snapshot: never on a guess). Returns the night it started, and when to look again.
 */
export const earlyBirds = Effect.fnUntraced(function* (given?: Where, at?: number) {
  const presence = yield* Presence;
  const t = at ?? (yield* currentSec);
  if (!given && !(yield* presence.isReady)) return { started: null, due: null };
  const where: Where = given ?? new Map(yield* Effect.forEach(yield* theTrio, (u) => Effect.map(presence.lastKnown(u), (c) => [u, c] as const)));
  return yield* showedUp(where, t);
});

// ---------------------------------------------------------------- 🎧 showing up is an answer
// The card is a way for the three of us to find out whether and when we play, not a gate. Sitting
// in a voice room together answers it: everyone who hasn't said no, in one room for SETTLE, and the
// night is on, now, whatever step the card is on (even called off). The game: the card's, else what
// Discord shows them playing, else the one our recent nights clearly were. Nobody is pinged (they're
// all here); one silent line says so, with 🛋️ to take it back. Two of us together and the third not
// there (and not a no): the third gets one message, once a night, with one-tap answers.

const SHOWED = (day: string) => `gn:showed:${day}`;
const ANY = (day: string) => `gn:any:${day}`; // ✅ "Yes, any time": in, and going with whatever the others pick
const GAME_ROW = (day: string) => `gn:gamerow:${day}`; // someone tapped 🎮 Different game: the card shows the games // { prev, showed, how }: for the card and the undo
const HANGOUT = (day: string) => `gn:hangout:${day}`; // 🛋️ "just hanging out": showing up doesn't start it today
const CALLED = (day: string, user: string) => `gn:called:${day}:${user}`; // the one "they're in, coming?" a night
const WITH_GROUP = (day: string) => `gn:group:${day}`; // who didn't pick when a step closed on its own
const IN_VOICE = (day: string) => `gn:invoice:${day}`; // who the card last showed in voice
const ROAST_MSG = (day: string) => `gn:roastmsg:${day}`; // { id, content }: the night's roast, struck through if the night comes back
const WAS_MAYBE = (day: string) => `gn:wasmaybe:${day}`; // who was asked again after a 🤔 hold
const NOT_TONIGHT = (day: string) => `gn:nottonight:${day}`; // who answered "coming?" with 😴 Not tonight
const ANSWERED = (day: string, user: string) => `gn:answered:${day}:${user}`; // the night's "coming?" was answered (once)
const NOT_TONIGHT_LINES = (day: string) => `gn:outlines:${day}`; // { user: message id } of each "😴 … is out tonight." line
const GRACE = (day: string) => `gn:grace:${day}`; // { until }: a night that began on the spot: nobody is late before this

const getSetting = Effect.fnUntraced(function* (key: string) {
  const db = yield* Db;
  const [row] = yield* db.select({ value: settings.value }).from(settings).where(eq(settings.key, key));
  return row?.value;
});
const putSetting = Effect.fnUntraced(function* (key: string, value: unknown) {
  const db = yield* Db;
  const at = DateTime.toDate(yield* DateTime.now);
  yield* db.insert(settings).values({ key, value }).onConflictDoUpdate({ target: settings.key, set: { value, updated_at: at } });
});
/** Insert-if-absent: true only for the first caller (a claim). */
const claimSetting = Effect.fnUntraced(function* (key: string, value: unknown) {
  const db = yield* Db;
  return (yield* db.insert(settings).values({ key, value }).onConflictDoNothing().returning({ key: settings.key })).length > 0;
});

/** Which of us are in a voice channel right now (Presence's last known; nobody when it can't see). */
const inVoiceNow = Effect.fnUntraced(function* () {
  const presence = yield* Presence;
  const out: string[] = [];
  for (const p of yield* theTrio) if (yield* presence.lastKnown(p)) out.push(p);
  return out;
});
/** Which of us sit in a voice channel with at least one other of us. */
const withOthers = Effect.fnUntraced(function* () {
  const presence = yield* Presence;
  const ps = yield* theTrio;
  const at = new Map<string, string | null>();
  for (const p of ps) at.set(p, yield* presence.lastKnown(p));
  return ps.filter((p) => at.get(p) && ps.some((q) => q !== p && at.get(q) === at.get(p)));
});

/** The game our recent nights clearly were (most of the last 14 started nights, at least two of them). */
const usualGame = Effect.fnUntraced(function* (t: number) {
  const db = yield* Db;
  const rows = yield* db
    .select({ game: gameNights.game })
    .from(gameNights)
    .where(and(eq(gameNights.stage, "set"), eq(gameNights.reminded, true), gt(gameNights.start_at, t - 21 * 86400)));
  const count = new Map<string, number>();
  for (const r of rows) if (r.game) count.set(r.game, (count.get(r.game) ?? 0) + 1);
  const [top] = [...count].sort((a, b) => b[1] - a[1]);
  return top && top[1] >= 2 && top[1] / rows.length >= 0.6 ? top[0] : null;
});

/** Who said "✅ Yes, any time" for `day`. */
const anyTime = Effect.fnUntraced(function* (day: string) {
  return ((yield* getSetting(ANY(day))) as string[] | undefined) ?? [];
});
const setAnyTime = Effect.fnUntraced(function* (day: string, user: string, on: boolean) {
  const now = yield* anyTime(day);
  const next = on ? [...new Set([...now, user])] : now.filter((u) => u !== user);
  if (next.length !== now.length) yield* putSetting(ANY(day), next);
});

/** The game the one-tap card assumes: the one our recent nights clearly were (null: no clear one). */
export const assumedGame = Effect.fnUntraced(function* () {
  return yield* usualGame(yield* currentSec);
});

/**
 * The start times the one-tap card offers: the ones our recent nights actually started at (most used
 * first, at most four), on this card's day, still in the future; the usual evening hours if there's
 * no history yet.
 */
const usualTimes = Effect.fnUntraced(function* (w: When, day: string) {
  const db = yield* Db;
  const rows = yield* db
    .select({ start: gameNights.start_at, planned: gameNights.planned_start })
    .from(gameNights)
    .where(and(eq(gameNights.stage, "set"), eq(gameNights.reminded, true), gt(gameNights.start_at, w.now - 30 * 86400)));
  const count = new Map<string, number>();
  for (const r of rows) {
    const t = r.planned ?? r.start;
    if (!t) continue;
    const l = localAt(w.zone, t * 1000);
    // to the half hour, as people say it
    const mins = Math.round((l.hour * 60 + l.minute) / 30) * 30;
    if (mins < 12 * 60) continue; // an after-midnight start isn't a time to offer
    const key = `${Math.floor(mins / 60)}:${mins % 60}`;
    count.set(key, (count.get(key) ?? 0) + 1);
  }
  // always three: the most used (still ahead), then their half-hour neighbours, then the next
  // half-hours from now (a card posted late); never past 23:30, never one that has passed
  const [y, m, d] = day.split("-").map(Number);
  const slot = (mins: number) => wallToUnixIn(w.zone, y, m, d, Math.floor(mins / 60), mins % 60);
  const open = (mins: number) => mins >= 12 * 60 && mins <= 23 * 60 + 30 && slot(mins) > w.now + 60;
  const ranked = [...count].sort((a, b) => b[1] - a[1]).map(([k]) => k.split(":").map(Number)).map(([h, mi]) => h * 60 + mi);
  const picked: number[] = [];
  const take = (mins: number) => {
    if (picked.length < 3 && open(mins) && !picked.includes(mins)) picked.push(mins);
  };
  // no history yet: 20:30 and its neighbours (20:00, 21:00)
  for (const t of ranked.length ? ranked : [20 * 60 + 30]) take(t);
  const seeds = picked.length ? [...picked] : ranked.length ? ranked : [20 * 60 + 30];
  for (let step = 30; picked.length < 3 && step <= 12 * 60; step += 30) for (const t of seeds) (take(t + step), take(t - step));
  // all of the usual evening has passed: the next half-hours from now
  const l = localAt(w.zone, w.now * 1000);
  for (let t = Math.ceil((l.hour * 60 + l.minute + 1) / 30) * 30; picked.length < 3 && t <= 23 * 60 + 30; t += 30) take(t);
  return picked.map(slot).sort((a, b) => a - b);
});

/** A one-tap answer is a yes, for the assumed game unless you picked another: record both. */
const commitYes = Effect.fnUntraced(function* (n: Night, user: string) {
  if (n.stage === "ask" && (yield* votes(n.day, "ask"))[user] !== "yes") yield* vote(n.day, "ask", user, "yes");
  if ((n.stage === "ask" || n.stage === "game") && !(yield* votes(n.day, "game"))[user]) {
    const g = yield* assumedGame();
    if (g) yield* vote(n.day, "game", user, g);
  }
});

type Showed = { prev: { stage: Stage; game: string | null; start_at: number | null; note: string | null; stage_at: number | null }; showed: string[]; how: "card" | "playing" | "usual"; line?: string };

const showedUp = Effect.fnUntraced(function* (where: Where, t: number) {
  const db = yield* Db;
  const w = yield* when;
  const none = { started: null as string | null, due: null as number | null };
  const day = today(w);
  const n = yield* (yield* Nights).get(day);
  if (!n || (n.stage === "set" && n.reminded)) return none;
  const ps = yield* theTrio;
  // the card shows who's in voice (one of us alone: whoever looks knows someone's waiting)
  const inVoice = ps.filter((p) => where.get(p));
  const shown = ((yield* getSetting(IN_VOICE(day))) as string[] | undefined) ?? [];
  if (shown.join() !== inVoice.join()) {
    yield* putSetting(IN_VOICE(day), inVoice);
    yield* refreshCard(day).pipe(Effect.catch((e) => Effect.logInfo(`card refresh (voice) ${errorText(e)}`)));
  }
  yield* comingGone(day, where, t).pipe(Effect.catch((e) => Effect.logInfo(`coming? gone ${errorText(e)}`)));
  if (yield* getSetting(HANGOUT(day))) return none;
  const ask = yield* votes(day, "ask");
  // all of us or it isn't a game night: two in a room are two friends playing (a no or a
  // "not tonight" never shrinks who has to be there)
  const expected = [...ps];
  const channel = where.get(expected[0]!) ?? null;
  const together = !!channel && expected.every((p) => where.get(p) === channel);
  if (!together) return yield* calledIn(n, where, ask, t);
  // settled: here since the last of them arrived (their current stretch, as tracked for stats)
  const segs = yield* db
    .select({ user_id: voiceSegments.user_id, channel_id: voiceSegments.channel_id, started_at: voiceSegments.started_at })
    .from(voiceSegments)
    .where(and(eq(voiceSegments.open, true), inArray(voiceSegments.user_id, expected)));
  const since = Math.max(...expected.map((p) => segs.find((x) => x.user_id === p && x.channel_id === channel)?.started_at ?? t));
  if (t < since + SETTLE) return { started: null, due: since + SETTLE };
  // the game: the card's, else what Discord shows them in, else our usual; else the Lobby asks
  const spontaneous = yield* Spontaneous;
  // 🛋️ someone said they're just hanging out (the Lobby's own buttons): leave this gathering alone
  if (yield* spontaneous.leftAlone) return none;
  // a game already picked, but two of them shown in another of ours: don't start the wrong game
  if (n.game) {
    const d = yield* spontaneous.detect(expected);
    if (d && d.by.length >= 2 && d.game.toLowerCase() !== n.game.toLowerCase()) return none;
  }
  // a locked-in night ahead: the early birds' start, as before (now, with "was …" in its silent line)
  if (n.stage === "set") return { started: (yield* claimStart(n, undefined, t)) ? day : null, due: null };
  let how: Showed["how"] = "card";
  let game = yield* spontaneous.cardGame(day);
  if (!game) {
    const d = yield* spontaneous.detect(expected);
    if (d && d.by.length >= 2) [game, how] = [d.game, "playing"];
  }
  if (!game) {
    // all of them in one of our game rooms (the Lobby question's answer, or a room opened by hand): that game
    const room = (yield* (yield* Voice).openRooms).find((r) => r.channel_id === channel);
    if (room) game = room.game;
  }
  if (!game) {
    game = yield* usualGame(t);
    how = "usual";
  }
  if (!game) return none;
  const gameVotes = yield* votes(day, "game");
  const timeVotes = yield* votes(day, "time");
  const showed = expected.filter((p) => ask[p] !== "yes" || n.stage === "off" || (n.stage === "game" && !gameVotes[p]) || (n.stage === "time" && !timeVotes[p]));
  // the claim: the card catches up to reality, once
  const claimed = yield* db
    .update(gameNights)
    .set({ stage: "set", game, start_at: t, stage_at: t, reminded: false, note: null, paused_until: null })
    .where(and(eq(gameNights.day, day), eq(gameNights.stage, n.stage), eq(gameNights.reminded, false)))
    .returning({ day: gameNights.day });
  if (!claimed.length) return none;
  const record: Showed = { prev: { stage: n.stage, game: n.game, start_at: n.start_at, note: n.note, stage_at: n.stage_at }, showed, how };
  yield* putSetting(SHOWED(day), record);
  if (n.stage === "off") {
    yield* strikeRoast(day);
    yield* strikeOutLines(day);
  }
  yield* clearNudge(n);
  const fresh = yield* nightOf(day);
  const emoji = yield* (yield* Games).emojiFor(game);
  const why = how === "playing" ? ", what Discord shows you in" : how === "usual" ? ", your usual" : "";
  const head =
    n.stage === "off"
      ? `🎧 Called off? Apparently not: everyone showed up anyway, so game night is on: ${emoji} **${game}**${why}.`
      : `🎧 Everyone's here, so game night is on: ${emoji} **${game}**${why}.`;
  const others = how === "card" ? [] : (yield* spontaneous.recentGames(3)).filter((g) => g.toLowerCase() !== game!.toLowerCase()).slice(0, 2);
  const components = [
    {
      type: 1,
      components: [
        { type: 2, style: 2, label: "We're just hanging out", custom_id: `gn:${day}:hangout`, emoji: { name: "🛋️" } },
        ...others.map((g) => ({ type: 2, style: 2, label: `Play ${g}`.slice(0, 80), custom_id: `gn:${day}:switch:${g}`.slice(0, 100), emoji: { name: "🔁" } })),
      ],
    },
  ];
  const started = yield* claimStart(fresh, undefined, undefined, "voice", { head, components });
  return { started: started ? day : null, due: null };
});

/** 😴 Someone said "not tonight" and turned up anyway: their line is struck through. */
const strikeOutLines = Effect.fnUntraced(function* (day: string) {
  const config = yield* AppConfig;
  const lines = ((yield* getSetting(NOT_TONIGHT_LINES(day))) as Record<string, string> | undefined) ?? {};
  for (const [user, id] of Object.entries(lines))
    yield* (yield* Discord)
      .editMessage(config.gameChannelId, id, { content: `😴 ~~${mention(user)} is out tonight.~~`, allowed_mentions: { parse: [] } })
      .pipe(Effect.catch((e) => Effect.logInfo(`out-line strike ${errorText(e)}`)));
});

/** 🔥 The night was called off and then started after all: the roast keeps its line, its claim is struck. */
const strikeRoast = Effect.fnUntraced(function* (day: string) {
  const config = yield* AppConfig;
  const saved = (yield* getSetting(ROAST_MSG(day))) as { id: string; content: string } | undefined;
  if (!saved) return;
  const content = saved.content.replace(/\*\*([^*\n]+ is off)\*\*/, "~~$1~~");
  if (content === saved.content) return;
  yield* (yield* Discord)
    .editMessage(config.gameChannelId, saved.id, { content, allowed_mentions: { parse: [] } })
    .pipe(Effect.catch((e) => Effect.logInfo(`roast strike ${errorText(e)}`)));
  yield* putSetting(ROAST_MSG(day), { ...saved, content });
});

/** The two left before the third answered: "Coming?" stops saying they're there (past tense, no buttons). */
const comingGone = Effect.fnUntraced(function* (day: string, where: Where, t: number) {
  const db = yield* Db;
  const config = yield* AppConfig;
  const w = yield* when;
  const calls = yield* db.select().from(settings).where(sql`${settings.key} LIKE ${`gn:called:${day}:%`}`);
  for (const c of calls) {
    const v = c.value as { message_id?: string; two?: string[]; channel?: string; gone?: boolean } | null;
    if (!v?.message_id || !v.two || v.gone) continue;
    const third = c.key.split(":").pop()!;
    if (v.two.some((p) => where.get(p))) continue; // still in voice
    if (yield* getSetting(ANSWERED(day, third))) continue; // answered: it says so already
    yield* putSetting(c.key, { ...v, gone: true });
    yield* (yield* Discord)
      .editMessage(config.gameChannelId, v.message_id, {
        content: `🎧 ${mention(third)}, ${v.two.map(spokenName).join(" and ")} were in <#${v.channel ?? config.lobbyChannelId}> until ${timeLabel(w, t, day)}.`,
        components: [],
        allowed_mentions: { parse: [] },
      })
      .pipe(Effect.catch((e) => Effect.logInfo(`coming? gone ${errorText(e)}`)));
  }
});

/** Two of us together in voice, the third not (and not a no): one message to the third, once a night. */
const calledIn = Effect.fnUntraced(function* (n: Night, where: Where, ask: Votes, t: number) {
  const db = yield* Db;
  const config = yield* AppConfig;
  const none = { started: null as string | null, due: null as number | null };
  // a locked-in night has its own early-bird card and start ping; "just hanging out" means just that
  if (n.stage === "set" || (yield* (yield* Spontaneous).leftAlone)) return none;
  const ps = yield* theTrio;
  const byChannel = new Map<string, string[]>();
  for (const p of ps) {
    const c = where.get(p);
    if (c) byChannel.set(c, [...(byChannel.get(c) ?? []), p]);
  }
  const pair = [...byChannel].find(([, us]) => us.length === 2);
  if (!pair) return none;
  const [channel, two] = pair;
  const third = ps.find((p) => !two.includes(p))!;
  if (ask[third] === "no") return none;
  const segs = yield* db
    .select({ user_id: voiceSegments.user_id, started_at: voiceSegments.started_at })
    .from(voiceSegments)
    .where(and(eq(voiceSegments.open, true), eq(voiceSegments.channel_id, channel), inArray(voiceSegments.user_id, two)));
  const since = Math.max(...two.map((p) => segs.find((x) => x.user_id === p)?.started_at ?? t));
  if (t < since + SETTLE) return { started: null, due: since + SETTLE };
  if (!(yield* claimSetting(CALLED(n.day, third), { at: t }))) return none;
  const game = yield* knownGame(n);
  const inRoom = (yield* (yield* Voice).openRooms).some((r) => r.channel_id === channel);
  const what = game && !inRoom ? ` for ${yield* (yield* Games).emojiFor(game)} **${game}**` : "";
  // only the one who was asked can answer (the id says who)
  const button = (label: string, e: string, action: string, style = 2) => ({ type: 2, style, label, custom_id: `gn:${n.day}:${action}`, emoji: { name: e } });
  const m = yield* (yield* Discord).createMessage(config.gameChannelId, {
    // the one who's missing is pinged; the two already there are named, not pinged
    content: comingLine(third, two, channel, what),
    allowed_mentions: yield* allowedMentions([third]),
    components: [
      { type: 1, components: [button("On my way", "🏃", `coming:0:${third}`, 1), button("15 min", "⏰", `coming:15:${third}`), button("30 min", "⏰", `coming:30:${third}`), button("1 h", "⏰", `coming:60:${third}`)] },
      { type: 1, components: [button("Other time", "⌨️", `comingat:${third}`), button("Not tonight", "😴", `nottonight:${third}`)] },
    ],
    message_reference: n.message_id ? { message_id: n.message_id, fail_if_not_exists: false } : undefined,
  });
  // remembered, so a room opening for the two can point the message at it (spontaneous.ts)
  yield* putSetting(CALLED(n.day, third), { at: t, message_id: m.id, two, channel });
  return none;
});

/**
 * The game tonight's card actually names: picked, leading its game vote, or the usual one an open
 * card states. A called-off night names none.
 */
const knownGame = Effect.fnUntraced(function* (n: Night) {
  if (n.stage === "off") return null;
  if (n.game) return n.game;
  const tally = new Map<string, number>();
  for (const g of Object.values(yield* votes(n.day, "game"))) tally.set(g, (tally.get(g) ?? 0) + 1);
  const [first, second] = [...tally].sort((a, b) => b[1] - a[1]);
  if (first && (!second || second[1] < first[1])) return first[0];
  return n.stage === "ask" ? yield* assumedGame() : null;
});

/** Who a "coming?" message was for: from its button, or (an older message) the night's one call. */
const askedOn = Effect.fnUntraced(function* (day: string, fromButton: string | undefined) {
  if (fromButton) return fromButton;
  const db = yield* Db;
  const rows = yield* db.select({ key: settings.key }).from(settings).where(sql`${settings.key} LIKE ${`gn:called:${day}:%`}`);
  return rows.length === 1 ? rows[0]!.key.split(":").pop()! : null;
});

/**
 * ✋ A step that has had STEP_WAIT with someone's pick in it closes with the picks it has: the game
 * with the most votes (a tie: the first picked), or the latest start among those who picked.
 * Whoever didn't pick goes with the group (the "it's on" line says so). True when it closed.
 */
const closeStep = Effect.fnUntraced(function* (n: Night, missing: ReadonlyArray<string>) {
  const db = yield* Db;
  const w = yield* when;
  const day = n.day;
  if (n.stage === "game") {
    const { rows } = yield* db.execute<{ choice: string; n: number }>(
      sql`SELECT choice, count(*)::int AS n FROM game_night_votes WHERE day = ${day} AND stage = 'game' GROUP BY choice ORDER BY n DESC, min(voted_at)`,
    );
    if (!rows.length) return false;
    if (!(yield* advance(day, "game", "time", { game: rows[0]!.choice }))) return false;
    yield* putSetting(WITH_GROUP(day), [...missing]);
    yield* refreshCard(day);
    return true;
  }
  if (n.stage !== "time") return false;
  const v = yield* votes(day, "time");
  const pickers = Object.keys(v);
  if (!pickers.length) return false;
  const f = fit(pickers, v, yield* votes(day, "until"), w.now);
  if (f.start === null || f.conflict) return false;
  if (!(yield* advance(day, "time", "set", { start_at: f.start }))) return false;
  yield* putSetting(WITH_GROUP(day), [...missing]);
  yield* refreshCard(day);
  yield* (f.start <= w.now ? startNow(day) : lockIn(day));
  return true;
});

/** 🛋️ "We're just hanging out": the night goes back to where the card was, the room goes, and showing up doesn't start it again today. */
const hangOut = Effect.fnUntraced(function* (day: string) {
  const db = yield* Db;
  const voice = yield* Voice;
  const record = (yield* getSetting(SHOWED(day))) as Showed | undefined;
  yield* putSetting(HANGOUT(day), true);
  if (record) {
    yield* db
      .update(gameNights)
      .set({ stage: record.prev.stage, game: record.prev.game, start_at: record.prev.start_at, note: record.prev.note, stage_at: record.prev.stage_at, reminded: false })
      .where(eq(gameNights.day, day));
    yield* db.delete(settings).where(eq(settings.key, SHOWED(day)));
    // the "everyone's here, so it's on" line isn't true any more: it says what is
    if (record.line) {
      const config = yield* AppConfig;
      yield* (yield* Discord)
        .editMessage(config.gameChannelId, record.line, { content: "🛋️ Just hanging out. The card is open again.", components: [] })
        .pipe(Effect.catch((e) => Effect.logInfo(`hangout line edit ${errorText(e)}`)));
    }
  }
  const ps = yield* theTrio;
  const rooms = (yield* voice.openRooms).filter((r) => r.day === day);
  for (const r of rooms) yield* (yield* Spontaneous).goBack(r.channel_id, ps, undefined);
  yield* refreshCard(day);
});

/** 🔁 The bot guessed the game wrong: switch the night to `game`, room and all. */
const switchGame = Effect.fnUntraced(function* (n: Night, game: string) {
  const db = yield* Db;
  const voice = yield* Voice;
  const discord = yield* Discord;
  const old = (yield* voice.openRooms).filter((r) => r.day === n.day);
  yield* db.update(gameNights).set({ game }).where(eq(gameNights.day, n.day));
  if (n.reminded) {
    const room = yield* voice.openRoom(game, yield* (yield* Games).emojiFor(game), { day: n.day, move: false });
    for (const p of yield* theTrio) {
      const at = yield* voice.voiceChannel(p).pipe(Effect.catch(() => Effect.succeed(null)));
      if (at && old.some((r) => r.channel_id === at)) yield* discord.moveMember(p, room.channelId).pipe(Effect.catch((e) => Effect.logInfo(`switch move ${p} ${errorText(e)}`)));
    }
  }
  yield* refreshCard(n.day);
});


const maintainNight = Effect.fnUntraced(function* (n: Night, t: number, awake: boolean, done: Record<string, unknown>) {
  const db = yield* Db;
  const w = yield* when;
  // drop start times that just passed (every 15 min is plenty; the tick runs every minute)
  if (n.stage === "time" && localOf(w).minute % 15 === 0) yield* refreshCard(n.day);
  if (n.stage === "ask" && n.paused_until) {
    // 🤔 on hold: no deadline meanwhile. When it's up, the unsure answer again
    if (t >= n.paused_until && (yield* resumeNight(n))) done[`resumed ${n.day}`] = true;
    return;
  }
  const { who, missing } = yield* culprits(n);
  const deadline = deadlineFor(w, n);
  const ps = yield* theTrio;
  // everyone voted for a game but it's split: the clock still runs, for all three
  const split = n.stage === "game" && !missing.length;
  if (split && t >= deadline) {
    if (yield* callNightOff(n, {}, "🤷 We couldn't agree on a game in time. Maybe tomorrow 🫡")) {
      yield* refreshCard(n.day);
      done[`split ran out ${n.day}`] = true;
    }
    return;
  }
  if (split && awake && t >= deadline - WARN_BEFORE && n.warned !== n.stage) {
    // the claim → the ping, never cut short (§15)
    yield* Effect.uninterruptible(
      Effect.gen(function* () {
        const claimed = yield* db
          .update(gameNights)
          .set({ warned: n.stage })
          .where(and(eq(gameNights.day, n.day), eq(gameNights.stage, n.stage), or(isNull(gameNights.warned), ne(gameNights.warned, n.stage))))
          .returning({ day: gameNights.day });
        if (claimed.length) {
          const left = Math.max(1, Math.round((deadline - t) / 60));
          yield* nudge(n.day, ps, `⏳ Still split: ${left} min for two of you to agree on a game, or the night's off ⬆️`);
          done[`warned ${n.day}`] = "split";
        }
      }),
    );
    return;
  }
  if (missing.length && t >= deadline) {
    // 🔥 time's up: the votes come out, the night's off, and whoever sank it gets roasted
    if (yield* callNightOff(n, who)) {
      yield* refreshCard(n.day);
      yield* postRoastOf(n.day);
      done[`called off ${n.day}`] = who;
    }
    return;
  }
  // ✋ a game or time step closes on its own once it has had a fair while and someone has picked
  if ((n.stage === "game" || n.stage === "time") && missing.length && t - (n.stage_at ?? t) >= STEP_WAIT && (yield* closeStep(n, missing))) {
    done[`closed ${n.stage} ${n.day}`] = missing;
    return;
  }
  // the game and time steps send no reminders of their own (a yes is enough); only the first question does
  if (n.stage === "ask" && awake && missing.length && t >= deadline - WARN_BEFORE && n.warned !== n.stage) {
    // the claim → the ping, never cut short (§15)
    yield* Effect.uninterruptible(
      Effect.gen(function* () {
        const claimed = yield* db
          .update(gameNights)
          .set({ warned: n.stage })
          .where(and(eq(gameNights.day, n.day), eq(gameNights.stage, n.stage), or(isNull(gameNights.warned), ne(gameNights.warned, n.stage))))
          .returning({ day: gameNights.day });
        if (claimed.length) {
          const left = Math.max(1, Math.round((deadline - t) / 60));
          yield* chase(n.day, missing, `⏳ Last call: ${left} min to vote, or game night's off and you get roasted 🔥 ⬆️`);
          done[`warned ${n.day}`] = missing;
        }
      }),
    );
    return;
  }
  if (n.stage === "ask" && awake && missing.length && n.renudged !== n.stage && t - (n.stage_at ?? t) >= RENUDGE_AFTER) {
    // the claim → the ping, never cut short (§15)
    yield* Effect.uninterruptible(
      Effect.gen(function* () {
        const claimed = yield* db
          .update(gameNights)
          .set({ renudged: n.stage })
          .where(and(eq(gameNights.day, n.day), eq(gameNights.stage, n.stage), or(isNull(gameNights.renudged), ne(gameNights.renudged, n.stage))))
          .returning({ day: gameNights.day });
        if (claimed.length) {
          const tonight = n.day === today(w) ? "tonight" : `on ${weekdayOf(n.day)}`;
          const ask = { ask: `are you in ${tonight}?`, game: "pick a game so we can get going", time: "when can you start?" }[n.stage as "ask"];
          yield* chase(n.day, missing, `⏳ still waiting on you: ${ask} ⬆️`);
          done[`renudged ${n.day}`] = missing;
        }
      }),
    );
  }
});

/** Sleep until `ms` (epoch ms), on the Clock. */
const sleepUntil = (ms: number) =>
  Effect.flatMap(Clock.currentTimeMillis, (now) => Effect.sleep(Duration.millis(Math.max(0, ms - now))));

/** Locked-in nights starting after now and by `until` (unix seconds) that haven't started yet. */
export const upcoming = Effect.fnUntraced(function* (until: number) {
  const db = yield* Db;
  const now = yield* currentSec;
  return yield* db
    .select()
    .from(gameNights)
    .where(and(eq(gameNights.stage, "set"), eq(gameNights.reminded, false), gt(gameNights.start_at, now), lte(gameNights.start_at, until)));
});

/**
 * Starts due by `until` (unix seconds): wait for them, open the room a few seconds early, then
 * move everyone and ping at the exact start time. The scheduler calls this every minute for the
 * next two; the claim in claimStart makes overlapping calls harmless.
 */
export const startsDue = Effect.fnUntraced(function* (until: number) {
  const started: string[] = [];
  const due = yield* upcoming(until);
  // every start at once: each waits for its own second, and one start's failure doesn't cut the others short
  const results = yield* Effect.all(
    due.map((n) => Effect.map(startAt(n), (ok) => void (ok && started.push(n.day)))),
    { concurrency: "unbounded", mode: "result" },
  );
  const failed = results.find(Result.isFailure);
  if (failed) return yield* failed.failure;
  return started;
});

/**
 * Wait until just before the night's start, then run it on the dot (unless it was cancelled or moved
 * meanwhile). `stop` ends the wait early (shutting down: the next leader, or the minute job, starts it).
 */
export const startAt = Effect.fnUntraced(function* (n: Night, stop: Effect.Effect<void> = Effect.never) {
  const stopped = yield* sleepUntil((n.start_at! - ROOM_EARLY) * 1000).pipe(Effect.as(false), Effect.raceFirst(Effect.as(stop, true)));
  if (stopped) return false;
  const fresh = yield* (yield* Nights).get(n.day);
  if (fresh?.stage !== "set" || fresh.start_at !== n.start_at) return false;
  return yield* claimStart(fresh, fresh.start_at! * 1000);
});

/**
 * Claim the start (once, whoever gets there first), then run it; a failure releases the claim. A
 * start that has begun finishes (architecture §15): from the claim on it isn't cut short.
 * `early` (unix seconds): everyone's here early, so the start moves to then, in the same statement
 * as the claim; the timer for the planned start then finds it started (and moved) and does nothing.
 */
const claimStart = (n: Night, at?: number, early?: number, quiet: Quiet = "room", line?: StartLine, skip: ReadonlyArray<string> = []) =>
  Effect.uninterruptible(
    Effect.gen(function* () {
      const db = yield* Db;
      const alerts = yield* Alerts;
      const claimed = yield* db
        .update(gameNights)
        .set(early === undefined ? { reminded: true } : { reminded: true, start_at: early })
        .where(and(eq(gameNights.day, n.day), eq(gameNights.stage, "set"), eq(gameNights.reminded, false), eq(gameNights.start_at, n.start_at!)))
        .returning({ day: gameNights.day });
      if (!claimed.length) return false;
      // ⏳ a night that began on the spot (early, or within 10 min of being locked): nobody is late for 10 min
      const startedAt = early ?? n.start_at!;
      if (early !== undefined || startedAt - (n.stage_at ?? 0) < 600) yield* putSetting(GRACE(n.day), { until: startedAt + 600 });
      const pinged = yield* startReminder(early === undefined ? n : { ...n, start_at: early }, at, early === undefined ? undefined : n.start_at!, quiet, line, skip).pipe(
        Effect.as(true),
        Effect.catch((e) =>
          Effect.gen(function* () {
            // the ping didn't go out: release the claim so the next minute tries again (an early
            // start gets its planned start back, so it's either tried again early or runs on time)
            yield* alerts.failed(early === undefined ? "the start ping" : "the early start", e, n.day);
            yield* db
              .update(gameNights)
              .set(early === undefined ? { reminded: false } : { reminded: false, start_at: n.start_at })
              .where(eq(gameNights.day, n.day));
            return false;
          }),
        ),
      );
      if (!pinged) return false;
      // the ping is out: from here on a failure is reported and the claim stays, so it never goes twice
      yield* refreshCard(n.day).pipe(Effect.catch((e) => Effect.logInfo(`card refresh at start ${errorText(e)}`)));
      // a night counts as played once it actually starts (a locked-in night can still be called off)
      yield* db
        .update(gameTable)
        .set({ plays: sql`${gameTable.plays} + 1` })
        .where(eq(gameTable.name, n.game!))
        .pipe(Effect.catch((e) => alerts.failed("counting the night as played", e, n.day)));
      // already playing it unplanned today? Then that session is this night now, counted once
      yield* (yield* Spontaneous).absorb(n.day, n.game!).pipe(Effect.catch((e) => alerts.failed("merging the unplanned session into the night", e, n.day)));
      // an early-bird card still up in the Lobby goes
      yield* (yield* Spontaneous).nightChanged(n.day).pipe(Effect.catch((e) => Effect.logInfo(`early-bird card at start ${errorText(e)}`)));
      return true;
    }),
  );

/**
 * Who a start leaves out of its ping: "room", whoever is in the night's room already (the planned
 * start, and the early birds, who are all here); "voice", whoever is in voice at all (the ⚡ starts:
 * the Lobby is moved in without a ping, and only whoever isn't in voice hears it).
 */
type Quiet = "room" | "voice";
/** 🎧 A start of our own making (showing up): its silent line, and its buttons. */
type StartLine = { head: string; components: ReadonlyArray<unknown> };

/**
 * It's time: open the room, then (at `at`, epoch ms, when given) move the Lobby in, make the
 * event live and ping whoever isn't in the room yet. `was` (an early start): the planned start, for
 * the one silent line (everyone's here, nobody to ping); with `quiet` "voice" it's ⚡ everyone ready,
 * and whoever isn't in voice is pinged.
 */
const startReminder = Effect.fnUntraced(function* (n: Night, at?: number, was?: number, quiet: Quiet = "room", line?: StartLine, skip: ReadonlyArray<string> = []) {
  const config = yield* AppConfig;
  const discord = yield* Discord;
  const alerts = yield* Alerts;
  const voice = yield* Voice;
  const ps = yield* theTrio;
  const emoji = yield* (yield* Games).emojiFor(n.game!);
  // open the game's voice room and bring the Lobby along; the ping still goes out if this fails
  let where = "Hop in 🔊";
  let already: string[] = []; // in the room before the start: never pinged
  const room = yield* voice.openRoom(n.game!, emoji, { day: n.day, move: false }).pipe(Effect.catch((e) => Effect.as(alerts.failed("opening the game room", e, n.day), null)));
  if (at) yield* sleepUntil(at);
  // external events don't go live on their own (made live alongside the moves)
  const live = n.event_id
    ? yield* Effect.forkDetach(Effect.asVoid(discord.editEvent(n.event_id, { status: 2 })).pipe(Effect.catch((e) => Effect.logInfo(`event start ${errorText(e)}`))), { startImmediately: true })
    : null;
  let moved: string[] = [];
  if (room) {
    ({ moved, already } = yield* voice.bringIn(room.channelId).pipe(Effect.catch((e) => Effect.as(alerts.failed("moving people from the Lobby", e, n.day), { moved: [] as string[], already: [] as string[] }))));
    // everyone in the room counts as arrived, on the second
    yield* (yield* Attendances).markArrived(n.day, ps.filter((p) => moved.includes(p) || already.includes(p)));
    where = `Room: <#${room.channelId}>${moved.length ? ` (moved ${moved.map(mention).join(" ")} from the Lobby)` : ""}`;
  }
  if (live) yield* Fiber.join(live);
  const reference = n.message_id ? { message_id: n.message_id, fail_if_not_exists: false } : undefined;
  const toRoom = room ? ` → <#${room.channelId}>` : "";
  const w = yield* when;
  const ready = quiet === "voice" && was !== undefined; // ⚡ all three tapped Ready now
  // in voice: in the room, or in the Lobby and just moved in
  const there = quiet === "voice" ? ps.filter((p) => already.includes(p) || moved.includes(p)) : already;
  // who isn't there yet is named; pinged, unless their own tap just started it
  const missing = ps.filter((p) => !there.includes(p));
  const pinged = missing.filter((p) => !skip.includes(p));
  if (line) {
    // 🎧 they showed up: one silent line, pinging nobody, with the undo
    const m = yield* discord.createMessage(config.gameChannelId, { content: `${line.head}${toRoom}`, flags: SILENT, allowed_mentions: { parse: [] }, components: line.components, message_reference: reference });
    // remembered, so "just hanging out" can take the line back
    const record = (yield* getSetting(SHOWED(n.day))) as Showed | undefined;
    if (record) yield* putSetting(SHOWED(n.day), { ...record, line: m.id });
    if (room && moved.length) yield* (yield* Spontaneous).note(room.channelId, `🎧 Everyone's here, so I brought you over.`, moved);
    if (room) yield* (yield* BotVoice).nightStarted(n.day, room.channelId, n.game!);
    return;
  }
  if ((was !== undefined && !ready) || !missing.length) {
    // ⚔️ everyone's here: one silent line, pinging nobody
    const content = ready
      ? `${emoji} Everyone's ready, so **${n.game}** is on now (was ${timeLabel(w, was, n.day)})${toRoom}`
      : was !== undefined
        ? `${emoji} Everyone's here early, so **${n.game}** is on now (was ${timeLabel(w, was, n.day)})${toRoom}`
        : `${emoji} Everyone's here, so **${n.game}** is on${toRoom}`;
    yield* discord.createMessage(config.gameChannelId, { content, flags: SILENT, allowed_mentions: { parse: [] }, message_reference: reference });
    const note = ready ? "Everyone's ready" : was !== undefined ? "Everyone's here early" : `**${n.game}** is on`;
    if (room && moved.length) yield* (yield* Spontaneous).note(room.channelId, `${emoji} ${note}, so I brought you over.`, moved);
    // 🔊 the room is open, people are in, the line is out: now the bot may say it (queued, never waited on)
    if (room) yield* (yield* BotVoice).nightStarted(n.day, room.channelId, n.game!);
    return;
  }
  const head = ready
    ? `⏰ ${missing.map(mention).join(" ")} ${emoji} Everyone's ready, so **${n.game}** is on now (was ${timeLabel(w, was!, n.day)})!`
    : `⏰ ${missing.map(mention).join(" ")} ${emoji} **${n.game}** starts now!`;
  const content = there.length
    ? `${head} ${names(there)} ${there.length === 1 ? "is" : "are"} already in${toRoom}${quiet === "room" && moved.length ? ` (moved ${moved.map(mention).join(" ")} from the Lobby)` : ""}`
    : `${head} ${where}`;
  yield* discord.createMessage(config.gameChannelId, {
    content,
    allowed_mentions: pinged.length ? yield* allowedMentions(pinged) : { parse: [] },
    ...(pinged.length ? {} : { flags: SILENT }),
    message_reference: reference,
  });
  // 🔊 the room is open, people are in, the ping is out: now the bot may say it (queued, never waited on)
  if (room) yield* (yield* BotVoice).nightStarted(n.day, room.channelId, n.game!);
});

// ---------------------------------------------------------------- rendering

const text = (content: string) => ({ type: 10, content });
const row = (...components: unknown[]) => ({ type: 1, components });
const button = (style: number, emoji: string | null, label: string, custom_id: string) => ({
  type: 2,
  style,
  label,
  custom_id,
  ...(emoji ? { emoji: { name: emoji } } : {}),
});
const rows = (buttons: unknown[]) => Array.from({ length: Math.ceil(buttons.length / 5) }, (_, i) => row(...buttons.slice(i * 5, i * 5 + 5)));

/**
 * The card. With a `viewer` it's their private copy: their picks highlighted, plus `notice` (what
 * just happened) on top. Without one it's the public card everyone sees.
 */
export const renderCard = Effect.fnUntraced(function* (day: string, viewer?: string, notice?: string) {
  const config = yield* AppConfig;
  const games = yield* Games;
  const w = yield* when;
  const n = yield* nightOf(day);
  const ps = yield* theTrio;
  const me = viewer && ps.includes(viewer) ? viewer : null;
  const date = ts(Math.floor(Date.parse(`${day}T12:00:00Z`) / 1000), "D");
  const id = (action: string) => `gn:${day}:${action}`;
  const out = button(2, "🚪", "I'm out", id("out"));
  const starter = n.started_by ? ` · ${day > today(w) ? "planned" : "started"} by ${mention(n.started_by)}` : "";
  const deadline = deadlineFor(w, n);
  const closes = `-# ⏳ Vote by ${ts(deadline, day === today(w) ? "t" : "f")} (${ts(deadline, "R")}). No vote by then = night's off and you get roasted 🔥`;
  let body: unknown[] = yield* Match.value(n.stage).pipe(
    Match.when("ask", () =>
      Effect.gen(function* () {
        const v = yield* votes(day, "ask");
        const isToday = day === today(w);
        const hidden = yield* secret(n);
        const last = finalCall(n);
        const unsure = ps.filter((p) => v[p] === "maybe");
        const waiting = ps.filter((p) => !v[p] || (last && v[p] === "maybe"));
        const whom = waiting.length ? ` for ${waiting.map(mention).join(" ")}` : "";
        let status: string;
        const all = ps.length === 3 ? "all three" : `all ${ps.length}`;
        // secret: one small line with the deadline in it (the Maybe rule is told to whoever taps Maybe)
        if (hidden)
          status = `🤫 Secret until ${all} answer · ⏳ vote by ${ts(deadline, isToday ? "t" : "f")} (${ts(deadline, "R")}) or it's off and you get roasted 🔥`;
        else if (n.paused_until)
          status = `Sure already? Change your answer any time: all ✅ and we're on. ${n.maybes < HOLDS.length ? "Still unsure after this? One more 🤔 holds it 1 more hour, then it's yes or no." : "This is the last hold: after it, it's ✅ or ✖️."}`;
        else if (last) status = `⏰ Final call${whom}: it's ✅ or ✖️ now, no more maybes.`;
        else if (n.maybes) status = `⏰ Decision time${whom}: in or out? Still not sure? 🤔 Maybe once more holds it 1 more hour (the last one).`;
        // revealed with nobody unsure means everyone answered and someone can't (all yes would have moved on)
        else status = `😴 Not ${isToday ? "tonight" : "that day"}… unless someone changes their mind (answers can change until the end of ${isToday ? "today" : weekdayOf(day)}).`;
        const mark = (p: string) => (!v[p] ? "⏳" : hidden ? "🗳️" : ANSWER[v[p]]);
        const broke = yield* (yield* Streaks).breaksOn(day);
        // ⚡ one tap: a time (or ⚡ Now, or ✅ any time) is a yes, for the game shown, free from then
        const assumed = yield* assumedGame();
        const showGames = !assumed || Boolean(yield* getSetting(GAME_ROW(day)));
        const times = yield* usualTimes(w, day);
        const tv = yield* votes(day, "time");
        const gv = yield* votes(day, "game");
        const any = yield* anyTime(day);
        // on your own copy your answer stays coloured
        const mineTime = me ? tv[me] : undefined;
        const mineAny = me ? any.includes(me) : false;
        const mineAsk = me ? v[me] : undefined;
        const style = (on: boolean, base: number) => (me ? (on ? 3 : 2) : base);
        const gameLine = assumed
          ? `${yield* games.emojiFor(assumed)} **${assumed}**, as usual. Tap when you can start.${showGames ? " Or pick another game below." : ""}`
          : "🎮 Pick a game below, and tap when you can start.";
        const gameList = showGames ? (yield* games.list()).slice(0, 5) : [];
        // revealed: what each person picked ("✅ @a 21:00 · ✅ @b any time · 🤔 @c")
        const picked = (p: string) =>
          v[p] !== "yes" ? "" : tv[p] ? ` ${Number(tv[p]) <= w.now ? "now" : timeLabel(w, Number(tv[p]), day)}` : any.includes(p) ? " any time" : "";
        const people = hidden ? ps.map((p) => `${mark(p)} ${mention(p)}`).join("　") : ps.map((p) => `${mark(p)} ${mention(p)}${picked(p)}`).join(" · ");
        // a time you typed isn't one of the buttons: ⌨️ shows it, lit
        const typed = mineTime !== undefined && Number(mineTime) > w.now && !times.slice(0, 3).some((t) => String(t) === mineTime) ? Number(mineTime) : null;
        return [
          text(`## ${last ? "⏰ Final call! Game night?" : "🎮 Game night?"} · ${date}\n${gameLine}`),
          text(people),
          ...(broke.length ? [text(broke.map((l) => `-# 🏅 ${l}`).join("\n"))] : []),
          ...(n.paused_until && unsure.length
            ? [text(`⏸️ **On hold** until ${stamp(w, n.paused_until)} (${ts(n.paused_until, "R")}): ${unsure.map(mention).join(" & ")} ${unsure.length > 1 ? "aren't" : "isn't"} sure yet. Then I'll ask again.`)]
            : []),
          text(`-# ${status}${starter}${!hidden && n.maybes && !n.paused_until ? `\n${closes}` : ""}`),
          ...(gameList.length ? [row(...gameList.map((g) => button(me && gv[me] === g.name ? 3 : 2, g.emoji ?? "🎮", g.name, id(`game:${g.name}`))))] : []),
          row(
            ...(isToday ? [button(style(mineTime !== undefined && Number(mineTime) <= w.now, 1), "⚡", "Now", id("pick:now"))] : []),
            ...times.slice(0, 3).map((t) => button(style(mineTime === String(t), 2), null, timeLabel(w, t, day), id(`pick:${t}`))),
          ),
          // your own answer, lit: green for a yes, blurple for maybe, red for no
          row(
            button(style(mineAny, 3), "✅", "Yes, any time", id("pick:any")),
            ...(last ? [] : [button(me && mineAsk === "maybe" ? 1 : 2, "🤔", "Maybe", id("maybe"))]),
            button(me && mineAsk === "no" ? 4 : 2, "❌", isToday ? "No" : "Can't", id("no")),
          ),
          row(
            ...(showGames ? [] : [button(2, "🎮", "Different game", id("diffgame"))]),
            button(typed !== null ? 3 : 2, "⌨️", typed !== null ? `Other time: ${timeLabel(w, typed, day)}` : "Other time", id("custom")),
          ),
        ];
      }),
    ),
    Match.when("game", () =>
      Effect.gen(function* () {
        const v = yield* votes(day, "game");
        const list = yield* games.list();
        // everyone's voted and we're still here: it's split, so the picks are out and you re-vote
        const split = ps.every((p) => v[p]);
        const picks = split ? yield* gameVotesLine(day) : null;
        return [
          text(`## 🕹️ What are we playing? · ${date}\n${split ? "### 🔁 Split vote! Re-vote until two of you agree" : `✅ All ${ps.length} are in!`}`),
          text(split ? `🗳️ ${picks}` : ps.map((p) => `${v[p] ? "🗳️" : "⏳"} ${mention(p)}`).join("　")),
          text(
            split
              ? `-# Everyone picked something different. Talk it out, then pick again: two of you on the same game and it's settled.\n${closes.replace("No vote by then = night's off and you get roasted 🔥", "Still split by then = night's off")}`
              : `-# 🤫 Votes stay secret until everyone's voted · then most votes wins · a split means a re-vote\n${closes}`,
          ),
          // a dropdown needs at least one option; with an empty game list, suggesting is the way in
          ...(list.length
            ? [
                row({
                  type: 3,
                  custom_id: id("game"),
                  placeholder: split ? "🔁 Change your pick…" : "🎯 Pick a game…",
                  options: list.map((g) => ({
                    label: g.name,
                    value: g.name,
                    emoji: { name: g.emoji ?? "🎮" },
                    description: g.plays ? `Played ${g.plays}×` : undefined,
                    // your vote shows as picked
                    default: !!me && v[me]?.toLowerCase() === g.name.toLowerCase(),
                  })),
                }),
              ]
            : [text("*The game list is empty. ➕ Suggest one!*")]),
          row(button(1, "➕", "Suggest a game", id("suggest")), out),
        ];
      }),
    ),
    Match.when("time", () =>
      Effect.gen(function* () {
        const v = yield* votes(day, "time");
        const until = yield* votes(day, "until");
        const f = fit(ps, v, until, w.now);
        const at = (t: number) => `**${timeLabel(w, t, day)}**`;
        const hidden = yield* secret(n);
        const lead = f.start === null || hidden ? null : Math.max(...ps.filter((p) => v[p]).map((p) => Number(v[p])));
        const lines = hidden
          ? [ps.map((p) => `${v[p] ? "🗳️" : "⏳"} ${mention(p)}`).join("　")]
          : ps.map((p) => {
              const leave = until[p] ? ` · 🏁 leaves ${at(Number(until[p]))}` : "";
              return v[p] ? `🕐 ${mention(p)} from ${at(Number(v[p]))}${leave}` : `⏳ ${mention(p)}${leave}`;
            });
        const waiting = ps.filter((p) => !v[p]);
        const leaver = f.end !== null ? ps.find((p) => Number(until[p]) === f.end)! : null;
        const deadline = f.end !== null ? ` · start by ${at(f.end - MIN_TOGETHER)} so we get an hour before ${mention(leaver!)} leaves` : "";
        let status: string;
        if (hidden) {
          // a leave-by is shown without its owner, so nobody picks a start that's too late
          const who = me && Number(until[me]) === f.end ? "You have" : "Someone has";
          const limit = f.end !== null ? `\n-# 🏁 ${who} to leave by ${at(f.end)}, so start by ${at(f.end - MIN_TOGETHER)} to get an hour together.` : "";
          status = `-# 🤫 Picks stay secret until everyone's chosen · tap the earliest time you can start (tap again to take it back) · have to leave early? Tap 🏁 Leave by${limit}`;
        } else if (f.conflict) {
          const c = f.conflict;
          status = [
            `### ⚠️ Doesn't fit yet`,
            c.bumped
              ? `${mention(c.leaver)} has to leave by ${at(c.leaveBy)}, but the earliest we can still start is ${at(f.start!)}. That's under an hour together.`
              : `${mention(c.leaver)} has to leave by ${at(c.leaveBy)}, but ${c.late.map(mention).join(" & ")} can't start before ${at(c.lateFrom)}. That's under an hour together.`,
            `-# Fix it: pick an earlier start, push your 🏁 leave-by, or tap 🚪 I'm out.`,
          ].join("\n");
        } else if (f.start === null) {
          status = `-# Tap the earliest time you can start (tap again to take it back). Have to leave early? Tap 🏁 Leave by.${deadline}`;
        } else if (!f.ready) {
          status = `-# So far we'd start at ${at(f.start)}${f.end !== null ? ` and play until ${at(f.end)}` : ""} · waiting on ${waiting.map(mention).join(" ")}${deadline}`;
        } else {
          status = `-# Starting at ${at(f.start)}`;
        }
        // while secret, custom picks get no button of their own (that would give them away), except
        // your own on your private copy
        const shown = hidden ? (me && v[me] ? { [me]: v[me] } : {}) : v;
        const mine = me ? Number(v[me]) : null;
        const times = timeOptionsFor(w, n, shown).map((t) => {
          const count = hidden ? 0 : ps.filter((p) => v[p] === String(t)).length;
          const style = me ? (t === mine ? 3 : 2) : t === lead ? 3 : 2;
          const b = button(style, null, `${timeLabel(w, t, day)}${count ? ` · ${count}` : ""}`, id(`time:${t}`));
          // on your copy, starts that leave you under an hour before your own 🏁 leave-by are greyed out
          const tooLate = me && until[me] && Number(until[me]) - t < MIN_TOGETHER && t !== mine;
          return tooLate ? { ...b, disabled: true } : b;
        });
        const myLeave = me && until[me] ? `Leave by ${timeLabel(w, Number(until[me]), day)}` : "Leave by";
        // the game vote is decided, so it's revealed
        const gameVotes = n.note ? null : yield* gameVotesLine(day);
        const notes = [...(gameVotes ? [`🗳️ ${gameVotes}`] : []), ...(n.note ? n.note.split("\n") : [])];
        // ⚡ tonight's card: a quick row of its own, worked out at the tap (so its labels never go stale)
        const isToday = day === today(w);
        const quick = isToday
          ? [row(...QUICK.map((m) => (m === 0 ? button(1, "⚡", "Now", id("soon:0")) : button(2, null, m === 60 ? "In 1 h" : `In ${m} min`, id(`soon:${m}`)))))]
          : [];
        return [
          text(`## ⏰ What time? · ${date}\n${notes.map((l) => `-# ${l}\n`).join("")}### ${yield* games.emojiFor(n.game!)} ${n.game} it is!`),
          text(
            `Pick the **earliest** time you can start. We kick off when everyone's ready.${isToday ? " Free already? Tap ⚡ **Now**: all three on it and we start on the spot." : ""}\n${lines.join("\n")}`,
          ),
          text(`${status}${f.ready ? "" : `\n${closes}`}`),
          ...quick,
          ...rows([...times, button(1, "✏️", "Other time", id("custom")), button(me && until[me] ? 1 : 2, "🏁", myLeave, id("leaveby")), out]),
        ];
      }),
    ),
    Match.when("set", () =>
      Effect.gen(function* () {
        // 🗄️ the night is over: a finished record of what happened (no buttons, no picks, no slowpokes)
        if (yield* nightOver(n, w.now)) {
          const db = yield* Db;
          // who was actually in the night's room, and when the last of them left (not when the
          // room was archived, a while later); no voice data: nothing said about either
          const roomIds = (yield* db.select({ id: rooms.channel_id }).from(rooms).where(eq(rooms.day, day))).map((r) => r.id);
          const segs = roomIds.length
            ? yield* db
                .select()
                .from(voiceSegments)
                .where(and(inArray(voiceSegments.channel_id, roomIds), inArray(voiceSegments.user_id, [...ps]), gte(voiceSegments.last_seen, n.start_at! - 3600)))
            : [];
          const first = new Map<string, number>();
          for (const s of segs) first.set(s.user_id, Math.min(first.get(s.user_id) ?? Infinity, s.started_at));
          const played = [...first].sort((a, b) => a[1] - b[1]).map(([u]) => u);
          const end = segs.length && segs.every((s) => !s.open) ? Math.max(...segs.map((s) => s.ended_at ?? s.last_seen + 60)) : null;
          const mins = end ? Math.round((end - n.start_at!) / 60) : 0;
          const span = mins >= 60 ? `${Math.floor(mins / 60)} h${mins % 60 ? ` ${mins % 60} min` : ""}` : `${mins} min`;
          const length = end && end > n.start_at! ? ` · ended **${timeLabel(w, end, day)}** (${span})` : "";
          return [
            text(`## ✅ Game night · ${date}`),
            text(`### ${yield* games.emojiFor(n.game!)} ${n.game}\n🕐 Started **${timeLabel(w, n.start_at!, day)}**${length}${played.length ? `\n👥 ${played.map(mention).join(" ")}` : ""}`),
          ];
        }
        // different times aren't a tie: we start when the last person is free. Credit them.
        const v = yield* votes(day, "time");
        const picks = ps.filter((p) => v[p]).map((p) => Number(v[p]));
        const latest = Math.max(...picks);
        const slowpokes = ps.filter((p) => Number(v[p]) === latest);
        // 🎧 a night the bot started because everyone showed up (or started earlier than the picks said):
        // the card says what happened, not what was picked
        const record = (yield* getSetting(SHOWED(day))) as Showed | undefined;
        const early = picks.length > 0 && n.reminded && latest > n.start_at! + 60;
        const readied = early
          ? (yield* (yield* Db).select({ user_id: gameNightVotes.user_id }).from(gameNightVotes).where(and(eq(gameNightVotes.day, day), eq(gameNightVotes.stage, "ready")))).map((r) => r.user_id)
          : [];
        // ⚡ an early start says how it happened: all three tapped Ready, or all three were here
        const allReady = early && ps.every((p) => readied.includes(p));
        // ⚡ the night began on someone's Now (locked and started the same minute, at their pick): say so
        const saidNow = n.reminded && !early && Math.abs(latest - n.start_at!) <= 60 && n.start_at! - (n.stage_at ?? 0) < 120 ? slowpokes : [];
        const flavour = record?.showed.length
          ? `
-# 🎧 Showed up: ${record.showed.map(mention).join(" ")}. Being there counts as a yes.`
          : allReady
            ? `
-# ⚡ Everyone tapped Ready, so it started at ${timeLabel(w, n.start_at!, day)} (was ${timeLabel(w, latest, day)}).`
            : early
            ? `
-# 🕐 The picks said ${timeLabel(w, latest, day)}, but everyone was already here, so it started at ${timeLabel(w, n.start_at!, day)}.`
            : saidNow.length
              ? `\n-# ⚡ ${saidNow.map(mention).join(" & ")} said now.`
              : // (by the minute: three ⚡ Now taps seconds apart have no slowpoke)
          picks.length === ps.length && Math.floor(Math.min(...picks) / 60) < Math.floor(latest / 60)
            ? `\n-# 🐢 Slowpoke of the night: ${slowpokes.map(mention).join(" & ")} (free from ${timeLabel(w, latest, day)}). Everyone else, warm up!`
            : "";
        const until = yield* votes(day, "until");
        const end = Object.values(until).length ? Math.min(...Object.values(until).map(Number)) : null;
        const leavers = end === null ? [] : ps.filter((p) => Number(until[p]) === end);
        const timeVotes = yield* timeVotesLine(day);
        const gameVotes = yield* gameVotesLine(day);
        const endLine = end === null ? "" : `\n🏁 until **${timeLabel(w, end, day)}** (${leavers.map(mention).join(" & ")} ${leavers.length > 1 ? "have" : "has"} to leave)`;
        // ⏰ who said they'd be late (before the start; after it, their slips say it)
        const lateBy = n.reminded ? {} : yield* (yield* Attendances).etas(day);
        const planned = n.planned_start ?? n.start_at!;
        const lateLine = Object.keys(lateBy).length
          ? `\n⏰ Running late: ${ps
              .filter((p) => lateBy[p])
              .map((p) => `${mention(p)} +${Math.round((lateBy[p] - planned) / 60)} min`)
              .join(" · ")}${planned !== n.start_at ? ` · start moved from ${timeLabel(w, planned, day)}` : ""}`
          : "";
        const history = n.start_at! < w.now - 3 * 3600;
        // started: who's in (no earlier picks), the time as now, and no "running late?" for people already in the room
        const started = n.reminded && n.start_at! <= w.now + 60;
        const askVotes = yield* votes(day, "ask");
        // started means all three (showing up needs everyone; a "not tonight" who turns up is in)
        const inTonight = started ? [...ps] : ps.filter((p) => askVotes[p] !== "no");
        const arrived = started
          ? (yield* (yield* Db)
              .select({ user_id: nightAttendance.user_id })
              .from(nightAttendance)
              .where(and(eq(nightAttendance.day, day), eq(nightAttendance.state, "arrived")))).map((a) => a.user_id)
          : [];
        const allHere = started && inTonight.every((p) => arrived.includes(p));
        const when_ = started ? `🟢 On now · started **${timeLabel(w, n.start_at!, day)}**` : `🕐 **${timeLabel(w, n.start_at!, day)}** · ${ts(n.start_at!, "R")}`;
        const who = started ? inTonight.map(mention).join(" ") : (timeVotes ?? ps.map(mention).join(" "));
        // after the start: who's on the way, by when ("🏃 @a ~17:08")
        const etasNow = started ? yield* (yield* Attendances).etas(day) : {};
        const onTheWay = ps.filter((p) => etasNow[p] && !arrived.includes(p));
        const etaLine = onTheWay.length ? `
${onTheWay.map((p) => `🏃 ${mention(p)} ~${timeLabel(w, etasNow[p], day)}`).join(" · ")}` : "";
        // ⚡ tonight, before the start: all three ready and it starts now
        const canReady = !n.reminded && n.start_at! > w.now && day === today(w);
        const ready = canReady ? yield* readyNow(day) : [];
        const readyLine = ready.length ? `\n⚡ Ready now: ${ready.map(mention).join(" ")}${ready.length < ps.length ? ` · all ${ps.length} and we start on the spot` : ""}` : "";
        return [
          text(`## 🎉 Game night is ON · ${date}`),
          text(
            `### ${yield* games.emojiFor(n.game!)} ${n.game}\n${when_}${endLine}${lateLine}${etaLine}${readyLine}\n👥 ${who}${flavour}`,
          ),
          ...(gameVotes ? [text(`-# 🗳️ ${gameVotes}`)] : []),
          ...(history || allHere
            ? []
            : [
                text(n.reminded ? "-# ⏰ Running late? Tap your ETA:" : "-# ⏰ Running late? Tap how late: we wait for you, so the start moves for everyone (tap again to undo)"),
                row(...[5, 15, 30, 60].map((m) => button(2, "🏃", m === 60 ? "+1 h" : `+${m} min`, id(`late:${m}`)))),
              ]),
          row(
            ...(canReady ? [button(me && ready.includes(me) ? 3 : 1, "⚡", "Ready now", id("readynow"))] : []),
            ...(n.event_id
              ? [{ type: 2, style: 5, emoji: { name: "📅" }, label: "Event", url: `https://discord.com/events/${config.guildId}/${n.event_id}` }]
              : []),
            button(2, "🚪", "Can't make it", id("out")),
          ),
        ];
      }),
    ),
    Match.when("off", () =>
      Effect.gen(function* () {
        return [
          text(`## 😴 No game night · ${date}`),
          text(n.note ?? "Maybe tomorrow 🫡"),
          ...(yield* revealOff(day)),
          // still today (or a planned day ahead): let anyone who changed their mind start it over
          ...(day >= today(w) ? [row(button(2, "🔄", "Changed our minds? Reopen", id("reopen")))] : []),
        ];
      }),
    ),
    Match.exhaustive,
  );
  // 🎧 who's in voice right now, so whoever looks at the card knows someone's waiting
  if (!me && day === today(w) && !(n.stage === "set" && n.reminded)) {
    // (as the showing-up check last saw it, on every voice change: the same picture it acts on)
    const here = ((yield* getSetting(IN_VOICE(day))) as string[] | undefined) ?? [];
    if (here.length) body = [...body, text(`-# 🎧 In voice now: ${here.map(mention).join(" ")}`)];
  }
  if (me) {
    // your private panel: just your answer and the buttons to change it. The card above already
    // shows everyone's progress, so it isn't repeated here.
    type Row = { type: number; components: { custom_id: string; label: string }[] };
    const controls = (body as Row[]).filter((c) => c.type === 1);
    // (the one-tap card colours your own answer itself)
    body = [...(notice ? [text(notice)] : []), text(yield* yourVote(n, me)), ...controls, text("-# Tap to change your answer.")];
  }
  return {
    flags: IS_COMPONENTS_V2 | (me ? EPHEMERAL : 0),
    allowed_mentions: { parse: [] as string[] },
    components: [{ type: 17, accent_color: COLORS[n.stage], components: body }],
  };
});

/** The top of your private panel: what you've answered for the night's current step. */
const yourVote = Effect.fnUntraced(function* (n: Night, me: string) {
  const w = yield* when;
  const games = yield* Games;
  const isToday = n.day === today(w);
  const tonight = isToday ? "tonight" : `on ${weekdayOf(n.day)}`;
  const title = `### 🔒 Your vote · ${isToday ? "today" : weekdayOf(n.day)}`;
  return yield* Match.value(n.stage).pipe(
    Match.when("ask", () =>
      Effect.gen(function* () {
        const v = (yield* votes(n.day, "ask"))[me];
        const later = n.paused_until
          ? `I'll ask you again at ${stamp(w, n.paused_until)}.`
          : `Once everyone's answered (and nobody said no), it goes on hold for ${HOLDS[Math.min(n.maybes, HOLDS.length - 1)] / 3600} h and I'll ask you again.`;
        // say exactly what you answered: the time (or any time) and the game
        const t = (yield* votes(n.day, "time"))[me];
        const any = (yield* anyTime(n.day)).includes(me);
        const g = (yield* votes(n.day, "game"))[me] ?? (yield* assumedGame());
        const game = g ? ` · ${yield* games.emojiFor(g)} ${g}` : "";
        const line =
          v === "yes" && t
            ? Number(t) <= w.now
              ? `✅ You're in, **now**${game}`
              : `✅ You're in from **${timeLabel(w, Number(t), n.day)}**${game}`
            : v === "yes" && any
              ? `✅ You're in, **any time**${game}`
              : v === "yes"
            ? `✅ You're **in** ${tonight}.`
            : v === "no"
              ? `✖️ You said **${isToday ? "not today" : "you can't"}**.`
              : v === "maybe" && !finalCall(n)
                ? `🤔 You said **maybe**. ${later}`
                : finalCall(n)
                  ? `⏰ Final call: are you in ${tonight}? No more maybes.`
                  : n.maybes
                    ? `⏰ Decision time: are you in ${tonight}?`
                    : `Are you in ${tonight}?`;
        return `${title}\n${line}`;
      }),
    ),
    Match.when("game", () =>
      Effect.gen(function* () {
        const v = (yield* votes(n.day, "game"))[me];
        return `${title}\n${v ? `🗳️ You picked ${yield* games.emojiFor(v)} **${v}**` : "🎯 Pick a game:"}`;
      }),
    ),
    Match.when("time", () =>
      Effect.gen(function* () {
        const v = (yield* votes(n.day, "time"))[me];
        const leaves = yield* votes(n.day, "until");
        const until = leaves[me];
        const start = v ? `🕐 You can start from **${timeLabel(w, Number(v), n.day)}**.` : "🕐 When can you start? Tap the earliest time:";
        // someone else's leave-by limits your start too (who it is stays secret)
        const end = Object.values(leaves).length ? Math.min(...Object.values(leaves).map(Number)) : null;
        const theirs =
          end !== null && Number(until) !== end
            ? `\n-# 🏁 Someone has to leave by ${timeLabel(w, end, n.day)}, so start by ${timeLabel(w, end - MIN_TOGETHER, n.day)} to get an hour together.`
            : "";
        return `${title}\n${start}${until ? `\n🏁 You have to leave by **${timeLabel(w, Number(until), n.day)}**.` : ""}${theirs}`;
      }),
    ),
    Match.when("set", () =>
      Effect.map(
        games.emojiFor(n.game!),
        (emoji) => `${title}\n🎉 It's on: ${emoji} **${n.game}** at **${timeLabel(w, n.start_at!, n.day)}**.${n.reminded ? "" : "\n-# ⏰ Running late? Tap how late:"}`,
      ),
    ),
    Match.when("off", () => Effect.succeed(`${title}\n😴 Game night's off.`)),
    Match.exhaustive,
  );
});

/** Ephemeral "which day?" picker for planning ahead: today plus the next 6 days. */
export const planPickerCard = Effect.gen(function* () {
  const db = yield* Db;
  const first = today(yield* when);
  const [fy, fm, fd] = first.split("-").map(Number);
  const days = Array.from({ length: 7 }, (_, i) => calendar(fy, fm, fd, i).iso);
  const existing = yield* db
    .select({ day: gameNights.day, stage: gameNights.stage })
    .from(gameNights)
    .where(and(gte(gameNights.day, days[0]), lte(gameNights.day, days[6])));
  const has = new Map(existing.map((n) => [n.day, n.stage]));
  const mark: Record<Stage, string> = { ask: "🗳️", game: "🕹️", time: "⏰", set: "🎉", off: "😴" };
  const buttons = days.map((d, i) => {
    const label = i === 0 ? "Today" : i === 1 ? "Tomorrow" : `${weekdayOf(d).slice(0, 3)} ${Number(d.slice(8))}`;
    const stage = has.get(d);
    return button(stage ? 2 : 1, stage ? mark[stage] : null, label, `plan:${d}`);
  });
  return {
    flags: IS_COMPONENTS_V2 | EPHEMERAL,
    components: [
      {
        type: 17,
        accent_color: COLORS.ask,
        components: [
          text("## 📅 Plan a game night\nPick a day and I'll post its poll in the game-night channel, with your ✅ already in."),
          text("-# Days with an icon already have a poll, so tapping them just links to it. One poll per day, always."),
          ...rows(buttons),
        ],
      },
    ],
  };
});

const modal = (custom_id: string, title: string, input: object) => ({
  custom_id,
  title,
  components: [{ type: 1, components: [{ type: 4, custom_id: "value", style: 1, required: true, ...input }] }],
});

export const suggestModal = (day: string) =>
  modal(`gn:${day}:suggest`, "Suggest a game", { label: "Game name", placeholder: "Lethal Company", max_length: 60 });

export const customTimeModal = (day: string) =>
  modal(`gn:${day}:custom`, "Pick your own start time", { label: "Earliest time you can start (HH:MM)", placeholder: "20:15", max_length: 5 });

/** ⌨️ "Other time" on a "coming?" message: when you'll be there (the asked person's id rides along). */
export const comingTimeModal = (day: string, who: string) =>
  modal(`gn:${day}:comingat:${who}`, "When can you be there?", { label: "There by (HH:MM)", placeholder: "20:45", max_length: 5 });

/** 🏁 "I have to leave by…", prefilled with your current one; submitting it empty clears it. */
export const leaveBy = Effect.fnUntraced(function* (day: string, user: string) {
  const w = yield* when;
  const current = (yield* votes(day, "until"))[user];
  return modal(`gn:${day}:until`, "When do you have to leave?", {
    label: "Leave by (HH:MM). Leave empty for no limit",
    placeholder: "22:30",
    max_length: 5,
    required: false,
    ...(current ? { value: clock(w, Number(current)) } : {}),
  });
});

/** Testing/maintenance: wipe a day's night (card, nudge, event, votes). */
export const wipeNight = Effect.fnUntraced(function* (day: string) {
  const config = yield* AppConfig;
  const db = yield* Db;
  const discord = yield* Discord;
  const n = yield* (yield* Nights).get(day);
  if (!n) return { reset: false };
  if (n.message_id) yield* discord.deleteMessage(config.gameChannelId, n.message_id).pipe(Effect.ignore);
  yield* clearNudge(n);
  if (n.event_id) yield* discord.deleteEvent(n.event_id).pipe(Effect.ignore);
  yield* db.transaction((tx) =>
    Effect.gen(function* () {
      yield* clearDay(tx, day);
      yield* tx.delete(gameNights).where(eq(gameNights.day, day));
    }),
  );
  return { reset: true };
});

/** A day's votes and attendance (reopen and reset start the day over). */
const clearDay = (tx: DbTx, day: string) =>
  Effect.gen(function* () {
    yield* tx.delete(gameNightVotes).where(eq(gameNightVotes.day, day));
    yield* tx.delete(nightAttendance).where(eq(nightAttendance.day, day));
  });

// ---------------------------------------------------------------- the service

/** What the night's code runs on. */
type Needs = AppConfig | Db | Discord | Nights | Games | Attendances | Panels | Alerts | Snoozes | Roasts | Streaks | Voice | Spontaneous | Presence | BotVoice | Tts;

const makeGameNight = Effect.gen(function* () {
  // the services, captured once; a call's own overrides (quiet, stand-in players) still come from
  // the caller, since providing merges this over the caller's context
  const ctx = yield* Effect.context<Needs>();
  const bound =
    <Args extends ReadonlyArray<unknown>, A, E>(f: (...args: Args) => Effect.Effect<A, E, Needs>) =>
    (...args: Args) =>
      Effect.provideContext(f(...args), ctx);
  return {
    /** Post a day's card if there isn't one yet (see openNight). */
    startNight: (...args: Parameters<typeof openNight>) => bound(openNight)(...args).pipe(Effect.withSpan("GameNight.startNight", { attributes: { by: args[0] ?? "the clock", day: args[2] ?? "today" } })),
    retryUnposted: Effect.provideContext(retryCards, ctx),
    refreshOpen: Effect.provideContext(refreshCards, ctx),
    closeStale: Effect.provideContext(closeStaleCards, ctx),
    refresh: bound(refreshCard),
    syncPanels: bound(syncCopies),
    act: (day: string, user: string, action: string, value: string | undefined, later: Deferred) =>
      Effect.provideContext(actOn(day, user, action, value, (e) => later(Effect.provideContext(e, ctx))), ctx),
    bailFromSlip: bound(bailOn),
    postRoast: (day: string) => Effect.provideContext(postRoastOf(day), ctx),
    dueRoasts: Effect.provideContext(dueRoastsNow, ctx),
    maintain: Effect.provideContext(maintainAll, ctx).pipe(Effect.withSpan("GameNight.maintain")),
    upcomingStarts: bound(upcoming),
    preciseStarts: bound(startsDue),
    /** ⚔️ Everyone's here early: start the night now (see earlyBirds); live.ts calls it on every voice change. */
    early: bound(earlyBirds),
    startOnTime: (n: Night, stop?: Effect.Effect<void>) => Effect.provideContext(startAt(n, stop), ctx).pipe(Effect.withSpan("GameNight.startOnTime", { attributes: { day: n.day, game: n.game } })),
    render: (day: string, viewer?: string, notice?: string) => Effect.provideContext(renderCard(day, viewer, notice), ctx),
    planPicker: Effect.provideContext(planPickerCard, ctx),
    leaveByModal: bound(leaveBy),
    resetNight: bound(wipeNight),
    /** 📞 Minute job: calls due to whoever sank tonight by not voting, and series that end. */
    calls: Effect.provideContext(callGhosts, ctx).pipe(Effect.withSpan("GameNight.calls")),
    /** 📞 Her tap on a call: what the call now says. */
    answerCall: (day: string, user: string, yes: boolean) => Effect.provideContext(answerCall(day, user, yes), ctx),
    /** 🧪 One real call, marked as a test (the test bot only). */
    testCall: bound(testCall),
  };
});

/** 🎮 The daily game-night planner: the card, its votes, deadlines, roasts and the start. */
export class GameNight extends Context.Service<GameNight, Effect.Success<typeof makeGameNight>>()("meme-bot/gamenight") {
  static readonly layer = Layer.effect(GameNight, makeGameNight);
}
