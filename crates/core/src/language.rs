//! Choosing the spoken language when the language setting is "auto".
//!
//! Whisper's own detection is unreliable on short audio: on the small model, Slovak speech
//! came out as Polish (p = 0.83) at 1.2 s, and a 2.4 s Slovak phrase as Russian, while English
//! was detected with p > 0.95 from 0.6 s (`lang_probe` example). So the language in use
//! sticks, and changes only on strong evidence. Restricting the choice to the languages the
//! user speaks makes the evidence strong sooner: over {sk, en}, every Slovak clip was
//! p > 0.9 from 1.8 s.
//!
//! Decoding in the wrong language does not just misspell: Whisper told the audio is English
//! translates Slovak speech into English ("Idem do mesta." became "I am going to the city.").
//! English is also the one language detected reliably at once: English speech measured
//! p(en) > 0.95 from 0.6 s, Slovak and Czech speech never more than p(en) = 0.15. So English
//! is used only on strong evidence; weak evidence for it means another language.

/// Evidence this strong changes the language.
pub const STRONG: f32 = 0.9;

/// Languages Whisper detects with strong evidence from the first 0.6 s of speech in them:
/// without strong evidence the speech is in another language.
const DETECTED_AT_ONCE: &[&str] = &["en"];

/// The result of weighing one detection.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub language: String,
    /// The evidence for `language` is strong.
    pub confident: bool,
}

