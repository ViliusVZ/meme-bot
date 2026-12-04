//! Game night's ports ([`super::ports`]) on the real services, now that WP3 and WP4 have landed:
//! the game list, attendance and rooms (WP4), the private panels, roast bags and snooze (WP3).
//! Each call goes straight through; only the types are translated.

use std::sync::Arc;

use async_trait::async_trait;
use laravel::db;

use super::ports::{self, Attendance, Changes, Game, Mine, Opened, RenderCopy, Room, RoomError};
use super::{Fault, Result};
use crate::alerts::Problem;

fn voice_fault(e: crate::voice::Error) -> Fault {
    match e {
        crate::voice::Error::Db(e) => Fault::Db(e),
        crate::voice::Error::Discord(e) => Fault::Discord(e),
        crate::voice::Error::StillCreating { game } => Fault::Other(Problem::text(format!("RoomStillCreating: {game}"))),
    }
}

/// WP4's game list.
pub struct WiredGames(pub Arc<crate::games::Games>);

#[async_trait]
impl ports::Games for WiredGames {
    async fn list(&self, limit: i64) -> Result<Vec<Game>> {
        Ok(self.0.list(limit).await?.into_iter().map(|g| Game { name: g.name, emoji: g.emoji, plays: g.plays }).collect())
    }

    async fn add(&self, raw: &str, user: &str) -> Result<Option<String>> {
        Ok(self.0.add(raw, user).await?)
    }

    async fn emojis(&self) -> Result<Vec<(String, Option<String>)>> {
        // `label`'s one read, kept as pairs for [`ports::Labeler`]
        #[derive(db::FromRow)]
        struct Row {
            name: String,
            emoji: Option<String>,
        }
        let rows = db::query!("SELECT name::text AS name, emoji FROM games").select_as::<Row>().await?;
        Ok(rows.into_iter().map(|r| (r.name, r.emoji)).collect())
    }

    async fn emoji_for(&self, game: &str) -> Result<String> {
        Ok(self.0.emoji_for(game).await?)
    }
}

fn attendance(a: crate::attendance::Attendance) -> Attendance {
    Attendance { day: a.day, user_id: a.user_id, state: a.state, eta: a.eta, message_id: a.message_id, arrived_at: a.arrived_at, roast: a.roast }
}

/// WP4's attendance.
pub struct WiredAttendances(pub Arc<crate::attendance::Attendances>);

#[async_trait]
impl ports::Attendances for WiredAttendances {
    async fn get(&self, day: &str, user: &str) -> Result<Option<Attendance>> {
        Ok(self.0.get(day, user).await?.map(attendance))
    }

    async fn put(&self, day: &str, user: &str, set: Changes) -> Result<Attendance> {
        let set = crate::attendance::Changes { state: set.state, eta: set.eta, message_id: set.message_id, arrived_at: set.arrived_at, roast: None };
        Ok(attendance(self.0.put(day, user, set).await?))
    }

    async fn expect(&self, day: &str, user: &str, eta: Option<i64>) -> Result<()> {
        Ok(self.0.expect(day, user, eta).await?)
    }

    async fn etas(&self, day: &str) -> Result<Vec<(String, i64)>> {
        Ok(self.0.etas(day).await?.into_iter().collect())
    }

    async fn declare(&self, day: &str, user: &str, mins: i64) -> Result<String> {
        self.0.declare(day, user, mins).await.map_err(voice_fault)
    }

    async fn mark_arrived(&self, day: &str, users: &[String]) -> Result<()> {
        Ok(self.0.mark_arrived(day, users).await?)
    }

    async fn retire_slips(&self, day: &str) -> Result<()> {
        Ok(self.0.retire_slips(day).await?)
    }
}

/// WP4's game rooms.
pub struct WiredRooms(pub Arc<crate::voice::Voice>);

#[async_trait]
impl ports::Rooms for WiredRooms {
    async fn voice_channel(&self, user: &str) -> Result<Option<String>> {
        Ok(self.0.voice_channel(user).await?)
    }

    async fn open_rooms(&self) -> Result<Vec<Room>> {
        Ok(self.0.open_rooms().await?.into_iter().map(|r| Room { channel_id: r.channel_id, game: r.game, day: r.day }).collect())
    }

    async fn open_room(&self, game: &str, emoji: Option<&str>, day: Option<&str>, move_: bool) -> std::result::Result<Opened, RoomError> {
        let opts = crate::voice::OpenOptions { day: day.map(str::to_owned), by: None, moved: move_ };
        match self.0.open_room(game, emoji, opts).await {
            Ok(o) => Ok(Opened { channel_id: o.channel_id, moved: o.moved, reused: o.reused }),
            Err(crate::voice::Error::StillCreating { game }) => Err(RoomError::StillCreating(game)),
            Err(e) => Err(RoomError::Fault(voice_fault(e))),
        }
    }

    async fn bring_in(&self, channel_id: &str) -> Result<(Vec<String>, Vec<String>)> {
        Ok(self.0.bring_in(channel_id).await?)
    }
}

/// WP3's private panels.
pub struct WiredPanels(pub Arc<crate::panels::Panels>);

#[async_trait]
impl ports::Panels for WiredPanels {
    async fn sync(&self, card: &str, render: RenderCopy, mine: Option<Mine>) -> Result<()> {
        let render: crate::panels::Render = Arc::new(move |user, notice| {
            let r = render(user, notice);
            Box::pin(async move { r.await.map_err(Problem::from) })
        });
        let mine = mine.map(|m| crate::panels::Mine { message_id: m.message_id, notice: m.notice });
        Ok(self.0.sync(card, render, mine).await?)
    }
}

/// WP3's roast bags.
pub struct WiredRoasts(pub Arc<crate::roasts::Roasts>);

#[async_trait]
impl ports::Roasts for WiredRoasts {
    async fn next(&self, users: &[String]) -> Result<String> {
        Ok(self.0.next(users).await?)
    }

    async fn draw(&self, family: &str, all: &[String], fits: &[String]) -> Result<String> {
        Ok(self.0.draw(family, all, fits).await?)
    }
}

/// WP3's snooze.
pub struct WiredSnoozes(pub Arc<crate::snooze::Snoozes>);

#[async_trait]
impl ports::Snoozes for WiredSnoozes {
    async fn is_snoozed(&self, day: &str) -> Result<bool> {
        Ok(self.0.is_snoozed(day).await?)
    }
}
