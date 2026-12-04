//! Port of `bot/test/gateway.test.ts` (no recording): the gateway held for a term, under TestClock
//! with a fake connection. A snapshot is the full picture of voice and the channels; an outage
//! isn't "everyone left"; a resume restores trust; a failed connect is retried at 2 s doubling to
//! 60 s; a connect that hangs is given up after 30 s; a refused presence intent (4014) is reported
//! once and the next connect goes without it; the term's end disconnects and stops trusting what
//! we had. Scenario names are the Node `it()`s, under `describe("the gateway (TestClock)")`.

mod runtime_support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::alerts::Alerts;
use app::channels::Channels;
use app::clock::{Clock, parse_ms};
use app::config::AppConfig;
use app::gateway::{
    Emit, GUILD_VOICE_STATES, GUILDS, GUILD_PRESENCES, Gateway, GatewayClient, GatewayEvent, GatewayUnavailable, NoVoiceLink, OnSnapshot, Socket,
};
use app::presence::Presence;
use app::voicelink::{Library, VoiceLink};
use app::testing::logs::Logs;
use async_trait::async_trait;
use runtime_support::{Notes, adjust, app_at, failed, flush};
use serde_json::{Value, json};

const T0: &str = "2026-11-10T19:00:00Z";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Attempt {
    Ok,
    Fail,
    Hang,
    Throw,
}

#[derive(Clone, Default)]
struct Fake {
    attempts: Vec<Attempt>,
    opens: Notes<(i64, u64)>,
    destroyed: Arc<Mutex<u32>>,
    sent: Notes<Value>,
    emit: Arc<Mutex<Option<Emit>>>,
    clock: Option<Clock>,
}

impl Fake {
    fn emit(&self, e: GatewayEvent) {
        if let Some(emit) = self.emit.lock().unwrap().as_ref() {
            let _ = emit.send(e);
        }
    }

    fn destroyed(&self) -> u32 {
        *self.destroyed.lock().unwrap()
    }
}

struct FakeSocket {
    how: Attempt,
    fake: Fake,
}

#[async_trait]
impl Socket for FakeSocket {
    async fn connect(&self) -> Result<(), GatewayUnavailable> {
        match self.how {
            Attempt::Ok => Ok(()),
            Attempt::Fail => Err(GatewayUnavailable("Error: boom".into())),
            _ => std::future::pending().await,
        }
    }

    async fn send(&self, payload: Value) -> Result<(), GatewayUnavailable> {
        self.fake.sent.push(payload);
        Ok(())
    }

    async fn destroy(&self) {
        *self.fake.destroyed.lock().unwrap() += 1;
    }
}

#[async_trait]
impl GatewayClient for Fake {
    async fn open(&self, intents: u64, emit: Emit) -> Result<Arc<dyn Socket>, GatewayUnavailable> {
        let at = self.clock.as_ref().unwrap().now_ms();
        self.opens.push((at, intents));
        let n = self.opens.len();
        *self.emit.lock().unwrap() = Some(emit);
        let how = self.attempts[n.min(self.attempts.len()) - 1];
        if how == Attempt::Throw {
            return Err(GatewayUnavailable("TypeError: the library threw".into()));
        }
        Ok(Arc::new(FakeSocket { how, fake: self.clone() }))
    }
}

struct Setup {
    gateway: Gateway,
    fake: Fake,
    presence: Arc<Presence>,
    channels: Arc<Channels>,
}

async fn setup(app: &laravel::Application, attempts: &[Attempt], presences: bool) -> Setup {
    let clock = (*app.resolve::<Clock>().await).clone();
    let fake = Fake { attempts: attempts.to_vec(), clock: Some(clock.clone()), ..Fake::default() };
    let mut config = (*app.resolve::<AppConfig>().await).clone();
    config.guild_id = "g".into();
    config.presences = presences;
    let presence = Arc::new(Presence::new(clock.clone()));
    let channels = Arc::new(Channels::default());
    let alerts: Arc<Alerts> = app.resolve::<Alerts>().await.into();
    let gateway = Gateway::new(&config, Arc::new(fake.clone()), presence.clone(), channels.clone(), alerts, Arc::new(NoVoiceLink), clock);
    Setup { gateway, fake, presence, channels }
}

fn none() -> OnSnapshot {
    Arc::new(|| {})
}

