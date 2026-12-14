// SPDX-License-Identifier: Apache-2.0
//! Suite adversaire M58 `unleash-tui` (`ADR-15`, `F015`, `INV-052`) :
//! rendu headless Ratatui `TestBackend` sur les 10 espaces à `80×24` et `160×50`,
//! navigation clavier `1..0` & palette (`Ctrl+P`), neutralisation ANSI/OSC hostile,
//! `TuiEditor` Unicode/undo, coffre secrets Zero-Leak et parseur/réparation CSV RFC 4180.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unleash_domain::SecretRef;
use unleash_tui::spaces::parity::{PARITY_GROUPS, TUI_SPACES, validate_registry_consistency};
use unleash_tui::{
    InMemorySecretVault, InputMode, RedactedSecretBuffer, SecretVaultBackend as _,
    TerminalCapabilities, TuiEditor, TuiState, UnavailableSecretVault, handle_terminal_event,
    parse_and_validate_csv, parse_rfc4180_csv, render_once, sanitize_single_line,
    sanitize_terminal_text, serialize_rfc4180_csv,
};

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

#[test]
fn m58_01_registry_consistency_and_exact_58_parity_groups_on_10_spaces() {
    validate_registry_consistency().expect("TUI parity registry must be consistent");
    assert_eq!(TUI_SPACES.len(), 10);
    assert_eq!(PARITY_GROUPS.len(), 58);
}

#[test]
fn m58_02_render_all_10_spaces_at_minimal_80x24_without_panic() {
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).expect("terminal");
    let mut state = TuiState::new(TerminalCapabilities::default());

    for space in TUI_SPACES {
        state.active_space = space.space;
        render_once(&mut terminal, &mut state).expect("render 80x24");
    }
}

#[test]
fn m58_03_render_all_10_spaces_at_wide_160x50_without_panic() {
    let backend = TestBackend::new(160, 50);
    let mut terminal = Terminal::new(backend).expect("terminal");
    let mut state = TuiState::new(TerminalCapabilities::default());

    for space in TUI_SPACES {
        state.active_space = space.space;
        render_once(&mut terminal, &mut state).expect("render 160x50");
    }
}

#[test]
fn m58_04_keyboard_digits_1_through_0_switch_spaces_deterministically() {
    let mut state = TuiState::new(TerminalCapabilities::default());
    let mut visited = Vec::new();
    for ch in ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'] {
        handle_terminal_event(&mut state, key(KeyCode::Char(ch)), None);
        visited.push(state.active_space);
    }
    visited.sort_by_key(|s| format!("{s:?}"));
    visited.dedup();
    assert_eq!(
        visited.len(),
        10,
        "digits 1..0 must cover all 10 distinct TUI spaces"
    );
}

#[test]
fn m58_05_palette_ctrl_p_opens_and_escape_closes_cleanly() {
    let mut state = TuiState::new(TerminalCapabilities::default());
    assert_eq!(state.mode, InputMode::Navigation);
    handle_terminal_event(&mut state, ctrl('p'), None);
    assert_eq!(state.mode, InputMode::Palette);
    handle_terminal_event(&mut state, key(KeyCode::Esc), None);
    assert_eq!(state.mode, InputMode::Navigation);
}

#[test]
fn m58_06_sanitize_terminal_text_strips_csi_osc_and_c0_control_escapes() {
    let hostile = "OK \x1b[31mRED\x1b[0m \x1b]52;c;cHduZWQ=\x07 \x1b]0;PWNED\x1b\\ fin\x08!";
    let clean = sanitize_terminal_text(hostile);
    assert!(!clean.contains('\x1b'), "ESC must be stripped: {clean:?}");
    assert!(!clean.contains('\x07'), "BEL must be stripped: {clean:?}");
    assert!(!clean.contains('\x08'), "BS must be stripped: {clean:?}");
    assert!(
        !clean.contains("52;c;"),
        "OSC 52 clipboard attack must be stripped"
    );
    assert!(clean.contains("OK"));
    assert!(clean.contains("fin"));
}

#[test]
fn m58_07_sanitize_single_line_neutralizes_crlf_and_ansi_injection() {
    let raw = "Astérive\r\n\x1b[2JInjected\tLine";
    let clean = sanitize_single_line(raw);
    assert!(!clean.contains('\r'));
    assert!(!clean.contains('\n'));
    assert!(!clean.contains('\x1b'));
    assert!(clean.contains("Astérive"));
}

#[test]
fn m58_08_tui_editor_handles_unicode_graphemes_backspace_and_undo() {
    let mut ed = TuiEditor::new("");
    ed.insert_str("Élodie 🚀");
    assert_eq!(ed.text(), "Élodie 🚀");
    ed.backspace();
    assert_eq!(ed.text(), "Élodie ");
    assert!(ed.undo());
    assert_eq!(ed.text(), "Élodie 🚀");
}

#[test]
fn m58_09_redacted_secret_buffer_never_leaks_secret_in_debug_or_preview() {
    let mut buf = RedactedSecretBuffer::new();
    let canary = "sk-live-tui-secret-canary-999";
    buf.push_pasted(canary);
    let dbg = format!("{buf:?}");
    let preview = buf.masked_preview();
    assert!(!dbg.contains("sk-live-tui-secret-canary"));
    assert!(!preview.contains("sk-live-tui-secret-canary"));
    assert_eq!(buf.masked_char_len(), canary.chars().count());
    buf.wipe();
    assert!(buf.is_empty());
}

#[test]
fn m58_10_in_memory_and_unavailable_secret_vaults_enforce_locking_and_zero_leak() {
    let vault = InMemorySecretVault::new();
    let secret_ref = SecretRef::new("provider.openai.m58").expect("secret ref");
    let canary = b"sk-vault-canary-1234";
    vault.store_secret(&secret_ref, canary).expect("store");
    assert!(vault.contains_secret_matching(&secret_ref, canary));
    assert_eq!(vault.len(), 1);

    vault.set_locked(true);
    assert!(vault.store_secret(&secret_ref, b"sk-second").is_err());

    let unavailable = UnavailableSecretVault::new("keyring verrouillé");
    let err = unavailable
        .store_secret(&secret_ref, canary)
        .unwrap_err()
        .to_string();
    assert!(!err.contains("sk-vault-canary"));
}

#[test]
fn m58_11_rfc4180_csv_roundtrip_preserves_quotes_commas_and_unicode() {
    let csv = "client,note,montant\r\n\"Astérive, SAS\",\"Audit \"\"Q4\"\" Élodie\",1450\r\n";
    let (headers, rows) = parse_rfc4180_csv(csv).expect("parse csv");
    assert_eq!(headers, vec!["client", "note", "montant"]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], "Astérive, SAS");
    assert_eq!(rows[0][1], "Audit \"Q4\" Élodie");

    let serialized_bytes = serialize_rfc4180_csv(&headers, &rows);
    let serialized = String::from_utf8(serialized_bytes).expect("utf8");
    let (_h2, r2) = parse_rfc4180_csv(&serialized).expect("reparse");
    assert_eq!(r2, rows);
}

#[test]
fn m58_12_parse_and_validate_csv_rejects_jagged_rows_fail_closed() {
    let bad_csv = "nom,montant\nAstérive,100\nLigneIncomplète\n";
    let err = parse_and_validate_csv(bad_csv).expect_err("jagged row must be rejected fail-closed");
    assert!(err.contains("colonnes"), "unexpected error: {err}");
}
