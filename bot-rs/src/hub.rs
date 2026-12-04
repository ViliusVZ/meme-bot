//! Port of `hub.ts`: WP3. Button-first entry points: /help (private) and the pinned "Game Night
//! HQ" panel share the same guide and action buttons, so nobody has to remember a single command.
//! The panel also carries the 🔇 Bot voice toggle, showing whether it's on. The toggle's two
//! settings calls (`voice_enabled`, `toggle_voice`) live here; `BotVoice` (botvoice.rs) reads and
//! flips the same `bot_voice` setting through them.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::config::AppConfig;
use crate::discord::{EPHEMERAL, IS_COMPONENTS_V2};
use crate::games::Games;
use crate::ui::{divider, text};

fn button(style: u8, emoji: &str, label: &str, id: &str) -> Value {
    json!({ "type": 2, "style": style, "emoji": { "name": emoji }, "label": label, "custom_id": id })
}

/// The two rows of action buttons.
#[must_use]
pub fn actions() -> Vec<Value> {
    vec![
        json!({ "type": 1, "components": [button(3, "🎮", "Play today", "hub:play"), button(1, "📅", "Plan a day", "hub:plan"), button(1, "🔊", "Game room", "hub:room"), button(2, "😴", "Snooze", "hub:snooze")] }),
        json!({ "type": 1, "components": [button(1, "🗳️", "New poll", "hub:poll"), button(2, "🕹️", "Games", "hub:games"), button(2, "📊", "Stats", "hub:stats"), button(2, "❓", "Help", "hub:help")] }),
    ]
}

/// 🔇 The bot's voice, on or off: tapping it flips it (the panel shows the new state).
#[must_use]
pub fn voice_toggle(on: bool) -> Value {
    json!({ "type": 1, "components": [button(if on { 3 } else { 2 }, if on { "🔊" } else { "🔇" }, if on { "Bot voice: on" } else { "Bot voice: off" }, "hub:voice")] })
}

fn guide(c: &AppConfig) -> Vec<Value> {
    let mut out = vec![
        text("## 🥋 Klodas Vandamas · how to use me"),
        text(&[
                format!("### 🎮 Game night · <#{}>", c.game_channel_id).as_str(),
                "Every day at **17:00** (**14:00** on Saturdays and Sundays) a card asks *Are we playing today?* When all three say ✅ it moves on to **picking a game** (once everyone's voted, most votes wins), then **picking a time**: tap the earliest time you can start, and we start when the last of us is free (🐢 they get called out). Have to leave early? Tap **🏁 Leave by**. The bot only locks a time that gives everyone at least an hour together, and tells you who clashes if it doesn't. Then you get a Discord event and a ping at start time.",
                "• **🎮 Play today** starts today's poll now (the scheduled one then won't happen)",
                "• **📅 Plan a day** sets up a poll for any day this week. Still one poll per day, never duplicates.",
                "• **😴 Snooze** pauses the daily poll for 3 days, a week or a month (or wake it back up early). Play today and Plan a day still work while it sleeps.",
                "• **🚪 I'm out / Can't make it** cancels that night for everyone, even after the start: we play all together or not at all (and you get 🔥 roasted)",
                "• **🤔 Maybe** if you're not sure yet: once everyone's answered and nobody said no, the poll goes on hold for 2 h and you're asked again. One more maybe holds it 1 h more, then it's a final ✅ or ✖️ (a ✖️ always beats a maybe).",
                "• **⏳ Vote within 3 hours.** The card shows when voting closes (never in the middle of the night; days planned ahead get until noon on the day). There's a last call 30 min before. If anyone said no or didn't vote by then, the night's off and they get 🔥 roasted in the channel.",
                "• **🤫 Votes are secret** while they run: the card shows who has voted, never what. Tapping it gives you your own private copy with your picks highlighted. Once it's decided, everyone's picks are revealed.",
            ]
            .join("\n")),
        divider(),
        text(&[
                format!("### 🔊 Voice · <#{}>", c.lobby_channel_id).as_str(),
                "Hang out in the **Lobby**. When a game night starts, the bot opens a room for the game and moves everyone in the Lobby into it. Want to play right now? **🔊 Game room** does the same instantly. Rooms tidy themselves: 15 min after the last person leaves, the room moves to 🗄️ Recent games and the night's event ends; archived rooms are deleted after 3 days (rejoin one to bring it back).",
                "**🔊 Bot voice:** the bot pops into voice to say one thing and leaves: a jingle when a night starts, a word for latecomers, the Lobby question aloud, and a beep for whoever waits alone before a night. **🔇** on the HQ panel turns it off (or on) for everyone.",
                "**Running late?** Say so on the locked-in card (⏰ +5 min … +1 h): before the start, we wait for you, so the start moves for everyone and the others get pinged. Hop in the Lobby and you'll be pulled into the game. Not there 10 min after the start (or after your ETA)? You get one late slip to share your ETA (🏃), or bow out (😴), which calls the night off for everyone.",
            ]
            .join("\n")),
        divider(),
        text(&[
                "### 🗳️ Polls",
                "**🗳️ New poll** opens a form: a question plus answers. Everyone taps an answer (🤫 secret until everyone's voted, then revealed); most votes wins. In a hurry? **🔒 Close** it.",
            ]
            .join("\n")),
        divider(),
        text(&[
                "### 📊 Stats",
                "**📊 Stats** (or **/gamestats**) shows time together in voice, calls, games played and when we play, for this week, month, year or all time. Step back with ◀️, share it with 📣. A recap lands here every Monday, on the 1st of each month and on New Year's Day.",
            ]
            .join("\n")),
        divider(),
        text(&[
                "### 🔁 Splits",
                "Everyone picked something different? The picks are revealed and the vote stays open: talk it out and re-vote until two of you agree (same 3-hour clock). Polls work the same way.",
            ]
            .join("\n")),
        divider(),
        text(&[
                format!("### 😂 Memes · <#{}>", c.channel_id).as_str(),
                "A top r/ProgrammerHumor meme lands every day. Vote 🔥 😂 💀 🗑️ on it to build a voting streak. Weekly and monthly winners are crowned automatically.",
            ]
            .join("\n")),
        divider(),
        text("-# Commands, if you prefer typing: `/playtoday` · `/plan` · `/snooze` · `/room` · `/poll` · `/games` · `/gamestats` · `/meme` · `/top` · `/stats` · `/hall-of-fame` · `/help`"),
    ];
    out.extend(actions());
    out
}

