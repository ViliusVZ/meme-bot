//! Port of `bot/test/db.test.ts`: the pool's settings, bigint as numbers, typed failures that roll
//! a transaction back, and a second connection seeing the same schema.

use app::testing::{Harness, Options};
use laravel::db;
use sqlx::{Connection, Executor};

#[derive(Debug)]
struct Nope;

impl std::fmt::Display for Nope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Nope")
    }
}

impl std::error::Error for Nope {}

#[test]
fn database() {
    let options = Options { tables: vec!["game_nights", "games"], ..Options::default() };
    Harness::run("db.test.json", options, async |h| {
        h.scenario("the pool has today's settings: statement timeout, idle-in-transaction timeout, application name", async |_| {
            let s = db::query!(
                "SELECT current_setting('statement_timeout') AS st, current_setting('idle_in_transaction_session_timeout') AS idle, current_setting('application_name') AS app"
            )
            .select_one()
            .await?
            .unwrap();
            let got: (String, String, String) = (s.try_get("st")?, s.try_get("idle")?, s.try_get("app")?);
            assert_eq!(got, ("30s".into(), "1min".into(), "meme-bot".into()));
            Ok(())
        })
        .await;

        h.scenario("bigint columns and raw bigint aggregates are numbers, as with the old pool", async |_| {
            let stage_at = 1_793_977_200_i64;
            db::query!("INSERT INTO game_nights (day, stage, reminded, stage_at) VALUES ('2026-11-06', 'ask', false, {stage_at})").insert().await?;
            let big = 1_i64 << 40;
            let r = db::query!("SELECT MIN(stage_at) AS n, MAX(stage_at) AS m, GREATEST(MAX(stage_at)::bigint, {big}::bigint) AS g FROM game_nights").select_one().await?.unwrap();
            let got: [i64; 3] = [r.try_get("n")?, r.try_get("m")?, r.try_get("g")?];
            assert_eq!(got, [stage_at, stage_at, big]);
            Ok(())
        })
        .await;

        h.scenario("a typed failure rolls the transaction back and comes out typed; a failed query is typed", async |_| {
            let e = db::transaction(async |tx| {
                tx.query("INSERT INTO games (name, added_at) VALUES ('Rolled back', 'x')").insert().await?;
                Err::<(), _>(laravel::Error::from(Nope))
            })
            .await
            .unwrap_err();
            let bad = db::query!("INSERT INTO game_nights DEFAULT VALUES").insert().await.unwrap_err();
            let left: i64 = db::query!("SELECT COUNT(*) AS n FROM games WHERE name = 'Rolled back'").select_one().await?.unwrap().try_get("n")?;
            assert!(e.downcast_ref::<Nope>().is_some(), "{e:?}");
            assert!(bad.downcast_ref::<sqlx::Error>().is_some_and(|e| e.as_database_error().is_some()), "{bad:?}");
            assert_eq!(left, 0);
            Ok(())
        })
        .await;

        h.scenario("the old pool and the Effect one see the same schema", async |s| {
            // a connection of its own (the old pool), then the app's pool reads it
            let mut other = sqlx::PgConnection::connect(s.config().database_url.expose()).await?;
            other.execute("INSERT INTO games (name, added_at) VALUES ('Written by the old pool', 'x')").await?;
            let _ = other.close().await;
            let seen = db::query!("SELECT name FROM games").select().await?;
            let names: Vec<String> = seen.iter().map(|r| r.try_get("name")).collect::<Result<_, _>>()?;
            assert!(names.iter().any(|n| n == "Written by the old pool"));
            Ok(())
        })
        .await;
    });
}
