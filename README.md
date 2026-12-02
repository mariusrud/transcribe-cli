# transcribe

A small TUI that turns a recording into a speaker-labelled transcript, entirely on this Mac:
Parakeet (`parakeet-mlx`) writes the words, Nemotron 3 Diarization (`nemo-speech`) says who spoke.

    transcribe [AUDIO]     # or: ts

Three tabs, ← → between them: **Recordings** (the app's own, in iCloud Drive › Recordings by
default, so they sync), **Voice Memos**, and **File path** (type or drop a file).

`n` records. Choose **Mic only** for a room, or **Mic + computer audio** for a video call: the
microphone goes on the left channel and everything the Mac plays on the right, and the
transcript then labels the person at this Mac **You**. Computer audio comes from a small Swift
helper (`tap/tap.swift`, a Core Audio process tap, macOS 14.2+), built by `build.rs` and embedded
in the binary. Level meters show each input, with a warning when the mic hears only silence.

However the app ends mid-recording (Esc, Ctrl-C, a crash, a kill, a closed terminal), the
recording stops and is saved where it stopped; a recording in progress lives in
`~/.local/state/transcribe/recording/` until then.

macOS asks once each for the terminal app (in Rex, that is Rex Server): Microphone on the first
recording, Screen & System Audio Recording on the first call recording (refused, the computer
channel is silent, not an error), and Full Disk Access to list Voice Memos.

Needs `ffmpeg`, `parakeet-mlx` and `nemo-speech` on PATH, with the models already in the
Hugging Face cache. Settings live in `~/.config/transcribe/config.toml` (press `,` in the app).

Install: `cargo install --path . --root ~/.local && ln -sf transcribe ~/.local/bin/ts`
