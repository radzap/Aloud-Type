# 0001: Auto language detection

Status: accepted, 2026-11-28.

How the language setting "auto" chooses the spoken language for a Dictation, why it works this way, and the rules that keep it from breaking again. Read this before changing language detection, the language choice, or how the recognizer calls Whisper.

## What went wrong

With "auto", Dictation typed in the wrong language, and often translated instead of transcribing:

- **Short Slovak phrases** came out as Polish ("Idziemy do miasta.") or in Cyrillic ("Пано, пресс не так.").
- **Sticking with the last language** typed Slovak speech as English: "Idem do mesta." became "I am going to the city."
- **English spoken with a Slovak accent** was taken for Czech, and from then on everything was typed, and translated, in Czech.

## What causes it

Measured with the small model, Windows TTS voices and the `lang_probe` example:

1. **Whisper's language detection is unreliable on short audio.** Slovak speech scored Polish 0.88 at 1.2 s, "Idem do mesta." Polish 0.92, and "Áno, presne tak." Russian at every length. English (a native voice) scored above 0.95 from 0.6 s.
2. **Detection follows the accent, not the language.** Accented English scored English only 0.3–0.9, and after 6 s Slovak (0.89) or Czech (0.92).
3. **Decoding in the wrong language translates.** Whisper given the wrong language token writes a fluent translation into that language. A wrong choice costs more than misspelling; it changes what the text says.
4. **Decode confidence does not reveal the right language.** A translation scored as confidently as the correct transcription: "I am going to the city." 0.71 against "Idem do mesta." 0.64.
5. **Mistakes stay within a language family.** Slovak was taken for Polish, Russian or Croatian, never for English.
6. **Detection runs at a stale encoder size.** `lang_detect`, and Whisper's own "auto" inside `full()`, encode at the size the previous `full()` left behind, which is the full 30 s after a load. On a laptop CPU that cost 3.4 s instead of 0.65 s, and the probabilities changed with the size (Polish 0.64 against 0.90).
7. **A lock amplifies one error.** An earlier version locked the language once the evidence looked strong. A single misdetection then lasted for the rest of the Dictation and carried over to the next one.

## Decision

- **Only the user's languages are chosen.** These are the `spoken_languages` setting, or, when it is empty, the languages of the installed keyboard layouts (`installed_keyboard_locales` in `crates/platform-windows/src/keyboard_layout.rs`, `spoken_languages` in `crates/app/src/wiring.rs`).
- **Related languages count for the user's languages** (`crates/core/src/language.rs`). The probability of a language the user does not speak is shared among the user's languages of its family: Polish counts for Slovak and Czech. This fixes causes 1 and 5.
- **The language in use is preferred, not locked.** It wins unless another one scores 1.5 times higher (`PREFER_CURRENT`). Each utterance is judged again, so one misdetection costs one utterance at most (cause 7).
- **The language is checked at the first decode of each utterance, at 1.8 s and at 3 s of speech,** counted after the pre-roll (`recheck_language_ms`, `last_language_check_ms`). Later decodes of the utterance keep the last choice, so a long accented utterance is never re-judged at 6 s, where cause 2 is worst.
- **Detection follows a decode** (`detect_language` in `crates/core/src/streaming.rs`, `last_decode_language_probs` on the `Recognizer` seam). Each check first decodes in the language in use, or else the user's first language, or else English. It then detects on that decode's own spectrogram at its encoder size, and decodes again only if the language changes; the first decode's words are discarded. This fixes cause 6.
- **The next Dictation prefers the last confident language.** A choice with at least a 0.6 share of the evidence (`CONFIDENT_SHARE`) carries over as the preferred language, never as a lock.
- **Captions are dropped** (`is_caption` in `crates/core/src/speech_filter.rs`). Whisper writes "(speaking in foreign language)" while decoding in the wrong language; a whole segment in brackets or asterisks is never typed.
- **Slowness is timed on the word-producing decode only.** The time a language check takes, including the decode it replaces, does not count towards switching the Dictation to typing at pauses.

### Pre-roll

Each utterance starts with up to 1 s of the audio recorded just before the voice gate heard speech (`preroll_ms`). It is real microphone audio, not added noise: Silero often catches a word's onset late, and with 400 or 600 ms "ask not" in the jfk clip came out as "As not". For language detection this means:

- **The checkpoints count speech, not audio.** They start after the pre-roll (`preroll_samples`); counted from the start of the audio, 0.8 s of speech would pass as the 1.8 s check.
- **The measurements include it.** `lang_probe` and `lang_decode_probe` put 1 s of silence before each clip, as the app does. Changing `preroll_ms` changes what the detection sees, so re-measure the thresholds after such a change.

## Rules

Each rule names its cause.

- **Decode in a language the app chose:** the language in use, the user's first language, or English. The app never passes Whisper's own "auto", which detects at a stale encoder size (cause 6).
- **Detect on the audio just decoded,** through `last_decode_language_probs`. Calling `lang_detect` before a correctly sized `full()` encodes at a stale size (cause 6).
- **Treat a detection as weighted evidence.** Raw probabilities are unreliable on short audio and follow the accent (causes 1 and 2). Thresholds like "≥ 0.9 means switch" failed both ways.
- **Keep the preference soft and let every utterance be judged again.** A lock, or a prior strong enough to act like one, turned one misdetection into a persistent wrong language (cause 7).
- **Keep detection to a few points per utterance.** Each check costs an encoder pass, and late checks on long accented speech are the least reliable (cause 2).
- **Measure on real audio before changing a threshold.** Each constant in `language.rs` cites the measurement it rests on. Re-run the examples below and update the constant with its comment.

## Measuring

- **`lang_probe`** prints the detection probabilities for growing prefixes of a clip, with the full and the app's shortened encoder context.
- **`dictation_replay`** replays clips through streaming insertion with the real model and voice gate. It prints the language of every decode and the typed text, and compares Whisper's own detection with the app's.
- **`lang_decode_probe`** decodes a clip in each language and prints the mean word confidence (cause 4).
- **`latency_replay`** replays a clip in real time and prints each decode's time; `CANDIDATES=en,sk` and language `auto` exercise detection.

All four are in `crates/recognizer/examples/`; each file's header gives its command line. Test clips can be made with the Windows OneCore voices (Slovak "Filip", Czech "Jakub"). A Slovak or Czech voice reading English gives accented English.

## Limits

- **The thresholds rest on TTS voices,** one speaker per language. A real voice may score differently; replay a recording of it with `dictation_replay` to check.
- **Slovak and Czech are hard to tell apart** in a short phrase. That case gives Czech-flavoured spelling, not a translation.
- **Heavily accented long English** is detected as the accent's language from about 6 s. The checks stop at 3 s, so this matters only to an utterance's first 3 s.
