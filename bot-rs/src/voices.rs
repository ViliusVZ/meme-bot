//! Port of `voices.ts`: who says what. 29 Nov, the owner: "when I meant 'cringe' I didn't mean
//! incomprehensible". Every voice must be understood on first hearing:
//!   English text: only the clear native US and UK voices below.
//!   A Lithuanian span (‹…›): only the two Lithuanian voices.
//!   A span in another language (⟦de:…⟧): only that language's own voices.
//! No voice ever reads a language that isn't its own. A line is cast at the moment it's spoken, each
//! span from its language's no-repeat bag (roasts.ts `draw`); a hand-over (‖) goes to another voice
//! of the same language, the other gender where there is one.
//!
//! The casting itself (`botvoice.ts` `cast`) is here too, as [`cast`], so the voice package (WP8b)
//! only asks "the cast for this line" and plays what [`crate::clips::Clips`] gives for each span.

use async_trait::async_trait;

use crate::lines::{self, Delivery, Span};

/// A text language a line can be written in (lines.ts markup).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    En,
    Lt,
    De,
    Es,
    It,
    Pl,
    Ja,
    Fr,
}

impl Lang {
    /// Every language, in `LANGS` order.
    pub const ALL: [Self; 8] = [Self::En, Self::Lt, Self::De, Self::Es, Self::It, Self::Pl, Self::Ja, Self::Fr];

    /// "en", "lt", …
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Lt => "lt",
            Self::De => "de",
            Self::Es => "es",
            Self::It => "it",
            Self::Pl => "pl",
            Self::Ja => "ja",
            Self::Fr => "fr",
        }
    }

    /// The language of a code, if it's one of ours.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.code() == code)
    }
}

/// M or F.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gender {
    M,
    F,
}

/// One voice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Voice {
    pub name: String,
    pub locale: &'static str,
    pub gender: Gender,
}

/// `ev(locale, "Christopher:M Brian:M …")`.
fn ev(locale: &'static str, list: &str) -> Vec<Voice> {
    list.split(' ')
        .map(|x| {
            let (n, g) = x.split_once(':').unwrap_or((x, "M"));
            Voice { name: format!("{locale}-{n}Neural"), locale, gender: if g == "F" { Gender::F } else { Gender::M } }
        })
        .collect()
}

/// The clear English voices: native US and UK, four men and four women.
#[must_use]
pub fn english() -> Vec<Voice> {
    let mut v = ev("en-US", "Christopher:M Brian:M Guy:M Ava:F Emma:F Jenny:F");
    v.extend(ev("en-GB", "Ryan:M Sonia:F"));
    v
}

/// Each language's own voices (`NATIVE`), in the Node object's order.
#[must_use]
pub fn native() -> Vec<(Lang, Vec<Voice>)> {
    vec![
        (Lang::Lt, ev("lt-LT", "Leonas:M Ona:F")),
        (Lang::De, ev("de-DE", "Christoph:M Tanja:F")),
        (Lang::Es, ev("es-ES", "Alvaro:M Elvira:F Ximena:F")),
        (Lang::It, ev("it-IT", "Diego:M Elsa:F Isabella:F")),
        (Lang::Pl, ev("pl-PL", "Marek:M Zofia:F")),
        (Lang::Ja, ev("ja-JP", "Keita:M Nanami:F")),
        (Lang::Fr, ev("fr-FR", "Henri:M Denise:F Eloise:F")),
    ]
}

/// Gemini's prebuilt voices (for lines with a Gemini direction only), named `gemini:<Name>`.
pub const GEMINI_VOICES: [&str; 30] = [
    "gemini:Zephyr",
    "gemini:Puck",
    "gemini:Charon",
    "gemini:Kore",
    "gemini:Fenrir",
    "gemini:Leda",
    "gemini:Orus",
    "gemini:Aoede",
    "gemini:Callirrhoe",
    "gemini:Autonoe",
    "gemini:Enceladus",
    "gemini:Iapetus",
    "gemini:Umbriel",
    "gemini:Algieba",
    "gemini:Despina",
    "gemini:Erinome",
    "gemini:Algenib",
    "gemini:Rasalgethi",
    "gemini:Laomedeia",
    "gemini:Achernar",
    "gemini:Alnilam",
    "gemini:Schedar",
    "gemini:Gacrux",
    "gemini:Pulcherrima",
    "gemini:Achird",
    "gemini:Zubenelgenubi",
    "gemini:Vindemiatrix",
    "gemini:Sadachbia",
    "gemini:Sadaltager",
    "gemini:Sulafat",
];

