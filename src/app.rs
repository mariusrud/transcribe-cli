//! What is on screen and what each key does there.

use std::path::{Path, PathBuf};
use std::sync::mpsc::TryRecvError;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::config::Config;
use crate::memos::{self, Listing, Memo, Origin};
use crate::paths;
use crate::pipeline::{self, Job, Transcript};
use crate::recorder::{self, Recording};

/// A one-line text field. A prefilled value is `fresh`: shown selected, and the first key typed
/// replaces it (Enter keeps it).
#[derive(Default)]
pub struct Field {
    pub text: String,
    pub fresh: bool,
}

impl Field {
    pub fn prefilled(text: String) -> Field {
        Field { text, fresh: true }
    }
    fn type_char(&mut self, c: char) {
        if std::mem::take(&mut self.fresh) {
            self.text.clear();
        }
        self.text.push(c);
    }
    fn backspace(&mut self) {
        if std::mem::take(&mut self.fresh) {
            self.text.clear();
        } else {
            self.text.pop();
        }
    }
    fn paste(&mut self, s: &str) {
        if std::mem::take(&mut self.fresh) {
            self.text.clear();
        }
        self.text.push_str(s.trim_end_matches(['\r', '\n']));
    }
    /// Shared editing keys; true when the key was one of them.
    fn edit(&mut self, k: &KeyEvent) -> bool {
        match k.code {
            KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => *self = Field::default(),
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => self.type_char(c),
            KeyCode::Backspace => self.backspace(),
            _ => return false,
        }
        true
    }
}

/// Where the start screen picks audio from, in tab order; ←→ (and Tab) move between them.
#[derive(Clone, Copy, PartialEq)]
pub enum Source {
    Memos,
    Recordings,
    Path,
}

impl Source {
    pub const ALL: [Source; 3] = [Source::Recordings, Source::Memos, Source::Path];

    fn step(self, by: isize) -> Source {
        let i = Source::ALL.iter().position(|s| *s == self).unwrap() as isize;
        Source::ALL[(i + by).rem_euclid(3) as usize]
    }

    /// The recordings a list tab shows.
    fn origin(self) -> Option<Origin> {
        match self {
            Source::Memos => Some(Origin::VoiceMemos),
            Source::Recordings => Some(Origin::Folder),
            Source::Path => None,
        }
    }
}

/// How many recent recordings the picker lists.
const MEMO_LIMIT: usize = 50;

pub enum Screen {
    Input,
    Working { job: Job, file: PathBuf, title: Option<String> },
    Doc { t: Transcript, scroll: usize },
    Recording(Recording),
}

pub enum Overlay {
    /// Asks before moving the transcribed recording to the Trash.
    Delete {
        path: PathBuf,
        error: Option<String>,
    },
    Save {
        name: Field,
        error: Option<String>,
    },
    /// `sel` is the row: 0 the transcripts folder, 1 the recordings folder.
    Settings {
        sel: usize,
        editing: Option<Field>,
        error: Option<String>,
    },
    NewRecording {
        name: Field,
        error: Option<String>,
    },
}

pub struct App {
    pub cfg: Config,
    pub screen: Screen,
    pub overlay: Option<Overlay>,
    pub input: Field,
    pub source: Source,
    pub memos: Listing,
    /// The selected row on the Voice Memos and the Recordings tab.
    pub sel: [usize; 2],
    /// The app to grant Full Disk Access to, and its location, when it could be found.
    pub host: Option<(String, PathBuf)>,
    /// The status-bar message, and whether it is an error.
    pub message: Option<(String, bool)>,
    pub quit: bool,
    /// Set by the renderer: the last scroll position and a page's height in the document.
    pub max_scroll: usize,
    pub page: usize,
}

/// Puts `text` on the clipboard; the status message says how it went.
fn copy(text: &str, what: &str) -> (String, bool) {
    use std::io::Write;
    let done = std::process::Command::new("/usr/bin/pbcopy")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            c.stdin.take().unwrap().write_all(text.as_bytes())?;
            c.wait()
        })
        .is_ok_and(|s| s.success());
    if done { (format!("copied the {what}"), false) } else { (format!("could not copy the {what}"), true) }
}

