//! Port of `polls.ts`: WP3. Quick democratic polls: /poll (or the 🗳️ button) opens a form, the
//! answers become buttons. One vote each, changeable (tap again to take it back), and 🤫 secret:
//! the card shows only who has voted until the poll is decided, then reveals who picked what. Once
//! everyone's voted the answer with the most votes wins; on a split the votes are revealed and stay
//! open for a re-vote until one answer leads (🔒 Close decides it then too). Clicking gives you a
//! private copy with your answer highlighted.

use std::sync::Arc;

use laravel::db;
use serde_json::{Value, json};

use crate::alerts::Problem;
use crate::clock::Clock;
use crate::config::{AppConfig, js_number, players};
use crate::discord::{DiscordApi, EPHEMERAL, IS_COMPONENTS_V2};
use crate::json::json_text;
use crate::models::Poll;
use crate::panels::{Mine, Panels, Render};
use crate::ui::{js_round, js_slice, text};

const LETTERS: [&str; 10] = ["🇦", "🇧", "🇨", "🇩", "🇪", "🇫", "🇬", "🇭", "🇮", "🇯"];

/// What a tap did: a notice for the tapper, and whether the card changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub notice: Option<String>,
    pub update: bool,
}

impl Outcome {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut v = json!({});
        if let Some(n) = &self.notice {
            v["notice"] = json!(n);
        }
        v["update"] = json!(self.update);
        v
    }
}

fn outcome(notice: Option<&str>, update: bool) -> Outcome {
    Outcome { notice: notice.map(str::to_owned), update }
}

/// The 🗳️ New poll form.
#[must_use]
pub fn poll_modal() -> Value {
    json!({
        "custom_id": "poll:new",
        "title": "New poll",
        "components": [
            { "type": 1, "components": [{ "type": 4, "custom_id": "question", "style": 1, "label": "Question", "placeholder": "Pizza or kebab tonight?", "max_length": 200, "required": true }] },
            { "type": 1, "components": [{
                "type": 4, "custom_id": "options", "style": 2, "label": "Answers, one per line (empty = Yes / No)",
                "placeholder": "Pizza\nKebab\nBoth, obviously", "max_length": 800, "required": false,
            }] },
        ],
    })
}

struct Counts {
    options: Vec<String>,
    voters: Vec<Vec<String>>,
    total: usize,
    votes: Vec<(String, i64)>,
}

impl Counts {
    fn mine(&self, user: &str) -> Option<i64> {
        self.votes.iter().find(|(u, _)| u == user).map(|(_, c)| *c)
    }

    fn has_voted(&self, user: &str) -> bool {
        self.voters.iter().any(|v| v.iter().any(|u| u == user))
    }
}

fn after_colon(result: &str) -> &str {
    result.find(':').map_or(result, |i| &result[i + 1..])
}

/// The polls.
pub struct Polls {
    config: AppConfig,
    discord: Arc<dyn DiscordApi>,
    panels: Arc<Panels>,
    clock: Clock,
}

impl Polls {
    #[must_use]
    pub fn new(config: AppConfig, discord: Arc<dyn DiscordApi>, panels: Arc<Panels>, clock: Clock) -> Self {
        Self { config, discord, panels, clock }
    }

    async fn get_poll(&self, id: i64) -> laravel::Result<Option<Poll>> {
        db::query!("SELECT id, question, options, created_by, created_at, closed_at, result, channel_id, message_id FROM polls WHERE id = {id}")
            .select_one_as::<Poll>()
            .await
    }

    async fn counts(&self, poll: &Poll) -> laravel::Result<Counts> {
        let options: Vec<String> = poll.options.as_array().map(|a| a.iter().map(|o| o.as_str().map_or_else(|| o.to_string(), str::to_owned)).collect()).unwrap_or_default();
        let id = poll.id;
        let rows = db::query!("SELECT user_id, choice FROM poll_votes WHERE poll_id = {id}").select().await?;
        let mut votes = Vec::new();
        for r in rows {
            votes.push((r.try_get::<String>("user_id")?, i64::from(r.try_get::<i32>("choice")?)));
        }
        let voters = (0..options.len()).map(|i| votes.iter().filter(|(_, c)| *c == i as i64).map(|(u, _)| u.clone()).collect()).collect();
        Ok(Counts { options, voters, total: votes.len(), votes })
    }

    /// Closes a poll once; false if someone else closed it first.
    async fn close(&self, id: i64, result: &str) -> laravel::Result<bool> {
        let at = self.clock.now_iso();
        let r = db::query!("UPDATE polls SET closed_at = {at}, result = {result} WHERE id = {id} AND closed_at IS NULL RETURNING id").update_returning_all().await?;
        Ok(!r.is_empty())
    }