/// A voice on our lists, by name.
#[must_use]
pub fn voice_info(name: &str) -> Option<Voice> {
    english().into_iter().chain(native().into_iter().flat_map(|(_, v)| v)).find(|v| v.name == name)
}

/// The language a voice speaks, or `None` for one that isn't on our lists.
#[must_use]
pub fn voice_lang(name: &str) -> Option<Lang> {
    voice_info(name).and_then(|v| Lang::from_code(&v.locale[..2]))
}

/// Who may read text in `lang`: that language's own voices, nobody else.
#[must_use]
pub fn cast_pool(lang: Lang) -> Vec<String> {
    let voices = if lang == Lang::En { english() } else { native().into_iter().find(|(l, _)| *l == lang).map(|(_, v)| v).unwrap_or_default() };
    voices.into_iter().map(|v| v.name).collect()
}

/// The voice that always reads `lang` (a cast voice gave no audio: the span is said again in this one).
#[must_use]
pub fn safe_voice(lang: Lang) -> String {
    if lang == Lang::En { "en-US-BrianNeural".to_owned() } else { cast_pool(lang).swap_remove(0) }
}

/// For a hand-over (‖): another voice, the other gender where the pool has one.
#[must_use]
pub fn contrasts(prev: &str, pool: &[String]) -> Vec<String> {
    let others: Vec<String> = pool.iter().filter(|n| *n != prev).cloned().collect();
    let Some(p) = voice_info(prev) else { return others };
    let best: Vec<String> = others.iter().filter(|n| voice_info(n).map(|v| v.gender) != Some(p.gender)).cloned().collect();
    if best.is_empty() { others } else { best }
}

// ---------------------------------------------------------------- casting (botvoice.ts `cast`)

/// How a whole line is delivered, on Edge (rate in %). 29 Nov: understood on first hearing, so
/// mild: no pitch shift ever, speed within ±15 %, and whisper/shout read plainly.
#[must_use]
pub const fn delivery_rate(d: Delivery) -> i64 {
    match d {
        Delivery::Slow => -12,
        Delivery::Fast => 12,
        Delivery::Plain | Delivery::Whisper | Delivery::Shout => 0,
    }
}
/// % faster at most, even for a long line.
pub const MAX_RATE: i64 = 15;
/// Seconds of speech a line aims for (a jingle and about ten seconds per visit).
pub const TALK_CAP: f64 = 10.0;
/// A neural voice at its own speed (measured on the test bot, 26 Nov).
pub const LETTERS_PER_SECOND: f64 = 12.0;

/// The settings key that holds which Gemini voice reads a Gemini line (chosen once, when its clip
/// is made ahead): `voice:gemini:{sha256(style\ntext)[0..24]}`.
#[must_use]
pub fn gemini_cast_key(text: &str, style: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(format!("{style}\n{text}").as_bytes()));
    format!("voice:gemini:{}", &digest[..24])
}

/// The shuffle bags (roasts.ts `draw`, WP3): the first line of the family's bag that fits.
#[async_trait]
pub trait Draw: Send + Sync {
    /// One of `fits`, from the bag `family` that holds `all`.
    async fn draw(&self, family: &str, all: &[String], fits: &[String]) -> laravel::Result<String>;
}

/// What the cast needs from the clip cache: is this span already made?
#[async_trait]
pub trait Cached: Send + Sync {
    async fn cached(&self, span: &Span) -> laravel::Result<Option<Vec<u8>>>;
}

