# transcribe

A small TUI that turns a recording into a speaker-labelled transcript, entirely on this Mac:
Parakeet (`parakeet-mlx`) writes the words, Nemotron 3 Diarization (`nemo-speech`) says who spoke.

    transcribe [AUDIO]     # or: ts

Needs `ffmpeg`, `parakeet-mlx` and `nemo-speech` on PATH, with the models already in the
Hugging Face cache. Settings live in `~/.config/transcribe/config.toml` (press `,` in the app).

Install: `cargo install --path . --root ~/.local && ln -sf transcribe ~/.local/bin/ts`