fn guild(voice: Value) -> GatewayEvent {
    GatewayEvent::dispatch("GUILD_CREATE", json!({ "id": "g", "voice_states": voice, "channels": [{ "id": "lobby", "name": "Lobby", "type": 2, "position": 0 }], "presences": [] }))
}

/// "a snapshot is the full picture; a move is seen; an outage and a drop stop the trust; a resume restores it"
#[tokio::test]
async fn a_snapshot_is_the_full_picture_a_move_is_seen_an_outage_and_a_drop_stop_the_trust_a_resume_restores_it() {
    let (app, _test) = app_at(T0);
    app.scope(async || {
        let s = setup(&app, &[Attempt::Ok], false).await;
        let snapshots = Arc::new(Mutex::new(0));
        let n = snapshots.clone();
        let held = s.gateway.hold(Arc::new(move || *n.lock().unwrap() += 1));
        flush().await;
        assert_eq!(s.presence.channel_of("a"), None); // nothing yet: lookups fall back to REST
        s.fake.emit(guild(json!([{ "user_id": "a", "channel_id": "lobby" }])));
        flush().await;
        assert_eq!(s.presence.channel_of("a"), Some(Some("lobby".into())));
        assert_eq!(*snapshots.lock().unwrap(), 1);
        assert_eq!(s.channels.cached().map(|c| c.len()), Some(1));
        s.fake.emit(GatewayEvent::dispatch("VOICE_STATE_UPDATE", json!({ "guild_id": "g", "user_id": "a", "channel_id": "room" })));
        s.fake.emit(GatewayEvent::dispatch("VOICE_STATE_UPDATE", json!({ "guild_id": "elsewhere", "user_id": "a", "channel_id": "x" })));
        flush().await;
        assert_eq!(s.presence.channel_of("a"), Some(Some("room".into())));
        s.fake.emit(GatewayEvent::Closed(1006));
        flush().await;
        assert_eq!(s.presence.channel_of("a"), None);
        s.fake.emit(GatewayEvent::Resumed);
        flush().await;
        assert_eq!(s.presence.channel_of("a"), Some(Some("room".into())));
        s.fake.emit(GatewayEvent::dispatch("GUILD_CREATE", json!({ "id": "g", "unavailable": true })));
        flush().await;
        assert_eq!(s.presence.channel_of("a"), None); // an outage isn't "everyone left"
        assert_eq!(s.channels.cached(), None);
        assert_eq!(*snapshots.lock().unwrap(), 1);
        held.close().await;
    })
    .await;
}

/// "a failed connect is retried at 2 s, doubling to a minute, each failed attempt torn down"
#[tokio::test]
async fn a_failed_connect_is_retried_at_2_s_doubling_to_a_minute_each_failed_attempt_torn_down() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        use Attempt::{Fail, Ok};
        let s = setup(&app, &[Fail, Fail, Fail, Fail, Fail, Fail, Fail, Ok], false).await;
        let held = s.gateway.hold(none());
        for _ in 0..10 {
            adjust(&test, Duration::from_secs(60)).await;
        }
        let opens = s.fake.opens.get();
        let gaps: Vec<i64> = opens.iter().enumerate().map(|(i, o)| if i == 0 { 0 } else { (o.0 - opens[i - 1].0) / 1000 }).collect();
        assert_eq!(gaps, [0, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(s.fake.destroyed(), 7);
        held.close().await;
    })
    .await;
}

/// "a connect that hangs is given up after 30 s and tried again"
#[tokio::test]
async fn a_connect_that_hangs_is_given_up_after_30_s_and_tried_again() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let s = setup(&app, &[Attempt::Hang, Attempt::Ok], false).await;
        let held = s.gateway.hold(none());
        adjust(&test, Duration::from_secs(29)).await;
        assert_eq!(s.fake.opens.len(), 1);
        assert_eq!(s.fake.destroyed(), 0);
        adjust(&test, Duration::from_secs(1)).await;
        assert_eq!(s.fake.destroyed(), 1);
        adjust(&test, Duration::from_secs(2)).await;
        let at: Vec<i64> = s.fake.opens.get().iter().map(|o| (o.0 - parse_ms(T0)) / 1000).collect();
        assert_eq!(at, [0, 32]);
        held.close().await;
    })
    .await;
}

