// The Discord mailbox: how the bot asks while Reddit hasn't granted this app external endpoints.
//
// Each bot (production, test) owns two messages of one Discord webhook in a private channel: a
// request and an answer. The bot edits its request message to {id, answer, listings, threads};
// this cron job reads every request message (from discord.com, the only domain the app may fetch),
// reads Reddit for a request id it hasn't answered yet, exactly as /external/read does, and edits
// the answer message: {id, done} as its content, the result as a JSON file attachment (the bot
// downloads it; the app never reads attachments).
//
// A tick looks at each request message twice, 7.5 s apart, and stops in time for the scheduler. A request too big
// for one tick is answered in parts: what's read so far waits in Redis (15 minutes at most) and the
// next tick goes on from there. Redis keeps nothing else: the last answered request id per message,
// the tick lock (taken over when stale) and when the log last said why a tick skipped.
import {redis, settings} from '@devvit/web/server'
import type {WantListing, WantThread} from './reader.ts'
import {listing, thread} from './reader.ts'
import {ticked} from './watch.ts'

/** A tick looks at each request message LOOKS times, POLL_MS apart: 2 × 2 = 4 Discord fetches
 * per 15 s tick when idle (19 Dec; it was about 14). The cron starts one every 15 s. */
const LOOKS = 2
const POLL_MS = 7_500
/** A tick stops starting Reddit reads this long after it began; what's left is the next tick's. */
const WORK_MS = 20_000
const LOCK_S = 40
const PART_S = 15 * 60

type Ask = {
  id: string
  answer: string
  listings?: WantListing[]
  threads?: WantThread[]
}
type Item = {listing: WantListing} | {thread: WantThread}
type Partial = {
  id: string
  listings: unknown[]
  threads: unknown[]
  failed: string[]
  next: number
}

const sleep = (ms: number) => new Promise(r => setTimeout(r, ms))

/** One Discord call on the webhook, waiting out a 429 (twice at most). */
async function discord(url: string, init: RequestInit = {}): Promise<Response> {
  for (let i = 0; ; i++) {
    const res = await fetch(url, init)
    if (res.status !== 429 || i >= 2) return res
    const body = (await res.json().catch(() => ({}))) as {retry_after?: number}
    const wait = Number(body.retry_after ?? 1)
    await sleep(Math.min(Math.max(wait, 0.2), 5) * 1000)
  }
}

const items = (a: Ask): Item[] => [
  ...(a.listings ?? []).map(listing => ({listing})),
  ...(a.threads ?? []).map(thread => ({thread})),
]

/** The answer message: `{id, done, have, of}` in its content, the result as answer.json. */
async function answer(
  hook: string,
  a: Ask,
  p: Partial,
  of: number,
  done: boolean,
): Promise<void> {
  const content = JSON.stringify({id: a.id, done, have: p.next, of})
  const url = `${hook}/messages/${a.answer}`
  if (!done) {
    const res = await discord(url, {
      method: 'PATCH',
      headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({content}),
    })
    if (!res.ok) throw new Error(`answer ${a.id} (part): discord ${res.status}`)
    return
  }
  const result = JSON.stringify({
    listings: p.listings,
    threads: p.threads,
    failed: p.failed,
  })
  const boundary = `trio${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`
  const payload = JSON.stringify({
    content,
    allowed_mentions: {parse: []},
    attachments: [{id: 0, filename: 'answer.json'}],
  })
  const body =
    `--${boundary}\r\nContent-Disposition: form-data; name="payload_json"\r\nContent-Type: application/json\r\n\r\n${payload}\r\n` +
    `--${boundary}\r\nContent-Disposition: form-data; name="files[0]"; filename="answer.json"\r\nContent-Type: application/json\r\n\r\n${result}\r\n` +
    `--${boundary}--\r\n`
  const res = await discord(url, {
    method: 'PATCH',
    headers: {'Content-Type': `multipart/form-data; boundary=${boundary}`},
    body,
  })
  if (!res.ok)
    throw new Error(
      `answer ${a.id}: discord ${res.status} ${(await res.text()).slice(0, 200)}`,
    )
  console.log(`mailbox: answered ${a.id} (${of} items, ${result.length} bytes)`)
}

/** Read Reddit for one request, from where the last tick stopped, until `until`. */
async function work(
  hook: string,
  box: string,
  a: Ask,
  until: number,
): Promise<void> {
  const all = items(a)
  const saved = await redis.get(`part:${box}`)
  let p: Partial = saved
    ? JSON.parse(saved)
    : {id: a.id, listings: [], threads: [], failed: [], next: 0}
  if (p.id !== a.id)
    p = {id: a.id, listings: [], threads: [], failed: [], next: 0}
  while (p.next < all.length && Date.now() < until) {
    const it = all[p.next] as Item
    try {
      if ('listing' in it) p.listings.push(await listing(it.listing))
      else p.threads.push(await thread(it.thread))
    } catch (e) {
      p.failed.push(
        `${JSON.stringify('listing' in it ? it.listing : it.thread)}: ${e instanceof Error ? e.message : String(e)}`,
      )
    }
    p.next++
  }
  const done = p.next >= all.length
  await answer(hook, a, p, all.length, done)
  if (done) {
    await redis.set(`done:${box}`, a.id)
    await redis.del(`part:${box}`)
  } else {
    await redis.set(`part:${box}`, JSON.stringify(p), {
      expiration: new Date(Date.now() + PART_S * 1000),
    })
    console.log(`mailbox: ${a.id} in parts, ${p.next}/${all.length} read`)
  }
}

