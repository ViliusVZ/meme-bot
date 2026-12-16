//! Port of `newsfeeds.ts`: where the WoW news (and, since Nov 2026, the meme pool) comes from.
//! Reddit's public feeds read as RSS (Atom), its old embed widget (a bridge), or our Devvit app's
//! API, chosen by `REDDIT_SOURCE`. The feeds and the widget allow about one request a minute from
//! the server, so every request waits its turn, process-wide, and at least `newsRedditGapMs`
//! (65 s) after the one before ended ([`RedditNews`]).
//!
//! The parsers copy `fast-xml-parser` 5.12 as the Node bot configures it ([`xml`]): each text piece
//! trimmed, entities decoded once (XML's, common HTML's, currency signs, numeric), pieces joined
//! without a separator. [`js`] holds the JavaScript string rules the texts are cut and compared by
//! (UTF-16 lengths, `trim`, `Date.parse`).

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::clock::Clock;
use crate::config::{AppConfig, RedditSource};
use crate::outbound::{Outbound, Request};

pub const REDDIT: &str = "https://www.reddit.com";
const UA: &str = "meme-bot/3.0 (the WoW news of a three-person Discord server; https://github.com/ViliusVZ/meme-bot)";
const TIMEOUT: Duration = Duration::from_secs(20);
const DEVVIT_TIMEOUT: Duration = Duration::from_secs(30);
/// A post's own text, at most this long.
const BODY: usize = 4000;
/// One comment, at most this long.
const COMMENT: usize = 600;

// ---------------------------------------------------------------- JavaScript's string rules

/// The JavaScript string operations the Node code relies on, on UTF-16 code units.
pub mod js {
    /// `s.length`.
    #[must_use]
    pub fn len(s: &str) -> usize {
        s.encode_utf16().count()
    }

    /// `s.slice(0, n)`: the first `n` UTF-16 units (a surrogate pair is never split: Node would
    /// keep half of it, which Discord shows as a broken character).
    #[must_use]
    pub fn cut(s: &str, n: usize) -> String {
        let mut units = 0;
        for (i, c) in s.char_indices() {
            units += c.len_utf16();
            if units > n {
                return s[..i].to_owned();
            }
        }
        s.to_owned()
    }

    /// `s.trim()`: JavaScript's white space (Unicode's, and the BOM).
    #[must_use]
    pub fn trim(s: &str) -> &str {
        s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
    }

    /// `Date.parse` for the shapes the feeds use (ISO 8601 with a zone, RFC 2822 "Thu, 12 Nov
    /// 2026 14:35:00 GMT"), in milliseconds; `None` is NaN.
    #[must_use]
    pub fn date_parse(s: &str) -> Option<i64> {
        let s = trim(s);
        if let Ok(ts) = s.parse::<jiff::Timestamp>() {
            return Some(ts.as_millisecond());
        }
        if let Ok(zoned) = jiff::fmt::rfc2822::parse(s) {
            return Some(zoned.timestamp().as_millisecond());
        }
        // "2026-11-04" alone is midnight UTC
        if let Ok(date) = s.parse::<jiff::civil::Date>() {
            return jiff::tz::TimeZone::UTC.to_timestamp(date.to_datetime(jiff::civil::Time::midnight())).ok().map(jiff::Timestamp::as_millisecond);
        }
        None
    }

    /// `Math.floor(Date.parse(s) / 1000)`.
    #[must_use]
    pub fn unix(s: &str) -> Option<i64> {
        date_parse(s).map(|ms| ms.div_euclid(1000))
    }

    /// `String.fromCodePoint(n)`, or `None` where Node would throw.
    #[must_use]
    pub fn from_code_point(n: u64) -> Option<char> {
        u32::try_from(n).ok().and_then(char::from_u32)
    }
}

// ---------------------------------------------------------------- fast-xml-parser, as configured

/// A lenient XML reader with `fast-xml-parser`'s value rules.
pub mod xml {
    use super::js;

    /// How the parser is configured.
    #[derive(Clone, Copy, Debug)]
    pub struct Options {
        /// `ignoreAttributes: false`.
        pub attributes: bool,
        /// `parseTagValue` (the default, true): a number's text becomes the number (its `String`).
        pub numbers: bool,
    }

    /// An element: its attributes (when kept) and its children in order.
    #[derive(Clone, Debug, Default)]
    pub struct Element {
        pub name: String,
        pub attrs: Vec<(String, String)>,
        pub kids: Vec<Kid>,
    }

    #[derive(Clone, Debug)]
    pub enum Kid {
        El(Element),
        Text(String),
    }

    impl Element {
        /// The children named `name` (`obj[name]`, flattened).
        pub fn all<'a, 'n>(&'a self, name: &'n str) -> impl Iterator<Item = &'a Element> + use<'a, 'n> {
            self.kids.iter().filter_map(move |k| match k {
                Kid::El(e) if e.name == name => Some(e),
                _ => None,
            })
        }

        #[must_use]
        pub fn first(&self, name: &str) -> Option<&Element> {
            self.all(name).next()
        }

        /// The joined text pieces (`#text`), if any.
        #[must_use]
        pub fn text(&self) -> Option<String> {
            let mut out: Option<String> = None;
            for k in &self.kids {
                if let Kid::Text(t) = k {
                    out.get_or_insert_with(String::new).push_str(t);
                }
            }
            out
        }