    /// The poll card; with a `viewer`, their private copy (their answer highlighted, `notice` on top).
    ///
    /// # Errors
    ///
    /// A database error, or no such poll.
    pub async fn render(&self, id: i64, viewer: Option<&str>, notice: Option<&str>) -> Result<Value, Problem> {
        let poll = self.get_poll(id).await?.ok_or_else(|| Problem::text("TypeError: Cannot read properties of null (reading 'options')"))?;
        let ps = players(&self.config);
        let me = viewer.filter(|v| ps.iter().any(|p| p == v));
        let c = self.counts(&poll).await?;
        let everyone = ps.iter().all(|p| c.has_voted(p));
        let closed = poll.closed_at.is_some();
        let split = !closed && everyone; // everyone's voted and it's still open: a split
        let hidden = !closed && !split; // decided or split = revealed
        let top = c.voters.iter().map(Vec::len).max().unwrap_or(0).max(1);
        let lines: Vec<String> = c
            .options
            .iter()
            .enumerate()
            .map(|(i, o)| {
                if hidden {
                    return format!("{} **{o}**", LETTERS[i]);
                }
                let n = c.voters[i].len();
                let filled = js_round(n as f64 / top as f64 * 8.0).clamp(0, 8) as usize;
                let who = if n > 0 { format!(" · {}", c.voters[i].iter().map(|u| format!("<@{u}>")).collect::<Vec<_>>().join(" ")) } else { String::new() };
                format!("{} **{o}**\n`{}{}` {n}{who}", LETTERS[i], "█".repeat(filled), "░".repeat(8 - filled))
            })
            .collect();
        let ballots: Vec<String> = ps.iter().map(|p| format!("{} <@{p}>", if c.has_voted(p) { "🗳️" } else { "⏳" })).collect();
        let ballots = ballots.join("\u{3000}");
        let mut body = vec![
            text(&format!("## 🗳️ {}", poll.question)),
            text(&if hidden { format!("{}\n\n{ballots}", lines.join("\n")) } else { lines.join("\n") }),
        ];
        if closed {
            let result = poll.result.as_deref().unwrap_or_default();
            body.push(text(&format!("### ✅ Decided: {}", after_colon(result))));
            body.push(text(&format!("-# asked by <@{}> · {} vote{}", poll.created_by, c.total, if c.total == 1 { "" } else { "s" })));
        } else {
            body.push(text(&if split {
                format!("### 🔁 Split vote! Re-vote until one answer leads\n-# asked by <@{}> · tap another answer to switch · 🔒 Close decides it once one leads", poll.created_by)
            } else {
                format!(
                    "-# asked by <@{}> · 🤫 votes stay secret until everyone's voted · then most votes wins · tap again to take yours back · 🔒 Close decides it now",
                    poll.created_by
                )
            }));
            let mine = me.and_then(|m| c.mine(m));
            let mut buttons: Vec<Value> = c
                .options
                .iter()
                .enumerate()
                .map(|(i, o)| {
                    json!({
                        "type": 2,
                        "style": if me.is_some() && mine == Some(i as i64) { 3 } else { 2 }, // your answer, on your private copy
                        "emoji": { "name": LETTERS[i] },
                        "label": js_slice(o, 80),
                        "custom_id": format!("poll:{id}:{i}"),
                    })
                })
                .collect();
            buttons.push(json!({ "type": 2, "style": 2, "emoji": { "name": "🔒" }, "label": "Close", "custom_id": format!("poll:{id}:close") }));
            for chunk in buttons.chunks(5) {
                body.push(json!({ "type": 1, "components": chunk }));
            }
        }
        if let Some(me) = me {
            // your private panel: your answer and the buttons to change it, not a second copy of the poll
            let controls: Vec<Value> = body.iter().filter(|x| x["type"] == 1).cloned().collect();
            let head = if closed {
                format!("### 🔒 {}\n✅ Decided: {}", poll.question, after_colon(poll.result.as_deref().unwrap_or_default()))
            } else {
                match c.mine(me) {
                    None => format!("### 🔒 {}\nTap your answer:", poll.question),
                    Some(m) => format!(
                        "### 🔒 {}\n🗳️ You voted {} **{}**. Tap another answer to switch, or yours again to take it back.",
                        poll.question,
                        LETTERS.get(m as usize).copied().unwrap_or("undefined"),
                        c.options.get(m as usize).map_or("undefined", String::as_str)
                    ),
                }
            };
            let mut mine_body = Vec::new();
            if let Some(n) = notice.filter(|n| !n.is_empty()) {
                mine_body.push(text(n));
            }
            mine_body.push(text(&head));
            mine_body.extend(controls);
            mine_body.push(text("-# Only you can see this; the poll shows everyone's progress."));
            body = mine_body;
        }
        Ok(json!({
            "flags": IS_COMPONENTS_V2 | if me.is_some() { EPHEMERAL } else { 0 },
            "allowed_mentions": { "parse": [] },
            "components": [{ "type": 17, "accent_color": if closed { 0x57_f287 } else { 0x58_65f2 }, "components": body }],
        }))
    }

