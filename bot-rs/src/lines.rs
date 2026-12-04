//! Port of `lines.ts`: what the bot says out loud (plan 03), and the text helpers other packages use
//! (`spoken_name`, `coming_line`, `clean`). The pools themselves are in [`pools`], copied from the
//! Node source by a script, character for character.
//!
//! Markup (26 Nov: "the cringe is the feature", voices.rs casts every span at random):
//!   English by default.
//!   `‹…›`        a Lithuanian span.
//!   `⟦de:…⟧`     a span in another language: de es it pl ja fr. Such a line has its English in
//!                [`TRANSLATIONS`], written in #game-night under it.
//!   `‖`          a hand-over: what follows is said by another voice, as unlike the last as possible.
//!   a leading `[slow]` `[fast]` `[whisper]` `[shout]`: how the whole line is delivered;
//!   a leading `[gemini: <direction>]`: Gemini reads the whole line that way, made ahead within its
//!     daily allowance; without a clip made in time, Edge reads it plainly.
//! Placeholders: {who} the person, {V} Vithis, {K} Koral, {L} Ieva, {game} the night's game,
//! {mins} minutes late, always written "{mins} minutes".

mod pools;

use std::sync::LazyLock;

use regex::Regex;

pub use self::pools::{EARLY, EARLY_PERSONAL, LATE, LATE_PERSONAL, LOBBY, START, TRANSLATIONS};
use crate::voices::Lang;

/// Vithis.
pub const V: &str = "306836805825593344";
/// Koral.
pub const K: &str = "212567787896307713";
/// Ieva (Lionixity).
pub const L: &str = "747902984003780651";

/// How the bot says each of us.
pub const SPOKEN_NAMES: [(&str, &str); 3] = [(V, "Vithis"), (K, "Koral"), (L, "Ieva")];
/// A stand-in player (QA) has no spoken name.
const NOBODY: &str = "you there";

/// A family for roasts.ts `draw`: every line in its bag, and the ones that fit this person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Family {
    pub all: Vec<String>,
    pub fits: Vec<String>,
}

/// `family(shared, personal, user)`.
#[must_use]
pub fn family(shared: &[&str], personal: &[(&str, &[&str])], user: &str) -> Family {
    let all = shared.iter().chain(personal.iter().flat_map(|(_, xs)| xs.iter())).map(|s| (*s).to_owned()).collect();
    let mine = personal.iter().find(|(u, _)| *u == user).map_or(&[][..], |(_, xs)| *xs);
    let fits = shared.iter().chain(mine.iter()).map(|s| (*s).to_owned()).collect();
    Family { all, fits }
}

/// How the bot says a person (`spokenName`).
#[must_use]
pub fn spoken_name(user: &str) -> &'static str {
    SPOKEN_NAMES.iter().find(|(id, _)| *id == user).map_or(NOBODY, |(_, n)| n)
}

/// 🎧 "@third, A and B are in #channel (for 🎮 **game**). Coming?": the third is pinged, the two named.
#[must_use]
pub fn coming_line(third: &str, two: &[&str], channel: &str, what: &str) -> String {
    let names: Vec<&str> = two.iter().map(|u| spoken_name(u)).collect();
    format!("🎧 <@{third}>, {} are in <#{channel}>{what}. Coming?", names.join(" and "))
}

/// JavaScript's whitespace (`\s`, `trim`): not quite Rust's (no U+0085, plus U+FEFF).
const JS_SPACE: &str = r"[\t\n\x0B\x0C\r \u{00A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]";

fn is_js_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0B' | '\x0C' | '\r' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

/// `String.prototype.trim`.
#[must_use]
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| panic!("bad pattern {pattern}: {e}"))
}

