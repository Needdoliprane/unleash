// SPDX-License-Identifier: Apache-2.0

use super::CommandFormState;
use crate::spaces::settings::ExecutionPoolView;
use crate::state::TuiState;
use crate::terminal::TerminalCapabilities;
use unleash_protocol::{OperationKind, OperationName};

#[test]
fn t_v2_tui_csv_create_run_retains_exact_automation_source() {
    let mut state = TuiState::new(TerminalCapabilities::default());
    state.spaces.automations.csv_revision_id = Some("dr-exact".into());
    let mut form = CommandFormState::open_operation(&state, OperationName::CreateRun).unwrap();
    let digest = format!("sha256:{}", "a".repeat(64));
    for (key, value) in [
        ("source_kind", "automation_version"),
        ("mission_id", "00000000-0000-4000-8000-000000000101"),
        ("workflow_id", "av-exact"),
        ("version", "4"),
        ("digest", digest.as_str()),
        ("scope_ref", digest.as_str()),
        ("automation_mode", "replay"),
    ] {
        form.fields.iter_mut().find(|f| f.key == key).unwrap().value = value.to_owned();
    }
    let (_, _, _, payload) = super::envelope::build_command_envelope_parts(
        &ExecutionPoolView::default(),
        &form,
        OperationName::CreateRun,
    );
    let value = serde_json::json!(payload);
    assert_eq!(
        value.get("source").unwrap(),
        &serde_json::json!({
            "kind":"automation_version","id":"av-exact","version":4,"digest":digest,
            "automation_mode":"replay","data_revision_ref":"dr-exact"
        })
    );
    let parsed: unleash_protocol::CreateRunPayload = serde_json::from_value(value.clone()).unwrap();
    assert!(matches!(
        parsed.source,
        unleash_protocol::CreateRunSource::AutomationVersion { .. }
    ));
    assert!(!value.to_string().contains("evaluation_report_id"));
    assert!(!value.to_string().contains("model_policy"));
    form.fields
        .iter_mut()
        .find(|f| f.key == "source_kind")
        .unwrap()
        .value = "workflow_version".into();
    let (_, _, _, workflow_payload) = super::envelope::build_command_envelope_parts(
        &ExecutionPoolView::default(),
        &form,
        OperationName::CreateRun,
    );
    let source = workflow_payload.get("source").unwrap();
    assert_eq!(source.get("kind").unwrap(), "workflow_version");
    assert!(source.get("automation_mode").is_none());
    assert!(source.get("data_revision_ref").is_none());
}
#[test]
fn t_v2_operator_delegation_has_explicit_parent_role_and_scope_without_fake_evidence() {
    let mut map = std::collections::BTreeMap::new();
    for (key, value) in [
        ("mode", "operator_delegation"),
        ("level", "N+1"),
        ("mission_id", "00000000-0000-4000-8000-000000000101"),
        (
            "organization_parent_id",
            "00000000-0000-4000-8000-000000000102",
        ),
        ("owner_agent_id", "00000000-0000-4000-8000-000000000102"),
        ("role_binding_ref", "00000000-0000-4000-8000-000000000103"),
        ("scope_ref", "mission:scope"),
        ("objective", "Réaliser la mission"),
        ("mission_revision", "7"),
    ] {
        map.insert(key, value.to_owned());
    }
    let mut payload = serde_json::Map::new();
    assert!(super::envelope::payload_agents_and_conv(
        OperationName::CreateAgent,
        &map,
        &mut uuid::Uuid::nil(),
        &mut payload
    ));
    assert_eq!(payload.len(), 9);
    assert_eq!(payload.get("mode").unwrap(), "operator_delegation");
    assert_eq!(payload.get("level").unwrap(), "N+1");
    assert_eq!(payload.get("mission_revision").unwrap(), 7);
    assert!(!payload.contains_key("task_id"));
    assert!(!payload.contains_key("evidence_bundle_id"));
}

