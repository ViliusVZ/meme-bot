//! The recording comparer: a Rust test file's scenarios against the Node recording of the same
//! file (`bot/test/__recordings__/<file>.test.json`), matched by scenario name. A difference
//! fails the file unless `tests/recordings.allowed.json` lists the scenario with a reason.
//! The Rust recordings are written to `tests/__recordings__/` (always, like the Node harness),
//! so a difference can be read with a diff.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One scenario's recording (`Recording` in recorder.ts).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recording {
    pub calls: Vec<String>,
    pub db: BTreeMap<String, String>,
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The Node recordings of `file` ("alerts.test.json"), in file order.
///
/// # Panics
///
/// The file is missing or isn't a recording file.
#[must_use]
pub fn node_recordings(file: &str) -> Vec<(String, Recording)> {
    let path = root().join("../bot/test/__recordings__").join(file);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    map.into_iter()
        .map(|(k, v)| (k, serde_json::from_value(v).unwrap_or_else(|e| panic!("{file}: {e}"))))
        .collect()
}

/// The declared differences: `{ "<file>": { "<scenario>": "reason" } }`.
#[must_use]
pub fn allowed() -> BTreeMap<String, BTreeMap<String, String>> {
    let path = root().join("tests/recordings.allowed.json");
    let Ok(text) = std::fs::read_to_string(&path) else { return BTreeMap::new() };
    let all: BTreeMap<String, serde_json::Value> = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    all.into_iter()
        .filter(|(k, _)| !k.starts_with('+') && !k.starts_with('_'))
        .map(|(k, v)| (k, serde_json::from_value(v).unwrap_or_else(|e| panic!("recordings.allowed.json › {e}"))))
        .collect()
}

/// Write the Rust recordings of a file, in the Node file's format (`JSON.stringify(_, null, 1)`).
pub fn write_rust_recordings(file: &str, recordings: &[(String, Recording)]) {
    let dir = root().join("tests/__recordings__");
    let _ = std::fs::create_dir_all(&dir);
    let mut out = String::from("{");
    for (i, (name, r)) in recordings.iter().enumerate() {
        out.push_str(if i == 0 { "\n" } else { ",\n" });
        out.push(' ');
        crate::json::write_string(name, &mut out);
        out.push_str(": {\n  \"calls\": [");
        for (j, c) in r.calls.iter().enumerate() {
            out.push_str(if j == 0 { "\n   " } else { ",\n   " });
            crate::json::write_string(c, &mut out);
        }
        out.push_str(if r.calls.is_empty() { "],\n  \"db\": {" } else { "\n  ],\n  \"db\": {" });
        for (j, (t, d)) in r.db.iter().enumerate() {
            out.push_str(if j == 0 { "\n   " } else { ",\n   " });
            crate::json::write_string(t, &mut out);
            out.push_str(": ");
            crate::json::write_string(d, &mut out);
        }
        out.push_str(if r.db.is_empty() { "}\n }" } else { "\n  }\n }" });
    }
    out.push_str(if recordings.is_empty() { "}\n" } else { "\n}\n" });
    let _ = std::fs::write(dir.join(file), out);
}

/// What became of one Node scenario.
#[derive(Clone, Debug)]
pub enum Outcome {
    /// Ported and the same.
    Same,
    /// Ported, different, and declared.
    Declared { reason: String },
    /// Ported and different: fails the file.
    Different { node: Recording, rust: Recording },
    /// Ported, but the Node file has no such scenario.
    Unknown,
    /// Not ported yet: by whom or why.
    NotPorted { why: String },
    /// Not replayed; its database writes are written directly so later scenarios can run.
    StandIn { why: String },
    /// Ported; its test failed before the recording.
    Failed { error: String },
}

/// The file's report: every Node scenario with its outcome, and whether the file passes.
#[must_use]
pub fn report(file: &str, outcomes: &[(String, Outcome)]) -> (String, bool) {
    let mut ok = true;
    let mut text = String::new();
    let (mut same, mut declared, mut not_ported, mut stand_ins) = (0, 0, 0, 0);
    for (name, outcome) in outcomes {
        match outcome {
            Outcome::Same => same += 1,
            Outcome::Declared { reason } => {
                declared += 1;
                text.push_str(&format!("  declared: {name}\n    {reason}\n"));
            }
            Outcome::NotPorted { why } => {
                not_ported += 1;
                text.push_str(&format!("  not ported: {name} ({why})\n"));
            }
            Outcome::StandIn { why } => {
                stand_ins += 1;
                text.push_str(&format!("  stand-in: {name} ({why})\n"));
            }
            Outcome::Different { node, rust } => {
                ok = false;
                text.push_str(&format!("  DIFFERENT: {name}\n{}", diff(node, rust)));
            }
            Outcome::Unknown => {
                ok = false;
                text.push_str(&format!("  NO SUCH NODE SCENARIO: {name}\n"));
            }
            Outcome::Failed { error } => {
                ok = false;
                text.push_str(&format!("  FAILED: {name}\n    {error}\n"));
            }
        }
    }
    let head = format!("{file}: {same} same, {declared} declared, {not_ported} not ported, {stand_ins} stand-ins, of {} Node scenarios\n", outcomes.len());
    (head + &text, ok)
}

fn diff(node: &Recording, rust: &Recording) -> String {
    let mut out = String::new();
    if node.calls != rust.calls {
        out.push_str("    calls (node | rust):\n");
        let n = node.calls.len().max(rust.calls.len());
        for i in 0..n {
            let a = node.calls.get(i).map_or("", String::as_str);
            let b = rust.calls.get(i).map_or("", String::as_str);
            let mark = if a == b { " " } else { "≠" };
            out.push_str(&format!("    {mark} {a}\n    {mark} {b}\n"));
        }
    }
    if node.db != rust.db {
        out.push_str(&format!("    db node: {:?}\n    db rust: {:?}\n", node.db, rust.db));
    }
    out
}

/// What the harness really ran for `file`, for the parity scoreboard (`scripts/parity.py`):
/// `target/parity/<file>`, one entry per Node or Rust scenario with its outcome and reason.
pub fn write_outcomes(file: &str, outcomes: &[(String, Outcome)]) {
    let rows: Vec<serde_json::Value> = outcomes
        .iter()
        .map(|(name, o)| {
            let (kind, why) = match o {
                Outcome::Same => ("same", String::new()),
                Outcome::Declared { reason } => ("declared", reason.clone()),
                Outcome::Different { .. } => ("different", String::new()),
                Outcome::Unknown => ("unknown", String::new()),
                Outcome::NotPorted { why } => ("not ported", why.clone()),
                Outcome::StandIn { why } => ("stand-in", why.clone()),
                Outcome::Failed { error } => ("failed", error.clone()),
            };
            serde_json::json!({ "scenario": name, "outcome": kind, "why": why })
        })
        .collect();
    let dir = root().join("target/parity");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(file), serde_json::to_string_pretty(&rows).unwrap_or_default());
}

/// The path of a file under the crate (for messages).
#[must_use]
pub fn path(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}
