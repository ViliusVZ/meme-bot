//! gamenight.ts "🎧 showing up is an answer" (WP6): `earlyBirds`, `showedUp`, `strikeOutLines`,
//! `strikeRoast`, `comingGone`, `calledIn`, `knownGame`.
//!
//! The card is a way for the three of us to find out whether and when we play, not a gate. Sitting
//! in a voice room together answers it: everyone, in one room for [`SETTLE`], and the night is on,
//! now, whatever step the card is on (even called off). The game: the card's, else what Discord
//! shows them playing, else the room's, else the one our recent nights clearly were. Nobody is
//! pinged (they're all here); one silent line says so, with 🛋️ to take it back. Two of us together
//! and the third not there (and not a no): the third gets one message, once a night, with one-tap
//! answers ("Coming?").

use laravel::db;
use serde_json::{Value, json};

use super::starts::{Quiet, StartLine};
use super::store::{Bind, answered_key, called_key, hangout_key, in_voice_key, nights_where, out_lines_key, roast_msg_key, showed_key};
use super::time::{Votes, time_label, today};
use super::{Fault, GameNight, Night, Result, SETTLE, mention, reply_to};
use crate::config::allowed_mentions;
use crate::lines::{coming_line, spoken_name};
use crate::live::Where;

/// What showing up did: the night it started, and when to look again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Showed {
    pub started: Option<String>,
    pub due: Option<i64>,
}

fn place_of<'a>(place: &'a Where, user: &str) -> Option<&'a str> {
    place.iter().find(|(u, _)| u == user).and_then(|(_, c)| c.as_deref())
}

fn list(items: &[String]) -> String {
    crate::json::json_text(&json!(items))
}

impl GameNight {
    /// ⚔️ Early birds: all three of us here before a locked-in night (spontaneous decides): the
    /// night starts now. `given` is who's where (live gives it; the minute reads Presence, and does
    /// nothing without a snapshot: never on a guess) (`earlyBirds`).
    ///
    /// # Errors
    ///
    /// The database or Discord.
    pub async fn early_birds(&self, given: Option<&Where>, at: Option<i64>) -> Result<Showed> {
        let t = at.unwrap_or_else(|| self.now());
        let place: Where = match given {
            Some(w) => w.clone(),
            None => {
                if !self.inner.presence.is_ready() {
                    return Ok(Showed::default());
                }
                self.trio().into_iter().map(|u| {
                    let c = self.inner.presence.last_known(&u);
                    (u, c)
                }).collect()
            }
        };
        self.showed_up(&place, t).await
    }

