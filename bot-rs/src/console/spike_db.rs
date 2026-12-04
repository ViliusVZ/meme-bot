use laravel::console::{Console, command};
use laravel::db;
use laravel::model::{create, row, update};
use serde_json::json;

use crate::models::{Game, GameNight, Roast, Setting};

/// Item 2 of the spike: write and read the bot's tables through models.
#[command("spike:db")]
async fn spike_db(console: &mut Console) -> laravel::Result<()> {
    let day = "2099-01-01";
    GameNight::query().filter(GameNight::day.eq(day)).delete().await?;

    let night = create!(GameNight {
        day: day,
        stage: "vote",
        start_at: Some(4_070_995_200_i64),
        roast: Some(Roast { who: [("123456789012345678".into(), "ghost".into())].into(), stage: "vote".into() }),
    })
    .await?;
    console.line(format!("created: {night:?}"));

    let found = GameNight::find(day.to_owned()).await?;
    console.line(format!("found: {found:?}"));

    let affected = Setting::upsert(
        row!([Setting { key: "spike_rs", value: json!({ "n": 1, "nested": [1, 2] }) }]),
        [Setting::key],
        [Setting::value],
    )
    .await?;
    let affected2 = Setting::upsert(
        row!([Setting { key: "spike_rs", value: json!({ "n": 2 }) }]),
        [Setting::key],
        [Setting::value],
    )
    .await?;
    let setting = Setting::find("spike_rs".to_owned()).await?;
    console.line(format!("upserted {affected}+{affected2}: {setting:?}"));

    Game::query().filter(Game::name.eq("Phasmophobia")).delete().await?;
    create!(Game { name: "Phasmophobia", added_at: "2026-12-04T00:00:00Z" }).await?;
    let typed = Game::query().filter(Game::name.eq("phasmophobia")).count().await?;
    // A String binds as `text`, and `citext = text` compares as text: case-sensitive. Cast the parameter.
    let lookup = "phasmophobia";
    let cast = Game::query().filter(db::raw!("name = {lookup}::citext")).get().await?;
    console.line(format!("citext: typed eq matched {typed}, raw ::citext matched {cast:?}"));

    // A model write inside db::transaction, then an error: does the model join the transaction?
    let failed: laravel::Result<()> = db::transaction(async |_tx| {
        update!(GameNight::query().filter(GameNight::day.eq(day)) { stage: "called_off" }).await?;
        let seen = GameNight::find(day.to_owned()).await?.map(|n| n.stage);
        console.line(format!("inside tx: {seen:?}"));
        Err(laravel::abort_with(500, "roll it back"))
    })
    .await;
    let after = GameNight::find(day.to_owned()).await?.map(|n| n.stage);
    console.line(format!("tx result: {failed:?}; stage after rollback: {after:?}"));

    crate::jobs::MarkSetting { key: "spike_job".into() }.dispatch().await?;
    console.line("dispatched MarkSetting");

    Ok(())
}
