// Reading Reddit: a listing or a comment thread, as the bot reads them. Read-only.
import type {Comment, Post} from '@devvit/web/server'
import {reddit} from '@devvit/web/server'

const BODY = 4000
const COMMENT = 600

type Kind = 'day' | 'hot' | 'week' | 'month'
export type WantListing = {sub: string; kind: Kind; limit: number}
export type WantThread = {sub: string; id: string; limit: number}

/** A post as the bot reads it. */
type Out = {
  id: string
  title: string
  link: string
  url: string
  body: string
  created: number
  score: number
  comments: number
  removed: boolean
  author: string
  nsfw: boolean
  images: string[]
}

const out = (p: Post): Out => ({
  id: p.id,
  title: p.title,
  link: `https://www.reddit.com${p.permalink}`,
  url: p.url,
  body: (p.body ?? '').slice(0, BODY),
  created: Math.floor(p.createdAt.getTime() / 1000),
  score: p.score,
  comments: p.numberOfComments,
  removed:
    p.removed || p.spam || p.body === '[removed]' || p.body === '[deleted]',
  author: p.authorName,
  nsfw: p.nsfw,
  images: (p.gallery ?? []).map(g => g.url).filter(Boolean),
})

export const listing = async (w: WantListing) => {
  const limit = Math.min(Math.max(w.limit, 1), 100)
  const l =
    w.kind === 'hot'
      ? reddit.getHotPosts({subredditName: w.sub, limit, pageSize: limit})
      : reddit.getTopPosts({
          subredditName: w.sub,
          timeframe: w.kind,
          limit,
          pageSize: limit,
        })
  return {sub: w.sub, kind: w.kind, posts: (await l.all()).map(out)}
}

export const thread = async (w: WantThread) => {
  const id = (w.id.startsWith('t3_') ? w.id : `t3_${w.id}`) as `t3_${string}`
  const post = await reddit.getPostById(id).catch(() => null)
  const limit = Math.min(Math.max(w.limit, 1), 100)
  const cs: Comment[] = post
    ? await reddit
        .getComments({
          postId: id,
          sort: 'top',
          depth: 1,
          limit,
          pageSize: limit,
        })
        .all()
    : []
  return {
    sub: w.sub,
    id,
    post: post ? out(post) : null,
    comments: cs
      .filter(c => c.body && c.body !== '[removed]' && c.body !== '[deleted]')
      .map(c => ({
        body: c.body.slice(0, COMMENT),
        created: Math.floor(c.createdAt.getTime() / 1000),
        score: c.score,
      })),
  }
}
