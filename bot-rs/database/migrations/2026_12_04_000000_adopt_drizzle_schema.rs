//! Adopt the Node bot's database (INVENTORY §3.1): run the Drizzle migrations it hasn't run yet,
//! in order, and record each in `drizzle.__drizzle_migrations` exactly as Drizzle does (hash =
//! sha256 of the file, created_at = the folder's timestamp in ms, name = the folder). On the
//! production and test-bot databases every one is already there, so nothing changes; an empty
//! database (tests, a new server) gets the same schema and seed rows the Node bot would build,
//! and either bot can run on it afterwards.
//!
//! The SQL is a copy of `bot/drizzle/*/migration.sql` (the image is built from `bot-rs/` alone);
//! `tests/migrations.rs` checks the copies match. The list is `crate::db::DRIZZLE`.

use laravel::db::AnyTransaction;
use sha2::{Digest, Sha256};


pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE SCHEMA IF NOT EXISTS drizzle").statement().await?;
    tx.query(
        "CREATE TABLE IF NOT EXISTS drizzle.__drizzle_migrations (id SERIAL PRIMARY KEY, hash text NOT NULL, created_at bigint, name text, applied_at timestamp with time zone DEFAULT now())",
    )
    .statement()
    .await?;
    // a table the old migrator (Drizzle 0.45) left: (id, hash, created_at) only. Upgraded in place
    // as Drizzle 1.0 does: the new columns, each row named by its hash, its timestamp kept.
    tx.query("ALTER TABLE drizzle.__drizzle_migrations ADD COLUMN IF NOT EXISTS name text, ADD COLUMN IF NOT EXISTS applied_at timestamp with time zone DEFAULT now()")
        .statement()
        .await?;
    for (name, sql) in crate::db::DRIZZLE {
        let hash = hex::encode(Sha256::digest(sql.as_bytes()));
        tx.query("UPDATE drizzle.__drizzle_migrations SET name = $1 WHERE hash = $2 AND name IS NULL")
            .bind((*name).to_owned())
            .bind(hash)
            .update()
            .await?;
    }
    for (name, sql) in crate::db::DRIZZLE {
        let hash = hex::encode(Sha256::digest(sql.as_bytes()));
        let applied = tx
            .query("SELECT count(*) FROM drizzle.__drizzle_migrations WHERE hash = $1")
            .bind(hash.clone())
            .scalar::<i64>()
            .await?
            .unwrap_or(0);
        if applied > 0 {
            continue;
        }
        for statement in sql.split("--> statement-breakpoint") {
            if !statement.trim().is_empty() {
                tx.query(sqlx::AssertSqlSafe(statement.to_owned())).unprepared().await?;
            }
        }
        tx.query("INSERT INTO drizzle.__drizzle_migrations (hash, created_at, name) VALUES ($1, $2, $3)")
            .bind(hash)
            .bind(folder_ms(name))
            .bind((*name).to_owned())
            .insert()
            .await?;
    }
    Ok(())
}

/// "20261119203609_jokes" -> 2026-11-19T20:36:09Z in ms.
fn folder_ms(name: &str) -> i64 {
    let d = &name[..14];
    let n = |a: usize, b: usize| d[a..b].parse::<i16>().unwrap_or(0);
    laravel::time::civil::date(n(0, 4), n(4, 6) as i8, n(6, 8) as i8)
        .at(n(8, 10) as i8, n(10, 12) as i8, n(12, 14) as i8, 0)
        .in_tz("UTC")
        .map(|z| z.timestamp().as_millisecond())
        .unwrap_or(0)
}
