//! Whisper recognizer and Silero voice gate: implementations of the core seams
//! ([`Recognizer`], [`VoiceGate`]) on top of the pinned `whisper-rs` binding.

pub mod gpu;

use aloud_type_core::{Millis, Recognizer, Segment, VoiceGate, Word};
use std::path::Path;
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
    WhisperVadContext, WhisperVadContextParams, WhisperVadParams,
};

/// Pinned versions. `whisper-rs` is pinned with `=` in Cargo.toml and by Cargo.lock; it vendors
/// `whisper-rs-sys` 0.15.0 which vendors whisper.cpp 1.8.3.
pub mod pins {
    pub const WHISPER_RS: &str = "0.16.0";
    pub const WHISPER_RS_SYS: &str = "0.15.0";
    /// whisper.cpp version vendored by `whisper-rs-sys` (reported at runtime by whisper.cpp itself).
    pub const WHISPER_CPP: &str = "1.8.3";
    /// Default Speech model file (ggml `base`, multilingual) and its SHA-256.
    pub const BASE_MODEL_FILE: &str = "ggml-base.bin";
    pub const BASE_MODEL_SHA256: &str =
        "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe";
    /// Silero voice-activity model (ggml port) and its SHA-256.
    pub const VAD_MODEL_FILE: &str = "ggml-silero-v5.1.2.bin";
    pub const VAD_MODEL_SHA256: &str =
        "29940d98d42b91fbd05ce489f3ecf7c72f0a42f027e4875919a28fb4c04ea2cf";
}

#[derive(Debug)]
pub struct RecognizerError(pub String);

impl std::fmt::Display for RecognizerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for RecognizerError {}

fn err(what: &str, e: impl std::fmt::Display) -> RecognizerError {
    RecognizerError(format!("{what}: {e}"))
}

/// Decode threads = min(physical cores - 1, 4), at least 1 (spec, performance targets).
pub fn decode_threads(physical_cores: usize) -> usize {
    physical_cores.saturating_sub(1).clamp(1, 4)
}

pub struct WhisperRecognizer {
    // Kept alive for the state's lifetime.
    _ctx: WhisperContext,
    state: WhisperState,
    threads: usize,
    detected: Option<&'static str>,
    ctx_margin: Option<usize>,
}

/// Encoder frames per 16 kHz sample: Whisper's encoder sees 1500 frames for 30 s.
const SAMPLES_PER_FRAME: usize = 320;
const FULL_AUDIO_CTX: usize = 1500;
/// Default margin: 2.56 s. In decode_bench (tiny.en to small, 3-11 s clips) it was 2.5-9x
/// faster than the full context with the same text; 32 and 64 frames sometimes repeated
/// phrases or added `[BLANK_AUDIO]`.
pub const DEFAULT_AUDIO_CTX_MARGIN: usize = 128;

/// Context sizes are rounded up to a multiple of this. The Vulkan backend compiles a GPU
/// program the first time a matrix size needs it (size class, and whether the size is a
/// multiple of its 32/64/128 alignment); with a context of any length that happened in the
/// middle of a Dictation, and one decode took 1.5-3.7 s instead of 0.2 s (RTX 3060, small
/// model, `latency_replay` example), which sends Streaming insertion into typing only at
/// pauses. Multiples of 128 are always aligned and few enough to compile in advance.
const AUDIO_CTX_STEP: usize = 128;

/// The longest audio the GPU programs are compiled for in advance: Streaming insertion
/// decodes at most about 15 s at a time.
const WARM_UP_MAX_SAMPLES: usize = 16_000 * 15;

/// At most this many tokens per second of audio, plus [`MAX_TOKENS_BASE`]. Speech ran about
/// 6 tokens per second (Slovak, small model). On the GPU a decode of a window ending
/// mid-word sometimes repeated a word until Whisper's limit of 224 tokens, and its retries
/// at higher temperatures took 6.5 s instead of 0.9 s on an Intel Iris; capped, 2.7-4.1 s
/// with the same text.
const MAX_TOKENS_PER_SECOND: usize = 10;
const MAX_TOKENS_BASE: usize = 16;

/// The token cap for a decode of `samples` of audio.
pub fn max_tokens_for(samples: usize) -> usize {
    MAX_TOKENS_BASE + samples * MAX_TOKENS_PER_SECOND / 16_000
}

