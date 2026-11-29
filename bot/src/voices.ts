// 🎭 Who says what. 29 Nov, the owner: "when I meant 'cringe' I didn't mean incomprehensible". The
// jokes are in the words and the delivery; every voice must be understood on first hearing. So:
//   English text: only the clear native US and UK voices below.
//   A Lithuanian span (‹…›): only the two Lithuanian voices.
//   A span in another language (⟦de:…⟧): only that language's own voices.
// No voice ever reads a language that isn't its own. A line is cast at the moment it's spoken, each
// span from its language's no-repeat bag (roasts.ts `draw`); a hand-over (‖) goes to another voice of
// the same language, the other gender where there is one.
//
// Every name here is a Microsoft voice served by the Edge read-aloud endpoint (tts.ts), checked
// against its voice list on 2026-11-26 (Andrew left out on 29 Nov: no audio one time in four). Gemini's prebuilt voices are named `gemini:<Name>`; they're
// only used for lines with a Gemini direction, made ahead within the day's allowance (botvoice.ts).

/** A text language a line can be written in (lines.ts markup). */
export type Lang = "en" | "lt" | "de" | "es" | "it" | "pl" | "ja" | "fr";

type V = { readonly name: string; readonly locale: string; readonly gender: "M" | "F" };

const ev = (locale: string, list: string) =>
  list.split(" ").map((x) => {
    const [n, g] = x.split(":");
    return { name: `${locale}-${n}Neural`, locale, gender: g as "M" | "F" };
  });

/** The clear English voices: native US and UK, four men and four women. */
export const ENGLISH: ReadonlyArray<V> = [...ev("en-US", "Christopher:M Brian:M Guy:M Ava:F Emma:F Jenny:F"), ...ev("en-GB", "Ryan:M Sonia:F")];

/** Each language's own voices. */
export const NATIVE: Readonly<Record<Exclude<Lang, "en">, ReadonlyArray<V>>> = {
  lt: ev("lt-LT", "Leonas:M Ona:F"),
  de: ev("de-DE", "Christoph:M Tanja:F"),
  es: ev("es-ES", "Alvaro:M Elvira:F Ximena:F"),
  it: ev("it-IT", "Diego:M Elsa:F Isabella:F"),
  pl: ev("pl-PL", "Marek:M Zofia:F"),
  ja: ev("ja-JP", "Keita:M Nanami:F"),
  fr: ev("fr-FR", "Henri:M Denise:F Eloise:F"),
};

/** Gemini's prebuilt voices (for lines with a Gemini direction only). */
export const GEMINI_VOICES: ReadonlyArray<string> = [
  "Zephyr", "Puck", "Charon", "Kore", "Fenrir", "Leda", "Orus", "Aoede", "Callirrhoe", "Autonoe",
  "Enceladus", "Iapetus", "Umbriel", "Algieba", "Despina", "Erinome", "Algenib", "Rasalgethi", "Laomedeia", "Achernar",
  "Alnilam", "Schedar", "Gacrux", "Pulcherrima", "Achird", "Zubenelgenubi", "Vindemiatrix", "Sadachbia", "Sadaltager", "Sulafat",
].map((n) => `gemini:${n}`);

const byName = new Map<string, V>([...ENGLISH, ...Object.values(NATIVE).flat()].map((v) => [v.name, v]));
export const voiceInfo = (name: string): V | undefined => byName.get(name);

/** The language a voice speaks (en, lt, de, …), or undefined for one that isn't on our lists. */
export const voiceLang = (name: string): Lang | undefined => {
  const v = voiceInfo(name);
  if (!v) return undefined;
  const l = v.locale.slice(0, 2);
  return l as Lang;
};

/** Who may read text in `lang`: that language's own voices, nobody else. */
export function castPool(lang: Lang): ReadonlyArray<string> {
  return (lang === "en" ? ENGLISH : NATIVE[lang]).map((v) => v.name);
}

/** The voice that always reads `lang` (a cast voice gave no audio: the span is said again in this one). */
export const safeVoice = (lang: Lang): string => (lang === "en" ? "en-US-BrianNeural" : castPool(lang)[0]);

/** For a hand-over (‖): another voice, the other gender where the pool has one. */
export function contrasts(prev: string, pool: ReadonlyArray<string>): ReadonlyArray<string> {
  const p = voiceInfo(prev);
  const others = pool.filter((n) => n !== prev);
  if (!p) return others;
  const best = others.filter((n) => voiceInfo(n)?.gender !== p.gender);
  return best.length ? best : others;
}
