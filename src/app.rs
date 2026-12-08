//! What is on screen and what each key does there. Keys go through the action table
//! (`actions::ACTIONS`); `App::live` says where each applies. The overlays, the text fields, the
//! status line and the key bar are tui-story's.

use std::path::{Path, PathBuf};
use std::sync::mpsc::TryRecvError;

use tui_story::Field;
use tui_story::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tui_story::dialog::{Answer, Confirm, Prompt, PromptKey};
use tui_story::help::Help;
use tui_story::keybar::KeyBar;
use tui_story::keys::{Exit, exit};
use tui_story::list::{List, Step};
use tui_story::menu::{Menu, MenuKey};
use tui_story::status::Status;

use crate::actions::{self, ACTIONS, Action};
use crate::config::{Config, home};
use crate::memos::{self, Listing, Memo, Origin};
use crate::paths;
use crate::pipeline::{self, Job, Transcript};
use crate::recorder::{self, Recording};

/// A field holding a suggestion, selected, so the first key typed replaces it and Enter keeps it.
pub fn prefilled(text: impl Into<String>) -> Field {
    let mut f = Field::new(text);
    // Shift-Cmd-←: select from the end back to the start.
    f.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT | KeyModifiers::SUPER));
    f
}

/// Where the start screen picks audio from, in tab order; Tab and 1 2 3 move between them.
#[derive(Clone, Copy, PartialEq, Debug)]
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
    Help(Help),
    Menu(Menu<Action>),
    /// Asks before moving the recording to the Trash.
    Delete {
        path: PathBuf,
        confirm: Confirm,
    },
    Save(Prompt),
    Rename {
        path: PathBuf,
        prompt: Prompt,
    },
    /// The two folders, one row each: 0 the transcripts folder, 1 the recordings folder.
    Settings {
        list: List,
        editing: Option<Field>,
    },
    NewRecording {
        name: Field,
    },
}

/// The recording a key acts on: the highlighted row of a list, or the open transcript's.
pub struct Item {
    pub path: PathBuf,
    pub title: String,
    pub voice_memos: bool,
    pub transcribed: bool,
}

pub struct App {
    pub cfg: Config,
    /// Where settings are saved (tests keep their own).
    pub config_path: PathBuf,
    /// The Voice Memos folder (tests point it at a scratch folder).
    pub memos_dir: PathBuf,
    /// The Trash `D` moves recordings into.
    pub trash: PathBuf,
    /// Puts text on the pasteboard.
    pub pasteboard: fn(&str) -> std::io::Result<()>,
    pub screen: Screen,
    pub overlay: Option<Overlay>,
    /// The File path tab's field.
    pub input: Field,
    pub source: Source,
    pub memos: Listing,
    /// The selected row on the Voice Memos and the Recordings tab.
    pub sel: [usize; 2],
    /// The app to grant Full Disk Access to, and its location, when it could be found.
    pub host: Option<(String, PathBuf)>,
    pub status: Status,
    pub keybar: KeyBar,
    pub quit: bool,
    /// Set by the renderer: the last scroll position in the document, and a page's height (of the
    /// document or the list on screen).
    pub max_scroll: usize,
    pub page: usize,
}

impl App {
    pub fn new(cfg: Config) -> App {
        // A recording nothing could save (the watchdog did not run either) is saved now.
        let mut status = Status::default();
        let mut saved = None;
        for p in recorder::pending() {
            match recorder::finish(&p.stream, &p.title, &cfg.recordings_dir) {
                Ok(path) => {
                    status.info(format!("saved unfinished recording {}", p.title));
                    saved = Some(path);
                }
                Err(e) => status.error(format!("could not save unfinished recording {}: {e}", p.title)),
            }
        }
        let mut app = App::with(cfg, Config::path(), memos::dir(), paths::trash_dir());
        app.host = memos::host_app();
        app.status = status;
        if let Some(path) = saved {
            app.reload(Some(&path));
        }
        app
    }

