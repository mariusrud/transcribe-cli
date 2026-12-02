//! Drawing. The look follows atlas-cli: named ANSI colours only, so the terminal's own palette
//! decides it; dim borders, a cyan accent, reverse video for selection, the background never
//! painted.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, LineGauge, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Field, Overlay, Screen, Source};
use crate::config::Config;
use crate::memos::{self, Origin, VoiceMemos};
use crate::paths::tilde;
use crate::pipeline::{Stage, clock};
use crate::recorder::{Recording, SILENCE_DB};

const ACCENT: Color = Color::Cyan;
const DIM: Color = Color::DarkGray;
const ERROR: Color = Color::Red;
const DONE: Color = Color::Green;
const PROMPT: &str = "› ";
const EDIT_HINT: &str = " ✎";
const SPEAKERS: [Color; 8] = [
    Color::Cyan,
    Color::Magenta,
    Color::Yellow,
    Color::Green,
    Color::Blue,
    Color::Red,
    Color::LightCyan,
    Color::LightMagenta,
];

fn sel() -> Style {
    Style::new().add_modifier(Modifier::REVERSED)
}

fn dim_block(title: String) -> Block<'static> {
    Block::new().borders(Borders::ALL).title(title).border_style(Style::new().fg(DIM))
}

/// A box `w`×`h` centred in `area`, clipped to it.
fn centred(area: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

/// Left text and right text on one line, the right one flush to the edge (atlas-cli `row_line`).
fn row_line(left: String, right: String, width: u16, style: Style, right_style: Style) -> Line<'static> {
    let w = width as usize;
    let rw = right.width();
    let mut left = left;
    let room = w.saturating_sub(rw + 1);
    if left.width() > room {
        left = truncate(&left, room);
    }
    let pad = w.saturating_sub(left.width() + rw);
    Line::from(vec![Span::styled(left, style), Span::raw(" ".repeat(pad)), Span::styled(right, right_style)])
}

fn truncate(s: &str, w: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if out.width() + 2 > w {
            out.push('…');
            break;
        }
        out.push(c);
    }
    out
}

/// A text field after the prompt: a fresh (prefilled) value shows selected. Returns the line and
/// the caret's column. Long values show their end, where typing happens.
fn field_line(f: &Field, width: u16) -> (Line<'static>, u16) {
    let room = (width as usize).saturating_sub(PROMPT.width() + 1);
    let mut shown = f.text.clone();
    while shown.width() > room {
        shown.remove(0);
    }
    let text = if f.fresh { Span::styled(shown.clone(), sel()) } else { Span::raw(shown.clone()) };
    (Line::from(vec![Span::styled(PROMPT, Style::new().fg(ACCENT)), text]), (PROMPT.width() + shown.width()) as u16)
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let [main, status] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(f.area());
    let mut cursor = match &app.screen {
        Screen::Input => draw_input(f, app, main),
        Screen::Working { .. } => {
            draw_working(f, app, main);
            None
        }
        Screen::Doc { .. } => {
            draw_doc(f, app, main);
            None
        }
        Screen::Recording(rec) => {
            draw_recording(f, rec, &app.cfg, main);
            None
        }
    };
    draw_status(f, app, status);
    match &app.overlay {
        Some(Overlay::Save { name, error }) => cursor = draw_save(f, &app.cfg, name, error, main),
        Some(Overlay::Settings { sel, editing, error }) => {
            cursor = draw_settings(f, &app.cfg, *sel, editing, error, main)
        }
        Some(Overlay::NewRecording { name, error }) => {
            let into = format!("records the default input into {}", tilde(&app.cfg.recordings_dir));
            let help = "Enter start recording · type to rename · Esc cancel";
            cursor = draw_name(f, " new recording ", &into, name, error, help, main)
        }
        None => {}
    }
    if let Some(p) = cursor {
        f.set_cursor_position(p);
    }
}

/// The two sources as tabs; the active one reads as a chip.
fn tabs(active: Source) -> Line<'static> {
    let tab = |label: &'static str, on: bool| {
        if on {
            Span::styled(
                format!(" {label} "),
                Style::new().fg(ACCENT).add_modifier(Modifier::REVERSED | Modifier::BOLD),
            )
        } else {
            Span::styled(format!(" {label} "), Style::new().fg(DIM))
        }
    };
    Line::from(vec![
        Span::raw(" "),
        tab("Recordings", active == Source::Memos),
        Span::raw(" "),
        tab("File path", active == Source::Path),
    ])
}