    async fn showed_up(&self, place: &Where, t: i64) -> Result<Showed> {
        let w = self.when();
        let day = today(&w);
        let none = Showed::default();
        let Some(n) = nights_where("day = $1", vec![Bind::Text(day.clone())]).await?.into_iter().next() else { return Ok(none) };
        if n.stage == "set" && n.reminded {
            return Ok(none);
        }
        let ps = self.trio();
        // the card shows who's in voice (one of us alone: whoever looks knows someone's waiting)
        let in_voice: Vec<String> = ps.iter().filter(|p| place_of(place, p).is_some()).cloned().collect();
        let shown = self.id_list(&in_voice_key(&day)).await?;
        if shown.join(",") != in_voice.join(",") {
            self.put_setting(&in_voice_key(&day), &json!(in_voice)).await?;
            if let Err(e) = self.refresh(&day, None).await {
                self.log_info(&format!("card refresh (voice) {}", e.text()));
            }
        }
        if let Err(e) = self.coming_gone(&day, place, t).await {
            self.log_info(&format!("coming? gone {}", e.text()));
        }
        if crate::routes::admin::truthy(self.get_setting(&hangout_key(&day)).await?.as_ref()) {
            return Ok(none);
        }
        let ask = self.votes(&day, "ask").await?;
        // all of us or it isn't a game night: two in a room are two friends playing (a no or a
        // "not tonight" never shrinks who has to be there)
        let expected = ps.clone();
        let channel = expected.first().and_then(|p| place_of(place, p)).map(str::to_owned);
        let together = channel.is_some() && expected.iter().all(|p| place_of(place, p) == channel.as_deref());
        if !together {
            return self.called_in(&n, place, &ask, t).await;
        }
        let channel = channel.unwrap_or_default();
        // settled: here since the last of them arrived (their current stretch, as tracked for stats)
        #[derive(db::FromRow)]
        struct S {
            user_id: String,
            channel_id: String,
            started_at: i64,
        }
        let l = list(&expected);
        let segs = db::query!(
            "SELECT user_id, channel_id, started_at FROM voice_segments WHERE open = true AND user_id IN (SELECT jsonb_array_elements_text({l}::jsonb))"
        )
        .select_as::<S>()
        .await?;
        let since = expected
            .iter()
            .map(|p| segs.iter().find(|x| x.user_id == *p && x.channel_id == channel).map_or(t, |x| x.started_at))
            .max()
            .unwrap_or(i64::MIN);
        if t < since + SETTLE {
            return Ok(Showed { started: None, due: Some(since + SETTLE) });
        }
        let sp = self.ports().spontaneous.clone();
        // 🛋️ someone said they're just hanging out (the Lobby's own buttons): leave this gathering alone
        if sp.left_alone().await? {
            return Ok(none);
        }
        // a game already picked, but two of them shown in another of ours: don't start the wrong game
        if let Some(g) = &n.game
            && let Some((dg, by)) = sp.detect(&expected).await?
            && by.len() >= 2
            && dg.to_lowercase() != g.to_lowercase()
        {
            return Ok(none);
        }
        // a locked-in night ahead: the early birds' start, as before (now, with "was …" in its silent line)
        if n.stage == "set" {
            let started = self.claim_start(&n, None, Some(t), Quiet::Room, None, &[]).await?;
            return Ok(Showed { started: started.then(|| day.clone()), due: None });
        }
        let mut how = "card";
        let mut game = sp.card_game(&day).await?;
        if game.is_none()
            && let Some((dg, by)) = sp.detect(&expected).await?
            && by.len() >= 2
        {
            game = Some(dg);
            how = "playing";
        }
        if game.is_none() {
            // all of them in one of our game rooms (the Lobby question's answer, or a room opened by hand): that game
            game = self.ports().rooms.open_rooms().await?.into_iter().find(|r| r.channel_id == channel).map(|r| r.game);
        }
        if game.is_none() {
            game = self.usual_game(t).await?;
            how = "usual";
        }
        let Some(game) = game else { return Ok(none) };
        let game_votes = self.votes(&day, "game").await?;
        let time_votes = self.votes(&day, "time").await?;
        let showed: Vec<String> = expected
            .iter()
            .filter(|p| !ask.is(p, "yes") || n.stage == "off" || (n.stage == "game" && !game_votes.has(p)) || (n.stage == "time" && !time_votes.has(p)))
            .cloned()
            .collect();
        // the claim: the card catches up to reality, once
        let stage = n.stage.clone();
        let claimed = db::query!(
            "UPDATE game_nights SET stage = 'set', game = {game}, start_at = {t}, stage_at = {t}, reminded = false, note = NULL, paused_until = NULL WHERE day = {day} AND stage = {stage} AND reminded = false RETURNING day"
        )
        .update_returning_all()
        .await?;
        if claimed.is_empty() {
            return Ok(none);
        }
        let record = json!({
            "prev": { "stage": n.stage, "game": n.game, "start_at": n.start_at, "note": n.note, "stage_at": n.stage_at },
            "showed": showed,
            "how": how,
        });
        self.put_setting(&showed_key(&day), &record).await?;
        if n.stage == "off" {
            self.strike_roast(&day).await?;
            self.strike_out_lines(&day).await?;
        }
        self.clear_nudge(&n).await?;
        let fresh = self.night_of(&day).await?;
        let emoji = self.emoji_for(&game).await?;
        let why = match how {
            "playing" => ", what Discord shows you in",
            "usual" => ", your usual",
            _ => "",
        };
        let head = if n.stage == "off" {
            format!("🎧 Called off? Apparently not: everyone showed up anyway, so game night is on: {emoji} **{game}**{why}.")
        } else {
            format!("🎧 Everyone's here, so game night is on: {emoji} **{game}**{why}.")
        };
        let others: Vec<String> = if how == "card" {
            Vec::new()
        } else {
            sp.recent_games(3).await?.into_iter().filter(|g| g.to_lowercase() != game.to_lowercase()).take(2).collect()
        };
        let mut buttons = vec![json!({ "type": 2, "style": 2, "label": "We're just hanging out", "custom_id": format!("gn:{day}:hangout"), "emoji": { "name": "🛋️" } })];
        for g in &others {
            buttons.push(json!({
                "type": 2, "style": 2,
                "label": crate::games::js_slice(&format!("Play {g}"), 80),
                "custom_id": crate::games::js_slice(&format!("gn:{day}:switch:{g}"), 100),
                "emoji": { "name": "🔁" },
            }));
        }
        let line = StartLine { head, components: json!([{ "type": 1, "components": buttons }]) };
        let started = self.claim_start(&fresh, None, None, Quiet::Voice, Some(line), &[]).await?;
        Ok(Showed { started: started.then_some(day), due: None })
    }

