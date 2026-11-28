//! Choosing the spoken language when the language setting is "auto".
//!
//! Whisper's language detection is unreliable on short audio and follows the accent, not the
//! language (small model, Windows TTS voices, `lang_probe` example):
//! - Slovak speech came out as Polish (p = 0.88) at 1.2 s, a short Slovak phrase as Russian
//!   at every length, and "Idem do mesta." as Polish (0.92).
//! - English with a Slovak or Czech accent scored English only 0.3-0.9, and after 6 s
//!   Slovak (0.89) or Czech (0.92).
//!
//! Decoding in the wrong language does not just misspell: Whisper translates ("Idem do
//! mesta." became "I am going to the city."). Its mistakes stay within a language family,
//! though: Slovak was taken for Polish, Russian or Croatian, never for English. So the
//! probability of a language the user does not speak counts for the user's languages of its
//! family, and only the user's languages are chosen. The language in use is preferred, but
//! only by a factor: one misdetection costs one utterance, not the rest of the Dictation.

/// The language in use wins unless another one scores this many times higher.
/// "Áno, presne tak." at 0.6 s scored en 0.09 against sk 0.075 (Polish split between sk and
/// cs) and needs more than 1.2; accented English at 1.8 s scored en 0.26 against cs 0.12
/// (Croatian split) and allows less than 2.2.
const PREFER_CURRENT: f32 = 1.5;

/// A choice with at least this share of the score is worth continuing with next time.
const CONFIDENT_SHARE: f32 = 0.6;

/// The result of weighing one detection.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub language: String,
    /// Most of the evidence is for `language`.
    pub confident: bool,
}

/// Weigh `probs` (each language's probability, as Whisper detects it) for the language in
/// use, `current`. `candidates` are the languages the user speaks, in order of preference
/// (a tie goes to the first); empty for any language. `None` without any detection.
pub fn choose(
    current: Option<&str>,
    candidates: &[String],
    probs: &[(&str, f32)],
) -> Option<Choice> {
    if probs.is_empty() {
        return None;
    }
    // A language missing from `probs` has probability 0.
    let p = |l: &str| probs.iter().find(|(c, _)| *c == l).map_or(0.0, |(_, p)| *p);
    let pool: Vec<&str> = if candidates.is_empty() {
        probs.iter().map(|(l, _)| *l).collect()
    } else {
        candidates.iter().map(String::as_str).collect()
    };
    let is_candidate = |l: &str| pool.contains(&l);
    // Each candidate: its own probability, and its share of the probability of the
    // languages of its family the user does not speak.
    let score = |c: &str| {
        let Some(fam) = family(c) else {
            return p(c);
        };
        let siblings = pool.iter().filter(|o| family(o) == Some(fam)).count() as f32;
        let others: f32 = probs
            .iter()
            .filter(|(l, _)| !is_candidate(l) && family(l) == Some(fam))
            .map(|(_, p)| p)
            .sum();
        p(c) + others / siblings
    };
    let weighted = |c: &str| {
        score(c)
            * if Some(c) == current {
                PREFER_CURRENT
            } else {
                1.0
            }
    };
    let best = pool.iter().copied().fold(None::<&str>, |b, c| match b {
        Some(b) if weighted(b) >= weighted(c) => Some(b),
        _ => Some(c),
    })?;
    let total: f32 = pool.iter().map(|c| score(c)).sum();
    Some(Choice {
        language: best.to_string(),
        confident: total > 0.0 && score(best) / total >= CONFIDENT_SHARE,
    })
}