static MENTION: LazyLock<Regex> = LazyLock::new(|| re(r"<@!?([0-9]+)>"));
static CHANNEL: LazyLock<Regex> = LazyLock::new(|| re(r"<#[0-9]+>"));
static EMOJI: LazyLock<Regex> = LazyLock::new(|| re(r"<a?:[A-Za-z0-9_]+:[0-9]+>"));
static TIME: LazyLock<Regex> = LazyLock::new(|| re(r"<t:[0-9]+(:[A-Za-z0-9_])?>"));
static PICTO: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{Extended_Pictographic}\u{1F1E6}-\u{1F1FF}\u{FE0F}\u{200D}\u{20E3}]"));
static MARKDOWN: LazyLock<Regex> = LazyLock::new(|| re(r"[*_~`|>#]+"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| re(&format!("{JS_SPACE}+")));
static BEFORE_PUNCT: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"{JS_SPACE}+([.,!?:;])")));
static TAG: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"^\[(slow|fast|whisper|shout|gemini:([^\]]*))\]{JS_SPACE}*")));
static SPAN: LazyLock<Regex> = LazyLock::new(|| re(r"‹([^›]*)›|⟦([a-z]{2}):([^⟧]*)⟧"));
static WORDY: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{L}\p{N}]"));

/// Text fit to be read aloud: no emoji, no markdown, no small print, mentions as spoken names. Game
/// names come from people (the 🕹️ list), so they go through this too.
#[must_use]
pub fn clean(text: &str) -> String {
    let kept: Vec<&str> = text.split('\n').filter(|l| !l.trim_start_matches(is_js_space).starts_with("-#")).collect();
    let t = kept.join(" ");
    let t = MENTION.replace_all(&t, |c: &regex::Captures<'_>| spoken_name(&c[1]).to_owned());
    let t = CHANNEL.replace_all(&t, "the channel");
    let t = EMOJI.replace_all(&t, "");
    let t = TIME.replace_all(&t, "");
    let t = PICTO.replace_all(&t, "");
    let t = MARKDOWN.replace_all(&t, "");
    let t = SPACES.replace_all(&t, " ");
    let t = BEFORE_PUNCT.replace_all(&t, "$1");
    js_trim(&t).to_owned()
}

/// "1 minute", "12 minutes".
#[must_use]
pub fn minutes_text(mins: i64) -> String {
    if mins == 1 { "1 minute".to_owned() } else { format!("{mins} minutes") }
}

/// The values a line's placeholders take.
#[derive(Clone, Debug, Default)]
pub struct Values<'a> {
    pub who: Option<&'a str>,
    pub game: Option<&'a str>,
    pub mins: Option<i64>,
}

/// A line with its placeholders filled (still marked up).
#[must_use]
pub fn fill(line: &str, values: &Values<'_>) -> String {
    let who = match values.who {
        Some(w) if !w.is_empty() => spoken_name(w),
        _ => NOBODY,
    };
    line.replace("{mins} minutes", &minutes_text(values.mins.unwrap_or(0)))
        .replace("{who}", who)
        .replace("{V}", spoken_name(V))
        .replace("{K}", spoken_name(K))
        .replace("{L}", spoken_name(L))
        .replace("{game}", &clean(values.game.unwrap_or("")))
}

/// A span as the speech engine gets it: who, what, and how (Edge's prosody: rate and volume in
/// percent, pitch in Hz; Gemini's `style` direction). No prosody and no style is the plain voice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub voice: String,
    pub text: String,
    pub rate: Option<i64>,
    pub pitch: Option<i64>,
    pub volume: Option<i64>,
    pub style: Option<String>,
}

/// How a whole line is delivered (its leading tag).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Plain,
    Slow,
    Fast,
    Whisper,
    Shout,
}

/// A piece of a line in one language; `handover`: a new voice starts here even in the same language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub lang: Lang,
    pub text: String,
    pub handover: bool,
}

/// A parsed line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub delivery: Delivery,
    pub gemini: Option<String>,
    pub pieces: Vec<Piece>,
}

