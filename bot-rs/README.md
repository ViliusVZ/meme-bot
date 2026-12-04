# bot-rs

The bot on Laravel for Rust. Module layout, rules and the test harness: `LAYOUT.md`. The spike's
findings: `SPIKE.md`.

## Building

- On Windows, opus2 needs CMake on PATH (the VS Build Tools copy):
  `export PATH="$PATH:/c/Program Files (x86)/Microsoft Visual Studio/18/BuildTools/Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin"`
- Build at low priority, 2 jobs: `./lowprio.cmd cargo test -j 2`, `./lowprio.cmd cargo clippy -j 2 --all-targets -- -D warnings`.
- Never build on the VPS.

## The test database

Tests that touch the database create a database of their own per test file on the VPS Postgres
and drop it when the file ends. They never use the bot's prod or dev databases.

1. Open the tunnel (leave it running): `ssh -N -L 55433:127.0.0.1:5432 vps`
2. The role is `meme_bot_rs_test` (LOGIN CREATEDB, no superuser, owns only the databases it
   creates). Its password is in the VPS secrets store, not here; ask the owner, or (owner only)
   create the role again with a new password sent over stdin, never on a command line.
3. Create `bot-rs/.env.testing` (gitignored, never commit or print it):

   ```
   TEST_DATABASE_URL=postgres://meme_bot_rs_test:<password>@127.0.0.1:55433/postgres
   TEST_DB_PREFIX=rs_wp1
   ```

   Each worker uses its own prefix (`rs_wp1`, `rs_wp2`, …) so parallel runs never meet.
   The variables may come from the environment instead.

On CI (`CI` set) the workflow's throwaway Postgres service is used: `DATABASE_URL`'s server.

Databases are named `{TEST_DB_PREFIX}_{file}_{random}`, dropped when the file ends, also when a
scenario panics. A killed run can still leave one behind;
list and drop your own (`SELECT datname FROM pg_database WHERE datname LIKE 'rs_wp1_%'`, then
`DROP DATABASE … WITH (FORCE)`).
