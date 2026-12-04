//! Port of `bot/test/presence.test.ts` (no recording): live voice state and the channel cache
//! (presence.rs, channels.rs) on their own: which changes are reported to listeners, when lookups
//! can be trusted, and what the cache keeps.

mod runtime_support;

use std::sync::Arc;

use app::channels::Channels;
use app::clock::Clock;
use app::presence::{Activity, Presence};
use app::testing::logs::Logs;
use runtime_support::{Notes, messages};
use serde_json::json;

fn presence() -> Arc<Presence> {
    Arc::new(Presence::new(Clock::frozen(0).0))
}

fn seen(p: &Arc<Presence>) -> Notes<String> {
    let changes = Notes::default();
    let c = changes.clone();
    // dropping the subscription handle doesn't unsubscribe (as the Node one, it's an explicit call)
    let _ = p.on_change(Arc::new(move |u, from, to| {
        c.push(format!("{u}:{}->{}", from.unwrap_or("null"), to.unwrap_or("null")));
        Ok(())
    }));
    changes
}

fn states(list: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
    list.iter().map(|(u, c)| ((*u).to_owned(), Some((*c).to_owned()))).collect()
}

/// "Presence > changes before the first snapshot aren't reported, and lookups can't be trusted yet"
#[test]
fn presence_changes_before_the_first_snapshot_arent_reported_and_lookups_cant_be_trusted_yet() {
    let p = presence();
    let s = seen(&p);
    p.update("a", Some("lobby"));
    assert_eq!(s.get(), Vec::<String>::new());
    assert_eq!(p.channel_of("a"), None);
    assert!(!p.has_snapshot());
}

/// "Presence > a snapshot reports what changed while we weren't looking, then live moves are reported"
#[test]
fn presence_a_snapshot_reports_what_changed_while_we_werent_looking_then_live_moves_are_reported() {
    let p = presence();
    let s = seen(&p);
    p.snapshot(&states(&[("a", "lobby")]));
    p.snapshot(&states(&[("a", "room"), ("b", "lobby")]));
    p.update("b", None);
    p.update("b", None); // no change, no report
    assert_eq!(s.get(), ["a:null->lobby", "a:lobby->room", "b:null->lobby", "b:lobby->null"]);
    assert_eq!(p.channel_of("a"), Some(Some("room".into())));
    assert_eq!(p.channel_of("b"), Some(None));
}

/// "Presence > after a drop, lookups wait for the resume; moves replayed meanwhile still count"
#[test]
fn presence_after_a_drop_lookups_wait_for_the_resume_moves_replayed_meanwhile_still_count() {
    let p = presence();
    p.snapshot(&states(&[("a", "lobby")]));
    let s = seen(&p);
    p.invalidate();
    assert_eq!(p.channel_of("a"), None);
    assert_eq!(p.last_known("a").as_deref(), Some("lobby"));
    p.update("a", Some("room"));
    assert_eq!(s.get(), ["a:lobby->room"]);
    p.revalidate();
    assert_eq!(p.channel_of("a"), Some(Some("room".into())));
}

/// "Presence > what people play: only real changes are reported; one listener's error doesn't stop the next"
#[test]
fn presence_what_people_play_only_real_changes_are_reported_one_listeners_error_doesnt_stop_the_next() {
    let logs = Logs::default();
    let _guard = logs.capture();
    let p = presence();
    let heard: Notes<String> = Notes::default();
    let _ = p.on_playing(Arc::new(|_, _| Err("Error: boom".into())));
    let h = heard.clone();
    let _ = p.on_playing(Arc::new(move |u, names| {
        h.push(format!("{u}:{}", names.join("+")));
        Ok(())
    }));
    p.set_activities("a", &[Activity::playing("World of Warcraft"), Activity { kind: 2, name: "Spotify".into() }]);
    p.set_activities("a", &[Activity::playing("World of Warcraft")]);
    p.set_activities("a", &[]);
    assert_eq!(heard.get(), ["a:World of Warcraft", "a:"]);
    assert_eq!(p.playing("a"), Vec::<String>::new());
    assert_eq!(messages(&logs), ["playing listener failed Error: boom", "playing listener failed Error: boom"]);
}

fn room() -> serde_json::Value {
    json!({ "id": "1", "name": "R.E.P.O.", "type": 2, "position": 3, "parent_id": "voice" })
}

/// "Channels > nothing is cached before the gateway's snapshot; changes before it are ignored"
#[test]
fn channels_nothing_is_cached_before_the_gateways_snapshot_changes_before_it_are_ignored() {
    let c = Channels::default();
    c.upsert(&room());
    assert_eq!(c.cached(), None);
    c.snapshot(vec![]);
    assert_eq!(c.cached(), Some(vec![]));
}

/// "Channels > after the snapshot: created, moved and deleted channels are kept current; a drop forgets the list"
#[test]
fn channels_after_the_snapshot_created_moved_and_deleted_channels_are_kept_current_a_drop_forgets_the_list() {
    let c = Channels::default();
    c.snapshot(vec![serde_json::from_value(json!({ "id": "lobby", "name": "Lobby", "type": 2, "position": 0, "parent_id": "voice" })).unwrap()]);
    c.upsert(&room());
    c.reposition(&[("1".into(), 1.0)]);
    assert_eq!(c.cached().unwrap().iter().find(|x| x.id == "1").map(|x| x.position), Some(1.0));
    c.remove("lobby");
    assert_eq!(c.cached().unwrap().iter().map(|x| x.id.clone()).collect::<Vec<_>>(), ["1"]);
    c.invalidate();
    assert_eq!(c.cached(), None);
}
