//! Streaming insertion: confirmed-prefix typing of recognized words, with a
//! type-on-pause fallback when the recognizer cannot keep up.
use crate::language::choose;
use crate::seams::*;
use crate::speech_filter::should_drop;

/// Amber Typing fault raised by the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypingFault {
    ModelTooSlow,
}

impl TypingFault {
    pub fn message(self) -> &'static str {
        match self {
            TypingFault::ModelTooSlow => {
                "Speech model is too slow for this PC. Choose a smaller model in Settings."
            }
        }
    }
}

const SAMPLES_PER_MS: u64 = 16;

/// Output seam: types text into the focused text field.
pub trait TextSink {
    fn type_text(&mut self, text: &str);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StreamingConfig {
    /// A streaming decode taking longer than this, and longer than `slow_decode_share` of
    /// the audio it covers, is slow.
    pub slow_decode_ms: Millis,
    /// A backlog is decoded in one go, so a decoder taking 1-2 s for 5-10 s of audio (the
    /// small model on an Intel Iris GPU or a laptop CPU) keeps up: words come in larger
    /// groups. Only one slower than this share of real time falls behind.
    pub slow_decode_share: f32,
    /// This many slow streaming decodes in a row mean the recognizer cannot keep up, and
    /// the Dictation types at pauses instead. One is not enough: a decode of a window that
    /// ends mid-word can take a few times longer than the next one.
    pub slow_decodes_in_a_row: u32,
    /// Non-speech this long ends the utterance (in both modes); anything
    /// shorter stays in the audio so a sentence is never spliced together.
    pub pause_ms: Millis,
    /// This much of the non-speech audio just before speech is kept and put in
    /// front of it, so a word the voice gate only caught late is not clipped.
    /// Silero often misses a word's onset for longer than one chunk: with 400 or
    /// 600 ms, "ask not" after a pause in the jfk clip decoded as "As not".
    pub preroll_ms: Millis,
    /// Up to this many characters of the text already typed are given to the
    /// recognizer as context for the next utterance.
    pub prompt_chars: usize,
    /// Segments at or above this no-speech probability are dropped.
    pub no_speech_threshold: f32,
    /// A single utterance is capped at this many 16 kHz samples (about 15 s).
    pub max_utterance_samples: usize,
    /// Decoder lag behind real time beyond which the Dictation ends with a fault.
    pub too_slow_ms: Millis,
    /// With the language "auto", the language is detected at the first decode of each
    /// utterance, again once it has this much speech, and again at
    /// `last_language_check_ms`; later decodes of the utterance keep the last choice.
    pub recheck_language_ms: Millis,
    pub last_language_check_ms: Millis,
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            slow_decode_ms: 1000,
            slow_decode_share: 0.5,
            slow_decodes_in_a_row: 2,
            pause_ms: 700,
            preroll_ms: 1000,
            prompt_chars: 200,
            no_speech_threshold: 0.6,
            max_utterance_samples: 15_000 * SAMPLES_PER_MS as usize,
            too_slow_ms: 30_000,
            recheck_language_ms: 1_800,
            last_language_check_ms: 3_000,
        }
    }
}

/// One Dictation's Streaming insertion.
pub struct StreamingInsertion<R: Recognizer, V: VoiceGate, T: TextSink, C: Clock> {
    recognizer: R,
    gate: V,
    sink: T,
    clock: C,
    config: StreamingConfig,
    language: String,
    /// "auto" only: the languages the user speaks (empty: any).
    candidates: Vec<String>,
    /// "auto" only: the language decodes use, preferred at the next detection.
    current_language: Option<String>,
    /// "auto" only: the last language chosen with confidence this Dictation.
    confirmed_language: Option<String>,
    /// Detections made in the open utterance (0 to 3, see `recheck_language_ms`).
    language_checks: usize,
    audio: Vec<f32>,
    previous: Vec<String>,
    typed_words: usize,
    typed_any: bool,
    fallback: bool,
    /// Slow streaming decodes in a row.
    slow_decodes: u32,
    /// How long the decode that gave the last words took, without language detection or
    /// the decode in the language it replaced.
    decode_ms: Millis,
    /// Non-speech samples since the last speech in the open utterance.
    quiet_samples: usize,
    /// The tail of the most recent non-speech audio not kept in an utterance.
    preroll: Vec<f32>,
    /// Everything typed this Dictation.
    typed: String,
    /// Context given to the recognizer for the current utterance, and the language it is
    /// written in: decodes in another language get no prompt.
    prompt: Option<String>,
    prompt_language: Option<String>,
    /// The text typed in `context_language` since the language last changed: the source of
    /// the next prompt, so a prompt never mixes languages.
    context: String,
    context_language: Option<String>,
    /// The language the last decode used (after any language check).
    decoded_language: String,
    start: Option<Millis>,
    fed_samples: u64,
    fault: Option<TypingFault>,
    /// The words of the last decode and the utterance length it covered.
    last_decode: Option<(usize, Vec<String>)>,
    /// Speech was pushed that no streaming decode has seen yet.
    undecoded: bool,
    /// Pre-roll at the start of the open utterance: not speech, so language detection
    /// checkpoints count from its end.
    preroll_samples: usize,
}

impl<R: Recognizer, V: VoiceGate, T: TextSink, C: Clock> StreamingInsertion<R, V, T, C> {
    pub fn new(
        recognizer: R,
        gate: V,
        sink: T,
        clock: C,
        config: StreamingConfig,
        language: &str,
    ) -> Self {
        Self {
            recognizer,
            gate,
            sink,
            clock,
            config,
            language: language.into(),
            candidates: Vec::new(),
            current_language: None,
            confirmed_language: None,
            language_checks: 0,
            audio: Vec::new(),
            previous: Vec::new(),
            typed_words: 0,
            typed_any: false,
            fallback: false,
            slow_decodes: 0,
            decode_ms: 0,
            quiet_samples: 0,
            preroll: Vec::new(),
            typed: String::new(),
            prompt: None,
            prompt_language: None,
            context: String::new(),
            context_language: None,
            decoded_language: String::new(),
            start: None,
            fed_samples: 0,
            fault: None,
            last_decode: None,
            undecoded: false,
            preroll_samples: 0,
        }
    }

