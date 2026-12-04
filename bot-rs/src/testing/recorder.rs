//! The Node recorder (`bot/test/recorder.ts` and the recording half of `fx.ts`), byte for byte:
//! the canonical body and its hash, the call list's order rules, and the database dump.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::json::{js_cmp, js_number_text, json_text_sorted, write_string};
use crate::outbound::{Body, Part};

/// `hash`: the first 12 hex digits of sha1.
#[must_use]
pub fn hash(s: &str) -> String {
    hex::encode(Sha1::digest(s.as_bytes()))[..12].to_owned()
}

static FRAMES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n[ \t]+at [^\n]*").expect("regex"));

/// `canonical`: the body as JSON with every object's keys sorted and stack frames cut out of
/// strings; text that isn't JSON stays as it is.
#[must_use]
pub fn canonical(text: &str) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(v) => json_text_sorted(&strip_frames(v)),
        Err(_) => text.to_owned(),
    }
}

fn strip_frames(v: Value) -> Value {
    match v {
        Value::String(s) => Value::String(FRAMES.replace_all(&s, "").into_owned()),
        Value::Array(items) => Value::Array(items.into_iter().map(strip_frames).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, strip_frames(v))).collect()),
        other => other,
    }
}

/// `bodyText`: a body as text. A multipart form becomes `{"payload_json": <parsed>, "files[0]":
/// {file, type, bytes}}`, as the Node recorder writes it.
#[must_use]
pub fn body_text(body: Option<&Body>) -> Option<String> {
    match body? {
        Body::Text { text, .. } => Some(text.clone()),
        Body::Form(parts) => {
            let mut out = String::from("{");
            for (i, part) in parts.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match part {
                    Part::Text { name, value } => {
                        write_string(name, &mut out);
                        out.push(':');
                        if name == "payload_json" {
                            out.push_str(&serde_json::from_str::<Value>(value).map_or_else(|_| "null".into(), |v| crate::json::json_text(&v)));
                        } else {
                            write_string(value, &mut out);
                        }
                    }
                    Part::File { name, filename, mime, bytes } => {
                        write_string(name, &mut out);
                        out.push_str(":{\"file\":");
                        write_string(filename, &mut out);
                        out.push_str(",\"type\":");
                        write_string(mime, &mut out);
                        out.push_str(&format!(",\"bytes\":{}}}", bytes.len()));
                    }
                }
            }
            out.push('}');
            Some(out)
        }
    }
}

/// One outbound call as recorded.
#[derive(Clone, Debug)]
pub struct Entry {
    pub method: String,
    pub url: String,
    pub hash: String,
    /// What a POST created (its answer's `id`), for [`race_calls`].
    pub created: Option<String>,
}

impl Entry {
    #[must_use]
    pub fn line(&self) -> String {
        format!("{} {} {}", self.method, self.url, self.hash)
    }
}

static PANEL_COPIES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^PATCH https://discord\.com/api/v10/webhooks/[^/]+/[^/]+/messages/@original ").expect("regex"));
static BACKGROUND_READ: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^GET https://discord\.com/api/v10/webhooks/[^/]+/[^/]+/messages/@original -$").expect("regex"));

/// `settleOrder`: runs of panel-copy edits in URL order (stable), and the background reads of
/// `@original` after everything else.
#[must_use]
pub fn settle_order(all: &[String]) -> Vec<String> {
    let calls: Vec<&String> = all.iter().filter(|c| !BACKGROUND_READ.is_match(c)).collect();
    let reads: Vec<&String> = all.iter().filter(|c| BACKGROUND_READ.is_match(c)).collect();
    let url = |c: &str| c.split(' ').nth(1).unwrap_or("").to_owned();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < calls.len() {
        if !PANEL_COPIES.is_match(calls[i]) {
            out.push(calls[i].clone());
            i += 1;
            continue;
        }
        let mut j = i;
        while j < calls.len() && PANEL_COPIES.is_match(calls[j]) {
            j += 1;
        }
        let mut group: Vec<String> = calls[i..j].iter().map(|c| (*c).clone()).collect();
        group.sort_by(|a, b| js_cmp(&url(a), &url(b)));
        out.extend(group);
        i = j;
    }
    if !reads.is_empty() {
        out.push("-- background reads --".into());
        out.extend(reads.into_iter().cloned());
    }
    out
}

static IDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)[0-9]{3,}(?-u:\b)").expect("regex"));

/// `raceCalls`: a declared race's calls, with what was made and deleted again left out, ids
/// replaced, and sorted.
#[must_use]
pub fn race_calls(calls: &[Entry], bodies: bool) -> Vec<String> {
    let mut gone = std::collections::BTreeSet::new();
    for (i, c) in calls.iter().enumerate() {
        if c.method != "DELETE" {
            continue;
        }
        let id = c.url.rsplit('/').next().unwrap_or("");
        if let Some(made) = (0..i).find(|&j| !gone.contains(&j) && calls[j].created.as_deref() == Some(id)) {
            gone.insert(made);
            gone.insert(i);
        }
    }
    let mut out: Vec<String> = calls
        .iter()
        .enumerate()
        .filter(|(i, _)| !gone.contains(i))
        .map(|(_, c)| format!("{} {} {}", c.method, IDS.replace_all(&c.url, "<id>"), if bodies { c.hash.as_str() } else { "<body>" }))
        .collect();
    out.sort_by(|a, b| js_cmp(a, b));
    out
}

// ---------------------------------------------------------------- the database

