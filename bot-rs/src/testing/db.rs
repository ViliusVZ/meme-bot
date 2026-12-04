//! A test file's own database (`bot/test/pg.ts`): created on the test server from
//! `TEST_DATABASE_URL` (a role with CREATEDB; see README), named `{TEST_DB_PREFIX}_{file}_{random}`,
//! migrated with the bot's own migrations, dropped when the file ends.

use sqlx::{Connection, Executor};

/// One file's database. Dropped by [`FileDb::drop`], or when it goes out of scope (a test that
/// panicked), so a failed run leaves nothing behind.
pub struct FileDb {
    pub name: String,
    pub url: String,
    admin: String,
    dropped: bool,
}

async fn drop_database(admin: &str, name: &str) {
    if let Ok(mut conn) = sqlx::PgConnection::connect(admin).await {
        let _ = conn.execute(sqlx::AssertSqlSafe(format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))).await;
        let _ = conn.close().await;
    }
}

impl Drop for FileDb {
    fn drop(&mut self) {
        if self.dropped {
            return;
        }
        // not inside the test's runtime (it may be unwinding): a thread and a runtime of its own
        let (admin, name) = (self.admin.clone(), self.name.clone());
        let _ = std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                rt.block_on(drop_database(&admin, &name));
            }
        })
        .join();
    }
}

/// A setting from the process environment, else from `bot-rs/.env.testing`.
#[must_use]
pub fn setting(key: &str) -> Option<String> {
    if let Ok(v) = std::env::var(key)
        && !v.is_empty()
    {
        return Some(v);
    }
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".env.testing");
    let text = std::fs::read_to_string(file).ok()?;
    text.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').to_owned())
    })
}

/// Where test databases are created: `TEST_DATABASE_URL`, or on CI (`CI` set, a throwaway
/// Postgres service) the server of `DATABASE_URL`. Never `DATABASE_URL` elsewhere: on a
/// developer's machine it may be a real database.
fn admin_url() -> Option<String> {
    setting("TEST_DATABASE_URL").or_else(|| {
        std::env::var("CI").ok().filter(|v| !v.is_empty())?;
        std::env::var("DATABASE_URL").ok().map(|url| with_database(&url, "postgres"))
    })
}

/// `url` with its database name replaced.
fn with_database(url: &str, database: &str) -> String {
    let (base, query) = url.split_once('?').map_or((url, None), |(b, q)| (b, Some(q)));
    let cut = base.rfind('/').unwrap_or(base.len());
    let mut out = format!("{}/{database}", &base[..cut]);
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    out
}

impl FileDb {
    /// Create the database for `file`.
    ///
    /// # Panics
    ///
    /// `TEST_DATABASE_URL` is unset, or the server refuses.
    pub async fn create(file: &str) -> Self {
        let admin = admin_url().expect("set TEST_DATABASE_URL (or create bot-rs/.env.testing); see bot-rs/README.md");
        let prefix = setting("TEST_DB_PREFIX").unwrap_or_else(|| "rs".into());
        let stem: String = file.trim_end_matches(".json").trim_end_matches(".test").chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let name = format!("{prefix}_{stem}_{:x}", (nanos ^ u128::from(std::process::id()) << 40) & 0xff_ffff_ffff);
        let mut conn = sqlx::PgConnection::connect(&admin).await.expect("connecting with TEST_DATABASE_URL");
        conn.execute(sqlx::AssertSqlSafe(format!("CREATE DATABASE \"{name}\""))).await.expect("CREATE DATABASE (does the role have CREATEDB?)");
        let _ = conn.close().await;
        Self { url: with_database(&admin, &name), name, admin, dropped: false }
    }

    /// Drop it (connections still open are closed).
    pub async fn drop(mut self) {
        drop_database(&self.admin, &self.name).await;
        self.dropped = true;
    }
}

/// Run the bot's migrations on the file's database (under the migration lock, as startup does).
///
/// # Panics
///
/// A migration failed.
pub async fn migrate(url: &str) {
    let env = super::test_env(Some(url), &[]);
    let app = super::configure_with(&env).create();
    app.scope(async || {
        let migrations = laravel::resolve::<laravel::db::Migrations>().await?;
        crate::db::migrate(url, &migrations).await
    })
    .await
    .unwrap_or_else(|e| panic!("migrating the test database: {e:?}"));
}

/// Empty the tables a file names before each scenario.
pub async fn empty(url: &str, tables: &[&str]) {
    if tables.is_empty() {
        return;
    }
    let mut conn = sqlx::PgConnection::connect(url).await.expect("the test database");
    for t in tables {
        conn.execute(sqlx::AssertSqlSafe(format!("DELETE FROM \"{t}\""))).await.unwrap_or_else(|e| panic!("emptying {t}: {e}"));
    }
    let _ = conn.close().await;
}

/// Run a file's own SQL (`setup`, `seed`) on its database.
pub async fn run_sql(url: &str, sql: &str) {
    let mut conn = sqlx::PgConnection::connect(url).await.expect("the test database");
    conn.execute(sqlx::AssertSqlSafe(sql.to_owned())).await.unwrap_or_else(|e| panic!("running {sql}: {e}"));
    let _ = conn.close().await;
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_database_name_is_replaced() {
        assert_eq!(super::with_database("postgres://u:p@h:1/postgres", "x"), "postgres://u:p@h:1/x");
        assert_eq!(super::with_database("postgres://u@h/db?sslmode=disable", "x"), "postgres://u@h/x?sslmode=disable");
    }
}
