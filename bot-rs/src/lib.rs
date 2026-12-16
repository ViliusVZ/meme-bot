//! Klodas Vandamas on Laravel for Rust: one module per module of the Node bot (`bot/src`); the
//! mapping, the owners and the rules are in `LAYOUT.md`.

mod app;

// ---------------------------------------------------------------- WP1 foundations
pub mod alerts;
pub mod background;
pub mod channels;
pub mod clock;
pub mod config;
pub mod db;
pub mod discord;
pub mod json;
pub mod lifecycle;
pub mod localtime;
pub mod metrics;
pub mod models;
pub mod outbound;
pub mod rng;
pub mod routes;
pub mod settings;
pub mod testing;
pub mod verify;

// ---------------------------------------------------------------- WP2 runtime core
pub mod gateway;
pub mod jobs;
pub mod leadership;
pub mod live;
pub mod presence;
pub mod scheduler;
pub mod shutdown;

// ---------------------------------------------------------------- WP3 interactions and small features
pub mod hub;
pub mod interactions;
pub mod jokes;
pub mod memes;
pub mod memeshame;
pub mod panels;
pub mod polls;
pub mod roasts;
pub mod snooze;
pub mod ui;

// ---------------------------------------------------------------- WP4 rooms, attendance, stats, cleanup
pub mod activity;
pub mod attendance;
pub mod cleanup;
pub mod games;
pub mod nights;
pub mod voice;

// ---------------------------------------------------------------- WP5 and WP6 game night, showing up
pub mod gamenight;
pub mod late;
pub mod spontaneous;
pub mod streaks;

// ---------------------------------------------------------------- WP7 feeds, news, downtime
pub mod downtime;
pub mod mailbox;
pub mod news;
pub mod newscard;
pub mod newsfeeds;
pub mod reddit;

// ---------------------------------------------------------------- WP8 audio and voice
pub mod botvoice;
pub mod clips;
pub mod edgetoken;
pub mod jingles;
pub mod lines;
pub mod opusogg;
pub mod tts;
pub mod voiceconn;
pub mod voicelink;
pub mod voices;

pub use app::{configure, create};
