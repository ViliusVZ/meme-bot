//! Port of `interactions.ts`: WP3. Discord interactions: buttons, menus, forms and slash commands.
//! Each handler answers within Discord's 3 seconds; anything slow (posting, animating, pinging)
//! continues in the background.
//!
//! What was tapped is found as `tapOf` found it (the order the handlers always checked them in),
//! and answered by the handler registered for it: a `custom_id` kind ("v", "gn", "poll", …) with
//! [`Interactions::on_tap`], a slash command with [`Interactions::on_command`], and the HQ panel's
//! buttons of other packages ("hub:play", "hub:plan", "hub:room", "hub:stats") with `on_tap` too.
//! Each package adds its handlers in app.rs, one line each. A tap nobody handles is from an older
//! version of the bot; a command nobody handles is unknown.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::Instrument as _;

use crate::alerts::{Alerts, Problem};
use crate::background::Background;
use crate::clock::{Clock, iso};
use crate::config::{AppConfig, js_number, players};
use crate::discord::{DiscordApi, EPHEMERAL, IS_COMPONENTS_V2, avatar_url, response as R};
use crate::hub::{Hub, add_game_modal, toggle_voice};
use crate::jokes::Jokes;
use crate::memes::{Memes, Tally, VoteResult, Voters, meme_from, utc_day_at, vote_index};
use crate::panels::{Mine, Panels};
use crate::polls::{Polls, poll_modal};
use crate::snooze::Snoozes;
use crate::ui::{self, js_slice};

// ---------------------------------------------------------------- the parts of an interaction the bot reads