impl App {
    pub fn new(cfg: Config) -> App {
        // A recording nothing could save (the watchdog did not run either) is saved now.
        let mut message = None;
        let mut saved = None;
        for p in recorder::pending() {
            match recorder::finish(&p.stream, &p.title, &cfg.recordings_dir) {
                Ok(path) => {
                    message = Some((format!("saved unfinished recording {}", p.title), false));
                    saved = Some(path);
                }
                Err(e) => message = Some((format!("could not save unfinished recording {}: {e}", p.title), true)),
            }
        }
        let mut app = App {
            memos: memos::load(MEMO_LIMIT, &cfg.recordings_dir),
            cfg,
            screen: Screen::Input,
            overlay: None,
            input: Field::default(),
            source: Source::Recordings,
            sel: [0, 0],
            host: memos::host_app(),
            message,
            quit: false,
            max_scroll: 0,
            page: 10,
        };
        if let Some(path) = saved {
            app.source = Source::Recordings;
            app.reload(Some(&path));
        }
        app
    }

    pub fn start(&mut self, file: PathBuf, title: Option<String>) {
        if !file.is_file() && pipeline::placeholder(&file).is_none() {
            self.message = Some((format!("no file at {}", paths::tilde(&file)), true));
            return;
        }
        self.message = None;
        self.screen = Screen::Working { job: pipeline::start(file.clone(), self.cfg.clone()), file, title };
    }

    /// Back to the start screen, with the recordings list read afresh.
    fn new_file(&mut self) {
        self.input = Field::default();
        self.reload(None);
        self.screen = Screen::Input;
    }

    /// Reads the lists again, selecting `select` on the Recordings tab when it is there.
    fn reload(&mut self, select: Option<&Path>) {
        self.memos = memos::load(MEMO_LIMIT, &self.cfg.recordings_dir);
        self.sel = [0, 0];
        if let Some(i) = select.and_then(|p| self.shown(Source::Recordings).iter().position(|m| m.path == p)) {
            self.sel[1] = i;
        }
    }

    /// The rows a list tab shows, newest first.
    pub fn shown(&self, tab: Source) -> Vec<&Memo> {
        self.memos.items.iter().filter(|m| Some(m.origin) == tab.origin()).collect()
    }

    /// `ts start`: records at once, mic only, under `title` or the next free `Recording-NNNN`.
    pub fn record_now(&mut self, title: Option<String>) {
        self.source = Source::Recordings;
        let title = title.unwrap_or_else(|| {
            let dirs = [self.cfg.recordings_dir.as_path(), &recorder::state_dir()];
            paths::next_numbered(&dirs, "Recording")
        });
        if title.contains('/') || title.starts_with('.') {
            self.message = Some((format!("{title:?} cannot be a recording's name"), true));
            return;
        }
        match Recording::start(&title, &self.cfg.recordings_dir, false) {
            Ok(rec) => self.screen = Screen::Recording(rec),
            Err(e) => self.message = Some((e.to_string(), true)),
        }
    }

    fn new_recording(&mut self) {
        let dirs = [self.cfg.recordings_dir.as_path(), &recorder::state_dir()];
        let name = Field::prefilled(paths::next_numbered(&dirs, "Recording"));
        self.overlay = Some(Overlay::NewRecording { name, error: None });
    }

    /// Stops the recording, saves it into the recordings folder and selects it in the list; with
    /// `transcribe`, goes straight on to transcribing it (and attaching the transcript).
    fn stop_recording(&mut self, transcribe: bool) {
        let Screen::Recording(rec) = std::mem::replace(&mut self.screen, Screen::Input) else { return };
        let title = rec.title.clone();
        match rec.stop(&self.cfg.recordings_dir) {
            Ok(path) => {
                self.source = Source::Recordings;
                self.reload(Some(&path));
                self.message = Some((format!("saved {title} to {}", paths::tilde(&self.cfg.recordings_dir)), false));
                if transcribe {
                    self.start(path, Some(title));
                }
            }
            Err(e) => {
                self.message = Some((format!("{e}; it is kept and saved at the next start"), true));
            }
        }
    }