#[test]
fn t_v2_bootstrap_and_workspace_forms_preserve_closed_payloads() {
    let state = TuiState::new(TerminalCapabilities::default());
    let mut form = CommandFormState::open_operation(&state, OperationName::CreateAgent).unwrap();
    for (key, value) in [
        ("mode", "bootstrap_project_leader"),
        ("role_binding_ref", "00000000-0000-4000-8000-000000000103"),
        ("objective", "Piloter le projet"),
    ] {
        form.fields.iter_mut().find(|f| f.key == key).unwrap().value = value.to_owned();
    }
    assert!(super::validate_command_preconditions(&form, OperationName::CreateAgent).is_ok());
    let (_, _, _, payload) = super::envelope::build_command_envelope_parts(
        &ExecutionPoolView::default(),
        &form,
        OperationName::CreateAgent,
    );
    assert_eq!(
        serde_json::json!(payload),
        serde_json::json!({
            "mode":"bootstrap_project_leader","level":"N+2",
            "role_binding_ref":"00000000-0000-4000-8000-000000000103","objective":"Piloter le projet"
        })
    );
    let mut form = CommandFormState::open_operation(&state, OperationName::ReviseProject).unwrap();
    form.preserved_sources = vec![
        serde_json::json!({"kind":"directory","path_or_uri":"/first","label":"A","read_only":true}),
    ];
    form.preserved_repositories = vec![serde_json::json!({"sentinel":"repository"})];
    form.preserved_settings_json =
        serde_json::Map::from_iter([("sentinel".into(), serde_json::json!(true))]);
    form.fields
        .iter_mut()
        .find(|f| f.key == "adopt_workspace_path")
        .unwrap()
        .value = "/second".into();
    let map = super::fields::field_map(&form.fields);
    let mut payload = serde_json::Map::new();
    super::envelope::payload_overview(
        OperationName::ReviseProject,
        &map,
        &form,
        &mut uuid::Uuid::nil(),
        None,
        &mut payload,
    );
    assert_eq!(
        payload.get("adopt_workspace"),
        Some(&serde_json::json!({"root_path":"/second"}))
    );
    assert_eq!(
        payload.get("sources").unwrap().get(0).unwrap(),
        form.preserved_sources.first().unwrap()
    );
    assert_eq!(
        payload
            .get("sources")
            .unwrap()
            .get(1)
            .unwrap()
            .get("path_or_uri")
            .unwrap(),
        "/second"
    );
    assert_eq!(
        payload.get("settings_json").unwrap(),
        &serde_json::json!({"sentinel":true})
    );
    assert_eq!(
        payload.get("repositories").unwrap(),
        &serde_json::json!([{"sentinel":"repository"}])
    );
}

#[test]
fn t_v2_chat_form_pins_profile_policy_and_output_bounds() {
    let state = TuiState::new(TerminalCapabilities::default());
    let form = CommandFormState::open_operation(&state, OperationName::SendHumanMessage).unwrap();
    for key in [
        "profile_id",
        "profile_version",
        "model_policy",
        "max_output_tokens",
        "timeout_ms",
    ] {
        assert!(form.fields.iter().any(|f| f.key == key), "missing {key}");
    }
    let mut map = std::collections::BTreeMap::new();
    map.insert(
        "conversation_id",
        "00000000-0000-4000-8000-000000000101".to_owned(),
    );
    map.insert("body", "Question".to_owned());
    map.insert(
        "profile_id",
        "00000000-0000-4000-8000-000000000102".to_owned(),
    );
    map.insert("profile_version", "7".to_owned());
    map.insert("model_policy", "forbidden".to_owned());
    map.insert("max_output_tokens", "128".to_owned());
    map.insert("timeout_ms", "4000".to_owned());
    let mut aggregate = uuid::Uuid::nil();
    let mut payload = serde_json::Map::new();
    assert!(super::envelope::payload_agents_and_conv(
        OperationName::SendHumanMessage,
        &map,
        &mut aggregate,
        &mut payload
    ));
    assert_eq!(
        payload.get("assistant_request"),
        Some(&serde_json::json!({
            "profile_id":"00000000-0000-4000-8000-000000000102",
            "profile_version":7, "model_policy":"forbidden", "max_output_tokens":128, "timeout_ms":4000
        }))
    );
    map.insert("profile_id", String::new());
    payload.clear();
    super::envelope::payload_agents_and_conv(
        OperationName::SendHumanMessage,
        &map,
        &mut aggregate,
        &mut payload,
    );
    assert!(
        !payload.contains_key("assistant_request"),
        "Human-only message remains explicit"
    );
}

