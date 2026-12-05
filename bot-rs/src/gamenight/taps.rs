//! Game night's taps and commands in WP3's router (interactions.ts's `Night`, `Plan`, `playToday`,
//! the HQ panel's 🎮 and 📅, `/playtoday` and `/plan`), late slips (`Late`), and the open cards
//! following the game list. [`Interactions::with_wp5`] adds them, as `with_wp4` adds WP4's.

use std::sync::Arc;

use serde_json::json;

use super::render::{coming_time_modal, custom_time_modal, suggest_modal};
use super::flow::Started;
use super::{GameNight, InBackground};
use crate::alerts::Problem;
use crate::discord::{EPHEMERAL, response as R};
use crate::interactions::{Answer, Interactions, OLDER, TRIO_ONLY, Tap, ephemeral, message, modal, update};

async fn planner() -> Result<Arc<GameNight>, Problem> {
    Ok(laravel::resolve::<GameNight>().await?.into())
}

/// /playtoday and the 🎮 button. Posting can take a moment (retries), so answer "thinking…" first.
fn play_today(ix: &Arc<Interactions>, tap: &Arc<Tap>) -> Answer {
    let (ix2, token, user) = (ix.clone(), tap.token.clone(), tap.user.id.clone());
    ix.later(None, async move {
        let posted = async {
            let gn = planner().await?;
            gn.start_night(Some(&user), false, None).await.map_err(Problem::from)
        }
        .await;
        let content = match posted {
            Ok(Started::Card { started: true, message_id, .. }) => format!("🎮 Game night poll is up, with your ✅ already in: {}", ix2.card_link(message_id.as_deref())),
            Ok(Started::Card { message_id, stage, .. }) => {
                let state = match stage.as_str() {
                    "ask" => "still collecting yeses",
                    "game" => "picking a game",
                    "time" => "picking a time",
                    "set" => "already locked in 🎉",
                    "off" => "called off",
                    _ => "undefined",
                };
                format!("Today's poll already exists ({state}): {}", ix2.card_link(message_id.as_deref()))
            }
            Ok(Started::Skipped(_)) => "🤔 Couldn't start a poll.".to_owned(),
            Err(e) => {
                ix2.alerts.failed("posting the /playtoday card", &e, &[]);
                "😵 Couldn't post the poll just now. I'll keep retrying every minute, or try again.".to_owned()
            }
        };
        ix2.edit_original(&token, json!({ "content": content })).await;
        Ok::<_, Problem>(())
    });
    Ok(json!({ "type": R::DEFERRED_MESSAGE, "data": { "flags": EPHEMERAL } }))
}

/// 📅 the plan picker: plan:<day>
async fn plan_tap(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    if !tap.is_player {
        return Ok(ephemeral(TRIO_ONLY));
    }
    let day = tap.after(5).to_owned();
    let (ix2, token, user) = (ix.clone(), tap.token.clone(), tap.user.id.clone());
    ix.later(None, async move {
        let posted = async {
            let gn = planner().await?;
            let r = gn.start_night(Some(&user), false, Some(&day)).await.map_err(Problem::from)?;
            Ok::<_, Problem>((r, super::time::today(&gn.when())))
        }
        .await;
        let content = match posted {
            Ok((Started::Skipped(_), _)) => "That day is already over 🕰️".to_owned(),
            Ok((Started::Card { started, message_id, .. }, today)) => {
                let when = if day == today { "today".to_owned() } else { crate::localtime::weekday_of(&day).to_owned() };
                let link = ix2.card_link(message_id.as_deref());
                if started { format!("🎮 Poll for **{when}** is up, with your ✅ already in: {link}") } else { format!("**{when}** already has a poll: {link}") }
            }
            Err(e) => {
                ix2.alerts.failed("posting a planned day's card", &e, &[]);
                "😵 Couldn't post that poll just now. Try again in a minute.".to_owned()
            }
        };
        ix2.note(&token, &content).await;
        Ok::<_, Problem>(())
    });
    Ok(json!({ "type": R::DEFERRED_UPDATE }))
}

