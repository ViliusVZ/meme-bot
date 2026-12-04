//! What the one-tap card assumes: the usual game and start times of our recent nights
//! (`usualGame`, `usualTimes`, `assumedGame`, `commitYes`), and who's in voice (`inVoiceNow`,
//! `withOthers`, from Presence's last known).

use laravel::db;

use super::time::{When, ymd};
use super::{GameNight, Night, Result};
use crate::localtime::{local_at, wall_to_unix_in};

impl GameNight {
    /// Which of us are in a voice channel right now (nobody when Presence can't see).
    pub(crate) fn in_voice_now(&self) -> Vec<String> {
        self.trio().into_iter().filter(|p| self.inner.presence.last_known(p).is_some()).collect()
    }

    /// Which of us sit in a voice channel with at least one other of us.
    pub(crate) fn with_others(&self) -> Vec<String> {
        let ps = self.trio();
        let at: Vec<(String, Option<String>)> = ps.iter().map(|p| (p.clone(), self.inner.presence.last_known(p))).collect();
        ps.iter()
            .filter(|p| {
                let mine = at.iter().find(|(u, _)| u == *p).and_then(|(_, c)| c.clone());
                mine.is_some() && ps.iter().any(|q| q != *p && at.iter().find(|(u, _)| u == q).and_then(|(_, c)| c.clone()) == mine)
            })
            .cloned()
            .collect()
    }

    /// The game our recent nights clearly were: most of the started nights of the last 21 days, at
    /// least two of them and 60 % (`usualGame`).
    pub(crate) async fn usual_game(&self, t: i64) -> Result<Option<String>> {
        let since = t - 21 * 86400;
        let rows = db::query!("SELECT game FROM game_nights WHERE stage = 'set' AND reminded = true AND start_at > {since}").select().await?;
        let total = rows.len();
        let mut count: Vec<(String, usize)> = Vec::new();
        for r in rows {
            let g: Option<String> = r.try_get("game")?;
            if let Some(g) = g.filter(|g| !g.is_empty()) {
                match count.iter_mut().find(|(k, _)| *k == g) {
                    Some((_, n)) => *n += 1,
                    None => count.push((g, 1)),
                }
            }
        }
        // a stable sort, as Array.prototype.sort
        count.sort_by_key(|c| std::cmp::Reverse(c.1));
        Ok(count.into_iter().next().filter(|(_, n)| *n >= 2 && (*n as f64) / (total as f64) >= 0.6).map(|(g, _)| g))
    }

    /// The game the one-tap card assumes (`assumedGame`).
    pub(crate) async fn assumed_game(&self) -> Result<Option<String>> {
        self.usual_game(self.now()).await
    }

    /// The start times the one-tap card offers (`usualTimes`): the ones recent nights started at,
    /// most used first, then their half-hour neighbours, then the next half-hours from now; always
    /// three, never past 23:30 or already passed.
    pub(crate) async fn usual_times(&self, w: &When, day: &str) -> Result<Vec<i64>> {
        let since = w.now - 30 * 86400;
        let rows = db::query!("SELECT start_at, planned_start FROM game_nights WHERE stage = 'set' AND reminded = true AND start_at > {since}").select().await?;
        let mut count: Vec<(i64, usize)> = Vec::new();
        for r in rows {
            let start: Option<i64> = r.try_get("start_at")?;
            let planned: Option<i64> = r.try_get("planned_start")?;
            let Some(t) = planned.or(start).filter(|t| *t != 0) else { continue };
            let l = local_at(&w.zone, t * 1000);
            // to the half hour, as people say it
            let mins = js_round((l.hour * 60 + l.minute) as f64 / 30.0) * 30;
            if mins < 12 * 60 {
                continue; // an after-midnight start isn't a time to offer
            }
            // keyed as "h:m" in Node; the same minutes
            match count.iter_mut().find(|(k, _)| *k == mins) {
                Some((_, n)) => *n += 1,
                None => count.push((mins, 1)),
            }
        }
        let (y, m, d) = ymd(day);
        let slot = |mins: i64| wall_to_unix_in(&w.zone, y, m, d, mins.div_euclid(60), mins.rem_euclid(60));
        let open = |mins: i64| (12 * 60..=23 * 60 + 30).contains(&mins) && slot(mins) > w.now + 60;
        count.sort_by_key(|c| std::cmp::Reverse(c.1));
        let ranked: Vec<i64> = count.iter().map(|(k, _)| *k).collect();
        let mut picked: Vec<i64> = Vec::new();
        let take = |mins: i64, picked: &mut Vec<i64>| {
            if picked.len() < 3 && open(mins) && !picked.contains(&mins) {
                picked.push(mins);
            }
        };
        // no history yet: 20:30 and its neighbours (20:00, 21:00)
        let first: Vec<i64> = if ranked.is_empty() { vec![20 * 60 + 30] } else { ranked.clone() };
        for t in &first {
            take(*t, &mut picked);
        }
        let seeds: Vec<i64> = if !picked.is_empty() { picked.clone() } else { first };
        let mut step = 30;
        while picked.len() < 3 && step <= 12 * 60 {
            for t in &seeds {
                take(t + step, &mut picked);
                take(t - step, &mut picked);
            }
            step += 30;
        }
        // all of the usual evening has passed: the next half-hours from now
        let l = local_at(&w.zone, w.now * 1000);
        let mut t = super::time::ceil_div(l.hour * 60 + l.minute + 1, 30) * 30;
        while picked.len() < 3 && t <= 23 * 60 + 30 {
            take(t, &mut picked);
            t += 30;
        }
        let mut out: Vec<i64> = picked.into_iter().map(slot).collect();
        out.sort_unstable();
        Ok(out)
    }

    /// A one-tap answer is a yes, for the assumed game unless you picked another (`commitYes`).
    pub(crate) async fn commit_yes(&self, n: &Night, user: &str) -> Result<()> {
        if n.stage == "ask" && !self.votes(&n.day, "ask").await?.is(user, "yes") {
            self.vote(&n.day, "ask", user, "yes").await?;
        }
        if (n.stage == "ask" || n.stage == "game")
            && !self.votes(&n.day, "game").await?.has(user)
            && let Some(g) = self.assumed_game().await?
        {
            self.vote(&n.day, "game", user, &g).await?;
        }
        Ok(())
    }
}

/// `Math.round` (halves up).
#[must_use]
pub fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}