#[test]
fn t_v2_chat_form_blocks_output_and_deadline_outside_the_contract() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::sync::mpsc;

    let mut state = TuiState::new(TerminalCapabilities::default());
    state.connection = crate::state::ConnectionBanner::Connected { cursor: None };
    state.authority_generation = Some(unleash_domain::AuthorityGeneration::from_u128(0x0014_0001));
    let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
    for (tokens, deadline, rejected_label) in [
        ("4096", "60000", None),
        ("4097", "60000", Some("Jetons maximum")),
        ("4096", "60001", Some("Délai maximum (ms)")),
        ("0", "60000", Some("Jetons maximum")),
        ("4096", "0", Some("Délai maximum (ms)")),
    ] {
        let mut form =
            CommandFormState::open_operation(&state, OperationName::SendHumanMessage).unwrap();
        for (key, value) in [
            ("conversation_id", "00000000-0000-4000-8000-000000000101"),
            ("profile_id", "00000000-0000-4000-8000-000000000102"),
            ("max_output_tokens", tokens),
            ("timeout_ms", deadline),
        ] {
            form.fields.iter_mut().find(|f| f.key == key).unwrap().value = value.to_owned();
        }
        state.command_drawer = Some(form);
        CommandFormState::handle_key(
            &mut state,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            Some(&cmd_tx),
        );
        if let Some(label) = rejected_label {
            assert!(
                matches!(cmd_rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
                "aucune commande attendue avec {tokens} jetons et {deadline} ms"
            );
            let error = state
                .command_drawer
                .as_ref()
                .and_then(|drawer| drawer.validation_error.as_deref())
                .unwrap();
            assert!(error.contains(label), "{error}");
        } else {
            let crate::backend::BackendCommand::SendCommand { envelope } =
                cmd_rx.try_recv().expect("commande envoyée aux bornes")
            else {
                panic!("attendu BackendCommand::SendCommand");
            };
            assert_eq!(
                envelope.payload.get("assistant_request"),
                Some(&serde_json::json!({
                    "profile_id":"00000000-0000-4000-8000-000000000102",
                    "profile_version":1,
                    "model_policy":"allowed_bounded",
                    "max_output_tokens":4096,
                    "timeout_ms":60000
                }))
            );
        }
    }
}

#[test]
fn all_107_non_secret_client_commands_build_valid_forms() {
    let state = TuiState::new(TerminalCapabilities::default());
    let mut count = 0usize;
    for op in OperationName::all_operations() {
        if op.kind() == OperationKind::Command
            && op.is_exposed_to_gui()
            && *op != OperationName::BeginSecretImport
        {
            let form = CommandFormState::open_operation(&state, *op)
                .unwrap_or_else(|| panic!("formulaire manquant pour {}", op.as_str()));
            assert_eq!(form.target_operation(), Some(*op));
            count += 1;
        }
    }
    assert_eq!(count, 107);
}