/// Encoder context for `samples` of audio plus `margin` frames, rounded up to a multiple
/// of [`AUDIO_CTX_STEP`] and capped at the full 30 s. Whisper pads every input to 30 s; a
/// shorter context encodes only what is there.
pub fn audio_ctx_for(samples: usize, margin: usize) -> usize {
    (samples.div_ceil(SAMPLES_PER_FRAME) + margin)
        .next_multiple_of(AUDIO_CTX_STEP)
        .min(FULL_AUDIO_CTX)
}

impl WhisperRecognizer {
    /// Load a ggml model with the spec's default thread count.
    pub fn load(model: &Path) -> Result<Self, RecognizerError> {
        Self::load_with_threads(model, decode_threads(num_cpus::get_physical()))
    }

    /// CPU-only load.
    pub fn load_with_threads(model: &Path, threads: usize) -> Result<Self, RecognizerError> {
        Self::load_on(model, threads, None)
    }

    /// Load on the GPU backend device `gpu_device` (CPU when `None`). Without the `vulkan`
    /// feature there is no GPU backend and a GPU load is an error.
    pub fn load_on(
        model: &Path,
        threads: usize,
        gpu_device: Option<i32>,
    ) -> Result<Self, RecognizerError> {
        let path = model
            .to_str()
            .ok_or_else(|| RecognizerError("non-UTF-8 model path".into()))?;
        if gpu_device.is_some() && !cfg!(feature = "vulkan") {
            return Err(RecognizerError("this build has no GPU backend".into()));
        }
        let mut params = WhisperContextParameters::default();
        params.use_gpu(gpu_device.is_some());
        if let Some(d) = gpu_device {
            params.gpu_device(d);
        }
        let ctx =
            WhisperContext::new_with_params(path, params).map_err(|e| err("load model", e))?;
        let state = ctx.create_state().map_err(|e| err("create state", e))?;
        let mut rec = Self {
            _ctx: ctx,
            state,
            threads: threads.max(1),
            detected: None,
            ctx_margin: Some(DEFAULT_AUDIO_CTX_MARGIN),
        };
        if gpu_device.is_some() {
            rec.warm_up()?;
        }
        Ok(rec)
    }

    /// Decode silence at every context size a Dictation can use, so the GPU programs for
    /// them are compiled now rather than during a Dictation (see [`AUDIO_CTX_STEP`]).
    fn warm_up(&mut self) -> Result<(), RecognizerError> {
        let Some(margin) = self.ctx_margin else {
            return Ok(());
        };
        let last = audio_ctx_for(WARM_UP_MAX_SAMPLES, margin);
        let mut ctx = audio_ctx_for(1, margin);
        while ctx <= last {
            // The longest audio that still gets this context.
            let samples = (ctx - margin) * SAMPLES_PER_FRAME;
            self.try_recognize(&vec![0.0; samples], "en", None)?;
            ctx += AUDIO_CTX_STEP;
        }
        Ok(())
    }

    /// Encode only the audio's length plus `margin` frames (20 ms each) instead of a padded
    /// 30 s; `None` encodes the full 30 s.
    pub fn set_audio_ctx_margin(&mut self, margin: Option<usize>) {
        self.ctx_margin = margin;
    }

    pub fn threads(&self) -> usize {
        self.threads
    }

