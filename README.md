# transcribe

A small TUI that turns a recording into a speaker-labelled transcript, entirely on this Mac:
Parakeet (`parakeet-mlx`) writes the words, Nemotron 3 Diarization (`nemo-speech`) says who spoke.

    transcribe [AUDIO]     # or: ts

Three tabs, Tab or 1 2 3 between them: **Recordings** (the app's own, in iCloud Drive › Recordings by
default, so they sync), **Voice Memos**, and **File path** (type or drop a file).

`n` records. Choose **Mic only** for a room, or **Mic + computer audio** for a video call: the
microphone goes on the left channel and everything the Mac plays on the right, and the
transcript then labels the person at this Mac **You**. Computer audio comes from a small Swift
helper (`tap/tap.swift`, a Core Audio process tap, macOS 14.2+), built by `build.rs` and embedded
in the binary. Level meters show each input, with a warning when the mic hears only silence.

While recording, a live transcript runs beside it: Nemotron Speech Streaming (`nemotron-en`,
fetched once with `nemo-speech pull nemotron-en`) in a local `nemo-speech serve`, fed by
following the recording's file, so it can never stall the recording. Finished lines show on the
recording screen and grow in a `.live.md` that `ts live` prints, for an agent following the
meeting; on a call they are labelled You and Them. It has no room speaker labels (the streaming
diarizer could not tell three people apart), and the full pass at the end replaces it.

Stopping a recording transcribes it straight away, and the transcript is attached to the
recording itself (an `.m4a` metadata entry; the audio is copied untouched), as Voice Memos does
with its own. The list marks those with ✎ and `l` (or →) opens them without running the models again;
Enter opens a menu of what you can do with a recording. `N` transcribes again, `s` exports a `.md`, `r` renames,
`D` moves the recording to the Trash, `c` copies the transcript and `C` the recording's path; `?` lists every key.
The keys follow the shared terminal keymap (tui-story).
Files outside the recordings folder are never modified.

However the app ends mid-recording (q, Ctrl-C, a crash, a kill, a closed terminal), the
recording stops and is saved where it stopped; a recording in progress lives in
`~/.local/state/transcribe/recording/` until then.

macOS asks once each for the terminal app (in Rex, that is Rex Server): Microphone on the first
recording, Screen & System Audio Recording on the first call recording (refused, the computer
channel is silent, not an error), and Full Disk Access to list Voice Memos.

For agents and scripts, without the TUI (`ts --help`):

    ts start [NAME]               record now: mic only, live transcript, next Recording-NNNN
    ts list [--json]              recordings and Voice Memos, newest first (✎ transcribed)
    ts show NAME|latest [--json]  print a transcript, transcribing (and attaching) first if needed
    ts search WORDS               transcript lines containing every word
    ts path NAME|latest           the audio file
    ts live                       what is recording now, with its live transcript so far

Needs `ffmpeg`, `parakeet-mlx` and `nemo-speech` on PATH, with the models already in the
Hugging Face cache. Settings live in `~/.config/transcribe/config.toml` (press `,` in the app).

Install: `cargo install --path . --root ~/.local && ln -sf transcribe ~/.local/bin/ts`
(from a checkout), or `cargo install --git https://github.com/mariusrud/transcribe-cli`.
