//! Port of `games.ts`: the game list (names are citext, so every lookup casts to `::citext`).

use laravel::db;

use crate::clock::Clock;

/// One game (`Game`).
#[derive(Clone, Debug, PartialEq, Eq, db::FromRow)]
pub struct Game {
    pub name: String,
    pub emoji: Option<String>,
    pub plays: i32,
}

/// `s.slice(0, n)`: the first `n` UTF-16 code units (a split surrogate pair is dropped, where
/// JavaScript would keep a lone half that Postgres then refuses).
#[must_use]
pub fn js_slice(s: &str, n: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in s.chars() {
        units += c.len_utf16();
        if units > n {
            break;
        }
        out.push(c);
    }
    out
}

/// The `Games` service.
#[derive(Clone)]
pub struct Games {
    clock: Clock,
}

impl Games {
    #[must_use]
    pub fn new(clock: Clock) -> Self {
        Self { clock }
    }

    /// The game list, most played first (a dropdown holds 25).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn list(&self, limit: i64) -> laravel::Result<Vec<Game>> {
        db::query!("SELECT name::text AS name, emoji, plays FROM games ORDER BY plays DESC, seq ASC LIMIT {limit}")
            .select_as::<Game>()
            .await
    }

    /// Adds a game if it's new; gives its stored name (names are case-insensitive), or `None` for a
    /// blank one.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn add(&self, raw: &str, user: &str) -> laravel::Result<Option<String>> {
        let name = js_slice(&raw.split_whitespace().collect::<Vec<_>>().join(" "), 60);
        if name.is_empty() {
            return Ok(None);
        }
        let at = self.clock.now_iso();
        db::query!("INSERT INTO games (name, emoji, added_by, added_at) VALUES ({name}, NULL, {user}, {at}) ON CONFLICT DO NOTHING")
            .insert()
            .await?;
        let stored = db::query!("SELECT name::text AS name FROM games WHERE name = {name}::citext").select_as::<String>().await?;
        Ok(stored.into_iter().next())
    }

    /// # Errors
    ///
    /// A database error.
    pub async fn remove(&self, name: &str) -> laravel::Result<()> {
        db::query!("DELETE FROM games WHERE name = {name}::citext").delete().await?;
        Ok(())
    }

    /// "👻 Phasmophobia", using each game's emoji.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn label(&self) -> laravel::Result<Label> {
        #[derive(db::FromRow)]
        struct Row {
            name: String,
            emoji: Option<String>,
        }
        let list = db::query!("SELECT name::text AS name, emoji FROM games").select_as::<Row>().await?;
        // a later duplicate (by lower case) wins, as a Map built from the list
        let mut emoji = std::collections::HashMap::new();
        for g in list {
            emoji.insert(g.name.to_lowercase(), g.emoji);
        }
        Ok(Label { emoji })
    }

    /// A game's emoji, or 🎮.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn emoji_for(&self, game: &str) -> laravel::Result<String> {
        let found = db::query!("SELECT emoji FROM games WHERE name = {game}::citext").select_as::<Option<String>>().await?;
        Ok(found.into_iter().next().flatten().unwrap_or_else(|| "🎮".into()))
    }
}

/// [`Games::label`]'s function.
#[derive(Clone, Debug, Default)]
pub struct Label {
    emoji: std::collections::HashMap<String, Option<String>>,
}

impl Label {
    #[must_use]
    pub fn of(&self, game: &str) -> String {
        let e = self.emoji.get(&game.to_lowercase()).cloned().flatten().unwrap_or_else(|| "🎮".into());
        format!("{e} {game}")
    }
}