    /// 😴 Someone said "not tonight" and turned up anyway: their line is struck through (`strikeOutLines`).
    pub(crate) async fn strike_out_lines(&self, day: &str) -> Result<()> {
        let lines = self.get_setting(&out_lines_key(day)).await?.and_then(|v| v.as_object().cloned()).unwrap_or_default();
        for (user, id) in lines {
            let Some(id) = id.as_str() else { continue };
            let body = json!({ "content": format!("😴 ~~{} is out tonight.~~", mention(&user)), "allowed_mentions": { "parse": [] } });
            if let Err(e) = self.discord().edit_message(&self.config().game_channel_id, id, body).await {
                self.log_info(&format!("out-line strike {}", Fault::from(e).text()));
            }
        }
        Ok(())
    }

    /// 🔥 The night was called off and then started after all: the roast keeps its line, its claim
    /// is struck (`strikeRoast`).
    pub(crate) async fn strike_roast(&self, day: &str) -> Result<()> {
        let Some(saved) = self.get_setting(&roast_msg_key(day)).await?.filter(Value::is_object) else { return Ok(()) };
        let (Some(id), Some(before)) = (saved["id"].as_str(), saved["content"].as_str()) else { return Ok(()) };
        let content = strike_claim(before);
        if content == before {
            return Ok(());
        }
        if let Err(e) = self.discord().edit_message(&self.config().game_channel_id, id, json!({ "content": content, "allowed_mentions": { "parse": [] } })).await {
            self.log_info(&format!("roast strike {}", Fault::from(e).text()));
        }
        let mut next = saved.clone();
        next["content"] = json!(content);
        self.put_setting(&roast_msg_key(day), &next).await
    }

    /// The two left before the third answered: "Coming?" stops saying they're there (past tense,
    /// no buttons) (`comingGone`).
    async fn coming_gone(&self, day: &str, place: &Where, t: i64) -> Result<()> {
        let w = self.when();
        for c in crate::settings::like(&format!("gn:called:{day}:%")).await? {
            let v = &c.value;
            let (Some(message_id), Some(two)) = (v.get("message_id").and_then(Value::as_str), v.get("two").and_then(Value::as_array)) else { continue };
            if crate::routes::admin::truthy(v.get("gone")) {
                continue;
            }
            let two: Vec<String> = two.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect();
            let third = c.key.rsplit(':').next().unwrap_or_default().to_owned();
            if two.iter().any(|p| place_of(place, p).is_some()) {
                continue; // still in voice
            }
            if crate::routes::admin::truthy(self.get_setting(&answered_key(day, &third)).await?.as_ref()) {
                continue; // answered: it says so already
            }
            let mut next = v.clone();
            next["gone"] = json!(true);
            self.put_setting(&c.key, &next).await?;
            let channel = v.get("channel").and_then(Value::as_str).map_or_else(|| self.config().lobby_channel_id.clone(), str::to_owned);
            let names: Vec<&str> = two.iter().map(|p| spoken_name(p)).collect();
            let content = format!("🎧 {}, {} were in <#{channel}> until {}.", mention(&third), names.join(" and "), time_label(&w, t, day));
            if let Err(e) = self.discord().edit_message(&self.config().game_channel_id, message_id, json!({ "content": content, "components": [], "allowed_mentions": { "parse": [] } })).await {
                self.log_info(&format!("coming? gone {}", Fault::from(e).text()));
            }
        }
        Ok(())
    }

