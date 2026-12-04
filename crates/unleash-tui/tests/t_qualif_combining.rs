// SPDX-License-Identifier: Apache-2.0
//! Regression tests for editing combined graphemes.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unleash_tui::{CsvRepairModalState, TuiEditor};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn csv_cell_combining_mark_preserves_cursor_and_backspace() {
    let mut csv = CsvRepairModalState::from_csv_str(None, "fixture", "name\neX\n", None).unwrap();
    csv.handle_key(key(KeyCode::Enter));
    csv.handle_key(key(KeyCode::Left));
    csv.handle_key(key(KeyCode::Char('\u{301}')));
    assert_eq!(csv.edit_buf, "e\u{301}X");
    assert_eq!(
        csv.edit_cursor, 1,
        "cursor must remain after the composed grapheme"
    );
    csv.handle_key(key(KeyCode::Backspace));
    assert_eq!(csv.edit_buf, "X");
}

#[test]
fn csv_path_combining_mark_backspace_removes_grapheme() {
    let mut csv = CsvRepairModalState::open_path_prompt(None, "e", None);
    csv.handle_key(key(KeyCode::Char('\u{301}')));
    assert_eq!(csv.path_cursor, 1);
    csv.handle_key(key(KeyCode::Backspace));
    assert_eq!(csv.path_buf, "");
}

#[test]
fn editor_combining_mark_backspace_preserves_following_grapheme() {
    let mut editor = TuiEditor::new("eX");
    editor.move_right();
    editor.insert_char('\u{301}');
    assert_eq!(editor.text(), "e\u{301}X");
    assert_eq!(editor.cursor(), (0, 1));
    editor.backspace();
    assert_eq!(editor.text(), "X");
}

#[test]
fn csv_cell_backspace_deletes_the_combined_grapheme_not_the_next_character() {
    let mut csv = CsvRepairModalState::from_csv_str(None, "fixture", "name\neX\n", None).unwrap();
    csv.handle_key(key(KeyCode::Enter));
    csv.handle_key(key(KeyCode::Left));
    csv.handle_paste("\u{301}");
    csv.handle_key(key(KeyCode::Backspace));
    assert_eq!(csv.edit_buf, "X");
}

#[test]
fn editor_backspace_deletes_the_combined_grapheme_not_the_next_character() {
    let mut editor = TuiEditor::new("eX");
    editor.move_right();
    editor.insert_str("\u{301}");
    editor.backspace();
    assert_eq!(editor.text(), "X");
}