fn draw_input(f: &mut Frame, app: &App, area: Rect) -> Option<Position> {
    let r = centred(area, 80, 20);
    let block = dim_block(" transcribe ".into()).title_style(Style::new().fg(ACCENT).bold());
    let inner = block.inner(r);
    f.render_widget(block, r);
    let [top, _, body, keys] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1), Constraint::Length(1)])
            .areas(inner);
    f.render_widget(Paragraph::new(tabs(app.source)), top);
    let body = Rect { x: body.x + 1, width: body.width.saturating_sub(2), ..body };
    let (cursor, help) = match app.source {
        Source::Memos => {
            draw_memos(f, app, body);
            (None, " ↑↓ choose · Enter transcribe · n record · ←→ path · , settings · Esc quit")
        }
        Source::Path => (draw_path(f, app, body), " ←→ Recordings · Enter transcribe · , settings · Esc quit"),
    };
    f.render_widget(Paragraph::new(help.fg(DIM)), keys);
    cursor
}

fn blocked_lines(app: &App) -> Vec<Line<'static>> {
    // Name the app macOS actually asks about; fall back to the terminal's own name.
    let fallback = match std::env::var("TERM_PROGRAM").unwrap_or_default().as_str() {
        "ghostty" => "Ghostty",
        "iTerm.app" => "iTerm",
        "Apple_Terminal" => "Terminal",
        "WezTerm" => "WezTerm",
        "vscode" => "Visual Studio Code",
        _ => "your terminal app",
    }
    .to_string();
    let (term, bundle) = match &app.host {
        Some((name, path)) => (name.clone(), Some(path)),
        None => (fallback, None),
    };
    let mut lines = vec![
        Line::from("macOS keeps Voice Memos private from this terminal.".bold()),
        Line::from(""),
        Line::from(format!("To list them here, give {term} Full Disk Access:")),
        Line::from("System Settings › Privacy & Security › Full Disk Access,".fg(ACCENT)),
        Line::from(format!("turn on {term} (or add it with +), then restart it.").fg(ACCENT)),
    ];
    if let Some(p) = bundle.filter(|p| !p.starts_with("/Applications")) {
        lines.push(Line::from(format!("It lives at {}", tilde(p)).fg(DIM)));
    }
    lines
}

fn draw_memos(f: &mut Frame, app: &App, area: Rect) {
    let list = &app.memos.items;
    let blocked = matches!(app.memos.voice_memos, VoiceMemos::Blocked);
    if list.is_empty() {
        let mut lines = if blocked { blocked_lines(app) } else { vec![Line::from("No recordings yet.".fg(DIM))] };
        lines.extend([Line::from(""), Line::from("Press n to record, or → to drop a file.".fg(DIM))]);
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
        return;
    }
    let mut area = area;
    if blocked {
        let note = "Voice Memos hidden: this terminal needs Full Disk Access (see README).";
        f.render_widget(Paragraph::new(note.fg(DIM)), Rect { height: 1, ..area });
        area = Rect { y: area.y + 2, height: area.height.saturating_sub(2), ..area };
    }
    let rows = area.height as usize;
    // Keep the selection on screen, scrolling the list under it.
    let first = app.memo_sel.saturating_sub(rows.saturating_sub(1));
    let lines: Vec<Line> = list
        .iter()
        .skip(first)
        .take(rows)
        .map(|m| {
            // Fixed-width columns, flush right: where it lives, date, length, size.
            let from = match (m.origin, m.in_cloud) {
                (Origin::VoiceMemos, _) => "memo",
                (Origin::Folder, false) => "folder",
                (Origin::Folder, true) => "iCloud",
            };
            let date = m.date.map(memos::when).unwrap_or_default();
            let length = m.duration.map(clock).unwrap_or_default();
            let size = if m.in_cloud { "☁".to_string() } else { memos::size(m.size) };
            let right = format!("{from:>6}  {date}  {length:>7}  {size:>8}");
            row_line(m.title.clone(), right, area.width, Style::new(), Style::new().fg(DIM))
        })
        .collect();
    f.render_widget(Paragraph::new(lines), area);
    // The selection is the whole row in reverse video, columns included.
    if let Some(row) = app.memo_sel.checked_sub(first).filter(|r| *r < rows) {
        let r = Rect { y: area.y + row as u16, height: 1, ..area };
        f.buffer_mut().set_style(r, Style::new().fg(Color::Reset).add_modifier(Modifier::REVERSED));
    }
}

