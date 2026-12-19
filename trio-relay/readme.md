# trio-relay

A private, read-only [Devvit](https://developers.reddit.com/) app that gives our Discord bot (`../bot`)
Reddit posts. Reddit closed its public RSS and JSON feeds to logged-out readers in November 2026, and
new Data API apps aren't approved any more, so the bot asks this app instead.

It is installed on r/trio_relay_dev, a private playtest subreddit Devvit made for it. Nothing is ever
posted there; a Devvit app just has to be installed somewhere to run.

## Endpoint

`POST /external/read` (an external endpoint with a managed app token, `"scopes": ["global"]`).

Request, either part optional:

```json
{
  "listings": [{"sub": "ProgrammerHumor", "kind": "week", "limit": 100}],
  "threads": [{"sub": "wow", "id": "t3_abc123", "limit": 60}]
}
```

- `kind` is `day`, `week` or `month` (top of that period) or `hot`. `limit` is at most 100.
- A thread is its post plus up to `limit` top-level comments, in top order.

Answer:

```json
{
  "listings": [{"sub": "...", "kind": "...", "posts": [Post]}],
  "threads": [{"sub": "...", "id": "t3_...", "post": Post | null, "comments": [{"body", "created", "score"}]}],
  "failed": ["<item>: <error>"]
}
```

Each `Post` is `{id, title, link, url, body, created, score, comments, removed, author, nsfw, images}`.
`body` is cut to 4000 characters and each comment to 600. Each item is fetched on its own, so one
subreddit failing doesn't sink the rest.

The app only reads, with `reddit.getTopPosts`, `getHotPosts`, `getPostById` and `getComments`. It never
posts, comments or votes; it stores only what the mailbox needs (see the Privacy Policy).

## The Discord mailbox

While Reddit hasn't granted external endpoints, the bot asks through Discord instead
(`src/server/mailbox.ts`). The app may fetch `discord.com` only. One webhook in a private channel of
the test server holds, per bot, a request message and an answer message:

- The bot edits its request message to `{"id", "answer", "listings", "threads"}` (the same question
  as `/external/read`; `answer` is its answer message's id).
- A cron job (`mailbox`, every 15 s) looks at each request message twice per tick, 7.5 s apart (four
  Discord fetches per 15 s when idle). Ticks never overlap: a lock older than 40 s is taken over, and a
  tick that doesn't answer says why in the log (`mailbox: tick skipped: …`, at most once a minute).
  A request id it hasn't answered (its last one per message is in Redis) is read from Reddit as above, and the answer
  message gets `{"id", "done": true, "have", "of"}` as its content and the result as `answer.json`.
  A question too big for one tick (20 s of reading) is answered in parts: `done: false` with `have`
  of `of`, the rest in the next ticks.
- Settings (global): `mailbox_url` (secret: the webhook URL) and `mailbox_requests` (the request
  message ids, comma separated).

[Terms](terms.md) · [Privacy Policy](privacy.md)

## Commands

- `npm run build`: builds the server bundle.
- `npx devvit upload`, then `npx devvit install trio_relay_dev`: ships a new version.
- `npx devvit logs trio_relay_dev`: the app's logs.