/// A filled line, split into what's said in which language, in order (an empty piece is dropped).
#[must_use]
pub fn parse(line: &str) -> Parsed {
    let mut rest = js_trim(line);
    let mut delivery = Delivery::Plain;
    let mut gemini = None;
    if let Some(tag) = TAG.captures(rest) {
        if let Some(direction) = tag.get(2) {
            gemini = Some(js_trim(direction.as_str()).to_owned());
        } else {
            delivery = match &tag[1] {
                "slow" => Delivery::Slow,
                "fast" => Delivery::Fast,
                "whisper" => Delivery::Whisper,
                _ => Delivery::Shout,
            };
        }
        rest = &rest[tag.get(0).map_or(0, |m| m.end())..];
    }
    let mut pieces = Vec::new();
    let mut handover = false;
    let mut push = |lang: Lang, raw: &str| {
        // a hand-over mark inside the stretch splits it
        for (i, part) in raw.split('‖').enumerate() {
            if i > 0 {
                handover = true;
            }
            let text = clean(part);
            if WORDY.is_match(&text) {
                pieces.push(Piece { lang, text, handover });
                handover = false;
            }
        }
    };
    let mut at = 0;
    for m in SPAN.captures_iter(rest) {
        let whole = m.get(0).expect("a match");
        push(Lang::En, &rest[at..whole.start()]);
        if let Some(lt) = m.get(1) {
            push(Lang::Lt, lt.as_str());
        } else {
            let lang = Lang::from_code(&m[2]).unwrap_or(Lang::En);
            push(lang, &m[3]);
        }
        at = whole.end();
    }
    push(Lang::En, &rest[at..]);
    Parsed { delivery, gemini, pieces }
}

/// The line as plain text, for Gemini (which reads every language itself) and for logs.
#[must_use]
pub fn plain_text(p: &Parsed) -> String {
    p.pieces.iter().map(|x| x.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// A line to say: filled, with its English filled the same way when it has a foreign span.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpokenLine {
    pub line: String,
    pub translation: Option<String>,
}

/// `spokenLine(raw, values)`.
#[must_use]
pub fn spoken_line(raw: &str, values: &Values<'_>) -> SpokenLine {
    SpokenLine { line: fill(raw, values), translation: translation_of(raw).map(|en| fill(en, values)) }
}

/// A raw line's English, if it has a foreign span.
#[must_use]
pub fn translation_of(raw: &str) -> Option<&'static str> {
    TRANSLATIONS.iter().find(|(l, _)| *l == raw).map(|(_, en)| *en)
}

/// 🔊 What #game-night shows while the bot speaks: `🔊 <room>: “<the words>”`, no markup left, names
/// as plain text; a line with a foreign span gets its English in italics underneath.
#[must_use]
pub fn spoken_post(room: &str, said: &SpokenLine) -> String {
    let words = plain_text(&parse(&said.line));
    let en = match &said.translation {
        Some(t) if !t.is_empty() => format!("\n*{}*", plain_text(&parse(t))),
        _ => String::new(),
    };
    format!("🔊 {room}: “{words}”{en}")
}

/// Moment 5, WoW Forever downtime (downtime.rs): one line when its card or its reminder goes out
/// and any of us is in voice. {when} is "30 minutes", "1 hour", "2 hours".
pub mod downtime {
    pub const SOON: &str = "Heads up: WoW servers go down for maintenance in about {when}.";
    pub const NOW: &str = "Heads up: WoW servers are down for maintenance right now.";
    pub const LATER: &str = "Heads up: Blizzard announced WoW server maintenance. Details in the news channel.";
    pub const PLAYERS: &str = "Heads up: players say the WoW servers are going down.";
    pub const REALMS: &str = "Heads up: Blizzard's status page shows WoW realms offline.";
}

/// Every pool line, in the Node test's `every` order (START, LATE, LATE_PERSONAL, LOBBY, EARLY,
/// EARLY_PERSONAL).
#[must_use]
pub fn every() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = START.to_vec();
    out.extend_from_slice(LATE);
    out.extend(LATE_PERSONAL.iter().flat_map(|(_, xs)| xs.iter().copied()));
    out.extend_from_slice(LOBBY);
    out.extend_from_slice(EARLY);
    out.extend(EARLY_PERSONAL.iter().flat_map(|(_, xs)| xs.iter().copied()));
    out
}