    /// The app over the given folders, with nothing recovered and no host app looked up.
    pub fn with(cfg: Config, config_path: PathBuf, memos_dir: PathBuf, trash: PathBuf) -> App {
        App {
            memos: memos::load_from(MEMO_LIMIT, &memos_dir, &cfg.recordings_dir),
            cfg,
            config_path,
            memos_dir,
            trash,
            pasteboard: tui_story::paths::to_pasteboard,
            screen: Screen::Input,
            overlay: None,
            input: Field::default().for_paths(&home()),
            source: Source::Recordings,
            sel: [0, 0],
            host: None,
            status: Status::default(),
            keybar: KeyBar::default(),
            quit: false,
            max_scroll: 0,
            page: 10,
        }
    }

    fn save_cfg(&self) -> anyhow::Result<()> {
        self.cfg.save_to(&self.config_path)
    }

    pub fn start(&mut self, file: PathBuf, title: Option<String>) {
        if !file.is_file() && pipeline::placeholder(&file).is_none() {
            self.status.error(format!("no file at {}", paths::tilde(&file)));
            return;
        }
        self.screen = Screen::Working { job: pipeline::start(file.clone(), self.cfg.clone()), file, title };
    }

    /// Back to the start screen, with the recordings list read afresh.
    fn new_file(&mut self) {
        self.reload(None);
        self.screen = Screen::Input;
    }

    /// Reads the lists again, selecting `select` on the Recordings tab when it is there.
    fn reload(&mut self, select: Option<&Path>) {
        self.memos = memos::load_from(MEMO_LIMIT, &self.memos_dir, &self.cfg.recordings_dir);
        self.sel = [0, 0];
        if let Some(p) = select {
            self.select(p);
        }
    }

    /// Highlights `p` in whichever list tab holds it, and shows that tab.
    fn select(&mut self, p: &Path) {
        for tab in [Source::Recordings, Source::Memos] {
            if let Some(i) = self.shown(tab).iter().position(|m| m.path == p) {
                self.source = tab;
                self.sel[(tab == Source::Recordings) as usize] = i;
                return;
            }
        }
    }

    /// The rows a list tab shows, newest first.
    pub fn shown(&self, tab: Source) -> Vec<&Memo> {
        self.memos.items.iter().filter(|m| Some(m.origin) == tab.origin()).collect()
    }

    /// The selected row of the list tab shown.
    pub fn selected(&self) -> usize {
        self.sel[(self.source == Source::Recordings) as usize]
    }

    fn selected_mut(&mut self) -> &mut usize {
        &mut self.sel[(self.source == Source::Recordings) as usize]
    }

    /// The recording keys act on here, if there is one.
    pub fn item(&self) -> Option<Item> {
        match &self.screen {
            Screen::Input => {
                let m = *self.shown(self.source).get(self.selected())?;
                Some(Item {
                    path: m.path.clone(),
                    title: m.title.clone(),
                    voice_memos: m.origin == Origin::VoiceMemos,
                    transcribed: m.transcribed,
                })
            }
            Screen::Doc { t, .. } => Some(Item {
                path: t.source.clone(),
                title: t.name(),
                voice_memos: t.source.starts_with(&self.memos_dir),
                transcribed: true,
            }),
            _ => None,
        }
    }

    /// Typing into the File path tab's field: letters type there, not act.
    pub fn typing_path(&self) -> bool {
        self.overlay.is_none() && matches!(self.screen, Screen::Input) && self.source == Source::Path
    }

    /// A text field has focus: the terminal shows the bar cursor.
    pub fn typing(&self) -> bool {
        match &self.overlay {
            Some(Overlay::Save(_) | Overlay::Rename { .. } | Overlay::NewRecording { .. }) => true,
            Some(Overlay::Settings { editing, .. }) => editing.is_some(),
            Some(_) => false,
            None => self.typing_path(),
        }
    }

    /// The path the File path tab's field holds.
    pub fn input_path(&self) -> PathBuf {
        self.input.paths().into_iter().next().unwrap_or_default()
    }