    /// With "auto": prefer `language` (the one the last Dictation was confident of), and
    /// choose only among `candidates` (the languages the user speaks; empty for any).
    pub fn with_auto_language(mut self, language: Option<&str>, candidates: &[String]) -> Self {
        self.current_language = language.map(Into::into);
        self.candidates = candidates.to_vec();
        self
    }

    /// With "auto": the last language this Dictation chose with confidence, the one to
    /// prefer next time. `None` for a fixed language or without confidence.
    pub fn detected_language(&self) -> Option<&str> {
        self.confirmed_language.as_deref()
    }

    /// The Typing fault that ended this Dictation, if any.
    pub fn fault(&self) -> Option<TypingFault> {
        self.fault
    }

    /// Feed newly captured audio; may type text.
    pub fn feed(&mut self, samples: &[f32]) {
        self.push(samples);
        self.decode_pending();
    }

    /// Gate and keep newly captured audio without a streaming decode yet.
    /// Pushing a backlog chunk by chunk and calling [`Self::decode_pending`]
    /// once decodes it all in one go, so a slow decoder never falls further
    /// behind by decoding every chunk of the backlog separately.
    pub fn push(&mut self, samples: &[f32]) {
        if samples.is_empty() || self.fault.is_some() {
            return;
        }
        let now = self.clock.now();
        self.start.get_or_insert(now);
        self.fed_samples += samples.len() as u64;
        if !self.gate.is_speech(samples) {
            self.on_silence(samples);
            return;
        }
        self.quiet_samples = 0;
        if self.audio.is_empty() {
            // Speech starts an utterance: the gate needs a stretch of speech
            // before it says so, and the audio just before may hold its start.
            let preroll = std::mem::take(&mut self.preroll);
            self.append(&preroll);
            self.preroll_samples = preroll.len().min(self.audio.len());
        }
        self.append(samples);
    }

    /// Add audio to the utterance, splitting it at the length cap.
    fn append(&mut self, samples: &[f32]) {
        let mut rest = samples;
        while !rest.is_empty() && self.fault.is_none() {
            let room = self
                .config
                .max_utterance_samples
                .saturating_sub(self.audio.len());
            let (part, tail) = rest.split_at(room.min(rest.len()));
            self.audio.extend_from_slice(part);
            rest = tail;
            if self.audio.len() >= self.config.max_utterance_samples {
                self.finish_utterance();
                self.undecoded = false;
            } else {
                self.undecoded = true;
            }
        }
    }

    /// Run one streaming decode over audio pushed since the last one (none in
    /// fallback mode, which decodes at pauses instead).
    pub fn decode_pending(&mut self) {
        if std::mem::take(&mut self.undecoded) && !self.fallback && self.fault.is_none() {
            self.stream_decode();
        }
    }

    /// Non-speech never starts an utterance. Inside one, a short quiet moment
    /// stays in the audio; a pause ends the utterance at a natural boundary.
    fn on_silence(&mut self, samples: &[f32]) {
        if !self.audio.is_empty() {
            self.quiet_samples += samples.len();
            let pause = (self.config.pause_ms * SAMPLES_PER_MS) as usize;
            if self.quiet_samples < pause {
                self.append(samples);
                return;
            }
            self.finish_utterance();
            self.undecoded = false;
        }
        self.keep_preroll(samples);
    }

    fn keep_preroll(&mut self, samples: &[f32]) {
        let keep = (self.config.preroll_ms * SAMPLES_PER_MS) as usize;
        self.preroll.extend_from_slice(samples);
        let excess = self.preroll.len().saturating_sub(keep);
        self.preroll.drain(..excess);
    }

    fn stream_decode(&mut self) {
        let words = self.decode();
        // A language check costs time at a few points of an utterance; it is not the
        // decoder falling behind.
        let took = self.decode_ms;
        let audio_ms = self.audio.len() as u64 / SAMPLES_PER_MS;
        if took > self.config.slow_decode_ms
            && took as f32 > audio_ms as f32 * self.config.slow_decode_share
        {
            self.slow_decodes += 1;
            self.fallback = self.slow_decodes >= self.config.slow_decodes_in_a_row;
        } else {
            self.slow_decodes = 0;
        }
        if self.check_too_slow(&words) {
            return;
        }
        let agreed = self
            .previous
            .iter()
            .zip(&words)
            .take_while(|(a, b)| same_word(a, b))
            .count();
        // Quiet audio after the words changed none of them: the last word is finished too.
        let settled = self.quiet_samples > 0
            && !words.is_empty()
            && words.len() == self.previous.len()
            && agreed == words.len();
        self.previous = words.clone();
        // Otherwise hold back the last agreed word until a later decode confirms it.
        // Agreed words are typed as the newest decode spells them: each has an agreed word
        // after it, so its punctuation is not a guessed sentence end.
        let upto = if settled {
            words.len()
        } else {
            agreed.saturating_sub(1)
        };
        self.type_words(&words, upto);
    }

    /// Decode the whole utterance, type it all and start a fresh utterance.
    fn finish_utterance(&mut self) {
        let words = self.final_words();
        self.type_words(&words, words.len());
        self.audio.clear();
        self.language_checks = 0;
        self.preroll_samples = 0;
        self.last_decode = None;
        self.previous.clear();
        self.typed_words = 0;
        self.quiet_samples = 0;
        self.prompt = prompt_tail(&self.context, self.config.prompt_chars);
        self.prompt_language = self.context_language.clone();
        self.check_too_slow(&words);
    }

