// 📞 Calling a ghost (30 Nov, the owner: "can bot start calling her on discord directly, whenever
// she fails to vote in time? once every 15 minutes until she votes"): from the call-off with her as
// a ghost, a round every 15 minutes in her DM (five rings 5 s apart, a voicemail as a real voice
// message, the question with ✅ / ❌); it stops on a tap, on joining the other two in voice, or at
// midnight. Her late yes puts the night back on only if the other two said yes. Closed DMs: one
// call per round in #game-night. On the test clock: the rings' 5 s gaps are driven by the test.
import { expect, it } from "@effect/vitest";
import { eq } from "drizzle-orm";
import { Effect, Layer } from "effect";
import * as TestClock from "effect/testing/TestClock";
import { gameNights, gameNightVotes, games, settings, voiceSegments, lobbyPrompts, rooms, sessions, fleeting, nightCards, nightAttendance, readyRooms, gameAliases, activityGuesses, panels } from "../src/db/schema.js";
import { Db } from "../src/db/db.js";
import { Interactions } from "../src/interactions.js";
import { GameNight, CALL_LINES, RING_LINES, voicemailLine } from "../src/gamenight.js";
import { Presence } from "../src/presence.js";
import { Tts, TtsUnavailable } from "../src/tts.js";
import { harness, json, routes } from "./fx.js";

const fake = { pcmFails: false };
/** A second of a 440 Hz tone, as Edge's samples would come. */
const tone = () => Int16Array.from({ length: 24000 }, (_, i) => Math.round(8000 * Math.sin((2 * Math.PI * 440 * i) / 24000)));
const FakeTts = Layer.succeed(
  Tts,
  Tts.of({
    synth: (text) => Effect.succeed({ audio: new TextEncoder().encode(text), engine: "edge" as const }),
    pcm: () => (fake.pcmFails ? Effect.fail(new TtsUnavailable({ engine: "edge", detail: "refused" })) : Effect.sync(tone)),
  }),
);

const T0 = Date.parse("2026-11-06T18:00:00Z"); // Friday 20:00 in Vilnius
const h = harness({
  tables: [gameNights, gameNightVotes, games, settings, voiceSegments, lobbyPrompts, rooms, sessions, fleeting, nightCards, nightAttendance, readyRooms, gameAliases, activityGuesses, panels],
  seed: (t) => t.db.insert(games).values([{ name: "World of Warcraft", emoji: "⚔️", added_at: "x", plays: 3 }]),
  discord: { firstId: 91000, routes: [routes.noVoiceState, routes.lobbyOnly] },
  clock: "test",
  env: { GHOST_CALLS: "c" },
  tts: FakeTts,
});
const calls = h.calls;
const DAY = "2026-11-06";
const real = (ms = 20) => TestClock.withLive(Effect.sleep(ms));
/** Let the round's runner work: `secs` seconds of test clock, a real moment for each. */
const runFor = (secs: number) =>
  Effect.gen(function* () {
    for (let i = 0; i < secs; i++) {
      yield* real();
      yield* TestClock.adjust(1000);
    }
    yield* real(60);
  });
/** Drive the test clock until the round in flight has sent its question (or the series ended, or there is none). */
const finishRound = Effect.gen(function* () {
  for (let i = 0; i < 1500; i++) {
    const v = yield* series;
    if (!v || v.done || ((v.step ?? 0) >= 7 && v.q)) return yield* real(40);
    yield* real(25);
    yield* TestClock.adjust(1000);
  }
  return yield* Effect.die(new Error("the round never finished"));
});
/** Drive it until the round has sent `n` rings. */
const untilRings = (n: number) =>
  Effect.gen(function* () {
    for (let i = 0; i < 1500; i++) {
      if (((yield* series)?.rings ?? []).length >= n) return;
      yield* real(25);
      if (i % 4 === 3) yield* TestClock.adjust(1000);
    }
    return yield* Effect.die(new Error(`never got ${n} rings`));
  });
const at = (min: number) => Effect.andThen(TestClock.setTime(T0 + min * 60_000), real(30));

/** Tonight's first question, open since 15:00 local: a and b said yes (b: `bSays`), c never answered. */
const ghostNight = (bSays: "yes" | "no" = "yes") =>
  Effect.gen(function* () {
    fake.pcmFails = false;
    yield* TestClock.setTime(T0);
    const db = yield* Db;
    yield* db.insert(gameNights).values({ day: DAY, stage: "ask", message_id: "card", stage_at: T0 / 1000 - 5 * 3600 });
    const then = new Date(T0 - 3 * 3600_000).toISOString();
    yield* db.insert(gameNightVotes).values([
      { day: DAY, stage: "ask", user_id: "a", choice: "yes", voted_at: then },
      { day: DAY, stage: "ask", user_id: "b", choice: bSays, voted_at: then },
    ]);
    // the deadline has passed: the minute job calls it off, then starts the first round
    yield* GameNight.use((g) => g.maintain);
    yield* GameNight.use((g) => g.calls);
  });