#[derive(Clone, Debug, Deserialize)]
pub struct User {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Field {
    #[serde(default)]
    pub custom_id: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
}

/// A form's rows: each holds its text input as `components[0]` (or `component` in newer payloads).
#[derive(Clone, Debug, Deserialize)]
pub struct Row {
    #[serde(default)]
    pub components: Option<Vec<Field>>,
    #[serde(default)]
    pub component: Option<Field>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Member {
    pub user: User,
}

#[derive(Clone, Debug, Deserialize)]
pub struct MessageRef {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub flags: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OptionValue {
    #[serde(default)]
    pub value: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Nick {
    #[serde(default)]
    pub nick: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Resolved {
    #[serde(default)]
    pub users: Option<HashMap<String, User>>,
    #[serde(default)]
    pub members: Option<HashMap<String, Nick>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Data {
    #[serde(default)]
    pub custom_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub values: Option<Vec<String>>,
    #[serde(default)]
    pub components: Option<Vec<Row>>,
    #[serde(default)]
    pub options: Option<Vec<OptionValue>>,
    #[serde(default)]
    pub resolved: Option<Resolved>,
}

/// An interaction, as far as the bot reads it.
#[derive(Clone, Debug, Deserialize)]
pub struct Interaction {
    #[serde(rename = "type")]
    pub kind: f64,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub channel_id: Option<String>,
    #[serde(default)]
    pub member: Option<Member>,
    #[serde(default)]
    pub user: Option<User>,
    #[serde(default)]
    pub message: Option<MessageRef>,
    #[serde(default)]
    pub data: Option<Data>,
}

/// The interaction's body didn't hold what a Discord interaction holds.
fn malformed(detail: &str) -> Problem {
    Problem::text(format!("InteractionMalformed: {detail}"))
}

// ---------------------------------------------------------------- what was tapped

/// What an interaction asks for: a registered tap kind, a command, or a tap from an older version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Tap(&'static str),
    Command(Option<String>),
    Older,
}

/// `tapOf`: a `custom_id` (and the kind of interaction) as what it asks for. The order is the
/// order the handlers always checked them in; anything that matches none is from an older version
/// of the bot.
#[must_use]
pub fn route_of(i: &Interaction) -> Route {
    let cid = i.data.as_ref().and_then(|d| d.custom_id.as_deref()).unwrap_or_default();
    let button = i.kind == 3.0;
    let form = i.kind == 5.0;
    if button && cid.starts_with("v:") {
        return Route::Tap("v");
    }
    // 🌅 the morning joke's votes: joke:<id>:<vote>
    if button && cid.starts_with("joke:") {
        let parts: Vec<&str> = cid.split(':').collect();
        let id = parts.get(1).copied().unwrap_or("undefined");
        let kind = parts.get(2).copied();
        if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && kind.and_then(vote_index).is_some() {
            return Route::Tap("joke");
        }
    }
    // game night: buttons/selects (type 3) and the suggest/custom-time modals (type 5)
    if (button || form) && cid.starts_with("gn:") {
        return Route::Tap("gn");
    }
    for (prefix, key) in [("hub:", "hub"), ("snz:", "snz"), ("st:", "st"), ("late:", "late"), ("lob:", "lob")] {
        if button && cid.starts_with(prefix) {
            return Route::Tap(key);
        }
    }
    if cid == "room:other" && button {
        return Route::Tap("room:form");
    }
    if (cid == "room:open" && button) || (cid == "room:other" && form) {
        return Route::Tap("room");
    }
    if button && cid.starts_with("plan:") {
        return Route::Tap("plan");
    }
    if cid.starts_with("games:") {
        return Route::Tap("games");
    }
    if cid.starts_with("tb:") && button {
        return Route::Tap("tb");
    }
    if cid == "poll:new" && form {
        return Route::Tap("poll:new");
    }
    if cid.starts_with("poll:") && button {
        return Route::Tap("poll");
    }
    if i.kind == 2.0 {
        return Route::Command(i.data.as_ref().and_then(|d| d.name.clone()));
    }
    Route::Older
}

/// One verified interaction, with who sent it.
pub struct Tap {
    pub i: Interaction,
    /// The `custom_id` ("" for none), and its `:`-separated parts (as JS `split(":")`).
    pub cid: String,
    pub parts: Vec<String>,
    pub user: User,
    /// The display name (`global_name ?? username`).
    pub name: String,
    pub token: String,
    pub is_player: bool,
}

impl Tap {
    /// The `n`th part of the `custom_id` (JS: `undefined` past the end).
    #[must_use]
    pub fn part(&self, n: usize) -> Option<&str> {
        self.parts.get(n).map(String::as_str)
    }

    /// The `custom_id` after its first `skip` characters (`cid.slice(skip)`).
    #[must_use]
    pub fn after(&self, skip: usize) -> &str {
        self.cid.get(skip..).unwrap_or_default()
    }

    /// A button (type 3), a form (type 5), a command (type 2).
    #[must_use]
    pub fn is_button(&self) -> bool {
        self.i.kind == 3.0
    }

    #[must_use]
    pub fn is_form(&self) -> bool {
        self.i.kind == 5.0
    }

    /// The click came from someone's private copy of a card (an ephemeral message), not the card.
    #[must_use]
    pub fn from_private_copy(&self) -> bool {
        let flags = self.i.message.as_ref().and_then(|m| m.flags).unwrap_or(0.0);
        (flags as i64 as u64) & EPHEMERAL != 0
    }

    /// The message tapped (`i.message?.id`).
    #[must_use]
    pub fn message_id(&self) -> Option<&str> {
        self.i.message.as_ref().and_then(|m| m.id.as_deref())
    }

    /// A form's field by its `custom_id` ("" when it's not there).
    #[must_use]
    pub fn modal_value(&self, field: &str) -> String {
        self.i
            .data
            .as_ref()
            .and_then(|d| d.components.as_ref())
            .into_iter()
            .flatten()
            .map(|r| r.components.as_ref().and_then(|c| c.first()).or(r.component.as_ref()))
            .find(|c| c.and_then(|c| c.custom_id.as_deref()) == Some(field))
            .flatten()
            .and_then(|c| c.value.clone())
            .unwrap_or_default()
    }

    /// The form's first field (`components[0].components[0] ?? components[0].component`).
    #[must_use]
    pub fn first_field(&self) -> Option<&Field> {
        let row = self.i.data.as_ref()?.components.as_ref()?.first()?;
        row.components.as_ref().and_then(|c| c.first()).or(row.component.as_ref())
    }

    /// A select's first value.
    #[must_use]
    pub fn value(&self) -> Option<&str> {
        self.i.data.as_ref()?.values.as_ref()?.first().map(String::as_str)
    }

    /// A command's first option's value.
    #[must_use]
    pub fn option(&self) -> Option<&Value> {
        self.i.data.as_ref()?.options.as_ref()?.first()?.value.as_ref()
    }
}

// ---------------------------------------------------------------- answers

pub type Answer = Result<Value, Problem>;
pub type Handler = Arc<dyn Fn(Arc<Interactions>, Arc<Tap>) -> BoxFuture<'static, Answer> + Send + Sync>;
pub type Changed = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// A message answer.
#[must_use]
pub fn message(data: Value) -> Value {
    json!({ "type": R::MESSAGE, "data": data })
}

/// "Update the message" with this.
#[must_use]
pub fn update(data: Value) -> Value {
    json!({ "type": R::UPDATE_MESSAGE, "data": data })
}

/// A form.
#[must_use]
pub fn modal(data: Value) -> Value {
    json!({ "type": R::MODAL, "data": data })
}

/// A private answer.
#[must_use]
pub fn ephemeral(content: &str) -> Value {
    json!({ "type": R::MESSAGE, "data": { "content": content, "flags": EPHEMERAL } })
}

pub const TRIO_ONLY: &str = "This one's for the trio 😅";
pub const OLDER: &str = "That button is from an older version of me. Try **/help** 🤖";
pub const APOLOGY: &str = "Something went wrong on my end 🤕 Try again in a moment.";

/// The interactions.
pub struct Interactions {
    pub config: AppConfig,
    pub discord: Arc<dyn DiscordApi>,
    pub background: Arc<Background>,
    pub alerts: Arc<Alerts>,
    pub clock: Clock,
    pub memes: Arc<Memes>,
    pub jokes: Arc<Jokes>,
    pub hub: Arc<Hub>,
    pub panels: Arc<Panels>,
    pub polls: Arc<Polls>,
    pub snoozes: Arc<Snoozes>,
    taps: RwLock<HashMap<String, Handler>>,
    commands: RwLock<HashMap<String, Handler>>,
    games_changed: RwLock<Vec<Changed>>,
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn boxed<F, Fut>(f: F) -> Handler
where
    F: Fn(Arc<Interactions>, Arc<Tap>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Answer> + Send + 'static,
{
    Arc::new(move |ix, tap| Box::pin(f(ix, tap)))
}

/// What a select or a form gave (`String(x)` as JS shows a missing one).
fn shown(v: Option<&str>) -> String {
    v.map_or_else(|| "undefined".to_owned(), str::to_owned)
}

impl Interactions {
    /// The interactions, with this package's handlers registered.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        config: AppConfig,
        discord: Arc<dyn DiscordApi>,
        background: Arc<Background>,
        alerts: Arc<Alerts>,
        clock: Clock,
        memes: Arc<Memes>,
        jokes: Arc<Jokes>,
        hub: Arc<Hub>,
        panels: Arc<Panels>,
        polls: Arc<Polls>,
        snoozes: Arc<Snoozes>,
    ) -> Self {
        let ix = Self {
            config,
            discord,
            background,
            alerts,
            clock,
            memes,
            jokes,
            hub,
            panels,
            polls,
            snoozes,
            taps: RwLock::new(HashMap::new()),
            commands: RwLock::new(HashMap::new()),
            games_changed: RwLock::new(Vec::new()),
        };
        ix.on_tap("v", vote);
        ix.on_tap("joke", joke_vote);
        ix.on_tap("hub", hub_tap);
        ix.on_tap("snz", snooze_tap);
        ix.on_tap("games", games_tap);
        // ⚔️ old tiebreaker buttons (retired: a split is a re-vote now)
        ix.on_tap("tb", async |_, _| Ok(ephemeral("Tiebreakers are retired 🔁 A split means a re-vote now: pick again on the card.")));
        ix.on_tap("poll:new", poll_new);
        ix.on_tap("poll", poll_tap);
        ix.on_command("meme", meme_command);
        ix.on_command("top", top_command);
        ix.on_command("hall-of-fame", async |ix, _| {
            let rows = ix.memes.leaderboard(None, None, 10).await?;
            Ok(message(ui::leaderboard_message("## 👑 Hall of Fame\n-# The 10 greatest memes ever voted on here", &rows, &ix.config.guild_id, &[], 0xe9_1e63)))
        });
        ix.on_command("stats", stats_command);
        ix.on_command("snooze", async |ix, tap| {
            if !tap.is_player {
                return Ok(ephemeral(TRIO_ONLY));
            }
            Ok(message(ix.snoozes.panel(None).await?))
        });
        ix.on_command("poll", async |_, tap| Ok(if tap.is_player { modal(poll_modal()) } else { ephemeral(TRIO_ONLY) }));
        ix.on_command("games", async |ix, tap| {
            if !tap.is_player {
                return Ok(ephemeral(TRIO_ONLY));
            }
            Ok(message(ix.hub.games_manager(None).await?))
        });
        ix.on_command("help", async |ix, _| Ok(message(ix.hub.help_message())));
        ix
    }

    /// Answer taps of this kind (a `custom_id` kind from [`route_of`], or "hub:<button>").
    pub fn on_tap<F, Fut>(&self, key: &str, f: F)
    where
        F: Fn(Arc<Self>, Arc<Tap>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Answer> + Send + 'static,
    {
        write(&self.taps).insert(key.to_owned(), boxed(f));
    }

    /// Answer this slash command.
    pub fn on_command<F, Fut>(&self, name: &str, f: F)
    where
        F: Fn(Arc<Self>, Arc<Tap>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Answer> + Send + 'static,
    {
        write(&self.commands).insert(name.to_owned(), boxed(f));
    }

    /// Run after the game list changes (game night's `refreshOpen`: the open cards' dropdowns).
    pub fn on_games_changed<F, Fut>(&self, f: F)
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        write(&self.games_changed).push(Arc::new(move || Box::pin(f())));
    }

    fn handler(&self, key: &str) -> Option<Handler> {
        read(&self.taps).get(key).cloned()
    }

    /// One interaction (already verified), answered within Discord's 3 seconds.
    ///
    /// # Errors
    ///
    /// The body isn't an interaction, or a handler failed (the route apologises).
    pub async fn handle(self: &Arc<Self>, raw: &Value) -> Answer {
        // one trace a tap, saying what was tapped and by whom (architecture §14)
        let span = tracing::info_span!("Interactions.handle", tapped = tracing::field::Empty, by = tracing::field::Empty);
        self.handle_in(raw).instrument(span).await
    }

    async fn handle_in(self: &Arc<Self>, raw: &Value) -> Answer {
        let i: Interaction = serde_json::from_value(raw.clone()).map_err(|e| malformed(&js_slice(&e.to_string(), 300)))?;
        if i.kind == 1.0 {
            return Ok(json!({ "type": R::PONG }));
        }
        let user = i
            .member
            .as_ref()
            .map(|m| m.user.clone())
            .or_else(|| i.user.clone())
            .ok_or_else(|| Problem::text("TypeError: Cannot read properties of undefined (reading 'username')"))?;
        let cid = i.data.as_ref().and_then(|d| d.custom_id.clone()).unwrap_or_default();
        let tapped = match i.data.as_ref() {
            Some(d) if d.custom_id.is_some() => cid.clone(),
            Some(d) if d.name.as_deref().is_some_and(|n| !n.is_empty()) => format!("/{}", d.name.as_deref().unwrap_or_default()),
            _ => format!("type {}", i.kind),
        };
        tracing::Span::current().record("tapped", tapped.as_str()).record("by", user.username.as_str());
        let tap = Arc::new(Tap {
            parts: cid.split(':').map(str::to_owned).collect(),
            cid,
            name: user.global_name.clone().unwrap_or_else(|| user.username.clone()),
            token: i.token.clone().unwrap_or_default(),
            is_player: players(&self.config).contains(&user.id),
            user,
            i,
        });
        match route_of(&tap.i) {
            Route::Tap(key) => match self.handler(key) {
                Some(h) => h(self.clone(), tap).await,
                None => Ok(ephemeral(OLDER)),
            },
            Route::Command(name) => {
                let h = name.as_deref().and_then(|n| read(&self.commands).get(n).cloned());
                match h {
                    Some(h) => h(self.clone(), tap).await,
                    None => Ok(ephemeral("Unknown command 🤔")),
                }
            }
            Route::Older => Ok(ephemeral(OLDER)),
        }
    }

    // ---------------------------------------------------------------- helpers for the handlers

    /// Run in the background (the tap's answer doesn't wait); a failure is reported under `label`.
    pub fn later<F, E>(&self, label: Option<&str>, work: F)
    where
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<Problem> + Send + 'static,
    {
        self.background.run(label.unwrap_or("background work"), work);
    }

    /// A follow-up message to a tap.
    pub fn followup(self: &Arc<Self>, token: &str, body: Value) {
        let ix = self.clone();
        let token = token.to_owned();
        self.later(None, async move {
            ix.discord.followup(&token, body).await;
            Ok::<_, Problem>(())
        });
    }

    /// The tap's answer, replaced (in the background).
    pub async fn edit_original(&self, token: &str, body: Value) {
        self.discord.edit_original(token, body).await;
    }

    /// The tap's answer becomes a short note.
    pub async fn note(&self, token: &str, content: &str) {
        self.edit_original(token, json!({ "flags": IS_COMPONENTS_V2, "components": [{ "type": 17, "accent_color": 0x58_65f2, "components": [{ "type": 10, "content": content }] }] }))
            .await;
    }

    /// A link to a game-night card (or the channel, when it has no message).
    #[must_use]
    pub fn card_link(&self, message_id: Option<&str>) -> String {
        match message_id {
            Some(id) if !id.is_empty() => format!("https://discord.com/channels/{}/{}/{id}", self.config.guild_id, self.config.game_channel_id),
            _ => format!("<#{}>", self.config.game_channel_id),
        }
    }

    /// The message an interaction's reply became (Discord may not have it yet): its id and channel.
    ///
    /// # Errors
    ///
    /// Discord didn't give it.
    pub async fn original(&self, token: &str) -> Result<(String, Option<String>), Problem> {
        let r = self.discord.original_message(token).await;
        let status = r.as_ref().map_or_else(|| "undefined".to_owned(), |r| r.status.to_string());
        let Some(r) = r.filter(|r| r.ok) else {
            return Err(malformed(&format!("@original -> {status}")));
        };
        let v: Value = serde_json::from_str(&r.text).map_err(|e| malformed(&e.to_string()))?;
        let id = v.get("id").and_then(Value::as_str).ok_or_else(|| malformed("id"))?.to_owned();
        let channel = match v.get("channel_id") {
            None => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(malformed("channel_id")),
        };
        Ok((id, channel))
    }

    /// The game list changed: the open cards follow (in the background, failures ignored).
    pub fn games_changed(&self) {
        let all: Vec<Changed> = read(&self.games_changed).clone();
        self.later(None, async move {
            for f in all {
                f().await;
            }
            Ok::<_, Problem>(())
        });
    }
}

// ---------------------------------------------------------------- this package's handlers

/// 😂 a meme vote: v:<meme>:<vote>
async fn vote(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    let meme_id = shown(tap.part(1));
    let Some(meme) = ix.memes.get(&meme_id).await? else {
        return Ok(ephemeral("That meme has left the building 🫥"));
    };
    let result = ix.memes.cast_vote(&meme_id, &tap.user.id, &shown(tap.part(2))).await?;
    let streak = if result == VoteResult::New && meme.post_kind.as_deref() == Some("daily") { ix.memes.bump_streak(&tap.user.id, &tap.name).await? } else { None };
    if let Some(streak) = streak.filter(|s| *s != 0) {
        ix.followup(&tap.token, json!({ "content": ui::streak_note(streak), "flags": EPHEMERAL }));
    }
    let tally = ix.memes.tally(&meme_id).await?;
    let voters = ix.memes.voters(&meme_id).await?;
    Ok(update(ui::meme_message(&meme, &tally, &ix.config.subreddit, &voters)))
}

/// 🌅 the morning joke's votes: joke:<id>:<vote>
async fn joke_vote(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    let id = js_number(tap.part(1).unwrap_or_default());
    let id = id as i64;
    let Some(joke) = ix.jokes.get(id).await? else {
        return Ok(ephemeral("That joke has left the building 🫥"));
    };
    ix.jokes.cast_vote(id, &tap.user.id, tap.part(2).unwrap_or_default()).await?;
    let (tally, by) = ix.jokes.votes(id).await?;
    Ok(update(ui::joke_message(&joke, &tally, &by)))
}

/// The HQ panel's and /help's buttons: hub:<what>
async fn hub_tap(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    let what = tap.after(4).to_owned();
    if what == "help" {
        return Ok(message(ix.hub.help_message()));
    }
    // another package's button (📊 stats for anyone; 🎮 play, 📅 plan, 🔊 room for the trio)
    let theirs = ix.handler(&format!("hub:{what}"));
    if what == "stats" {
        return match theirs {
            Some(h) => h(ix.clone(), tap).await,
            None => Ok(ephemeral(OLDER)),
        };
    }
    if !tap.is_player {
        return Ok(ephemeral(TRIO_ONLY));
    }
    match what.as_str() {
        "poll" => Ok(modal(poll_modal())),
        "games" => Ok(message(ix.hub.games_manager(None).await?)),
        "snooze" => Ok(message(ix.snoozes.panel(None).await?)),
        // 🔇 the bot's voice, from the HQ panel: flip it, and the panel shows the new state
        "voice" => {
            toggle_voice(&ix.config, &tap.user.id).await?;
            Ok(update(ix.hub.hub_panel().await?))
        }
        _ => match theirs {
            Some(h) => h(ix.clone(), tap).await,
            None => Ok(ephemeral(OLDER)),
        },
    }
}

/// 😴 snooze panel: snz:<3d|week|month|wake>
async fn snooze_tap(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    if !tap.is_player {
        return Ok(ephemeral(TRIO_ONLY));
    }
    let what = tap.after(4);
    let notice = match what {
        "wake" => ix.snoozes.wake(&tap.user.id).await?,
        "3d" | "week" | "month" => ix.snoozes.snooze(&tap.user.id, what).await?,
        _ => "🤷".to_owned(),
    };
    Ok(update(ix.snoozes.panel(Some(&notice)).await?))
}

/// 🕹️ games manager: games:add (button → form), games:remove (dropdown)
async fn games_tap(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    if !tap.is_player {
        return Ok(ephemeral(TRIO_ONLY));
    }
    let what = tap.after(6);
    if what == "add" && tap.is_button() {
        return Ok(modal(add_game_modal()));
    }
    if what == "add" && tap.is_form() {
        let added = ix.hub.games.add(&tap.modal_value("value"), &tap.user.id).await?;
        ix.games_changed();
        let notice = added.map_or_else(|| "Give the game a name 🙃".to_owned(), |a| format!("➕ Added **{a}**"));
        return Ok(update(ix.hub.games_manager(Some(&notice)).await?));
    }
    if what == "remove" && tap.is_button() {
        let gone = tap.value().unwrap_or_default().to_owned();
        ix.hub.games.remove(&gone).await?;
        ix.games_changed();
        return Ok(update(ix.hub.games_manager(Some(&format!("🗑️ Removed **{gone}**"))).await?));
    }
    Ok(ephemeral(OLDER))
}

/// 🗳️ poll:new (the form)
async fn poll_new(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    let id = ix.polls.create(&tap.user.id, &tap.modal_value("question"), &tap.modal_value("options")).await?;
    let (ix2, token) = (ix.clone(), tap.token.clone());
    ix.later(None, async move {
        match ix2.original(&token).await {
            Ok((message_id, channel)) => {
                if let Err(e) = ix2.polls.set_message(id, channel.as_deref(), &message_id).await {
                    tracing::info!("poll @original {}", Problem::from(e).detail());
                }
            }
            Err(e) => tracing::info!("poll @original {}", e.detail()),
        }
        Ok::<_, Problem>(())
    });
    Ok(message(ix.polls.render(id, None, None).await?))
}

/// A poll's id as `Number(id)` reads it (one that isn't a whole number can't be a poll's).
fn poll_id(raw: &str) -> Result<i64, Problem> {
    let n = js_number(raw);
    if n.fract() == 0.0 && n.abs() < 9e15 {
        Ok(n as i64)
    } else {
        Err(Problem::text(format!("DbError: invalid input syntax for type integer: \"{}\"", if n.is_nan() { "NaN" } else { raw })))
    }
}

/// 🗳️ poll:<id>:<choice|close>
async fn poll_tap(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    // trio-only: polls decide things for the three of us
    if !tap.is_player {
        return Ok(ephemeral(TRIO_ONLY));
    }
    let raw_id = shown(tap.part(1));
    let id = poll_id(&raw_id)?;
    let r = ix.polls.act(id, &tap.user.id, &shown(tap.part(2))).await?;
    let own = tap.from_private_copy();
    let panel = if own { tap.message_id().map(str::to_owned) } else { None };
    let track = {
        let (ix, tap, panel, card) = (ix.clone(), tap.clone(), panel.clone(), format!("poll:{raw_id}"));
        move || {
            let ix2 = ix.clone();
            ix.later(Some("panel"), async move { ix2.panels.track(&card, &tap.user.id, &tap.token, panel.as_deref()).await });
        }
    };
    if !r.update && own && tap.is_player {
        track();
        let notice = format!("⚠️ {}", r.notice.as_deref().unwrap_or("🤷"));
        return Ok(update(ix.polls.render(id, Some(&tap.user.id), Some(&notice)).await?));
    }
    if !r.update {
        return Ok(ephemeral(r.notice.as_deref().unwrap_or("🤷")));
    }
    // like game-night cards: the poll follows along, the voter gets a private copy with their answer
    // (once it's decided there's nothing left to pick, so the poll itself just updates)
    if !own && ix.polls.is_closed(id).await? {
        if let Some(n) = &r.notice {
            ix.followup(&tap.token, json!({ "content": n, "flags": EPHEMERAL }));
        }
        let polls = ix.polls.clone();
        ix.later(Some("panels"), async move { polls.sync_panels(id, None).await });
        return Ok(update(ix.polls.render(id, None, None).await?));
    }
    // every other private copy follows too (each player's, for 15 min after their last tap)
    let polls = ix.polls.clone();
    let mine = panel.map(|message_id| Mine { message_id, notice: r.notice.clone() });
    ix.later(Some("poll refresh"), async move { polls.refresh(id, mine).await });
    track();
    let mine = ix.polls.render(id, Some(&tap.user.id), r.notice.as_deref()).await?;
    Ok(if own { update(mine) } else { message(mine) })
}

/// /meme: an unposted meme from 2-7 days ago, so /meme never steals an upcoming daily.
async fn meme_command(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    let now = ix.clock.now_ms();
    // claim → reply → its message id: the claim stands once the reply is on its way (it runs to
    // the end even when the request is dropped)
    crate::config::spawn(async move {
        let (from, to) = (utc_day_at(now, -7), utc_day_at(now, -1));
        let row = laravel::db::query!("SELECT * FROM memes WHERE post_kind IS NULL AND published >= {from} AND published < {to} ORDER BY random() LIMIT 1").select_one().await?;
        let pick = match row {
            Some(row) => Some(meme_from(&row)?),
            None => None,
        };
        let Some(mut meme) = pick else {
            return Ok(ephemeral("The meme well is dry 🏜️ The pool refills every few hours, so try again later."));
        };
        if !ix.memes.claim(&meme.id, "request", None, Some(&tap.user.id)).await {
            return Ok(ephemeral("The meme well is dry 🏜️ The pool refills every few hours, so try again later."));
        }
        meme.post_kind = Some("request".into());
        meme.requested_by = Some(tap.user.id.clone());
        let (ix2, token, id) = (ix.clone(), tap.token.clone(), meme.id.clone());
        // the lookup and its record run to the end even when shutdown's drain cuts the background
        // work off (Node: Effect.uninterruptible), or the claimed meme would never get its message id
        ix.later(None, crate::voice::uninterruptible(async move {
            match ix2.original(&token).await {
                Ok((message_id, channel)) => {
                    if let Err(e) = ix2.memes.set_message(&id, channel.as_deref(), &message_id).await {
                        tracing::info!("no @original {}", Problem::from(e).detail());
                    }
                }
                Err(e) => tracing::info!("no @original {}", e.detail()),
            }
            Ok::<_, Problem>(())
        }));
        let empty: Voters = Default::default();
        Ok(message(ui::meme_message(&meme, &Tally::default(), &ix.config.subreddit, &empty)))
    })
    .await
    .map_err(|e| Problem::error(crate::jobs::panic_text(e)))?
}

/// /top [period]
async fn top_command(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    let period = match tap.option() {
        Some(Value::String(s)) => s.clone(),
        _ => "week".to_owned(),
    };
    let days = match period.as_str() {
        "month" => 30,
        "all" => 0,
        _ => 7,
    };
    let since = (days != 0).then(|| iso(ix.clock.now_ms() - days * 86_400_000));
    let label = match period.as_str() {
        "week" => "this week",
        "month" => "this month",
        "all" => "of all time",
        _ => "undefined",
    };
    let rows = ix.memes.leaderboard(since.as_deref(), None, 5).await?;
    Ok(message(ui::leaderboard_message(&format!("## 🏆 Top memes {label}"), &rows, &ix.config.guild_id, &[], ui::GOLD)))
}

/// /stats [user]
async fn stats_command(ix: Arc<Interactions>, tap: Arc<Tap>) -> Answer {
    let target_id = match tap.option() {
        Some(Value::String(s)) => s.clone(),
        _ => tap.user.id.clone(),
    };
    let resolved = tap.i.data.as_ref().and_then(|d| d.resolved.clone()).unwrap_or_default();
    let target = resolved.users.as_ref().and_then(|u| u.get(&target_id)).cloned().unwrap_or_else(|| tap.user.clone());
    let nick = resolved.members.as_ref().and_then(|m| m.get(&target_id)).and_then(|m| m.nick.clone());
    let s = ix.memes.user_stats(&target_id).await?;
    let name = nick.or_else(|| target.global_name.clone()).unwrap_or_else(|| target.username.clone());
    let streak = ix.memes.live_streak(s.user.as_ref().map(|u| (u.streak, u.last_vote_day.as_deref())));
    let view = ui::StatsView { kinds: &s.kinds, agree: s.agree, streak, best: s.user.as_ref().map_or(0, |u| u.best_streak), summoned: s.summoned };
    Ok(message(ui::stats_message(&name, &avatar_url(&target.id, target.avatar.as_deref()), &view)))
}

// ---------------------------------------------------------------- WP4's taps

/// `String(x).replace(/\s+/g, " ").trim()`.
fn squeezed(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Interactions {
    /// WP4's taps and commands (📊 stats, 🔊 game rooms): WP4 landed before this registry did, so
    /// WP3 registered them, as interactions.ts handled them.
    #[must_use]
    pub fn with_wp4(self) -> Self {
        use crate::activity::Activity;
        use crate::voice::{OpenOptions, Voice, other_room_modal, room_line};

        async fn stats(kind: &str, offset: i64, shared_by: Option<&str>) -> laravel::Result<Value> {
            laravel::resolve::<Activity>().await?.stats_panel(kind, offset, shared_by).await
        }
        async fn room_picker() -> laravel::Result<Value> {
            laravel::resolve::<Voice>().await?.room_picker().await
        }
        // 📊 stats panel: st:<week|month|year|all>:<offset>[:share|:prev|:next]; panels posted before
        // 5 Dec have ◀️/▶️ as st:<kind>:<offset> (no fourth part), and those still work
        self.on_tap("st", async |_, tap| {
            let kind = tap.part(1).filter(|k| ["week", "month", "year", "all"].contains(k)).unwrap_or("week");
            let n = js_number(tap.part(2).unwrap_or("undefined"));
            let offset = if n.is_nan() { 0.0 } else { n.clamp(-520.0, 0.0) } as i64;
            Ok(match tap.part(3) {
                Some("share") => message(stats(kind, offset, Some(&tap.user.id)).await?),
                _ => update(stats(kind, offset, None).await?),
            })
        });
        self.on_tap("hub:stats", async |_, _| Ok(message(stats("week", 0, None).await?)));
        self.on_command("gamestats", async |_, _| Ok(message(stats("week", 0, None).await?)));
        // 🔊 game rooms: room:open (game dropdown), room:other (button → form → submit)
        self.on_tap("room:form", async |_, _| Ok(modal(other_room_modal())));
        self.on_tap("room", async |ix, tap| {
            if !tap.is_player {
                return Ok(ephemeral(TRIO_ONLY));
            }
            let game = squeezed(&if tap.is_form() { tap.modal_value("value") } else { tap.value().unwrap_or_default().to_owned() });
            if game.is_empty() {
                return Ok(ephemeral("Give the room a name 🙃"));
            }
            // creating + moving takes a few API calls, so acknowledge first and fill the picker in after
            let (ix2, token, by) = (ix.clone(), tap.token.clone(), tap.user.id.clone());
            ix.later(None, async move {
                let opened = async {
                    let emoji = ix2.hub.games.list(25).await?.into_iter().find(|g| g.name.to_lowercase() == game.to_lowercase()).and_then(|g| g.emoji);
                    let voice = laravel::resolve::<Voice>().await?;
                    let r = voice.open_room(&game, emoji.as_deref(), OpenOptions { day: None, by: Some(by), moved: false }).await.map_err(Problem::from)?;
                    Ok::<_, Problem>(room_line(&ix2.config.lobby_channel_id, &r))
                }
                .await;
                let content = opened.unwrap_or_else(|e| {
                    ix2.alerts.failed("opening a game room", &e, &[]);
                    "😵 Couldn't open the room just now. Try again in a moment.".to_owned()
                });
                ix2.note(&token, &content).await;
                Ok::<_, Problem>(())
            });
            Ok(json!({ "type": R::DEFERRED_UPDATE }))
        });
        self.on_tap("hub:room", async |_, _| Ok(message(room_picker().await?)));
        self.on_command("room", async |_, tap| Ok(if tap.is_player { message(room_picker().await?) } else { ephemeral(TRIO_ONLY) }));
        self
    }
}

// ---------------------------------------------------------------- wiring (app.rs calls these)

/// WP3's services.
pub fn services(app: &mut laravel::container::Registrar) {
    use crate::localtime::LocalTime;
    use crate::memes::{MemePosts, PoolRefill};
    use crate::memeshame::MemeShame;
    use crate::roasts::Roasts;
    use crate::routes::admin::AdminActions;
    use crate::routes::interactions::PublicKey;
    use laravel::container::Container;

    async fn config(app: &Container) -> laravel::Result<AppConfig> {
        Ok((*app.resolve::<AppConfig>().await?).clone())
    }
    async fn clock(app: &Container) -> laravel::Result<Clock> {
        Ok((*app.resolve::<Clock>().await?).clone())
    }

    app.singleton(async |app| Ok(Memes::new(clock(&app).await?)));
    // the pool and its refill (reddit.rs): the refill stores what it finds here, and the daily
    // post waits while it runs
    app.singleton_as(async |app| Ok(app.resolve::<Memes>().await? as Arc<dyn crate::reddit::MemePool>));
    app.singleton_as(async |app| Ok(app.resolve::<crate::reddit::Reddit>().await? as Arc<dyn PoolRefill>));
    app.singleton(async |app| {
        Ok(MemePosts {
            memes: app.resolve::<Memes>().await?,
            config: config(&app).await?,
            discord: app.resolve::<dyn DiscordApi>().await?,
            alerts: app.resolve::<Alerts>().await?,
            refill: app.resolve::<dyn PoolRefill>().await?,
            clock: clock(&app).await?,
        })
    });
    app.singleton(async |app| Ok(Roasts::new((*app.resolve::<crate::rng::Rng>().await?).clone())));
    app.singleton(async |app| {
        Ok(MemeShame {
            config: config(&app).await?,
            discord: app.resolve::<dyn DiscordApi>().await?,
            memes: app.resolve::<Memes>().await?,
            roasts: app.resolve::<Roasts>().await?,
            time: (*app.resolve::<LocalTime>().await?).clone(),
            clock: clock(&app).await?,
        })
    });
    app.singleton(async |app| Ok(Jokes::new(config(&app).await?, app.resolve::<dyn DiscordApi>().await?, clock(&app).await?)));
    app.singleton(async |app| Ok(Panels::new(app.resolve::<dyn DiscordApi>().await?, clock(&app).await?)));
    app.singleton(async |app| Ok(Polls::new(config(&app).await?, app.resolve::<dyn DiscordApi>().await?, app.resolve::<Panels>().await?, clock(&app).await?)));
    app.singleton(async |app| {
        Ok(Snoozes {
            config: config(&app).await?,
            time: (*app.resolve::<LocalTime>().await?).clone(),
            discord: app.resolve::<dyn DiscordApi>().await?,
            alerts: app.resolve::<Alerts>().await?,
            clock: clock(&app).await?,
        })
    });
    app.singleton(async |app| Ok(Hub { config: config(&app).await?, games: app.resolve::<crate::games::Games>().await? }));
    app.singleton(async |app| {
        Ok(Interactions::new(
            config(&app).await?,
            app.resolve::<dyn DiscordApi>().await?,
            app.resolve::<Background>().await?,
            app.resolve::<Alerts>().await?,
            clock(&app).await?,
            app.resolve::<Memes>().await?,
            app.resolve::<Jokes>().await?,
            app.resolve::<Hub>().await?,
            app.resolve::<Panels>().await?,
            app.resolve::<Polls>().await?,
            app.resolve::<Snoozes>().await?,
        )
        .with_wp4()
        .with_wp5()
        .with_wp6())
    });
    app.singleton(async |_| {
        let actions = AdminActions::default();
        actions.wp3();
        crate::voice::admin_actions(&actions); // WP4: stats, watch, room, rooms
        crate::gamenight::admin::admin_actions(&actions); // WP5: start, plan, reset, copy, precise, late, vote
        crate::spontaneous::admin_actions(&actions); // WP6: lobby
        Ok(actions)
    });
    app.instance(PublicKey::default());
}

/// WP3's minute jobs: the daily meme, the morning joke, the meme recaps and the evening call-out.
///
/// # Errors
///
/// A service couldn't be built.
pub async fn jobs(jobs: &crate::jobs::Jobs, app: &laravel::container::Container) -> laravel::Result<()> {
    let posts = app.resolve::<crate::memes::MemePosts>().await?;
    let jokes = app.resolve::<Jokes>().await?;
    let shame = app.resolve::<crate::memeshame::MemeShame>().await?;
    let p = posts.clone();
    jobs.register("meme", move || {
        let p = p.clone();
        async move { p.post_daily().await }
    });
    jobs.register("joke", move || {
        let j = jokes.clone();
        async move { j.post_due().await }
    });
    jobs.register("meme-recaps", move || {
        let p = posts.clone();
        async move { p.meme_recaps().await }
    });
    jobs.register("meme-shame", move || {
        let s = shame.clone();
        async move { s.evening().await }
    });
    Ok(())
}
