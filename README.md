# transcribe

A small TUI that turns a recording into a speaker-labelled transcript, entirely on this Mac:
Parakeet (`parakeet-mlx`) writes the words, Nemotron 3 Diarization (`nemo-speech`) says who spoke.

    transcribe [AUDIO]     # or: ts

It opens on your recordings: recent Voice Memos and the recordings folder (iCloud Drive ›
Recordings by default), newest first; ← → switch to typing or dropping a file path. `n`
records from the Mac's default input, with a level meter and a warning when it hears only
silence. However the app ends mid-recording (Esc, Ctrl-C, a crash, a kill, a closed terminal), the
recording stops and is saved where it stopped; a recording in progress lives in
`~/.local/state/transcribe/recording/` until then. macOS asks for microphone access on the first recording.
Listing Voice Memos needs Full Disk Access for the terminal app (System Settings › Privacy &
Security › Full Disk Access); without it the app says so and the path mode still works.

Needs `ffmpeg`, `parakeet-mlx` and `nemo-speech` on PATH, with the models already in the
Hugging Face cache. Settings live in `~/.config/transcribe/config.toml` (press `,` in the app).

Install: `cargo install --path . --root ~/.local && ln -sf transcribe ~/.local/bin/ts`