    /// Whether `a` applies where you are: help dims the rest, the key bar and the menu leave them out.
    pub fn live(&self, a: Action) -> bool {
        use Action::*;
        let item = self.item();
        match &self.screen {
            Screen::Input if self.source == Source::Path => {
                matches!(a, Next | Prev | Quit) || (a == Settings && self.input.is_empty())
            }
            Screen::Input => match a {
                Open | Menu | CopyPath | Again | Rename | Delete => item.is_some(),
                Copy => item.is_some_and(|i| i.transcribed),
                Back | Cancel | Save => false,
                _ => true,
            },
            Screen::Doc { .. } => !matches!(a, Open | TabRecordings | TabMemos | TabPath | Refresh),
            Screen::Working { .. } => matches!(a, Cancel | Quit | Help | KeyBar),
            Screen::Recording(_) => matches!(a, Cancel | Menu | Save | Quit | Help | KeyBar),
        }
    }

    /// `ts start`: records at once, mic only, under `title` or the next free `Recording-NNNN`.
    pub fn record_now(&mut self, title: Option<String>) {
        self.source = Source::Recordings;
        let title = title.unwrap_or_else(|| {
            let dirs = [self.cfg.recordings_dir.as_path(), &recorder::state_dir()];
            paths::next_numbered(&dirs, "Recording")
        });
        if title.contains('/') || title.starts_with('.') {
            self.status.error(format!("{title:?} cannot be a recording's name"));
            return;
        }
        match Recording::start(&title, &self.cfg.recordings_dir, false) {
            Ok(rec) => self.screen = Screen::Recording(rec),
            Err(e) => self.status.error(e.to_string()),
        }
    }

    fn new_recording(&mut self) {
        let dirs = [self.cfg.recordings_dir.as_path(), &recorder::state_dir()];
        let name = prefilled(paths::next_numbered(&dirs, "Recording"));
        self.overlay = Some(Overlay::NewRecording { name });
    }

    /// Stops the recording, saves it into the recordings folder and selects it in the list; with
    /// `transcribe`, goes straight on to transcribing it (and attaching the transcript).
    fn stop_recording(&mut self, transcribe: bool) {
        let Screen::Recording(rec) = std::mem::replace(&mut self.screen, Screen::Input) else { return };
        let title = rec.title.clone();
        match rec.stop(&self.cfg.recordings_dir) {
            Ok(path) => {
                self.reload(Some(&path));
                self.status.info(format!("saved {title} to {}", paths::tilde(&self.cfg.recordings_dir)));
                if transcribe {
                    self.start(path, Some(title));
                }
            }
            Err(e) => self.status.error(format!("{e}; it is kept and saved at the next start")),
        }
    }