/// A cast span and the language it's in (`Span & { lang? }`): `None` for a Gemini line.
#[derive(Clone, Debug, PartialEq)]
pub struct CastSpan {
    pub span: Span,
    pub lang: Option<Lang>,
}

impl CastSpan {
    /// The same span in the language's own safe voice, when the cast one gives no audio
    /// (`fallback` in `lineClips`); `None` when it already is that voice, or it's a Gemini line.
    #[must_use]
    pub fn fallback(&self) -> Option<Span> {
        let lang = self.lang?;
        let safe = safe_voice(lang);
        (self.span.voice != safe).then(|| Span { voice: safe, ..self.span.clone() })
    }

    /// The log's `voice (rate%/pitchHz/volume%): "text"`.
    #[must_use]
    pub fn describe(&self) -> String {
        let s = &self.span;
        let how = if s.rate.is_some_and(|x| x != 0) || s.pitch.is_some_and(|x| x != 0) || s.volume.is_some_and(|x| x != 0) {
            format!(" ({}%/{}Hz/{}%)", s.rate.unwrap_or(0), s.pitch.unwrap_or(0), s.volume.unwrap_or(0))
        } else {
            String::new()
        };
        format!("{}{how}: \"{}\"", s.voice, s.text)
    }
}

/// 🎭 Cast a line (`botvoice.ts` `cast`): a Gemini line whose clip was made ahead plays as that;
/// anything else goes to Edge, every piece in a voice from its language's bag (a hand-over to the
/// most unlike voice), at the line's delivery, never longer than `TALK_CAP` seconds.
///
/// # Errors
///
/// A database error (the Gemini voice's setting, the cache, the bags).
pub async fn cast(line: &str, bags: &dyn Draw, clips: &dyn Cached) -> laravel::Result<Vec<CastSpan>> {
    let parsed = lines::parse(line);
    if let Some(style) = &parsed.gemini {
        let text = lines::plain_text(&parsed);
        if let Some(serde_json::Value::String(voice)) = crate::settings::get(&gemini_cast_key(&text, style)).await? {
            let span = Span { voice, text, style: Some(style.clone()), ..Span::default() };
            if clips.cached(&span).await?.is_some() {
                return Ok(vec![CastSpan { span, lang: None }]);
            }
        }
    }
    let rate = fitted_rate(&parsed);
    let mut out = Vec::new();
    let mut prev: Option<String> = None;
    for piece in &parsed.pieces {
        let pool = cast_pool(piece.lang);
        let fits: Vec<String> = match &prev {
            None => pool.clone(),
            Some(p) if piece.handover => contrasts(p, &pool),
            Some(p) => pool.iter().filter(|v| *v != p).cloned().collect(),
        };
        let fits = if fits.is_empty() { pool.clone() } else { fits };
        let voice = bags.draw(&format!("voice:cast:{}", piece.lang.code()), &pool, &fits).await?;
        out.push(CastSpan {
            span: Span { voice: voice.clone(), text: piece.text.clone(), rate: (rate != 0).then_some(rate), ..Span::default() },
            lang: Some(piece.lang),
        });
        prev = Some(voice);
    }
    Ok(out)
}

/// The line's rate: its delivery's, unless that makes it too long (too slow to fit: its own speed;
/// still too long: a little faster, `MAX_RATE` at most).
#[must_use]
pub fn fitted_rate(parsed: &lines::Parsed) -> i64 {
    let mut rate = delivery_rate(parsed.delivery);
    // `text.length`: UTF-16 code units
    let letters: usize = parsed.pieces.iter().map(|p| p.text.encode_utf16().count()).sum();
    let letters = letters as f64;
    let takes = |r: i64| letters / LETTERS_PER_SECOND / (1.0 + r as f64 / 100.0);
    if rate < 0 && takes(rate) > TALK_CAP {
        rate = 0;
    }
    if takes(rate) > TALK_CAP {
        let need = ((letters / LETTERS_PER_SECOND / TALK_CAP - 1.0) * 100.0).ceil() as i64;
        rate = MAX_RATE.min(rate.max(need));
    }
    rate
}