    /// Creates a poll from the modal's fields; its id.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn create(&self, user: &str, question: &str, raw_options: &str) -> laravel::Result<i64> {
        let mut options: Vec<String> = Vec::new();
        for o in raw_options.split('\n') {
            let o = js_slice(o.trim(), 80);
            if !o.is_empty() && !options.contains(&o) {
                options.push(o);
            }
        }
        options.truncate(10);
        if options.len() < 2 {
            options = vec!["👍 Yes".into(), "👎 No".into()];
        }
        let (q, opts, at) = (js_slice(question.trim(), 200), json_text(&json!(options)), self.clock.now_iso());
        let id: i32 = db::query!("INSERT INTO polls (question, options, created_by, created_at) VALUES ({q}, {opts}::jsonb, {user}, {at}) RETURNING id")
            .insert_returning()
            .await?
            .ok_or_else(|| laravel::Error::msg("no poll id"))?
            .try_get("id")?;
        Ok(i64::from(id))
    }

    /// A vote (an answer's number) or 🔒 Close.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn act(&self, id: i64, user: &str, action: &str) -> laravel::Result<Outcome> {
        let Some(poll) = self.get_poll(id).await? else {
            return Ok(outcome(Some("That poll has vanished 🫥"), false));
        };
        if poll.closed_at.is_some() {
            return Ok(outcome(Some("This poll is already decided 🔒"), true));
        }
        let c = self.counts(&poll).await?;
        if action == "close" {
            let top = c.voters.iter().map(Vec::len).max().unwrap_or(0);
            if top == 0 {
                return Ok(outcome(Some("Nobody has voted yet 🤷"), false));
            }
            if c.total < 2 {
                return Ok(outcome(Some("One vote isn't a decision 😅 Wait for at least one more."), false));
            }
            let leaders: Vec<&str> = c.options.iter().zip(&c.voters).filter(|(_, v)| v.len() == top).map(|(o, _)| o.as_str()).collect();
            if leaders.len() > 1 {
                return Ok(outcome(Some(&format!("🔁 Still split ({}). Someone has to change their vote first.", leaders.join(" vs "))), false));
            }
            self.close(id, &format!("win:{}", leaders[0])).await?;
            return Ok(outcome(None, true));
        }
        // an answer's number
        let n = js_number(action);
        if !(n.fract() == 0.0 && n >= 0.0 && n < c.options.len() as f64) {
            return Ok(outcome(None, true));
        }
        let choice = n as i32;
        if c.mine(user) == Some(i64::from(choice)) {
            db::query!("DELETE FROM poll_votes WHERE poll_id = {id} AND user_id = {user}").delete().await?;
            return Ok(outcome(Some("🗳️ Took your vote back."), true));
        }
        let at = self.clock.now_iso();
        db::query!(
            "INSERT INTO poll_votes (poll_id, user_id, choice, voted_at) VALUES ({id}, {user}, {choice}, {at})
             ON CONFLICT (poll_id, user_id) DO UPDATE SET choice = {choice}, voted_at = {at}"
        )
        .insert()
        .await?;
        let after = self.counts(&poll).await?;
        // nothing is decided until everyone's voted: then most votes wins; a split stays open
        // (revealed) for a re-vote
        if !players(&self.config).iter().all(|p| after.has_voted(p)) {
            return Ok(outcome(None, true));
        }
        let top = after.voters.iter().map(Vec::len).max().unwrap_or(0);
        let leaders: Vec<&str> = after.options.iter().zip(&after.voters).filter(|(_, v)| v.len() == top).map(|(o, _)| o.as_str()).collect();
        if leaders.len() == 1 {
            self.close(id, &format!("win:{}", leaders[0])).await?;
        }
        Ok(outcome(None, true))
    }

    /// Whether it's decided.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn is_closed(&self, id: i64) -> laravel::Result<bool> {
        Ok(self.get_poll(id).await?.is_some_and(|p| p.closed_at.is_some()))
    }

    /// Where the poll was posted.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn set_message(&self, id: i64, channel_id: Option<&str>, message_id: &str) -> laravel::Result<()> {
        db::query!("UPDATE polls SET channel_id = {channel_id}, message_id = {message_id} WHERE id = {id}").update().await?;
        Ok(())
    }

    /// Re-render a poll in place (outside interactions), and everyone's private copies of it.
    /// `mine` is the copy a tap just answered, so its notice survives the sync.
    ///
    /// # Errors
    ///
    /// A database error, or the edit failed.
    pub async fn refresh(self: &Arc<Self>, id: i64, mine: Option<Mine>) -> Result<(), Problem> {
        let Some(p) = self.get_poll(id).await? else { return Ok(()) };
        if let Some(message) = &p.message_id {
            let body = self.render(id, None, None).await?;
            self.discord.edit_message(p.channel_id.as_deref().unwrap_or("undefined"), message, body).await?;
        }
        self.sync_panels(id, mine).await
    }

    /// Bring everyone's private copies of a poll up to date (panels.rs).
    ///
    /// # Errors
    ///
    /// A database error, or a copy's render failed.
    pub async fn sync_panels(self: &Arc<Self>, id: i64, mine: Option<Mine>) -> Result<(), Problem> {
        let me = self.clone();
        let render: Render = Arc::new(move |user, notice| {
            let me = me.clone();
            Box::pin(async move { me.render(id, Some(&user), notice.as_deref()).await })
        });
        self.panels.sync(&format!("poll:{id}"), render, mine).await
    }
}