    /// Picks up a finished job and learns its speed for the next estimate.
    pub fn tick(&mut self) {
        if let Screen::Recording(rec) = &mut self.screen {
            if let Some(err) = rec.failed() {
                // Nothing worth keeping when the microphone never opened.
                if rec.bytes() < 4096 {
                    let _ = std::fs::remove_file(&rec.stream);
                    let _ = std::fs::remove_file(rec.stream.with_extension("json"));
                }
                self.message = Some((err, true));
                self.screen = Screen::Input;
                self.reload(None);
            }
            return;
        }
        let Screen::Working { job, title, .. } = &self.screen else { return };
        let title = title.clone();
        let res = match job.result.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(r) => r,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("the job stopped unexpectedly")),
        };
        let p = job.progress.lock().unwrap().clone();
        match res {
            Ok(mut t) => {
                t.title = title;
                if let Some(took) = p.asr.took {
                    Config::learn(&mut self.cfg.asr_rtf, self.cfg.asr_overhead, p.duration, took.as_secs_f64());
                }
                if let Some(took) = p.diar.took {
                    Config::learn(&mut self.cfg.diar_rtf, self.cfg.diar_overhead, p.duration, took.as_secs_f64());
                }
                let _ = self.cfg.save();
                // The app's own recordings carry their transcript; other files are left as they are.
                if t.source.starts_with(&self.cfg.recordings_dir) {
                    self.message = Some(match pipeline::attach(&t) {
                        Ok(()) => {
                            if let Some(m) = self.memos.items.iter_mut().find(|m| m.path == t.source) {
                                m.transcribed = true;
                            }
                            ("transcript attached to the recording".into(), false)
                        }
                        Err(e) => (e.to_string(), true),
                    });
                }
                self.screen = Screen::Doc { t, scroll: 0 };
            }
            Err(e) => {
                let msg = e.to_string();
                self.message = Some((msg.clone(), msg != "cancelled"));
                self.screen = Screen::Input;
            }
        }
    }

    pub fn paste(&mut self, s: &str) {
        match &mut self.overlay {
            Some(Overlay::Save { name, .. }) | Some(Overlay::NewRecording { name, .. }) => name.paste(s),
            Some(Overlay::Settings { editing: Some(f), .. }) => {
                let p = paths::resolve(s);
                f.paste(&if p.is_dir() { p.display().to_string() } else { s.to_string() });
            }
            Some(_) => {}
            None if matches!(self.screen, Screen::Input) => {
                self.source = Source::Path;
                // A dropped file arrives as a paste: show it as the plain path it resolves to.
                let p = paths::resolve(s);
                if p.is_file() {
                    self.input = Field { text: p.display().to_string(), fresh: false }
                } else {
                    self.input.paste(s)
                }
            }
            None => {}
        }
    }

    pub fn key(&mut self, k: KeyEvent) {
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            if let Screen::Working { job, .. } = &self.screen {
                job.cancel();
            }
            // Quitting mid-recording saves it; it is never thrown away.
            self.stop_recording(false);
            self.quit = true;
            return;
        }
        if self.overlay.is_some() {
            return self.overlay_key(k);
        }
        match &mut self.screen {
            Screen::Input if self.source != Source::Path => {
                let tab = self.source;
                let n = self.shown(tab).len();
                let sel = &mut self.sel[(tab == Source::Recordings) as usize];
                match k.code {
                    // Esc quits as on the path tab; q too, unadvertised.
                    KeyCode::Esc | KeyCode::Char('q') => self.quit = true,
                    // ←→ switch source; Tab does too, unadvertised.
                    KeyCode::Right | KeyCode::Tab => self.source = tab.step(1),
                    KeyCode::Left | KeyCode::BackTab => self.source = tab.step(-1),
                    KeyCode::Down | KeyCode::Char('j') => *sel = (*sel + 1).min(n.saturating_sub(1)),
                    KeyCode::Up | KeyCode::Char('k') => *sel = sel.saturating_sub(1),
                    KeyCode::Home | KeyCode::Char('g') => *sel = 0,
                    KeyCode::End | KeyCode::Char('G') => *sel = n.saturating_sub(1),
                    // n records; r does too, unadvertised. R reads the lists again.
                    KeyCode::Char('n') | KeyCode::Char('r') => self.new_recording(),
                    KeyCode::Char('R') => self.reload(None),
                    KeyCode::Char(',') => self.open_settings(),
                    KeyCode::Enter => {
                        let i = self.sel[(tab == Source::Recordings) as usize];
                        if let Some(memo) = self.shown(tab).get(i) {
                            let (path, title) = (memo.path.clone(), memo.title.clone());
                            // A recording with its transcript attached opens straight away.
                            match memo.transcribed.then(|| pipeline::attached(&path)).flatten() {
                                Some(mut t) => {
                                    t.title = Some(title);
                                    self.message = None;
                                    self.screen = Screen::Doc { t, scroll: 0 };
                                }
                                None => self.start(path, Some(title)),
                            }
                        }
                    }
                    _ => {}
                }
            }
            Screen::Input => match k.code {
                KeyCode::Esc => self.quit = true,
                // The field has no caret movement, so ←→ are free to switch source.
                KeyCode::Right | KeyCode::Tab => self.source = Source::Path.step(1),
                KeyCode::Left | KeyCode::BackTab => self.source = Source::Path.step(-1),
                KeyCode::Enter => self.start(paths::resolve(&self.input.text), None),
                KeyCode::Char(',') if self.input.text.is_empty() => self.open_settings(),
                _ => {
                    self.input.edit(&k);
                }
            },
            Screen::Working { job, .. } => {
                if matches!(k.code, KeyCode::Esc | KeyCode::Char('q')) {
                    job.cancel();
                }
            }
            Screen::Recording(_) => {
                if matches!(k.code, KeyCode::Enter | KeyCode::Esc | KeyCode::Char('s') | KeyCode::Char('q')) {
                    self.stop_recording(true);
                }
            }
            Screen::Doc { t, scroll } => {
                let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                let (max, page) = (self.max_scroll, self.page.max(1));
                match k.code {
                    KeyCode::Down | KeyCode::Char('j') => *scroll = (*scroll + 1).min(max),
                    KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                    KeyCode::Char('d') if ctrl => *scroll = (*scroll + page / 2).min(max),
                    KeyCode::Char('u') if ctrl => *scroll = scroll.saturating_sub(page / 2),
                    KeyCode::PageDown | KeyCode::Char(' ') | KeyCode::Char('f') => *scroll = (*scroll + page).min(max),
                    KeyCode::PageUp | KeyCode::Char('b') => *scroll = scroll.saturating_sub(page),
                    KeyCode::Home | KeyCode::Char('g') => *scroll = 0,
                    KeyCode::End | KeyCode::Char('G') => *scroll = max,
                    KeyCode::Char('s') => {
                        let name = Field::prefilled(paths::next_name(&self.cfg.save_dir));
                        self.overlay = Some(Overlay::Save { name, error: None });
                    }
                    KeyCode::Char(',') => self.open_settings(),
                    KeyCode::Char('n') => self.new_file(),
                    // ←/h toward newer transcripts (past the newest: the list), →/l toward older ones.
                    KeyCode::Left | KeyCode::Char('h') => {
                        let from = t.source.clone();
                        self.step_doc(&from, -1);
                    }
                    KeyCode::Right | KeyCode::Char('l') => {
                        let from = t.source.clone();
                        self.step_doc(&from, 1);
                    }
                    // c copies the transcript, C its recording's path, for pasting to an agent.
                    KeyCode::Char('c') => {
                        let title = t.name();
                        self.message = Some(copy(&t.markdown(&title), "transcript"));
                    }
                    KeyCode::Char('C') => {
                        let p = t.source.display().to_string();
                        self.message = Some(copy(&p, "recording's path"));
                    }
                    KeyCode::Char('t') => {
                        let (path, title) = (t.source.clone(), t.title.clone());
                        self.start(path, title);
                    }
                    KeyCode::Char('x') | KeyCode::Backspace | KeyCode::Delete => {
                        let path = t.source.clone();
                        if path.starts_with(memos::dir()) {
                            self.message = Some((
                                "a Voice Memos recording: delete it in Voice Memos, which keeps its own list".into(),
                                true,
                            ));
                        } else {
                            self.overlay = Some(Overlay::Delete { path, error: None });
                        }
                    }
                    KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
                    _ => {}
                }
            }
        }
    }

    /// Moves from the transcript of `from` to the next transcribed recording, newest first;
    /// `by` -1 is newer, 1 older. Past the newest, or from a file outside the list, -1 goes back
    /// to the list with `from` selected.
    fn step_doc(&mut self, from: &Path, by: isize) {
        let list: Vec<(PathBuf, String)> = self
            .shown(Source::Recordings)
            .into_iter()
            .filter(|m| m.transcribed)
            .map(|m| (m.path.clone(), m.title.clone()))
            .collect();
        let here = list.iter().position(|(p, _)| p == from);
        let next = match (here, by) {
            (Some(i), -1) => i.checked_sub(1),
            (Some(i), _) => Some(i + 1).filter(|j| *j < list.len()),
            (None, _) => None,
        };
        match next.and_then(|j| list.get(j)) {
            Some((path, title)) => match pipeline::attached(path) {
                Some(mut t) => {
                    t.title = Some(title.clone());
                    self.message = None;
                    self.screen = Screen::Doc { t, scroll: 0 };
                }
                None => self.message = Some((format!("could not read the transcript in {title}"), true)),
            },
            None if by < 0 => {
                self.screen = Screen::Input;
                self.input = Field::default();
                if here.is_some() {
                    self.source = Source::Recordings;
                    if let Some(i) = self.shown(Source::Recordings).iter().position(|m| m.path == from) {
                        self.sel[1] = i;
                    }
                }
            }
            None => self.message = Some(("no older transcripts".into(), false)),
        }
    }

    fn open_settings(&mut self) {
        self.overlay = Some(Overlay::Settings { sel: 0, editing: None, error: None });
    }

    fn overlay_key(&mut self, k: KeyEvent) {
        match self.overlay.as_mut() {
            Some(Overlay::Delete { path, error }) => match k.code {
                KeyCode::Enter | KeyCode::Char('y') => match paths::trash(path) {
                    Ok(()) => {
                        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                        self.overlay = None;
                        self.new_file();
                        self.message = Some((format!("moved {name} to the Trash"), false));
                    }
                    Err(e) => *error = Some(e.to_string()),
                },
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => self.overlay = None,
                _ => {}
            },
            Some(Overlay::Save { name, error }) => match k.code {
                KeyCode::Esc => self.overlay = None,
                KeyCode::Enter => {
                    let text = name.text.clone();
                    match self.save(&text) {
                        Ok(path) => {
                            self.message = Some((format!("saved {}", paths::tilde(&path)), false));
                            self.overlay = None;
                        }
                        Err(e) => {
                            if let Some(Overlay::Save { error, .. }) = &mut self.overlay {
                                *error = Some(e);
                            }
                        }
                    }
                }
                _ => {
                    if name.edit(&k) {
                        *error = None;
                    }
                }
            },
            Some(Overlay::Settings { sel, editing, error }) => match (editing.as_mut(), k.code) {
                (None, KeyCode::Esc | KeyCode::Char(',') | KeyCode::Char('q')) => self.overlay = None,
                (None, KeyCode::Up | KeyCode::Char('k')) => *sel = 0,
                (None, KeyCode::Down | KeyCode::Char('j')) => *sel = 1,
                (None, KeyCode::Enter) => {
                    let dir = if *sel == 0 { &self.cfg.save_dir } else { &self.cfg.recordings_dir };
                    *editing = Some(Field::prefilled(dir.display().to_string()));
                    *error = None;
                }
                (None, _) => {}
                (Some(_), KeyCode::Esc) => {
                    *editing = None;
                    *error = None;
                }
                (Some(f), KeyCode::Enter) => {
                    let dir = paths::resolve(&f.text);
                    // The recordings folder may not exist yet: it is made on first save.
                    let ok = dir.is_dir() || (*sel == 1 && dir.parent().is_some_and(Path::is_dir));
                    if ok {
                        if *sel == 0 {
                            self.cfg.save_dir = dir;
                        } else {
                            self.cfg.recordings_dir = dir;
                        }
                        *editing = None;
                        *error = match self.cfg.save() {
                            Ok(()) => None,
                            Err(e) => Some(format!("could not save settings: {e}")),
                        };
                        if *sel == 1 {
                            self.memos = memos::load(MEMO_LIMIT, &self.cfg.recordings_dir);
                            self.sel = [0, 0];
                        }
                    } else {
                        *error = Some(format!("no folder at {}", paths::tilde(&dir)));
                    }
                }
                (Some(f), _) => {
                    if f.edit(&k) {
                        *error = None;
                    }
                }
            },
            Some(Overlay::NewRecording { name, error }) => match k.code {
                KeyCode::Esc => self.overlay = None,
                // ←→ and Tab switch between mic only and mic plus computer audio.
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                    self.cfg.computer_audio = !self.cfg.computer_audio;
                    let _ = self.cfg.save();
                }
                KeyCode::Enter => {
                    let title = name.text.trim().to_string();
                    if title.is_empty() || title.contains('/') || title.starts_with('.') {
                        *error = Some("type a name".into());
                        return;
                    }
                    match Recording::start(&title, &self.cfg.recordings_dir, self.cfg.computer_audio) {
                        Ok(rec) => {
                            self.overlay = None;
                            self.message = None;
                            self.screen = Screen::Recording(rec);
                        }
                        Err(e) => *error = Some(e.to_string()),
                    }
                }
                _ => {
                    if name.edit(&k) {
                        *error = None;
                    }
                }
            },
            None => {}
        }
    }

    fn save(&self, name: &str) -> Result<PathBuf, String> {
        let Screen::Doc { t, .. } = &self.screen else { return Err("nothing to save".into()) };
        let name = name.trim();
        if name.is_empty() || name.contains('/') {
            return Err("type a file name".into());
        }
        let path = paths::save_target(&self.cfg.save_dir, name);
        if path.exists() {
            return Err(format!("{} already exists", paths::tilde(&path)));
        }
        let title = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        std::fs::write(&path, t.markdown(&title)).map_err(|e| format!("could not save: {e}"))?;
        Ok(path)
    }
}
