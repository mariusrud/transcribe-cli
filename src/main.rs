//! `transcribe` (or `ts`): a small TUI that turns a recording into a speaker-labelled transcript,
//! entirely on this Mac. Parakeet writes the words, Nemotron 3 Diarization says who spoke.

mod app;
mod config;
mod memos;
mod paths;
mod pipeline;
mod recorder;
mod ui;

use std::io::{IsTerminal, stdout};
use std::time::Duration;

use anyhow::{Result, bail};
use ratatui::crossterm::cursor::SetCursorStyle;
use ratatui::crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind};
use ratatui::crossterm::execute;

use app::{App, Screen};

const HELP: &str = "transcribe — speaker-labelled transcripts, on this Mac

usage: transcribe [AUDIO]      (also: ts)

Opens on your recent Voice Memos (←→: type or drop a path instead);
with AUDIO it starts on that file at once. Listing Voice Memos needs
Full Disk Access for the terminal app (System Settings > Privacy & Security).
Needs ffmpeg, parakeet-mlx and nemo-speech on PATH.
Settings: ~/.config/transcribe/config.toml (or press , in the app).";

fn leave_modes() {
    let _ = execute!(stdout(), DisableBracketedPaste, SetCursorStyle::DefaultUserShape);
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(recorder::GUARD) {
        recorder::guard(&args[1..]);
        return Ok(());
    }
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return Ok(());
    }
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        bail!("transcribe needs a terminal");
    }
    let mut app = App::new(config::Config::load());
    if !args.is_empty() {
        app.start(paths::resolve(&args.join(" ")), None);
    }

    let mut terminal = ratatui::init();
    let _ = execute!(stdout(), EnableBracketedPaste, SetCursorStyle::SteadyBar);
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        leave_modes();
        hook(info);
    }));
    let result = (|| -> Result<()> {
        while !app.quit {
            app.tick();
            terminal.draw(|f| ui::draw(f, &mut app))?;
            let wait = if matches!(app.screen, Screen::Working { .. } | Screen::Recording(_)) { 50 } else { 250 };
            if event::poll(Duration::from_millis(wait))? {
                match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => app.key(k),
                    Event::Paste(s) => app.paste(&s),
                    _ => {}
                }
            }
        }
        Ok(())
    })();
    leave_modes();
    ratatui::restore();
    result
}