/** One request message: a request id not yet answered is read and answered. */
async function check(
  hook: string,
  box: string,
  until: number,
): Promise<string | null> {
  const res = await discord(`${hook}/messages/${box}`)
  if (!res.ok) throw new Error(`request message ${box}: discord ${res.status}`)
  const msg = (await res.json()) as {content?: string}
  let a: Ask
  try {
    a = JSON.parse(msg.content ?? '')
  } catch {
    return null // not a request yet (an empty mailbox)
  }
  if (
    !a?.id ||
    !/^\d+$/.test(String(a.answer)) ||
    (await redis.get(`done:${box}`)) === a.id
  )
    return null
  await work(hook, box, a, until)
  return a.id
}

/** Why a tick didn't answer, in the log at most once a minute (the cron runs every 15 s). */
async function quietly(reason: string): Promise<void> {
  const now = Date.now()
  const last = Number((await redis.get('said')) ?? 0)
  if (now - last < 60_000) return
  await redis.set('said', String(now))
  console.log(`mailbox: tick skipped: ${reason}`)
}

/** The lock's holder and its age: its value is `<start ms>-<random>`. */
const age = (holder: string, now: number) =>
  now - Number(holder.split('-')[0] ?? 0)

/** Take the tick lock. One older than LOCK_S (a tick killed before it let go, or an expiry that
 * never fired) is taken over, never trusted to go away by itself (19 Dec). */
async function take(me: string, now: number): Promise<string | null> {
  await redis.set('lock', me, {
    nx: true,
    expiration: new Date(now + LOCK_S * 1000),
  })
  const holder = (await redis.get('lock')) ?? ''
  if (holder === me) return null
  const held = age(holder, now)
  if (!(held >= 0 && held < LOCK_S * 1000)) {
    await redis.set('lock', me, {expiration: new Date(now + LOCK_S * 1000)})
    if ((await redis.get('lock')) === me) {
      console.log(
        `mailbox: took over a stale lock (${holder ? `${Math.round(held / 1000)} s old` : 'unreadable'})`,
      )
      return null
    }
  }
  return `the lock is held by ${holder || '?'} (${Math.round(held / 1000)} s old)`
}

/** POST /internal/cron/mailbox: look at every request message LOOKS times, one tick at a time. */
export async function mailboxTick(): Promise<object> {
  const start = Date.now()
  await ticked(start)
  // the webhook's URL as Discord gives it (https://discord.com/api/webhooks/<id>/<token>), on v10
  const hook = ((await settings.get<string>('mailbox_url')) ?? '')
    .trim()
    .replace(/\/+$/, '')
    .replace(
      /^https:\/\/(?:www\.|canary\.|ptb\.)?discord(?:app)?\.com\/api\/(?:v\d+\/)?webhooks\//,
      'https://discord.com/api/v10/webhooks/',
    )
  const boxes = String((await settings.get<string>('mailbox_requests')) ?? '')
    .split(/[\s,]+/)
    .filter(b => /^\d+$/.test(b))
  if (!hook || boxes.length === 0) {
    const missing = [
      !hook && 'mailbox_url',
      boxes.length === 0 && 'mailbox_requests',
    ].filter(Boolean)
    await quietly(`no mailbox configured (${missing.join(', ')} empty)`)
    return {skipped: 'no mailbox configured'}
  }
  // ticks never overlap: a long one keeps the lock until it's done
  const me = `${start}-${Math.random().toString(36).slice(2)}`
  const busy = await take(me, start)
  if (busy) {
    // another tick is working (normal for a few seconds; worth a line when it's long)
    const held = age((await redis.get('lock')) ?? '', start)
    if (held > 20_000) await quietly(busy)
    return {skipped: busy}
  }
  const answered: string[] = []
  const failed: string[] = []
  try {
    for (let look = 0; look < LOOKS; look++) {
      if (look > 0) await sleep(POLL_MS)
      for (const box of boxes) {
        try {
          const id = await check(hook, box, start + WORK_MS)
          if (id) answered.push(id)
        } catch (e) {
          failed.push(e instanceof Error ? e.message : String(e))
        }
      }
      if (failed.length > 0 || Date.now() - start > WORK_MS) break
    }
  } finally {
    if ((await redis.get('lock')) === me) await redis.del('lock')
  }
  if (failed.length > 0) console.error(`mailbox: ${failed.join('; ')}`)
  return {answered, failed, ms: Date.now() - start}
}
