//! How reliably Whisper detects the language from the first fraction of a second.
//!
//!   cargo run --release -p aloud-type-recognizer --example lang_probe -- <model.bin> <16k-mono.wav>...
//!
//! For growing prefixes of each clip (after 1 s of pre-roll silence, as the app keeps),
//! prints the top three language probabilities with the full 30 s encoder context and with
//! the shortened context the app decodes with.
use aloud_type_recognizer::{audio_ctx_for, DEFAULT_AUDIO_CTX_MARGIN};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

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

fn top3(probs: &[f32]) -> String {
    let mut ids: Vec<usize> = (0..probs.len()).collect();
    ids.sort_by(|a, b| probs[*b].total_cmp(&probs[*a]));
    ids.iter()
        .take(3)
        .map(|&i| {
            format!(
                "{} {:.2}",
                whisper_rs::get_lang_str(i as i32).unwrap_or("?"),
                probs[i]
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let threads = 4;
    let ctx = WhisperContext::new_with_params(&args[1], WhisperContextParameters::default())
        .expect("load");
    for wav in &args[2..] {
        let speech = read_wav(wav);
        let mut audio = vec![0.0f32; 16_000];
        audio.extend(&speech);
        println!("== {wav} ({:.1} s speech)", speech.len() as f32 / 16_000.0);
        for ms in [600usize, 1200, 1800, 2400, 3000, 4000, 6000, 60_000] {
            let n = (16_000 + ms * 16).min(audio.len());
            let clip = &audio[..n];
            // Full context: a fresh state has no shortened context set.
            let mut st = ctx.create_state().unwrap();
            st.pcm_to_mel(clip, threads).unwrap();
            let (_, full) = st.lang_detect(0, threads).unwrap();
            // Shortened context: a decode leaves it set on the state, as in the app.
            let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            p.set_language(Some("en"));
            p.set_n_threads(threads as i32);
            p.set_audio_ctx(audio_ctx_for(clip.len(), DEFAULT_AUDIO_CTX_MARGIN) as i32);
            p.set_print_progress(false);
            p.set_print_realtime(false);
            p.set_print_special(false);
            p.set_print_timestamps(false);
            st.full(p, clip).unwrap();
            st.pcm_to_mel(clip, threads).unwrap();
            let (_, short) = st.lang_detect(0, threads).unwrap();
            let p = |c: &str| short[whisper_rs::get_lang_id(c).unwrap() as usize];
            let (sk, cs, en) = (p("sk"), p("cs"), p("en"));
            println!(
                "{:>5.1} s | full ctx: {:<32} | short ctx: {:<32} | sk {:.2} cs {:.2} en {:.2} | sk/(sk+en) {:.2}",
                (n - 16_000) as f32 / 16_000.0,
                top3(&full),
                top3(&short),
                sk, cs, en,
                sk / (sk + en)
            );
            if n == audio.len() {
                break;
            }
        }
    }
}
