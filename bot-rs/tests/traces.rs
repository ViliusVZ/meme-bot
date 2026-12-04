//! Port of `bot/test/traces.test.ts`, Phase 7, "read the traces": a tap, a minute and a card are
//! each one trace under a named root, the tap's saying what was tapped and by whom (architecture
//! §14). WP5's part is the card's trace (`GameNight.startNight`); the tap's root is WP3's
//! (interactions.rs), the minute's WP2's (jobs.rs), the token-free webhook spans WP1's (discord).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app::gamenight::GameNight;
use app::testing::{ClockMode, Harness, Options, Stub};
use tracing::field::{Field, Visit};
use tracing::instrument::WithSubscriber as _;
use tracing::span::{Attributes, Id};
use tracing::Subscriber;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;

type Root = (String, BTreeMap<String, String>);

/// The roots' names and attributes.
#[derive(Clone, Default)]
struct Roots(Arc<Mutex<Vec<Root>>>);

#[derive(Default)]
struct Fields(BTreeMap<String, String>);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Roots {
    fn on_new_span(&self, attrs: &Attributes<'_>, _id: &Id, ctx: Context<'_, S>) {
        let root = attrs.is_root() || (attrs.is_contextual() && ctx.lookup_current().is_none());
        if root {
            let mut f = Fields::default();
            attrs.record(&mut f);
            self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((attrs.metadata().name().to_owned(), f.0));
        }
    }
}

#[test]
fn traces() {
    let options = Options { discord: Some(Stub { first_id: 95000, ..Stub::default() }), clock: ClockMode::At("2026-11-10T17:00:00Z"), ..Options::default() };
    Harness::run("traces.test.json", options, async |h| {
        // (this file empties no table: the tap and the minute run as they did, their spans aside)
        h.stand_in("a tap is one trace, saying what was tapped and by whom", "WP3: interactions.rs's root span", async |s| {
            let tap = serde_json::json!({ "type": 2, "token": "tok", "data": { "name": "meme" }, "member": { "user": { "id": "a", "username": "a" } } });
            let x: Arc<app::interactions::Interactions> = s.service::<app::interactions::Interactions>().await.into();
            x.handle(&tap).await.map_err(|e| laravel::Error::msg(e.detail().to_owned()))?;
            Ok(())
        })
        .await;
        h.stand_in("a minute is one trace", "WP2: jobs.rs's root span", async |s| {
            s.service::<app::jobs::Jobs>().await.minute().await;
            Ok(())
        })
        .await;
        h.scenario("posting a card is one trace", async |s| {
            let roots = Roots::default();
            let g = (*s.service::<GameNight>().await).clone();
            let subscriber = tracing_subscriber::registry().with(roots.clone());
            async move { g.start_night(Some("a"), false, None).await }.with_subscriber(subscriber).await?;
            let got = roots.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            let want: Vec<Root> = vec![("GameNight.startNight".to_owned(), [("by".to_owned(), "a".to_owned()), ("day".to_owned(), "today".to_owned())].into())];
            assert_eq!(got, want);
            Ok(())
        })
        .await;
        h.not_ported("an interaction's token never lands in a span (its webhook calls are left out)", "WP1: discord's REST spans");
    });
}
