//! Port of `bot/test/migrations.test.ts` (in progress), and the check that the Drizzle SQL the
//! adoption migration compiles in is the Node bot's, byte for byte.

use std::path::Path;

#[test]
fn the_drizzle_copies_are_the_node_bots() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let node = root.join("../bot/drizzle");
    if !node.exists() {
        return; // the image build has bot-rs/ only
    }
    let mut names: Vec<String> = std::fs::read_dir(&node)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join("migration.sql").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let ours: Vec<&str> = app::db::DRIZZLE.iter().map(|(n, _)| *n).collect();
    assert_eq!(ours, names, "bot-rs/database/drizzle must list the same migrations as bot/drizzle");
    for (name, sql) in app::db::DRIZZLE {
        let theirs = std::fs::read_to_string(node.join(name).join("migration.sql")).unwrap();
        assert_eq!(*sql, theirs, "{name} differs from bot/drizzle");
    }
}

/// The hashes in `drizzle.__drizzle_migrations` on the bot's databases (read from the dev
/// database, 4 Dec 2026): a copy whose bytes changed (line endings!) would run again there.
#[test]
fn the_copies_hash_as_the_journal_has_them() {
    use sha2::{Digest, Sha256};
    let journal = [
        "dc71b1387186501dbafa2a02fe6110a5894e4d9bb06dc5bcd96377fcd85a8039",
        "607ebbb5820cef14788b06d6be9663af6b611db35a09349693e415d1cb296146",
        "944d151100290f79644bfbcd61173ba62d769ff00516f29cbd5069d75c70e130",
        "708a12eb874813aa97b5956310938acf245eec01b74c3c3c8688a23832bb3a85",
        "cd33a476d94f0debe2245f0f6cd02f7dcc05b418d28c2295f68c0627d879d225",
        "a252610e623e758a08c8071eb4a7a04332d87797c536ae188431329802b19430",
        "e069a48798a20e5560803f1f66eb5f0397d1adc5227e314dd848fae38bbd4554",
        "ff19c800accfa555dd98df593ddcf1e5ce773e0e7fa12ef8baef7e49297f66a6",
        "076bbe8812c735a12be6528bc2ef03b85bd553d1bd91f18f59276f80e1b8155c",
        "098b39f4fb1da7cd583aaabdd11966b36168d38e48e2f744745b6a85a9cba966",
        "f79ec392fea55d5a88379e21a1d4b33e256a41d46a7f0e1174d05a21399f0df4",
        "83bb3a9cbdbf351a54bc85b1b438438785d33e14d25678325b530f10d3502195",
        "5238df12762d843bf48a941219360e2658a3c4b239e850cb13f49389591e32a1",
        "0135344c82be251a0e5d688e40de4566b6157b6542be37120b5675e60b7cbad4",
        "654254d2cddb92ff04c2b532015153c9fb0fa77ad962d54d8aa383180113112a",
        "717636fc3ee8b9f1ac61b7630c4638f7d4b39fe8578773eb7d4f1da7fc77b283",
        "a5b04555feee324af3700c37481126021b9dd8ffc023d036e507b0240f417592",
        "c1c6fd00d9c847ecd4ca74115a2a30dc8dd908ae180464bcd0c7066549a099d8",
        "596dbd6d9aa2716b306ccd93992933775e857057d594e96e980bf78273215bbb",
        "5ff2694d88fc4979c78284f4a7f612d76cd5ae64a320b1aa0ed7ab69e6d495f1",
        "625075cc036c94183003662002992bed32e1cf8b08a234b8c41332db10f9e474",
        "9d3556001d8075334524de8f52ad855ff457572b848921b026565f7ba5db5dd0",
    ];
    let ours: Vec<String> = app::db::DRIZZLE.iter().map(|(_, sql)| hex::encode(Sha256::digest(sql.as_bytes()))).collect();
    assert_eq!(ours, journal);
}

// ---------------------------------------------------------------- bot/test/migrations.test.ts
// Node points the migrator at a throwaway schema; here each scenario gets a throwaway database.

mod scenarios {
    use app::testing::db::{FileDb, migrate};
    use app::testing::{Harness, Options};
    use sqlx::{Connection, Executor, Row};