const tick = GameNight.use((g) => g.calls);
const night = Effect.flatMap(Db, (db) => Effect.map(db.select().from(gameNights).where(eq(gameNights.day, DAY)), (r) => r[0]!));
const series = Effect.flatMap(Db, (db) => Effect.map(db.select().from(settings).where(eq(settings.key, `gn:calls:${DAY}:c`)), (r) => r[0]?.value as any));
const dmOpens = () => calls.filter((c) => c.method === "POST" && c.path === "/users/@me/channels");
/** Everything posted in the DM (its channel is the first id the stub handed out after the call-off). */
const inDm = () => {
  const ch = (calls.find((c) => c.method === "POST" && c.path.startsWith("/channels/") && /📞 Klodas is calling|ring/.test(String(c.body?.content))) ?? { path: "" }).path;
  return calls.filter((c) => c.method === "POST" && c.path === ch);
};
const kindOf = (c: { body: any }) =>
  c.body?.payload_json?.flags === 8192 ? "voicemail" : String(c.body?.content).startsWith("📞 **Call") ? "question" : String(c.body?.content).startsWith("🎙️") ? "voicemail-text" : "ring";
const questions = () => calls.filter((c) => c.method === "POST" && String(c.body?.content ?? "").includes("📞 **Call"));
const deletes = () => calls.filter((c) => c.method === "DELETE").map((c) => c.path.split("/").pop());
/** Her tap on the question still up (in the DM: no member, `user`). */
const tapCall = (yes: boolean, user = "c") =>
  Effect.flatMap(series, (s) =>
    Effect.map(
      Interactions.use((x) =>
        x.handle({ type: 3, token: "tok", channel_id: s?.ch ?? "dm", user: { id: user, username: user }, message: { id: s?.q ?? s?.oldQ ?? "m", flags: 0 }, data: { custom_id: `gn:${DAY}:call:${yes ? "yes" : "no"}` } }),
      ),
      (r) => r as any,
    ),
  );

it.effect("a round: five rings 5 s apart, a voicemail as a real voice message, then the question with two buttons", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    expect((yield* night).stage).toBe("off");
    yield* finishRound;
    expect(dmOpens().map((c) => c.body)).toEqual([{ recipient_id: "c" }]);
    const dm = inDm();
    expect(dm.map(kindOf)).toEqual(["ring", "ring", "ring", "ring", "ring", "voicemail", "question"]);
    expect(dm.slice(0, 5).map((c) => c.body.content)).toEqual(RING_LINES);
    // the voicemail: flag 8192, its length and waveform on the attachment, Ogg audio, no text
    const vm = dm[5]!.body;
    expect(vm.payload_json.flags).toBe(8192);
    expect(vm.payload_json.content).toBeUndefined();
    const att = vm.payload_json.attachments[0];
    expect([att.filename, att.duration_secs]).toEqual(["voice-message.ogg", 1]);
    expect(Buffer.from(att.waveform, "base64").length).toBeGreaterThan(50);
    expect(vm["files[0]"]).toMatchObject({ file: "voice-message.ogg", type: "audio/ogg" });
    const q = dm[6]!.body;
    expect(q.content).toBe(`📞 **Call 1** · ${CALL_LINES[0]!.replace("{others}", "you there and you there")}\n-# A new call every 15 minutes until you answer, or midnight.`);
    expect(q.components[0].components.map((b: any) => [b.label, b.custom_id])).toEqual([
      ["I'm in", `gn:${DAY}:call:yes`],
      ["Not tonight", `gn:${DAY}:call:no`],
    ]);
  }).pipe(h.provide),
);

it.effect("every 15 minutes a new round: the last rings go at once, its question when the new one comes, the voicemails stay", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    yield* finishRound;
    const first = yield* series;
    for (const m of [1, 5, 14]) {
      yield* at(m);
      yield* tick;
    }
    expect(questions()).toHaveLength(1);
    yield* at(15);
    yield* tick;
    yield* real(60);
    // the rings went at the start of round 2; the question stays up to tap while it rings
    expect(deletes()).toEqual(first.rings);
    yield* finishRound;
    expect(questions().map((c) => c.body.content.slice(0, 13))).toEqual(["📞 **Call 1**", "📞 **Call 2**"]);
    expect(deletes()).toEqual([...first.rings, first.q]);
    expect(deletes()).not.toContain(first.vm[0]);
    expect((yield* series).vm).toHaveLength(2);
  }).pipe(h.provide),
);

