//! Commands for agents and scripts, without the TUI: list recordings, print a transcript (making
//! one first when needed), search transcripts, and see what is being recorded now.

use std::io::Write;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::json;

use crate::config::Config;
use crate::memos::{self, Memo, Origin};
use crate::pipeline::{self, Transcript, clock};
use crate::recorder;

/// Everything a query can name: the app's recordings, then Voice Memos, newest first.
fn all(cfg: &Config) -> Vec<Memo> {
    let mut items = memos::load(10_000, &cfg.recordings_dir).items;
    items.sort_by_key(|m| (m.origin != Origin::Folder, std::cmp::Reverse(m.date)));
    items
}

fn origin(m: &Memo) -> &'static str {
    match m.origin {
        Origin::Folder => "recording",
        Origin::VoiceMemos => "voice memo",
    }
}

pub fn list(cfg: &Config, as_json: bool) -> Result<()> {
    let items = all(cfg);
    if as_json {
        let rows: Vec<_> = items
            .iter()
            .map(|m| {
                json!({
                    "title": m.title, "source": origin(m), "date": m.date, "duration": m.duration,
                    "transcribed": m.transcribed, "in_icloud_only": m.in_cloud, "path": m.path,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    for m in &items {
        let date = m.date.map(memos::when).unwrap_or_default();
        let length = m.duration.map(clock).unwrap_or_default();
        let mark = if m.transcribed { "✎" } else { " " };
        println!("{mark} {date:<18} {length:>8}  {:<10}  {}", origin(m), m.title);
    }
    Ok(())
}

/// The one recording `query` names: `latest`, an exact title, or a unique part of one.
fn find(cfg: &Config, query: &str) -> Result<Memo> {
    let items = all(cfg);
    if query.is_empty() || query == "latest" {
        return items.into_iter().find(|m| m.origin == Origin::Folder).ok_or_else(|| anyhow!("no recordings yet"));
    }
    let q = query.to_lowercase();
    if let Some(m) = items.iter().find(|m| m.title.to_lowercase() == q) {
        return Ok(m.clone());
    }
    let hits: Vec<&Memo> = items.iter().filter(|m| m.title.to_lowercase().contains(&q)).collect();
    match hits.as_slice() {
        [m] => Ok((*m).clone()),
        [] => bail!("no recording called {query:?} (try `ts list`)"),
        many => bail!(
            "{query:?} matches {} recordings: {}",
            many.len(),
            many.iter().take(8).map(|m| m.title.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// The recording's transcript: the attached one, else made now (and attached to the app's own).
fn transcript(cfg: &mut Config, m: &Memo) -> Result<Transcript> {
    if m.transcribed
        && let Some(t) = pipeline::attached(&m.path)
    {
        return Ok(t);
    }
    eprintln!("transcribing {} ({})…", m.title, m.duration.map(clock).unwrap_or_default());
    let job = pipeline::start(m.path.clone(), cfg.clone());
    let t = loop {
        match job.result.recv_timeout(Duration::from_millis(500)) {
            Ok(r) => break r?,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => bail!("the transcription stopped unexpectedly"),
        }
    };
    if m.origin == Origin::Folder {
        pipeline::attach(&t)?;
    }
    Ok(t)
}

pub fn show(cfg: &mut Config, query: &str, as_json: bool) -> Result<()> {
    let m = find(cfg, query)?;
    let mut t = transcript(cfg, &m)?;
    t.title = Some(m.title.clone());
    if as_json {
        let turns: Vec<_> =
            t.turns.iter().map(|x| json!({"speaker": t.label(x.speaker), "start": x.start, "text": x.text})).collect();
        let out = json!({"title": m.title, "path": m.path, "date": m.date, "duration": t.duration,
                         "speakers": t.speakers, "turns": turns});
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print!("{}", t.markdown(&m.title));
    }
    Ok(())
}

/// Lines of attached transcripts containing every word of `query`, any case.
pub fn search(cfg: &Config, query: &str) -> Result<()> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        bail!("search for what?");
    }
    let mut found = 0;
    for m in all(cfg).iter().filter(|m| m.transcribed) {
        let Some(t) = pipeline::attached(&m.path) else { continue };
        for turn in &t.turns {
            let text = turn.text.to_lowercase();
            if words.iter().all(|w| text.contains(w.as_str())) {
                found += 1;
                println!("{} · {} · {}: {}", m.title, clock(turn.start), t.label(turn.speaker), turn.text);
            }
        }
    }
    if found == 0 {
        eprintln!("nothing found in transcribed recordings (only those marked ✎ in `ts list` are searched)");
    }
    Ok(())
}

/// What is being recorded right now, and where its audio is growing.
pub fn live() -> Result<()> {
    let now = recorder::live();
    if now.is_empty() {
        println!("nothing is recording");
    }
    for (title, started, stream) in now {
        let secs =
            (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs() as i64 - started).max(0);
        println!("# {title} · recording for {} · {}\n", clock(secs as f64), stream.display());
        // The live transcript so far, for an agent following the meeting.
        match std::fs::read_to_string(crate::live::file_for(&stream)) {
            Ok(t) if !t.trim().is_empty() => print!("{t}"),
            Ok(_) => println!("(no words yet)"),
            Err(_) => println!("(no live transcript for this recording)"),
        }
    }
    std::io::stdout().flush()?;
    Ok(())
}

/// For `ts path`: the file a query names.
pub fn path(cfg: &Config, query: &str) -> Result<()> {
    println!("{}", find(cfg, query)?.path.display());
    Ok(())
}
