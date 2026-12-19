# trio-relay: Privacy Policy

trio-relay is a private, read-only Devvit app that hands public Reddit posts to one Discord bot, the
bot of a three-person Discord server. It is installed on r/trio_relay_dev only.

## What it reads

- Public posts of the subreddits the bot asks about (top and hot listings: title, link, text, score,
  comment count, author name, time, image links) and the top-level comments of threads it asks
  about (text, score, time).
- The bot's questions: one request message per bot (a production and a test copy) of a Discord
  webhook in a private channel that only the bot and its owner can see (`discord.com`, the only
  outside domain the app contacts).

It reads nothing about the people who use Reddit beyond what those public posts show, and nothing
from any Reddit user's account.

## What it stores

In the app's Redis: the id of the last question it answered for each of the two bots; a lock
(a time stamp, taken over after 40 seconds) so that two runs never overlap; the time it last wrote
a "skipped" line to its own log; and, while a large question is
answered in parts, the posts read so far (deleted when the answer is sent, and after 15 minutes at
the latest). Nothing else, and nothing about any user.

## Where the data goes

The app sends what it read only to that private Discord channel, as a JSON file on the bot's answer
message, which the bot downloads. From there:

- **The bot** keeps the posts it uses in its own database, on its own server, and posts in its
  three-person Discord server: a daily meme (the image, its title, its author's name, the
  subreddit and a link to the Reddit post) and a few WoW news cards a day (a short summary in its
  own words and a link to the Reddit thread).
- **An AI writing assistant run by the bot's owner** writes those news summaries. It reads the
  posts the news picks (their titles, text and top comments) from the bot, writes the short
  summary that links back to the Reddit thread, and keeps nothing beyond that. Nothing is used to
  train any model.

Nothing is sold, shared with anyone else, or used for advertising.

## Contact

The app's developer, u/LilWut on Reddit.