    /// Quits from anywhere: a job is cancelled, a recording saved (never thrown away).
    fn quit_now(&mut self) {
        if let Screen::Working { job, .. } = &self.screen {
            job.cancel();
        }
        self.stop_recording(false);
        self.quit = true;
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
                self.status.error(err);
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
                let _ = self.save_cfg();
                // The app's own recordings carry their transcript; other files are left as they are.
                if t.source.starts_with(&self.cfg.recordings_dir) {
                    match pipeline::attach(&t) {
                        Ok(()) => {
                            if let Some(m) = self.memos.items.iter_mut().find(|m| m.path == t.source) {
                                m.transcribed = true;
                            }
                            self.status.info("transcript attached to the recording");
                        }
                        Err(e) => self.status.error(e.to_string()),
                    }
                }
                self.screen = Screen::Doc { t, scroll: 0 };
            }
            Err(e) => {
                let msg = e.to_string();
                if msg == "cancelled" {
                    self.status.info(msg);
                } else {
                    self.status.error(msg);
                }
                self.screen = Screen::Input;
            }
        }
    }

    pub fn paste(&mut self, s: &str) {
        match &mut self.overlay {
            Some(Overlay::Save(prompt) | Overlay::Rename { prompt, .. }) => {
                prompt.paste(s);
            }
            Some(Overlay::NewRecording { name }) => {
                name.paste(s);
            }
            Some(Overlay::Settings { editing: Some(f), .. }) => {
                f.paste(s);
            }
            Some(_) => {}
            None if matches!(self.screen, Screen::Input) => {
                self.source = Source::Path;
                // A dropped file takes the field's place.
                if paths::resolve(s).is_file() {
                    self.input.clear();
                }
                self.input.paste(s);
            }
            None => {}
        }
    }

    pub fn key(&mut self, k: KeyEvent) {
        self.status.key();
        if let Some(overlay) = self.overlay.take() {
            return self.overlay_key(overlay, k);
        }
        if self.typing_path() {
            return self.path_key(k);
        }
        if let Some(a) = actions::lookup(k, |a| self.live(a)) {
            self.act(a);
        }
    }

    /// The File path tab: the field takes the keys, except these.
    fn path_key(&mut self, k: KeyEvent) {
        match exit(ACTIONS, k, true) {
            Some(Exit::Quit) => return self.quit_now(),
            Some(Exit::Close) => return self.input.clear(),
            None => {}
        }
        let plain = !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        match k.code {
            KeyCode::Tab => self.source = Source::Path.step(1),
            KeyCode::BackTab => self.source = Source::Path.step(-1),
            KeyCode::Enter => self.start(self.input_path(), None),
            KeyCode::Char(',') if plain && self.input.is_empty() => self.open_settings(),
            _ => {
                self.input.key(k);
                if let Some(text) = self.input.take_copied() {
                    self.copy(&text, "selection");
                }
            }
        }
    }

    fn act(&mut self, a: Action) {
        use Action::*;
        match a {
            Help => {
                return self.overlay =
                    Some(Overlay::Help(tui_story::help::Help::with(ACTIONS, &actions::help_sections())));
            }
            KeyBar => return self.keybar.toggle(),
            Quit => return self.quit_now(),
            _ => {}
        }
        match &mut self.screen {
            Screen::Recording(_) => {
                if matches!(a, Cancel | Menu | Save) {
                    self.stop_recording(true);
                }
            }
            Screen::Working { job, .. } => {
                if a == Cancel {
                    job.cancel();
                }
            }
            Screen::Doc { t, scroll } => {
                let (max, page) = (self.max_scroll, self.page.max(1));
                match a {
                    Up => *scroll = scroll.saturating_sub(1),
                    Down => *scroll = (*scroll + 1).min(max),
                    HalfUp => *scroll = scroll.saturating_sub(page / 2),
                    HalfDown => *scroll = (*scroll + page / 2).min(max),
                    PageUp => *scroll = scroll.saturating_sub(page),
                    PageDown => *scroll = (*scroll + page).min(max),
                    Top => *scroll = 0,
                    Bottom => *scroll = max,
                    Back | Cancel => {
                        let from = t.source.clone();
                        self.back_to_list(&from);
                    }
                    Next | Prev => {
                        let from = t.source.clone();
                        self.step_doc(&from, if a == Next { 1 } else { -1 });
                    }
                    Save => {
                        let name = prefilled(paths::next_name(&self.cfg.save_dir));
                        let title = format!("Save into {}", paths::tilde(&self.cfg.save_dir));
                        self.overlay = Some(Overlay::Save(Prompt { title, field: name }));
                    }
                    _ => self.on_item(a),
                }
            }
            Screen::Input => {
                let n = self.shown(self.source).len();
                let last = n.saturating_sub(1);
                let page = self.page.max(1);
                let sel = self.selected_mut();
                match a {
                    Up => *sel = sel.saturating_sub(1),
                    Down => *sel = (*sel + 1).min(last),
                    HalfUp => *sel = sel.saturating_sub(page / 2),
                    HalfDown => *sel = (*sel + page / 2).min(last),
                    PageUp => *sel = sel.saturating_sub(page),
                    PageDown => *sel = (*sel + page).min(last),
                    Top => *sel = 0,
                    Bottom => *sel = last,
                    Next => self.source = self.source.step(1),
                    Prev => self.source = self.source.step(-1),
                    TabRecordings => self.source = Source::Recordings,
                    TabMemos => self.source = Source::Memos,
                    TabPath => self.source = Source::Path,
                    Refresh => self.reload(None),
                    Open => self.open_item(),
                    _ => self.on_item(a),
                }
            }
        }
    }

    /// The keys that act on a recording, the same on the list and on its transcript.
    fn on_item(&mut self, a: Action) {
        use Action::*;
        match a {
            New => return self.new_recording(),
            Settings => return self.open_settings(),
            _ => {}
        }
        let Some(item) = self.item() else { return };
        match a {
            Menu => self.open_menu(&item),
            Open => self.open_item(),
            Again => self.start(item.path, Some(item.title)),
            Copy => {
                let text = match &self.screen {
                    Screen::Doc { t, .. } => Some(t.markdown(&t.name())),
                    _ => pipeline::attached(&item.path).map(|t| t.markdown(&item.title)),
                };
                match text {
                    Some(text) => self.copy(&text, "transcript"),
                    None => self.status.error(format!("could not read the transcript in {}", item.title)),
                }
            }
            CopyPath => self.copy(&item.path.display().to_string(), "recording's path"),
            Rename if item.voice_memos => {
                self.status.error("a Voice Memos recording: rename it in Voice Memos, which keeps its own list")
            }
            Rename if !item.path.starts_with(&self.cfg.recordings_dir) => {
                self.status.error("only recordings in the recordings folder are renamed here")
            }
            Rename => {
                let prompt = Prompt { title: "Rename the recording".into(), field: prefilled(item.title) };
                self.overlay = Some(Overlay::Rename { path: item.path, prompt });
            }
            Delete if item.voice_memos => {
                self.status.error("a Voice Memos recording: delete it in Voice Memos, which keeps its own list")
            }
            Delete => {
                let name = item.path.file_name().unwrap_or_default().to_string_lossy().to_string();
                let from = item.path.parent().map(paths::tilde).unwrap_or_default();
                let confirm = Confirm::destructive(
                    "Delete recording",
                    format!("Move {name} to the Trash, from {from}?"),
                    "Move to Trash",
                );
                self.overlay = Some(Overlay::Delete { path: item.path, confirm });
            }
            _ => {}
        }
    }

    /// The Enter menu on a recording (ticket 06, answer 7); rows that don't apply are left out.
    fn open_menu(&mut self, item: &Item) {
        use Action::*;
        let on_list = matches!(self.screen, Screen::Input);
        let mut rows = vec![];
        if on_list {
            rows.push(Some(Open));
        }
        rows.push(Some(Again));
        if item.transcribed {
            rows.push(Some(Copy));
        }
        rows.push(Some(CopyPath));
        if !on_list {
            rows.push(Some(Save));
        }
        if !item.voice_memos {
            if item.path.starts_with(&self.cfg.recordings_dir) {
                rows.push(Some(Rename));
            }
            rows.push(Some(Delete));
        }
        rows.extend([None, Some(New)]);
        self.overlay = Some(Overlay::Menu(tui_story::menu::Menu::new(item.title.clone(), rows)));
    }

    /// Opens the highlighted recording: its attached transcript at once, else transcribes it.
    fn open_item(&mut self) {
        let Some(item) = self.item() else { return };
        match item.transcribed.then(|| pipeline::attached(&item.path)).flatten() {
            Some(mut t) => {
                t.title = Some(item.title);
                self.screen = Screen::Doc { t, scroll: 0 };
            }
            None => self.start(item.path, Some(item.title)),
        }
    }

    /// Cmd-C or Cmd-X in a field: what it copied goes on the pasteboard.
    fn copy_from(&mut self, field: &mut Field) {
        if let Some(text) = field.take_copied() {
            self.copy(&text, "selection");
        }
    }

    fn copy(&mut self, text: &str, what: &str) {
        match (self.pasteboard)(text) {
            Ok(()) => self.status.info(format!("copied the {what}")),
            Err(_) => self.status.error(format!("could not copy the {what}")),
        }
    }

    /// From a transcript back to the list, with its recording highlighted.
    fn back_to_list(&mut self, from: &Path) {
        self.screen = Screen::Input;
        if self.source == Source::Path {
            self.source = Source::Recordings;
        }
        self.select(from);
    }

    /// Moves from the transcript of `from` to the next transcribed recording on the Recordings
    /// tab, newest first: `by` 1 is older (Tab), -1 newer (Shift-Tab).
    fn step_doc(&mut self, from: &Path, by: isize) {
        let list: Vec<(PathBuf, String)> = self
            .shown(Source::Recordings)
            .into_iter()
            .filter(|m| m.transcribed)
            .map(|m| (m.path.clone(), m.title.clone()))
            .collect();
        let next = list.iter().position(|(p, _)| p == from).and_then(|i| i.checked_add_signed(by));
        match next.and_then(|j| list.get(j)) {
            Some((path, title)) => match pipeline::attached(path) {
                Some(mut t) => {
                    t.title = Some(title.clone());
                    self.screen = Screen::Doc { t, scroll: 0 };
                }
                None => self.status.error(format!("could not read the transcript in {title}")),
            },
            None if by < 0 => self.status.info("no newer transcripts"),
            None => self.status.info("no older transcripts"),
        }
    }

    fn open_settings(&mut self) {
        self.overlay = Some(Overlay::Settings { list: List::new(2), editing: None });
    }

    /// A key while an overlay is open; `overlay` was taken out, and goes back unless it closes.
    fn overlay_key(&mut self, overlay: Overlay, k: KeyEvent) {
        let keep = match overlay {
            Overlay::Help(mut help) => match help.key(ACTIONS, k) {
                Some(Exit::Quit) => return self.quit_now(),
                Some(Exit::Close) => None,
                None => Some(Overlay::Help(help)),
            },
            Overlay::Menu(mut menu) => match menu.key(ACTIONS, k, |a| self.live(a)) {
                MenuKey::Stay => Some(Overlay::Menu(menu)),
                MenuKey::Close => None,
                MenuKey::Quit => return self.quit_now(),
                MenuKey::Chose(a) => return self.act(a),
            },
            Overlay::Delete { path, mut confirm } => match confirm.key(ACTIONS, k) {
                Answer::Stay => Some(Overlay::Delete { path, confirm }),
                Answer::No => None,
                Answer::Quit => return self.quit_now(),
                Answer::Yes => {
                    match paths::trash(&path, &self.trash) {
                        Ok(()) => {
                            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                            self.new_file();
                            self.status.info(format!("moved {name} to the Trash"));
                        }
                        Err(e) => self.status.error(e.to_string()),
                    }
                    None
                }
            },
            Overlay::Save(mut prompt) => match prompt.key(ACTIONS, k) {
                PromptKey::Stay => {
                    self.copy_from(&mut prompt.field);
                    Some(Overlay::Save(prompt))
                }
                PromptKey::Cancel => None,
                PromptKey::Quit => return self.quit_now(),
                PromptKey::Submit => match self.save(prompt.field.as_str()) {
                    Ok(path) => {
                        self.status.info(format!("saved {}", paths::tilde(&path)));
                        None
                    }
                    Err(e) => {
                        self.status.error(e);
                        Some(Overlay::Save(prompt))
                    }
                },
            },
            Overlay::Rename { path, mut prompt } => match prompt.key(ACTIONS, k) {
                PromptKey::Stay => {
                    self.copy_from(&mut prompt.field);
                    Some(Overlay::Rename { path, prompt })
                }
                PromptKey::Cancel => None,
                PromptKey::Quit => return self.quit_now(),
                PromptKey::Submit => match paths::rename_recording(&path, prompt.field.as_str()) {
                    Ok(new) => {
                        self.renamed(&path, &new);
                        None
                    }
                    Err(e) => {
                        self.status.error(e);
                        Some(Overlay::Rename { path, prompt })
                    }
                },
            },
            Overlay::Settings { list, editing } => return self.settings_key(list, editing, k),
            Overlay::NewRecording { name } => return self.new_recording_key(name, k),
        };
        self.overlay = keep;
    }

    /// A recording was renamed from `old` to `new`: the list and an open transcript follow it.
    fn renamed(&mut self, old: &Path, new: &Path) {
        let title = new.file_stem().unwrap_or_default().to_string_lossy().to_string();
        if let Screen::Doc { t, .. } = &mut self.screen
            && t.source == old
        {
            t.source = new.to_path_buf();
            t.title = Some(title.clone());
        }
        self.reload(Some(new));
        self.status.info(format!("renamed to {title}"));
    }

    fn settings_key(&mut self, mut list: List, editing: Option<Field>, k: KeyEvent) {
        let sel = list.selected().unwrap_or(0);
        let Some(mut f) = editing else {
            match list.key(ACTIONS, k, |a| a == Action::Settings) {
                Step::Quit => return self.quit_now(),
                Step::Close | Step::Other(_) => {}
                Step::Pick(i) => {
                    let dir = if i == 0 { &self.cfg.save_dir } else { &self.cfg.recordings_dir };
                    let field = prefilled(dir.display().to_string()).for_paths(&home());
                    self.overlay = Some(Overlay::Settings { list, editing: Some(field) });
                }
                Step::Moved | Step::Nothing => self.overlay = Some(Overlay::Settings { list, editing: None }),
            }
            return;
        };
        match exit(ACTIONS, k, true) {
            Some(Exit::Quit) => return self.quit_now(),
            Some(Exit::Close) => return self.overlay = Some(Overlay::Settings { list, editing: None }),
            None => {}
        }
        if k.code != KeyCode::Enter {
            f.key(k);
            self.copy_from(&mut f);
            return self.overlay = Some(Overlay::Settings { list, editing: Some(f) });
        }
        let dir = f.paths().into_iter().next().unwrap_or_default();
        // The recordings folder may not exist yet: it is made on first save.
        if !(dir.is_dir() || (sel == 1 && dir.parent().is_some_and(Path::is_dir))) {
            self.status.error(format!("no folder at {}", paths::tilde(&dir)));
            return self.overlay = Some(Overlay::Settings { list, editing: Some(f) });
        }
        if sel == 0 {
            self.cfg.save_dir = dir;
        } else {
            self.cfg.recordings_dir = dir;
        }
        if let Err(e) = self.save_cfg() {
            self.status.error(format!("could not save settings: {e}"));
        }
        if sel == 1 {
            self.reload(None);
        }
        self.overlay = Some(Overlay::Settings { list, editing: None });
    }

    fn new_recording_key(&mut self, mut name: Field, k: KeyEvent) {
        match exit(ACTIONS, k, true) {
            Some(Exit::Quit) => return self.quit_now(),
            Some(Exit::Close) => return,
            None => {}
        }
        match k.code {
            // Tab switches between mic only and mic plus computer audio.
            KeyCode::Tab | KeyCode::BackTab => {
                self.cfg.computer_audio = !self.cfg.computer_audio;
                let _ = self.save_cfg();
            }
            KeyCode::Enter => {
                let title = name.as_str().trim().to_string();
                if title.is_empty() || title.contains('/') || title.starts_with('.') {
                    self.status.error("type a name");
                } else {
                    match Recording::start(&title, &self.cfg.recordings_dir, self.cfg.computer_audio) {
                        Ok(rec) => return self.screen = Screen::Recording(rec),
                        Err(e) => self.status.error(e.to_string()),
                    }
                }
            }
            _ => {
                name.key(k);
                self.copy_from(&mut name);
            }
        }
        self.overlay = Some(Overlay::NewRecording { name });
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

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
