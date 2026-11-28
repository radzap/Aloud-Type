# Coding standards

Judgement calls for review. Formatting, lints and banned APIs are left to `cargo fmt` and `cargo clippy` (see `clippy.toml`), so they are not repeated here. Each rule names the incident behind it; apply the rule to the class of code, not just that incident.

## Idle means asleep

The resident process wakes only on an event while no Dictation runs: a hook message, a pipe command, a power or file-watch notification, a load finishing. A timer or a `recv_timeout` exists only while there is a real deadline (an open Dictation, a fault waiting to dismiss), and is dropped when the deadline passes. Flag any loop, sleep or periodic tick on a path that runs while idle.

_Why:_ the spec's idle target is 0% CPU with no timers or polling. The first host worker woke every 20 ms.

## Explicit security on every OS object another process can open

Named pipes, named mutexes and events, shared memory and files in shared locations are created with an explicit, least-privilege security descriptor (current user only, Low integrity denied), and per-session/per-user names where the name could collide. A client checks the server's identity before trusting it. Follow `crates/platform-windows/src/pipe_security.rs`. Flag a null `SECURITY_ATTRIBUTES` or a fixed global object name.

_Why:_ the Settings pipe first used the default DACL, so any same-user process, sandboxed ones included, could drive it.

## Repeated I/O costs O(1) per call

Code called once per event (logging, state updates, metering) appends to or updates an open handle. A read-modify-rewrite of a whole file, or an fsync, belongs only on rare, user-driven saves (the settings and state files). Flag work whose cost grows with the session's length or the file's size.

_Why:_ the verbose logger re-read, rewrote and fsynced the whole log on every line.

## Device status is fatal only when documented as fatal

An audio, GPU or OS status ends a Dictation or raises a fault only when its documentation (or an on-device spike) says the device is gone or unusable. Glitches, discontinuities, xruns and unknown non-fatal codes are logged under `--verbose` and capture continues. New fault mappings go in `crates/platform-windows/src/audio/fault.rs` with the reason they are fatal.

_Why:_ an Intel Smart Sound microphone reports a buffer xrun right after the stream opens. It was treated as "Microphone error" and ended every Dictation.

## Domain vocabulary

Names in code, logs and user-facing text use the terms in `GLOSSARY.md` (Dictation, Dictation key, Listening fault, Typing fault, Speech model, ...). Flag a synonym for a defined term.