/// The recording screen: a running clock, the input level, and a warning when it hears nothing.
fn draw_recording(f: &mut Frame, rec: &Recording, cfg: &Config, area: Rect) {
    let lv = rec.level.lock().unwrap();
    let r = centred(area, 76, 13);
    let block = Block::new()
        .borders(Borders::ALL)
        .title(format!(" ● recording · {} ", rec.title))
        .title_style(Style::new().fg(ERROR).bold())
        .border_style(Style::new().fg(ERROR));
    let inner = block.inner(r).inner(ratatui::layout::Margin { horizontal: 1, vertical: 0 });
    f.render_widget(block, r);
    let [_, clock_row, _, input, meter, _, warn1, warn2, _, keys] =
        Layout::vertical([Constraint::Length(1); 10]).areas(inner);
    let el = rec.started.elapsed().as_secs_f64();
    f.render_widget(
        Paragraph::new(row_line(
            clock(el),
            format!("{} · into {}", memos::size(rec.bytes()), tilde(&cfg.recordings_dir)),
            clock_row.width,
            Style::new().bold(),
            Style::new().fg(DIM),
        )),
        clock_row,
    );
    let db = lv.db.unwrap_or(f64::NEG_INFINITY);
    let label = if db.is_finite() { format!("{db:.0} dB") } else { "silence".into() };
    f.render_widget(
        Paragraph::new(row_line(
            format!("Input: {}", rec.device),
            label,
            input.width,
            Style::new(),
            Style::new().fg(DIM),
        )),
        input,
    );
    // -60 dB to 0 dB across the bar.
    let ratio = if db.is_finite() { ((db + 60.0) / 60.0).clamp(0.0, 1.0) } else { 0.0 };
    let silent_for = lv.silent_since.map(|t| t.elapsed().as_secs()).unwrap_or(0);
    let colour = if silent_for >= 5 { ERROR } else { DONE };
    f.render_widget(
        LineGauge::default()
            .ratio(ratio)
            .label("")
            .line_set(symbols::line::THICK)
            .filled_style(Style::new().fg(colour))
            .unfilled_style(Style::new().fg(DIM)),
        meter,
    );
    if lv.db.is_none() && el > 3.0 {
        f.render_widget(Paragraph::new("Waiting for the microphone… (allow access if macOS asks)".fg(ERROR)), warn1);
    } else if silent_for >= 5 {
        let msg = format!("Silent for {}s (below {SILENCE_DB:.0} dB): is this the right input?", silent_for);
        f.render_widget(Paragraph::new(msg.fg(ERROR)), warn1);
        f.render_widget(
            Paragraph::new("Lid closed? The built-in mic hears nothing: check Sound › Input.".fg(DIM)),
            warn2,
        );
    }
    f.render_widget(Paragraph::new("Enter stop and save".fg(DIM)), keys);
}

fn draw_path(f: &mut Frame, app: &App, area: Rect) -> Option<Position> {
    let [hint, field, check] = Layout::vertical([Constraint::Length(1); 3]).areas(area);
    f.render_widget(Paragraph::new("Drop an audio file here, or type its path.".fg(DIM)), hint);
    let (line, col) = field_line(&app.input, field.width);
    f.render_widget(Paragraph::new(line), field);
    let p = crate::paths::resolve(&app.input.text);
    let status = if app.input.text.trim().is_empty() {
        Span::raw("")
    } else if p.is_file() {
        let mb = std::fs::metadata(&p).map(|m| m.len() as f64 / 1e6).unwrap_or(0.0);
        Span::styled(
            format!("✓ {} · {mb:.1} MB", p.file_name().unwrap_or_default().to_string_lossy()),
            Style::new().fg(DONE),
        )
    } else {
        Span::styled("no file at that path yet", Style::new().fg(DIM))
    };
    f.render_widget(Paragraph::new(status), check);
    Some(Position::new(field.x + col, field.y))
}

