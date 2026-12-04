//! One model per table of the Node bot's schema (INVENTORY §3.1), generated from
//! `database/baseline.sql`. jsonb columns are `serde_json::Value` so rows the Node bot wrote
//! always read back.
//!
//! Columns named `created_at` and `updated_at` are fields `created` and `updated`: the framework
//! stamps fields with those two names with `laravel::now()` on every write, and these columns
//! are the bot's own (unix seconds, ISO text, or the database's `now()`).

mod activity_guesses;
mod chases;
mod downtimes;
mod fleeting;
mod game_aliases;
mod game_night_votes;
mod game_nights;
mod games;
mod joke_votes;
mod jokes;
mod lobby_prompts;
mod lone_birds;
mod memes;
mod news_cache;
mod news_items;
mod news_stories;
mod night_attendance;
mod night_cards;
mod panels;
mod poll_votes;
mod polls;
mod ready_rooms;
mod recaps;
mod roast_bags;
mod rooms;
mod sessions;
mod settings;
mod streak_breaks;
mod users;
mod voice_clips;
mod voice_segments;
mod votes;

pub use activity_guesses::ActivityGuess;
pub use chases::Chase;
pub use downtimes::Downtime;
pub use fleeting::Fleeting;
pub use game_aliases::GameAlias;
pub use game_night_votes::GameNightVote;
pub use game_nights::GameNight;
pub use games::Game;
pub use joke_votes::JokeVote;
pub use jokes::Joke;
pub use lobby_prompts::LobbyPrompt;
pub use lone_birds::LoneBird;
pub use memes::Meme;
pub use news_cache::NewsCache;
pub use news_items::NewsItem;
pub use news_stories::NewsStory;
pub use night_attendance::NightAttendance;
pub use night_cards::NightCard;
pub use panels::Panel;
pub use poll_votes::PollVote;
pub use polls::Poll;
pub use ready_rooms::ReadyRoom;
pub use recaps::Recap;
pub use roast_bags::RoastBag;
pub use rooms::Room;
pub use sessions::Session;
pub use settings::Setting;
pub use streak_breaks::StreakBreak;
pub use users::User;
pub use voice_clips::VoiceClip;
pub use voice_segments::VoiceSegment;
pub use votes::Vote;

/// Every table, in name order (the recorder dumps these).
pub const TABLES: &[&str] = &[
    "activity_guesses",
    "chases",
    "downtimes",
    "fleeting",
    "game_aliases",
    "game_night_votes",
    "game_nights",
    "games",
    "joke_votes",
    "jokes",
    "lobby_prompts",
    "lone_birds",
    "memes",
    "news_cache",
    "news_items",
    "news_stories",
    "night_attendance",
    "night_cards",
    "panels",
    "poll_votes",
    "polls",
    "ready_rooms",
    "recaps",
    "roast_bags",
    "rooms",
    "sessions",
    "settings",
    "streak_breaks",
    "users",
    "voice_clips",
    "voice_segments",
    "votes",
];
