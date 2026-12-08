//! The app driven by keys, through tui-story's harness: the author's key decisions (tui-story ticket
//! 06), the dialogs and the fields. Each test runs over its own scratch folders: recordings, Voice
//! Memos, the Trash, the save folder and the settings file, and a fake pasteboard.

use std::cell::RefCell;
use std::path::PathBuf;

use tui_story::ratatui::Frame;
use tui_story::testing::{Color, Driven, Harness, KeyCode, Scratch, alt, ch, cmd, ctrl, key, shift, typed};

use super::*;
use crate::pipeline::Turn;

thread_local! {
    static COPIED: RefCell<Vec<String>> = const { RefCell::new(vec![]) };
}

fn fake_pasteboard(text: &str) -> std::io::Result<()> {
    COPIED.with(|c| c.borrow_mut().push(text.to_string()));
    Ok(())
}

fn copied() -> Vec<String> {
    COPIED.with(|c| c.borrow().clone())
}

impl Driven for App {
    fn key(&mut self, k: KeyEvent) {
        App::key(self, k);
    }
    fn paste(&mut self, text: &str) {
        App::paste(self, text);
    }
    fn poll(&mut self) {
        self.tick();
    }
    fn draw(&mut self, f: &mut Frame) {
        crate::ui::draw(f, self);
    }
}

struct Fixture {
    _scratch: Scratch,
    root: PathBuf,
    h: Harness<App>,
}

impl Fixture {
    fn rec(&self, name: &str) -> PathBuf {
        self.root.join("Recordings").join(name)
    }
    fn screen(&mut self) -> String {
        self.h.screen().text()
    }
    /// The background of the cell where `needle` first shows.
    fn screen_bg(&mut self, needle: &str) -> Option<Color> {
        self.h.screen().bg_of(needle)
    }
    fn status(&self) -> String {
        self.h.app.status.text().unwrap_or_default().to_string()
    }
    /// The transcript of Recording-0001 open, as Enter on a transcribed recording leaves it.
    fn open_doc(&mut self) {
        let t = Transcript {
            source: self.rec("Recording-0001.m4a"),
            title: Some("Recording-0001".into()),
            duration: 65.0,
            speakers: 2,
            you: None,
            turns: vec![
                Turn { speaker: 1, start: 0.0, text: "Hello there".into() },
                Turn { speaker: 2, start: 3.0, text: "General greeting".into() },
            ],
        };
        self.h.app.screen = Screen::Doc { t, scroll: 0 };
    }
}

