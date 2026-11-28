//! Segment filtering: drops likely non-speech and known recognizer hallucinations.
use crate::seams::Segment;

/// Phrases Whisper-style models emit over silence or noise (compared after
/// lowercasing and stripping punctuation, against the whole segment).
const HALLUCINATIONS: &[&str] = &[
    "thank you",
    "thanks for watching",
    "thank you for watching",
    "please subscribe",
    "subtitles by the amaraorg community",
    "blank audio",
    "music",
    "you",
    "bye",
];

fn normalize(text: &str) -> String {
    text.chars()
        .map(|c| if c == '_' { ' ' } else { c })
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// A blocklisted phrase is dropped only with this much doubt that it is speech:
/// the voice gate keeps silence from the recognizer, so a confident "Thank you."
/// is usually the speaker saying it.
const HALLUCINATION_NO_SPEECH: f32 = 0.3;
/// ... or when its least confident word is below this.
const HALLUCINATION_CONFIDENCE: f32 = 0.5;

/// A segment over the no-speech threshold is still kept when the mean log-probability
/// of its words is at least this: the rule of OpenAI's reference decoder (no-speech
/// above 0.6 *and* average log-probability below -1.0). The recognizer decodes a whole
/// utterance, up to 1 s of pre-roll and the quiet after it included, as one segment, so
/// a high no-speech score alone would throw away a short phrase that was clearly spoken.
/// Hallucinations over noise stay covered by the blocklist and caption checks.
const MIN_MEAN_LOG_CONFIDENCE: f32 = -1.0;

/// True if the segment should be dropped.
pub fn should_drop(segment: &Segment, no_speech_threshold: f32) -> bool {
    (segment.no_speech_prob >= no_speech_threshold && !decoded_confidently(segment))
        || is_caption(&segment.text)
        || (HALLUCINATIONS.contains(&normalize(&segment.text).as_str()) && doubtful(segment))
}

/// A caption Whisper writes instead of words, such as "(speaking in foreign language)"
/// (speech in another language than the one decoded), "[Music]" or "*laughs*": the whole
/// segment in brackets or asterisks. Dictated speech never comes out that way.
fn is_caption(text: &str) -> bool {
    let t = text.trim();
    [('(', ')'), ('[', ']'), ('*', '*')]
        .iter()
        .any(|&(open, close)| {
            t.len() > 2
                && t.starts_with(open)
                && t.ends_with(close)
                && !t[1..t.len() - 1].contains([open, close])
        })
}

/// The words' mean log-confidence reaches [`MIN_MEAN_LOG_CONFIDENCE`]. A word's confidence
/// is that of its weakest token, so this errs towards dropping. Without word confidences
/// there is nothing to vouch for the segment.
fn decoded_confidently(segment: &Segment) -> bool {
    if segment.words.is_empty() {
        return false;
    }
    let sum: f32 = segment
        .words
        .iter()
        .map(|w| w.confidence.max(f32::MIN_POSITIVE).ln())
        .sum();
    sum / segment.words.len() as f32 >= MIN_MEAN_LOG_CONFIDENCE
}

/// Without word confidences there is nothing to vouch for the segment.
fn doubtful(segment: &Segment) -> bool {
    let weakest = segment
        .words
        .iter()
        .map(|w| w.confidence)
        .fold(None, |m: Option<f32>, c| Some(m.map_or(c, |m| m.min(c))));
    segment.no_speech_prob >= HALLUCINATION_NO_SPEECH
        || weakest.is_none_or(|c| c < HALLUCINATION_CONFIDENCE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_segment_captions_are_dropped_but_brackets_inside_speech_are_kept() {
        for caption in [
            "(speaking in foreign language)",
            " [Music] ",
            "*laughs*",
            "(Musik)",
        ] {
            assert!(should_drop(&s(caption, 0.0), 0.6), "{caption}");
        }
        for speech in [
            "Call me (after five).",
            "(one) and (two)",
            "[a] or [b]",
            "()",
            "Hello",
        ] {
            assert!(!should_drop(&s(speech, 0.0), 0.6), "{speech}");
        }
    }

    use crate::seams::Word;

    fn s(text: &str, p: f32) -> Segment {
        Segment {
            text: text.into(),
            words: vec![],
            no_speech_prob: p,
        }
    }

    /// A segment whose every word has confidence `c`.
    fn sw(text: &str, p: f32, c: f32) -> Segment {
        Segment {
            words: text
                .split_whitespace()
                .map(|w| Word {
                    text: w.into(),
                    start_ms: 0,
                    end_ms: 0,
                    confidence: c,
                })
                .collect(),
            ..s(text, p)
        }
    }

    #[test]
    fn drops_blocklisted_text_ignoring_case_and_punctuation() {
        assert!(should_drop(&s(" [BLANK_AUDIO] ", 0.0), 0.6));
        assert!(should_drop(&s("Thank you.", 0.0), 0.6));
    }

    #[test]
    fn keeps_a_blocklisted_phrase_the_recognizer_is_sure_was_spoken() {
        assert!(!should_drop(&sw("Thank you.", 0.05, 0.9), 0.6));
        assert!(!should_drop(&sw("Bye.", 0.1, 0.8), 0.6));
    }

    #[test]
    fn drops_a_blocklisted_phrase_with_doubt_about_it() {
        assert!(
            should_drop(&sw("Thank you.", 0.35, 0.9), 0.6),
            "elevated no-speech probability"
        );
        let mut seg = sw("Thank you.", 0.05, 0.9);
        seg.words[1].confidence = 0.3;
        assert!(should_drop(&seg, 0.6), "one unsure word");
    }

    #[test]
    fn keeps_a_high_no_speech_segment_whose_words_were_decoded_confidently() {
        // One segment covers the whole utterance, pre-roll and trailing quiet included,
        // so a short real phrase can score high on no-speech.
        assert!(!should_drop(&sw("Send it to Anna.", 0.75, 0.8), 0.6));
    }

    #[test]
    fn drops_a_high_no_speech_segment_whose_words_are_weak() {
        assert!(should_drop(&sw("so the", 0.75, 0.2), 0.6));
        // Mostly sure words, one guess: the mean log-probability is what counts.
        let mut seg = sw("and then we", 0.7, 0.9);
        seg.words[2].confidence = 0.01;
        assert!(should_drop(&seg, 0.6));
    }

    #[test]
    fn a_confident_hallucination_over_no_speech_is_still_dropped() {
        assert!(should_drop(&sw("Thank you.", 0.8, 0.95), 0.6));
        assert!(should_drop(&sw("[Music]", 0.8, 0.95), 0.6));
    }

    #[test]
    fn keeps_real_sentences_that_merely_contain_blocklisted_words() {
        assert!(!should_drop(&s("thank you for the update", 0.0), 0.6));
    }

    #[test]
    fn drops_at_or_above_the_no_speech_threshold() {
        assert!(should_drop(&s("hello", 0.6), 0.6));
        assert!(!should_drop(&s("hello", 0.59), 0.6));
    }
}
