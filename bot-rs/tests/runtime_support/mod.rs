//! What the runtime-core tests share (WP2): a test app on Effect's TestClock, log lines, and
//! `flush` (Effect's `Effect.repeat(Effect.yieldNow, {times: 200})`).
#![allow(dead_code)]

use std::sync::Arc;

use app::clock::{Clock, TestClock, parse_ms};
use app::testing::logs::Logs;
use laravel::Application;

/// A test app (the Node test environment, no database) whose clock is a TestClock at `at`.
pub fn app_at(at: &str) -> (Application, TestClock) {
    app_with(at, &[])
}

/// The same, with variables of its own.
pub fn app_with(at: &str, env: &[(&str, &str)]) -> (Application, TestClock) {
    let app = app::testing::configure_with(&app::testing::test_env(None, env)).create();
    let (clock, test) = Clock::manual(parse_ms(at));
    app.swap(clock);
    (app, test)
}

/// Let spawned tasks catch up: TestClock moves time, not turns.
pub async fn flush() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

/// `flush`, move the clock, `flush`.
pub async fn adjust(test: &TestClock, by: std::time::Duration) {
    flush().await;
    test.advance(by).await;
    flush().await;
}

/// `flush`, set the clock, `flush`.
pub async fn set_time(test: &TestClock, at_ms: i64) {
    flush().await;
    test.set(at_ms).await;
    flush().await;
}

/// The message of each log line so far.
pub fn messages(logs: &Logs) -> Vec<String> {
    logs.lines().iter().map(|l| message(l)).collect()
}

/// What `alerts.failed(what, …)` was called with, in order (its log line: "<what> failed…").
pub fn failed(logs: &Logs) -> Vec<String> {
    logs.lines()
        .iter()
        .filter(|l| l.starts_with("level=WARN"))
        .filter_map(|l| {
            let m = message(l);
            let cut = m.find(" failed")?;
            Some(m[..cut].to_owned())
        })
        .collect()
}

fn message(line: &str) -> String {
    let rest = line.split_once("message=").map_or("", |(_, r)| r);
    if let Some(quoted) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = quoted.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        out.push(if n == 'n' { '\n' } else { n });
                    }
                }
                '"' => break,
                c => out.push(c),
            }
        }
        out
    } else {
        rest.split(' ').next().unwrap_or_default().to_owned()
    }
}

/// A shared list a stand-in writes to.
#[derive(Clone, Default)]
pub struct Notes<T>(Arc<std::sync::Mutex<Vec<T>>>);

impl<T: Clone> Notes<T> {
    pub fn push(&self, v: T) {
        self.0.lock().unwrap().push(v);
    }

    pub fn get(&self) -> Vec<T> {
        self.0.lock().unwrap().clone()
    }

    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}
