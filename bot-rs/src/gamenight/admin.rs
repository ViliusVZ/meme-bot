//! Game night's actions of `/admin/gamenight` (app.ts), what the QA scripts drive on the test bot:
//! `start`, `plan`, `reset`, `vote`, `copy`, `late` and `precise`, answering what Node answered.
//! (`tick` and `tap` are WP3's, `stats`, `watch`, `room` and `rooms` WP4's, `lobby` WP6's.)

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::{GameNight, Outcome, Pending};
use crate::alerts::Problem;
use crate::attendance::{Attendance, Attendances};
use crate::routes::admin::{AdminActions, Input, answer, number, quiet};

async fn get<T: Send + Sync + 'static + ?Sized>() -> laravel::Result<Arc<T>> {
    Ok(laravel::resolve::<T>().await?.into())
}

/// `input.day`, or today's.
fn day_or_today(gn: &GameNight, day: Option<&String>) -> String {
    day.cloned().unwrap_or_else(|| super::time::today(&gn.when()))
}

/// `given(x)`: what QA sent, as JavaScript's `String(undefined)` has it when it sent nothing.
fn given(v: Option<&String>) -> String {
    v.cloned().unwrap_or_else(|| "undefined".to_owned())
}

/// An `Outcome` as JSON: its fields when set, as JavaScript's object had them.
fn outcome(r: &Outcome) -> Value {
    let mut o = Map::new();
    if let Some(n) = &r.notice {
        o.insert("notice".into(), json!(n));
    }
    o.insert("update".into(), json!(r.update));
    if r.clear {
        o.insert("clear".into(), json!(true));
    }
    if r.settle {
        o.insert("settle".into(), json!(true));
    }
    Value::Object(o)
}

/// A `night_attendance` row as drizzle returned it.
fn row(a: &Attendance) -> Value {
    json!({ "day": a.day, "user_id": a.user_id, "state": a.state, "eta": a.eta, "message_id": a.message_id, "arrived_at": a.arrived_at, "roast": a.roast })
}

/// WP5's actions.
pub fn admin_actions(actions: &AdminActions) {
    actions
        .on("start", async |input: Input| {
            let gn = get::<GameNight>().await?;
            let r = quiet(gn.start_night(input.user.as_deref(), true, None)).await.map_err(Problem::from)?;
            Ok(answer(Some(r.to_json())))
        })
        .on("plan", async |input: Input| {
            let gn = get::<GameNight>().await?;
            let r = quiet(gn.start_night(input.user.as_deref(), true, input.day.as_deref())).await.map_err(Problem::from)?;
            Ok(answer(Some(r.to_json())))
        })
        .on("reset", async |input: Input| {
            let gn = get::<GameNight>().await?;
            let day = day_or_today(&gn, input.day.as_ref());
            Ok(answer(Some(gn.wipe_night(&day).await.map_err(Problem::from)?)))
        })
        // someone's private copy of a card (what they see after tapping it)
        .on("copy", async |input: Input| {
            let gn = get::<GameNight>().await?;
            let day = day_or_today(&gn, input.day.as_ref());
            Ok(answer(Some(gn.render_card(&day, input.user.as_deref(), None).await.map_err(Problem::from)?)))
        })
        .on("precise", async |input: Input| {
            let gn = get::<GameNight>().await?;
            let within = input.within.as_ref().map_or(120.0, |w| number(Some(w)));
            #[allow(clippy::cast_possible_truncation)]
            let until = gn.now() + within as i64;
            Ok(answer(Some(json!(quiet(gn.starts_due(until)).await.map_err(Problem::from)?))))
        })
        // simulate a late-slip click by its owner, then update the slip
        .on("late", async |input: Input| {
            let late = get::<crate::late::LateSlips>().await?;
            let attendances = get::<Attendances>().await?;
            let (day, user) = (given(input.day.as_ref()), given(input.user.as_ref()));
            let clicker = given(input.clicker.as_ref().or(input.user.as_ref()));
            let choice = input.choice.as_ref().map_or_else(|| "undefined".to_owned(), crate::routes::admin::TextOrNum::text);
            let notice = quiet(late.act(&day, &user, &clicker, &choice)).await.map_err(Problem::from)?;
            let found = attendances.get(&day, &user).await?;
            if notice.is_none()
                && let Some(m) = found.as_ref().and_then(|r| r.message_id.clone())
            {
                let gn = get::<GameNight>().await?;
                let slip = attendances.render(&day, &user).await?;
                gn.discord().edit_message(&gn.config().game_channel_id, &m, slip).await?;
            }
            let mut o = Map::new();
            if let Some(n) = notice {
                o.insert("notice".into(), json!(n));
            }
            if let Some(r) = &found {
                o.insert("row".into(), row(r));
            }
            Ok(answer(Some(Value::Object(o))))
        })
        .on("vote", async |input: Input| {
            let gn = get::<GameNight>().await?;
            quiet(async {
                let day = day_or_today(&gn, input.day.as_ref());
                let action = input.choice.as_ref().map_or_else(|| "undefined".to_owned(), crate::routes::admin::TextOrNum::text);
                // QA wants the side effects done before it looks: the tap's later work starts at once,
                // as a tap's would, and the answer waits for all of it
                let pending = Arc::new(Pending::default());
                let r = gn.act(&day, &given(input.user.as_ref()), &action, input.value.as_deref(), pending.clone()).await.map_err(Problem::from)?;
                pending.settle().await;
                if r.update {
                    gn.refresh(&day, None).await.map_err(Problem::from)?;
                }
                Ok(answer(Some(outcome(&r))))
            })
            .await
        });
}