/// Weigh `probs` (each language's probability, as Whisper detects it in `audio_ms` of
/// speech) against the language in use. `candidates` are the languages the user speaks, in
/// order of preference; when given, no other language is chosen, and from
/// `restricted_after_ms` on a candidate strong among the candidates alone counts as strong.
/// Without strong evidence the language in use stays, unless it is one detected at once
/// (English); then, or without a language in use, the most likely other one is taken
/// tentatively. `None` when nothing in `probs` can be chosen.
pub fn choose(
    current: Option<&str>,
    candidates: &[String],
    probs: &[(&str, f32)],
    audio_ms: u64,
    restricted_after_ms: u64,
) -> Option<Choice> {
    // In the user's order, so a tie goes to the language listed first.
    let pool: Vec<(&str, f32)> = if candidates.is_empty() {
        probs.to_vec()
    } else {
        candidates
            .iter()
            .filter_map(|c| probs.iter().find(|(l, _)| l == c).copied())
            .collect()
    };
    let total: f32 = pool.iter().map(|(_, p)| p).sum();
    let raw = |l: &str| pool.iter().find(|(c, _)| *c == l).map_or(0.0, |(_, p)| *p);
    let at_once = |l: &str| DETECTED_AT_ONCE.contains(&l);
    let strong = |l: &str| {
        raw(l) >= STRONG
            // A share of a small total is no evidence for a language detected at once.
            || (!at_once(l)
                && !candidates.is_empty()
                && audio_ms >= restricted_after_ms
                && total > 0.0
                && raw(l) / total >= STRONG)
    };
    let best_where = |keep: &dyn Fn(&str) -> bool| {
        pool.iter()
            .filter(|(l, _)| keep(l))
            .fold(None::<(&str, f32)>, |b, &(l, p)| match b {
                Some((_, bp)) if bp >= p => b,
                _ => Some((l, p)),
            })
            .map(|(l, _)| l)
    };
    let pick = if let Some(s) = best_where(&|l| strong(l)) {
        s
    } else if let Some(cur) = current.filter(|c| !at_once(c)) {
        cur
    } else {
        // Weak evidence: not a language that would have been detected at once.
        match best_where(&|l| !at_once(l)).or(current) {
            Some(l) => l,
            None => best_where(&|_| true)?,
        }
    };
    Some(Choice {
        language: pick.to_string(),
        confident: strong(pick),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn langs(c: &[&str]) -> Vec<String> {
        c.iter().map(|s| s.to_string()).collect()
    }

    // Probabilities measured with the small model (lang_probe, Windows TTS voices).
    const SK_1_2S: &[(&str, f32)] = &[("pl", 0.88), ("ru", 0.03), ("en", 0.02), ("sk", 0.01)];
    const SK_1_8S: &[(&str, f32)] = &[("ru", 0.41), ("sk", 0.17), ("pl", 0.14), ("en", 0.01)];
    const SK_0_6S: &[(&str, f32)] = &[("pl", 0.25), ("en", 0.12), ("ru", 0.12), ("sk", 0.01)];
    const EN_0_6S: &[(&str, f32)] = &[("en", 0.97), ("cy", 0.01)];
    /// "Idem do mesta." at 0.6 s: Polish is wrong, and English would translate.
    const SK_SHORT_0_6S: &[(&str, f32)] = &[
        ("pl", 0.75),
        ("tr", 0.15),
        ("en", 0.02),
        ("sk", 0.001),
        ("cs", 0.001),
    ];

    #[test]
    fn a_wrong_but_likely_guess_never_replaces_the_language_in_use() {
        let c = choose(Some("sk"), &[], SK_1_2S, 1_200, 1_800).unwrap();
        assert_eq!(c.language, "sk", "Polish at 0.88 is not strong enough");
        assert!(!c.confident);
    }

    #[test]
    fn strong_evidence_switches_at_once() {
        let c = choose(Some("sk"), &langs(&["sk", "en"]), EN_0_6S, 600, 1_800).unwrap();
        assert_eq!(c.language, "en");
        assert!(c.confident);
    }

    #[test]
    fn among_the_users_languages_a_short_phrase_is_strong_from_the_restricted_point() {
        let sk_en = langs(&["sk", "en"]);
        let c = choose(Some("en"), &sk_en, SK_1_8S, 1_800, 1_800).unwrap();
        assert_eq!(c.language, "sk", "0.17 of 0.18 among sk and en");
        assert!(c.confident);
        let c = choose(Some("cs"), &langs(&["sk", "cs", "en"]), SK_0_6S, 600, 1_800).unwrap();
        assert_eq!(c.language, "cs", "too early to trust the restricted share");
        assert!(!c.confident);
    }

    #[test]
    fn english_is_never_kept_or_chosen_on_weak_evidence() {
        let mine = langs(&["en", "sk", "cs"]);
        for current in [Some("en"), None] {
            let c = choose(current, &mine, SK_SHORT_0_6S, 600, 1_800).unwrap();
            assert_eq!(
                c.language, "sk",
                "{current:?}: not English, and sk before cs"
            );
            assert!(!c.confident);
        }
        let c = choose(None, &langs(&["sk", "en"]), SK_1_2S, 1_200, 1_800).unwrap();
        assert_eq!(
            c.language, "sk",
            "en 0.02 beats sk 0.01, but English would be strong"
        );
        let c = choose(Some("en"), &[], SK_1_2S, 1_200, 1_800).unwrap();
        assert_eq!(
            c.language, "pl",
            "any language: the best one that is not English"
        );
    }

    #[test]
    fn english_is_not_strong_by_a_share_of_little_evidence() {
        let c = choose(Some("sk"), &langs(&["sk", "en"]), SK_0_6S, 2_000, 1_800).unwrap();
        assert_eq!(c.language, "sk", "en 0.12 of 0.13 among sk and en");
        assert!(!c.confident);
    }

    #[test]
    fn english_with_strong_evidence_is_kept() {
        let c = choose(Some("en"), &langs(&["en", "sk"]), EN_0_6S, 600, 1_800).unwrap();
        assert_eq!(c.language, "en");
        assert!(c.confident);
    }

    #[test]
    fn nothing_to_choose_from() {
        assert_eq!(choose(None, &langs(&["de"]), EN_0_6S, 600, 1_800), None);
        assert_eq!(
            choose(None, &langs(&["en"]), SK_1_2S, 1_200, 1_800).map(|c| c.language),
            Some("en".to_string()),
            "English is all there is"
        );
        assert_eq!(
            choose(Some("de"), &langs(&["de"]), EN_0_6S, 600, 1_800).map(|c| c.language),
            Some("de".to_string())
        );
    }
}
