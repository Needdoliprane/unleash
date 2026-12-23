// SPDX-License-Identifier: Apache-2.0
//! T-V1-SCHEMA-COMPLETE / REQ-PERSIST-005 (ADR-23) — schéma `SQLite` V1 complet (version 39,
//! 138 tables applicatives STRICT, index, contraintes CHECK/FK et déclencheurs d'immuabilité).

use std::collections::BTreeSet;
use std::str::FromStr;

use rusqlite::Connection;
use unleash_store::{
    AggregateKind, CURRENT_SCHEMA_VERSION, StoreConfig, UnleashStore, WriteCriticality,
};
use unleash_testkit::local_test_dir;

const EXPECTED_NEW_V1_TABLES: [&str; 26] = [
    // A. sqlite-design.md & F008/F009/F010 (6)
    "authorization_evaluations",
    "discovery_uses",
    "source_snapshots",
    "index_generations",
    "dependency_edges",
    "workspaces",
    // B. Connecteurs documentaires F013 (6)
    "connector_accounts",
    "connector_account_connections",
    "connector_resources",
    "connector_resource_snapshots",
    "connector_assignments",
    "connector_watches",
    // C. Conversations, décisions, rapports & préparation guidée F004/F016 (7)
    "conversations",
    "conversation_messages",
    "conversation_turns",
    "domain_decisions",
    "report_snapshots",
    "guided_setup_validations",
    "guided_setup_applications",
    // D. Simulations F006, publications Git F010, sécurité/reprise F017/F018 & automatisations F019 (7)
    "workflow_simulations",
    "integration_publications",
    "secret_import_sessions",
    "recovery_reports",
    "automation_drafts",
    "automation_evaluations",
    "supervision_checkpoints",
];

fn table_columns(conn: &Connection, table: &str) -> Result<BTreeSet<String>, rusqlite::Error> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    rows.collect()
}

fn assert_conversation_turn_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    let columns = table_columns(conn, "conversation_turns")?;
    let expected: BTreeSet<String> = [
        "turn_id",
        "conversation_id",
        "message_id",
        "response_message_id",
        "invocation_id",
        "agent_id",
        "session_id",
        "action_id",
        "principal_id",
        "command_receipt_id",
        "authority_generation",
        "daemon_epoch",
        "context_json",
        "context_hash",
        "state",
        "cancel_requested",
        "reason",
        "output_json",
        "transport_digest",
        "local_server_key",
        "local_attestation_json",
        "response_object_hash",
        "created_at_ms",
        "started_at_ms",
        "finished_at_ms",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(columns, expected, "exact durable chat catalog");
    let mut statement = conn.prepare("PRAGMA index_list(conversation_turns)")?;
    let indexes: std::collections::BTreeMap<String, (bool, bool)> = statement
        .query_map([], |row| Ok((row.get(1)?, (row.get(2)?, row.get(4)?))))?
        .collect::<Result<_, _>>()?;
    assert_eq!(
        indexes.get("idx_conversation_turns_active"),
        Some(&(true, true))
    );
    assert_eq!(
        indexes.get("idx_conversation_turns_invocation"),
        Some(&(false, false))
    );
    let mut statement = conn.prepare(
        "SELECT name FROM sqlite_schema WHERE type='trigger' AND tbl_name='conversation_turns'",
    )?;
    let triggers: BTreeSet<String> = statement
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    assert_eq!(
        triggers,
        BTreeSet::from([
            "conversation_turn_context_immutable".to_owned(),
            "conversation_turn_response_immutable".to_owned(),
        ])
    );
    let mut statement = conn.prepare("PRAGMA foreign_key_list(conversation_turns)")?;
    let references: BTreeSet<(String, String, String)> = statement
        .query_map([], |row| Ok((row.get(3)?, row.get(2)?, row.get(4)?)))?
        .collect::<Result<_, _>>()?;
    let expected: BTreeSet<(String, String, String)> = [
        ("conversation_id", "conversations", "conversation_id"),
        ("message_id", "conversation_messages", "message_id"),
        ("response_message_id", "conversation_messages", "message_id"),
        ("invocation_id", "invocations", "invocation_id"),
        ("agent_id", "agents", "agent_id"),
        ("session_id", "sessions", "session_id"),
        ("principal_id", "principals", "principal_id"),
        ("command_receipt_id", "command_receipts", "receipt_id"),
        ("context_hash", "object_records", "object_hash"),
        ("response_object_hash", "object_records", "object_hash"),
    ]
    .into_iter()
    .map(|(from, table, to)| (from.to_owned(), table.to_owned(), to.to_owned()))
    .collect();
    assert_eq!(
        references, expected,
        "chat references retain their real identities"
    );
    Ok(())
}

fn table_column_defaults(
    conn: &Connection,
    table: &str,
) -> Result<std::collections::BTreeMap<String, Option<String>>, rusqlite::Error> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(1)?, row.get::<_, Option<String>>(4)?))
    })?;
    rows.collect()
}

fn assert_sql_rejected(conn: &Connection, sql: &str, label: &str, expected_error_substring: &str) {
    let result = conn.execute(sql, []);
    assert!(
        result.is_err(),
        "attendu un rejet SQLite pour `{label}`, mais l'instruction a réussi"
    );
    if let Err(err) = result {
        let msg = err.to_string();
        assert!(
            msg.contains(expected_error_substring),
            "rejet SQLite inattendu pour `{label}` : attendu sous-chaîne `{expected_error_substring}`, obtenu `{msg}`"
        );
    }
}

fn assert_enriched_and_extended_columns(conn: &Connection) -> Result<(), rusqlite::Error> {
    // Vérifier les enrichissements ADR-23 et l'absence de DEFAULT factices (S3).
    let guided_defaults = table_column_defaults(conn, "guided_setup_drafts")?;
    for col in [
        "name",
        "project_id",
        "state",
        "created_by_actor",
        "created_at_ms",
        "saved_at_ms",
    ] {
        assert!(
            guided_defaults.contains_key(col),
            "colonne enrichie manquante dans guided_setup_drafts : {col}"
        );
    }
    for col in ["created_by_actor", "created_at_ms", "saved_at_ms"] {
        assert_eq!(
            guided_defaults.get(col).and_then(Option::as_deref),
            None,
            "ADR-23 (S3) : guided_setup_drafts.{col} ne doit pas porter de DEFAULT"
        );
    }

    let data_rev_defaults = table_column_defaults(conn, "automation_data_revisions")?;
    for col in [
        "parent_data_revision_id",
        "correction_provenance_ref",
        "validation_report_id",
        "created_at_ms",
    ] {
        assert!(
            data_rev_defaults.contains_key(col),
            "colonne enrichie manquante dans automation_data_revisions : {col}"
        );
    }
    assert_eq!(
        data_rev_defaults
            .get("created_at_ms")
            .and_then(Option::as_deref),
        None,
        "ADR-23 (S3) : automation_data_revisions.created_at_ms ne doit pas porter de DEFAULT"
    );

    // Vérifier les colonnes ajoutées par E4, M2, M4.
    let conn_cols = table_columns(conn, "connector_account_connections")?;
    for col in [
        "profile_ref",
        "consent_url",
        "remediation_json",
        "command_receipt_id",
    ] {
        assert!(
            conn_cols.contains(col),
            "colonne manquante dans connector_account_connections : {col}"
        );
    }
    let snap_cols = table_columns(conn, "source_snapshots")?;
    assert!(snap_cols.contains("revision"));
    let idx_gen_cols = table_columns(conn, "index_generations")?;
    for col in ["revision", "updated_at_ms", "command_receipt_id"] {
        assert!(
            idx_gen_cols.contains(col),
            "colonne manquante dans index_generations : {col}"
        );
    }
    let sim_cols = table_columns(conn, "workflow_simulations")?;
    assert!(sim_cols.contains("validation_report_id"));
    for tbl in [
        "workflow_runs",
        "supervision_checkpoints",
        "report_snapshots",
    ] {
        let cols = table_columns(conn, tbl)?;
        assert!(
            cols.contains("data_workspace_id"),
            "colonne data_workspace_id manquante dans {tbl}"
        );
    }
    let turn_cols = table_columns(conn, "decision_chain_turns")?;
    assert!(
        turn_cols.contains("cumulative_cost_micros") && turn_cols.contains("event_sequence"),
        "FIAB-830: colonnes de règlement attendues dans decision_chain_turns"
    );
    Ok(())
}