/// "a refused presence intent is reported once, and the next connect goes without it"
#[tokio::test]
async fn a_refused_presence_intent_is_reported_once_and_the_next_connect_goes_without_it() {
    let (app, _test) = app_at(T0);
    let logs = Logs::default();
    let _guard = logs.capture();
    app.scope(async || {
        let s = setup(&app, &[Attempt::Ok], true).await;
        let term = s.gateway.hold(none());
        flush().await;
        s.fake.emit(GatewayEvent::Closed(4014));
        s.fake.emit(GatewayEvent::Closed(4014));
        flush().await;
        assert_eq!(failed(&logs), ["connecting with the presence intent"]);
        term.close().await;
        let again = s.gateway.hold(none());
        flush().await;
        let intents: Vec<u64> = s.fake.opens.get().iter().map(|o| o.1).collect();
        assert_ne!(intents[0] & GUILD_PRESENCES, 0);
        assert_eq!(intents[1], GUILDS | GUILD_VOICE_STATES);
        again.close().await;
    })
    .await;
}

/// "the term's end disconnects and stops trusting what we had"
#[tokio::test]
async fn the_terms_end_disconnects_and_stops_trusting_what_we_had() {
    let (app, _test) = app_at(T0);
    app.scope(async || {
        let s = setup(&app, &[Attempt::Ok], false).await;
        let term = s.gateway.hold(none());
        flush().await;
        s.fake.emit(guild(json!([{ "user_id": "a", "channel_id": "lobby" }])));
        flush().await;
        assert_eq!(s.presence.channel_of("a"), Some(Some("lobby".into())));
        term.close().await;
        assert_eq!(s.fake.destroyed(), 1);
        assert_eq!(s.presence.channel_of("a"), None);
    })
    .await;
}

/// "one event that fails is reported, and the next is still handled"
#[tokio::test]
async fn one_event_that_fails_is_reported_and_the_next_is_still_handled() {
    let (app, _test) = app_at(T0);
    let logs = Logs::default();
    let _guard = logs.capture();
    app.scope(async || {
        let s = setup(&app, &[Attempt::Ok], false).await;
        let held = s.gateway.hold(none());
        flush().await;
        // a presence with no user: reading it is a bug's kind of failure (a defect)
        s.fake.emit(GatewayEvent::dispatch("GUILD_CREATE", json!({ "id": "g", "voice_states": [], "channels": [], "presences": [{ "user": null, "activities": [] }] })));
        s.fake.emit(GatewayEvent::dispatch("VOICE_STATE_UPDATE", json!({ "guild_id": "g", "user_id": "a", "channel_id": "room" })));
        flush().await;
        assert_eq!(failed(&logs), ["a gateway event (GUILD_CREATE)"]);
        assert_eq!(s.presence.channel_of("a"), Some(Some("room".into())));
        held.close().await;
    })
    .await;
}

/// "a connection that can't even be made is logged and tried again"
#[tokio::test]
async fn a_connection_that_cant_even_be_made_is_logged_and_tried_again() {
    let (app, test) = app_at(T0);
    app.scope(async || {
        let s = setup(&app, &[Attempt::Throw, Attempt::Ok], false).await;
        let held = s.gateway.hold(none());
        adjust(&test, Duration::from_secs(3)).await;
        let at: Vec<i64> = s.fake.opens.get().iter().map(|o| (o.0 - parse_ms(T0)) / 1000).collect();
        assert_eq!(at, [0, 2]);
        held.close().await;
    })
    .await;
}

// ---------------------------------------------------------------- the bot's own voice (WP8: voicelink.rs)

/// The library's side, as the Node test's `adapterCreator({ … })` callbacks: what it heard.
struct Heard(Notes<String>);

#[async_trait]
impl Library for Heard {
    async fn on_voice_state(&self, d: &Value) {
        self.0.push(format!("state {}", d["channel_id"].as_str().unwrap_or("null")));
    }
    async fn on_voice_server(&self, d: &Value) {
        self.0.push(format!("server {}", d["endpoint"].as_str().unwrap_or("null")));
    }
    fn destroy(&self) {
        self.0.push("destroyed".into());
    }
}