it.effect("a tap while it rings stops the rest of the round at once; the rings go, the tapped call becomes the result", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    yield* finishRound;
    yield* at(15);
    yield* tick;
    yield* untilRings(2); // two rings of round 2
    const before = inDm().length;
    const r = yield* tapCall(false);
    expect([r.type, r.data.content, r.data.components]).toEqual([7, "😴 Noted: not tonight. The roast stands.", []]);
    yield* runFor(30);
    // nothing more this round (at most a ring already on its way, and that one is deleted too)
    const late = inDm().slice(before);
    expect(late.map(kindOf).every((k) => k === "ring")).toBe(true);
    expect(late.length).toBeLessThanOrEqual(1);
    const s = yield* series;
    for (const id of s.rings) expect(deletes()).toContain(id);
    expect(s.done).toBe("no");
  }).pipe(h.provide),
);

it.effect("a restart in the middle of a round: it goes on from the step it stopped at, no repeat, no gap", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    yield* finishRound;
    // round 2 claimed with two rings out, then the copy died (its runner is gone)
    const db = yield* Db;
    const s = yield* series;
    yield* db
      .update(settings)
      .set({ value: { ...s, n: 2, next: T0 / 1000 + 30 * 60, step: 2, stepAt: T0 / 1000 + 15 * 60, rings: ["r1", "r2"], oldQ: s.q, q: undefined } })
      .where(eq(settings.key, `gn:calls:${DAY}:c`));
    const sentBefore = inDm().length;
    yield* at(16);
    yield* tick;
    yield* finishRound;
    const now = inDm().slice(sentBefore);
    expect(now.map(kindOf)).toEqual(["ring", "ring", "ring", "voicemail", "question"]);
    expect(now.slice(0, 3).map((c) => c.body.content)).toEqual(RING_LINES.slice(2));
    expect(now[4]!.body.content).toMatch(/^📞 \*\*Call 2\*\*/);
  }).pipe(h.provide),
);

it.effect("two copies of the minute job at once: one round", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    yield* finishRound;
    yield* at(15);
    yield* Effect.all([tick, tick, tick], { concurrency: "unbounded" });
    yield* finishRound;
    expect(questions()).toHaveLength(2);
    expect(inDm().filter((c) => kindOf(c) === "ring")).toHaveLength(10);
  }).pipe(h.provide),
);

it.effect("no voicemail audio (or Discord refuses it): the line goes as text and the round carries on", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    fake.pcmFails = true;
    yield* finishRound;
    const dm = inDm();
    expect(dm.map(kindOf)).toEqual(["ring", "ring", "ring", "ring", "ring", "voicemail-text", "question"]);
    expect(dm[5]!.body.content).toBe(`🎙️ Voicemail from Klodas: “${voicemailLine(1, "you there", "you there and you there")}”`);
  }).pipe(h.provide),
);

it.effect("✅ I'm in with the other two at yes: the night is back on, #game-night says so (pinging the two), the calls stop", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    yield* finishRound;
    const r = yield* tapCall(true);
    expect([r.type, r.data.content, r.data.components]).toEqual([7, "✅ You're in! Game night is back on: see #game-night.", []]);
    expect((yield* night).stage).not.toBe("off");
    const back = calls.find((c) => c.method === "POST" && c.path === "/channels/gn/messages" && String(c.body?.content).startsWith("📞 <@c> finally answered"))!;
    expect(back.body.content).toBe("📞 <@c> finally answered: in! Game night is back on. <@a> <@b> ⬆️");
    expect(back.body.allowed_mentions).toEqual({ users: ["a", "b"] });
    expect((yield* series).done).toBe("yes");
    yield* at(45);
    yield* tick;
    yield* finishRound;
    expect(questions()).toHaveLength(1);
  }).pipe(h.provide),
);

it.effect("✅ I'm in when someone else said no: noted, the night stays off, she's told why", () =>
  Effect.gen(function* () {
    yield* ghostNight("no");
    yield* finishRound;
    const r = yield* tapCall(true);
    expect(r.data.content).toBe("✅ Noted, you're in. But the night stays off: you there said no.");
    expect((yield* night).stage).toBe("off");
    const v = yield* Effect.flatMap(Db, (db) => db.select().from(gameNightVotes).where(eq(gameNightVotes.user_id, "c")));
    expect(v.find((x) => x.stage === "ask")?.choice).toBe("yes");
    expect((yield* series).done).toBe("yes");
  }).pipe(h.provide),
);

