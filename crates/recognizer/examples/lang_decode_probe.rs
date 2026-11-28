//! Does decoding tell the spoken language better than Whisper's language detection?
//!
//!   cargo run --release -p aloud-type-recognizer --example lang_decode_probe -- \
//!       <model.bin> <langs, e.g. en,sk,cs> <16k-mono.wav>...
//!
//! Decodes growing prefixes of each clip (after 1 s of pre-roll silence, as the app keeps)
//! in each language and prints the mean word confidence and the text.
use aloud_type_core::Recognizer;
use aloud_type_recognizer::WhisperRecognizer;
use std::path::Path;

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

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut rec = WhisperRecognizer::load(Path::new(&args[1])).expect("load");
    let langs: Vec<&str> = args[2].split(',').collect();
    for wav in &args[3..] {
        let speech = read_wav(wav);
        let mut audio = vec![0.0f32; 16_000];
        audio.extend(&speech);
        println!("== {}", wav.rsplit(['/', '\\']).next().unwrap());
        for ms in [1200usize, 2400, 60_000] {
            let n = (16_000 + ms * 16).min(audio.len());
            for l in &langs {
                let segs = rec.recognize(&audio[..n], l, None);
                let confs: Vec<f32> = segs
                    .iter()
                    .flat_map(|s| s.words.iter().map(|w| w.confidence))
                    .collect();
                let mean = confs.iter().sum::<f32>() / confs.len().max(1) as f32;
                let text: Vec<&str> = segs.iter().map(|s| s.text.as_str()).collect();
                println!(
                    "{:>5.1} s {l}: mean {mean:.2} | {}",
                    (n - 16_000) as f32 / 16_000.0,
                    text.join(" ")
                );
            }
            if n == audio.len() {
                break;
            }
        }
    }
}