/// `setup`, with the real voice link in place of none.
async fn setup_linked(app: &laravel::Application) -> (Setup, Arc<VoiceLink>) {
    let s = setup(app, &[Attempt::Ok], false).await;
    let clock = (*app.resolve::<Clock>().await).clone();
    let mut config = (*app.resolve::<AppConfig>().await).clone();
    config.guild_id = "g".into();
    let link = Arc::new(VoiceLink::new(&config, clock.clone()));
    let alerts: Arc<Alerts> = app.resolve::<Alerts>().await.into();
    let gateway = Gateway::new(&config, Arc::new(s.fake.clone()), s.presence.clone(), s.channels.clone(), alerts, link.clone(), clock);
    (Setup { gateway, ..s }, link)
}

fn leave_g() -> Value {
    json!({ "op": 4, "d": { "guild_id": "g", "channel_id": null, "self_mute": false, "self_deaf": false } })
}

/// "8. startup while Discord still shows the bot in a channel: it leaves; not while a visit of its own is under way"
#[tokio::test]
async fn startup_while_discord_still_shows_the_bot_in_a_channel_it_leaves() {
    let (app, _test) = app_at(T0);
    app.scope(async || {
        let (s, link) = setup_linked(&app).await;
        let held = s.gateway.hold(none());
        flush().await;
        s.fake.emit(GatewayEvent::dispatch("READY", json!({ "user": { "id": "bot" } })));
        // a crash left the bot in a room: the fresh snapshot shows it there
        s.fake.emit(guild(json!([{ "user_id": "a", "channel_id": "lobby" }, { "user_id": "bot", "channel_id": "room" }])));
        flush().await;
        assert_eq!(s.fake.sent.get(), [leave_g()]);
        assert_eq!(link.self_channel().as_deref(), Some("room"));
        s.fake.emit(GatewayEvent::dispatch("VOICE_STATE_UPDATE", json!({ "guild_id": "g", "user_id": "bot", "channel_id": null })));
        flush().await;
        assert_eq!(link.self_channel(), None);
        // with a connection of the library's own open (a visit), a snapshot leaves it alone, and its
        // payloads go out on this connection, its voice events come back to it
        let heard = Notes::default();
        let adapter = link.adapter(Arc::new(Heard(heard.clone())));
        assert!(adapter.send_payload(json!({ "op": 4, "d": { "guild_id": "g", "channel_id": "room", "self_mute": false, "self_deaf": true } })).await);
        s.fake.emit(guild(json!([{ "user_id": "bot", "channel_id": "room" }])));
        s.fake.emit(GatewayEvent::dispatch("VOICE_STATE_UPDATE", json!({ "guild_id": "g", "user_id": "bot", "channel_id": "room", "session_id": "s" })));
        s.fake.emit(GatewayEvent::dispatch("VOICE_SERVER_UPDATE", json!({ "guild_id": "g", "token": "t", "endpoint": "voice.example" })));
        s.fake.emit(GatewayEvent::dispatch("VOICE_STATE_UPDATE", json!({ "guild_id": "g", "user_id": "a", "channel_id": "room" }))); // not the bot's
        flush().await;
        assert_eq!(s.fake.sent.len(), 2);
        assert_eq!(heard.get(), ["state room", "server voice.example"]);
        adapter.destroy();
        held.close().await;
    })
    .await;
}

/// "without a gateway the library's payloads are refused at once, and a gateway that goes tears its connection down"
#[tokio::test]
async fn without_a_gateway_the_librarys_payloads_are_refused_at_once() {
    let (app, _test) = app_at(T0);
    app.scope(async || {
        let (s, link) = setup_linked(&app).await;
        let heard = Notes::default();
        let adapter = link.adapter(Arc::new(Heard(heard.clone())));
        let payload = json!({ "op": 4, "d": { "guild_id": "g", "channel_id": "room", "self_mute": false, "self_deaf": true } });
        assert!(!adapter.send_payload(payload.clone()).await); // not connected yet
        let held = s.gateway.hold(none());
        flush().await;
        assert!(adapter.send_payload(payload.clone()).await);
        flush().await;
        held.close().await;
        assert_eq!(heard.get(), ["destroyed"]);
        assert!(!adapter.send_payload(payload).await);
        assert_eq!(s.fake.sent.len(), 1);
        link.leave().await; // nothing to leave, nothing sent
        assert_eq!(s.fake.sent.len(), 1);
    })
    .await;
}