    /// Two of us together in voice, the third not (and not a no): one message to the third, once a
    /// night (`calledIn`).
    async fn called_in(&self, n: &Night, place: &Where, ask: &Votes, t: i64) -> Result<Showed> {
        let none = Showed::default();
        // a locked-in night has its own early-bird card and start ping; "just hanging out" means just that
        if n.stage == "set" || self.ports().spontaneous.left_alone().await? {
            return Ok(none);
        }
        let ps = self.trio();
        let mut by_channel: Vec<(String, Vec<String>)> = Vec::new();
        for p in &ps {
            if let Some(c) = place_of(place, p) {
                match by_channel.iter_mut().find(|(k, _)| k == c) {
                    Some((_, us)) => us.push(p.clone()),
                    None => by_channel.push((c.to_owned(), vec![p.clone()])),
                }
            }
        }
        let Some((channel, two)) = by_channel.into_iter().find(|(_, us)| us.len() == 2) else { return Ok(none) };
        let Some(third) = ps.iter().find(|p| !two.contains(p)).cloned() else { return Ok(none) };
        if ask.is(&third, "no") {
            return Ok(none);
        }
        #[derive(db::FromRow)]
        struct S {
            user_id: String,
            started_at: i64,
        }
        let l = list(&two);
        let segs = db::query!(
            "SELECT user_id, started_at FROM voice_segments WHERE open = true AND channel_id = {channel} AND user_id IN (SELECT jsonb_array_elements_text({l}::jsonb))"
        )
        .select_as::<S>()
        .await?;
        let since = two.iter().map(|p| segs.iter().find(|x| x.user_id == *p).map_or(t, |x| x.started_at)).max().unwrap_or(i64::MIN);
        if t < since + SETTLE {
            return Ok(Showed { started: None, due: Some(since + SETTLE) });
        }
        if !self.claim_setting(&called_key(&n.day, &third), &json!({ "at": t })).await? {
            return Ok(none);
        }
        let game = self.known_game(n).await?;
        let in_room = self.ports().rooms.open_rooms().await?.iter().any(|r| r.channel_id == channel);
        let what = match game {
            Some(g) if !in_room => format!(" for {} **{g}**", self.emoji_for(&g).await?),
            _ => String::new(),
        };
        // only the one who was asked can answer (the id says who)
        let day = &n.day;
        let button = |label: &str, e: &str, action: String, style: u8| json!({ "type": 2, "style": style, "label": label, "custom_id": format!("gn:{day}:{action}"), "emoji": { "name": e } });
        let two_refs: Vec<&str> = two.iter().map(String::as_str).collect();
        let mut body = json!({
            // the one who's missing is pinged; the two already there are named, not pinged
            "content": coming_line(&third, &two_refs, &channel, &what),
            "allowed_mentions": allowed_mentions(std::slice::from_ref(&third)),
            "components": [
                { "type": 1, "components": [
                    button("On my way", "🏃", format!("coming:0:{third}"), 1),
                    button("15 min", "⏰", format!("coming:15:{third}"), 2),
                    button("30 min", "⏰", format!("coming:30:{third}"), 2),
                    button("1 h", "⏰", format!("coming:60:{third}"), 2),
                ] },
                { "type": 1, "components": [button("Other time", "⌨️", format!("comingat:{third}"), 2), button("Not tonight", "😴", format!("nottonight:{third}"), 2)] },
            ],
        });
        if let Some(r) = reply_to(n.message_id.as_deref()) {
            body["message_reference"] = r;
        }
        let m = self.discord().create_message(&self.config().game_channel_id, body).await?;
        // remembered, so a room opening for the two can point the message at it (spontaneous)
        self.put_setting(&called_key(&n.day, &third), &json!({ "at": t, "message_id": m.id, "two": two, "channel": channel })).await?;
        Ok(none)
    }

    /// The game tonight's card actually names: picked, leading its game vote, or the usual one an
    /// open card states. A called-off night names none (`knownGame`).
    async fn known_game(&self, n: &Night) -> Result<Option<String>> {
        if n.stage == "off" {
            return Ok(None);
        }
        if let Some(g) = &n.game {
            return Ok(Some(g.clone()));
        }
        let mut tally: Vec<(String, usize)> = Vec::new();
        for g in self.votes(&n.day, "game").await?.values() {
            match tally.iter_mut().find(|(k, _)| k == g) {
                Some((_, c)) => *c += 1,
                None => tally.push((g.to_owned(), 1)),
            }
        }
        // a stable sort, as Array.prototype.sort
        tally.sort_by_key(|t| std::cmp::Reverse(t.1));
        if let Some(first) = tally.first()
            && tally.get(1).is_none_or(|s| s.1 < first.1)
        {
            return Ok(Some(first.0.clone()));
        }
        if n.stage == "ask" { self.assumed_game().await } else { Ok(None) }
    }
}

/// `content.replace(/\*\*([^*\n]+ is off)\*\*/, "~~$1~~")`: the first bold "… is off" is struck.
fn strike_claim(content: &str) -> String {
    let mut from = 0;
    while let Some(i) = content[from..].find("**").map(|i| i + from) {
        let rest = &content[i + 2..];
        // the longest run of [^*\n] after the opening **
        let run = rest.find(['*', '\n']).unwrap_or(rest.len());
        let inner = &rest[..run];
        if inner.ends_with(" is off") && inner.len() > " is off".len() && rest[run..].starts_with("**") {
            return format!("{}~~{inner}~~{}", &content[..i], &rest[run + 2..]);
        }
        from = i + 1;
    }
    content.to_owned()
}

#[cfg(test)]
mod tests {
    use super::strike_claim;

    #[test]
    fn strikes_the_first_claim() {
        assert_eq!(strike_claim("🔥 **Game night is off** because x"), "🔥 ~~Game night is off~~ because x");
        assert_eq!(strike_claim("no claim **here**"), "no claim **here**");
        assert_eq!(strike_claim("**a** then **b is off**"), "**a** then ~~b is off~~");
    }
}
