//! `transcribe` (or `ts`): a small TUI that turns a recording into a speaker-labelled transcript,
//! entirely on this Mac. Parakeet writes the words, Nemotron 3 Diarization says who spoke.

mod actions;
mod app;
mod cli;
mod config;
mod live;
mod memos;
mod paths;
mod pipeline;
mod recorder;
mod ui;

use std::io::IsTerminal;
use std::time::Duration;

use anyhow::{Result, bail};
use tui_story::Guard;
use tui_story::crossterm::event::{self, Event, KeyEventKind};

use app::{App, Screen};

const HELP: &str = "transcribe — speaker-labelled transcripts, on this Mac

usage: transcribe [AUDIO]      (also: ts)
       ts start [NAME]               record now: mic only, live transcript, next Recording-NNNN
       ts list [--json]              recordings and Voice Memos, newest first (✎ transcribed)
       ts show NAME|latest [--json]  print a transcript, transcribing first if needed
       ts search WORDS               lines of transcripts containing every word
       ts path NAME|latest           the audio file
       ts live                       what is recording now, and its live transcript

Opens on your recordings (Tab or 1 2 3: Voice Memos, or type or drop a path; ? lists every key);
with AUDIO it starts on that file at once. NAME is a title or a unique part of one. Listing Voice Memos needs
Full Disk Access for the terminal app (System Settings > Privacy & Security).
Needs ffmpeg, parakeet-mlx and nemo-speech on PATH.
Settings: ~/.config/transcribe/config.toml (or press , in the app).";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(recorder::GUARD) {
        recorder::guard(&args[1..]);
        return Ok(());
    }
    let json = args.iter().any(|a| a == "--json");
    let rest: Vec<&str> = args.iter().skip(1).filter(|a| *a != "--json").map(String::as_str).collect();
    let query = rest.join(" ");
    match args.first().map(String::as_str) {
        Some("list") => return cli::list(&config::Config::load(), json),
        Some("show") => return cli::show(&mut config::Config::load(), &query, json),
        Some("search") => return cli::search(&config::Config::load(), &query),
        Some("path") => return cli::path(&config::Config::load(), &query),
        Some("live") => return cli::live(),
        _ => {}
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return Ok(());
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("transcribe {}{}", env!("CARGO_PKG_VERSION"), env!("COMMIT"));
        return Ok(());
    }
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        bail!("transcribe needs a terminal");
    }
    let mut app = App::new(config::Config::load());
    if args.first().map(String::as_str) == Some("start") {
        app.record_now((!query.trim().is_empty()).then(|| query.trim().to_string()));
    } else if !args.is_empty() {
        app.start(paths::resolve(&args.join(" ")), None);
    }

    // tui-story's guard: raw mode, bracketed paste, the bar cursor in fields; dropping it (or a
    // panic) restores the terminal.
    let (guard, mut terminal) = Guard::enter()?;
    while !app.quit {
        app.tick();
        guard.typing(app.typing())?;
        terminal.draw(|f| ui::draw(f, &mut app))?;
        let wait = if matches!(app.screen, Screen::Working { .. } | Screen::Recording(_)) { 50 } else { 250 };
        if event::poll(Duration::from_millis(wait))? {
            match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => app.key(k),
                Event::Paste(s) => app.paste(&s),
                _ => {}
            }
        }
    }
    Ok(())
}
