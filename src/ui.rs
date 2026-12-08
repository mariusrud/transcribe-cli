//! Drawing. The look follows atlas-cli: named ANSI colours only, so the terminal's own palette
//! decides it; dim borders, a cyan accent, the background never painted but for a selection. The
//! overlays, the key bar and help are tui-story's default drawings in its default theme.

use std::time::Instant;

use tui_story::Field;
use tui_story::Theme;
use tui_story::draw::{frame, popup};
use tui_story::keybar::{self, Hint};
use tui_story::ratatui::Frame;
use tui_story::ratatui::layout::{Constraint, Layout, Margin, Position, Rect};
use tui_story::ratatui::style::{Color, Modifier, Style, Stylize};
use tui_story::ratatui::symbols;
use tui_story::ratatui::text::{Line, Span};
use tui_story::ratatui::widgets::{Block, Borders, LineGauge, Paragraph, Wrap};
use tui_story::{dialog, help, list, menu};
use unicode_width::UnicodeWidthStr;

use crate::actions::{ACTIONS, Action, help_sections};
use crate::app::{App, Overlay, Screen, Source};
use crate::config::Config;
use crate::memos::{self, VoiceMemos};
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

fn dim_block(title: String) -> Block<'static> {
    Block::new().borders(Borders::ALL).title(title).border_style(Style::new().fg(DIM))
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

/// A tui-story field after the prompt, its selection in the theme's selected style. Returns the
/// line and the caret's column.
fn field_line(f: &Field, width: u16, theme: &Theme) -> (Line<'static>, u16) {
    let v = f.view((width as usize).saturating_sub(PROMPT.width() + 1));
    let mut spans = vec![Span::styled(PROMPT, Style::new().fg(ACCENT))];
    let mut col = 0;
    for c in v.text.chars() {
        let w = c.to_string().width();
        let on = v.selected.as_ref().is_some_and(|s| s.contains(&col));
        spans.push(Span::styled(c.to_string(), if on { theme.selected } else { theme.text }));
        col += w;
    }
    (Line::from(spans), (PROMPT.width() + v.cursor) as u16)
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let theme = Theme::default();
    let [main, status, bar] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(app.keybar.height())])
            .areas(f.area());
    let mut cursor = None;
    match &app.screen {
        Screen::Input => cursor = draw_input(f, app, main),
        Screen::Working { .. } => draw_working(f, app, main),
        Screen::Doc { .. } => draw_doc(f, app, main),
        Screen::Recording(rec) => draw_recording(f, rec, main),
    }
    draw_status(f, app, status, &theme);
    // The overlay comes out while it draws, so help and the menu can ask the app what is live.
    let mut overlay = app.overlay.take();
    match &mut overlay {
        Some(Overlay::Help(h)) => {
            help::draw_with(f, main, h, ACTIONS, &help_sections(), |a| app.live(a), &theme);
        }
        Some(Overlay::Menu(m)) => {
            menu::draw(f, main, m, ACTIONS, &theme);
        }
        Some(Overlay::Delete { confirm, .. }) => {
            dialog::draw_confirm(f, main, confirm, &theme);
        }
        Some(Overlay::Save(p) | Overlay::Rename { prompt: p, .. }) => {
            cursor = Some(dialog::draw_prompt(f, main, p, &theme));
        }
        Some(Overlay::Settings { list, editing }) => {
            cursor = draw_settings(f, &app.cfg, &app.config_path, list, editing, main, &theme)
        }
        Some(Overlay::NewRecording { name }) => cursor = draw_new_recording(f, &app.cfg, name, main, &theme),
        None => {}
    }
    let hints = hints(app, overlay.as_ref());
    app.overlay = overlay;
    if app.keybar.shown() {
        keybar::draw(f, bar, &hints, &theme);
    }
    if let Some(p) = cursor {
        f.set_cursor_position(p);
    }
}

