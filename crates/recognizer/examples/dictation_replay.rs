//! Replays recorded speech through Streaming insertion with the real Speech model and voice
//! gate, in 600 ms chunks like the microphone, and prints the language of every decode and
//! the typed text. Compares Whisper's own per-decode detection ("whisper") with the sticky
//! detection Streaming insertion does ("sticky").
//!
//!   cargo run --release -p aloud-type-recognizer --example dictation_replay -- \
//!       <model.bin> <silero.bin> <last|-> <candidates|-> <16k-mono.wav>...
//!
//! `last` is the language the previous Dictation confirmed, `candidates` a comma list such
//! as `sk,en`. Each wav is one utterance; 1.5 s of silence separates them.
use aloud_type_core::streaming::{StreamingConfig, StreamingInsertion, TextSink};
use aloud_type_core::testing::FakeClock;
use aloud_type_core::{Recognizer, Segment};
use aloud_type_recognizer::{SileroVoiceGate, WhisperRecognizer};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

fn read_wav(path: &str) -> Vec<f32> {
    let b = std::fs::read(path).expect("read wav");
    let mut i = 12;
    while i + 8 <= b.len() {
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if &b[i..i + 4] == b"data" {
            return b[i + 8..(i + 8 + len).min(b.len())]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|s| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0)
                .collect();
        }
        i += 8 + len + (len & 1);
    }
    panic!("no data chunk");
}

/// The real recognizer, recording each decode's language; `detect: false` hides its
/// language detection, so decodes fall back to Whisper's own "auto".
struct Logged {
    rec: Rc<RefCell<WhisperRecognizer>>,
    detect: bool,
    log: Rc<RefCell<Vec<String>>>,
}
impl Recognizer for Logged {
    fn recognize(&mut self, a: &[f32], l: &str, p: Option<&str>) -> Vec<Segment> {
        let mut rec = self.rec.borrow_mut();
        let out = rec.recognize(a, l, p);
        let used = rec.last_language().unwrap_or("?");
        self.log.borrow_mut().push(if l == "auto" {
            format!("auto→{used}")
        } else {
            l.to_string()
        });
        out
    }
    fn last_decode_language_probs(&mut self) -> Vec<(&'static str, f32)> {
        if self.detect {
            self.rec.borrow_mut().last_decode_language_probs()
        } else {
            Vec::new()
        }
    }
}

#[derive(Clone, Default)]
struct Sink(Rc<RefCell<String>>);
impl TextSink for Sink {
    fn type_text(&mut self, t: &str) {
        self.0.borrow_mut().push_str(t);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rec = Rc::new(RefCell::new(
        WhisperRecognizer::load(Path::new(&args[1])).expect("load model"),
    ));
    let vad = &args[2];
    let last = Some(args[3].as_str()).filter(|l| *l != "-");
    let candidates: Vec<String> = if args[4] == "-" {
        Vec::new()
    } else {
        args[4].split(',').map(String::from).collect()
    };
    let mut audio = Vec::new();
    for wav in &args[5..] {
        audio.extend(read_wav(wav));
        audio.extend(vec![0.0f32; 24_000]);
    }
    for (name, detect) in [("whisper", false), ("sticky", true)] {
        let log = Rc::new(RefCell::new(Vec::new()));
        let sink = Sink::default();
        let mut ins = StreamingInsertion::new(
            Logged {
                rec: rec.clone(),
                detect,
                log: log.clone(),
            },
            SileroVoiceGate::load(Path::new(vad)).expect("load vad"),
            sink.clone(),
            FakeClock::new(), // decode time does not count: no fallback mode
            StreamingConfig::default(),
            "auto",
        )
        // Whisper's own detection knows neither the last language nor the candidates.
        .with_auto_language(last.filter(|_| detect), &candidates);
        for chunk in audio.chunks(9_600) {
            ins.feed(chunk);
        }
        ins.end();
        println!("-- {name}: decodes {}", log.borrow().join(" "));
        println!("   typed: {}", sink.0.borrow());
        println!("   continue with: {:?}", ins.detected_language());
    }
}
