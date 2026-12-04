//! The database connection: today's pool settings (db/db.ts `PgLive`): 10 connections, idle 30 s,
//! acquire 5 s, the app's name, and a statement timeout of 30 s and an idle-in-transaction one of
//! 60 s (a query stuck on a lock fails instead of hanging its job).

use laravel::config::database::{ConnectionConfig, Database};
use laravel::config::{self, Env};
use laravel::time::ToSpan;

/// `SET` statements for a new connection.
#[must_use]
pub fn session_settings(app_name: &str) -> String {
    format!(
        "SET statement_timeout = '30s'; SET idle_in_transaction_session_timeout = '60s'; SET application_name = '{}'",
        app_name.replace('\'', "''")
    )
}

#[config::section]
fn database(env: &Env) -> Database {
    let mut database = Database::from_env(env);
    let app_name = env.get::<String>("APP_NAME").filter(|v| !v.is_empty()).unwrap_or_else(|| "meme-bot".into());
    let mut connection = ConnectionConfig::new("postgres://postgres@127.0.0.1/meme_bot")
        .initialize(sqlx::AssertSqlSafe(session_settings(&app_name)))
        .acquire_timeout(5.seconds())
        .idle_timeout(30.seconds());
    connection.max_connections = 10;
    database.add_connection("postgres", connection).apply_env(env);
    database
}
