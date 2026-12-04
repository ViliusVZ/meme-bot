use laravel::db::AnyTransaction;

/// Adopt the Node bot's database: on a database Drizzle already built, record this migration and
/// change nothing; on an empty one (tests, a new server), build the same schema.
pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    let adopted = tx
        .query("SELECT to_regclass('public.game_nights') IS NOT NULL")
        .scalar::<bool>()
        .await?
        .unwrap_or(false);

    if !adopted {
        tx.query(include_str!("../baseline.sql")).unprepared().await?;
    }

    Ok(())
}
