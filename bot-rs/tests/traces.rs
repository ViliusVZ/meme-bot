//! Port of `bot/test/traces.test.ts`, Phase 7, "read the traces": a tap, a minute and a card are
//! each one trace under a named root, the tap's saying what was tapped and by whom (architecture
//! §14): `Interactions.handle` (interactions.rs), `minute` (jobs.rs), `GameNight.startNight`; and an
//! interaction's token never lands in a span (discord/rest.rs's webhook spans).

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

/// The roots' names and attributes (and every span's, in `.1`).
#[derive(Clone, Default)]
struct Roots(Arc<Mutex<Vec<Root>>>, Arc<Mutex<Vec<Root>>>);

impl Roots {
    fn roots(&self) -> Vec<Root> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn all(&self) -> Vec<Root> {
        self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Run `work` under a subscriber that keeps its spans.
    async fn of<T>(&self, work: impl Future<Output = T>) -> T {
        work.with_subscriber(tracing_subscriber::registry().with(self.clone())).await
    }
}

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
        let mut f = Fields::default();
        attrs.record(&mut f);
        let span = (attrs.metadata().name().to_owned(), f.0);
        if root {
            self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(span.clone());
        }
        self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(span);
    }

    fn on_record(&self, id: &Id, values: &tracing::span::Record<'_>, ctx: Context<'_, S>) {
        // a field recorded later (the tap's `tapped`, `by`): onto the root it belongs to
        let Some(span) = ctx.span(id) else { return };
        let mut f = Fields::default();
        values.record(&mut f);
        let name = span.name();
        let is_root = span.parent().is_none();
        let mut lists = vec![self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner)];
        if is_root {
            lists.push(self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        }
        for list in &mut lists {
            if let Some((_, fields)) = list.iter_mut().rev().find(|(n, _)| n == name) {
                fields.extend(f.0.clone());
            }
        }
    }
}

#[test]
fn traces() {
    let options = Options { discord: Some(Stub { first_id: 95000, ..Stub::default() }), clock: ClockMode::At("2026-11-10T17:00:00Z"), ..Options::default() };
    Harness::run("traces.test.json", options, async |h| {
        // (this file empties no table: the tap and the minute run as they did, their spans aside)
        h.scenario("a tap is one trace, saying what was tapped and by whom", async |s| {
            let tap = serde_json::json!({ "type": 2, "token": "tok", "data": { "name": "meme" }, "member": { "user": { "id": "a", "username": "a" } } });
            let x: Arc<app::interactions::Interactions> = s.service::<app::interactions::Interactions>().await.into();
            let roots = Roots::default();
            roots.of(x.handle(&tap)).await.map_err(|e| laravel::Error::msg(e.detail().to_owned()))?;
            let want: Vec<Root> = vec![("Interactions.handle".to_owned(), [("by".to_owned(), "a".to_owned()), ("tapped".to_owned(), "/meme".to_owned())].into())];
            assert_eq!(roots.roots(), want);
            Ok(())
        })
        .await;
        h.scenario("a minute is one trace", async |s| {
            let jobs = s.service::<app::jobs::Jobs>().await;
            let roots = Roots::default();
            roots.of(jobs.minute()).await;
            let names: Vec<String> = roots.roots().into_iter().map(|(n, _)| n).collect();
            assert_eq!(names, ["minute"]);
            Ok(())
        })
        .await;
        h.scenario("posting a card is one trace", async |s| {
            let roots = Roots::default();
            let g = (*s.service::<GameNight>().await).clone();
            roots.of(async move { g.start_night(Some("a"), false, None).await }).await?;
            let got = roots.roots();
            let want: Vec<Root> = vec![("GameNight.startNight".to_owned(), [("by".to_owned(), "a".to_owned()), ("day".to_owned(), "today".to_owned())].into())];
            assert_eq!(got, want);
            Ok(())
        })
        .await;
        h.scenario("an interaction's token never lands in a span (its webhook calls are left out)", async |s| {
            let discord = s.service::<dyn app::discord::DiscordApi>().await;
            let roots = Roots::default();
            roots.of(discord.edit_original("tok-secret", serde_json::json!({ "content": "x" }))).await;
            let spans = roots.all();
            assert!(!spans.is_empty());
            assert_eq!(spans.iter().filter(|s| format!("{s:?}").contains("tok-secret")).count(), 0, "{spans:?}");
            Ok(())
        })
        .await;
    });
}
