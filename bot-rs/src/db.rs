//! Port of `db/db.ts`: the migrations, run under advisory lock 4242001 on a connection of their
//! own (blue and green may start at the same moment: the second waits, then finds nothing to do;
//! closing the connection releases the lock), with the pool's limits (statement timeout 30 s,
//! idle in transaction 60 s), so a migration stuck behind a lock fails startup instead of stalling
//! the copy that's still serving.
//!
//! The schema itself is `database/migrations` (the Drizzle adoption) and `models`.

use laravel::console::{Console, command};
use laravel::db::Migrations;
use laravel_db::db::migrations::Migrator;
use sqlx::{Connection, Executor};

/// The advisory lock the Node bot migrates under.
pub const MIGRATION_LOCK: i64 = 4_242_001;
/// The leader's advisory lock (leadership.ts).
pub const LEADER_LOCK: i64 = 4_242_002;

/// Every Drizzle migration, in order: folder name and SQL.
pub const DRIZZLE: &[(&str, &str)] = &[
    ("20261104121034_init", include_str!("../database/drizzle/20261104121034_init/migration.sql")),
    ("20261104123818_seed_games", include_str!("../database/drizzle/20261104123818_seed_games/migration.sql")),
    ("20261104145244_roasts", include_str!("../database/drizzle/20261104145244_roasts/migration.sql")),
    ("20261104151039_bail_roasts", include_str!("../database/drizzle/20261104151039_bail_roasts/migration.sql")),
    ("20261104155005_retire_tiebreaks", include_str!("../database/drizzle/20261104155005_retire_tiebreaks/migration.sql")),
    ("20261104171533_shared_roast_bags", include_str!("../database/drizzle/20261104171533_shared_roast_bags/migration.sql")),
    ("20261105135436_planned_start", include_str!("../database/drizzle/20261105135436_planned_start/migration.sql")),
    ("20261105140812_settings", include_str!("../database/drizzle/20261105140812_settings/migration.sql")),
    ("20261107101626_maybe_pause", include_str!("../database/drizzle/20261107101626_maybe_pause/migration.sql")),
    ("20261109162536_live_panels", include_str!("../database/drizzle/20261109162536_live_panels/migration.sql")),
    ("20261111084351_spontaneous", include_str!("../database/drizzle/20261111084351_spontaneous/migration.sql")),
    ("20261111090625_lobby_activity", include_str!("../database/drizzle/20261111090625_lobby_activity/migration.sql")),
    ("20261111115443_activity_guesses", include_str!("../database/drizzle/20261111115443_activity_guesses/migration.sql")),
    ("20261112104104_news", include_str!("../database/drizzle/20261112104104_news/migration.sql")),
    ("20261112154528_news_stories", include_str!("../database/drizzle/20261112154528_news_stories/migration.sql")),
    ("20261113064935_early_birds", include_str!("../database/drizzle/20261113064935_early_birds/migration.sql")),
    ("20261113064937_wow_forever_alias", include_str!("../database/drizzle/20261113064937_wow_forever_alias/migration.sql")),
    ("20261113074616_bot_voice", include_str!("../database/drizzle/20261113074616_bot_voice/migration.sql")),
    ("20261113120133_news_material", include_str!("../database/drizzle/20261113120133_news_material/migration.sql")),
    ("20261113192151_downtimes", include_str!("../database/drizzle/20261113192151_downtimes/migration.sql")),
    ("20261115134310_roast_streaks", include_str!("../database/drizzle/20261115134310_roast_streaks/migration.sql")),
    ("20261119203609_jokes", include_str!("../database/drizzle/20261119203609_jokes/migration.sql")),
];

/// Run the pending migrations under the migration lock; returns how many ran.
///
/// # Errors
///
/// The lock connection failed, the lock timed out (30 s), or a migration failed.
pub async fn migrate(database_url: &str, migrations: &Migrations) -> laravel::Result<usize> {
    let mut lock = sqlx::PgConnection::connect(database_url).await?;
    let app_name = laravel::resolve::<crate::config::AppConfig>().await.map_or_else(|_| "meme-bot".to_owned(), |c| c.app_name.clone());
    lock.execute(sqlx::AssertSqlSafe(crate::config::session_settings(&app_name))).await?;
    sqlx::query("SELECT pg_advisory_lock($1)").bind(MIGRATION_LOCK).execute(&mut lock).await?;
    let migrator = Migrator { connection: laravel::db::default_connection()?, migrations };
    let ran = migrator.migrate(|name| tracing::info!("migrating {name}")).await;
    // closing the session releases the lock, whatever happened
    let _ = lock.close().await;
    ran
}

/// `bot-rs db:migrate`: what the Node bot did on startup, as a step of its own.
#[command("db:migrate")]
async fn db_migrate(console: &mut Console) -> laravel::Result<()> {
    let config = laravel::resolve::<crate::config::AppConfig>().await?;
    let migrations = laravel::resolve::<Migrations>().await?;
    let ran = migrate(config.database_url.expose(), &migrations).await?;
    console.line(format!("{ran} migration(s) ran"));
    Ok(())
}