    /// Language Whisper used for the last decode (the detected one when the language was "auto").
    pub fn last_language(&self) -> Option<&'static str> {
        self.detected
    }

    /// How likely each language is to be the one spoken in `audio` (one encoder pass and
    /// one decoder step). The encoder context is the one the last decode set.
    pub fn try_language_probs(
        &mut self,
        audio: &[f32],
    ) -> Result<Vec<(&'static str, f32)>, RecognizerError> {
        if audio.is_empty() {
            return Ok(Vec::new());
        }
        self.state
            .pcm_to_mel(audio, self.threads)
            .map_err(|e| err("mel", e))?;
        let (_, probs) = self
            .state
            .lang_detect(0, self.threads)
            .map_err(|e| err("detect language", e))?;
        Ok(probs
            .iter()
            .enumerate()
            .filter_map(|(id, &p)| Some((whisper_rs::get_lang_str(id as i32)?, p)))
            .collect())
    }

    pub fn try_recognize(
        &mut self,
        audio: &[f32],
        language: &str,
        prompt: Option<&str>,
    ) -> Result<Vec<Segment>, RecognizerError> {
        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        p.set_n_threads(self.threads as i32);
        p.set_language(Some(if language.is_empty() {
            "auto"
        } else {
            language
        }));
        // Token timestamps are off: nothing reads word timings, so `Word::start_ms`/`end_ms`
        // stay 0. Token probabilities (word confidence) do not need them.
        if let Some(m) = self.ctx_margin {
            p.set_audio_ctx(audio_ctx_for(audio.len(), m) as i32);
        }
        p.set_no_context(true);
        // One segment, so the token cap holds for the whole decode (see MAX_TOKENS_PER_SECOND).
        p.set_single_segment(true);
        p.set_max_tokens(max_tokens_for(audio.len()) as i32);
        p.set_print_special(false);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_timestamps(false);
        if let Some(t) = prompt.filter(|t| !t.is_empty()) {
            p.set_initial_prompt(t);
        }
        self.state.full(p, audio).map_err(|e| err("decode", e))?;
        self.detected = whisper_rs::get_lang_str(self.state.full_lang_id_from_state());

        let mut out = Vec::new();
        for seg in self.state.as_iter() {
            let mut pieces = Vec::new();
            for i in 0..seg.n_tokens() {
                let Some(tok) = seg.get_token(i) else {
                    continue;
                };
                let bytes = tok.to_bytes().map_err(|e| err("token text", e))?;
                let d = tok.token_data();
                pieces.push(TokenPiece {
                    bytes,
                    start_ms: (d.t0.max(0) as Millis) * 10,
                    end_ms: (d.t1.max(0) as Millis) * 10,
                    confidence: tok.token_probability(),
                });
            }
            let words = assemble_words(&pieces);
            out.push(Segment {
                text: seg
                    .to_str_lossy()
                    .map_err(|e| err("segment text", e))?
                    .trim()
                    .to_string(),
                words,
                no_speech_prob: seg.no_speech_probability(),
            });
        }
        Ok(out)
    }
}

/// One decoded token as raw bytes. Whisper's tokens are byte-level: a multi-byte UTF-8
/// character (Slovak "Č", "ť", ...) can be split across two tokens, so a token on its own is
/// not always valid UTF-8.
pub struct TokenPiece<'a> {
    pub bytes: &'a [u8],
    pub start_ms: Millis,
    pub end_ms: Millis,
    pub confidence: f32,
}

/// Join tokens into words. A token starting with a space starts a new word; others continue
/// the current word (word pieces, punctuation, the rest of a split character). Bytes are
/// collected per word and decoded only once the word is complete. Special tokens
/// (`<|...|>`, `[_TT_..]`) carry no words.
pub fn assemble_words(tokens: &[TokenPiece]) -> Vec<Word> {
    struct Building {
        bytes: Vec<u8>,
        start_ms: Millis,
        end_ms: Millis,
        confidence: f32,
    }
    let mut words: Vec<Building> = Vec::new();
    let mut continuing = false;
    for t in tokens {
        let b = t.bytes;
        if b.starts_with(b"[_") || b.starts_with(b"<|") {
            continue;
        }
        if continuing && b.first() != Some(&b' ') && !words.is_empty() {
            let w = words.last_mut().unwrap();
            w.bytes.extend_from_slice(b);
            w.end_ms = t.end_ms.max(w.end_ms);
            w.confidence = w.confidence.min(t.confidence); // as sure as its weakest piece
        } else if !b.iter().all(u8::is_ascii_whitespace) {
            words.push(Building {
                bytes: b.to_vec(),
                start_ms: t.start_ms,
                end_ms: t.end_ms.max(t.start_ms),
                confidence: t.confidence,
            });
            continuing = true;
        } else {
            continuing = false;
        }
    }
    words
        .into_iter()
        .map(|w| Word {
            text: String::from_utf8_lossy(&w.bytes).trim_start().to_string(),
            start_ms: w.start_ms,
            end_ms: w.end_ms,
            confidence: w.confidence,
        })
        .collect()
}

impl Recognizer for WhisperRecognizer {
    /// Errors are logged and yield no segments; use [`WhisperRecognizer::try_recognize`] to see them.
    fn recognize(&mut self, audio: &[f32], language: &str, prompt: Option<&str>) -> Vec<Segment> {
        self.try_recognize(audio, language, prompt)
            .unwrap_or_else(|e| {
                eprintln!("recognizer: {e}");
                Vec::new()
            })
    }

