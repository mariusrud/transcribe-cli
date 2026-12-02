//! What is on screen and what each key does there.

use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::config::Config;
use crate::paths;
use crate::pipeline::{self, Job, Transcript};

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

pub enum Screen {
    Input,
    Working { job: Job, file: PathBuf },
    Doc { t: Transcript, scroll: usize },
}

pub enum Overlay {
    Save { name: Field, error: Option<String> },
    Settings { editing: Option<Field>, error: Option<String> },
}

pub struct App {
    pub cfg: Config,
    pub screen: Screen,
    pub overlay: Option<Overlay>,
    pub input: Field,
    /// The status-bar message, and whether it is an error.
    pub message: Option<(String, bool)>,
    pub quit: bool,
    /// Set by the renderer: the last scroll position and a page's height in the document.
    pub max_scroll: usize,
    pub page: usize,
}

impl App {
    pub fn new(cfg: Config) -> App {
        App {
            cfg,
            screen: Screen::Input,
            overlay: None,
            input: Field::default(),
            message: None,
            quit: false,
            max_scroll: 0,
            page: 10,
        }
    }

    pub fn start(&mut self, file: PathBuf) {
        if !file.is_file() {
            self.message = Some((format!("no file at {}", paths::tilde(&file)), true));
            return;
        }
        self.message = None;
        self.screen = Screen::Working { job: pipeline::start(file.clone(), self.cfg.clone()), file };
    }

    /// Picks up a finished job and learns its speed for the next estimate.
    pub fn tick(&mut self) {
        let Screen::Working { job, .. } = &self.screen else { return };
        let res = match job.result.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(r) => r,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("the job stopped unexpectedly")),
        };
        let p = job.progress.lock().unwrap().clone();
        match res {
            Ok(t) => {
                if let Some(took) = p.asr.took {
                    Config::learn(&mut self.cfg.asr_rtf, self.cfg.asr_overhead, p.duration, took.as_secs_f64());
                }
                if let Some(took) = p.diar.took {
                    Config::learn(&mut self.cfg.diar_rtf, self.cfg.diar_overhead, p.duration, took.as_secs_f64());
                }
                let _ = self.cfg.save();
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
            Some(Overlay::Save { name, .. }) => name.paste(s),
            Some(Overlay::Settings { editing: Some(f), .. }) => {
                let p = paths::resolve(s);
                f.paste(&if p.is_dir() { p.display().to_string() } else { s.to_string() });
            }
            Some(_) => {}
            None if matches!(self.screen, Screen::Input) => {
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
            self.quit = true;
            return;
        }
        if self.overlay.is_some() {
            return self.overlay_key(k);
        }
        match &mut self.screen {
            Screen::Input => match k.code {
                KeyCode::Esc => self.quit = true,
                KeyCode::Enter => self.start(paths::resolve(&self.input.text)),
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
            Screen::Doc { scroll, .. } => {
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
                    KeyCode::Char('n') => {
                        self.input = Field::default();
                        self.screen = Screen::Input;
                    }
                    KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
                    _ => {}
                }
            }
        }
    }

    fn open_settings(&mut self) {
        self.overlay = Some(Overlay::Settings { editing: None, error: None });
    }

    fn overlay_key(&mut self, k: KeyEvent) {
        match self.overlay.as_mut() {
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
            Some(Overlay::Settings { editing, error }) => match (editing.as_mut(), k.code) {
                (None, KeyCode::Esc | KeyCode::Char(',') | KeyCode::Char('q')) => self.overlay = None,
                (None, KeyCode::Enter) => {
                    *editing = Some(Field::prefilled(self.cfg.save_dir.display().to_string()));
                    *error = None;
                }
                (None, _) => {}
                (Some(_), KeyCode::Esc) => {
                    *editing = None;
                    *error = None;
                }
                (Some(f), KeyCode::Enter) => {
                    let dir = paths::resolve(&f.text);
                    if dir.is_dir() {
                        self.cfg.save_dir = dir;
                        *editing = None;
                        *error = match self.cfg.save() {
                            Ok(()) => None,
                            Err(e) => Some(format!("could not save settings: {e}")),
                        };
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
