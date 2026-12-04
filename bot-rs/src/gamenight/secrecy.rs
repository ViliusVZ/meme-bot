//! gamenight.ts "🤫 secret ballots". While a vote runs the card shows only who has voted, never
//! what, and no counts (in a group of three they'd give picks away). Picks are revealed once
//! everyone has answered (a split game vote stays revealed while you re-vote), at a time clash, or
//! when the night is decided.

use super::render::text;
use super::store::{not_tonight_key, was_maybe_key};
use super::time::time_label;
use super::{GameNight, Night, Result, mention};
use serde_json::Value;

/// `ANSWER`.
#[must_use]
pub fn answer_mark(choice: &str) -> Option<&'static str> {
    match choice {
        "yes" => Some("✅"),
        "maybe" => Some("🤔"),
        "no" => Some("❌"),
        _ => None,
    }
}

impl GameNight {
    /// Is this stage's vote still secret (`secret`)? Once revealed it stays revealed.
    pub(crate) async fn secret(&self, n: &Night) -> Result<bool> {
        let ps = self.trio();
        match n.stage.as_str() {
            "ask" => {
                if n.maybes != 0 {
                    return Ok(false); // a 🤔 hold only starts once everyone's answered
                }
                let v = self.votes(&n.day, "ask").await?;
                Ok(!ps.iter().all(|p| v.has(p)))
            }
            "game" => {
                let v = self.votes(&n.day, "game").await?;
                Ok(!ps.iter().all(|p| v.has(p)))
            }
            "time" => {
                if n.conflict.as_deref().is_some_and(|c| !c.is_empty()) {
                    return Ok(false);
                }
                let v = self.votes(&n.day, "time").await?;
                Ok(!ps.iter().all(|p| v.has(p)))
            }
            _ => Ok(false),
        }
    }

    /// "👻 **Phasmophobia** ← @a @b · 🔫 **Valorant** ← @c", or `None` if nobody disputes anything
    /// (`gameVotesLine`).
    pub(crate) async fn game_votes_line(&self, day: &str) -> Result<Option<String>> {
        let v = self.votes(day, "game").await?;
        let mut by: Vec<(String, Vec<String>)> = Vec::new();
        for p in self.trio() {
            if let Some(g) = v.get(&p).filter(|g| !g.is_empty()) {
                match by.iter_mut().find(|(k, _)| k == g) {
                    Some((_, us)) => us.push(p.clone()),
                    None => by.push((g.to_owned(), vec![p.clone()])),
                }
            }
        }
        // one game and nobody disputing it: nothing to show
        if by.len() < 2 {
            return Ok(None);
        }
        let label = self.labeler().await?;
        by.sort_by_key(|b| std::cmp::Reverse(b.1.len()));
        Ok(Some(
            by.iter()
                .map(|(g, us)| format!("**{}** ← {}", label.label(g), us.iter().map(|u| mention(u)).collect::<Vec<_>>().join(" ")))
                .collect::<Vec<_>>()
                .join(" · "),
        ))
    }

    /// "@a 18:00 · @b 19:00 (🏁 22:00) · @c no pick", or `None` if nobody picked anything
    /// (`timeVotesLine`).
    pub(crate) async fn time_votes_line(&self, day: &str) -> Result<Option<String>> {
        let w = self.when();
        let v = self.votes(day, "time").await?;
        let until = self.votes(day, "until").await?;
        let ps = self.trio();
        if !ps.iter().any(|p| v.has(p) || until.has(p)) {
            return Ok(None);
        }
        let any = self.any_time(day).await?;
        let ask = self.votes(day, "ask").await?;
        // 🤔 a maybe, asked again after the hold, and no answer: say so rather than "no pick"
        let was_maybe = self.id_list(&was_maybe_key(day)).await?;
        let not_tonight = self.id_list(&not_tonight_key(day)).await?;
        Ok(Some(
            ps.iter()
                .map(|p| {
                    let start = if v.has(p) {
                        format!("**{}**", time_label(&w, v.time(p).unwrap_or(0), day))
                    } else if any.contains(p) {
                        "any time".into()
                    } else if ask.is(p, "no") && not_tonight.contains(p) {
                        "😴 not tonight".into()
                    } else if ask.is(p, "no") {
                        "❌ no".into()
                    } else if !ask.has(p) && was_maybe.contains(p) {
                        "🤔 Maybe, then no answer".into()
                    } else {
                        "no pick".into()
                    };
                    let leave = if until.has(p) { format!(" (🏁 {})", time_label(&w, until.time(p).unwrap_or(0), day)) } else { String::new() };
                    format!("{} {start}{leave}", mention(p))
                })
                .collect::<Vec<_>>()
                .join(" · "),
        ))
    }

    /// A night that ended without playing reveals whatever was voted before it stopped (`revealOff`).
    pub(crate) async fn reveal_off(&self, day: &str) -> Result<Vec<Value>> {
        let game = self.game_votes_line(day).await?;
        let time = self.time_votes_line(day).await?;
        let mut lines: Vec<String> = Vec::new();
        if let Some(g) = game {
            lines.push(format!("🕹️ {g}"));
        }
        if let Some(t) = time {
            lines.push(format!("🕐 {t}"));
        }
        if lines.is_empty() {
            // it never got past "are we playing?": who was in, who wasn't, who never answered
            let v = self.votes(day, "ask").await?;
            let ps = self.trio();
            let was_maybe = self.id_list(&was_maybe_key(day)).await?;
            let not_tonight = self.id_list(&not_tonight_key(day)).await?;
            let said = |p: &String| {
                if v.is(p, "no") && not_tonight.contains(p) {
                    format!("{} 😴 not tonight", mention(p))
                } else if !v.has(p) && was_maybe.contains(p) {
                    format!("{} 🤔 Maybe, then no answer", mention(p))
                } else {
                    format!("{} {}", v.get(p).and_then(answer_mark).unwrap_or("⏳"), mention(p))
                }
            };
            if ps.iter().any(|p| v.has(p)) {
                lines.push(ps.iter().map(said).collect::<Vec<_>>().join("　"));
            }
        }
        if lines.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![text(&format!("-# 🗳️ How everyone voted\n{}", lines.iter().map(|l| format!("-# {l}")).collect::<Vec<_>>().join("\n")))])
    }

    /// `games.label`.
    pub(crate) async fn labeler(&self) -> Result<super::ports::Labeler> {
        Ok(super::ports::Labeler(self.ports().games.emojis().await?))
    }

    pub(crate) async fn emoji_for(&self, game: &str) -> Result<String> {
        self.ports().games.emoji_for(game).await
    }
}