        /// The compressed value is an object (attributes, or child elements), not plain text.
        #[must_use]
        pub fn is_object(&self) -> bool {
            !self.attrs.is_empty() || self.kids.iter().any(|k| matches!(k, Kid::El(_)))
        }

        /// `String(value)` of this element's compressed value: its text, "" when empty, or
        /// "[object Object]".
        #[must_use]
        pub fn js_string(&self) -> String {
            if self.is_object() {
                return "[object Object]".into();
            }
            self.text().unwrap_or_default()
        }

        /// An attribute's value.
        #[must_use]
        pub fn attr(&self, name: &str) -> Option<&str> {
            self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
        }
    }

    /// `String(obj[name] ?? "")`: absent is "", one element its value, several joined by ",".
    #[must_use]
    pub fn js_string_of(parent: &Element, name: &str) -> String {
        parent.all(name).map(Element::js_string).collect::<Vec<_>>().join(",")
    }

    /// `obj[name] ?? fallback` as a string, `None` when both are absent.
    #[must_use]
    pub fn value_of(parent: &Element, name: &str) -> Option<String> {
        parent.first(name).is_some().then(|| js_string_of(parent, name))
    }

    /// The document: a root holding the top-level elements. Never fails: what can't be read
    /// is left out (fast-xml-parser throws on some broken documents; the readers then had no
    /// posts either).
    #[must_use]
    pub fn parse(xml: &str, options: Options) -> Element {
        let mut stack: Vec<Element> = vec![Element::default()];
        let mut text = String::new();
        let bytes = xml.as_bytes();
        let mut i = 0;
        while i < xml.len() {
            if bytes[i] != b'<' {
                let next = xml[i..].find('<').map_or(xml.len(), |n| i + n);
                text.push_str(&xml[i..next]);
                i = next;
                continue;
            }
            let rest = &xml[i..];
            if rest.starts_with("<?") {
                save(&mut text, &mut stack, options);
                i = rest.find("?>").map_or(xml.len(), |n| i + n + 2);
            } else if rest.starts_with("<!--") {
                save(&mut text, &mut stack, options);
                i = rest.find("-->").map_or(xml.len(), |n| i + n + 3);
            } else if rest.starts_with("<![CDATA[") {
                save(&mut text, &mut stack, options);
                let end = rest.find("]]>").unwrap_or(rest.len());
                let raw = &rest[9..end.max(9)];
                let top = stack.last_mut().expect("the root");
                top.kids.push(Kid::Text(if options.numbers { number_text(raw) } else { raw.to_owned() }));
                i = (i + end + 3).min(xml.len());
            } else if rest.starts_with("<!") {
                save(&mut text, &mut stack, options);
                i = rest.find('>').map_or(xml.len(), |n| i + n + 1);
            } else if rest.starts_with("</") {
                save(&mut text, &mut stack, options);
                let end = rest.find('>').unwrap_or(rest.len());
                let name = rest[2..end].trim();
                // close up to the matching element (a stray closing tag is ignored)
                if let Some(at) = stack.iter().rposition(|e| e.name == name)
                    && at > 0
                {
                    while stack.len() > at {
                        let done = stack.pop().expect("an element");
                        stack.last_mut().expect("its parent").kids.push(Kid::El(done));
                    }
                }
                i = (i + end + 1).min(xml.len());
            } else {
                let end = tag_end(rest);
                let inner = &rest[1..end];
                save(&mut text, &mut stack, options);
                let (inner, closed) = match inner.strip_suffix('/') {
                    Some(x) => (x, true),
                    None => (inner, false),
                };
                let name_end = inner.find(|c: char| c.is_whitespace()).unwrap_or(inner.len());
                let name = inner[..name_end].to_owned();
                let attrs = if options.attributes { attributes(&inner[name_end..]) } else { Vec::new() };
                let el = Element { name, attrs, kids: Vec::new() };
                if closed {
                    stack.last_mut().expect("the root").kids.push(Kid::El(el));
                } else {
                    stack.push(el);
                }
                i = (i + end + 1).min(xml.len());
            }
        }
        save(&mut text, &mut stack, options);
        while stack.len() > 1 {
            let done = stack.pop().expect("an element");
            stack.last_mut().expect("its parent").kids.push(Kid::El(done));
        }
        stack.pop().expect("the root")
    }

    /// Where a tag ends: its `>`, outside quoted attribute values.
    fn tag_end(rest: &str) -> usize {
        let mut quote: Option<char> = None;
        for (i, c) in rest.char_indices().skip(1) {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => quote = Some(c),
                (None, '>') => return i,
                _ => {}
            }
        }
        rest.len()
    }

    /// `([^\s=]+)\s*(=\s*(['"])([\s\S]*?)\3)?`: valued attributes, trimmed and decoded.
    fn attributes(s: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let chars: Vec<(usize, char)> = s.char_indices().collect();
        let mut k = 0;
        while k < chars.len() {
            if chars[k].1.is_whitespace() || chars[k].1 == '=' {
                k += 1;
                continue;
            }
            let start = chars[k].0;
            while k < chars.len() && !chars[k].1.is_whitespace() && chars[k].1 != '=' {
                k += 1;
            }
            let name = s[start..chars.get(k).map_or(s.len(), |c| c.0)].to_owned();
            let mut j = k;
            while j < chars.len() && chars[j].1.is_whitespace() {
                j += 1;
            }
            if j < chars.len() && chars[j].1 == '=' {
                j += 1;
                while j < chars.len() && chars[j].1.is_whitespace() {
                    j += 1;
                }
                if j < chars.len() && (chars[j].1 == '"' || chars[j].1 == '\'') {
                    let q = chars[j].1;
                    let vstart = chars.get(j + 1).map_or(s.len(), |c| c.0);
                    if let Some(len) = s[vstart..].find(q) {
                        let value = decode(js::trim(&s[vstart..vstart + len]));
                        out.push((name, value));
                        let vend = vstart + len + q.len_utf8();
                        k = chars.iter().position(|c| c.0 >= vend).unwrap_or(chars.len());
                        continue;
                    }
                }
            }
            // a name without a value: not kept (allowBooleanAttributes: false)
        }
        out
    }

    /// The text collected so far becomes a piece of the open element (trimmed, decoded).
    fn save(text: &mut String, stack: &mut [Element], options: Options) {
        if text.is_empty() {
            return;
        }
        let piece = js::trim(text);
        if !piece.is_empty() {
            let decoded = decode(piece);
            let value = if options.numbers { number_text(&decoded) } else { decoded };
            stack.last_mut().expect("the root").kids.push(Kid::Text(value));
        }
        text.clear();
    }

    const NAMED: &[(&str, &str)] = &[
        ("amp", "&"),
        ("apos", "'"),
        ("gt", ">"),
        ("lt", "<"),
        ("quot", "\""),
        ("nbsp", "\u{a0}"),
        ("copy", "\u{a9}"),
        ("reg", "\u{ae}"),
        ("trade", "\u{2122}"),
        ("mdash", "\u{2014}"),
        ("ndash", "\u{2013}"),
        ("hellip", "\u{2026}"),
        ("laquo", "\u{ab}"),
        ("raquo", "\u{bb}"),
        ("lsquo", "\u{2018}"),
        ("rsquo", "\u{2019}"),
        ("ldquo", "\u{201c}"),
        ("rdquo", "\u{201d}"),
        ("bull", "\u{2022}"),
        ("para", "\u{b6}"),
        ("sect", "\u{a7}"),
        ("deg", "\u{b0}"),
        ("frac12", "\u{bd}"),
        ("frac14", "\u{bc}"),
        ("frac34", "\u{be}"),
        ("cent", "¢"),
        ("pound", "£"),
        ("curren", "¤"),
        ("yen", "¥"),
        ("euro", "€"),
        ("dollar", "$"),
        ("fnof", "ƒ"),
        ("inr", "₹"),
        ("af", "؋"),
        ("birr", "ብር"),
        ("peso", "₱"),
        ("rub", "₽"),
        ("won", "₩"),
        ("yuan", "¥"),
        ("cedil", "¸"),
    ];

    /// `@nodable/entities` `decode`: one pass, `&name;` and `&#n;`/`&#xh;`, unknown ones kept.
    #[must_use]
    pub fn decode(s: &str) -> String {
        if !s.contains('&') {
            return s.to_owned();
        }
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(at) = rest.find('&') {
            out.push_str(&rest[..at]);
            let tail = &rest[at..];
            // ';' within 32 characters of '&'
            let semi = tail.char_indices().take(34).skip(1).find(|(_, c)| *c == ';').map(|(i, _)| i);
            let replaced = semi.and_then(|semi| {
                let token = &tail[1..semi];
                if token.is_empty() {
                    return None;
                }
                let value = if let Some(num) = token.strip_prefix('#') {
                    let cp = match num.strip_prefix(['x', 'X']) {
                        Some(hex) => parse_int(hex, 16),
                        None => parse_int(num, 10),
                    }?;
                    if cp == 0 || cp > 0x10_ffff {
                        return None;
                    }
                    js::from_code_point(cp)?.to_string()
                } else {
                    NAMED.iter().find(|(n, _)| *n == token)?.1.to_owned()
                };
                Some((value, semi))
            });
            match replaced {
                Some((value, semi)) => {
                    out.push_str(&value);
                    rest = &tail[semi + 1..];
                }
                None => {
                    out.push('&');
                    rest = &tail[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }

    /// `parseInt`: leading digits of the radix.
    fn parse_int(s: &str, radix: u32) -> Option<u64> {
        let digits: String = s.chars().take_while(|c| c.is_digit(radix)).collect();
        if digits.is_empty() {
            return None;
        }
        u64::from_str_radix(&digits, radix).ok()
    }

    /// `parseValue` with `parseTagValue`: a number's text as `String(number)`; anything else as is.
    #[must_use]
    pub fn number_text(s: &str) -> String {
        static NUMBER: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$").expect("a regex"));
        static HEX: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"^0[xX][0-9a-fA-F]+$").expect("a regex"));
        if HEX.is_match(s) {
            return u64::from_str_radix(&s[2..], 16).map_or_else(|_| s.to_owned(), |n| crate::json::js_number_text(n as f64));
        }
        if NUMBER.is_match(s) {
            // a number too long to survive as one stays text
            if let Ok(x) = s.parse::<f64>()
                && x.is_finite()
                && (s.trim_start_matches(['+', '-']).len() < 16 || s.contains(['e', 'E', '.']))
            {
                return crate::json::js_number_text(x);
            }
        }
        s.to_owned()
    }
}

// ---------------------------------------------------------------- text out of HTML

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid regex")
}