    /// If the decoder is too far behind real time, type what was captured and end.
    fn check_too_slow(&mut self, words: &[String]) -> bool {
        let start = self.start.unwrap_or(0);
        let elapsed = self.clock.now().saturating_sub(start);
        let audio_ms = self.fed_samples / SAMPLES_PER_MS;
        if elapsed.saturating_sub(audio_ms) > self.config.too_slow_ms {
            self.type_words(words, words.len());
            self.audio.clear();
            self.last_decode = None;
            self.fault = Some(TypingFault::ModelTooSlow);
            return true;
        }
        false
    }

    /// End the Dictation: decode what is left and type every pending word.
    pub fn end(&mut self) {
        if self.audio.is_empty() || self.fault.is_some() {
            return;
        }
        let words = self.final_words();
        self.type_words(&words, words.len());
        self.audio.clear();
    }

    /// The words of the whole utterance: audio no decode has seen yet needs one; otherwise
    /// the last decode is final (an utterance ends after quiet audio a streaming decode
    /// already covered).
    fn final_words(&mut self) -> Vec<String> {
        match self.last_decode.take() {
            Some((len, words)) if len == self.audio.len() => words,
            _ => self.decode(),
        }
    }

    fn decode(&mut self) -> Vec<String> {
        let words = self.decode_audio();
        self.last_decode = Some((self.audio.len(), words.clone()));
        words
    }

    fn decode_audio(&mut self) -> Vec<String> {
        let language = self.decode_language();
        let mut started = self.clock.now();
        let prompt = prompt_in(&self.prompt, &self.prompt_language, &language);
        let mut segments = self.recognizer.recognize(&self.audio, &language, prompt);
        let mut ended = self.clock.now();
        let mut used = language;
        if let Some(changed) = self.detect_language(&used) {
            // The prompt is in the language just rejected: a decode in another language
            // with it tends to translate (ADR 0001, cause 3).
            let prompt = prompt_in(&self.prompt, &self.prompt_language, &changed);
            started = self.clock.now();
            segments = self.recognizer.recognize(&self.audio, &changed, prompt);
            ended = self.clock.now();
            used = changed;
        }
        self.decode_ms = ended.saturating_sub(started);
        self.decoded_language = used;
        segments
            .iter()
            .filter(|s| !should_drop(s, self.config.no_speech_threshold))
            .flat_map(|s| {
                if s.words.is_empty() {
                    s.text
                        .split_whitespace()
                        .map(String::from)
                        .collect::<Vec<_>>()
                } else {
                    s.words.iter().map(|w| w.text.trim().to_string()).collect()
                }
            })
            .filter(|w| !w.is_empty())
            .collect()
    }

    /// The language to decode the utterance in: with "auto" the language in use, else the
    /// user's first language, else English, the language Whisper knows best; the detection
    /// right after the decode corrects it. Never Whisper's own "auto": it detects at the
    /// encoder size the decode before left, the full 30 s after a load.
    fn decode_language(&self) -> String {
        if !is_auto(&self.language) {
            return self.language.clone();
        }
        self.current_language
            .clone()
            .or_else(|| self.candidates.first().cloned())
            .unwrap_or_else(|| "en".into())
    }

    /// With "auto", at a few lengths of each utterance: detect the language in the audio
    /// just decoded in `decoded_in`. The language that needs decoding again, if it differs.
    fn detect_language(&mut self, decoded_in: &str) -> Option<String> {
        if !is_auto(&self.language) {
            return None;
        }
        // Speech so far: the thresholds were measured after the pre-roll.
        let audio_ms =
            self.audio.len().saturating_sub(self.preroll_samples) as u64 / SAMPLES_PER_MS;
        let checkpoints = [
            0,
            self.config.recheck_language_ms,
            self.config.last_language_check_ms,
        ];
        let due = checkpoints.iter().filter(|&&c| audio_ms >= c).count();
        if due <= self.language_checks {
            return None;
        }
        self.language_checks = due;
        let probs = self.recognizer.last_decode_language_probs();
        let c = choose(self.current_language.as_deref(), &self.candidates, &probs)?;
        if c.confident {
            self.confirmed_language = Some(c.language.clone());
        }
        self.current_language = Some(c.language.clone());
        (c.language != decoded_in).then_some(c.language)
    }

    fn type_words(&mut self, words: &[String], upto: usize) {
        let upto = upto.min(words.len());
        if upto <= self.typed_words {
            return;
        }
        let mut text = String::new();
        let mut last = self.typed.chars().last();
        for w in &words[self.typed_words..upto] {
            if let (Some(prev), Some(next)) = (last, w.chars().next()) {
                if needs_space(prev, next) {
                    text.push(' ');
                }
            }
            text.push_str(w);
            last = w.chars().last().or(last);
        }
        self.sink.type_text(&text);
        self.typed.push_str(&text);
        if self.context_language.as_deref() != Some(self.decoded_language.as_str()) {
            self.context.clear();
            self.context_language = Some(self.decoded_language.clone());
        }
        self.context.push_str(&text);
        self.typed_any = true;
        self.typed_words = upto;
    }
}

/// `prompt` when it is written in `language`, the language of the decode.
fn prompt_in<'a>(
    prompt: &'a Option<String>,
    prompt_language: &Option<String>,
    language: &str,
) -> Option<&'a str> {
    prompt
        .as_deref()
        .filter(|_| prompt_language.as_deref() == Some(language))
}

/// Two decodes agree on a word when it differs at most in case and in the punctuation at
/// its edges: the last word of a decode often carries a guessed sentence end ("world.")
/// that the next decode changes ("world,"). Diacritics and inner marks count ("že" is not
/// "ze", "don't" is not "dont"). A word of punctuation alone is compared exactly.
fn same_word(a: &str, b: &str) -> bool {
    let core = |w: &str| {
        w.trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    };
    let (ca, cb) = (core(a), core(b));
    if ca.is_empty() || cb.is_empty() {
        a == b
    } else {
        ca == cb
    }
}