const VOICE_KEY: &str = "bot_voice";

/// 🔇 Is the bot's voice on? (the toggle, or BOT_VOICE until someone has tapped it)
///
/// # Errors
///
/// A database error.
pub async fn voice_enabled(config: &AppConfig) -> laravel::Result<bool> {
    let v = crate::settings::get(VOICE_KEY).await?;
    let valid = v.as_ref().and_then(|v| {
        let on = v.get("on")?.as_bool()?;
        match v.get("by") {
            None | Some(Value::String(_)) => Some(on),
            Some(_) => None,
        }
    });
    Ok(valid.unwrap_or(config.bot_voice))
}

/// 🔇 Flips the bot's voice; gives the new state (`BotVoice.toggle`).
///
/// # Errors
///
/// A database error.
pub async fn toggle_voice(config: &AppConfig, by: &str) -> laravel::Result<bool> {
    let on = !voice_enabled(config).await?;
    crate::settings::put_db_now(VOICE_KEY, &json!({ "on": on, "by": by })).await?;
    tracing::info!("voice: turned {} by {by}", if on { "on" } else { "off" });
    Ok(on)
}

/// The hub.
pub struct Hub {
    pub config: AppConfig,
    pub games: Arc<Games>,
}

impl Hub {
    /// /help and the ❓ button: the guide, privately.
    #[must_use]
    pub fn help_message(&self) -> Value {
        json!({ "flags": IS_COMPONENTS_V2 | EPHEMERAL, "components": [{ "type": 17, "accent_color": 0x8e_44ad, "components": guide(&self.config) }] })
    }

    /// The pinned panel in the game-night channel (with the 🔇 Bot voice toggle).
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn hub_panel(&self) -> laravel::Result<Value> {
        let on = voice_enabled(&self.config).await?;
        let mut components = guide(&self.config);
        components.push(voice_toggle(on));
        Ok(json!({ "flags": IS_COMPONENTS_V2, "allowed_mentions": { "parse": [] }, "components": [{ "type": 17, "accent_color": 0x8e_44ad, "components": components }] }))
    }

    /// 🕹️ Games: the list, an add button (form) and a remove dropdown.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn games_manager(&self, notice: Option<&str>) -> laravel::Result<Value> {
        // the whole list here (dropdowns elsewhere show the top 25 by plays)
        let list = self.games.list(1000).await?;
        let title = match notice.filter(|n| !n.is_empty()) {
            Some(n) => format!("## 🕹️ Game list\n{n}"),
            None => "## 🕹️ Game list".to_owned(),
        };
        let lines = list
            .iter()
            .map(|g| {
                let played = if g.plays == 0 { String::new() } else { format!(" · played {}×", g.plays) };
                format!("{} **{}**{played}", g.emoji.as_deref().unwrap_or("🎮"), g.name)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut components = vec![
            text(&title),
            text(if lines.is_empty() { "*Empty. Add something!*" } else { &lines }),
            text("-# These are the choices in game-night polls, most played first. ➕ Suggest a game on a poll adds one too."),
            json!({ "type": 1, "components": [button(3, "➕", "Add a game", "games:add")] }),
        ];
        if !list.is_empty() {
            // a dropdown holds 25: least-played (and newest) first, as those are the likely removals
            let options: Vec<Value> = list
                .iter()
                .rev()
                .take(25)
                .map(|g| json!({ "label": g.name, "value": g.name, "emoji": { "name": g.emoji.as_deref().unwrap_or("🎮") } }))
                .collect();
            components.push(json!({ "type": 1, "components": [{ "type": 3, "custom_id": "games:remove", "placeholder": "🗑️ Remove a game…", "options": options }] }));
        }
        Ok(json!({ "flags": IS_COMPONENTS_V2 | EPHEMERAL, "components": [{ "type": 17, "accent_color": 0x57_f287, "components": components }] }))
    }
}

/// The ➕ Add a game form.
#[must_use]
pub fn add_game_modal() -> Value {
    json!({
        "custom_id": "games:add",
        "title": "Add a game",
        "components": [{ "type": 1, "components": [{ "type": 4, "custom_id": "value", "style": 1, "label": "Game name", "placeholder": "Lethal Company", "max_length": 60, "required": true }] }],
    })
}
