// Keeping the mailbox's cron alive (19 Dec). On 18 Dec at 23:13 UTC the mailbox task stopped firing
// with nothing in the log; declared crons are only created by the install/upgrade trigger, so one
// that disappears stays gone. Two independent ways back:
//
// - the install/upgrade trigger logs the scheduled jobs and makes sure the app's own watchdog job
//   exists (one the app schedules itself, beside the one devvit.json declares);
// - the watchdog (every 2 minutes, from devvit.json and from the app's own job) looks at when a tick
//   last ran; past 90 s it schedules the fast tick itself and says so in the log.
//
// Ticks never overlap (mailbox.ts takes a lock), so a second copy of a cron only costs a skipped run.
import {redis, scheduler} from '@devvit/web/server'

export const MAILBOX = 'mailbox'
export const WATCHDOG = 'watchdog'
const MAILBOX_CRON = '*/15 * * * * *'
const WATCHDOG_CRON = '*/2 * * * *'
const STALE_MS = 90_000

type Job = {id: string; name: string; cron?: string; runAt?: Date}

/** Every scheduled job, ours and devvit.json's. */
async function jobs(): Promise<Job[]> {
  return (await scheduler.listJobs()) as Job[]
}

const describe = (js: Job[]) =>
  `${js.length} job(s): ${js.map(j => `${j.name} ${j.cron ?? j.runAt?.toISOString() ?? '?'}`).join(', ') || 'none'}`

/** The app's own copy of a cron, made once: none is made while one with that name and cron is listed
 * more than devvit.json's declares (one each). */
async function ensure(
  name: string,
  cron: string,
  all: Job[],
  want: number,
): Promise<boolean> {
  const have = all.filter(j => j.name === name && j.cron === cron).length
  if (have >= want) return false
  await scheduler.runJob({name, cron})
  return true
}

/** The tick says it ran (mailbox.ts, every tick). */
export async function ticked(now: number): Promise<void> {
  await redis.set('tick_at', String(now))
}

/** POST /internal/triggers/install (onAppInstall, onAppUpgrade). */
export async function onInstall(kind: string): Promise<object> {
  const all = await jobs()
  console.log(`trigger ${kind}: ${describe(all)}`)
  // devvit.json's watchdog and the app's own: two
  if (await ensure(WATCHDOG, WATCHDOG_CRON, all, 2))
    console.log(`trigger ${kind}: scheduled the app's own watchdog`)
  return {}
}

/** POST /internal/cron/watchdog: no tick for STALE_MS → the fast tick is scheduled again. */
export async function watchdog(): Promise<object> {
  const now = Date.now()
  const last = Number((await redis.get('tick_at')) ?? 0)
  const all = await jobs()
  const own = await ensure(WATCHDOG, WATCHDOG_CRON, all, 2)
  if (own)
    console.log(
      `watchdog: its own copy was gone; scheduled it again (${describe(all)})`,
    )
  if (last && now - last < STALE_MS) return {ok: true, since: now - last}
  // the mailbox cron is gone or not firing: schedule one more (at most one more than devvit.json's)
  const added = await ensure(MAILBOX, MAILBOX_CRON, all, 2)
  console.log(
    `watchdog: no mailbox tick for ${last ? `${Math.round((now - last) / 1000)} s` : 'ever'}; ${added ? 'scheduled the mailbox cron again' : 'its cron is listed already'} (${describe(all)})`,
  )
  return {ok: false, since: last ? now - last : null, added}
}