/// A game-night button, select or form: gn:<day>:<action>[:<value>]
#[allow(clippy::too_many_lines)]
async fn night_tap(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    let gn = planner().await?;
    let day = tap.part(1).unwrap_or_default().to_owned();
    let action = tap.part(2).unwrap_or_default().to_owned();
    // the rest after the action, as JS `cid.split(":")` and `rest.join(":")` (a time's value has no colons; a leave-by does)
    let arg = (tap.parts.len() > 3).then(|| tap.parts[3..].join(":"));
    let user = tap.user.id.clone();
    if tap.is_button() && ["suggest", "custom", "leaveby", "comingat"].contains(&action.as_str()) {
        if !tap.is_player {
            return Ok(ephemeral(TRIO_ONLY));
        }
        let form = match action.as_str() {
            "suggest" => suggest_modal(&day),
            "custom" => custom_time_modal(&day),
            "comingat" => coming_time_modal(&day, arg.as_deref().unwrap_or("")),
            _ => gn.leave_by_modal(&day, &user).await?,
        };
        return Ok(modal(form));
    }
    // 📞 her answer to a call (a DM, or #game-night when her DMs are closed): the call becomes its result
    if action == "call" {
        if !tap.is_player {
            return Ok(ephemeral(TRIO_ONLY));
        }
        let hooks = gn.ports().hooks.clone();
        return Ok(match hooks.answer_call(&gn, &day, &user, arg.as_deref() == Some("yes")).await? {
            Some((said, after)) => {
                // the reply first; the card, the roast, #game-night and the rings after it (N2).
                // A failure there is logged as a warning (and DMs the owner), not lost.
                if let Some(after) = after {
                    ix.later(Some("📞 the call's answer: card, roast, #game-night"), async move { after.await.map_err(Problem::from) });
                }
                update(json!({ "content": said, "components": [], "allowed_mentions": { "parse": [] } }))
            }
            None => ephemeral(OLDER),
        });
    }
    // "coming?"'s form also carries whom it asked: "HH:MM|<who>"
    let value = if tap.is_form() {
        let field = tap.first_field().and_then(|f| f.value.clone());
        if action == "comingat" { Some(format!("{}|{}", field.unwrap_or_default(), arg.clone().unwrap_or_default())) } else { field }
    } else {
        arg.clone().or_else(|| tap.value().map(str::to_owned))
    };
    let later = Arc::new(InBackground(ix.background.clone(), "game-night follow-up (pings, event)"));
    let r = gn.act(&day, &user, &action, value.as_deref(), later).await?;
    // 🎧 "coming?" answered by the one asked: its buttons come off (the answer is posted below it)
    if r.clear
        && let (Some(channel), Some(msg)) = (tap.i.channel_id.clone(), tap.message_id().map(str::to_owned))
    {
        let discord = ix.discord.clone();
        ix.later(Some("coming? buttons"), async move { discord.edit_message(&channel, &msg, json!({ "components": [] })).await.map(|_| ()) });
    }
    let own = tap.from_private_copy();
    let panel = if own { tap.message_id().map(str::to_owned) } else { None };
    // `tracked` hears when the tracking is done (or gave up)
    let track = {
        let (ix, tap, panel, card) = (ix.clone(), tap.clone(), panel.clone(), format!("gn:{day}"));
        move |tracked: Option<tokio::sync::oneshot::Sender<()>>| {
            let ix2 = ix.clone();
            ix.later(Some("panel"), async move {
                let r = ix2.panels.track(&card, &tap.user.id, &tap.token, panel.as_deref()).await;
                drop(tracked);
                r
            });
        }
    };
    // a refusal on your private panel shows up in the panel itself, not as another message
    if !r.update && own && tap.is_player {
        track(None);
        let notice = format!("⚠️ {}", r.notice.as_deref().unwrap_or("🤷"));
        return Ok(update(gn.render_card(&day, Some(&user), Some(&notice)).await?));
    }
    if !r.update {
        return Ok(ephemeral(r.notice.as_deref().unwrap_or("🤷")));
    }
    // still voting: the clicker gets (or keeps) their private copy with their picks highlighted, and
    // the public card follows along. Nothing left to pick (locked in, called off): just the card.
    let stage = super::store::night(&day).await?.map(|n| n.stage).unwrap_or_default();
    if !own && !["ask", "game", "time"].contains(&stage.as_str()) {
        if let Some(n) = &r.notice {
            ix.followup(&tap.token, json!({ "content": n, "flags": EPHEMERAL }));
        }
        let (g, d) = (gn.clone(), day.clone());
        ix.later(Some("panels"), async move { g.sync_panels(&d, None).await.map_err(Problem::from) });
        return Ok(update(gn.render_card(&day, None, None).await?));
    }
    // every other private copy follows too (each player's, for 15 min after their last tap). The
    // copies are synced once this tap's own copy is tracked: Node's one database connection ran
    // the tracking's insert before the sync's read, so the sync always found it; a pool doesn't
    let (g, d, mine) = (gn.clone(), day.clone(), panel.map(|message_id| super::ports::Mine { message_id, notice: r.notice.clone() }));
    let (tracked, was_tracked) = tokio::sync::oneshot::channel();
    ix.later(Some("card refresh"), async move {
        if g.refresh_card(&d).await? {
            let _ = was_tracked.await;
            g.sync_panels(&d, mine).await?;
        }
        Ok::<_, super::Fault>(())
    });
    track(Some(tracked));
    let mine = gn.render_card(&day, Some(&user), r.notice.as_deref()).await?;
    Ok(if own { update(mine) } else { message(mine) })
}

impl Interactions {
    /// Game night's taps and commands (WP5), and the open cards following the game list.
    #[must_use]
    pub fn with_wp5(self) -> Self {
        self.on_tap("gn", night_tap);
        self.on_tap("plan", plan_tap);
        // 🏃 a late slip: late:<day>:<owner>:<5|15|30|out>
        self.on_tap("late", async |_, tap| {
            let (day, owner, choice) = (tap.part(1).unwrap_or("undefined"), tap.part(2).unwrap_or("undefined"), tap.part(3).unwrap_or("undefined"));
            let late = laravel::resolve::<crate::late::LateSlips>().await?;
            if let Some(notice) = late.act(day, owner, &tap.user.id, choice).await? {
                return Ok(ephemeral(&notice));
            }
            Ok(update(laravel::resolve::<crate::attendance::Attendances>().await?.render(day, owner).await?))
        });
        self.on_tap("hub:play", async |ix, tap| play_today(&ix, &tap));
        self.on_tap("hub:plan", async |_, _| Ok(message(planner().await?.plan_picker_card().await?)));
        self.on_command("playtoday", async |ix, tap| if tap.is_player { play_today(&ix, &tap) } else { Ok(ephemeral(TRIO_ONLY)) });
        self.on_command("plan", async |_, tap| Ok(if tap.is_player { message(planner().await?.plan_picker_card().await?) } else { ephemeral(TRIO_ONLY) }));
        // the game list changed (➕ added, 🗑️ removed): the open cards' dropdowns follow
        self.on_games_changed(async || {
            if let Ok(gn) = planner().await {
                let _ = gn.refresh_open().await;
            }
        });
        self
    }
}