    fn language_probs(&mut self, audio: &[f32]) -> Vec<(&'static str, f32)> {
        self.try_language_probs(audio).unwrap_or_else(|e| {
            eprintln!("recognizer: {e}");
            Vec::new()
        })
    }
}

/// Silero voice gate: true when the slice contains speech.
pub struct SileroVoiceGate {
    ctx: WhisperVadContext,
}

impl SileroVoiceGate {
    pub fn load(model: &Path) -> Result<Self, RecognizerError> {
        let path = model
            .to_str()
            .ok_or_else(|| RecognizerError("non-UTF-8 model path".into()))?;
        let mut p = WhisperVadContextParams::new();
        p.set_n_threads(1);
        p.set_use_gpu(false);
        let ctx = WhisperVadContext::new(path, p).map_err(|e| err("load VAD model", e))?;
        Ok(Self { ctx })
    }
}

impl VoiceGate for SileroVoiceGate {
    fn is_speech(&mut self, audio: &[f32]) -> bool {
        if audio.is_empty() {
            return false;
        }
        match self
            .ctx
            .segments_from_samples(WhisperVadParams::new(), audio)
        {
            Ok(s) => s.num_segments() > 0,
            Err(e) => {
                eprintln!("voice gate: {e}");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_threads_is_cores_minus_one_between_one_and_four() {
        let got: Vec<_> = [1, 2, 3, 4, 5, 6, 8, 16]
            .iter()
            .map(|&c| decode_threads(c))
            .collect();
        assert_eq!(got, [1, 1, 2, 3, 4, 4, 4, 4]);
    }

    #[test]
    fn the_token_cap_grows_with_the_audio() {
        assert_eq!(max_tokens_for(0), 16);
        assert_eq!(max_tokens_for(16_000 * 4), 56);
        assert_eq!(max_tokens_for(16_000 * 15), 166, "the longest utterance");
    }

    #[test]
    fn audio_ctx_covers_the_audio_plus_margin_in_steps_up_to_30_s() {
        assert_eq!(
            audio_ctx_for(16_000, 128),
            256,
            "50 + 128 frames, rounded up"
        );
        assert_eq!(audio_ctx_for(321, 0), 128);
        assert_eq!(audio_ctx_for(128 * 320, 0), 128, "already a multiple");
        assert_eq!(audio_ctx_for(16_000 * 29, 128), 1500);
        assert_eq!(audio_ctx_for(16_000 * 60, 0), 1500);
    }

    fn piece(bytes: &[u8], start_ms: Millis) -> TokenPiece<'_> {
        TokenPiece {
            bytes,
            start_ms,
            end_ms: start_ms + 100,
            confidence: 0.9,
        }
    }

    fn texts(tokens: &[TokenPiece]) -> Vec<String> {
        assemble_words(tokens).into_iter().map(|w| w.text).collect()
    }

    #[test]
    fn a_character_split_across_tokens_is_decoded_whole() {
        // "Čo má toto znamenať" where "Č" (C4 8C) and "ť" (C5 A5) are each split in two tokens.
        let toks = [
            piece(b"<|sk|>", 0),
            piece(b" \xC4", 0),
            piece(b"\x8Co", 100),
            piece(" má".as_bytes(), 200),
            piece(b" toto", 300),
            piece(b" znamena", 400),
            piece(b"\xC5", 500),
            piece(b"\xA5", 500),
            piece(b"?", 600),
        ];
        assert_eq!(texts(&toks), ["Čo", "má", "toto", "znamenať?"]);
    }

    #[test]
    fn words_keep_their_span_and_weakest_confidence() {
        let mut b = piece(b"llo", 100);
        b.confidence = 0.4;
        let w = assemble_words(&[piece(b" he", 0), b]);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].text, "hello");
        assert_eq!((w[0].start_ms, w[0].end_ms), (0, 200));
        assert_eq!(w[0].confidence, 0.4);
    }

    #[test]
    fn special_and_blank_tokens_make_no_words() {
        let toks = [piece(b"[_TT_50]", 0), piece(b" ", 0), piece(b" hi", 0)];
        assert_eq!(texts(&toks), ["hi"]);
    }
}
