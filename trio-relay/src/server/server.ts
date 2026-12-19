// The trio's Discord bot reads Reddit through this app: Reddit closed its public feeds to
// logged-out readers (Nov 2026). Our bot calls POST /external/read with a managed app token, or
// (while external endpoints aren't granted) leaves the same question in a Discord mailbox that a
// cron job reads (mailbox.ts), and gets the listings and comment threads it asked for back as JSON.
// Read-only on Reddit: the app never posts, comments or votes.
import {once} from 'node:events'
import type {IncomingMessage, ServerResponse} from 'node:http'
import {mailboxTick} from './mailbox.ts'
import type {WantListing, WantThread} from './reader.ts'
import {listing, thread} from './reader.ts'
import {onInstall, watchdog} from './watch.ts'

/** Every item on its own: one failing subreddit or thread doesn't sink the rest. */
const each = async <A, B>(xs: A[], f: (x: A) => Promise<B>) => {
  const done: B[] = []
  const failed: string[] = []
  for (const x of xs) {
    try {
      done.push(await f(x))
    } catch (e) {
      failed.push(
        `${JSON.stringify(x)}: ${e instanceof Error ? e.message : String(e)}`,
      )
    }
  }
  return {done, failed}
}

/** POST /external/read: { listings?, threads? } in, the same fetched out (each item on its own). */
type ReadReq = {listings?: WantListing[]; threads?: WantThread[]}
async function read(req: ReadReq) {
  const ls = await each(req.listings ?? [], listing)
  const ts = await each(req.threads ?? [], thread)
  return {
    listings: ls.done,
    threads: ts.done,
    failed: [...ls.failed, ...ts.failed],
  }
}

export async function onReq(
  req: IncomingMessage,
  rsp: ServerResponse,
): Promise<void> {
  try {
    const path = req.url?.split('?')[0]
    if (req.method === 'POST' && path === '/external/read') {
      const body = await readJson<ReadReq>(req)
      return writeJson(200, await read(body), rsp)
    }
    if (req.method === 'POST' && path === '/internal/cron/mailbox') {
      await readJson(req)
      return writeJson(200, await mailboxTick(), rsp)
    }
    if (req.method === 'POST' && path === '/internal/cron/watchdog') {
      await readJson(req)
      return writeJson(200, await watchdog(), rsp)
    }
    if (
      req.method === 'POST' &&
      (path === '/internal/triggers/install' ||
        path === '/internal/triggers/upgrade')
    ) {
      await readJson(req)
      return writeJson(
        200,
        await onInstall(path.endsWith('install') ? 'install' : 'upgrade'),
        rsp,
      )
    }
    writeJson(404, {error: 'not found'}, rsp)
  } catch (err) {
    console.error(`failed: ${err instanceof Error ? err.stack : err}`)
    writeJson(500, {error: String(err)}, rsp)
  }
}

async function readJson<T>(req: IncomingMessage): Promise<T> {
  const chunks: Uint8Array[] = []
  req.on('data', c => chunks.push(c))
  await once(req, 'end')
  const text = `${Buffer.concat(chunks)}`
  return (text ? JSON.parse(text) : {}) as T
}

function writeJson(status: number, json: object, rsp: ServerResponse): void {
  const body = JSON.stringify(json)
  rsp.writeHead(status, {
    'Content-Length': Buffer.byteLength(body),
    'Content-Type': 'application/json',
  })
  rsp.end(body)
}