/// The key bar for where you are: the table's keys on a screen, a dialog's own keys in one.
fn hints(app: &App, overlay: Option<&Overlay>) -> Vec<Hint> {
    use Action::*;
    let raw = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, w)| Hint::raw(*k, *w)).collect();
    match overlay {
        Some(Overlay::Help(_)) => return raw(&[("j k", "scroll"), ("?", "close")]),
        Some(Overlay::Menu(_)) => return raw(&[("Enter", "choose"), ("Esc", "close")]),
        Some(Overlay::Delete { .. }) => return raw(&[("← →", "choose"), ("Enter", "answer"), ("Esc", "cancel")]),
        Some(Overlay::Save(_)) => return raw(&[("Enter", "save"), ("Esc", "cancel")]),
        Some(Overlay::Rename { .. }) => return raw(&[("Enter", "rename"), ("Esc", "cancel")]),
        Some(Overlay::Settings { editing: Some(_), .. }) => {
            return raw(&[("Enter", "set"), ("type or drop", "a folder"), ("Esc", "back")]);
        }
        Some(Overlay::Settings { .. }) => return raw(&[("Enter", "change"), ("Esc", "close")]),
        Some(Overlay::NewRecording { .. }) => {
            return raw(&[("Enter", "record"), ("Tab", "mic / computer audio"), ("Esc", "cancel")]);
        }
        None => {}
    }
    let wanted: &[(Action, &str)] = match &app.screen {
        Screen::Input if app.source == Source::Path => {
            return raw(&[("Enter", "transcribe"), ("Tab", "tabs"), ("Esc", "clear"), ("Ctrl-Q", "quit")]);
        }
        Screen::Input => &[
            (Open, "open"),
            (Menu, "menu"),
            (New, "record"),
            (Again, "transcribe"),
            (Next, "tabs"),
            (Settings, "settings"),
            (Quit, "quit"),
        ],
        Screen::Doc { .. } => &[
            (Back, "list"),
            (Next, "next"),
            (Copy, "copy"),
            (Save, "save"),
            (Again, "again"),
            (Menu, "menu"),
            (Quit, "quit"),
        ],
        Screen::Working { .. } => &[(Cancel, "cancel"), (Quit, "quit")],
        Screen::Recording(_) => &[(Save, "stop, save and transcribe"), (Quit, "save and quit")],
    };
    keybar::hints(ACTIONS, |a| app.live(a), wanted)
}

/// The sources as tabs; the active one reads as a chip.
fn tabs(active: Source) -> Line<'static> {
    let tab = |label: String, on: bool| {
        if on {
            Span::styled(label, Style::new().fg(ACCENT).add_modifier(Modifier::REVERSED | Modifier::BOLD))
        } else {
            Span::styled(label, Style::new().fg(DIM))
        }
    };
    let mut spans = vec![Span::raw(" ")];
    for (i, (label, s)) in
        [("Recordings", Source::Recordings), ("Voice Memos", Source::Memos), ("File path", Source::Path)]
            .into_iter()
            .enumerate()
    {
        spans.push(tab(format!(" {} {label} ", i + 1), active == s));
        spans.push(Span::raw(" "));
    }
    Line::from(spans)
}

fn draw_input(f: &mut Frame, app: &mut App, area: Rect) -> Option<Position> {
    let r = tui_story::draw::popup(area, 80, 20);
    let block = dim_block(" transcribe ".into()).title_style(Style::new().fg(ACCENT).bold());
    let inner = block.inner(r);
    f.render_widget(block, r);
    let [top, _, body] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)]).areas(inner);
    f.render_widget(Paragraph::new(tabs(app.source)), top);
    let body = Rect { x: body.x + 1, width: body.width.saturating_sub(2), ..body };
    match app.source {
        Source::Recordings | Source::Memos => {
            draw_memos(f, app, body);
            None
        }
        Source::Path => draw_path(f, app, body),
    }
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

