//! Real-time replay for latency: feeds a recording in 600 ms chunks at the pace a
//! microphone delivers them, and prints every decode's time and when text was typed (in ms
//! since the first chunk). `CTX=full|short` overrides the encoder context. With the
//! language `auto`, `CANDIDATES` (default `en,sk,cs`) are the user's languages.
//!
//!   cargo run --release -p aloud-type-recognizer --features vulkan --example latency_replay -- \
//!       <model.bin> <silero.bin> <language> <cpu|gpu|gpuN> <16k-mono.wav>...
//!
//! The Vulkan build needs a short target folder (`CARGO_TARGET_DIR=C:\aloudtype-build`):
//! its nested paths exceed Windows' 260-character limit.
use aloud_type_core::streaming::{StreamingConfig, StreamingInsertion, TextSink};
use aloud_type_core::{Clock, Millis, Recognizer, Segment};
use aloud_type_recognizer::{SileroVoiceGate, WhisperRecognizer};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

fn read_wav(path: &str) -> Vec<f32> {
    let b = std::fs::read(path).expect("read wav");
    let mut i = 12;
    while i + 8 <= b.len() {
        let len = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if &b[i..i + 4] == b"data" {
            let d = &b[i + 8..(i + 8 + len).min(b.len())];
            return (0..d.len() / 2)
                .map(|k| i16::from_le_bytes([d[2 * k], d[2 * k + 1]]) as f32 / 32768.0)
                .collect();
        }
        i += 8 + len + (len & 1);
    }
    panic!("no data chunk");
}

#[derive(Clone)]
struct Wall(Instant);
impl Clock for Wall {
    fn now(&self) -> Millis {
        self.0.elapsed().as_millis() as Millis
    }
}

/// The recognizer, recording each decode (audio ms, decode ms, language) and the total
/// time spent detecting languages.
struct Timed(
    WhisperRecognizer,
    Rc<RefCell<Vec<(usize, u128, String)>>>,
    Rc<RefCell<u128>>,
);
impl Recognizer for Timed {
    fn recognize(&mut self, a: &[f32], l: &str, p: Option<&str>) -> Vec<Segment> {
        let t = Instant::now();
        let out = self.0.recognize(a, l, p);
        let ms = t.elapsed().as_millis();
        if ms > 1000 {
            let text: Vec<&str> = out.iter().map(|s| s.text.as_str()).collect();
            println!(
                "slow: {ms} ms over {} ms of audio: {}",
                a.len() / 16,
                text.join(" | ")
            );
        }
        self.1
            .borrow_mut()
            .push((a.len() / 16, t.elapsed().as_millis(), l.to_string()));
        out
    }
    fn last_decode_language_probs(&mut self) -> Vec<(&'static str, f32)> {
        let t = Instant::now();
        let p = self.0.last_decode_language_probs();
        *self.2.borrow_mut() += t.elapsed().as_millis();
        p
    }
}

#[derive(Clone)]
struct Sink(Instant, Rc<RefCell<Vec<(u128, String)>>>);
impl TextSink for Sink {
    fn type_text(&mut self, t: &str) {
        self.1
            .borrow_mut()
            .push((self.0.elapsed().as_millis(), t.to_string()));
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    // "gpu" is Vulkan device 0, "gpu1" device 1, ...; "cpu" none.
    let gpu = a[4].strip_prefix("gpu").map(|n| n.parse().unwrap_or(0));
    let loading = Instant::now();
    let rec = WhisperRecognizer::load_on(Path::new(&a[1]), 4, gpu).expect("load model");
    println!(
        "model load (with GPU warm-up): {} ms",
        loading.elapsed().as_millis()
    );
    let mut audio = vec![0.0f32; 8_000];
    for wav in &a[5..] {
        audio.extend(read_wav(wav));
        audio.extend(vec![0.0f32; 24_000]);
    }
    let decodes = Rc::new(RefCell::new(Vec::new()));
    let detecting = Rc::new(RefCell::new(0u128));
    let typed = Rc::new(RefCell::new(Vec::new()));
    // Warm up the GPU so the first decode does not pay for it.
    let mut rec = rec;
    // CTX=full or CTX=short overrides the context the device chose.
    match std::env::var("CTX").as_deref() {
        Ok("full") => rec.set_audio_ctx_margin(None),
        Ok("short") => {
            rec.set_audio_ctx_margin(Some(aloud_type_recognizer::DEFAULT_AUDIO_CTX_MARGIN))
        }
        _ => {}
    }
    rec.recognize(&vec![0.0; 16_000], &a[3], None);
    let start = Instant::now();
    let mut ins = StreamingInsertion::new(
        Timed(rec, decodes.clone(), detecting.clone()),
        SileroVoiceGate::load(Path::new(&a[2])).expect("vad"),
        Sink(start, typed.clone()),
        Wall(start),
        StreamingConfig::default(),
        &a[3],
    )
    // "auto" chooses among CANDIDATES (default: en,sk,cs), with nothing remembered.
    .with_auto_language(
        None,
        &std::env::var("CANDIDATES")
            .unwrap_or_else(|_| "en,sk,cs".into())
            .split(',')
            .map(String::from)
            .collect::<Vec<_>>(),
    );
    // Like the controller: every chunk spoken by now is pushed, then one decode covers
    // them all, so a slow decoder catches up instead of decoding each chunk on its own.
    let chunks: Vec<&[f32]> = audio.chunks(9_600).collect();
    let mut next = 0;
    while next < chunks.len() {
        let spoken = (start.elapsed().as_millis() / 600) as usize;
        if spoken <= next {
            std::thread::sleep(Duration::from_millis(((next + 1) * 600) as u64) - start.elapsed());
            continue;
        }
        while next < spoken.min(chunks.len()) {
            ins.push(chunks[next]);
            next += 1;
        }
        ins.decode_pending();
    }
    ins.end();
    let d = decodes.borrow();
    println!(
        "decodes (audio ms: decode ms): {}",
        d.iter()
            .map(|(len, ms, _)| format!("{len}:{ms}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!(
        "languages: {}",
        d.iter()
            .map(|(_, _, l)| l.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!("language detection in total: {} ms", detecting.borrow());
    let slow = d.iter().filter(|(_, ms, _)| *ms > 1000).count();
    println!("decodes over 1 s (switch to type-on-pause): {slow}");
    for (at, t) in typed.borrow().iter() {
        println!("  {at:>6} ms  {t}");
    }
}