#[test]
fn q12_record_declassification_supports_multiple_sources_and_custom_policy_pair() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use tokio::sync::mpsc;
    use unleash_protocol::dto::RecordDeclassificationDecisionPayload;

    let mut state = TuiState::new(TerminalCapabilities::default());
    state.connection = crate::state::ConnectionBanner::Connected { cursor: None };
    state.authority_generation = Some(unleash_domain::AuthorityGeneration::from_u128(0x0012_0001));
    let pid = unleash_domain::ProjectId::from_u128(0x0012_0002);
    state.spaces.overview.selected_project = Some(pid);

    let form =
        CommandFormState::open_operation(&state, OperationName::RecordDeclassificationDecision)
            .expect("formulaire RecordDeclassificationDecision");
    state.command_drawer = Some(form);

    let (cmd_tx, mut cmd_rx) = mpsc::channel(16);
    let transport = Some(&cmd_tx);
    let key = |code: KeyCode| KeyEvent::new(code, KeyModifiers::NONE);

    let set_field = |st: &mut TuiState, field_key: &str, pasted: &str| {
        let drawer = st.command_drawer.as_mut().unwrap();
        let pos = drawer
            .fields
            .iter()
            .position(|f| f.key == field_key)
            .unwrap_or_else(|| panic!("champ '{field_key}' introuvable"));
        drawer.focused_field = pos;
        drawer.editing_field = true;
        if let Some(field) = drawer.fields.get_mut(pos) {
            field.value.clear();
            field.cursor = 0;
        }
        CommandFormState::handle_paste(st, pasted);
        st.command_drawer.as_mut().unwrap().editing_field = false;
    };

    let digest = unleash_domain::Sha256Digest::from_bytes(b"q12-declass").as_prefixed_str();
    set_field(
        &mut state,
        "sources",
        " artifact:sha256:aaa , \n project:11111111-1111-1111-1111-111111111111 , ",
    );
    set_field(&mut state, "source_policy", "confidential");
    set_field(&mut state, "target_policy", "project");
    set_field(&mut state, "content_digest", &digest);

    CommandFormState::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        transport,
    );
    assert!(
        state
            .command_drawer
            .as_ref()
            .is_some_and(|d| d.pending_confirm.is_some()),
        "validation doit réussir pour plusieurs sources et couple non par défaut : {:?}",
        state
            .command_drawer
            .as_ref()
            .and_then(|d| d.validation_error.clone())
    );
    CommandFormState::handle_key(&mut state, key(KeyCode::Char('y')), transport);

    let cmd = cmd_rx.try_recv().expect("commande émise");
    let crate::backend::BackendCommand::SendCommand { envelope: env } = cmd else {
        panic!("attendu BackendCommand::SendCommand");
    };
    assert_eq!(env.command_type, "RecordDeclassificationDecision");
    let parsed: RecordDeclassificationDecisionPayload =
        serde_json::from_value(serde_json::Value::Object(env.payload)).unwrap();
    let [first, second] = parsed.sources.as_slice() else {
        panic!("attendu 2 sources, reçu {:?}", parsed.sources);
    };
    assert_eq!(first.source_ref, "artifact:sha256:aaa");
    assert_eq!(first.policy_before, "confidential");
    assert_eq!(first.policy_after, "project");
    assert_eq!(
        second.source_ref,
        "project:11111111-1111-1111-1111-111111111111"
    );
    assert_eq!(second.policy_before, "confidential");
    assert_eq!(second.policy_after, "project");

    // Vérifier le rejet d'une liste de sources constituée uniquement de séparateurs
    let empty_form =
        CommandFormState::open_operation(&state, OperationName::RecordDeclassificationDecision)
            .unwrap();
    state.command_drawer = Some(empty_form);
    set_field(&mut state, "sources", " , \n , ");
    set_field(&mut state, "content_digest", &digest);
    CommandFormState::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        transport,
    );
    let drawer = state.command_drawer.as_ref().unwrap();
    assert!(drawer.validation_error.is_some());
    assert!(drawer.pending_confirm.is_none());
}
#[test]
fn t_v2_tui_assistant_form_proposes_persisted_exact_profile_without_sending() {
    let mut state = crate::state::TuiState::new(TerminalCapabilities::default());
    state.spaces.settings.chat_default_profile_read = true;
    let id = "00000000-0000-4000-8000-000000000221";
    state.spaces.settings.chat_default_profile = Some(
        serde_json::json!({"profile_id":id,"profile_version":7,"configuration_digest":"retained"}),
    );
    let form = CommandFormState::open_operation(&state, OperationName::SendHumanMessage).unwrap();
    let value = |key| {
        form.fields
            .iter()
            .find(|f| f.key == key)
            .unwrap()
            .value
            .as_str()
    };
    assert_eq!(value("profile_id"), id);
    assert_eq!(value("profile_version"), "7");
    assert!(state.spaces.conversations.pending_confirm.is_none());
    state.spaces.settings.chat_profile_selection =
        Some(("00000000-0000-4000-8000-000000000222".into(), 3));
    assert_eq!(
        super::specs_core::assistant_profile_suggestion(&state),
        Some(("00000000-0000-4000-8000-000000000222", 3))
    );
    state.spaces.settings.chat_profile_selection = None;
    state.spaces.settings.chat_default_profile = Some(serde_json::json!({"profile_id":id}));
    assert!(super::specs_core::assistant_profile_suggestion(&state).is_none());
    state.spaces.settings.chat_default_profile = None;
    state.spaces.settings.chat_user_default_profile =
        Some(serde_json::json!({"profile_id":id,"profile_version":8}));
    assert_eq!(
        super::specs_core::assistant_profile_suggestion(&state),
        Some((id, 8))
    );
    state.spaces.settings.chat_default_profile_read = false;
    assert!(super::specs_core::assistant_profile_suggestion(&state).is_none());
}