it.effect("❌ Not tonight: noted, the night and the roast stay", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    yield* finishRound;
    const roast = (yield* night).roast;
    expect((yield* tapCall(false)).data.content).toBe("😴 Noted: not tonight. The roast stands.");
    expect((yield* night).stage).toBe("off");
    expect((yield* night).roast).toEqual(roast);
  }).pipe(h.provide),
);

it.effect("someone else can't answer her call", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    yield* finishRound;
    expect((yield* tapCall(true, "a")).data.content).toBe("📞 This call has ended.");
    expect((yield* night).stage).toBe("off");
    expect((yield* series).done).toBeUndefined();
  }).pipe(h.provide),
);

it.effect("she joins one of the other two in voice: counted as I'm in, the night is back on, the calls stop", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    yield* finishRound;
    yield* Presence.use((p) => p.snapshot([{ user_id: "a", channel_id: "room" }, { user_id: "c", channel_id: "room" }]));
    yield* at(5);
    yield* tick;
    expect((yield* night).stage).not.toBe("off");
    expect((yield* series).done).toBe("voice");
    const q = calls.filter((c) => c.method === "PATCH").find((c) => String(c.body?.content).startsWith("🎧 You joined them"));
    expect(q?.body.components).toEqual([]);
  }).pipe(h.provide),
);

it.effect("in voice but not with them is not an answer", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    yield* finishRound;
    yield* Presence.use((p) => p.snapshot([{ user_id: "a", channel_id: "room" }, { user_id: "c", channel_id: "lobby" }]));
    yield* at(15);
    yield* tick;
    yield* finishRound;
    expect((yield* night).stage).toBe("off");
    expect(questions()).toHaveLength(2);
  }).pipe(h.provide),
);

it.effect("midnight: the series ends, the rings go, the question loses its buttons, nothing carries into the next day", () =>
  Effect.gen(function* () {
    yield* ghostNight();
    yield* finishRound;
    yield* TestClock.setTime(Date.parse("2026-11-06T22:01:00Z")); // 00:01 local, Saturday
    yield* tick;
    expect((yield* series).done).toBe("midnight");
    const edit = calls.filter((c) => c.method === "PATCH").at(-1)!;
    expect(edit.body).toEqual({ content: "📞 1 missed call. Game night is over for today.", components: [], allowed_mentions: { parse: [] } });
    yield* TestClock.setTime(Date.parse("2026-11-06T23:00:00Z"));
    yield* tick;
    yield* finishRound;
    expect(questions()).toHaveLength(1);
  }).pipe(h.provide),
);

it.effect("her DMs are closed: one call per round in #game-night, mentioning only her, no rings, no voicemail", () =>
  Effect.gen(function* () {
    h.override = (c) => (c.method === "POST" && /^\/channels\/\d+\/messages$/.test(c.path) && c.path !== "/channels/gn/messages" ? json({ message: "Cannot send messages to this user", code: 50007 }, 403) : undefined);
    yield* ghostNight();
    yield* finishRound;
    const inChannel = calls.filter((c) => c.method === "POST" && c.path === "/channels/gn/messages" && String(c.body?.content).startsWith("📞 **Call"));
    expect(inChannel).toHaveLength(1);
    expect(inChannel[0]!.body.content).toMatch(/^📞 \*\*Call 1\*\* · <@c> Game night got called off/);
    expect(inChannel[0]!.body.allowed_mentions).toEqual({ users: ["c"] });
    yield* at(15);
    yield* tick;
    yield* finishRound;
    expect(calls.filter((c) => c.method === "POST" && c.path === "/channels/gn/messages" && String(c.body?.content).startsWith("📞 **Call"))).toHaveLength(2);
    expect(dmOpens()).toHaveLength(1); // the series stays in the channel
    h.override = null;
  }).pipe(h.provide),
);

it.effect("someone not on the list who ghosts gets no calls", () =>
  Effect.gen(function* () {
    yield* TestClock.setTime(T0);
    const db = yield* Db;
    yield* db.insert(gameNights).values({ day: DAY, stage: "ask", message_id: "card", stage_at: T0 / 1000 - 5 * 3600 });
    yield* db.insert(gameNightVotes).values([
      { day: DAY, stage: "ask", user_id: "a", choice: "yes", voted_at: new Date(T0).toISOString() },
      { day: DAY, stage: "ask", user_id: "c", choice: "yes", voted_at: new Date(T0).toISOString() },
    ]);
    yield* GameNight.use((g) => g.maintain);
    yield* tick;
    yield* finishRound;
    expect((yield* night).stage).toBe("off");
    expect(dmOpens()).toHaveLength(0);
  }).pipe(h.provide),
);