fn is_auto(language: &str) -> bool {
    language.is_empty() || language == "auto"
}

/// Words are separated by a space, except where either side is in a script
/// written without spaces (Chinese, Japanese, Thai and the like).
fn needs_space(prev: char, next: char) -> bool {
    !(spaceless(prev) || spaceless(next))
}

fn spaceless(c: char) -> bool {
    matches!(c as u32,
        0x0E00..=0x0EFF // Thai, Lao
        | 0x1000..=0x109F // Myanmar
        | 0x1780..=0x17FF // Khmer
        | 0x2E80..=0x2FDF // CJK radicals
        | 0x3000..=0x303F // CJK punctuation
        | 0x3040..=0x30FF // Hiragana, Katakana
        | 0x3100..=0x312F // Bopomofo
        | 0x31F0..=0x31FF // Katakana extensions
        | 0x3400..=0x4DBF // CJK extension A
        | 0x4E00..=0x9FFF // CJK unified ideographs
        | 0xF900..=0xFAFF // CJK compatibility ideographs
        | 0xFF00..=0xFFEF // Full-width forms
        | 0x20000..=0x2FFFF) // CJK extensions B+
}

/// The last `max_chars` characters of `typed`, starting at a word boundary.
fn prompt_tail(typed: &str, max_chars: usize) -> Option<String> {
    let typed = typed.trim();
    let n = typed.chars().count();
    let tail = if n <= max_chars {
        typed
    } else {
        let cut: String = typed.chars().skip(n - max_chars).collect();
        let (_, rest) = cut.split_once(char::is_whitespace).unwrap_or(("", &cut));
        return Some(rest.trim_start().to_string()).filter(|t| !t.is_empty());
    };
    Some(tail.to_string()).filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakeClock, FakeRecognizer, FakeVoiceGate};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct FakeSink(Rc<RefCell<Vec<String>>>);
    impl TextSink for FakeSink {
        fn type_text(&mut self, text: &str) {
            self.0.borrow_mut().push(text.into());
        }
    }
    impl FakeSink {
        fn typed(&self) -> String {
            self.0.borrow().concat()
        }
    }

    /// Recognizer wrapper that makes each decode take `ms` on the fake clock.
    /// It also records each decode's window length and prompt.
    struct Timed(
        FakeRecognizer,
        FakeClock,
        Millis,
        Rc<RefCell<Vec<usize>>>,
        Rc<RefCell<Vec<Option<String>>>>,
    );
    impl Recognizer for Timed {
        fn recognize(&mut self, a: &[f32], l: &str, p: Option<&str>) -> Vec<Segment> {
            self.3.borrow_mut().push(a.len());
            self.4.borrow_mut().push(p.map(Into::into));
            self.1.advance(self.2);
            self.0.recognize(a, l, p)
        }
    }

    fn seg(text: &str) -> Vec<Segment> {
        vec![Segment {
            text: text.into(),
            words: vec![],
            no_speech_prob: 0.0,
        }]
    }

    fn seg_nsp(text: &str, p: f32) -> Vec<Segment> {
        vec![Segment {
            text: text.into(),
            words: vec![],
            no_speech_prob: p,
        }]
    }

    struct Rig {
        ins: StreamingInsertion<Timed, FakeVoiceGate, FakeSink, FakeClock>,
        sink: FakeSink,
        lens: Rc<RefCell<Vec<usize>>>,
        prompts: Rc<RefCell<Vec<Option<String>>>>,
    }

    fn rig(script: Vec<&str>, decode_ms: Millis) -> Rig {
        rig_segs(script.into_iter().map(seg).collect(), decode_ms)
    }

    fn rig_segs(script: Vec<Vec<Segment>>, decode_ms: Millis) -> Rig {
        let clock = FakeClock::new();
        let sink = FakeSink::default();
        let lens = Rc::new(RefCell::new(Vec::new()));
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let mut rec = FakeRecognizer::new();
        for s in script {
            rec = rec.then(s);
        }
        let ins = StreamingInsertion::new(
            Timed(rec, clock.clone(), decode_ms, lens.clone(), prompts.clone()),
            FakeVoiceGate(0.5),
            sink.clone(),
            clock.clone(),
            StreamingConfig::default(),
            "en",
        );
        Rig {
            ins,
            sink,
            lens,
            prompts,
        }
    }

    const SPEECH: [f32; 4] = [0.9; 4];
    const SILENCE: [f32; 4] = [0.0; 4];
    /// Non-speech as long as the default pause (700 ms).
    static PAUSE: [f32; 11_200] = [0.0; 11_200];
    /// The default pre-roll (1 s) in samples.
    const PREROLL: usize = 16_000;

    #[test]
    fn types_only_words_two_decodes_agree_on_and_holds_back_the_last() {
        let mut r = rig(
            vec!["hello wor", "hello world how", "hello world how are"],
            10,
        );
        r.ins.feed(&SPEECH);
        assert_eq!(r.sink.typed(), "");
        r.ins.feed(&SPEECH); // agree on "hello": nothing but the held-back word
        assert_eq!(r.sink.typed(), "");
        r.ins.feed(&SPEECH); // agree on "hello world how": type "hello world", hold "how"
        assert_eq!(r.sink.typed(), "hello world");
    }

    #[test]
    fn a_pushed_backlog_costs_one_decode_over_all_of_it() {
        let mut r = rig(vec!["a b c", "a b c d"], 10);
        for _ in 0..3 {
            r.ins.push(&SPEECH);
        }
        r.ins.push(&SILENCE);
        assert!(r.lens.borrow().is_empty(), "push alone never decodes");
        r.ins.decode_pending();
        assert_eq!(
            *r.lens.borrow(),
            vec![16],
            "one decode of the three speech chunks and the quiet moment after them"
        );
        r.ins.decode_pending();
        assert_eq!(r.lens.borrow().len(), 1, "nothing new: no decode");
        r.ins.end(); // the last decode already covers everything
        assert_eq!(r.lens.borrow().len(), 1);
        assert_eq!(r.sink.typed(), "a b c");
    }

    #[test]
    fn later_chunks_get_one_leading_space() {
        let mut r = rig(vec!["a b", "a b c", "a b c d", "a b c d e"], 10);
        for _ in 0..4 {
            r.ins.feed(&SPEECH);
        }
        assert_eq!(*r.sink.0.borrow(), vec!["a", " b", " c"]);
    }

    #[test]
    fn ending_flushes_pending_words_without_trailing_space() {
        let mut r = rig(vec!["hello world", "hello world again"], 10);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH);
        assert_eq!(r.sink.typed(), "hello");
        r.ins.end();
        assert_eq!(r.sink.typed(), "hello world again");
    }

    #[test]
    fn ending_right_after_a_decode_does_not_decode_the_same_audio_again() {
        let mut r = rig(
            vec![
                "hello world",
                "hello world today",
                "this must not be asked for",
            ],
            10,
        );
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH);
        assert_eq!(r.lens.borrow().len(), 2);
        r.ins.end();
        assert_eq!(
            r.lens.borrow().len(),
            2,
            "end() reuses the last decode of the unchanged audio"
        );
        assert_eq!(r.sink.typed(), "hello world today");
    }

    #[test]
    fn ending_decodes_audio_that_no_decode_has_seen() {
        let mut r = rig(vec!["hello", "hello world", "hello world"], 1500);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH); // the second slow decode in a row: fallback mode
        assert_eq!(r.lens.borrow().len(), 2);
        r.ins.feed(&SPEECH);
        r.ins.end();
        assert_eq!(
            r.lens.borrow().len(),
            2 + 1,
            "audio fed after the last decode is decoded at the end"
        );
    }

    #[test]
    fn slow_recognizer_falls_back_to_typing_whole_utterance_on_pause() {
        let mut r = rig(vec!["hello", "hello wor", "hello world"], 1500);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH); // the second slow decode in a row: fallback mode
        r.ins.feed(&SPEECH);
        assert_eq!(
            r.lens.borrow().len(),
            2,
            "no streaming decodes in fallback mode"
        );
        assert_eq!(r.sink.typed(), "");
        r.ins.feed(&PAUSE);
        assert_eq!(r.sink.typed(), "hello world");
        r.ins.end();
        assert_eq!(r.sink.typed(), "hello world");
    }

    #[test]
    fn one_slow_decode_keeps_streaming() {
        let clock = FakeClock::new();
        let sink = FakeSink::default();
        let rec = FakeRecognizer::new()
            .then(seg("a b"))
            .then(seg("a b c"))
            .then(seg("a b c d"));
        let lens = Rc::new(RefCell::new(Vec::new()));
        // The first decode is slow, the next ones are fast.
        struct SlowOnce(FakeRecognizer, FakeClock, bool, Rc<RefCell<Vec<usize>>>);
        impl Recognizer for SlowOnce {
            fn recognize(&mut self, a: &[f32], l: &str, p: Option<&str>) -> Vec<Segment> {
                self.3.borrow_mut().push(a.len());
                self.1.advance(if std::mem::take(&mut self.2) {
                    1500
                } else {
                    10
                });
                self.0.recognize(a, l, p)
            }
        }
        let mut ins = StreamingInsertion::new(
            SlowOnce(rec, clock.clone(), true, lens.clone()),
            FakeVoiceGate(0.5),
            sink.clone(),
            clock,
            StreamingConfig::default(),
            "en",
        );
        for _ in 0..3 {
            ins.feed(&SPEECH);
        }
        assert_eq!(lens.borrow().len(), 3, "still a decode per chunk");
        assert_eq!(sink.typed(), "a b", "words still appear while speaking");
    }

    #[test]
    fn decodes_over_a_second_that_keep_up_with_the_audio_keep_streaming() {
        // 1.5 s per decode of 4 s chunks: slower than a second, faster than half real time.
        let mut r = rig(vec!["a b", "a b c", "a b c d"], 1500);
        for _ in 0..3 {
            r.ins.feed(&[0.9; 64_000]);
        }
        assert_eq!(r.lens.borrow().len(), 3, "still a decode per chunk");
        assert_eq!(r.sink.typed(), "a b");
    }

    #[test]
    fn fallback_utterances_are_separated_by_one_space() {
        let mut r = rig(vec!["one", "one two", "three"], 1500);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH); // fallback mode
        r.ins.feed(&PAUSE);
        assert_eq!(r.sink.typed(), "one two");
        r.ins.feed(&SPEECH);
        r.ins.end();
        assert_eq!(r.sink.typed(), "one two three");
    }

    #[test]
    fn a_pause_ends_the_utterance_in_streaming_mode_and_types_all_of_it() {
        let mut r = rig(vec!["hello wor", "hello world", "next"], 10);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SILENCE); // a short quiet moment stays in the audio
        assert_eq!(*r.lens.borrow(), vec![4, 8]);
        r.ins.feed(&PAUSE);
        assert_eq!(
            r.sink.typed(),
            "hello world",
            "the pause flushes every word"
        );
        assert_eq!(
            r.lens.borrow().len(),
            2,
            "the last decode already covered the quiet moment: no closing decode"
        );
        r.ins.feed(&SPEECH);
        assert_eq!(
            r.lens.borrow()[2],
            PAUSE.len() + 4,
            "a fresh utterance: the pause as pre-roll, and new speech only"
        );
    }

    #[test]
    fn quiet_audio_that_changes_no_word_types_the_held_back_word_at_once() {
        let mut r = rig(vec!["hello wor", "hello world", "hello world"], 10);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH);
        assert_eq!(r.sink.typed(), "", "\"hello\" agreed, but held back");
        r.ins.feed(&SILENCE);
        assert_eq!(
            r.sink.typed(),
            "hello world",
            "before the pause ends the utterance"
        );
        r.ins.feed(&PAUSE);
        assert_eq!(r.sink.typed(), "hello world");
        assert_eq!(r.lens.borrow().len(), 3, "and no closing decode");
    }

    #[test]
    fn quiet_audio_that_changes_a_word_still_holds_the_last_one_back() {
        let mut r = rig(vec!["hello wor", "hello world", "hello word."], 10);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SILENCE);
        assert_eq!(
            r.sink.typed(),
            "",
            "\"world\" became \"word.\": only \"hello\" agreed, and it is still held back"
        );
        r.ins.feed(&PAUSE);
        assert_eq!(r.sink.typed(), "hello word.");
    }

    #[test]
    fn speech_gets_the_audio_just_before_it_as_preroll() {
        let mut r = rig(vec!["hello"], 10);
        r.ins.feed(&vec![0.0; 20_000]); // more non-speech than the pre-roll keeps
        assert!(r.lens.borrow().is_empty());
        r.ins.feed(&SPEECH);
        assert_eq!(*r.lens.borrow(), vec![PREROLL + 4]);
    }

    #[test]
    fn preroll_is_never_longer_than_there_was_audio() {
        let mut r = rig(vec!["hello"], 10);
        r.ins.feed(&SILENCE);
        r.ins.feed(&SPEECH);
        assert_eq!(*r.lens.borrow(), vec![8]);
    }

    #[test]
    fn a_word_whose_punctuation_or_case_changed_still_counts_as_agreed() {
        // The last word of a decode often gets a guessed sentence end that the next decode
        // replaces: "world." then "world,".
        let mut r = rig(
            vec!["Hello world.", "Hello world, how", "Hello world, how are"],
            10,
        );
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH);
        assert_eq!(
            r.sink.typed(),
            "Hello",
            "agreed on two words, held one back"
        );
        r.ins.feed(&SPEECH);
        assert_eq!(
            r.sink.typed(),
            "Hello world,",
            "typed as the newest decode spells it"
        );
    }

    #[test]
    fn quiet_audio_that_only_adds_the_final_punctuation_settles_the_utterance() {
        let mut r = rig(vec!["Hello world", "Hello world", "Hello world."], 10);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH);
        assert_eq!(r.sink.typed(), "Hello");
        r.ins.feed(&SILENCE); // shorter than a pause: stays in the utterance
        assert_eq!(r.sink.typed(), "Hello world.");
    }

    #[test]
    fn words_differing_in_diacritics_do_not_agree() {
        // Slovak "ze" and "že" are different words (and Slovak and Czech spellings
        // differ by such marks): only case and edge punctuation are ignored.
        let mut r = rig(vec!["ze je", "že je to", "že je to tak"], 10);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH);
        assert_eq!(r.sink.typed(), "");
        r.ins.feed(&SPEECH);
        assert_eq!(r.sink.typed(), "že je");
    }

    #[test]
    fn same_word_ignores_case_and_edge_punctuation_only() {
        assert!(same_word("World.", "world,"));
        assert!(same_word("\"Hi\"", "hi"));
        assert!(same_word("don't", "Don't?"));
        assert!(!same_word("don't", "dont"));
        assert!(!same_word("že", "ze"));
        assert!(!same_word("—", "…"), "punctuation alone compares exactly");
        assert!(same_word("…", "…"));
    }

    #[test]
    fn the_text_typed_so_far_is_the_prompt_for_the_next_utterance() {
        let mut r = rig(vec!["Hello there.", "and then more"], 10);
        r.ins.feed(&SPEECH);
        r.ins.feed(&PAUSE);
        r.ins.feed(&SPEECH);
        r.ins.end();
        assert_eq!(r.sink.typed(), "Hello there. and then more");
        let prompts = r.prompts.borrow();
        assert_eq!(prompts[0], None, "nothing typed yet: no prompt");
        assert_eq!(prompts[1].as_deref(), Some("Hello there."));
    }

    #[test]
    fn spaceless_scripts_are_typed_without_spaces_between_words_or_utterances() {
        let mut r = rig(vec!["你好", "你好 世界", "谢谢。", "Hi"], 10);
        r.ins.feed(&SPEECH);
        r.ins.feed(&SPEECH);
        r.ins.feed(&PAUSE);
        assert_eq!(r.sink.typed(), "你好世界");
        r.ins.feed(&SPEECH);
        r.ins.feed(&PAUSE);
        assert_eq!(r.sink.typed(), "你好世界谢谢。");
        r.ins.feed(&SPEECH);
        r.ins.end();
        assert_eq!(r.sink.typed(), "你好世界谢谢。Hi");
    }

    #[test]
    fn prompt_tail_keeps_whole_words_within_the_limit() {
        assert_eq!(prompt_tail("", 10), None);
        assert_eq!(prompt_tail(" short ", 10).as_deref(), Some("short"));
        assert_eq!(
            prompt_tail("one two three four", 10).as_deref(),
            Some("four"),
            "\"ree four\" is cut mid-word, so its first word goes"
        );
        assert_eq!(prompt_tail("ab čď ěf", 5).as_deref(), Some("ěf"));
    }

    #[test]
    fn silence_and_noise_never_reach_the_recognizer_or_type() {
        let mut r = rig(vec!["you", "thank you"], 10);
        for _ in 0..5 {
            r.ins.feed(&SILENCE);
            r.ins.feed(&[0.2; 4]); // noise below the gate threshold
        }
        r.ins.end();
        assert_eq!(r.sink.typed(), "");
        assert!(r.lens.borrow().is_empty());
    }

    #[test]
    fn blocklisted_segments_are_dropped() {
        let mut r = rig(vec!["Thanks for watching!"], 10);
        r.ins.feed(&SPEECH);
        r.ins.end();
        assert_eq!(r.sink.typed(), "");
    }

    #[test]
    fn high_no_speech_probability_segments_are_dropped_but_others_kept() {
        let mut segs = seg_nsp("ghost words", 0.9);
        segs.extend(seg_nsp("real words", 0.1));
        let mut r = rig_segs(vec![segs], 10);
        r.ins.feed(&SPEECH);
        r.ins.end();
        assert_eq!(r.sink.typed(), "real words");
    }

    #[test]
    fn utterance_over_the_cap_is_split_and_every_part_is_typed() {
        let clock = FakeClock::new();
        let sink = FakeSink::default();
        let rec = FakeRecognizer::new()
            .then(seg("first part"))
            .then(seg("second part"));
        let cfg = StreamingConfig {
            max_utterance_samples: 8,
            ..StreamingConfig::default()
        };
        let lens = Rc::new(RefCell::new(Vec::new()));
        let mut ins = StreamingInsertion::new(
            Timed(rec, clock.clone(), 10, lens.clone(), Default::default()),
            FakeVoiceGate(0.5),
            sink.clone(),
            clock,
            cfg,
            "en",
        );
        ins.feed(&[0.9; 12]); // 8 fill the cap and flush; 4 start the next utterance
        assert_eq!(sink.typed(), "first part");
        ins.end();
        assert_eq!(sink.typed(), "first part second part");
        assert_eq!(*lens.borrow(), vec![8, 4]);
    }

    #[test]
    fn decoder_over_30s_behind_ends_with_too_slow_fault_and_types_captured_audio() {
        let mut r = rig(vec!["captured so far"], 40_000);
        r.ins.feed(&[0.9; 16_000]); // 1 s of audio, decode took 40 s
        assert_eq!(r.ins.fault(), Some(TypingFault::ModelTooSlow));
        assert_eq!(r.sink.typed(), "captured so far");
        assert_eq!(
            TypingFault::ModelTooSlow.message(),
            "Speech model is too slow for this PC. Choose a smaller model in Settings."
        );
        r.ins.feed(&SPEECH);
        r.ins.end();
        assert_eq!(r.sink.typed(), "captured so far");
    }

    #[test]
    fn modest_decode_lag_is_not_a_fault() {
        let mut r = rig(vec!["a b", "a b c"], 5_000);
        r.ins.feed(&[0.9; 16_000]);
        assert_eq!(r.ins.fault(), None);
    }
    /// Records the language and prompt of each decode and the length of each language
    /// detection.
    struct Langs(
        FakeRecognizer,
        Rc<RefCell<Vec<String>>>,
        Rc<RefCell<Vec<usize>>>,
        Rc<RefCell<Vec<Option<String>>>>,
    );
    impl Recognizer for Langs {
        fn recognize(&mut self, a: &[f32], l: &str, p: Option<&str>) -> Vec<Segment> {
            self.1.borrow_mut().push(l.into());
            self.3.borrow_mut().push(p.map(Into::into));
            self.0.recognize(a, l, p)
        }
        fn last_decode_language_probs(&mut self) -> Vec<(&'static str, f32)> {
            if let Some((len, ..)) = self.0.calls.last() {
                self.2.borrow_mut().push(*len);
            }
            self.0.last_decode_language_probs()
        }
    }

    /// 1 ms of speech.
    const MS: [f32; 16] = [0.9; 16];

    struct AutoRig {
        ins: StreamingInsertion<Langs, FakeVoiceGate, FakeSink, FakeClock>,
        langs: Rc<RefCell<Vec<String>>>,
        detects: Rc<RefCell<Vec<usize>>>,
        prompts: Rc<RefCell<Vec<Option<String>>>>,
        sink: FakeSink,
    }

    /// "auto" with detections at 0, 2 and 3 ms of speech.
    fn auto_rig(rec: FakeRecognizer, last: Option<&str>, candidates: &[&str]) -> AutoRig {
        let langs = Rc::new(RefCell::new(Vec::new()));
        let detects = Rc::new(RefCell::new(Vec::new()));
        let cfg = StreamingConfig {
            recheck_language_ms: 2,
            last_language_check_ms: 3,
            ..StreamingConfig::default()
        };
        let candidates: Vec<String> = candidates.iter().map(|c| c.to_string()).collect();
        let prompts = Rc::new(RefCell::new(Vec::new()));
        let sink = FakeSink::default();
        let ins = StreamingInsertion::new(
            Langs(rec, langs.clone(), detects.clone(), prompts.clone()),
            FakeVoiceGate(0.5),
            sink.clone(),
            FakeClock::new(),
            cfg,
            "auto",
        )
        .with_auto_language(last, &candidates);
        AutoRig {
            ins,
            langs,
            detects,
            prompts,
            sink,
        }
    }

    #[test]
    fn the_prompt_is_only_given_to_decodes_in_its_own_language() {
        // A Slovak prompt in front of English audio pushes Whisper to translate (ADR 0001,
        // cause 3), so text typed in one language is never the prompt in another.
        let rec = FakeRecognizer::new()
            .then(seg("Idem do mesta."))
            .detects(vec![("sk", 0.9)])
            // Next utterance: decoded in Slovak, detected as English, decoded again.
            .then(seg("Idem do mesta."))
            .detects(vec![("en", 0.95)])
            .then(seg("Good morning."))
            // Then an English utterance.
            .then(seg("How are you?"))
            .detects(vec![("en", 0.95)]);
        let mut r = auto_rig(rec, None, &["sk", "en"]);
        r.ins.feed(&MS);
        r.ins.feed(&PAUSE);
        r.ins.feed(&MS);
        r.ins.feed(&PAUSE);
        r.ins.feed(&MS);
        r.ins.end();
        assert_eq!(r.sink.typed(), "Idem do mesta. Good morning. How are you?");
        assert_eq!(*r.langs.borrow(), vec!["sk", "sk", "en", "en"]);
        assert_eq!(
            *r.prompts.borrow(),
            vec![
                None,
                Some("Idem do mesta.".to_string()),
                None, // decoded again in English: the Slovak prompt is dropped
                Some("Good morning.".to_string()), // only text typed in English
            ]
        );
    }

    #[test]
    fn auto_decodes_in_the_users_language_through_a_related_misdetection() {
        // "Idem do mesta." at 0.6 and 1.2 s: Polish, which the user does not speak.
        let rec = FakeRecognizer::new()
            .detects(vec![("pl", 0.75), ("en", 0.02)])
            .detects(vec![("pl", 0.92), ("en", 0.01)]);
        let mut r = auto_rig(rec, Some("en"), &["en", "sk", "cs"]);
        for _ in 0..2 {
            r.ins.feed(&MS);
        }
        assert_eq!(
            *r.langs.borrow(),
            vec!["en", "sk", "sk"],
            "decoded in English, detected, decoded again in Slovak; then Slovak"
        );
        assert_eq!(
            r.ins.detected_language(),
            None,
            "Slovak or Czech: not confident"
        );
    }

    #[test]
    fn auto_detects_at_the_checkpoints_of_every_utterance() {
        let rec = FakeRecognizer::new()
            .detects(vec![("sk", 0.5), ("cs", 0.4)])
            .detects(vec![("sk", 0.9)])
            .detects(vec![("sk", 0.97)])
            .detects(vec![("en", 0.9)]);
        let mut r = auto_rig(rec, None, &["sk", "en"]);
        for _ in 0..6 {
            r.ins.feed(&MS);
        }
        r.ins.feed(&PAUSE);
        r.ins.feed(&MS);
        let preroll = PAUSE.len();
        assert_eq!(
            *r.detects.borrow(),
            vec![16, 32, 48, preroll + 16],
            "at 1, 2 and 3 ms of the first utterance, then from the next one's start"
        );
        assert_eq!(
            *r.langs.borrow(),
            vec!["sk", "sk", "sk", "sk", "sk", "sk", "sk", "en"],
            "one misdetection is not kept for the rest of the Dictation: the next utterance is decoded in Slovak, detected as English and decoded again"
        );
        assert_eq!(r.ins.detected_language(), Some("en"));
    }

    #[test]
    fn the_language_in_use_is_preferred_and_remembered() {
        let rec = FakeRecognizer::new()
            .detects(vec![("en", 0.97)])
            .detects(vec![("sk", 0.3), ("en", 0.25)]);
        let mut r = auto_rig(rec, Some("sk"), &["sk", "en"]);
        r.ins.feed(&MS);
        assert_eq!(r.ins.detected_language(), Some("en"));
        r.ins.feed(&PAUSE);
        r.ins.feed(&MS);
        assert_eq!(
            *r.langs.borrow(),
            vec!["sk", "en", "en"],
            "Slovak decoded again in English; then Slovak at 0.3 is not 1.5 times English at 0.25"
        );
    }

    #[test]
    fn with_nothing_known_the_first_decode_is_english_and_never_whispers_auto() {
        let rec = FakeRecognizer::new().detects(vec![("sk", 0.97)]);
        let mut r = auto_rig(rec, None, &[]);
        r.ins.feed(&MS);
        r.ins.end();
        assert_eq!(
            *r.langs.borrow(),
            vec!["en", "sk"],
            "then decoded again in Slovak"
        );
        let mut r = auto_rig(FakeRecognizer::new(), None, &["sk", "en"]);
        r.ins.feed(&MS);
        assert_eq!(*r.langs.borrow(), vec!["sk"], "the user's first language");
    }

    #[test]
    fn slow_language_checks_do_not_make_the_dictation_type_at_pauses() {
        /// Fast decodes; each language check takes 1.5 s and changes the language.
        struct SlowCheck(FakeClock, Rc<RefCell<usize>>, bool);
        impl Recognizer for SlowCheck {
            fn recognize(&mut self, _: &[f32], _: &str, _: Option<&str>) -> Vec<Segment> {
                *self.1.borrow_mut() += 1;
                self.0.advance(10);
                seg("a b c")
            }
            fn last_decode_language_probs(&mut self) -> Vec<(&'static str, f32)> {
                self.0.advance(1500);
                self.2 = !self.2;
                vec![(if self.2 { "sk" } else { "en" }, 0.99)]
            }
        }
        let clock = FakeClock::new();
        let decodes = Rc::new(RefCell::new(0));
        let mut ins = StreamingInsertion::new(
            SlowCheck(clock.clone(), decodes.clone(), false),
            FakeVoiceGate(0.5),
            FakeSink::default(),
            clock,
            StreamingConfig {
                recheck_language_ms: 2,
                last_language_check_ms: 3,
                ..StreamingConfig::default()
            },
            "auto",
        )
        .with_auto_language(Some("en"), &["en".into(), "sk".into()]);
        for _ in 0..5 {
            ins.feed(&MS);
        }
        assert_eq!(
            *decodes.borrow(),
            3 * 2 + 2,
            "three checks, each with a decode again in the other language, then still a decode per chunk"
        );
    }

    #[test]
    fn a_fixed_language_is_always_used_and_never_detected() {
        let mut r = rig(vec!["a", "a b"], 10);
        r.ins.feed(&[0.9; 64_000]);
        r.ins.end();
        assert_eq!(r.ins.detected_language(), None);
    }
}