/// `maskNow`: on `settings` and `roast_bags`, an `updated_at` within 10 minutes of the real time
/// is the database's `now()`, so it's masked; the row is written again as `JSON.stringify` writes
/// it (keys in the database's order, no spaces).
#[must_use]
pub fn mask_now(table: &str, row: &str, real_now_ms: i64) -> String {
    if table != "settings" && table != "roast_bags" {
        return row.to_owned();
    }
    let Some(mut parsed) = Ordered::parse(row) else { return row.to_owned() };
    if let Ordered::Obj(fields) = &mut parsed {
        for (k, v) in fields.iter_mut() {
            if k == "updated_at"
                && let Ordered::Str(s) = v
                && let Ok(at) = s.parse::<laravel::time::Timestamp>()
                && (at.as_millisecond() - real_now_ms).abs() < 10 * 60_000
            {
                *v = Ordered::Str("<the database's now()>".into());
            }
        }
    }
    parsed.stringify()
}

/// A JSON value that keeps its keys in order (what `JSON.parse` gives JavaScript).
#[derive(Clone, Debug)]
enum Ordered {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Ordered>),
    Obj(Vec<(String, Ordered)>),
}

impl Ordered {
    fn parse(text: &str) -> Option<Self> {
        let mut p = Parser { s: text.as_bytes(), i: 0, text };
        let v = p.value()?;
        p.ws();
        (p.i == p.s.len()).then_some(v)
    }

    fn stringify(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Num(n) => out.push_str(&js_number_text(*n)),
            Self::Str(s) => write_string(s, out),
            Self::Arr(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            Self::Obj(fields) => {
                out.push('{');
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_string(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    text: &'a str,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }

    fn value(&mut self) -> Option<Ordered> {
        self.ws();
        match *self.s.get(self.i)? {
            b'n' => self.word("null", Ordered::Null),
            b't' => self.word("true", Ordered::Bool(true)),
            b'f' => self.word("false", Ordered::Bool(false)),
            b'"' => self.string().map(Ordered::Str),
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Some(Ordered::Arr(items));
                }
                loop {
                    items.push(self.value()?);
                    self.ws();
                    match self.s.get(self.i)? {
                        b',' => self.i += 1,
                        b']' => {
                            self.i += 1;
                            return Some(Ordered::Arr(items));
                        }
                        _ => return None,
                    }
                }
            }
            b'{' => {
                self.i += 1;
                let mut fields: Vec<(String, Ordered)> = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Some(Ordered::Obj(fields));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.ws();
                    if self.s.get(self.i) != Some(&b':') {
                        return None;
                    }
                    self.i += 1;
                    let v = self.value()?;
                    // a repeated key keeps its first place and takes the last value (JSON.parse)
                    match fields.iter_mut().find(|(x, _)| *x == k) {
                        Some(slot) => slot.1 = v,
                        None => fields.push((k, v)),
                    }
                    self.ws();
                    match self.s.get(self.i)? {
                        b',' => self.i += 1,
                        b'}' => {
                            self.i += 1;
                            return Some(Ordered::Obj(fields));
                        }
                        _ => return None,
                    }
                }
            }
            _ => {
                let start = self.i;
                while self.i < self.s.len() && matches!(self.s[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    self.i += 1;
                }
                self.text[start..self.i].parse().ok().map(Ordered::Num)
            }
        }
    }

    fn word(&mut self, w: &str, v: Ordered) -> Option<Ordered> {
        self.s[self.i..].starts_with(w.as_bytes()).then(|| {
            self.i += w.len();
            v
        })
    }

    fn string(&mut self) -> Option<String> {
        let start = self.i;
        if self.s.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        while self.i < self.s.len() {
            match self.s[self.i] {
                b'\\' => self.i += 2,
                b'"' => {
                    self.i += 1;
                    return serde_json::from_str(&self.text[start..self.i]).ok();
                }
                _ => self.i += 1,
            }
        }
        None
    }
}

/// The dump of one table: `{count}:{hash of the sorted rows}`.
#[must_use]
pub fn table_digest(rows: &mut [String]) -> String {
    rows.sort_by(|a, b| js_cmp(a, b));
    format!("{}:{}", rows.len(), hash(&rows.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_sorts_keys_and_cuts_frames() {
        assert_eq!(canonical(r#"{"b":1,"a":"Error: x\n    at f (a.js:1)"}"#), r#"{"a":"Error: x","b":1}"#);
        assert_eq!(canonical("not json"), "not json");
        assert_eq!(hash(""), "da39a3ee5e6b");
    }

    #[test]
    fn a_settings_row_is_written_again_as_javascript_writes_it() {
        let row = r#"{"key": "reddit_refill", "value": {"ok": 1793927100000, "tried": 1793927100000}, "updated_at": "2026-11-06T01:05:00+00:00"}"#;
        let masked = mask_now("settings", row, 0);
        assert_eq!(masked, r#"{"key":"reddit_refill","value":{"ok":1793927100000,"tried":1793927100000},"updated_at":"2026-11-06T01:05:00+00:00"}"#);
        assert_eq!(table_digest(&mut [masked]), "1:5ea7cb991fd2");
    }

    #[test]
    fn panel_copies_go_in_url_order_and_background_reads_last() {
        let calls = vec![
            "POST https://discord.com/api/v10/x h".to_owned(),
            "GET https://discord.com/api/v10/webhooks/app/t2/messages/@original -".to_owned(),
            "PATCH https://discord.com/api/v10/webhooks/app/t2/messages/@original a".to_owned(),
            "PATCH https://discord.com/api/v10/webhooks/app/t1/messages/@original b".to_owned(),
        ];
        assert_eq!(
            settle_order(&calls),
            vec![
                "POST https://discord.com/api/v10/x h",
                "PATCH https://discord.com/api/v10/webhooks/app/t1/messages/@original b",
                "PATCH https://discord.com/api/v10/webhooks/app/t2/messages/@original a",
                "-- background reads --",
                "GET https://discord.com/api/v10/webhooks/app/t2/messages/@original -",
            ]
        );
    }
}
