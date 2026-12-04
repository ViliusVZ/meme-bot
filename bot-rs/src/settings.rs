//! The `settings` table (key → jsonb) as the Node bot uses it, in one place: [`get`], [`put`]
//! (insert or replace, `updated_at` from the bot's clock), [`put_db_now`] (the same with the
//! database's `now()`, which botvoice.ts and downtime.ts use), [`claim`] (insert if absent: true
//! only for the first caller), [`merge_if`] (compare-and-set on JSON fields), [`append_id`]
//! (`jsonb_set` append), [`delete`] and [`like`].
//!
//! Values are written as `JSON.stringify` text cast to jsonb (`{text}::jsonb`), never as serde's
//! text: jsonb keeps a number's scale, so `3.0` and `3` are different values, and the Node bot
//! writes `3`.

use laravel::db;
use serde_json::Value;

use crate::clock::Clock;
use crate::json::json_text;

/// One row.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: String,
    pub value: Value,
}

/// A condition on the stored value for [`merge_if`].
#[derive(Clone, Debug)]
pub enum Cond {
    /// `(value->>'field')::int = n`
    IntEq(&'static str, i64),
    /// `coalesce((value->>'field')::int, 0) = n`
    IntOrZeroEq(&'static str, i64),
    /// `value->>'field' IS NULL`
    IsNull(&'static str),
}

/// The stored value, if the key exists.
///
/// # Errors
///
/// A database error.
pub async fn get(key: &str) -> laravel::Result<Option<Value>> {
    let row = db::query!("SELECT value::text AS value FROM settings WHERE key = {key}").select_one().await?;
    match row {
        None => Ok(None),
        Some(row) => {
            let text: String = row.try_get("value")?;
            Ok(Some(serde_json::from_str(&text)?))
        }
    }
}

/// Insert or replace, `updated_at` = the bot's clock (`putSetting`, reddit.ts, news.ts, snooze.ts).
///
/// # Errors
///
/// A database error.
pub async fn put(clock: &Clock, key: &str, value: &Value) -> laravel::Result<()> {
    let text = json_text(value);
    let at = clock.now_iso();
    db::query!(
        "INSERT INTO settings (key, value, updated_at) VALUES ({key}, {text}::jsonb, {at}::timestamptz)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at"
    )
    .insert()
    .await?;
    Ok(())
}

/// Insert or replace; a new row gets the column default and a replaced one `now()` (botvoice.ts,
/// downtime.ts: `set: { value, updated_at: sql\`now()\` }`).
///
/// # Errors
///
/// A database error.
pub async fn put_db_now(key: &str, value: &Value) -> laravel::Result<()> {
    let text = json_text(value);
    db::query!(
        "INSERT INTO settings (key, value) VALUES ({key}, {text}::jsonb)
         ON CONFLICT (key) DO UPDATE SET value = {text}::jsonb, updated_at = now()"
    )
    .insert()
    .await?;
    Ok(())
}

/// Insert if absent (`claimSetting`): true only for the first caller. `updated_at` is the
/// column default (the database's `now()`).
///
/// # Errors
///
/// A database error.
pub async fn claim(key: &str, value: &Value) -> laravel::Result<bool> {
    let text = json_text(value);
    let row = db::query!("INSERT INTO settings (key, value) VALUES ({key}, {text}::jsonb) ON CONFLICT DO NOTHING RETURNING key")
        .insert_returning()
        .await?;
    Ok(row.is_some())
}

/// Replace the value without touching `updated_at` (`db.update(settings).set({ value })`).
/// Returns whether the key existed.
///
/// # Errors
///
/// A database error.
pub async fn replace(key: &str, value: &Value) -> laravel::Result<bool> {
    let text = json_text(value);
    let n = db::query!("UPDATE settings SET value = {text}::jsonb WHERE key = {key}").update().await?;
    Ok(n > 0)
}

/// Compare-and-set: `value = value || patch` where every condition holds. Returns whether the
/// row changed (gamenight's ghost-call steps).
///
/// # Errors
///
/// A database error.
pub async fn merge_if(key: &str, patch: &Value, conds: &[Cond]) -> laravel::Result<bool> {
    set_if(key, "value || $2::jsonb", &json_text(patch), conds).await
}

/// Replace the whole value where every condition holds (gamenight's claim of a ghost-call round).
///
/// # Errors
///
/// A database error.
pub async fn replace_if(key: &str, value: &Value, conds: &[Cond]) -> laravel::Result<bool> {
    set_if(key, "$2::jsonb", &json_text(value), conds).await
}

async fn set_if(key: &str, expression: &str, text: &str, conds: &[Cond]) -> laravel::Result<bool> {
    // the field names are constants and the numbers are numbers: only they are written into the SQL
    let mut sql = format!("UPDATE settings SET value = {expression} WHERE key = $1");
    for c in conds {
        sql.push_str(" AND ");
        sql.push_str(&match c {
            Cond::IntEq(field, n) => format!("(value->>'{field}')::int = {n}"),
            Cond::IntOrZeroEq(field, n) => format!("coalesce((value->>'{field}')::int, 0) = {n}"),
            Cond::IsNull(field) => format!("value->>'{field}' IS NULL"),
        });
    }
    sql.push_str(" RETURNING key");
    let rows = db::default_connection()?
        .query(sqlx::AssertSqlSafe(sql))
        .bind(key.to_owned())
        .bind(text.to_owned())
        .update_returning_all()
        .await?;
    Ok(!rows.is_empty())
}

/// `jsonb_set(value, '{field}', coalesce(value->field, '[]') || to_jsonb(id))`: add an id to a list.
///
/// # Errors
///
/// A database error.
pub async fn append_id(key: &str, field: &'static str, id: &str) -> laravel::Result<()> {
    let path = format!("{{{field}}}");
    db::query!(
        "UPDATE settings SET value = jsonb_set(value, {path}::text[], coalesce(value->{field}, '[]'::jsonb) || to_jsonb({id}::text)) WHERE key = {key}"
    )
    .update()
    .await?;
    Ok(())
}

/// Delete the key. Returns whether it existed.
///
/// # Errors
///
/// A database error.
pub async fn delete(key: &str) -> laravel::Result<bool> {
    Ok(db::query!("DELETE FROM settings WHERE key = {key}").delete().await? > 0)
}

/// Every row whose key matches a LIKE pattern (`gn:called:{day}:%`), in the database's order.
///
/// # Errors
///
/// A database error.
pub async fn like(pattern: &str) -> laravel::Result<Vec<Row>> {
    let rows = db::query!("SELECT key, value::text AS value FROM settings WHERE key LIKE {pattern}").select().await?;
    rows.into_iter()
        .map(|row| {
            let key: String = row.try_get("key")?;
            let text: String = row.try_get("value")?;
            Ok(Row { key, value: serde_json::from_str(&text)? })
        })
        .collect()
}