/// Leftover HTML entities inside the (already XML-decoded) text, replaced one kind after another
/// as `unescape` does (`&amp;` last).
#[must_use]
pub fn unescape(s: &str) -> String {
    static DEC: LazyLock<Regex> = LazyLock::new(|| re(r"&#([0-9]+);"));
    static HEX: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)&#x([0-9a-f]+);"));
    let code = |caps: &regex::Captures<'_>, radix: u32| {
        u64::from_str_radix(&caps[1], radix).ok().and_then(js::from_code_point).map_or_else(|| caps[0].to_owned(), |c| c.to_string())
    };
    let s = DEC.replace_all(s, |c: &regex::Captures<'_>| code(c, 10));
    let s = HEX.replace_all(&s, |c: &regex::Captures<'_>| code(c, 16));
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// HTML as plain text: comments, scripts and styles out, tags out, entities decoded, white
/// space squeezed.
#[must_use]
pub fn plain(html: &str) -> String {
    static COMMENT: LazyLock<Regex> = LazyLock::new(|| re(r"<!--[\s\S]*?-->"));
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)<script[\s\S]*?</script>|<style[\s\S]*?</style>"));
    static TAG: LazyLock<Regex> = LazyLock::new(|| re(r"<[^>]+>"));
    static SPACE: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
    let s = COMMENT.replace_all(html, " ");
    let s = SCRIPT.replace_all(&s, " ");
    let s = TAG.replace_all(&s, " ");
    let s = unescape(&s);
    js::trim(&SPACE.replace_all(&s, " ")).to_owned()
}

// ---------------------------------------------------------------- the feeds

/// One post of a listing, as the source gives it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Listed {
    /// t3_…
    pub id: String,
    pub title: String,
    /// The thread.
    pub link: String,
    /// Where the post points: an article, an image; "" for a text post.
    pub url: String,
    /// Its own text (plain, cut).
    pub body: String,
    /// Unix seconds.
    pub created: i64,
    /// 1-based, in the listing's order.
    pub rank: i64,
    pub removed: bool,
    /// Without u/ (only the Devvit API gives it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

/// A thread: the post, and its comments in Reddit's top order; `times`: when each was posted.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub post: Option<Listed>,
    pub comments: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub times: Option<Vec<i64>>,
}

