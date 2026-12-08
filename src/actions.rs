//! Every key of the app as one table of tui-story rows: help, the key bar and the Enter menu read it,
//! and the contract test checks it against the keymap ADR (the author's notes
//! `2026-12-04_terminal-keymap-contract`). Where a key applies is `App::live`; what it does is
//! `App::key`. the author's choices for each clash with the old keys: tui-story ticket 06's comments.

use tui_story::crossterm::event::{KeyCode, KeyEvent};
use tui_story::help::Section;
use tui_story::keys::{Key, Row, Universal as U};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Up,
    Down,
    Top,
    Bottom,
    HalfUp,
    HalfDown,
    PageUp,
    PageDown,
    /// From a transcript back to the list.
    Back,
    /// Open the highlighted recording: its transcript, or transcribe it first.
    Open,
    Menu,
    /// One layer back: transcript to list, clear the path field, stop a recording, cancel a job.
    Cancel,
    /// The next source tab on the list; the next (older) transcript on a transcript.
    Next,
    Prev,
    TabRecordings,
    TabMemos,
    TabPath,
    Copy,
    CopyPath,
    Rename,
    New,
    /// Transcribe again: keeps the audio, replaces the attached transcript.
    Again,
    Delete,
    Save,
    Refresh,
    KeyBar,
    Settings,
    Help,
    Quit,
}

use Action::*;

const fn uni(a: Action, v: U, label: &'static str, group: &'static str) -> Row<Action> {
    Row::universal(a, v, label, group)
}

const fn own(a: Action, keys: &'static [Key], label: &'static str, group: &'static str) -> Row<Action> {
    Row::app(a, keys, label, group)
}

pub const ACTIONS: &[Row<Action>] = &[
    uni(Up, U::Up, "Up", "Move"),
    uni(Down, U::Down, "Down", "Move"),
    uni(Top, U::Top, "To the top", "Move").also(&[Key::plain(KeyCode::Home)]),
    uni(Bottom, U::Bottom, "To the bottom", "Move").also(&[Key::plain(KeyCode::End)]),
    uni(HalfUp, U::HalfUp, "Half a page up", "Move"),
    uni(HalfDown, U::HalfDown, "Half a page down", "Move"),
    own(PageUp, &[Key::plain(KeyCode::PageUp)], "A page up", "Move"),
    own(PageDown, &[Key::plain(KeyCode::PageDown)], "A page down", "Move"),
    own(Next, &[Key::plain(KeyCode::Tab)], "Next tab, or the next transcript", "Move"),
    own(Prev, &[Key::plain(KeyCode::BackTab)], "Previous tab, or the previous transcript", "Move"),
    own(TabRecordings, &[Key::ch('1')], "Recordings tab", "Move"),
    own(TabMemos, &[Key::ch('2')], "Voice Memos tab", "Move"),
    own(TabPath, &[Key::ch('3')], "File path tab", "Move"),
    uni(Open, U::Into, "Open the recording's transcript", "Recording").menu("Open"),
    uni(Back, U::Parent, "Back to the list", "Recording"),
    uni(Menu, U::Menu, "Menu", "Recording"),
    uni(Cancel, U::Cancel, "Back one step", "Recording"),
    uni(New, U::New, "New recording", "Recording"),
    own(Again, &[Key::ch('N')], "Transcribe again, replacing the transcript", "Recording")
        .bigger_of(U::New)
        .menu("Transcribe again"),
    uni(Copy, U::Copy, "Copy the transcript", "Recording"),
    uni(CopyPath, U::CopyLink, "Copy the recording's path", "Recording"),
    uni(Rename, U::Rename, "Rename the recording", "Recording"),
    uni(Delete, U::Delete, "Move the recording to the Trash", "Recording"),
    own(Save, &[Key::ch('s')], "Save the transcript as a file", "Recording"),
    uni(Refresh, U::Refresh, "Read the lists again", "App"),
    uni(Settings, U::Settings, "Settings", "App"),
    uni(KeyBar, U::KeyBar, "Key bar on or off", "App"),
    uni(Help, U::Help, "Keys", "App"),
    uni(Quit, U::Quit, "Quit", "App").also(&[Key::ctrl('c')]),
];

