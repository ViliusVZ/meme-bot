//! Log capture (`h.logs`): while a scenario runs, every event on its thread is kept as one
//! logfmt-like line, `level=WARN message="…" key=value…` (Effect's `consoleLogFmt` without the
//! timestamp and fiber fields, which are never asserted on).

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt as _};

/// The lines of the running scenario.
#[derive(Clone, Default)]
pub struct Logs(Arc<Mutex<Vec<String>>>);

impl Logs {
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }

    /// Capture this thread's events until the guard is dropped.
    #[must_use]
    pub fn capture(&self) -> tracing::subscriber::DefaultGuard {
        let subscriber = tracing_subscriber::registry().with(Keep(self.clone()));
        tracing::subscriber::set_default(subscriber)
    }
}

struct Keep(Logs);

impl<S: Subscriber> Layer<S> for Keep {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        // Node's logger starts at Info (Effect's default minimum), so its recordings hold no debug lines
        if *event.metadata().level() > tracing::Level::INFO {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let mut line = format!("level={} message={}", event.metadata().level(), quote(&fields.message));
        for (k, v) in fields.rest {
            let _ = write!(line, " {k}={}", quote(&v));
        }
        self.0.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(line);
    }
}

#[derive(Default)]
struct Fields {
    message: String,
    rest: Vec<(String, String)>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_owned();
        } else {
            self.rest.push((field.name().to_owned(), value.to_owned()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.rest.push((field.name().to_owned(), format!("{value:?}")));
        }
    }
}

/// logfmt quoting: bare when it has no space, quote or `=`; else in quotes with `"` escaped.
fn quote(v: &str) -> String {
    if !v.is_empty() && !v.contains([' ', '"', '=', '\n']) {
        return v.to_owned();
    }
    format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"))
}
