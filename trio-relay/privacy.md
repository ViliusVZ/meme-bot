# trio-relay: Privacy Policy

trio-relay is a private, read-only Devvit app that hands public Reddit posts to one Discord bot, the
bot of a three-person Discord server. It is installed on r/trio_relay_dev only.

## What it reads

- Public posts of the subreddits the bot asks about (top and hot listings: title, link, text, score,
  comment count, author name, time, image links) and the top-level comments of threads it asks
  about (text, score, time).
- The bot's questions, from two messages of a Discord webhook in a private channel that only the
  bot and its owner can see (`discord.com`, the only outside domain the app contacts).

It reads nothing about the people who use Reddit beyond what those public posts show, and nothing
from any Reddit user's account.

## What it stores

In the app's Redis: the id of the last question it answered for each of the two bots, and, while a
large question is answered in parts, the posts read so far (deleted when the answer is sent, and
after 15 minutes at the latest). Nothing else, and nothing about any user.

## Where the data goes

Only to that private Discord channel, as a JSON file on the bot's answer message, which the bot
downloads. The bot uses the posts for its daily meme and a short WoW news digest in its own server.
Nothing is sold, shared with anyone else, or used for advertising or training.

## Contact

The app's developer, u/LilWut on Reddit.