/// Keys that aren't the table's: a recording's, the path field's, the new-recording box's.
pub fn help_sections() -> Vec<Section> {
    vec![
        Section::new("While recording")
            .row("s, Enter, Esc", "Stop, save and transcribe")
            .row("q, Ctrl-C", "Save and quit"),
        Section::new("File path tab")
            .row("type or drop", "A file to transcribe, Enter to start")
            .row("Esc", "Clear the field")
            .row("Ctrl-Q", "Quit (q types)"),
        Section::new("Text fields")
            .row("Alt-← →, Alt-Backspace", "By word")
            .row("Cmd-← →, Ctrl-A, Ctrl-E", "To the line's ends")
            .row("Shift with a move", "Select")
            .row("Cmd-Z, Cmd-Shift-Z", "Undo, redo"),
        Section::new("New recording").row("Tab", "Mic only, or mic + computer audio"),
    ]
}

#[cfg(test)]
pub fn help_text() -> String {
    tui_story::help::text_with(ACTIONS, &help_sections())
}

/// The action `k` is bound to, if `live` says it applies here.
pub fn lookup(k: KeyEvent, live: impl Fn(Action) -> bool) -> Option<Action> {
    tui_story::keys::lookup(ACTIONS, k, live)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_story::testing::{ch, ctrl, key, shift};

    #[test]
    fn the_table_keeps_the_keymap_contract() {
        tui_story::contract::check(ACTIONS, &help_text());
        // N is the bigger n (ticket 06): a Shift form, not an override.
        let shifts = tui_story::contract::shifts(ACTIONS);
        assert_eq!(shifts.len(), 1, "{shifts:?}");
        assert_eq!(shifts[0].key, Key::ch('N'));
        assert!(tui_story::contract::overrides(ACTIONS).is_empty());
    }

    #[test]
    fn every_listed_key_triggers_its_action() {
        for row in ACTIONS {
            for k in row.keys() {
                let ev = KeyEvent::new(k.code, k.mods);
                assert_eq!(lookup(ev, |_| true), Some(row.action), "{k}");
            }
        }
    }

    #[test]
    fn ticket_06_keys() {
        let any = |_| true;
        assert_eq!(lookup(ch('r'), any), Some(Rename));
        assert_eq!(lookup(ch('D'), any), Some(Delete));
        assert_eq!(lookup(ch('N'), any), Some(Again));
        assert_eq!(lookup(ch('n'), any), Some(New));
        assert_eq!(lookup(key(KeyCode::Tab), any), Some(Next));
        assert_eq!(lookup(shift(KeyCode::BackTab), any), Some(Prev));
        assert_eq!(lookup(ctrl('c'), any), Some(Quit));
        assert_eq!(lookup(ctrl('q'), any), Some(Quit));
        assert_eq!(lookup(key(KeyCode::Enter), any), Some(Menu));
        // Dropped: t (now the universal sort, unbound here), x, space, f and b as paging.
        for gone in ['t', 'x', ' ', 'f'] {
            assert_eq!(lookup(ch(gone), any), None, "{gone}");
        }
        assert_eq!(lookup(key(KeyCode::Delete), any), None);
        assert_eq!(lookup(key(KeyCode::Backspace), any), None);
        assert_eq!(lookup(ch('b'), any), Some(KeyBar));
    }

    #[test]
    fn help_lists_every_action_with_its_keys() {
        let text = help_text();
        for row in ACTIONS {
            let line = text.lines().find(|l| l.trim_end().ends_with(row.label)).expect(row.label);
            let first = row.keys().next().unwrap().to_string();
            assert!(line.contains(&first), "{line}");
        }
    }
}
