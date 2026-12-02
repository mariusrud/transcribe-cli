# transcribe

A small TUI that turns a recording into a speaker-labelled transcript, entirely on this Mac:
Parakeet (`parakeet-mlx`) writes the words, Nemotron 3 Diarization (`nemo-speech`) says who spoke.

    transcribe [AUDIO]     # or: ts

It opens on your most recent Voice Memos; ← → switch to typing or dropping a file path.
Listing Voice Memos needs Full Disk Access for the terminal app (System Settings › Privacy &
Security › Full Disk Access); without it the app says so and the path mode still works.

Needs `ffmpeg`, `parakeet-mlx` and `nemo-speech` on PATH, with the models already in the
Hugging Face cache. Settings live in `~/.config/transcribe/config.toml` (press `,` in the app).

Install: `cargo install --path . --root ~/.local && ln -sf transcribe ~/.local/bin/ts`