/// The language family of a Whisper language code, for the languages Whisper confuses.
fn family(code: &str) -> Option<&'static str> {
    const FAMILIES: &[(&str, &[&str])] = &[
        (
            "slavic",
            &[
                "be", "bg", "bs", "cs", "hr", "mk", "pl", "ru", "sk", "sl", "sr", "uk",
            ],
        ),
        (
            "germanic",
            &[
                "af", "da", "de", "en", "fo", "is", "lb", "nl", "nn", "no", "sv", "yi",
            ],
        ),
        (
            "romance",
            &["ca", "es", "fr", "gl", "it", "la", "oc", "pt", "ro"],
        ),
        ("baltic", &["lt", "lv"]),
        ("uralic", &["et", "fi", "hu"]),
        ("turkic", &["az", "ba", "kk", "tk", "tr", "tt", "uz"]),
        (
            "indo-aryan",
            &[
                "as", "bn", "gu", "hi", "mr", "ne", "pa", "sa", "sd", "si", "ur",
            ],
        ),
    ];
    FAMILIES
        .iter()
        .find(|(_, codes)| codes.contains(&code))
        .map(|(f, _)| *f)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn langs(c: &[&str]) -> Vec<String> {
        c.iter().map(|s| s.to_string()).collect()
    }

    fn pick(current: Option<&str>, mine: &[&str], probs: &[(&str, f32)]) -> String {
        choose(current, &langs(mine), probs).unwrap().language
    }

    const MINE: &[&str] = &["en", "sk", "cs"];

    // Probabilities measured with the small model (lang_probe, Windows TTS voices).
    /// "Idem do mesta." (Slovak) at 0.6 s.
    const IDEM_0_6S: &[(&str, f32)] = &[
        ("pl", 0.75),
        ("tr", 0.15),
        ("en", 0.02),
        ("sk", 0.001),
        ("cs", 0.001),
    ];
    /// A long Slovak sentence at 1.2 s.
    const SK_1_2S: &[(&str, f32)] = &[("pl", 0.88), ("ru", 0.03), ("en", 0.02), ("sk", 0.01)];
    /// "Áno, presne tak." (Slovak) at 0.6 s.
    const ANO_0_6S: &[(&str, f32)] = &[("it", 0.27), ("pl", 0.15), ("es", 0.12), ("en", 0.09)];
    /// A Czech sentence at 0.6 s.
    const CS_0_6S: &[(&str, f32)] = &[
        ("it", 0.33),
        ("pl", 0.23),
        ("hr", 0.10),
        ("en", 0.05),
        ("cs", 0.04),
        ("sk", 0.01),
    ];
    /// English with a Slovak accent at 1.8 s.
    const EN_SK_ACCENT_1_8S: &[(&str, f32)] = &[
        ("lv", 0.29),
        ("en", 0.26),
        ("hr", 0.22),
        ("sk", 0.05),
        ("cs", 0.01),
    ];
    /// English with a Czech accent at 3 s.
    const EN_CS_ACCENT_3S: &[(&str, f32)] = &[
        ("en", 0.29),
        ("lv", 0.20),
        ("la", 0.16),
        ("sk", 0.03),
        ("cs", 0.03),
    ];
    /// English at 0.6 s.
    const EN_0_6S: &[(&str, f32)] = &[("en", 0.97), ("cy", 0.01)];

    #[test]
    fn slavic_misdetections_count_for_the_users_slavic_languages() {
        for current in [Some("en"), None] {
            assert_eq!(pick(current, MINE, IDEM_0_6S), "sk", "{current:?}");
        }
        assert_eq!(pick(None, &["sk", "en"], SK_1_2S), "sk");
        assert_eq!(pick(Some("sk"), MINE, ANO_0_6S), "sk");
        assert_eq!(pick(Some("en"), MINE, CS_0_6S), "cs");
    }

    #[test]
    fn accented_english_stays_english() {
        for current in [Some("en"), Some("sk"), Some("cs"), None] {
            assert_eq!(pick(current, MINE, EN_SK_ACCENT_1_8S), "en", "{current:?}");
            assert_eq!(pick(current, MINE, EN_CS_ACCENT_3S), "en", "{current:?}");
        }
    }

    #[test]
    fn english_switches_at_once() {
        assert_eq!(pick(Some("sk"), MINE, EN_0_6S), "en");
        assert!(choose(Some("sk"), &langs(MINE), EN_0_6S).unwrap().confident);
    }

    #[test]
    fn the_language_in_use_wins_a_close_call() {
        // Czech and Slovak share Polish and Croatian: Czech only by its own 0.03 lead.
        assert_eq!(pick(Some("sk"), MINE, CS_0_6S), "sk");
        // Without a language in use, a tie goes to the language listed first.
        assert_eq!(pick(None, MINE, IDEM_0_6S), "sk");
        assert_eq!(pick(None, &["en", "cs", "sk"], IDEM_0_6S), "cs");
    }

    #[test]
    fn a_split_between_languages_of_one_family_is_not_confident() {
        let c = choose(None, &langs(MINE), IDEM_0_6S).unwrap();
        assert_eq!(c.language, "sk");
        assert!(!c.confident, "Slovak or Czech: about half each");
        assert!(
            choose(None, &langs(&["sk", "en"]), SK_1_2S)
                .unwrap()
                .confident
        );
    }

    #[test]
    fn without_the_users_languages_the_most_likely_one_is_chosen() {
        assert_eq!(pick(None, &[], SK_1_2S), "pl");
        assert_eq!(pick(Some("sk"), &[], EN_0_6S), "en");
    }

    #[test]
    fn only_the_users_languages_are_chosen() {
        assert_eq!(pick(None, &["de"], EN_0_6S), "de");
        assert_eq!(choose(None, &langs(MINE), &[]), None, "no detection");
    }
}