fn stage_rows(f: &mut Frame, label: &str, s: &Stage, area: Rect) {
    let [head, bar] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);
    let (ratio, left) = s.progress();
    let (right, colour) = match (s.took, left) {
        (Some(t), _) => (format!("done · {:.1}s", t.as_secs_f64()), DONE),
        (None, Some(l)) => (format!("{:.0}% · ~{} left", ratio * 100.0, clock(l.ceil())), ACCENT),
        (None, None) if s.started.is_some() => (format!("{:.0}% · finishing…", ratio * 100.0), ACCENT),
        _ => ("waiting".into(), DIM),
    };
    f.render_widget(
        Paragraph::new(row_line(format!("{label} "), right, head.width, Style::new().bold(), Style::new().fg(colour))),
        head,
    );
    f.render_widget(
        LineGauge::default()
            .ratio(ratio)
            .label("")
            .line_set(symbols::line::THICK)
            .filled_style(Style::new().fg(colour))
            .unfilled_style(Style::new().fg(DIM)),
        bar,
    );
}

fn draw_working(f: &mut Frame, app: &App, area: Rect) {
    let Screen::Working { job, file, title } = &app.screen else { return };
    let p = job.progress.lock().unwrap().clone();
    let r = centred(area, 76, 11);
    let name = title.clone().unwrap_or_else(|| file.file_name().unwrap_or_default().to_string_lossy().to_string());
    let block = dim_block(format!(" {name} ")).title_style(Style::new().fg(ACCENT).bold());
    let inner = block.inner(r).inner(ratatui::layout::Margin { horizontal: 1, vertical: 0 });
    f.render_widget(block, r);
    let [meta, _, asr, _, diar, _, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let m = if p.duration > 0.0 {
        format!("{} of audio · on this Mac, nothing uploaded", clock(p.duration))
    } else {
        "reading the file…".into()
    };
    f.render_widget(Paragraph::new(m.fg(DIM)), meta);
    if !p.prepared {
        f.render_widget(Paragraph::new("Preparing audio…".fg(ACCENT)), asr);
    } else {
        stage_rows(f, "Transcribing · Parakeet", &p.asr, asr);
        stage_rows(f, "Speakers · Nemotron", &p.diar, diar);
    }
    f.render_widget(Paragraph::new("Esc cancel".fg(DIM)), keys);
}

fn draw_doc(f: &mut Frame, app: &mut App, area: Rect) {
    let Screen::Doc { t, scroll } = &app.screen else { return };
    let name = t.name();
    let plural = if t.speakers == 1 { "" } else { "s" };
    let block = dim_block(format!(" {name} · {} · {} speaker{plural} ", clock(t.duration), t.speakers))
        .title_style(Style::new().fg(ACCENT).bold());
    let inner = block.inner(area);
    f.render_widget(block, area);
    // A reading column: at most 88 wide, centred, with a margin.
    let w = inner.width.saturating_sub(4).min(88);
    let col =
        Rect { x: inner.x + (inner.width - w) / 2, y: inner.y + 1, width: w, height: inner.height.saturating_sub(1) };
    let mut lines: Vec<Line> = Vec::new();
    for turn in &t.turns {
        let c = SPEAKERS[(turn.speaker.saturating_sub(1)) % SPEAKERS.len()];
        lines.push(Line::from(vec![
            Span::styled(format!("Speaker {}", turn.speaker), Style::new().fg(c).bold()),
            Span::styled(format!("  {}", clock(turn.start)), Style::new().fg(DIM)),
        ]));
        lines.push(Line::from(turn.text.clone()));
        lines.push(Line::from(""));
    }
    if t.turns.is_empty() {
        lines.push(Line::from("No speech found.".fg(DIM)));
    }
    let para = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total = para.line_count(col.width);
    let max = total.saturating_sub(col.height as usize);
    let scroll = (*scroll).min(max);
    f.render_widget(para.scroll((scroll as u16, 0)), col);
    if let Some(pct) = (scroll * 100).checked_div(max) {
        let pct = format!(" {pct}% ");
        let x = area.right().saturating_sub(pct.width() as u16 + 2);
        f.render_widget(Paragraph::new(pct.fg(DIM)), Rect { x, y: area.bottom() - 1, width: 6, height: 1 });
    }
    app.max_scroll = max;
    app.page = col.height as usize;
    if let Screen::Doc { scroll: s, .. } = &mut app.screen {
        *s = scroll;
    }
}

fn draw_status(f: &mut Frame, app: &App, area: Rect) {
    let mut spans = vec![
        Span::styled(" TRANSCRIBE ", Style::new().fg(ACCENT).add_modifier(Modifier::REVERSED | Modifier::BOLD)),
        Span::styled(format!(" saves to {} ", tilde(&app.cfg.save_dir)), Style::new().fg(DIM)),
    ];
    if let Some((m, err)) = &app.message {
        spans.push(Span::styled(format!("· {m} "), Style::new().fg(if *err { ERROR } else { DONE })));
    }
    let keys = match (&app.screen, app.overlay.is_some()) {
        (_, true) => "",
        (Screen::Doc { .. }, _) => "↑↓/jk scroll  space page  g/G ends  s save  , settings  n new  q quit ",
        _ => "",
    };
    let left_w: usize = spans.iter().map(|s| s.content.width()).sum();
    let room = (area.width as usize).saturating_sub(left_w);
    if keys.width() < room {
        spans.push(Span::raw(" ".repeat(room - keys.width())));
        spans.push(Span::styled(keys, Style::new().fg(DIM)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_save(f: &mut Frame, cfg: &Config, name: &Field, error: &Option<String>, area: Rect) -> Option<Position> {
    let into = format!("into {}", tilde(&cfg.save_dir));
    draw_name(f, " save transcript ", &into, name, error, "Enter save · type to rename · Esc cancel", area)
}

/// A small dialog around one name field.
fn draw_name(
    f: &mut Frame,
    title: &str,
    note: &str,
    name: &Field,
    error: &Option<String>,
    help: &str,
    area: Rect,
) -> Option<Position> {
    let r = centred(area, 64, 7);
    f.render_widget(Clear, r);
    let block = Block::new().borders(Borders::ALL).title(title.to_string()).border_style(Style::new().fg(ACCENT));
    let inner = block.inner(r).inner(ratatui::layout::Margin { horizontal: 1, vertical: 0 });
    f.render_widget(block, r);
    let [folder, _, field, _, help_row] = Layout::vertical([Constraint::Length(1); 5]).areas(inner);
    f.render_widget(Paragraph::new(note.to_string().fg(DIM)), folder);
    let (line, col) = field_line(name, field.width);
    f.render_widget(Paragraph::new(line), field);
    let msg = error.clone().unwrap_or_else(|| help.to_string());
    f.render_widget(Paragraph::new(msg.fg(if error.is_some() { ERROR } else { DIM })), help_row);
    Some(Position::new(field.x + col, field.y))
}

fn draw_settings(
    f: &mut Frame,
    cfg: &Config,
    sel: usize,
    editing: &Option<Field>,
    error: &Option<String>,
    area: Rect,
) -> Option<Position> {
    let r = centred(area, 72, 9);
    f.render_widget(Clear, r);
    let block = Block::new().borders(Borders::ALL).title(" settings ").border_style(Style::new().fg(ACCENT));
    let inner = block.inner(r).inner(ratatui::layout::Margin { horizontal: 1, vertical: 0 });
    f.render_widget(block, r);
    let [row0, row1, _, field, _, path, help] = Layout::vertical([Constraint::Length(1); 7]).areas(inner);
    let rows = [("Transcripts folder", &cfg.save_dir, row0), ("Recordings folder", &cfg.recordings_dir, row1)];
    for (i, (label, dir, row)) in rows.iter().enumerate() {
        // A folder keeps its end (the part that tells folders apart) when it has to shorten.
        let room = (row.width as usize).saturating_sub(label.width() + EDIT_HINT.width() + 2);
        let mut folder = tilde(dir);
        if folder.width() > room {
            while folder.width() + 1 > room && !folder.is_empty() {
                folder.remove(0);
            }
            folder.insert(0, '…');
        }
        let line = row_line(
            label.to_string(),
            format!("{folder}{EDIT_HINT}"),
            row.width,
            Style::new(),
            Style::new().fg(ACCENT),
        );
        f.render_widget(Paragraph::new(line), *row);
        if i == sel {
            f.buffer_mut().set_style(*row, Style::new().add_modifier(Modifier::REVERSED));
        }
    }
    let mut cursor = None;
    match editing {
        Some(fd) => {
            let (l, col) = field_line(fd, field.width);
            f.render_widget(Paragraph::new(l), field);
            cursor = Some(Position::new(field.x + col, field.y));
        }
        None => f.render_widget(Paragraph::new(format!("kept in {}", tilde(&Config::path())).fg(DIM)), path),
    }
    let msg = error.clone().unwrap_or_else(|| match editing {
        Some(_) => "type or drop a folder · Enter set · Esc back".into(),
        None => "↑↓ choose · Enter change · Esc close · saved at once".into(),
    });
    f.render_widget(Paragraph::new(msg.fg(if error.is_some() { ERROR } else { DIM })), help);
    cursor
}