/// Which listing of a subreddit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listing {
    Day,
    Hot,
    Week,
    Month,
}

impl Listing {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Hot => "hot",
            Self::Week => "week",
            Self::Month => "month",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Day => "top/.rss?t=day&limit=25",
            Self::Hot => "hot/.rss?limit=25",
            Self::Week => "top/.rss?t=week&limit=100",
            Self::Month => "top/.rss?t=month&limit=100",
        }
    }

    fn embed(self) -> Option<&'static str> {
        match self {
            Self::Day => Some("top/.embed?limit=25&t=day"),
            Self::Hot => Some("hot/.embed?limit=25"),
            Self::Week => Some("top/.embed?limit=100&t=week"),
            // only for the subreddits' levels, which keep their last learned value meanwhile
            Self::Month => None,
        }
    }
}

fn bare(id: &str) -> &str {
    id.strip_prefix("t3_").unwrap_or(id)
}

#[must_use]
pub fn listing_url(sub: &str, kind: Listing) -> String {
    format!("{REDDIT}/r/{sub}/{}", kind.path())
}

#[must_use]
pub fn thread_url(sub: &str, id: &str) -> String {
    format!("{REDDIT}/r/{sub}/comments/{}/.rss?sort=top&limit=60", bare(id))
}

#[must_use]
pub fn embed_listing_url(sub: &str, kind: Listing) -> Option<String> {
    kind.embed().map(|p| format!("{REDDIT}/r/{sub}/{p}"))
}

#[must_use]
pub fn embed_thread_url(sub: &str, id: &str) -> String {
    format!("{REDDIT}/r/{sub}/comments/{}/.embed?limit=60&sort=top", bare(id))
}

const FEED_OPTIONS: xml::Options = xml::Options { attributes: true, numbers: false };

fn entries(xml_text: &str) -> Vec<xml::Element> {
    let doc = xml::parse(xml_text, FEED_OPTIONS);
    doc.first("feed").map(|f| f.all("entry").cloned().collect()).unwrap_or_default()
}

/// `text(n)`: an object's `#text` (or ""), a value as it is, nothing as "".
fn text_of(e: &xml::Element, name: &str) -> String {
    e.first(name).and_then(xml::Element::text).unwrap_or_default()
}

/// The first link's `href`.
fn href(e: &xml::Element) -> String {
    e.all("link").find_map(|l| l.attr("href").filter(|h| !h.is_empty())).unwrap_or_default().to_owned()
}

fn id_of(e: &xml::Element) -> String {
    xml::js_string_of(e, "id")
}

/// `published ?? updated`, in unix seconds (`None`: NaN).
fn created_of(e: &xml::Element) -> Option<i64> {
    let when = xml::value_of(e, "published").or_else(|| xml::value_of(e, "updated")).unwrap_or_default();
    js::unix(&when)
}

