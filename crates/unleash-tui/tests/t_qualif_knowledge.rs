// SPDX-License-Identifier: Apache-2.0
//! Project scoping for TUI knowledge searches.
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;
use unleash_domain::ProjectId;
use unleash_protocol::OperationName;
use unleash_tui::{
    BackendCommand, BackendUpdate, TerminalCapabilities, TuiState, apply_backend_update,
    handle_terminal_event,
};

fn key(ch: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE))
}

fn commands(rx: &mut mpsc::Receiver<BackendCommand>) -> Vec<BackendCommand> {
    let mut result = Vec::new();
    while let Ok(command) = rx.try_recv() {
        result.push(command);
    }
    result
}

#[test]
fn no_project_does_not_send_search_on_entry_or_refresh() {
    let mut state = TuiState::new(TerminalCapabilities::default());
    apply_backend_update(&mut state, BackendUpdate::Connected { cursor: None });
    state.set_live_auto_fetch(true);
    let (tx, mut rx) = mpsc::channel(64);
    handle_terminal_event(&mut state, key('7'), Some(&tx));
    let initial = commands(&mut rx);
    assert!(!initial.iter().any(|cmd| matches!(
        cmd,
        BackendCommand::Query {
            operation: OperationName::SearchKnowledge,
            ..
        }
    )));
    assert!(initial.iter().any(|cmd| matches!(
        cmd,
        BackendCommand::Query {
            operation: OperationName::ListAssignments,
            ..
        }
    )));
    assert!(
        state.status_line.contains("projet"),
        "{}",
        state.status_line
    );
    handle_terminal_event(&mut state, key('r'), Some(&tx));
    assert!(!commands(&mut rx).iter().any(|cmd| matches!(
        cmd,
        BackendCommand::Query {
            operation: OperationName::SearchKnowledge,
            ..
        }
    )));
    assert!(state.status_line.contains("projet"));
}

#[test]
fn selected_project_is_sent_on_entry_and_refresh() {
    let mut state = TuiState::new(TerminalCapabilities::default());
    apply_backend_update(&mut state, BackendUpdate::Connected { cursor: None });
    state.set_live_auto_fetch(true);
    let project = ProjectId::from_u128(42);
    state.spaces.overview.selected_project = Some(project);
    let (tx, mut rx) = mpsc::channel(64);
    for ch in ['7', 'r'] {
        handle_terminal_event(&mut state, key(ch), Some(&tx));
        assert!(commands(&mut rx).iter().any(|cmd| matches!(cmd, BackendCommand::Query { operation: OperationName::SearchKnowledge, project_id: Some(id), .. } if *id == project)));
    }
}

#[test]
fn no_project_refresh_does_not_send_search() {
    let mut state = TuiState::new(TerminalCapabilities::default());
    apply_backend_update(&mut state, BackendUpdate::Connected { cursor: None });
    state.set_live_auto_fetch(true);
    let (tx, mut rx) = mpsc::channel(64);
    handle_terminal_event(&mut state, key('7'), Some(&tx));
    commands(&mut rx);
    handle_terminal_event(&mut state, key('r'), Some(&tx));
    assert!(!commands(&mut rx).iter().any(|cmd| matches!(
        cmd,
        BackendCommand::Query {
            operation: OperationName::SearchKnowledge,
            ..
        }
    )));
    assert!(state.status_line.contains("projet"));
}

#[test]
fn no_project_refresh_sets_status_without_live_auto_fetch_or_after_clear() {
    let mut state = TuiState::new(TerminalCapabilities::default());
    apply_backend_update(&mut state, BackendUpdate::Connected { cursor: None });
    state.set_live_auto_fetch(false);
    state.active_space = unleash_tui::Space::Knowledge;
    state.status_line.clear();
    let (tx, mut rx) = mpsc::channel(64);
    handle_terminal_event(&mut state, key('r'), Some(&tx));
    let sent = commands(&mut rx);
    assert!(!sent.iter().any(|cmd| matches!(
        cmd,
        BackendCommand::Query {
            operation: OperationName::SearchKnowledge,
            ..
        }
    )));
    assert!(sent.iter().any(|cmd| matches!(
        cmd,
        BackendCommand::Query {
            operation: OperationName::ListAssignments,
            project_id: None,
            ..
        }
    )));
    assert_eq!(
        state.status_line,
        "Knowledge : sélectionner un projet dans Overview pour rechercher"
    );

    state.set_live_auto_fetch(true);
    state.status_line.clear();
    handle_terminal_event(&mut state, key('r'), Some(&tx));
    assert_eq!(
        state.status_line,
        "Knowledge : sélectionner un projet dans Overview pour rechercher"
    );
}