    async fn connect(url: &str) -> sqlx::PgConnection {
        sqlx::PgConnection::connect(url).await.expect("the scenario's database")
    }

    /// The bot's tables: the framework's own (its migrations journal and the cache) aside.
    async fn tables(url: &str) -> usize {
        let mut c = connect(url).await;
        let rows = sqlx::query("SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'public'").fetch_all(&mut c).await.unwrap();
        let _ = c.close().await;
        rows.iter().map(|r| r.get::<String, _>(0)).filter(|t| !FRAMEWORK.contains(&t.as_str())).count()
    }

    /// The tables the framework's migrator adds next to the bot's (a declared difference: the
    /// Node bot's database has none of them).
    const FRAMEWORK: [&str; 3] = ["migrations", "cache", "cache_locks"];

    async fn journal(url: &str) -> Vec<(String, i64)> {
        let mut c = connect(url).await;
        let rows = sqlx::query("SELECT name, created_at FROM drizzle.__drizzle_migrations ORDER BY id").fetch_all(&mut c).await.unwrap();
        let _ = c.close().await;
        rows.iter().map(|r| (r.get::<Option<String>, _>(0).unwrap_or_default(), r.get::<i64, _>(1))).collect()
    }

    fn folders() -> Vec<String> {
        app::db::DRIZZLE.iter().map(|(n, _)| (*n).to_owned()).collect()
    }

    #[test]
    fn migrations() {
        Harness::run("migrations.test.json", Options { db: false, ..Options::default() }, async |h| {
            h.scenario("two copies starting at once migrate once; a restart applies nothing", async |_| {
                let db = FileDb::create("migrations_twice").await;
                tokio::join!(migrate(&db.url), migrate(&db.url));
                let names: Vec<String> = journal(&db.url).await.into_iter().map(|(n, _)| n).collect();
                assert_eq!(names, folders());
                let before = tables(&db.url).await;
                assert!(before > 15, "{before}");
                migrate(&db.url).await;
                assert_eq!(journal(&db.url).await.len(), app::db::DRIZZLE.len());
                assert_eq!(tables(&db.url).await, before);
                db.drop().await;
                Ok(())
            })
            .await;

            h.scenario("an old-style migrations table (Drizzle 0.45) is upgraded in place, nothing re-run", async |_| {
                let db = FileDb::create("migrations_old").await;
                // what the old migrator left behind: every migration applied, rows of (hash, created_at in ms)
                let when: [i64; 22] = [
                    1793794234852, 1793795898445, 1793803964311, 1793805039163, 1793807405421, 1793812533780, 1793886876408, 1793887692644,
                    1794046586391, 1794241536477, 1794386631426, 1794387985356, 1794398083351, 1794480064000, 1794498328000, 1794552575000,
                    1794552577000, 1794555976000, 1794571293000, 1794597711000, 1794750190000, 1795120569000,
                ];
                assert_eq!(when.len(), app::db::DRIZZLE.len());
                let mut c = connect(&db.url).await;
                c.execute("CREATE SCHEMA drizzle; CREATE TABLE drizzle.__drizzle_migrations (id SERIAL PRIMARY KEY, hash text NOT NULL, created_at bigint)").await.unwrap();
                for ((_, sql), at) in app::db::DRIZZLE.iter().zip(when) {
                    for statement in sql.split("--> statement-breakpoint").filter(|s| !s.trim().is_empty()) {
                        c.execute(sqlx::AssertSqlSafe(statement.to_owned())).await.unwrap();
                    }
                    use sha2::{Digest, Sha256};
                    let hash = hex::encode(Sha256::digest(sql.as_bytes()));
                    sqlx::query("INSERT INTO drizzle.__drizzle_migrations (hash, created_at) VALUES ($1, $2)").bind(hash).bind(at).execute(&mut c).await.unwrap();
                }
                let _ = c.close().await;
                let before = tables(&db.url).await;
                migrate(&db.url).await; // would fail ("already exists") if it re-ran one
                let rows = journal(&db.url).await;
                assert_eq!(rows.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(), folders());
                assert_eq!(rows.iter().map(|(_, at)| *at).collect::<Vec<_>>(), when.to_vec()); // the old timestamps stay
                assert_eq!(tables(&db.url).await, before);
                db.drop().await;
                Ok(())
            })
            .await;
        });
    }
}
