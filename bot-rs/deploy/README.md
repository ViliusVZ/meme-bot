# Deploying bot-rs

`.github/workflows/bot-rs.yml` does all of it; nothing is built on the VPS.

| Push to | Runs |
|---|---|
| `laravel-rust` (touching `bot-rs/**`, the workflow or the deploy action) | clippy `-D warnings` + `cargo test` → image `ghcr.io/viliusvz/meme-bot-rs:<sha12>` → `gate migrate` → blue/green deploy of `meme-bot-dev` → `/bot-dev/health` must report the commit |
| anything else | nothing (workers test locally; run the workflow by hand on a branch for test + image) |

Production stays on the Node bot (`bot.yml`). The production job in `bot-rs.yml` is commented out
until the switch-over.

- **Migrations** run once per deploy through the server's deploy gate
  (`gate migrate <app> <image>`, server repo `host/deploy-gate.sh`): `bot-rs db:migrate` (the Drizzle
  adoption and the framework's tables, under the Node bot's advisory lock 4242001) in a
  throwaway container with the app's env files, under a per-app lock, before the new colour starts.
  Neither colour migrates on start.
- **Config:** the same files as the Node bot: `bot/deploy/dev.env` (pushed as `config.env`), and
  `db.env` + `secrets.env`, which live only on the server. `compose.yml` here mirrors
  `bot/deploy/compose.yml`; either image runs under either file (both listen on 3000).
- **Logs:** `ssh vps app-logs meme-bot-dev [since]`.

## The way back: the Node bot on the test bot slot

The Rust bot's migrations only add tables (`migrations`, `cache`, `cache_locks`; the test bot's
database also has `jobs`, `job_batches`, `job_batch_jobs` and `failed_jobs` from the spike); the Node
bot ignores them, so nothing in the database needs undoing. Leadership hands over either way (the
Node and Rust bots share advisory lock 4242002): tried both ways on 4 Dec, about 0.15 s apart.
Tried on 4 Dec: by hand 8 s, from GitHub 4.5 min.

**From GitHub (normal):** Actions → *Bot* → Run workflow on `main` with `target: dev` and
`node_to_dev: true`. It tests and builds the Node bot at `main` and deploys it to `meme-bot-dev`
with `bot/deploy/compose.yml`. Production is not touched (`target: dev`).

**By hand on the server (no CI, a few seconds):**

```sh
ssh vps
sudo host-watch pause 30m
docker images ghcr.io/viliusvz/meme-bot          # a Node image the server still has
sudo -u deploy deploy-app meme-bot-dev ghcr.io/viliusvz/meme-bot:<tag>
curl -s https://srv2140520.hstgr.cloud/bot-dev/health   # version = the Node revision, "leader": true
sudo host-watch resume
```

`deploy-app` uses the local image when it can't pull. The server prunes images no container uses
after a day; while production runs the Node bot its image stays. If it's gone, use the GitHub way.

To go forward again, re-run the last `bot-rs.yml` run on `laravel-rust` (or push to it).