#[test]
fn t_v1_schema_complete_version_and_all_137_tables_present()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(CURRENT_SCHEMA_VERSION, 39);

    let directory = local_test_dir("v1-schema-complete-tables")?;
    let config = StoreConfig::new(directory.path().join("store"));
    let store = UnleashStore::open(config.clone())?;
    let identity = store.daemon_state()?;
    assert_eq!(identity.schema_version, 39);

    store.read_snapshot(|conn, _| {
        let user_version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        assert_eq!(user_version, 39);

        let outbox_cols = table_columns(conn, "outbox")?;
        assert!(
            outbox_cols.contains("permanent_failures"),
            "FIAB-113: colonne permanent_failures attendue dans outbox"
        );

        let has_migrations: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'schema_migrations')",
            [],
            |row| row.get(0),
        )?;
        assert!(
            !has_migrations,
            "ADR-23 interdit toute table schema_migrations"
        );

        let mut stmt = conn.prepare(
            "SELECT name FROM sqlite_schema
             WHERE type = 'table' AND name NOT GLOB 'sqlite_*'
             ORDER BY name",
        )?;
        let tables: BTreeSet<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        assert_eq!(
            tables.len(),
            138,
            "le catalogue V1 complet doit contenir exactement 138 tables applicatives (111 + 26 + decision_chain_turns)"
        );

        for expected in EXPECTED_NEW_V1_TABLES {
            assert!(
                tables.contains(expected),
                "table V1 manquante dans le catalogue : {expected}"
            );
        }

        // Vérifier STRICT sur toutes les nouvelles tables V1 via PRAGMA table_list.
        let mut strict_stmt = conn.prepare("PRAGMA table_list")?;
        let strict_tables: BTreeSet<String> = strict_stmt
            .query_map([], |row| {
                let name: String = row.get(1)?;
                let strict: i64 = row.get(5)?;
                Ok((name, strict))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter_map(|(name, strict)| (strict == 1).then_some(name))
            .collect();
        for expected in EXPECTED_NEW_V1_TABLES {
            assert!(
                strict_tables.contains(expected),
                "table V1 non STRICT : {expected}"
            );
        }

        assert_enriched_and_extended_columns(conn)?;
        assert_conversation_turn_schema(conn)?;

        let mut idx_stmt = conn.prepare(
            "SELECT name FROM sqlite_schema WHERE type = 'index' AND name NOT GLOB 'sqlite_*'",
        )?;
        let idx_names: BTreeSet<String> = idx_stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        for required_index in [
            "idx_missions_project_state",
            "idx_workflow_runs_mission_run",
            "idx_tasks_mission",
            "idx_actions_run",
            "idx_actions_invocation",
            "idx_actions_state",
            "idx_capacity_reservations_pool_state",
            "idx_events_tombstone_stream_seq",
        ] {
            assert!(
                idx_names.contains(required_index),
                "index BUG-P1-8 manquant : {required_index}"
            );
        }

        let integrity: String =
            conn.pragma_query_value(None, "integrity_check", |row| row.get(0))?;
        assert_eq!(integrity, "ok");

        let fk_violations: usize = conn
            .prepare("PRAGMA foreign_key_check")?
            .query_map([], |_| Ok(()))?
            .count();
        assert_eq!(fk_violations, 0);

        Ok(())
    })?;

    store.shutdown()?;

    // Vérifier la réouverture exacte sans dérive de catalogue.
    let reopened = UnleashStore::open(config)?;
    assert_eq!(reopened.daemon_state()?, identity);
    reopened.shutdown()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "Couverture exhaustive positive et négative des 26 nouvelles tables, 2 enrichissements, FK et triggers V1"
)]
fn t_v1_schema_complete_constraints_indexes_and_triggers() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = local_test_dir("v1-schema-complete-constraints")?;
    let config = StoreConfig::new(directory.path().join("store"));
    let store = UnleashStore::open(config)?;

    store.execute_in_writer_tx(WriteCriticality::Normal, |tx, _now| {
        // Prérequis canoniques minimaux pour les clés étrangères.
        tx.execute_batch(
            "
            INSERT INTO principals (principal_id, principal_kind, actor_id, state, created_at_ms)
            VALUES
                ('p-user-1', 'user', 'uid:1000', 'active', 1000),
                ('p-user-2', 'user', 'uid:1001', 'active', 1000);

            INSERT INTO projects (project_id, name, weight, state, revision, created_at_ms)
            VALUES ('proj-1', 'Projet V1', 1, 'active', 1, 1000);

            INSERT INTO object_records
                (object_hash, object_generation, relative_path, byte_length, media_type, state, created_at_ms)
            VALUES
                ('sha256:0000000000000000000000000000000000000000000000000000000000000001', 1, 'objects/01', 128, 'application/json', 'live', 1000);

            INSERT INTO command_receipts
                (actor_id, command_id, authority_generation, receipt_id, request_id, command_type, command_digest,
                 aggregate_id, state, response_state, response_json, response_retained_until_ms, committed_at_ms)
            VALUES
                ('uid:1000', 'cmd-1', 'auth-1', 'rcpt-1', 'req-1', 'TestCmd', 'sha256:1', 'agg-1', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-2', 'auth-1', 'rcpt-2', 'req-2', 'TestCmd', 'sha256:2', 'agg-2', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-3', 'auth-1', 'rcpt-3', 'req-3', 'TestCmd', 'sha256:3', 'agg-3', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-4', 'auth-1', 'rcpt-4', 'req-4', 'TestCmd', 'sha256:4', 'agg-4', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-5', 'auth-1', 'rcpt-5', 'req-5', 'TestCmd', 'sha256:5', 'agg-5', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-6', 'auth-1', 'rcpt-6', 'req-6', 'TestCmd', 'sha256:6', 'agg-6', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-7', 'auth-1', 'rcpt-7', 'req-7', 'TestCmd', 'sha256:7', 'agg-7', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-8', 'auth-1', 'rcpt-8', 'req-8', 'TestCmd', 'sha256:8', 'agg-8', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-9', 'auth-1', 'rcpt-9', 'req-9', 'TestCmd', 'sha256:9', 'agg-9', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-10', 'auth-1', 'rcpt-10', 'req-10', 'TestCmd', 'sha256:10', 'agg-10', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-11', 'auth-1', 'rcpt-11', 'req-11', 'TestCmd', 'sha256:11', 'agg-11', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-12', 'auth-1', 'rcpt-12', 'req-12', 'TestCmd', 'sha256:12', 'agg-12', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-13', 'auth-1', 'rcpt-13', 'req-13', 'TestCmd', 'sha256:13', 'agg-13', 'accepted', 'full', '{}', 9000, 1000),
                ('uid:1000', 'cmd-14', 'auth-1', 'rcpt-14', 'req-14', 'TestCmd', 'sha256:14', 'agg-14', 'accepted', 'full', '{}', 9000, 1000);

            INSERT INTO events
                (event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal, event_type,
                 schema_version, project_id, actor_ref, actor_id, occurred_at_ms, recorded_at_ms, payload_json,
                 payload_state, payload_hash, sensitivity, command_actor_id, command_id, causation_kind,
                 causation_id, causation_receipt_id, correlation_id)
            VALUES
                ('evt-1', 'stream-1', 'project', 'proj-1', 1, 0, 'ProjectCreated', 1, 'proj-1', 'uid:1000',
                 'uid:1000', 1000, 1000, '{}', 'full', 'sha256:evt1', 'project', 'uid:1000', 'cmd-1',
                 'command', 'rcpt-1', 'rcpt-1', 'corr-1');

            INSERT INTO agents (agent_id, level, project_id, state, revision)
            VALUES
                ('agent-1', 'N+1', 'proj-1', 'active', 1),
                ('agent-2', 'N', 'proj-1', 'active', 1);

            INSERT INTO sessions (session_id, agent_id, revision, state, created_at_ms)
            VALUES ('sess-1', 'agent-1', 1, 'open', 1000);

            INSERT INTO context_manifests
                (manifest_id, session_id, base_session_revision, content_hash, schema_version, created_at_ms)
            VALUES
                ('ctx-1', 'sess-1', 0, 'sha256:0000000000000000000000000000000000000000000000000000000000000001', 1, 1000);

            INSERT INTO effective_bundles
                (bundle_hash, schema_version, role_version_id, requested_model_profile_version_id,
                 allowed_model_policy_hash, initial_context_manifest_id, scope_id, scope_revision, content_object_hash)
            VALUES
                ('bundle-1', 1, 'role-v1', 'prof-v1', 'pol-1', 'ctx-1', 'scope-1', 1,
                 'sha256:0000000000000000000000000000000000000000000000000000000000000001');

            INSERT INTO goals
                (goal_id, project_id, owner_kind, owner_user_id, owner_epoch, completion_policy, state, definition_ref, revision, created_at_ms)
            VALUES
                ('goal-1', 'proj-1', 'user', 'p-user-1', 0, 'human', 'active', 'def-1', 1, 1000);

            INSERT INTO missions
                (mission_id, goal_id, project_id, owner_kind, owner_user_id, completion_policy, state, revision)
            VALUES
                ('mission-1', 'goal-1', 'proj-1', 'user', 'p-user-1', 'mechanical', 'active', 1),
                ('mission-2', 'goal-1', 'proj-1', 'user', 'p-user-1', 'mechanical', 'ready', 1);

            INSERT INTO workflow_versions
                (workflow_version_id, schema_version, visibility, content_hash, created_at_ms, publication_project_id)
            VALUES
                ('wf-v1', 1, 'published', 'sha256:wf1', 1000, 'proj-1'),
                ('wf-qual-1', 1, 'qualification_only', 'sha256:wfq1', 1000, 'proj-1');

            INSERT INTO workflow_runs
                (run_id, mission_id, workflow_version_id, purpose, selection_reason, effective_bundle_hash, state, revision, started_at_ms)
            VALUES
                ('run-1', 'mission-1', 'wf-v1', 'operational', 'explicit', 'bundle-1', 'running', 1, 1000),
                ('run-eval-1', 'mission-1', 'wf-qual-1', 'evaluation', 'qualification', 'bundle-1', 'prepared', 1, 1000);

            INSERT INTO step_instances
                (step_id, run_id, definition_node_id, iteration_vector, step_attempt, state, revision)
            VALUES
                ('step-1', 'run-1', 'node-1', '[]', 1, 'running', 1),
                ('step-eval-1', 'run-eval-1', 'node-eval-1', '[]', 1, 'running', 1);

            INSERT INTO invocations
                (invocation_id, agent_id, session_id, trigger_event_id, run_id, step_id, effective_bundle_hash,
                 context_manifest_id, state, admission_class, revision, created_at_ms)
            VALUES
                ('inv-1', 'agent-1', 'sess-1', 'evt-1', 'run-1', 'step-1', 'bundle-1', 'ctx-1', 'queued', 'work', 1, 1000);

            INSERT INTO actions
                (action_id, origin_kind, control_principal_id, action_type, payload_hash, policy_revision,
                 authority_generation, daemon_epoch, fence, state, reconcile_strategy, revision, created_at_ms)
            VALUES
                ('act-1', 'control_plane', 'p-user-1', 'git.publish', 'sha256:act1', 1, 'auth-1', 1, 1, 'prepared', 'observe_then_decide', 1, 1000);

            INSERT INTO discovery_receipts
                (discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms)
            VALUES
                ('disc-1', 'auth-1', 'create_new', 'sha256:disc1', 1000);

            INSERT INTO evidence
                (evidence_id, kind, action_id, run_id, snapshot_ref, object_hash, producer_id, observed_at_ms, schema_version, availability)
            VALUES
                ('ev-1', 'observation', 'act-1', 'run-1', 'snap-1',
                 'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                 'p-user-1', 1000, 1, 'available');

            INSERT INTO worktrees (worktree_id, project_id, repo_id, canonical_path, state, revision, created_at_ms)
            VALUES ('wt-1', 'proj-1', 'repo-1', '/tmp/wt-1', 'active', 1, 1000);

            INSERT INTO resource_fences (authority_generation, resource_kind, resource_key, last_fence)
            VALUES ('auth-1', 'git_target', 'repo-1:refs/heads/main', 1);

            INSERT INTO resource_leases
                (lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id,
                 daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq, expires_at_ms, state)
            VALUES
                ('lease-1', 'auth-1', 'git_target', 'repo-1:refs/heads/main', 'action', 'act-1',
                 1, 1, 'boot-1', 30000, 0, 31000, 'held');

            INSERT INTO secret_references
                (secret_ref_id, opaque_secret_ref, namespace, purpose, secret_kind, target_kind, target_id,
                 backend_kind, status, created_at_ms, updated_at_ms)
            VALUES
                ('sec-1', 'secret://vault/1', 'connectors', 'oauth_refresh', 'token', 'connector_account', 'conn-acc-1',
                 'keychain', 'active', 1000, 1000);

            INSERT INTO source_bindings (source_binding_id, project_id, kind, target_ref, state, revision, created_at_ms)
            VALUES ('sb-1', 'proj-1', 'csv', 'data/items.csv', 'active', 1, 1000);

            INSERT INTO evaluation_reports
                (evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy, result, content_hash, created_at_ms)
            VALUES
                ('eval-rep-1', 'automation', 'auto-1', '[]', 'none', 'passed', 'sha256:er1', 1000),
                ('eval-rep-2', 'automation', 'auto-1', '[]', 'none', 'passed', 'sha256:er2', 1001);

            INSERT INTO registry_entries (entry_kind, scope_kind, scope_owner_key, entry_id, state, revision)
            VALUES ('automation', 'project', 'proj-1', 'auto-1', 'active', 1);

            INSERT INTO registry_versions
                (registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id, version, schema_version,
                 content_hash, publication_state, author_principal_id, discovery_receipt_id, evaluation_report_id, published_at_ms)
            VALUES
                ('reg-v1', 'automation', 'project', 'proj-1', 'auto-1', 1, 1, 'sha256:rv1', 'published',
                 'p-user-1', 'disc-1', 'eval-rep-1', 1000);

            INSERT INTO automation_versions (automation_version_id, registry_version_id, parameter_schema_hash, content_hash)
            VALUES ('auto-v1', 'reg-v1', 'sha256:ps1', 'sha256:0000000000000000000000000000000000000000000000000000000000000001');

            INSERT INTO automation_version_modes
                (automation_version_id, automation_mode, workflow_version_id, model_policy, driver_manifest_hash, contract_manifest_hash)
            VALUES
                ('auto-v1', 'supervised', 'wf-v1', 'allowed_bounded',
                 'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                 'sha256:0000000000000000000000000000000000000000000000000000000000000001');

            INSERT INTO automation_data_revisions
                (data_revision_id, source_binding_id, schema_hash, parser_profile_hash, content_hash, row_count,
                 validation_receipt_id, validation_report_id, created_at_ms)
            VALUES
                ('data-rev-1', 'sb-1', 'sha256:sh1', 'sha256:pp1',
                 'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                 10, 'rcpt-1', NULL, 1000);

            INSERT INTO automation_runs
                (run_id, automation_version_id, data_revision_id, automation_mode, model_policy, driver_manifest_hash)
            VALUES
                ('run-1', 'auto-v1', 'data-rev-1', 'supervised', 'allowed_bounded',
                 'sha256:0000000000000000000000000000000000000000000000000000000000000001');

            INSERT INTO integration_candidates
                (candidate_id, project_id, project_revision, revision, repo_id, repository_root_path,
                 target_ref, git_profile_digest, source_oid_json, new_oid_json)
            VALUES
                ('cand-1', 'proj-1', 1, 1, 'repo-1', '/tmp/repo-1', 'refs/heads/main', 'sha256:gp1',
                 '{\"format\":\"sha1\",\"hex\":\"1111111111111111111111111111111111111111\"}',
                 '{\"format\":\"sha1\",\"hex\":\"2222222222222222222222222222222222222222\"}');

            INSERT INTO workflow_drafts
                (draft_id, project_id, source_kind, text_hash, text_utf8, revision, created_by_actor, created_at_ms, updated_at_ms)
            VALUES
                ('wf-draft-1', 'proj-1', 'text', 'sha256:wfd1', X'7B7D', 1, 'uid:1000', 1000, 1000);

            INSERT INTO workflow_validation_catalogues (project_id, catalogue_digest, manifest_jcs)
            VALUES ('proj-1', 'sha256:cat-wf-1', X'7B7D');

            INSERT INTO workflow_validation_reports (validation_report_id, project_id, catalogue_digest, report_json)
            VALUES ('wf-val-1', 'proj-1', 'sha256:cat-wf-1', '{}');

            INSERT INTO restore_imports
                (restore_id, command_receipt_id, backup_id, source_authority_generation, target_authority_generation,
                 capsule_object_hash, coverage, state, frozen_scopes_json, revision)
            VALUES
                ('rest-1', 'rcpt-1', 'bkp-1', 'auth-0', 'auth-1',
                 'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                 'complete', 'activated', '[]', 1);
            ",
        )?;

        // --- Rejets FK explicites (S4) ---
        assert_sql_rejected(
            tx,
            "INSERT INTO authorization_evaluations
             (authorization_evaluation_id, action_id, authority_generation, intent_digest, state, revision, created_at_ms)
             VALUES ('ae-fk-bad', 'action-inexistante', 'auth-1', 'sha256:i1', 'authorizing', 1, 1000)",
            "authorization_evaluations FK action_id",
            "FOREIGN KEY constraint failed",
        );
        assert_sql_rejected(
            tx,
            "INSERT INTO connector_watches
             (watch_id, connector_account_id, scope_json, poll_interval_s, state, revision, updated_at_ms)
             VALUES ('cw-fk-bad', 'ca-inexistant', '{}', 60, 'active', 1, 1000)",
            "connector_watches FK connector_account_id",
            "FOREIGN KEY constraint failed",
        );

        // --- GROUPE A ---
        // 1. authorization_evaluations (+ M7 self-predecessor check)
        tx.execute(
            "INSERT INTO authorization_evaluations
             (authorization_evaluation_id, action_id, authority_generation, intent_digest, state, revision, created_at_ms)
             VALUES ('ae-1', 'act-1', 'auth-1', 'sha256:i1', 'retryable', 1, 1000)",
            [],
        )?;
        tx.execute(
            "INSERT INTO authorization_evaluations
             (authorization_evaluation_id, action_id, predecessor_id, authority_generation, intent_digest, state, outcome, revision, created_at_ms)
             VALUES ('ae-2', 'act-1', 'ae-1', 'auth-1', 'sha256:i1', 'authorized', 'allow', 2, 1005)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO authorization_evaluations
             (authorization_evaluation_id, action_id, predecessor_id, authority_generation, intent_digest, state, revision, created_at_ms)
             VALUES ('ae-self', 'act-1', 'ae-self', 'auth-1', 'sha256:i1', 'authorizing', 1, 1000)",
            "authorization_evaluations self-predecessor forbidden (M7)",
            "CHECK constraint failed",
        );
        assert_sql_rejected(
            tx,
            "INSERT INTO authorization_evaluations
             (authorization_evaluation_id, action_id, predecessor_id, authority_generation, intent_digest, state, revision, created_at_ms)
             VALUES ('ae-3', 'act-1', 'ae-1', 'auth-1', 'sha256:i1', 'denied', 3, 1010)",
            "authorization_evaluations duplicate predecessor_id",
            "UNIQUE constraint failed",
        );
        assert_sql_rejected(
            tx,
            "INSERT INTO authorization_evaluations
             (authorization_evaluation_id, action_id, authority_generation, intent_digest, state, revision, created_at_ms)
             VALUES ('ae-bad', 'act-1', 'auth-1', 'sha256:i1', 'invalid_state', 1, 1000)",
            "authorization_evaluations invalid state",
            "CHECK constraint failed",
        );

        // 2. discovery_uses (append-only + M7 self-predecessor check)
        tx.execute(
            "INSERT INTO discovery_uses
             (use_id, discovery_receipt_id, project_id, use_kind, action_id, target_kind, target_id,
              before_cursor_json, after_cursor_json, command_receipt_id, recorded_at_ms)
             VALUES ('du-1', 'disc-1', 'proj-1', 'authorization', 'act-1', 'skill', 'skill-1',
                     '{\"seq\":1}', '{\"seq\":2}', 'rcpt-2', 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO discovery_uses
             (use_id, discovery_receipt_id, project_id, use_kind, predecessor_use_id, target_kind, target_id,
              command_receipt_id, recorded_at_ms)
             VALUES ('du-self', 'disc-1', 'proj-1', 'authorization', 'du-self', 'skill', 'skill-1',
                     'rcpt-14', 1000)",
            "discovery_uses self-predecessor forbidden (M7)",
            "CHECK constraint failed",
        );
        assert_sql_rejected(
            tx,
            "UPDATE discovery_uses SET target_id = 'skill-2' WHERE use_id = 'du-1'",
            "discovery_uses UPDATE forbidden",
            "discovery_uses rows are immutable",
        );
        assert_sql_rejected(
            tx,
            "DELETE FROM discovery_uses WHERE use_id = 'du-1'",
            "discovery_uses DELETE forbidden",
            "discovery_uses rows must never be deleted",
        );
        assert_sql_rejected(
            tx,
            "INSERT INTO discovery_uses
             (use_id, discovery_receipt_id, project_id, use_kind, target_kind, target_id,
              before_cursor_json, command_receipt_id, recorded_at_ms)
             VALUES ('du-bad', 'disc-1', 'proj-1', 'authorization', 'skill', 'skill-1',
                     'not-json', 'rcpt-3', 1000)",
            "discovery_uses invalid json",
            "CHECK constraint failed",
        );

        // 3. source_snapshots (E1 canonical consistency + M2 revision)
        tx.execute(
            "INSERT INTO source_snapshots
             (snapshot_id, project_id, source_kind, source_ref, content_digest, generation, consistency,
              manifest_object_hash, policy_revision, revision, observed_at_ms, state)
             VALUES ('snap-1', 'proj-1', 'git_snapshot', 'refs/heads/main', 'sha256:s1', 1, 'git_tree_coherent',
                     'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                     1, 1, 1000, 'live')",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO source_snapshots
             (snapshot_id, project_id, source_kind, source_ref, content_digest, generation, consistency,
              policy_revision, revision, observed_at_ms, state)
             VALUES ('snap-bad-cons', 'proj-1', 'git_snapshot', 'refs/heads/main', 'sha256:s1', 1, 'verified', 1, 1, 1000, 'live')",
            "source_snapshots non-canonical consistency rejected (E1)",
            "CHECK constraint failed",
        );
        assert_sql_rejected(
            tx,
            "INSERT INTO source_snapshots
             (snapshot_id, project_id, source_kind, source_ref, content_digest, generation, consistency,
              policy_revision, revision, observed_at_ms, state)
             VALUES ('snap-bad', 'proj-1', 'git_snapshot', 'refs/heads/main', 'sha256:s1', 0, 'atomic_fs_coherent', 1, 1, 1000, 'live')",
            "source_snapshots generation >= 1",
            "CHECK constraint failed",
        );

        // 4. index_generations (unique active per project + M2 revision/updated_at_ms/command_receipt_id)
        tx.execute(
            "INSERT INTO index_generations
             (generation_id, project_id, snapshot_id, index_db_relpath, analyzer_profile_json,
              watermark_stream_id, watermark_sequence, state, revision, created_at_ms, activated_at_ms,
              updated_at_ms, command_receipt_id)
             VALUES ('ig-1', 'proj-1', 'snap-1', 'indexes/ig-1.db', '{}', 'stream-1', 1, 'active', 1, 1000, 1001, 1001, 'rcpt-1')",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO index_generations
             (generation_id, project_id, snapshot_id, index_db_relpath, analyzer_profile_json,
              watermark_stream_id, watermark_sequence, state, revision, created_at_ms, updated_at_ms)
             VALUES ('ig-2', 'proj-1', 'snap-1', 'indexes/ig-2.db', '{}', 'stream-1', 2, 'active', 1, 1002, 1002)",
            "index_generations unique active per project",
            "UNIQUE constraint failed",
        );
        tx.execute(
            "INSERT INTO index_generations
             (generation_id, project_id, snapshot_id, index_db_relpath, analyzer_profile_json,
              watermark_stream_id, watermark_sequence, state, revision, created_at_ms, updated_at_ms)
             VALUES ('ig-prev', 'proj-1', 'snap-1', 'indexes/ig-0.db', '{}', 'stream-1', 0, 'previous', 1, 900, 900)",
            [],
        )?;

        // 5. dependency_edges (no self-edge)
        tx.execute(
            "INSERT INTO dependency_edges
             (dependency_id, project_id, producer_mission_id, consumer_mission_id, expected_resource_ref,
              condition_json, state, satisfied_evidence_id, revision, created_at_ms, updated_at_ms)
             VALUES ('dep-1', 'proj-1', 'mission-1', 'mission-2', 'artifact:build', '{}', 'pending', 'ev-1', 1, 1000, 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO dependency_edges
             (dependency_id, project_id, producer_mission_id, consumer_mission_id, expected_resource_ref,
              condition_json, state, revision, created_at_ms, updated_at_ms)
             VALUES ('dep-self', 'proj-1', 'mission-1', 'mission-1', 'artifact:build', '{}', 'pending', 1, 1000, 1000)",
            "dependency_edges self-edge forbidden",
            "CHECK constraint failed",
        );

        // 6. workspaces
        tx.execute(
            "INSERT INTO workspaces
             (workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state, revision, created_at_ms, updated_at_ms)
             VALUES ('ws-1', 'proj-1', 'git_worktree', 'wt-1', '/tmp/wt-1', 'snap-1', 'active', 1, 1000, 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO workspaces
             (workspace_id, project_id, kind, root_path, state, revision, created_at_ms, updated_at_ms)
             VALUES ('ws-bad', 'proj-1', 'unknown_kind', '/tmp/x', 'active', 1, 1000, 1000)",
            "workspaces invalid kind",
            "CHECK constraint failed",
        );

        // --- GROUPE B (F013) ---
        // 7. connector_accounts (E2 + B2 complete identity immutability trigger)
        tx.execute(
            "INSERT INTO connector_accounts
             (connector_account_id, provider_kind, client_profile, principal_issuer, principal_subject_type,
              principal_subject_id, tenant_or_workspace_id, binding_digest, auth_generation, secret_ref_id,
              consented_scopes_json, state, revision, created_at_ms, updated_at_ms)
             VALUES
             ('ca-1', 'google_drive', 'bring_your_own', 'https://accounts.google.com', 'user',
              'sub-123', NULL, 'sha256:bind1', 1, 'sec-1', '[\"openid\",\"drive.readonly\"]',
              'active', 1, 1000, 1000),
             ('ca-2', 'microsoft_graph', 'bring_your_own', 'https://login.microsoftonline.com', 'user',
              'sub-456', 'tenant-1', 'sha256:bind2', 1, 'sec-1', '[\"openid\",\"Files.Read\"]',
              'active', 1, 1000, 1000)",
            [],
        )?;
        // Updating auth_generation and state on same principal binding is allowed.
        tx.execute(
            "UPDATE connector_accounts SET auth_generation = 2, state = 'auth_required', revision = 2, updated_at_ms = 2000
             WHERE connector_account_id = 'ca-1'",
            [],
        )?;
        // E2 + B2: mutating ANY identity column must be rejected.
        assert_sql_rejected(
            tx,
            "UPDATE connector_accounts SET connector_account_id = 'ca-renamed' WHERE connector_account_id = 'ca-1'",
            "connector_accounts connector_account_id immutable",
            "connector_accounts principal binding is immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE connector_accounts SET provider_kind = 'notion' WHERE connector_account_id = 'ca-1'",
            "connector_accounts provider_kind immutable",
            "connector_accounts principal binding is immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE connector_accounts SET principal_issuer = 'https://evil.example' WHERE connector_account_id = 'ca-1'",
            "connector_accounts principal_issuer immutable",
            "connector_accounts principal binding is immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE connector_accounts SET principal_subject_type = 'service' WHERE connector_account_id = 'ca-1'",
            "connector_accounts principal_subject_type immutable",
            "connector_accounts principal binding is immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE connector_accounts SET principal_subject_id = 'sub-999' WHERE connector_account_id = 'ca-1'",
            "connector_accounts principal_subject_id immutable",
            "connector_accounts principal binding is immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE connector_accounts SET tenant_or_workspace_id = 'tenant-injected' WHERE connector_account_id = 'ca-1'",
            "connector_accounts tenant_or_workspace_id NULL -> value immutable",
            "connector_accounts principal binding is immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE connector_accounts SET tenant_or_workspace_id = 'tenant-2' WHERE connector_account_id = 'ca-2'",
            "connector_accounts tenant_or_workspace_id value -> other immutable",
            "connector_accounts principal binding is immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE connector_accounts SET tenant_or_workspace_id = NULL WHERE connector_account_id = 'ca-2'",
            "connector_accounts tenant_or_workspace_id value -> NULL immutable",
            "connector_accounts principal binding is immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE connector_accounts SET binding_digest = 'sha256:bind-tampered' WHERE connector_account_id = 'ca-1'",
            "connector_accounts binding_digest immutable",
            "connector_accounts principal binding is immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE connector_accounts SET created_at_ms = 9999 WHERE connector_account_id = 'ca-1'",
            "connector_accounts created_at_ms immutable",
            "connector_accounts principal binding is immutable",
        );

        // 8. connector_account_connections (E4 states + extra fields)
        tx.execute(
            "INSERT INTO connector_account_connections
             (connection_id, connector_account_id, provider_kind, client_profile, profile_ref,
              requested_scopes_json, state, consent_url, remediation_json, command_receipt_id,
              expires_at_ms, created_by_actor, revision, created_at_ms, updated_at_ms)
             VALUES ('cac-1', 'ca-1', 'google_drive', 'bring_your_own', 'prof-oauth-1',
                     '[\"openid\"]', 'user_action_required', 'https://accounts.google.com/o/oauth2/auth',
                     '{\"hint\":\"open_browser\"}', 'rcpt-1', 601000, 'uid:1000', 1, 1000, 1000)",
            [],
        )?;
        tx.execute(
            "UPDATE connector_account_connections SET state = 'connected', revision = 2, updated_at_ms = 2000
             WHERE connection_id = 'cac-1'",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO connector_account_connections
             (connection_id, connector_account_id, provider_kind, client_profile, requested_scopes_json,
              state, expires_at_ms, created_by_actor, revision, created_at_ms, updated_at_ms)
             VALUES ('cac-bad', 'ca-1', 'google_drive', 'bring_your_own', '[\"openid\"]',
                     'authorized', 601000, 'uid:1000', 1, 1000, 1000)",
            "connector_account_connections legacy state 'authorized' rejected (E4)",
            "CHECK constraint failed",
        );

        // 9. connector_resources (M5 container-scoped unique index for multi-drive OneDrive/SharePoint)
        tx.execute(
            "INSERT INTO connector_resources
             (resource_id, connector_account_id, provider_kind, resource_kind, provider_object_id,
              container_id, title, access_state, permissions_observed_at_ms, updated_at_ms)
             VALUES
             ('cr-1', 'ca-1', 'google_drive', 'file', 'obj-1', NULL, 'Spec.md', 'accessible', 1000, 1000),
             ('cr-2', 'ca-2', 'microsoft_graph', 'file', 'item-42', 'drive-A', 'BudgetA.xlsx', 'accessible', 1000, 1000),
             ('cr-3', 'ca-2', 'microsoft_graph', 'file', 'item-42', 'drive-B', 'BudgetB.xlsx', 'accessible', 1000, 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO connector_resources
             (resource_id, connector_account_id, provider_kind, resource_kind, provider_object_id,
              container_id, title, access_state, permissions_observed_at_ms, updated_at_ms)
             VALUES ('cr-dup-null', 'ca-1', 'google_drive', 'file', 'obj-1', NULL, 'Dup.md', 'accessible', 1000, 1000)",
            "connector_resources unique with NULL container_id (M5)",
            "UNIQUE constraint failed",
        );
        assert_sql_rejected(
            tx,
            "INSERT INTO connector_resources
             (resource_id, connector_account_id, provider_kind, resource_kind, provider_object_id,
              container_id, title, access_state, permissions_observed_at_ms, updated_at_ms)
             VALUES ('cr-dup-drive', 'ca-2', 'microsoft_graph', 'file', 'item-42', 'drive-A', 'DupA.xlsx', 'accessible', 1000, 1000)",
            "connector_resources unique with same container_id (M5)",
            "UNIQUE constraint failed",
        );

        // 10. connector_resource_snapshots (E1 capture_consistency + M1/S1 immutability triggers)
        tx.execute(
            "INSERT INTO connector_resource_snapshots
             (snapshot_id, resource_id, connector_account_id, auth_generation, revision_ref, content_hash,
              extraction_version, capture_consistency, byte_count, evidence_ref, observed_at_ms)
             VALUES ('crs-1', 'cr-1', 'ca-1', 2, 'rev-1',
                     'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                     'v1', 'immutable_version_coherent', 128, 'ev-1', 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO connector_resource_snapshots
             (snapshot_id, resource_id, connector_account_id, auth_generation, revision_ref, content_hash,
              extraction_version, capture_consistency, byte_count, observed_at_ms)
             VALUES ('crs-bad', 'cr-1', 'ca-1', 2, 'rev-2',
                     'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                     'v1', 'verified', 128, 1000)",
            "connector_resource_snapshots non-canonical capture_consistency rejected (E1)",
            "CHECK constraint failed",
        );
        assert_sql_rejected(
            tx,
            "UPDATE connector_resource_snapshots SET revision_ref = 'rev-tampered' WHERE snapshot_id = 'crs-1'",
            "connector_resource_snapshots UPDATE forbidden (M1)",
            "connector_resource_snapshots rows are immutable",
        );
        assert_sql_rejected(
            tx,
            "DELETE FROM connector_resource_snapshots WHERE snapshot_id = 'crs-1'",
            "connector_resource_snapshots DELETE forbidden (M1)",
            "connector_resource_snapshots rows must never be deleted",
        );

        // 11. connector_assignments (E5 owner_type, revision_policy, strict XOR target)
        tx.execute(
            "INSERT INTO connector_assignments
             (assignment_id, connector_account_id, target_kind, resource_id, scope_descriptor_json,
              owner_type, owner_id, access_mode, revision_policy, pinned_snapshot_id, state,
              revision, created_at_ms, updated_at_ms)
             VALUES
             ('cas-1', 'ca-1', 'resource', 'cr-1', NULL, 'workflow', 'wf-v1',
              'read_snapshot_pinned', 'pinned_revision', 'crs-1', 'active', 1, 1000, 1000),
             ('cas-2', 'ca-1', 'document_scope', NULL, '{\"folder\":\"specs\"}', 'role', 'role-v1',
              'read_only', 'latest_at_activation', NULL, 'active', 1, 1000, 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO connector_assignments
             (assignment_id, connector_account_id, target_kind, resource_id, scope_descriptor_json,
              owner_type, owner_id, access_mode, revision_policy, state, revision, created_at_ms, updated_at_ms)
             VALUES ('cas-xor-both', 'ca-1', 'resource', 'cr-1', '{\"extra\":true}',
                     'project', 'proj-1', 'read_only', 'latest_at_activation', 'active', 1, 1000, 1000)",
            "connector_assignments strict XOR forbids both resource_id and scope_descriptor_json (E5)",
            "CHECK constraint failed",
        );
        assert_sql_rejected(
            tx,
            "INSERT INTO connector_assignments
             (assignment_id, connector_account_id, target_kind, resource_id, scope_descriptor_json,
              owner_type, owner_id, access_mode, revision_policy, state, revision, created_at_ms, updated_at_ms)
             VALUES ('cas-bad-revpol', 'ca-1', 'resource', 'cr-1', NULL,
                     'project', 'proj-1', 'read_only', 'latest_authorized', 'active', 1, 1000, 1000)",
            "connector_assignments legacy revision_policy rejected (E5)",
            "CHECK constraint failed",
        );

        // 12. connector_watches
        tx.execute(
            "INSERT INTO connector_watches
             (watch_id, connector_account_id, scope_json, poll_interval_s, state, revision, updated_at_ms)
             VALUES ('cw-1', 'ca-1', '{\"folder\":\"root\"}', 60, 'active', 1, 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO connector_watches
             (watch_id, connector_account_id, scope_json, poll_interval_s, state, revision, updated_at_ms)
             VALUES ('cw-bad', 'ca-1', '{}', 5, 'active', 1, 1000)",
            "connector_watches poll_interval_s out of range",
            "CHECK constraint failed",
        );

        // --- GROUPE C (F004/F016) ---
        // 13. conversations
        tx.execute(
            "INSERT INTO conversations
             (conversation_id, project_id, mission_id, subject_kind, subject_id, title, state, revision, created_at_ms, updated_at_ms)
             VALUES ('conv-1', 'proj-1', 'mission-1', 'mission', 'mission-1', 'Suivi', 'open', 1, 1000, 1000)",
            [],
        )?;

        // 14. conversation_messages (E3 + B1: only needs_processing & scheduled_invocation_id mutable)
        tx.execute(
            "INSERT INTO conversation_messages
             (message_id, conversation_id, sender_principal_id, recipient_agent_id, audience, body_text,
              attachments_json, visible_to_n2, needs_processing, causation_event_id, command_receipt_id, created_at_ms)
             VALUES ('msg-1', 'conv-1', 'p-user-1', 'agent-1', 'direct', 'Bonjour',
                     '[]', 1, 1, 'evt-1', 'rcpt-3', 1000)",
            [],
        )?;
        // Updating needs_processing and scheduled_invocation_id must succeed.
        tx.execute(
            "UPDATE conversation_messages SET needs_processing = 0, scheduled_invocation_id = 'inv-1'
             WHERE message_id = 'msg-1'",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "UPDATE conversation_messages SET body_text = 'Modifié' WHERE message_id = 'msg-1'",
            "conversation_messages body_text immutable",
            "conversation_messages content and provenance are immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE conversation_messages SET attachments_json = '[\"x\"]' WHERE message_id = 'msg-1'",
            "conversation_messages attachments_json immutable (E3/B1)",
            "conversation_messages content and provenance are immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE conversation_messages SET visible_to_n2 = 0 WHERE message_id = 'msg-1'",
            "conversation_messages visible_to_n2 immutable (E3/B1)",
            "conversation_messages content and provenance are immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE conversation_messages SET recipient_agent_id = 'agent-2' WHERE message_id = 'msg-1'",
            "conversation_messages recipient_agent_id immutable (E3/B1)",
            "conversation_messages content and provenance are immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE conversation_messages SET command_receipt_id = 'rcpt-2' WHERE message_id = 'msg-1'",
            "conversation_messages command_receipt_id immutable (E3/B1)",
            "conversation_messages content and provenance are immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE conversation_messages SET audience = 'project' WHERE message_id = 'msg-1'",
            "conversation_messages audience immutable (E3/B1)",
            "conversation_messages content and provenance are immutable",
        );
        assert_sql_rejected(
            tx,
            "DELETE FROM conversation_messages WHERE message_id = 'msg-1'",
            "conversation_messages DELETE forbidden",
            "conversation_messages rows must never be deleted",
        );

        // 15. domain_decisions (immutable)
        tx.execute(
            "INSERT INTO domain_decisions
             (decision_id, decision_kind, project_id, subject_kind, subject_id, verdict, owner_epoch,
              reviewed_revision, reason, payload_json, decided_by_principal_id, command_receipt_id, created_at_ms)
             VALUES ('dec-1', 'mission_decision', 'proj-1', 'mission', 'mission-1', 'accept', 0,
                     1, 'Critères remplis', '{}', 'p-user-1', 'rcpt-4', 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "UPDATE domain_decisions SET verdict = 'fail' WHERE decision_id = 'dec-1'",
            "domain_decisions UPDATE forbidden",
            "domain_decisions rows are immutable",
        );
        assert_sql_rejected(
            tx,
            "DELETE FROM domain_decisions WHERE decision_id = 'dec-1'",
            "domain_decisions DELETE forbidden",
            "domain_decisions rows must never be deleted",
        );

        // 16. report_snapshots (immutable)
        tx.execute(
            "INSERT INTO report_snapshots
             (report_id, project_id, subject_kind, subject_id, schema_version, boundary, as_of_stream_id,
              as_of_sequence, access_policy_revision, format, sections_json, content_hash,
              created_by_principal_id, command_receipt_id, created_at_ms)
             VALUES ('rep-1', 'proj-1', 'project', 'proj-1', 1, 'current_transactional_snapshot', 'stream-1',
                     1, 1, 'markdown', '[]',
                     'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                     'p-user-1', 'rcpt-5', 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "UPDATE report_snapshots SET format = 'json' WHERE report_id = 'rep-1'",
            "report_snapshots UPDATE forbidden",
            "report_snapshots rows are immutable",
        );
        assert_sql_rejected(
            tx,
            "DELETE FROM report_snapshots WHERE report_id = 'rep-1'",
            "report_snapshots DELETE forbidden",
            "report_snapshots rows must never be deleted",
        );

        // 17 & 18. guided_setup_drafts (M1/S1/S3) + guided_setup_validations + guided_setup_applications
        tx.execute(
            "INSERT INTO guided_setup_drafts
             (draft_id, name, project_id, template_version_id, content_hash, state, revision,
              created_by_actor, created_at_ms, saved_at_ms)
             VALUES ('gsd-1', 'Rapprochement CSV', 'proj-1', 'template.reconcile-csv@1', 'sha256:gsd1',
                     'draft', 1, 'uid:1000', 1000, 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO guided_setup_drafts
             (draft_id, name, project_id, template_version_id, content_hash, state, revision,
              applied_receipt_id, created_by_actor, created_at_ms, saved_at_ms)
             VALUES ('gsd-bad-applied', 'Sans reçu', 'proj-1', 'template.reconcile-csv@1', 'sha256:gsd2',
                     'applied', 1, NULL, 'uid:1000', 1000, 1000)",
            "guided_setup_drafts applied requires applied_receipt_id (M1)",
            "CHECK constraint failed",
        );
        tx.execute(
            "INSERT INTO guided_setup_validations
             (validation_id, draft_id, draft_revision, content_hash, template_version_id, catalogue_digest,
              status, preview_digest, command_receipt_id, validated_at_ms)
             VALUES ('gsv-1', 'gsd-1', 1, 'sha256:gsd1', 'template.reconcile-csv@1', 'sha256:cat1',
                     'valid', 'sha256:prev1', 'rcpt-6', 1001)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "UPDATE guided_setup_validations SET status = 'invalid' WHERE validation_id = 'gsv-1'",
            "guided_setup_validations UPDATE forbidden",
            "guided_setup_validations rows are immutable",
        );
        assert_sql_rejected(
            tx,
            "DELETE FROM guided_setup_validations WHERE validation_id = 'gsv-1'",
            "guided_setup_validations DELETE forbidden (S4)",
            "guided_setup_validations rows must never be deleted",
        );
        tx.execute(
            "INSERT INTO guided_setup_applications
             (application_id, draft_id, draft_revision, content_hash, validation_id, preview_digest,
              project_id, goal_id, mission_id, applied_by_principal_id, command_receipt_id, applied_at_ms)
             VALUES ('gsa-1', 'gsd-1', 1, 'sha256:gsd1', 'gsv-1', 'sha256:prev1',
                     'proj-1', 'goal-1', 'mission-1', 'p-user-1', 'rcpt-7', 1002)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO guided_setup_applications
             (application_id, draft_id, draft_revision, content_hash, validation_id, preview_digest,
              applied_by_principal_id, command_receipt_id, applied_at_ms)
             VALUES ('gsa-2', 'gsd-1', 1, 'sha256:gsd1', 'gsv-1', 'sha256:prev1',
                     'p-user-1', 'rcpt-8', 1003)",
            "guided_setup_applications unique draft_id",
            "UNIQUE constraint failed",
        );
        assert_sql_rejected(
            tx,
            "UPDATE guided_setup_applications SET preview_digest = 'sha256:tampered' WHERE application_id = 'gsa-1'",
            "guided_setup_applications UPDATE forbidden (S4)",
            "guided_setup_applications rows are immutable",
        );
        assert_sql_rejected(
            tx,
            "DELETE FROM guided_setup_applications WHERE application_id = 'gsa-1'",
            "guided_setup_applications DELETE forbidden (S4)",
            "guided_setup_applications rows must never be deleted",
        );
        // Transition draft -> applied succeeds once; subsequent mutation or delete is forbidden.
        tx.execute(
            "UPDATE guided_setup_drafts SET state = 'applied', applied_receipt_id = 'rcpt-7', revision = 2
             WHERE draft_id = 'gsd-1'",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "UPDATE guided_setup_drafts SET name = 'Muté après apply' WHERE draft_id = 'gsd-1'",
            "applied guided_setup_drafts immutable",
            "applied guided_setup_draft is immutable",
        );
        assert_sql_rejected(
            tx,
            "DELETE FROM guided_setup_drafts WHERE draft_id = 'gsd-1'",
            "applied guided_setup_drafts DELETE forbidden (M1/S1)",
            "applied guided_setup_draft cannot be deleted",
        );

        // --- GROUPE D (F006/F010/F017/F018/F019) ---
        // 19. workflow_simulations (M4/S2: validation_report_id, strict XOR, explored <= max_paths, triggers)
        tx.execute(
            "INSERT INTO workflow_simulations
             (simulation_id, project_id, draft_id, workflow_version_id, validation_report_id, source_digest,
              scenario_name, fixture_seed, max_paths, explored_paths_count, trace_json, result_status,
              command_receipt_id, created_by_actor, created_at_ms)
             VALUES ('sim-1', 'proj-1', 'wf-draft-1', NULL, 'wf-val-1', 'sha256:wfd1', 'nominal', 42, 10, 3, '[]',
                     'completed', 'rcpt-8', 'uid:1000', 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO workflow_simulations
             (simulation_id, project_id, draft_id, workflow_version_id, source_digest,
              scenario_name, fixture_seed, max_paths, explored_paths_count, trace_json, result_status,
              command_receipt_id, created_by_actor, created_at_ms)
             VALUES ('sim-both', 'proj-1', 'wf-draft-1', 'wf-v1', 'sha256:wfd1', 'nominal', 42, 10, 3, '[]',
                     'completed', 'rcpt-13', 'uid:1000', 1000)",
            "workflow_simulations strict XOR forbids both draft_id and workflow_version_id (M4)",
            "CHECK constraint failed",
        );
        assert_sql_rejected(
            tx,
            "INSERT INTO workflow_simulations
             (simulation_id, project_id, draft_id, workflow_version_id, source_digest,
              scenario_name, fixture_seed, max_paths, explored_paths_count, trace_json, result_status,
              command_receipt_id, created_by_actor, created_at_ms)
             VALUES ('sim-over', 'proj-1', 'wf-draft-1', NULL, 'sha256:wfd1', 'nominal', 42, 2, 5, '[]',
                     'completed', 'rcpt-13', 'uid:1000', 1000)",
            "workflow_simulations explored_paths_count <= max_paths (M4)",
            "CHECK constraint failed",
        );
        assert_sql_rejected(
            tx,
            "UPDATE workflow_simulations SET result_status = 'failed' WHERE simulation_id = 'sim-1'",
            "workflow_simulations UPDATE forbidden",
            "workflow_simulations rows are immutable",
        );
        assert_sql_rejected(
            tx,
            "DELETE FROM workflow_simulations WHERE simulation_id = 'sim-1'",
            "workflow_simulations DELETE forbidden (S4)",
            "workflow_simulations rows must never be deleted",
        );

        // 20. integration_publications
        tx.execute(
            "INSERT INTO integration_publications
             (publication_id, candidate_id, candidate_revision, project_id, repo_id, target_ref,
              action_id, lease_id, lease_epoch, scope_id, state, reconciliation_status,
              command_receipt_id, revision, created_at_ms, updated_at_ms)
             VALUES ('pub-1', 'cand-1', 1, 'proj-1', 'repo-1', 'refs/heads/main',
                     'act-1', 'lease-1', 1, 'scope-1', 'published', 'effect_observed',
                     'rcpt-9', 1, 1000, 1000)",
            [],
        )?;

        // 21. secret_import_sessions
        tx.execute(
            "INSERT INTO secret_import_sessions
             (import_session_id, namespace, purpose, secret_kind, target_kind, target_id,
              client_kind, state, expires_at_ms, requested_by_actor, command_receipt_id,
              revision, created_at_ms, updated_at_ms)
             VALUES ('sis-1', 'connectors', 'oauth', 'token', 'connector_account', 'ca-1',
                     'tui', 'pending', 601000, 'uid:1000', 'rcpt-10', 1, 1000, 1000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "UPDATE secret_import_sessions SET state = 'completed', secret_ref_id = NULL WHERE import_session_id = 'sis-1'",
            "secret_import_sessions completed requires secret_ref_id",
            "CHECK constraint failed",
        );
        tx.execute(
            "UPDATE secret_import_sessions SET state = 'completed', secret_ref_id = 'sec-1', revision = 2, updated_at_ms = 2000
             WHERE import_session_id = 'sis-1'",
            [],
        )?;

        // 22. recovery_reports
        tx.execute(
            "INSERT INTO recovery_reports
             (recovery_id, authority_generation, daemon_epoch, restore_id, state, inventory_coverage,
              unresolved_count, revision, started_at_ms, completed_at_ms, updated_at_ms)
             VALUES ('rec-1', 'auth-1', 1, 'rest-1', 'completed', 'complete', 0, 1, 1000, 1500, 1500)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO recovery_reports
             (recovery_id, authority_generation, daemon_epoch, state, inventory_coverage,
              unresolved_count, revision, started_at_ms, completed_at_ms, updated_at_ms)
             VALUES ('rec-bad', 'auth-1', 1, 'completed', 'complete', 0, 1, 2000, 1000, 2000)",
            "recovery_reports completed_at_ms >= started_at_ms",
            "CHECK constraint failed",
        );

        // Enrichissement automation_data_revisions (M3 triggers + parent_data_revision_id)
        // Initial attachment NULL -> eval-rep-1 is allowed.
        tx.execute(
            "UPDATE automation_data_revisions SET validation_report_id = 'eval-rep-1' WHERE data_revision_id = 'data-rev-1'",
            [],
        )?;
        // Second mutation of validation_report_id or any other field is forbidden.
        assert_sql_rejected(
            tx,
            "UPDATE automation_data_revisions SET validation_report_id = 'eval-rep-2' WHERE data_revision_id = 'data-rev-1'",
            "automation_data_revisions validation_report_id immutable once attached (M3)",
            "automation_data_revisions rows are immutable",
        );
        assert_sql_rejected(
            tx,
            "UPDATE automation_data_revisions SET row_count = 99 WHERE data_revision_id = 'data-rev-1'",
            "automation_data_revisions row_count immutable (M3)",
            "automation_data_revisions rows are immutable",
        );
        assert_sql_rejected(
            tx,
            "DELETE FROM automation_data_revisions WHERE data_revision_id = 'data-rev-1'",
            "automation_data_revisions DELETE forbidden (M3)",
            "automation_data_revisions rows must never be deleted",
        );
        tx.execute(
            "INSERT INTO automation_data_revisions
             (data_revision_id, source_binding_id, parent_data_revision_id, correction_provenance_ref,
              schema_hash, parser_profile_hash, content_hash, row_count, validation_receipt_id,
              validation_report_id, created_at_ms)
             VALUES ('data-rev-2', 'sb-1', 'data-rev-1', 'corr-ref-1', 'sha256:sh1', 'sha256:pp1',
                     'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                     10, 'rcpt-1', 'eval-rep-1', 2000)",
            [],
        )?;
        assert_sql_rejected(
            tx,
            "INSERT INTO automation_data_revisions
             (data_revision_id, source_binding_id, parent_data_revision_id,
              schema_hash, parser_profile_hash, content_hash, row_count, validation_receipt_id, created_at_ms)
             VALUES ('data-rev-self', 'sb-1', 'data-rev-self', 'sha256:sh1', 'sha256:pp1',
                     'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                     1, 'rcpt-1', 2000)",
            "automation_data_revisions self-parent forbidden",
            "CHECK constraint failed",
        );

        // 23. automation_drafts
        tx.execute(
            "INSERT INTO automation_drafts
             (draft_id, project_id, entry_id, origin_kind, source_automation_version_id,
              discovery_receipt_id, design_invocation_id, content_hash, validation_report_id,
              state, revision, created_by_principal_id, created_at_ms, updated_at_ms)
             VALUES ('ad-1', 'proj-1', 'auto-1', 'repair', 'auto-v1', 'disc-1', 'inv-1',
                     'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                     'eval-rep-1', 'draft', 1, 'p-user-1', 1000, 1000)",
            [],
        )?;

        // 24. automation_evaluations
        assert_sql_rejected(
            tx,
            "INSERT INTO automation_evaluations
             (evaluation_id, draft_id, draft_revision, candidate_content_hash, qualification_workflow_version_id,
              evaluation_run_id, data_revision_id, automation_mode, model_policy, target_category, target_ref,
              model_dispatch_count, state, command_receipt_id, revision, created_at_ms)
             VALUES ('aeval-bad', 'ad-1', 1,
                     'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                     'wf-qual-1', 'run-eval-1', 'data-rev-2', 'replay', 'forbidden', 'fixture', 'fix://1',
                     1, 'passed', 'rcpt-12', 1, 1000)",
            "automation_evaluations replay forbids model_dispatch_count > 0",
            "CHECK constraint failed",
        );
        tx.execute(
            "INSERT INTO automation_evaluations
             (evaluation_id, draft_id, draft_revision, candidate_content_hash, qualification_workflow_version_id,
              evaluation_run_id, data_revision_id, automation_mode, model_policy, target_category, target_ref,
              evaluation_report_id, model_dispatch_count, state, command_receipt_id, revision, created_at_ms)
             VALUES ('aeval-1', 'ad-1', 1,
                     'sha256:0000000000000000000000000000000000000000000000000000000000000001',
                     'wf-qual-1', 'run-eval-1', 'data-rev-2', 'replay', 'forbidden', 'fixture', 'fix://1',
                     'eval-rep-1', 0, 'passed', 'rcpt-11', 1, 1000)",
            [],
        )?;

        // 25. supervision_checkpoints (E6 + M6: workflow_runs FK allowing evaluation runs + unknown => safe_to_continue=0)
        assert_sql_rejected(
            tx,
            "INSERT INTO supervision_checkpoints
             (checkpoint_id, run_id, step_id, checkpoint_name, ordinal, observation_status, safe_to_continue,
              effect_state, observation_evidence_id, supervisor_invocation_id, decision, state, revision, created_at_ms)
             VALUES ('sc-bad-unknown-safe', 'run-1', 'step-1', 'cp-1', 1, 'unknown', 1, 'outcome_unknown',
                     'ev-1', 'inv-1', NULL, 'open', 1, 1000)",
            "supervision_checkpoints forbids unknown with safe_to_continue = 1 (E6/M6)",
            "CHECK constraint failed",
        );
        assert_sql_rejected(
            tx,
            "INSERT INTO supervision_checkpoints
             (checkpoint_id, run_id, step_id, checkpoint_name, ordinal, observation_status, safe_to_continue,
              effect_state, observation_evidence_id, supervisor_invocation_id, decision, state, revision, created_at_ms)
             VALUES ('sc-bad-continue', 'run-1', 'step-1', 'cp-1', 1, 'unknown', 0, 'outcome_unknown',
                     'ev-1', 'inv-1', 'continue', 'decided', 1, 1000)",
            "supervision_checkpoints forbids continue when safe_to_continue = 0 (E6/M6)",
            "CHECK constraint failed",
        );
        tx.execute(
            "INSERT INTO supervision_checkpoints
             (checkpoint_id, run_id, step_id, checkpoint_name, ordinal, observation_status, safe_to_continue,
              effect_state, observation_evidence_id, supervisor_invocation_id, decision, decision_reason,
              state, revision, created_at_ms, decided_at_ms)
             VALUES
             ('sc-1', 'run-1', 'step-1', 'cp-1', 1, 'unknown', 0, 'outcome_unknown',
              'ev-1', 'inv-1', 'escalate', 'Effet non confirmé', 'blocked', 1, 1000, 1010),
             ('sc-eval-1', 'run-eval-1', 'step-eval-1', 'cp-eval-1', 1, 'observed', 1, 'observed_success',
              'ev-1', 'inv-1', 'continue', 'Qualification supervisée conforme', 'decided', 1, 1000, 1010)",
            [],
        )?;

        // Aucune violation de clé étrangère sur l'ensemble des 138 tables.
        let fk_violations: usize = tx
            .prepare("PRAGMA foreign_key_check")?
            .query_map([], |_| Ok(()))?
            .count();
        assert_eq!(fk_violations, 0);

        Ok(())
    })?;

    store.shutdown()?;
    Ok(())
}

#[test]
fn t_v1_schema_complete_aggregate_kinds_all_variants_round_trip() {
    let canonical_variants = [
        (AggregateKind::Daemon, "daemon"),
        (AggregateKind::Project, "project"),
        (AggregateKind::Goal, "goal"),
        (AggregateKind::Mission, "mission"),
        (AggregateKind::WorkflowRun, "workflow_run"),
        (AggregateKind::Task, "task"),
        (AggregateKind::Agent, "agent"),
        (AggregateKind::Invocation, "invocation"),
        (AggregateKind::Action, "action"),
        (AggregateKind::Settings, "settings"),
        (AggregateKind::SecurityPolicy, "security_policy"),
        (AggregateKind::GuardConfig, "guard_config"),
        (AggregateKind::SubjectSuspension, "subject_suspension"),
        (AggregateKind::SecretReference, "secret_reference"),
        (AggregateKind::Alert, "alert"),
        (AggregateKind::ApprovalResolution, "approval_resolution"),
        (AggregateKind::RetentionPurge, "retention_purge"),
        (AggregateKind::BackupJob, "backup_job"),
        (AggregateKind::ProviderProbe, "provider_probe"),
        (AggregateKind::ProviderProfile, "provider_profile"),
        (
            AggregateKind::ProviderServiceLaunch,
            "provider_service_launch",
        ),
        (AggregateKind::TerminalAllocation, "terminal_allocation"),
        (AggregateKind::TerminalControl, "terminal_control"),
        (
            AggregateKind::TerminalControlIntent,
            "terminal_control_intent",
        ),
        (AggregateKind::TerminalInputIntent, "terminal_input_intent"),
        (AggregateKind::WorkflowDraft, "workflow_draft"),
        (
            AggregateKind::WorkflowValidationReport,
            "workflow_validation_report",
        ),
        (AggregateKind::WorkflowVersion, "workflow_version"),
        (AggregateKind::DiscoveryIntent, "discovery_intent"),
        (AggregateKind::DiscoveryQuery, "discovery_query"),
        (AggregateKind::DiscoveryReceipt, "discovery_receipt"),
        (AggregateKind::IntegrationAttempt, "integration_attempt"),
        (AggregateKind::ConnectorAccount, "connector_account"),
        (AggregateKind::ConnectorConnection, "connector_connection"),
        (AggregateKind::ConnectorAssignment, "connector_assignment"),
        (AggregateKind::ConnectorWatch, "connector_watch"),
        (AggregateKind::Conversation, "conversation"),
        (AggregateKind::DomainDecision, "domain_decision"),
        (AggregateKind::ReportSnapshot, "report_snapshot"),
        (AggregateKind::GuidedSetupDraft, "guided_setup_draft"),
        (AggregateKind::WorkflowSimulation, "workflow_simulation"),
        (
            AggregateKind::IntegrationPublication,
            "integration_publication",
        ),
        (AggregateKind::SecretImportSession, "secret_import_session"),
        (AggregateKind::RecoveryReport, "recovery_report"),
        (AggregateKind::AutomationDraft, "automation_draft"),
        (AggregateKind::AutomationEvaluation, "automation_evaluation"),
        (
            AggregateKind::SupervisionCheckpoint,
            "supervision_checkpoint",
        ),
        (AggregateKind::DependencyEdge, "dependency_edge"),
        (AggregateKind::Workspace, "workspace"),
        (AggregateKind::IndexGeneration, "index_generation"),
        (AggregateKind::SourceSnapshot, "source_snapshot"),
        // M8 — agrégats complémentaires Wave 2C/2D/2F
        (AggregateKind::RegistryDraft, "registry_draft"),
        (AggregateKind::RegistryVersion, "registry_version"),
        (AggregateKind::EvaluationReport, "evaluation_report"),
        (AggregateKind::AutomationVersion, "automation_version"),
        (
            AggregateKind::AutomationDataRevision,
            "automation_data_revision",
        ),
        (AggregateKind::Worktree, "worktree"),
        (AggregateKind::Process, "process"),
        (AggregateKind::Session, "session"),
        (AggregateKind::ConnectorResource, "connector_resource"),
        (AggregateKind::ArtifactExport, "artifact_export"),
        (AggregateKind::RestoreRequest, "restore_request"),
    ];

    let mut seen = BTreeSet::new();
    for (kind, canonical) in canonical_variants {
        assert_eq!(kind.as_str(), canonical);
        assert_eq!(AggregateKind::from_str(canonical), Ok(kind));
        assert!(seen.insert(canonical), "doublon AggregateKind: {canonical}");
    }
    assert_eq!(seen.len(), 62);
    assert_eq!(AggregateKind::GenericRun.as_str(), "workflow_run");
    assert_eq!(
        AggregateKind::from_str(AggregateKind::GenericRun.as_str()),
        Ok(AggregateKind::WorkflowRun)
    );
    assert!(AggregateKind::from_str("unknown_aggregate_kind").is_err());
}
