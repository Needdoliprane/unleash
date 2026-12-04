// SPDX-License-Identifier: Apache-2.0
//! Project scoping for knowledge queries invoked through the command palette.
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;
use unleash_domain::ProjectId;
use unleash_protocol::OperationName;
use unleash_tui::{
    BackendCommand, BackendUpdate, Space, TerminalCapabilities, TuiState, apply_backend_update,
    handle_terminal_event,
};

fn choose_search_knowledge(state: &mut TuiState, tx: &mpsc::Sender<BackendCommand>) {
    let event = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
    handle_terminal_event(
        state,
        event(KeyCode::Char('p'), KeyModifiers::CONTROL),
        Some(tx),
    );
    for ch in "SearchKnowledge".chars() {
        handle_terminal_event(
            state,
            event(KeyCode::Char(ch), KeyModifiers::NONE),
            Some(tx),
        );
    }
    handle_terminal_event(state, event(KeyCode::Enter, KeyModifiers::NONE), Some(tx));
}

fn state() -> TuiState {
    let mut state = TuiState::new(TerminalCapabilities::default());
    apply_backend_update(&mut state, BackendUpdate::Connected { cursor: None });
    state.set_live_auto_fetch(true);
    state.active_space = Space::Knowledge;
    state
}

#[test]
fn palette_without_project_does_not_send_search() {
    let mut state = state();
    let (tx, mut rx) = mpsc::channel(64);
    choose_search_knowledge(&mut state, &tx);
    while let Ok(command) = rx.try_recv() {
        assert!(!matches!(
            command,
            BackendCommand::Query {
                operation: OperationName::SearchKnowledge,
                ..
            }
        ));
    }
    assert!(
        state.status_line.contains("projet"),
        "{}",
        state.status_line
    );
}

#[test]
fn palette_with_project_sends_scoped_search() {
    let mut state = state();
    let project = ProjectId::from_u128(42);
    state.spaces.overview.selected_project = Some(project);
    let (tx, mut rx) = mpsc::channel(64);
    choose_search_knowledge(&mut state, &tx);
    let mut found = false;
    while let Ok(command) = rx.try_recv() {
        if matches!(command, BackendCommand::Query { operation: OperationName::SearchKnowledge, project_id: Some(id), .. } if id == project)
        {
            found = true;
        }
    }
    assert!(found, "palette did not issue the project-scoped search");
}