/// Two recordings in the folder (0002 the newer), one Voice Memo, empty Trash and save folders.
fn fixture() -> Fixture {
    let scratch = Scratch::new("app");
    let root = scratch.root().to_path_buf();
    for d in ["Recordings", "Memos", "Trash", "Saved"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let day = std::time::Duration::from_secs(86_400);
    for (name, age) in [("Recording-0001.m4a", 2), ("Recording-0002.m4a", 1)] {
        let p = root.join("Recordings").join(name);
        std::fs::write(&p, name).unwrap();
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(std::time::SystemTime::now() - day * age).unwrap();
    }
    std::fs::write(root.join("Memos/Walk.m4a"), "memo").unwrap();
    let cfg = Config { save_dir: root.join("Saved"), recordings_dir: root.join("Recordings"), ..Config::default() };
    let mut app = App::with(cfg, root.join("config.toml"), root.join("Memos"), root.join("Trash"));
    app.pasteboard = fake_pasteboard;
    Fixture { _scratch: scratch, root, h: Harness::new(app) }
}

#[test]
fn the_list_opens_on_recordings_newest_first() {
    let mut fx = fixture();
    let s = fx.screen();
    assert!(s.contains("1 Recordings") && s.contains("2 Voice Memos") && s.contains("3 File path"), "{s}");
    let (a, b) = (s.find("Recording-0002").unwrap(), s.find("Recording-0001").unwrap());
    assert!(a < b);
    assert_eq!(fx.h.app.item().unwrap().title, "Recording-0002");
}

#[test]
fn tab_and_digits_switch_tabs_and_h_does_nothing_on_the_list() {
    let mut fx = fixture();
    fx.h.keys([key(KeyCode::Tab)]);
    assert_eq!(fx.h.app.source, Source::Memos);
    fx.h.keys([shift(KeyCode::BackTab)]);
    assert_eq!(fx.h.app.source, Source::Recordings);
    fx.h.keys([ch('3')]);
    assert_eq!(fx.h.app.source, Source::Path);
    fx.h.keys([key(KeyCode::Tab)]);
    assert_eq!(fx.h.app.source, Source::Recordings);
    fx.h.keys([ch('2')]);
    assert!(fx.screen().contains("Walk"));
    fx.h.keys([ch('1'), ch('h'), key(KeyCode::Left), key(KeyCode::Esc)]);
    assert!(matches!(fx.h.app.screen, Screen::Input) && fx.h.app.source == Source::Recordings);
    assert!(!fx.h.app.quit, "esc at the top does nothing");
}

#[test]
fn moves_on_the_list() {
    let mut fx = fixture();
    fx.h.keys([ch('j')]);
    assert_eq!(fx.h.app.item().unwrap().title, "Recording-0001");
    fx.h.keys([ch('g')]);
    assert_eq!(fx.h.app.selected(), 0);
    fx.h.keys([key(KeyCode::End)]);
    assert_eq!(fx.h.app.selected(), 1);
    fx.h.keys([key(KeyCode::Home), ctrl('d')]);
    assert_eq!(fx.h.app.selected(), 1);
}

#[test]
fn q_quits_and_ctrl_c_quits() {
    let mut fx = fixture();
    fx.h.keys([ch('q')]);
    assert!(fx.h.app.quit);
    let mut fx = fixture();
    fx.h.keys([ctrl('c')]);
    assert!(fx.h.app.quit);
}

#[test]
fn on_the_file_path_tab_letters_type_esc_clears_and_ctrl_q_quits() {
    let mut fx = fixture();
    fx.h.keys([ch('3')]).keys(typed("q/a b?"));
    assert_eq!(fx.h.app.input.as_str(), "q/a b?");
    assert!(!fx.h.app.quit);
    // ←→ move the field's caret, Option by word.
    fx.h.keys([alt(KeyCode::Left)]);
    assert_eq!(fx.h.app.input.cursor(), 4);
    fx.h.keys([key(KeyCode::Left)]);
    assert_eq!(fx.h.app.input.cursor(), 3);
    assert_eq!(fx.h.app.source, Source::Path);
    fx.h.keys([key(KeyCode::Esc)]);
    assert!(fx.h.app.input.is_empty());
    fx.h.keys([ctrl('q')]);
    assert!(fx.h.app.quit);
}

#[test]
fn a_dropped_file_fills_the_path_field_without_submitting() {
    let mut fx = fixture();
    let f = fx.root.join("W Main St.m4a");
    std::fs::write(&f, "audio").unwrap();
    // As Terminal drops it: escaped, with a trailing newline.
    fx.h.paste(&format!("{}\n", f.display().to_string().replace(' ', "\\ ")));
    assert_eq!(fx.h.app.source, Source::Path);
    assert!(matches!(fx.h.app.screen, Screen::Input), "a paste never submits");
    assert_eq!(fx.h.app.input_path(), f);
    let s = fx.screen();
    assert!(s.contains("W Main St.m4a") && s.contains("✓"), "{s}");
}

#[test]
fn enter_opens_the_menu_with_the_recordings_actions() {
    let mut fx = fixture();
    fx.h.keys([key(KeyCode::Enter)]);
    let s = fx.screen();
    for row in [
        "Open",
        "Transcribe again",
        "Copy the recording's path",
        "Rename the recording",
        "Move the recording to the Trash",
        "New recording",
    ] {
        assert!(s.contains(row), "{row} missing:\n{s}");
    }
    assert!(!s.contains("Copy the transcript"), "not transcribed: no transcript to copy");
    // A row's own key chooses it inside the menu.
    fx.h.keys([ch('C')]);
    assert!(fx.h.app.overlay.is_none());
    assert_eq!(copied().last().unwrap(), &fx.rec("Recording-0002.m4a").display().to_string());
    fx.h.keys([key(KeyCode::Enter), key(KeyCode::Esc)]);
    assert!(fx.h.app.overlay.is_none());
}

#[test]
fn r_renames_the_recording_in_its_folder() {
    let mut fx = fixture();
    fx.h.keys([ch('j'), ch('r')]);
    let Some(Overlay::Rename { prompt, .. }) = &fx.h.app.overlay else { panic!("no rename prompt") };
    // The old name is offered, selected: typing replaces it.
    assert_eq!(prompt.field.selected(), "Recording-0001");
    // A pasted name with a line end doesn't submit.
    fx.h.paste("Stand\n").keys(typed("up"));
    assert!(fx.h.app.overlay.is_some());
    fx.h.keys([key(KeyCode::Enter)]);
    assert!(fx.h.app.overlay.is_none());
    assert!(fx.rec("Standup.m4a").is_file() && !fx.rec("Recording-0001.m4a").exists());
    assert_eq!(fx.h.app.item().unwrap().title, "Standup");
    assert_eq!(fx.status(), "renamed to Standup");
}

#[test]
fn a_taken_name_keeps_the_rename_prompt_open() {
    let mut fx = fixture();
    fx.h.keys([ch('r')]).keys(typed("Recording-0001")).keys([key(KeyCode::Enter)]);
    assert!(matches!(fx.h.app.overlay, Some(Overlay::Rename { .. })));
    assert!(fx.status().contains("already exists"), "{}", fx.status());
    fx.h.keys([key(KeyCode::Esc)]);
    assert!(fx.h.app.overlay.is_none() && fx.rec("Recording-0002.m4a").is_file());
}

#[test]
fn d_asks_before_the_trash_and_enter_defaults_to_cancel() {
    let mut fx = fixture();
    fx.h.keys([ch('D')]);
    assert!(fx.screen().contains("Move to Trash"));
    fx.h.keys([key(KeyCode::Enter)]);
    assert!(fx.rec("Recording-0002.m4a").is_file(), "Enter is Cancel");
    fx.h.keys([ch('D'), key(KeyCode::Right), key(KeyCode::Enter)]);
    assert!(!fx.rec("Recording-0002.m4a").exists());
    assert!(fx.root.join("Trash/Recording-0002.m4a").is_file());
    assert_eq!(fx.status(), "moved Recording-0002.m4a to the Trash");
    assert_eq!(fx.h.app.shown(Source::Recordings).len(), 1);
}

#[test]
fn old_delete_keys_do_nothing() {
    let mut fx = fixture();
    fx.h.keys([ch('x'), key(KeyCode::Backspace), key(KeyCode::Delete)]);
    assert!(fx.h.app.overlay.is_none());
    fx.open_doc();
    fx.h.keys([ch('x'), key(KeyCode::Backspace), key(KeyCode::Delete), ch('t')]);
    assert!(fx.h.app.overlay.is_none() && matches!(fx.h.app.screen, Screen::Doc { .. }));
}

#[test]
fn voice_memos_are_left_to_voice_memos() {
    let mut fx = fixture();
    fx.h.keys([ch('2'), ch('D')]);
    assert!(fx.h.app.overlay.is_none());
    assert!(fx.status().starts_with("a Voice Memos recording: delete it in Voice Memos"));
    fx.h.keys([ch('r')]);
    assert!(fx.h.app.overlay.is_none() && fx.status().contains("rename it in Voice Memos"));
    fx.h.keys([key(KeyCode::Enter)]);
    let s = fx.screen();
    assert!(!s.contains("Rename the recording") && !s.contains("Trash"), "{s}");
}

#[test]
fn n_offers_the_next_recording_name_and_tab_picks_what_to_record() {
    let mut fx = fixture();
    fx.h.keys([ch('n')]);
    let Some(Overlay::NewRecording { name }) = &fx.h.app.overlay else { panic!("no new-recording box") };
    assert_eq!(name.selected(), "Recording-0003");
    let before = fx.h.app.cfg.computer_audio;
    fx.h.keys([key(KeyCode::Tab)]);
    assert_eq!(fx.h.app.cfg.computer_audio, !before);
    let saved = std::fs::read_to_string(fx.root.join("config.toml")).unwrap();
    assert!(saved.contains(&format!("computer_audio = {}", !before)));
    // ← → move the caret now; they no longer switch what to record.
    fx.h.keys([key(KeyCode::Right), key(KeyCode::Left)]);
    assert_eq!(fx.h.app.cfg.computer_audio, !before);
    // Emptied, Enter refuses (and never starts a recording).
    fx.h.keys([key(KeyCode::End), ctrl('u')]);
    let Some(Overlay::NewRecording { name }) = &fx.h.app.overlay else { panic!("closed") };
    assert!(name.is_empty());
    fx.h.keys([key(KeyCode::Enter)]);
    assert_eq!(fx.status(), "type a name");
    fx.h.keys([key(KeyCode::Esc)]);
    assert!(fx.h.app.overlay.is_none());
}

#[test]
fn n_on_a_transcript_starts_a_new_recording() {
    let mut fx = fixture();
    fx.open_doc();
    fx.h.keys([ch('n')]);
    assert!(matches!(fx.h.app.overlay, Some(Overlay::NewRecording { .. })));
}

#[test]
fn h_and_esc_go_back_from_a_transcript_with_its_recording_selected() {
    for back in [ch('h'), key(KeyCode::Left), key(KeyCode::Esc)] {
        let mut fx = fixture();
        fx.open_doc();
        assert!(fx.screen().contains("General greeting"));
        fx.h.keys([ch('l'), key(KeyCode::Right)]);
        assert!(matches!(fx.h.app.screen, Screen::Doc { .. }), "l and → do nothing on a transcript");
        fx.h.keys([back]);
        assert!(matches!(fx.h.app.screen, Screen::Input));
        assert_eq!(fx.h.app.item().unwrap().title, "Recording-0001");
    }
}

#[test]
fn tab_steps_transcripts_and_says_when_there_are_no_more() {
    let mut fx = fixture();
    fx.open_doc();
    fx.h.keys([key(KeyCode::Tab)]);
    assert_eq!(fx.status(), "no older transcripts");
    fx.h.keys([shift(KeyCode::BackTab)]);
    assert_eq!(fx.status(), "no newer transcripts");
    assert!(matches!(fx.h.app.screen, Screen::Doc { .. }));
}

#[test]
fn c_and_shift_c_copy_the_transcript_and_its_path() {
    let mut fx = fixture();
    fx.open_doc();
    fx.h.keys([ch('c')]);
    let text = copied().last().unwrap().clone();
    assert!(text.starts_with("# Recording-0001") && text.contains("General greeting"), "{text}");
    assert_eq!(fx.status(), "copied the transcript");
    fx.h.keys([ch('C')]);
    assert_eq!(copied().last().unwrap(), &fx.rec("Recording-0001.m4a").display().to_string());
}

#[test]
fn s_saves_the_transcript_under_the_next_free_name() {
    let mut fx = fixture();
    fx.open_doc();
    fx.h.keys([ch('s')]);
    let Some(Overlay::Save(p)) = &fx.h.app.overlay else { panic!("no save prompt") };
    assert_eq!(p.field.selected(), "Transcript-0001");
    fx.h.keys([key(KeyCode::Enter)]);
    let saved = std::fs::read_to_string(fx.root.join("Saved/Transcript-0001.md")).unwrap();
    assert!(saved.starts_with("# Transcript-0001"));
    // The name is taken now: the prompt stays, saying so.
    fx.h.keys([ch('s')]).keys([ctrl('u')]).keys(typed("Transcript-0001")).keys([key(KeyCode::Enter)]);
    assert!(fx.h.app.overlay.is_some() && fx.status().contains("already exists"));
}

#[test]
fn renaming_from_a_transcript_follows_it() {
    let mut fx = fixture();
    fx.open_doc();
    fx.h.keys([ch('r')]).keys(typed("Kickoff")).keys([key(KeyCode::Enter)]);
    let Screen::Doc { t, .. } = &fx.h.app.screen else { panic!("left the transcript") };
    assert_eq!(t.source, fx.rec("Kickoff.m4a"));
    assert_eq!(t.name(), "Kickoff");
}

#[test]
fn paging_keys_scroll_a_transcript_and_space_no_longer_does() {
    let mut fx = fixture();
    let t = Transcript {
        source: fx.rec("Recording-0001.m4a"),
        title: None,
        duration: 600.0,
        speakers: 1,
        you: None,
        turns: (0..60).map(|i| Turn { speaker: 1, start: i as f64, text: format!("line {i}") }).collect(),
    };
    fx.h.app.screen = Screen::Doc { t, scroll: 0 };
    fx.screen();
    let scroll = |fx: &Fixture| match &fx.h.app.screen {
        Screen::Doc { scroll, .. } => *scroll,
        _ => usize::MAX,
    };
    fx.h.keys([ch(' '), ch('f'), ch('b')]);
    assert_eq!(scroll(&fx), 0);
    fx.h.keys([key(KeyCode::PageDown)]);
    let page = scroll(&fx);
    assert!(page > 10, "{page}");
    fx.h.keys([ctrl('u')]);
    assert_eq!(scroll(&fx), page - page / 2);
    fx.h.keys([ch('G')]);
    assert_eq!(scroll(&fx), fx.h.app.max_scroll);
    fx.h.keys([ch('g')]);
    assert_eq!(scroll(&fx), 0);
}

#[test]
fn shift_n_transcribes_again_and_esc_cancels() {
    let mut fx = fixture();
    fx.h.keys_now([ch('N')]);
    assert!(matches!(fx.h.app.screen, Screen::Working { .. }));
    fx.h.keys_now([key(KeyCode::Esc)]);
    fx.h.until("the job to end", |a| matches!(a.screen, Screen::Input));
}

#[test]
fn settings_edit_a_folder_from_a_pasted_path() {
    let mut fx = fixture();
    fx.h.keys([ch(','), key(KeyCode::Enter)]);
    assert!(fx.h.app.typing());
    let to = fx.root.join("Elsewhere folder");
    std::fs::create_dir(&to).unwrap();
    fx.h.keys([ctrl('u')]).paste(&format!("'{}'", to.display())).keys([key(KeyCode::Enter)]);
    assert_eq!(fx.h.app.cfg.save_dir, to);
    assert!(std::fs::read_to_string(fx.root.join("config.toml")).unwrap().contains("Elsewhere folder"));
    fx.h.keys([key(KeyCode::Esc)]);
    assert!(fx.h.app.overlay.is_none());
}

#[test]
fn help_lists_every_key_and_the_key_bar_hides() {
    let mut fx = fixture();
    assert!(fx.screen().contains("? keys"));
    fx.h.keys([ch('?')]);
    let s = fx.h.screen_sized(120, 60).text();
    assert!(
        s.contains("Rename the recording") && s.contains("Transcribe again") && s.contains("While recording"),
        "{s}"
    );
    fx.h.keys([ch('?')]);
    assert!(fx.h.app.overlay.is_none());
    fx.h.keys([ch('b')]);
    assert!(!fx.screen().contains("? keys"));
}

#[test]
fn cmd_c_copies_a_fields_selection_and_the_selection_shows() {
    let mut fx = fixture();
    fx.h.keys([ch('n')]);
    assert_eq!(fx.screen_bg("Recording-0003"), Some(Color::DarkGray), "the offered name shows selected");
    fx.h.keys([cmd(KeyCode::Char('c'))]);
    assert_eq!(copied().last().unwrap(), "Recording-0003");
    let Some(Overlay::NewRecording { name }) = &fx.h.app.overlay else { panic!("closed") };
    assert_eq!(name.as_str(), "Recording-0003", "copying leaves the field as it was");
}

#[test]
fn cmd_x_cuts_from_the_path_field_onto_the_pasteboard() {
    let mut fx = fixture();
    fx.h.keys([ch('3')]).keys(typed("talk.m4a")).keys([cmd(KeyCode::Char('a')), cmd(KeyCode::Char('x'))]);
    assert_eq!(copied().last().unwrap(), "talk.m4a");
    assert!(fx.h.app.input.is_empty());
}

#[test]
fn cmd_c_copies_from_the_rename_prompt_and_a_folder_being_edited() {
    let mut fx = fixture();
    fx.h.keys([ch('r'), cmd(KeyCode::Char('c'))]);
    assert_eq!(copied().last().unwrap(), "Recording-0002");
    assert!(matches!(fx.h.app.overlay, Some(Overlay::Rename { .. })), "still renaming");
    fx.h.keys([key(KeyCode::Esc), ch(','), key(KeyCode::Enter), cmd(KeyCode::Char('c'))]);
    assert_eq!(copied().last().unwrap(), &fx.root.join("Saved").display().to_string());
    assert!(fx.h.app.typing(), "still editing");
}