static REMOVED: LazyLock<Regex> = LazyLock::new(|| re(r"^\[(removed|deleted)\]$"));

/// A post's entry: its own text sits in the `md` block, its target in the `[link]` anchor.
fn post(e: &xml::Element, rank: i64) -> (Listed, Option<i64>) {
    static MD: LazyLock<Regex> = LazyLock::new(|| re(r#"<div class="md">([\s\S]*?)</div>\s*<!-- SC_ON -->"#));
    static TARGET: LazyLock<Regex> = LazyLock::new(|| re(r#"<a href="([^"]+)">\[link\]</a>"#));
    let html = text_of(e, "content");
    let md = MD.captures(&html).map(|c| c[1].to_owned()).unwrap_or_default();
    let link = href(e);
    let target = unescape(&TARGET.captures(&html).map(|c| c[1].to_owned()).unwrap_or_default());
    let body = plain(&md);
    let created = created_of(e);
    let listed = Listed {
        id: id_of(e),
        title: js::trim(&unescape(&text_of(e, "title"))).to_owned(),
        url: if target == link { String::new() } else { target },
        link,
        removed: REMOVED.is_match(&body),
        body: js::cut(&body, BODY),
        created: created.unwrap_or(0),
        rank,
        author: None,
    };
    (listed, created)
}

/// A listing's posts, in its order (comments and anything that isn't a post skipped).
#[must_use]
pub fn parse_listing(xml_text: &str) -> Vec<Listed> {
    entries(xml_text)
        .iter()
        .filter(|e| id_of(e).starts_with("t3_"))
        .enumerate()
        .map(|(i, e)| post(e, i as i64 + 1))
        .filter(|(p, created)| !p.title.is_empty() && !p.link.is_empty() && created.is_some())
        .map(|(p, _)| p)
        .collect()
}

/// A thread's feed: the post first, then its comments (plain text, cut; empty ones skipped).
#[must_use]
pub fn parse_thread(xml_text: &str) -> Thread {
    let all = entries(xml_text);
    let first = all.iter().find(|e| id_of(e).starts_with("t3_"));
    let mut comments = Vec::new();
    let mut times = Vec::new();
    for e in all.iter().filter(|e| id_of(e).starts_with("t1_")) {
        let text = js::cut(&plain(&text_of(e, "content")), COMMENT);
        if text.is_empty() || REMOVED.is_match(&text) {
            continue;
        }
        times.push(created_of(e).unwrap_or(0));
        comments.push(text);
    }
    Thread { post: first.map(|e| post(e, 1).0), comments, times: Some(times) }
}

/// Reddit answered a feed with something other than 200, or the request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedFailure {
    /// `RedditFeedError`: 429 (the minute's request is used), 403 (refused), 501 (no such listing).
    Status { url: String, status: u16 },
    /// Reddit itself (not our Devvit app) said 403: since 15 Dec it refuses every logged-out
    /// request. Shown and counted as `Status` 403; only the owner's DM tells it apart.
    Refused { url: String },
    /// No answer.
    Network(String),
    Timeout,
    /// The Devvit app's answer wasn't the shape we read.
    Shape(String),
}

impl FeedFailure {
    /// The status, where the failure has one (`"status" in e`).
    #[must_use]
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            Self::Refused { .. } => Some(403),
            _ => None,
        }
    }

    /// Reddit refusing us with 403 (the embed widget or the public feeds, never the Devvit API):
    /// logged, never DMed. The owner knows; a DM every few hours helps nobody (16 Dec).
    #[must_use]
    pub const fn refused_by_reddit(&self) -> bool {
        matches!(self, Self::Refused { .. })
    }
}

impl std::fmt::Display for FeedFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Status { url, status } => write!(f, "{} -> {status}", url.replacen(REDDIT, "reddit", 1)),
            Self::Refused { url } => write!(f, "{} -> 403", url.replacen(REDDIT, "reddit", 1)),
            Self::Network(e) => f.write_str(e),
            Self::Timeout => f.write_str("Operation timed out"),
            Self::Shape(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for FeedFailure {}

// ---------------------------------------------------------------- 🌉 the embed widget (a bridge)

/// The widget's HTML out of its `document.write("…")`.
fn embed_html(js_text: &str) -> String {
    static WRITE: LazyLock<Regex> = LazyLock::new(|| re(r"document\.write\(([\s\S]*)\);?\s*$"));
    let Some(m) = WRITE.captures(js_text) else { return String::new() };
    match serde_json::from_str::<Value>(&m[1]) {
        Ok(Value::String(s)) => s,
        Ok(Value::Null) => "null".into(),
        Ok(Value::Bool(b)) => b.to_string(),
        Ok(Value::Number(n)) => crate::json::js_number_text(n.as_f64().unwrap_or(f64::NAN)),
        Ok(Value::Array(_)) | Ok(Value::Object(_)) | Err(_) => String::new(),
    }
}

/// A listing widget's posts, in its order; `now` stands in for their (unknown) creation time.
#[must_use]
pub fn parse_embed_listing(js_text: &str, now: i64) -> Vec<Listed> {
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| re(r#"<div class="reddit-link [^"]*thing id-"#));
    static ID: LazyLock<Regex> = LazyLock::new(|| re(r"^(t3_[A-Za-z0-9_]+)"));
    static TITLE: LazyLock<Regex> = LazyLock::new(|| re(r#"class="reddit-link-title[^"]*"[^>]*href="([^"]*)"[^>]*>([\s\S]*?)</a>"#));
    static LINK: LazyLock<Regex> = LazyLock::new(|| re(r#"class="reddit-comment-link[^"]*"[^>]*href="([^"]*)""#));
    let html = embed_html(js_text);
    let mut out: Vec<Listed> = Vec::new();
    for part in SPLIT.split(&html).skip(1) {
        let (Some(id), Some(title), Some(link)) = (ID.captures(part), TITLE.captures(part), LINK.captures(part)) else { continue };
        let thread = unescape(&link[1]);
        let target = unescape(&title[1]);
        out.push(Listed {
            id: id[1].to_owned(),
            title: plain(&title[2]),
            url: if target == thread { String::new() } else { target },
            link: thread,
            body: String::new(),
            created: now,
            rank: out.len() as i64 + 1,
            removed: false,
            author: None,
        });
    }
    out
}

/// "2 hours ago" as seconds before now (`None`: unreadable).
fn ago(text: &str) -> Option<i64> {
    static JUST: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^just now$"));
    static AGO: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^([0-9]+|an?)\s+(second|minute|hour|day|week|month|year)s?\s+ago$"));
    let t = js::trim(text);
    if JUST.is_match(t) {
        return Some(0);
    }
    let m = AGO.captures(t)?;
    let n: i64 = if m[1].eq_ignore_ascii_case("a") || m[1].eq_ignore_ascii_case("an") { 1 } else { m[1].parse().ok()? };
    let unit = match m[2].to_ascii_lowercase().as_str() {
        "second" => 1,
        "minute" => 60,
        "hour" => 3600,
        "day" => 86_400,
        "week" => 7 * 86_400,
        "month" => 30 * 86_400,
        "year" => 365 * 86_400,
        _ => 0,
    };
    Some(n * unit)
}

/// A thread widget's comments, in its (top) order: replies follow their parent. No post.
#[must_use]
pub fn parse_embed_thread(js_text: &str, now: i64) -> Thread {
    static COMMENT_RE: LazyLock<Regex> = LazyLock::new(|| {
        re(r#"thing id-t1_[A-Za-z0-9_]+ "><small>[\s\S]*?</span>&#32;([^&<]*)&#32;<a[^>]*>permalink</a></small><br/><div class="md">([\s\S]*?)</div>"#)
    });
    let html = embed_html(js_text);
    let mut comments = Vec::new();
    let mut times = Vec::new();
    for m in COMMENT_RE.captures_iter(&html) {
        let text = js::cut(&plain(&m[2]), COMMENT);
        if text.is_empty() || REMOVED.is_match(&text) {
            continue;
        }
        times.push(ago(&m[1]).map_or(0, |before| now - before));
        comments.push(text);
    }
    Thread { post: None, comments, times: Some(times) }
}

// ---------------------------------------------------------------- 📮 our Devvit app's API

/// A post as our Devvit app answers it (trio-relay/src/server/server.ts).
#[derive(Clone, Debug, Deserialize)]
pub struct ApiPost {
    pub id: String,
    pub title: String,
    pub link: String,
    pub url: String,
    pub body: String,
    pub created: f64,
    pub score: f64,
    pub comments: f64,
    pub removed: bool,
    pub author: String,
    pub nsfw: bool,
    pub images: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct ApiListing {
    #[allow(dead_code)]
    sub: String,
    #[allow(dead_code)]
    kind: String,
    posts: Vec<ApiPost>,
}

#[derive(Clone, Debug, Deserialize)]
struct ApiComment {
    body: String,
    created: f64,
    #[allow(dead_code)]
    #[serde(default)]
    score: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
struct ApiThread {
    #[allow(dead_code)]
    sub: String,
    #[allow(dead_code)]
    id: String,
    post: Option<ApiPost>,
    comments: Vec<ApiComment>,
}

#[derive(Clone, Debug, Deserialize)]
struct ApiAnswer {
    listings: Vec<ApiListing>,
    threads: Vec<ApiThread>,
    #[allow(dead_code)]
    failed: Vec<String>,
}

fn t3(id: &str) -> String {
    if id.starts_with("t3_") { id.to_owned() } else { format!("t3_{id}") }
}

/// One of the app's posts as the news reads it (rank: its place in the listing).
#[must_use]
pub fn from_api(p: &ApiPost, rank: i64) -> Listed {
    Listed {
        id: t3(&p.id),
        title: js::trim(&p.title).to_owned(),
        link: p.link.clone(),
        url: if p.url == p.link { String::new() } else { p.url.clone() },
        body: p.body.clone(),
        created: p.created as i64,
        rank,
        removed: p.removed,
        author: Some(p.author.clone()),
    }
}

// ---------------------------------------------------------------- the service

/// Whether `source` serves this listing (see [`RedditNews::has`]).
#[must_use]
pub fn source_has(source: RedditSource, kind: Listing) -> bool {
    source != RedditSource::Embed || kind.embed().is_some()
}

/// Reddit, as the news and the meme pool read it.
pub struct RedditNews {
    source: RedditSource,
    outbound: Arc<dyn Outbound>,
    clock: Clock,
    gap_ms: i64,
    retry_ms: i64,
    api_url: String,
    api_token: Option<String>,
    /// When the last paced request ended (one at a time, process-wide).
    pace: tokio::sync::Mutex<Option<i64>>,
    /// 📬 `REDDIT_SOURCE=mailbox`: the Devvit app's question and answer through Discord.
    mailbox: Option<crate::mailbox::Mailbox>,
}

impl RedditNews {
    /// By config: the Devvit API, the embed widget (a bridge), or the public feeds (the tests).
    #[must_use]
    pub fn new(config: &AppConfig, outbound: Arc<dyn Outbound>, clock: Clock) -> Self {
        let mailbox = (config.reddit_source == RedditSource::Mailbox).then(|| crate::mailbox::Mailbox::new(config, outbound.clone(), clock.clone())).flatten();
        Self {
            source: config.reddit_source,
            outbound,
            clock,
            gap_ms: config.news_reddit_gap_ms,
            retry_ms: config.news_reddit_retry_ms,
            api_url: config.reddit_api_url.clone().unwrap_or_default(),
            api_token: config.reddit_api_token.as_ref().map(|t| t.expose().to_owned()),
            pace: tokio::sync::Mutex::new(None),
            mailbox,
        }
    }

    /// The public feeds, whatever the configuration says (the tests' `feedLayer`).
    #[must_use]
    pub fn feeds(config: &AppConfig, outbound: Arc<dyn Outbound>, clock: Clock) -> Self {
        Self { source: RedditSource::Feeds, ..Self::new(config, outbound, clock) }
    }

    /// The mailbox, for its tests.
    #[cfg(test)]
    pub(crate) const fn mailbox_for_tests(&self) -> Option<&crate::mailbox::Mailbox> {
        self.mailbox.as_ref()
    }

    /// One request at a time, each at least the gap after the last one ended.
    async fn paced(&self, url: &str) -> Result<String, FeedFailure> {
        let mut last = self.pace.lock().await;
        if let Some(before) = *last {
            let wait = before + self.gap_ms - self.clock.now_ms();
            if wait > 0 {
                self.clock.sleep(Duration::from_millis(wait as u64)).await;
            }
        }
        let request = || Request::new("GET", url).header("User-Agent", UA);
        let mut result = self.clock.timeout(TIMEOUT, self.outbound.send(request())).await;
        if matches!(&result, Ok(Ok(res)) if res.status == 403) {
            // Reddit's edge (snooserv) now and then answers a 403 block page in short clusters;
            // the same request a few seconds later goes through. One more try, then it counts.
            // Node never retried (it never saw them): a declared difference, fix round 5 Dec.
            tracing::info!("reddit said 403 to {url}; trying once more in {} ms", self.retry_ms);
            self.clock.sleep(Duration::from_millis(self.retry_ms.max(0) as u64)).await;
            result = self.clock.timeout(TIMEOUT, self.outbound.send(request())).await;
        }
        *last = Some(self.clock.now_ms());
        match result {
            Err(_) => Err(FeedFailure::Timeout),
            Ok(Err(e)) => Err(FeedFailure::Network(e.to_string())),
            Ok(Ok(res)) if res.status != 200 => {
                // what Reddit said besides the status (debug: the test bot's LOG_LEVEL turns it on)
                let h = |n: &str| res.header(n).unwrap_or("-").to_owned();
                let text = res.text();
                tracing::debug!(
                    status = res.status,
                    server = h("server"),
                    content_type = h("content-type"),
                    used = h("x-ratelimit-used"),
                    remaining = h("x-ratelimit-remaining"),
                    reset = h("x-ratelimit-reset"),
                    timing = h("server-timing"),
                    "reddit refused {url}: {}",
                    text.chars().take(200).collect::<String>().replace('\n', " ")
                );
                if res.status == 403 {
                    return Err(FeedFailure::Refused { url: url.to_owned() });
                }
                Err(FeedFailure::Status { url: url.to_owned(), status: res.status })
            }
            Ok(Ok(res)) => {
                // the other half of the 403 count (debug: the test bot's LOG_LEVEL turns it on)
                tracing::debug!("reddit 200 {url}");
                Ok(res.text())
            }
        }
    }

    /// 📮 POST {listings} or {threads} to our Devvit app's /external/read, or 📬 leave the same
    /// question in the mailbox (`REDDIT_SOURCE=mailbox`).
    async fn ask(&self, body: &Value) -> Result<ApiAnswer, FeedFailure> {
        if self.source == RedditSource::Mailbox {
            let Some(mailbox) = &self.mailbox else {
                return Err(FeedFailure::Status { url: "mailbox (REDDIT_MAILBOX_URL, REDDIT_MAILBOX_MESSAGES)".into(), status: 503 });
            };
            let value = mailbox.ask(body).await?;
            return serde_json::from_value(value).map_err(|e| FeedFailure::Shape(format!("mailbox answer: {e}")));
        }
        let Some(token) = self.api_token.as_deref().filter(|_| !self.api_url.is_empty()) else {
            let url = if self.api_url.is_empty() { "devvit".to_owned() } else { self.api_url.clone() };
            return Err(FeedFailure::Status { url, status: 503 });
        };
        let request = Request::new("POST", self.api_url.clone())
            .header("Authorization", format!("bearer {token}"))
            .header("User-Agent", UA)
            .json(body);
        let res = match self.clock.timeout(DEVVIT_TIMEOUT, self.outbound.send(request)).await {
            Err(_) => return Err(FeedFailure::Timeout),
            Ok(Err(e)) => return Err(FeedFailure::Network(e.to_string())),
            Ok(Ok(res)) => res,
        };
        if res.status != 200 {
            return Err(FeedFailure::Status { url: self.api_url.clone(), status: res.status });
        }
        let value = res.json().map_err(FeedFailure::Shape)?;
        serde_json::from_value(value).map_err(|e| FeedFailure::Shape(e.to_string()))
    }

    /// A subreddit's listing: top of the day, hot, the week's or the month's top.
    ///
    /// # Errors
    ///
    /// Whether this source has the listing at all (the embed widget has no month: Reddit's embed
    /// takes `t=day|week` only), so a caller can skip asking instead of failing every time.
    #[must_use]
    pub fn has(&self, kind: Listing) -> bool {
        source_has(self.source, kind)
    }

    /// The source refused or didn't answer.
    pub async fn listing(&self, sub: &str, kind: Listing) -> Result<Vec<Listed>, FeedFailure> {
        match self.source {
            RedditSource::Devvit | RedditSource::Mailbox => {
                let limit = if matches!(kind, Listing::Day | Listing::Hot) { 25 } else { 100 };
                let a = self.ask(&json!({ "listings": [{ "sub": sub, "kind": kind.name(), "limit": limit }] })).await?;
                let Some(l) = a.listings.into_iter().next() else {
                    return Err(FeedFailure::Status { url: listing_url(sub, kind), status: 404 });
                };
                Ok(l.posts
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.created.is_finite())
                    .map(|(i, p)| from_api(p, i as i64 + 1))
                    .filter(|p| !p.title.is_empty() && !p.link.is_empty())
                    .collect())
            }
            RedditSource::Embed => {
                let Some(url) = embed_listing_url(sub, kind) else {
                    return Err(FeedFailure::Status { url: listing_url(sub, kind), status: 501 });
                };
                let body = self.paced(&url).await?;
                Ok(parse_embed_listing(&body, self.clock.now_sec()))
            }
            RedditSource::Feeds => Ok(parse_listing(&self.paced(&listing_url(sub, kind)).await?)),
        }
    }

    /// A thread: its post and up to 60 comments, best first.
    ///
    /// # Errors
    ///
    /// The source refused or didn't answer.
    pub async fn thread(&self, sub: &str, id: &str) -> Result<Thread, FeedFailure> {
        match self.source {
            RedditSource::Devvit | RedditSource::Mailbox => {
                let a = self.ask(&json!({ "threads": [{ "sub": sub, "id": t3(id), "limit": 60 }] })).await?;
                let Some(t) = a.threads.into_iter().next() else {
                    return Err(FeedFailure::Status { url: thread_url(sub, id), status: 404 });
                };
                let kept: Vec<&ApiComment> = t.comments.iter().filter(|c| !js::trim(&c.body).is_empty()).collect();
                Ok(Thread {
                    post: t.post.as_ref().map(|p| from_api(p, 1)),
                    comments: kept.iter().map(|c| c.body.clone()).collect(),
                    times: Some(kept.iter().map(|c| c.created as i64).collect()),
                })
            }
            RedditSource::Embed => {
                let body = self.paced(&embed_thread_url(sub, id)).await?;
                Ok(parse_embed_thread(&body, self.clock.now_sec()))
            }
            RedditSource::Feeds => Ok(parse_thread(&self.paced(&thread_url(sub, id)).await?)),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_embed_widget_has_no_month_so_nobody_asks_it() {
        use super::{Listing, source_has};
        use crate::config::RedditSource;
        assert!(!source_has(RedditSource::Embed, Listing::Month));
        for kind in [Listing::Day, Listing::Hot, Listing::Week] {
            assert!(source_has(RedditSource::Embed, kind));
        }
        for source in [RedditSource::Feeds, RedditSource::Devvit] {
            assert!(source_has(source, Listing::Month));
        }
    }

    use super::*;

    #[test]
    fn entities_decode_once() {
        assert_eq!(xml::decode("Tom &amp;amp; Jerry &amp;#39;s"), "Tom &amp; Jerry &#39;s");
        assert_eq!(unescape("Tom &amp; Jerry &#39;s"), "Tom & Jerry 's");
        assert_eq!(xml::decode("a &unknown; &#x41;&#66; &nbsp;"), "a &unknown; AB \u{a0}");
        assert_eq!(xml::number_text("007"), "7");
        assert_eq!(xml::number_text("1.50"), "1.5");
        assert_eq!(xml::number_text("12abc"), "12abc");
    }

    #[test]
    fn plain_text() {
        assert_eq!(plain("<p>a</p><script>x</script><!-- c -->b &amp; c"), "a b & c");
    }

    #[test]
    fn dates() {
        assert_eq!(js::unix("2026-11-04T10:00:00+00:00"), Some(1_793_786_400));
        assert_eq!(js::unix("Wed, 04 Nov 2026 10:00:00 GMT"), Some(1_793_786_400));
        assert_eq!(js::unix("nope"), None);
    }
}