fn draw_memos(f: &mut Frame, app: &mut App, area: Rect) {
    let tab = app.source;
    let sel = app.selected();
    app.page = area.height as usize;
    let list = app.shown(tab);
    if list.is_empty() {
        let mut lines = match (tab, &app.memos.voice_memos) {
            (Source::Memos, VoiceMemos::Blocked) => blocked_lines(app),
            (Source::Memos, _) => vec![Line::from("No Voice Memos recordings found.".fg(DIM))],
            _ => vec![
                Line::from("No recordings yet.".fg(DIM)),
                Line::from(""),
                Line::from(format!("Press n to record into {}.", tilde(&app.cfg.recordings_dir)).fg(DIM)),
            ],
        };
        if tab == Source::Memos {
            lines.extend([Line::from(""), Line::from("Press n to record here instead.".fg(DIM))]);
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
        return;
    }
    let rows = area.height as usize;
    // Keep the selection on screen, scrolling the list under it.
    let first = sel.saturating_sub(rows.saturating_sub(1));
    let lines: Vec<Line> = list
        .iter()
        .skip(first)
        .take(rows)
        .map(|m| {
            // Fixed-width columns, flush right: date, length, size (☁ when only in iCloud).
            let date = m.date.map(memos::when).unwrap_or_default();
            let length = m.duration.map(clock).unwrap_or_default();
            let size = if m.in_cloud { "☁ iCloud".to_string() } else { memos::size(m.size) };
            let mark = if m.transcribed { "✎ " } else { "  " };
            let right = format!("{mark}{date}  {length:>7}  {size:>8}");
            row_line(m.title.clone(), right, area.width, Style::new(), Style::new().fg(DIM))
        })
        .collect();
    f.render_widget(Paragraph::new(lines), area);
    // The selection is the whole row, columns included, in the theme's selected style.
    if let Some(row) = sel.checked_sub(first).filter(|r| *r < rows) {
        let r = Rect { y: area.y + row as u16, height: 1, ..area };
        f.buffer_mut().set_style(r, Theme::default().selected);
    }
}

/// One labelled level meter: a name, its level on the right, then the bar from -60 to 0 dB.
fn meter(f: &mut Frame, label: String, db: Option<f64>, silent_for: u64, rows: [Rect; 2]) {
    let db = db.unwrap_or(f64::NEG_INFINITY);
    let reading = if db.is_finite() { format!("{db:.0} dB") } else { "silence".into() };
    f.render_widget(
        Paragraph::new(row_line(label, reading, rows[0].width, Style::new(), Style::new().fg(DIM))),
        rows[0],
    );
    let ratio = if db.is_finite() { ((db + 60.0) / 60.0).clamp(0.0, 1.0) } else { 0.0 };
    f.render_widget(
        LineGauge::default()
            .ratio(ratio)
            .label("")
            .line_set(symbols::line::THICK)
            .filled_style(Style::new().fg(if silent_for >= 5 { ERROR } else { DONE }))
            .unfilled_style(Style::new().fg(DIM)),
        rows[1],
    );
}

/// The recording screen: a running clock, the input levels, and a warning when it hears nothing.
fn draw_recording(f: &mut Frame, rec: &Recording, area: Rect) {
    let lv = rec.level.lock().unwrap();
    // With a live transcript the box grows to show its last lines.
    let live_rows: u16 = if rec.live.is_some() { (area.height.saturating_sub(17)).clamp(4, 14) } else { 0 };
    let r = popup(area, 76, if rec.call { 15 } else { 13 } + live_rows);
    let block = Block::new()
        .borders(Borders::ALL)
        .title(format!(" ● recording · {} ", rec.title))
        .title_style(Style::new().fg(ERROR).bold())
        .border_style(Style::new().fg(ERROR));
    let inner = block.inner(r).inner(Margin { horizontal: 1, vertical: 0 });
    f.render_widget(block, r);
    let rows: Vec<Rect> = Layout::vertical([Constraint::Length(1); 12]).split(inner).to_vec();
    let el = rec.started.elapsed().as_secs_f64();
    f.render_widget(
        Paragraph::new(row_line(
            clock(el),
            memos::size(rec.bytes()),
            rows[1].width,
            Style::new().bold(),
            Style::new().fg(DIM),
        )),
        rows[1],
    );
    let since = |t: Option<Instant>| t.map(|t| t.elapsed().as_secs()).unwrap_or(0);
    let mic_silent = since(lv.silent_since);
    meter(f, format!("Mic: {}", rec.device), lv.db, mic_silent, [rows[3], rows[4]]);
    let mut next = 6;
    if rec.call {
        // Nothing playing is normal between sentences, so this bar never turns red.
        meter(f, "Computer audio".into(), lv.sys_db, 0, [rows[6], rows[7]]);
        next = 9;
    }
    let (w1, w2) = (rows[next], rows[next + 1]);
    if lv.db.is_none() && el > 3.0 {
        f.render_widget(Paragraph::new("Waiting for the microphone… (allow access if macOS asks)".fg(ERROR)), w1);
    } else if mic_silent >= 5 {
        let msg = format!("Mic silent for {mic_silent}s (below {SILENCE_DB:.0} dB): is this the right input?");
        f.render_widget(Paragraph::new(msg.fg(ERROR)), w1);
        f.render_widget(Paragraph::new("Lid closed? The built-in mic hears nothing: check Sound › Input.".fg(DIM)), w2);
    } else if rec.call && since(lv.sys_silent_since) >= 20 {
        f.render_widget(
            Paragraph::new("No computer audio yet. If the call is playing, allow your terminal".fg(DIM)),
            w1,
        );
        f.render_widget(Paragraph::new("in Privacy & Security › Screen & System Audio Recording.".fg(DIM)), w2);
    }
    if let Some(live) = &rec.live {
        let g = live.text.lock().unwrap();
        let area = Rect { y: inner.y + inner.height.saturating_sub(live_rows + 1), height: live_rows, ..inner };
        let mut head: Vec<Line> = vec![Line::from("Live transcript".fg(DIM).bold())];
        if let Some(e) = &g.error {
            head.push(Line::from(e.clone().fg(ERROR)));
        } else if !g.status.is_empty() {
            head.push(Line::from(g.status.clone().fg(DIM)));
        } else if g.lines.is_empty() && g.partial.trim().is_empty() {
            head.push(Line::from("listening…".fg(DIM)));
        }
        // The newest lines that fit, wrapped, with the line being heard last.
        let mut body: Vec<Line> = g.lines.iter().map(|l| Line::from(l.clone())).collect();
        if !g.partial.trim().is_empty() {
            body.push(Line::from(g.partial.trim().to_string().fg(DIM)));
        }
        let hh = (head.len() as u16).min(live_rows);
        let room = live_rows - hh;
        f.render_widget(Paragraph::new(head), Rect { height: hh, ..area });
        let total = Paragraph::new(body.clone()).wrap(Wrap { trim: true }).line_count(area.width) as u16;
        f.render_widget(
            Paragraph::new(body).wrap(Wrap { trim: true }).scroll((total.saturating_sub(room), 0)),
            Rect { y: area.y + hh, height: room, ..area },
        );
    }
}

fn draw_path(f: &mut Frame, app: &App, area: Rect) -> Option<Position> {
    let [hint, field, check] = Layout::vertical([Constraint::Length(1); 3]).areas(area);
    f.render_widget(Paragraph::new("Drop an audio file here, or type its path.".fg(DIM)), hint);
    let (line, col) = field_line(&app.input, field.width, &Theme::default());
    f.render_widget(Paragraph::new(line), field);
    let p = app.input_path();
    let status = if app.input.as_str().trim().is_empty() {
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
    let r = popup(area, 76, 9);
    let name = title.clone().unwrap_or_else(|| file.file_name().unwrap_or_default().to_string_lossy().to_string());
    let block = dim_block(format!(" {name} ")).title_style(Style::new().fg(ACCENT).bold());
    let inner = block.inner(r).inner(Margin { horizontal: 1, vertical: 0 });
    f.render_widget(block, r);
    let [meta, _, asr, _, diar] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(2),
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
            Span::styled(t.label(turn.speaker), Style::new().fg(c).bold()),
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

/// The app's chip, where transcripts save, and the status message.
fn draw_status(f: &mut Frame, app: &App, area: Rect, theme: &Theme) {
    let mut spans = vec![
        Span::styled(" TRANSCRIBE ", Style::new().fg(ACCENT).add_modifier(Modifier::REVERSED | Modifier::BOLD)),
        Span::styled(format!(" saves to {} ", tilde(&app.cfg.save_dir)), Style::new().fg(DIM)),
    ];
    if app.status.message().is_some() {
        spans.push(Span::styled("· ", Style::new().fg(DIM)));
        spans.extend(app.status.line(theme).spans);
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The new-recording box: what to record, and its name.
fn draw_new_recording(f: &mut Frame, cfg: &Config, name: &Field, area: Rect, theme: &Theme) -> Option<Position> {
    let r = popup(area, 64, 7);
    let inner = frame(f, r, "New recording", theme).inner(Margin { horizontal: 1, vertical: 0 });
    let [mode, note, _, field] = Layout::vertical([Constraint::Length(1); 4]).areas(inner);
    let choice = |label: &'static str, on: bool| {
        if on {
            Span::styled(
                format!(" {label} "),
                Style::new().fg(ACCENT).add_modifier(Modifier::REVERSED | Modifier::BOLD),
            )
        } else {
            Span::styled(format!(" {label} "), Style::new().fg(DIM))
        }
    };
    let call = cfg.computer_audio;
    f.render_widget(
        Paragraph::new(Line::from(vec![
            choice("Mic only", !call),
            Span::raw(" "),
            choice("Mic + computer audio", call),
        ])),
        mode,
    );
    let what = if call { "for calls: you left, the call right" } else { "for the room" };
    f.render_widget(Paragraph::new(format!("{what} · into {}", tilde(&cfg.recordings_dir)).fg(DIM)), note);
    let (line, col) = field_line(name, field.width, theme);
    f.render_widget(Paragraph::new(line), field);
    Some(Position::new(field.x + col, field.y))
}

fn draw_settings(
    f: &mut Frame,
    cfg: &Config,
    kept: &std::path::Path,
    sel: &mut tui_story::list::List,
    editing: &Option<Field>,
    area: Rect,
    theme: &Theme,
) -> Option<Position> {
    let r = popup(area, 72, 7);
    let inner = frame(f, r, "Settings", theme).inner(Margin { horizontal: 1, vertical: 0 });
    let [rows, _, field, path] =
        Layout::vertical([Constraint::Length(2), Constraint::Length(1), Constraint::Length(1), Constraint::Length(1)])
            .areas(inner);
    let lines: Vec<Line> = [("Transcripts folder", &cfg.save_dir), ("Recordings folder", &cfg.recordings_dir)]
        .iter()
        .map(|(label, dir)| {
            // A folder keeps its end (the part that tells folders apart) when it has to shorten.
            let room = (rows.width as usize).saturating_sub(label.width() + EDIT_HINT.width() + 2);
            let mut folder = tilde(dir);
            if folder.width() > room {
                while folder.width() + 1 > room && !folder.is_empty() {
                    folder.remove(0);
                }
                folder.insert(0, '…');
            }
            row_line(
                label.to_string(),
                format!("{folder}{EDIT_HINT}"),
                rows.width,
                Style::new(),
                Style::new().fg(ACCENT),
            )
        })
        .collect();
    list::draw_lines(f, rows, sel, lines, theme);
    match editing {
        Some(fd) => {
            let (l, col) = field_line(fd, field.width, theme);
            f.render_widget(Paragraph::new(l), field);
            Some(Position::new(field.x + col, field.y))
        }
        None => {
            f.render_widget(Paragraph::new(format!("kept in {} · saved at once", tilde(kept)).fg(DIM)), path);
            None
        }
    }
}
