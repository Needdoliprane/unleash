-- SPDX-License-Identifier: Apache-2.0
-- Schéma SQLite courant (REQ-PERSIST-005, schéma 38, ADR-23) : catalogue V1 complet (138 tables STRICT).
-- Inclut le socle M2/M3/M4, les tables V1 F004/F006/F008/F009/F010/F013/F016/F017/F018/F019
-- et les enrichissements ADR-23 de `guided_setup_drafts` et `automation_data_revisions`.

CREATE TABLE action_dispatches (
    dispatch_id TEXT PRIMARY KEY,
    action_id TEXT NOT NULL REFERENCES actions(action_id),
    ordinal INTEGER NOT NULL CHECK (ordinal >= 1),
    adapter_id TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    provider_request_id TEXT,
    started_at_ms INTEGER NOT NULL,
    ended_at_ms INTEGER,
    transport_state TEXT NOT NULL,
    receipt_hash TEXT,
    UNIQUE (action_id, ordinal)
) STRICT;

CREATE TABLE actions (
    action_id TEXT PRIMARY KEY,
    origin_kind TEXT NOT NULL CHECK (origin_kind IN ('invocation', 'replay', 'control_plane')),
    control_principal_id TEXT REFERENCES principals(principal_id),
    run_id TEXT REFERENCES workflow_runs(run_id),
    step_id TEXT REFERENCES step_instances(step_id),
    invocation_id TEXT REFERENCES invocations(invocation_id),
    attempt_id TEXT REFERENCES invocation_attempts(attempt_id),
    replay_worker_id TEXT,
    action_type TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    authorization_ref TEXT,
    policy_revision INTEGER NOT NULL CHECK (policy_revision >= 0),
    resource_lease_id TEXT REFERENCES resource_leases(lease_id),
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK (daemon_epoch >= 0),
    fence INTEGER NOT NULL CHECK (fence >= 0),
    state TEXT NOT NULL CHECK (state IN ('prepared', 'authorizing', 'approval_required', 'authorized', 'denied', 'dispatching', 'in_flight', 'observed_success', 'observed_failure', 'outcome_unknown', 'cancel_requested', 'cancelled')),
    reconcile_strategy TEXT NOT NULL CHECK (reconcile_strategy IN ('read_only_retryable', 'local_compare_and_set', 'provider_idempotency', 'observe_then_decide', 'manual_reconciliation')),
    provider_idempotency_key TEXT,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL, project_id TEXT, scope_key TEXT, approval_scope TEXT, subject_kind TEXT, subject_id TEXT, reconciliation_status TEXT, disposition TEXT, disposition_reason TEXT, disposition_evidence_ref TEXT, disposition_receipt_id TEXT, disposition_decided_by TEXT, disposition_decided_at_ms INTEGER, updated_at_ms INTEGER NOT NULL DEFAULT 0,
    CHECK ((origin_kind = 'invocation' AND invocation_id IS NOT NULL AND attempt_id IS NOT NULL AND replay_worker_id IS NULL AND control_principal_id IS NULL)
        OR (origin_kind = 'replay' AND replay_worker_id IS NOT NULL AND run_id IS NOT NULL AND step_id IS NOT NULL AND invocation_id IS NULL AND attempt_id IS NULL AND control_principal_id IS NULL)
        OR (origin_kind = 'control_plane' AND control_principal_id IS NOT NULL AND invocation_id IS NULL AND attempt_id IS NULL AND replay_worker_id IS NULL)),
    CHECK (state NOT IN ('prepared', 'authorizing', 'approval_required') OR authorization_ref IS NULL)
) STRICT;

CREATE TABLE admission_eligibility_observations(observation_seq INTEGER PRIMARY KEY AUTOINCREMENT,evidence_id TEXT NOT NULL UNIQUE REFERENCES evidence(evidence_id),valid_until_ms INTEGER NOT NULL,urgency TEXT NOT NULL CHECK(urgency IN ('ordinary','urgent_control'))) STRICT;

CREATE TABLE admission_observation_clock(singleton INTEGER PRIMARY KEY CHECK(singleton=1),revision INTEGER NOT NULL CHECK(revision>=0)) STRICT;

CREATE TABLE admission_source_clock(singleton INTEGER PRIMARY KEY CHECK(singleton=1),revision INTEGER NOT NULL CHECK(revision>=0)) STRICT;

CREATE TABLE agents (
    agent_id TEXT PRIMARY KEY,
    level TEXT NOT NULL CHECK (level IN ('N', 'N+1', 'N+2')),
    organization_parent_id TEXT REFERENCES agents(agent_id),
    created_by_agent_id TEXT REFERENCES agents(agent_id),
    project_id TEXT REFERENCES projects(project_id),
    state TEXT NOT NULL CHECK (state IN ('dormant', 'eligible', 'active', 'blocked', 'paused', 'retired')),
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;

CREATE TABLE alerts (
    alert_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    severity TEXT NOT NULL CHECK (severity IN ('info', 'warning', 'error', 'blocking')),
    state TEXT NOT NULL CHECK (state IN ('active', 'acknowledged', 'resolved', 'superseded')),
    blocking INTEGER NOT NULL DEFAULT 0 CHECK (blocking IN (0, 1)),
    project_id TEXT REFERENCES projects(project_id) ON DELETE CASCADE,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    reason_code TEXT,
    evidence_ref TEXT,
    allowed_operations_json TEXT NOT NULL DEFAULT '[]',
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER
) STRICT;

CREATE TABLE approval_resolutions (
    resolution_id TEXT PRIMARY KEY,
    action_id TEXT NOT NULL REFERENCES actions(action_id) ON DELETE CASCADE,
    approval_scope TEXT NOT NULL,
    payload_digest TEXT NOT NULL CHECK (length(payload_digest) = 71 AND substr(payload_digest, 1, 7) = 'sha256:'),
    decision TEXT NOT NULL CHECK (decision IN ('approve', 'deny')),
    reason TEXT NOT NULL,
    decided_by_actor TEXT NOT NULL,
    decider_kind TEXT NOT NULL CHECK (decider_kind IN ('human_operator', 'policy_admin')),
    action_revision_before INTEGER NOT NULL CHECK (action_revision_before >= 0),
    action_revision_after INTEGER NOT NULL CHECK (action_revision_after > action_revision_before),
    command_receipt_id TEXT NOT NULL REFERENCES command_receipts(receipt_id) ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE automation_data_revisions (
    data_revision_id TEXT PRIMARY KEY,
    source_binding_id TEXT NOT NULL REFERENCES source_bindings(source_binding_id),
    parent_data_revision_id TEXT REFERENCES automation_data_revisions(data_revision_id),
    correction_provenance_ref TEXT,
    schema_hash TEXT NOT NULL,
    parser_profile_hash TEXT NOT NULL,
    content_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    row_count INTEGER NOT NULL CHECK (row_count >= 0),
    validation_receipt_id TEXT NOT NULL REFERENCES command_receipts(receipt_id),
    validation_report_id TEXT REFERENCES evaluation_reports(evaluation_report_id),
    created_at_ms INTEGER NOT NULL,
    CHECK (parent_data_revision_id IS NULL OR parent_data_revision_id != data_revision_id)
) STRICT;

CREATE TABLE automation_runs (
    run_id TEXT PRIMARY KEY REFERENCES workflow_runs(run_id),
    automation_version_id TEXT NOT NULL,
    data_revision_id TEXT NOT NULL REFERENCES automation_data_revisions(data_revision_id),
    automation_mode TEXT NOT NULL CHECK (automation_mode IN ('replay', 'supervised')),
    model_policy TEXT NOT NULL CHECK (model_policy IN ('forbidden', 'allowed_bounded')),
    driver_manifest_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    FOREIGN KEY (automation_version_id, automation_mode)
        REFERENCES automation_version_modes(automation_version_id, automation_mode),
    CHECK ((automation_mode = 'replay' AND model_policy = 'forbidden')
        OR (automation_mode = 'supervised' AND model_policy = 'allowed_bounded'))
) STRICT;

CREATE TABLE automation_version_modes (
    automation_version_id TEXT NOT NULL REFERENCES automation_versions(automation_version_id),
    automation_mode TEXT NOT NULL CHECK (automation_mode IN ('replay', 'supervised')),
    workflow_version_id TEXT NOT NULL REFERENCES workflow_versions(workflow_version_id),
    model_policy TEXT NOT NULL CHECK (model_policy IN ('forbidden', 'allowed_bounded')),
    driver_manifest_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    contract_manifest_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    PRIMARY KEY (automation_version_id, automation_mode),
    CHECK ((automation_mode = 'replay' AND model_policy = 'forbidden')
        OR (automation_mode = 'supervised' AND model_policy = 'allowed_bounded'))
) STRICT;

CREATE TABLE automation_versions (
    automation_version_id TEXT PRIMARY KEY,
    registry_version_id TEXT NOT NULL REFERENCES registry_versions(registry_version_id),
    parameter_schema_hash TEXT NOT NULL,
    content_hash TEXT NOT NULL REFERENCES object_records(object_hash)
) STRICT;

CREATE TABLE backup_jobs (
    backup_id TEXT PRIMARY KEY,
    state TEXT NOT NULL CHECK (state IN ('preparing', 'copying', 'verifying', 'complete', 'cleanup_pending', 'aborted')),
    source_authority_generation TEXT NOT NULL,
    snapshot_stream_id TEXT,
    snapshot_sequence INTEGER,
    manifest_object_hash TEXT REFERENCES object_records(object_hash),
    coverage TEXT NOT NULL,
    destination_path TEXT,
    retention_tier TEXT NOT NULL DEFAULT 'manual' CHECK (retention_tier IN ('daily', 'weekly', 'manual')),
    created_at_ms INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;

CREATE TABLE "backup_requests" (
    backup_id TEXT PRIMARY KEY,
    receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    action_id TEXT NOT NULL UNIQUE,
    actor_id TEXT NOT NULL,
    principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK (daemon_epoch >= 0),
    scope_revision INTEGER NOT NULL CHECK (scope_revision >= 0),
    policy_revision INTEGER NOT NULL CHECK (policy_revision >= 0),
    destination_path TEXT NOT NULL,
    payload_digest TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('reserved','claimed','executing','completed','blocked')),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    dispatch_id TEXT UNIQUE REFERENCES action_dispatches(dispatch_id),
    barrier_pin_id TEXT UNIQUE REFERENCES object_pins(pin_id),
    manifest_digest TEXT,
    manifest_json TEXT,
    created_at_ms INTEGER NOT NULL,
    block_reason TEXT CHECK (block_reason IS NULL OR block_reason IN ('guard_profile_unavailable','isolation_profile_unavailable','authorization_denied','policy_changed','preflight_failed')),
    CHECK ((state IN ('executing','completed') AND dispatch_id IS NOT NULL AND barrier_pin_id IS NOT NULL) OR state NOT IN ('executing','completed')),
    CHECK (state != 'completed' OR (manifest_digest IS NOT NULL AND manifest_json IS NOT NULL))
) STRICT;

CREATE TABLE broker_dispatches (
    dispatch_id TEXT PRIMARY KEY REFERENCES action_dispatches(dispatch_id),
    action_id TEXT NOT NULL UNIQUE REFERENCES broker_intents(action_id),
    evaluation_id TEXT NOT NULL REFERENCES broker_evaluations(evaluation_id),
    decision_json TEXT NOT NULL,
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL,
    fence INTEGER NOT NULL
) STRICT;

CREATE TABLE broker_evaluations (
    evaluation_id TEXT PRIMARY KEY,
    action_id TEXT NOT NULL REFERENCES broker_intents(action_id),
    previous_evaluation_id TEXT UNIQUE REFERENCES broker_evaluations(evaluation_id),
    ordinal INTEGER NOT NULL CHECK (ordinal >= 1),
    policy_snapshot_json TEXT NOT NULL,
    policy_snapshot_hash TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('authorizing','authorized','approval_required','denied','retryable')),
    retry_not_before_ms INTEGER,
    UNIQUE (action_id, ordinal)
) STRICT;

CREATE TABLE broker_intents (
    action_id TEXT PRIMARY KEY REFERENCES actions(action_id),
    intent_digest TEXT NOT NULL,
    intent_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE broker_phase_records (
    action_id TEXT NOT NULL REFERENCES broker_intents(action_id),
    evaluation_id TEXT NOT NULL REFERENCES broker_evaluations(evaluation_id),
    phase_key TEXT NOT NULL,
    phase_json TEXT NOT NULL,
    phase_digest TEXT NOT NULL,
    action_revision INTEGER NOT NULL CHECK (action_revision >= 1),
    event_id TEXT NOT NULL REFERENCES events(event_id),
    event_sequence INTEGER NOT NULL REFERENCES events(sequence),
    PRIMARY KEY (action_id,evaluation_id,phase_key)
) STRICT;

CREATE TABLE budget_accounts (
    account_id TEXT PRIMARY KEY,
    scope_type TEXT NOT NULL CHECK (scope_type IN ('global', 'project', 'provider')),
    scope_id TEXT NOT NULL,
    currency TEXT NOT NULL,
    limit_micros INTEGER NOT NULL CHECK (limit_micros >= 0),
    spent_micros INTEGER NOT NULL CHECK (spent_micros >= 0),
    reserved_micros INTEGER NOT NULL CHECK (reserved_micros >= 0),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    UNIQUE (scope_type, scope_id, currency)
) STRICT;

CREATE TABLE budget_reservations (
    reservation_id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES budget_accounts(account_id),
    action_id TEXT NOT NULL REFERENCES actions(action_id),
    reserved_micros INTEGER NOT NULL CHECK (reserved_micros >= 0),
    settled_micros INTEGER CHECK (settled_micros IS NULL OR settled_micros >= 0),
    state TEXT NOT NULL CHECK (state IN ('held', 'unknown', 'settled', 'released')),
    pricing_version TEXT NOT NULL,
    max_request_hash TEXT NOT NULL,
    UNIQUE (account_id, action_id)
) STRICT;

CREATE TABLE capacity_pools (
    pool_id TEXT PRIMARY KEY,
    pool_kind TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    unit TEXT NOT NULL,
    requested_limit INTEGER NOT NULL CHECK (requested_limit >= 0),
    effective_limit INTEGER NOT NULL CHECK (effective_limit >= 0),
    admissions_frozen INTEGER NOT NULL CHECK (admissions_frozen IN (0, 1)),
    hard_limit INTEGER NOT NULL CHECK (hard_limit >= 1),
    control_reserve_mode TEXT CHECK (control_reserve_mode IS NULL OR control_reserve_mode IN ('soft', 'hard')),
    control_reserved_units INTEGER,
    control_burst_limit INTEGER,
    checkpoint_escalation_s INTEGER,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    UNIQUE (pool_kind, scope_key, unit),
    CHECK (requested_limit <= hard_limit AND effective_limit <= hard_limit),
    CHECK ((pool_kind = 'execution' AND hard_limit = 50 AND requested_limit BETWEEN 1 AND 50 AND effective_limit BETWEEN 1 AND 50 AND control_reserve_mode IS NOT NULL AND control_reserved_units IS NOT NULL AND control_burst_limit >= 1 AND checkpoint_escalation_s BETWEEN 10 AND 600)
        OR (pool_kind != 'execution' AND control_reserve_mode IS NULL AND control_reserved_units IS NULL AND control_burst_limit IS NULL AND checkpoint_escalation_s IS NULL))
) STRICT;

CREATE TABLE capacity_reservations (
    reservation_id TEXT PRIMARY KEY,
    pool_id TEXT NOT NULL REFERENCES capacity_pools(pool_id),
    owner_type TEXT NOT NULL CHECK (owner_type IN ('agent_invocation', 'replay_worker', 'provider_probe', 'run', 'process', 'terminal', 'browser_context')),
    owner_id TEXT NOT NULL,
    admission_class TEXT CHECK (admission_class IS NULL OR admission_class IN ('control', 'work')),
    amount INTEGER NOT NULL CHECK (amount > 0),
    state TEXT NOT NULL CHECK (state IN ('held', 'reconciling', 'released')),
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK (daemon_epoch >= 0),
    created_at_ms INTEGER NOT NULL,
    released_at_ms INTEGER
) STRICT;

CREATE TABLE command_receipts (
    actor_id TEXT NOT NULL,
    command_id TEXT NOT NULL,
    authority_generation TEXT NOT NULL,
    receipt_id TEXT NOT NULL UNIQUE,
    request_id TEXT NOT NULL,
    command_type TEXT NOT NULL,
    command_digest TEXT NOT NULL,
    aggregate_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('accepted', 'completed', 'blocked', 'rejected')),
    response_state TEXT NOT NULL CHECK (response_state IN ('full', 'tombstone')),
    response_json TEXT,
    response_retained_until_ms INTEGER NOT NULL,
    first_event_seq INTEGER,
    last_event_seq INTEGER,
    committed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (actor_id, command_id),
    CHECK ((response_state = 'full' AND response_json IS NOT NULL) OR (response_state = 'tombstone' AND response_json IS NULL))
) STRICT;

CREATE TABLE context_manifests (
    manifest_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    parent_manifest_id TEXT REFERENCES context_manifests(manifest_id),
    base_session_revision INTEGER NOT NULL CHECK (base_session_revision >= 0),
    content_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    schema_version INTEGER NOT NULL CHECK (schema_version >= 1),
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE daemon_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    owner_uid INTEGER NOT NULL CHECK (owner_uid >= 0),
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK (daemon_epoch >= 0),
    daemon_instance_id TEXT NOT NULL,
    boot_identity TEXT NOT NULL,
    stream_id TEXT NOT NULL,
    schema_version INTEGER NOT NULL CHECK (schema_version >= 1),
    mode TEXT NOT NULL CHECK (mode IN ('starting', 'recovering', 'ready', 'degraded', 'read_only_recovery', 'draining', 'stopped')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    started_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE decision_chains (
    decision_chain_id TEXT PRIMARY KEY,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    category TEXT NOT NULL,
    parent_chain_id TEXT REFERENCES decision_chains(decision_chain_id),
    policy_version TEXT NOT NULL,
    consecutive_turns INTEGER NOT NULL CHECK (consecutive_turns >= 0),
    cumulative_turns INTEGER NOT NULL CHECK (cumulative_turns >= 0),
    reserved_turns INTEGER NOT NULL CHECK (reserved_turns >= 0),
    last_progress_event_id TEXT REFERENCES events(event_id),
    state TEXT NOT NULL CHECK (state IN ('open', 'stalled', 'closed')),
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;

CREATE TABLE decision_chain_turns (
    decision_chain_id TEXT NOT NULL REFERENCES decision_chains(decision_chain_id),
    invocation_id TEXT NOT NULL,
    event_sequence INTEGER NOT NULL REFERENCES events(sequence),
    cumulative_cost_micros TEXT NOT NULL,
    PRIMARY KEY (decision_chain_id, invocation_id),
    UNIQUE (decision_chain_id, event_sequence)
) STRICT;

CREATE TABLE discovery_queries (
 query_id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES projects(project_id),
 project_revision INTEGER NOT NULL CHECK(project_revision >= 0),
 intent_id TEXT NOT NULL REFERENCES work_intents(intent_id),
 intent_revision INTEGER NOT NULL CHECK(intent_revision BETWEEN 1 AND 9007199254740991),
 mission_id TEXT REFERENCES missions(mission_id),
 mission_revision INTEGER CHECK(mission_revision >= 0),
 command_id TEXT NOT NULL,
 owner_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
 authority_generation TEXT NOT NULL,
 command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 request_json TEXT NOT NULL CHECK(json_valid(request_json) AND json_type(request_json) = 'object'),
 page_json TEXT NOT NULL CHECK(json_valid(page_json) AND json_type(page_json) = 'object'),
 coverage_ref TEXT NOT NULL CHECK(length(coverage_ref) > 0),
 catalog_revision INTEGER NOT NULL CHECK(catalog_revision BETWEEN 0 AND 9007199254740991),
 observed_at_ms INTEGER NOT NULL,
 CHECK((mission_id IS NULL) = (mission_revision IS NULL)),
 CHECK(query_id != intent_id)
) STRICT;

CREATE TABLE discovery_query_access_observations (
    query_id TEXT PRIMARY KEY REFERENCES discovery_queries(query_id) ON DELETE CASCADE,
    actor_suspensions_json TEXT NOT NULL
        CHECK (json_valid(actor_suspensions_json) AND json_type(actor_suspensions_json) = 'array')
) STRICT;

CREATE TABLE discovery_receipt_details (
    discovery_receipt_id TEXT PRIMARY KEY REFERENCES discovery_receipts(discovery_receipt_id),
    decision_id TEXT NOT NULL UNIQUE,
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    query_id TEXT NOT NULL REFERENCES discovery_query_access_observations(query_id),
    owner_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    object_generation INTEGER NOT NULL CHECK (object_generation >= 1),
    valid_until_ms INTEGER NOT NULL,
    CHECK (discovery_receipt_id != command_receipt_id AND decision_id != query_id)
) STRICT;

CREATE TABLE discovery_receipts (
    discovery_receipt_id TEXT PRIMARY KEY,
    authority_generation TEXT NOT NULL,
    decision TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE effective_bundles (
    bundle_hash TEXT PRIMARY KEY,
    schema_version INTEGER NOT NULL CHECK (schema_version >= 1),
    role_version_id TEXT NOT NULL,
    workflow_version_id TEXT REFERENCES workflow_versions(workflow_version_id),
    requested_model_profile_version_id TEXT NOT NULL,
    allowed_model_policy_hash TEXT NOT NULL,
    initial_context_manifest_id TEXT NOT NULL REFERENCES context_manifests(manifest_id),
    scope_id TEXT NOT NULL,
    scope_revision INTEGER NOT NULL CHECK (scope_revision >= 0),
    content_object_hash TEXT NOT NULL REFERENCES object_records(object_hash)
) STRICT;

CREATE TABLE evaluation_reports (
    evaluation_report_id TEXT PRIMARY KEY,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    required_checks TEXT NOT NULL,
    judge_policy TEXT NOT NULL,
    result TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE events (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    stream_id TEXT NOT NULL,
    aggregate_type TEXT NOT NULL,
    aggregate_id TEXT NOT NULL,
    aggregate_revision INTEGER NOT NULL CHECK (aggregate_revision >= 1),
    event_ordinal INTEGER NOT NULL CHECK (event_ordinal >= 0),
    event_type TEXT NOT NULL,
    schema_version INTEGER NOT NULL CHECK (schema_version = 1),
    project_id TEXT,
    actor_ref TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    occurred_at_ms INTEGER NOT NULL,
    recorded_at_ms INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    payload_state TEXT NOT NULL CHECK (payload_state IN ('full', 'tombstone')),
    payload_hash TEXT NOT NULL,
    sensitivity TEXT NOT NULL CHECK (sensitivity IN ('public', 'project', 'confidential', 'restricted')),
    command_actor_id TEXT,
    command_id TEXT,
    causation_kind TEXT NOT NULL CHECK (causation_kind IN ('command', 'event', 'action', 'timer', 'external')),
    causation_id TEXT NOT NULL,
    causation_receipt_id TEXT,
    correlation_id TEXT NOT NULL,
    UNIQUE (aggregate_type, aggregate_id, aggregate_revision, event_ordinal),
    CHECK ((command_actor_id IS NULL AND command_id IS NULL) OR (command_actor_id IS NOT NULL AND command_id IS NOT NULL)),
    CHECK ((causation_kind = 'command' AND causation_receipt_id IS NOT NULL AND causation_id = causation_receipt_id) OR (causation_kind != 'command' AND causation_receipt_id IS NULL)),
    FOREIGN KEY (command_actor_id, command_id) REFERENCES command_receipts(actor_id, command_id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (causation_receipt_id) REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED
) STRICT;

CREATE TABLE evidence (
    evidence_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('observation', 'claim', 'judgment')),
    action_id TEXT REFERENCES actions(action_id),
    run_id TEXT REFERENCES workflow_runs(run_id),
    snapshot_ref TEXT,
    object_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    producer_id TEXT NOT NULL,
    observed_at_ms INTEGER NOT NULL,
    schema_version INTEGER NOT NULL CHECK (schema_version >= 1),
    supersedes_id TEXT REFERENCES evidence(evidence_id),
    availability TEXT NOT NULL CHECK (availability IN ('available', 'purged', 'unavailable'))
) STRICT;

CREATE TABLE execution_checkpoint_observations(reservation_id TEXT PRIMARY KEY REFERENCES capacity_reservations(reservation_id),observation_json TEXT NOT NULL,recorded_at_ms INTEGER NOT NULL) STRICT;

CREATE TABLE execution_checkpoint_requests(reservation_id TEXT PRIMARY KEY REFERENCES capacity_reservations(reservation_id),waiting_control TEXT NOT NULL REFERENCES invocations(invocation_id),requested_at_ms INTEGER NOT NULL,authority_generation TEXT NOT NULL,daemon_epoch INTEGER NOT NULL) STRICT;

CREATE TABLE execution_fairness(pool_id TEXT NOT NULL REFERENCES capacity_pools(pool_id),project_key TEXT NOT NULL,deficit INTEGER NOT NULL,PRIMARY KEY(pool_id,project_key)) STRICT;

CREATE TABLE execution_reservation_owners (
    reservation_id TEXT PRIMARY KEY REFERENCES capacity_reservations(reservation_id),
    invocation_id TEXT REFERENCES invocations(invocation_id),
    attempt_id TEXT REFERENCES invocation_attempts(attempt_id),
    replay_worker_id TEXT REFERENCES replay_workers(replay_worker_id),
    provider_probe_id TEXT REFERENCES provider_probes(probe_id),
    CHECK (((invocation_id IS NOT NULL) + (replay_worker_id IS NOT NULL) + (provider_probe_id IS NOT NULL)) = 1),
    CHECK (attempt_id IS NULL OR invocation_id IS NOT NULL)
) STRICT;

CREATE TABLE execution_scheduler_state(pool_id TEXT PRIMARY KEY REFERENCES capacity_pools(pool_id),consecutive_controls INTEGER NOT NULL DEFAULT 0 CHECK(consecutive_controls>=0)) STRICT;

CREATE TABLE for_each_cursors (
    step_id TEXT NOT NULL REFERENCES step_instances(step_id),
    loop_id TEXT NOT NULL DEFAULT '',
    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id),
    data_digest TEXT NOT NULL,
    data_revision_ref TEXT,
    item_count INTEGER NOT NULL CHECK (item_count >= 0),
    next_index INTEGER NOT NULL CHECK (next_index >= 0),
    batch_start INTEGER NOT NULL CHECK (batch_start >= 0),
    phase TEXT NOT NULL CHECK (phase IN ('body', 'after_batch')),
    item_results_ref TEXT,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    PRIMARY KEY (step_id, loop_id),
    CHECK (0 <= batch_start AND batch_start <= next_index AND next_index <= item_count)
) STRICT;

CREATE TABLE goals (
    goal_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    owner_kind TEXT NOT NULL CHECK (owner_kind IN ('user', 'agent')),
    owner_user_id TEXT REFERENCES principals(principal_id),
    owner_agent_id TEXT REFERENCES agents(agent_id),
    owner_epoch INTEGER NOT NULL DEFAULT 0 CHECK (owner_epoch >= 0),
    completion_policy TEXT NOT NULL CHECK (completion_policy IN ('mechanical', 'human', 'owner_agent')),
    state TEXT NOT NULL CHECK (state IN ('draft', 'active', 'blocked', 'achieved', 'cancelled')),
    definition_ref TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    CHECK ((owner_kind = 'user' AND owner_user_id IS NOT NULL AND owner_agent_id IS NULL)
        OR (owner_kind = 'agent' AND owner_agent_id IS NOT NULL AND owner_user_id IS NULL))
) STRICT;

CREATE TABLE guard_configs (
    config_id TEXT PRIMARY KEY,
    guard_mode TEXT NOT NULL CHECK (guard_mode IN ('broker_only', 'guard_optional', 'guard_required')),
    endpoint TEXT,
    transport TEXT NOT NULL DEFAULT 'none' CHECK (transport IN ('none', 'unix_socket', 'https_tls', 'https_mtls')),
    secret_ref_id TEXT REFERENCES secret_references(secret_ref_id) ON DELETE SET NULL,
    evaluate_timeout_ms INTEGER NOT NULL DEFAULT 2000 CHECK (evaluate_timeout_ms BETWEEN 100 AND 60000),
    health_check_interval_s INTEGER NOT NULL DEFAULT 30 CHECK (health_check_interval_s BETWEEN 5 AND 3600),
    decision_cache_max_age_s INTEGER NOT NULL DEFAULT 300 CHECK (decision_cache_max_age_s BETWEEN 0 AND 3600),
    fallback_policy_ref TEXT,
    guard_mapping_profile TEXT NOT NULL DEFAULT 'unverified',
    health_status TEXT NOT NULL DEFAULT 'unknown' CHECK (health_status IN ('unknown', 'healthy', 'degraded', 'unavailable')),
    negotiated_version TEXT,
    capabilities_json TEXT NOT NULL DEFAULT '[]',
    last_health_check_ms INTEGER,
    reason TEXT NOT NULL DEFAULT '',
    updated_by_actor TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    updated_at_ms INTEGER NOT NULL,
    CHECK (guard_mode != 'guard_optional' OR (fallback_policy_ref IS NOT NULL AND length(trim(fallback_policy_ref)) > 0))
) STRICT;

CREATE TABLE guided_setup_drafts (
    draft_id TEXT PRIMARY KEY,
    name TEXT NOT NULL DEFAULT '',
    project_id TEXT REFERENCES projects(project_id),
    template_version_id TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'draft' CHECK (state IN ('draft', 'applied')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    validation_receipt_id TEXT REFERENCES command_receipts(receipt_id),
    preview_hash TEXT,
    applied_receipt_id TEXT REFERENCES command_receipts(receipt_id),
    created_by_actor TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    saved_at_ms INTEGER NOT NULL,
    CHECK (state != 'applied' OR applied_receipt_id IS NOT NULL)
) STRICT;

CREATE TABLE inbox (
    consumer_id TEXT NOT NULL,
    event_id TEXT NOT NULL REFERENCES events(event_id),
    processed_at_ms INTEGER NOT NULL,
    result_hash TEXT NOT NULL,
    PRIMARY KEY (consumer_id, event_id)
) STRICT;

CREATE TABLE invocation_attempts (
    attempt_id TEXT PRIMARY KEY,
    invocation_id TEXT NOT NULL REFERENCES invocations(invocation_id),
    ordinal INTEGER NOT NULL CHECK (ordinal >= 1),
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK (daemon_epoch >= 0),
    fence INTEGER NOT NULL CHECK (fence >= 0),
    process_id TEXT,
    state TEXT NOT NULL CHECK (state IN ('admitted', 'running', 'checkpointing', 'reconciling', 'ended', 'failed', 'fenced')),
    started_at_ms INTEGER NOT NULL,
    ended_at_ms INTEGER,
    error_code TEXT,
    UNIQUE (invocation_id, ordinal)
) STRICT;

CREATE TABLE invocations (
    invocation_id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL REFERENCES agents(agent_id),
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    parent_invocation_id TEXT REFERENCES invocations(invocation_id),
    trigger_event_id TEXT NOT NULL REFERENCES events(event_id),
    task_id TEXT REFERENCES tasks(task_id),
    run_id TEXT REFERENCES workflow_runs(run_id),
    step_id TEXT REFERENCES step_instances(step_id),
    effective_bundle_hash TEXT NOT NULL REFERENCES effective_bundles(bundle_hash),
    context_manifest_id TEXT NOT NULL REFERENCES context_manifests(manifest_id),
    state TEXT NOT NULL CHECK (state IN ('queued', 'admitted', 'running', 'checkpointing', 'waiting_durable', 'reconciling', 'completed', 'failed', 'cancelled')),
    wait_reason TEXT CHECK (wait_reason IS NULL OR wait_reason IN ('waiting_owner', 'waiting_children', 'authentication', 'document_event', 'budget', 'timer')),
    admission_class TEXT CHECK (admission_class IS NULL OR admission_class IN ('control', 'work')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    terminal_at_ms INTEGER, queued_at_ms INTEGER,
    CHECK (wait_reason IS NULL OR state IN ('queued', 'waiting_durable')),
    CHECK (state NOT IN ('queued', 'admitted', 'running', 'checkpointing', 'reconciling') OR admission_class IS NOT NULL)
) STRICT;

CREATE TABLE mailbox_items (
    mailbox_item_id TEXT PRIMARY KEY,
    recipient_agent_id TEXT NOT NULL REFERENCES agents(agent_id),
    event_id TEXT NOT NULL REFERENCES events(event_id),
    visibility TEXT NOT NULL,
    wake_rule TEXT NOT NULL,
    coalescing_key TEXT,
    state TEXT NOT NULL CHECK (state IN ('pending', 'delivered', 'processed')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    UNIQUE (recipient_agent_id, event_id)
) STRICT;

CREATE TABLE mission_assignments (
    assignment_id TEXT PRIMARY KEY,
    mission_id TEXT NOT NULL REFERENCES missions(mission_id),
    agent_id TEXT NOT NULL REFERENCES agents(agent_id),
    role_version_id TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    scope_revision INTEGER NOT NULL CHECK (scope_revision >= 0),
    assignment_epoch INTEGER NOT NULL CHECK (assignment_epoch >= 0),
    state TEXT NOT NULL CHECK (state IN ('active', 'superseded', 'released', 'revoked')),
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;

CREATE TABLE missions (
    mission_id TEXT PRIMARY KEY,
    goal_id TEXT REFERENCES goals(goal_id),
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    owner_kind TEXT NOT NULL CHECK (owner_kind IN ('user', 'agent')),
    owner_user_id TEXT REFERENCES principals(principal_id),
    owner_agent_id TEXT REFERENCES agents(agent_id),
    completion_policy TEXT NOT NULL CHECK (completion_policy IN ('mechanical', 'human', 'owner_agent')),
    leader_agent_id TEXT REFERENCES agents(agent_id),
    worktree_id TEXT REFERENCES worktrees(worktree_id),
    state TEXT NOT NULL CHECK (state IN ('proposed', 'ready', 'active', 'paused', 'blocked', 'succeeded', 'failed', 'cancelled')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    CHECK ((owner_kind = 'user' AND owner_user_id IS NOT NULL AND owner_agent_id IS NULL)
        OR (owner_kind = 'agent' AND owner_agent_id IS NOT NULL AND owner_user_id IS NULL))
) STRICT;

CREATE TABLE "model_call_manifests" (
    manifest_id TEXT PRIMARY KEY,
    model_call_id TEXT NOT NULL REFERENCES model_calls(model_call_id),
    manifest_kind TEXT NOT NULL CHECK(manifest_kind IN ('request','result')),
    ordinal INTEGER NOT NULL CHECK(ordinal>=1),
    parent_manifest_id TEXT REFERENCES "model_call_manifests"(manifest_id),
    context_manifest_id TEXT REFERENCES context_manifests(manifest_id),
    provider_id TEXT NOT NULL,
    resolved_model_id TEXT NOT NULL,
    capabilities_hash TEXT NOT NULL,
    allowed_model_policy_hash TEXT NOT NULL,
    request_payload_hash TEXT NOT NULL,
    usage_object_hash TEXT,
    result_object_hash TEXT,
    content_object_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    created_at_ms INTEGER NOT NULL,
    context_kind TEXT NOT NULL DEFAULT 'invocation_context' CHECK(context_kind IN ('invocation_context','provider_probe_context')),
    provider_probe_context_id TEXT REFERENCES provider_probe_contexts(probe_id),
    UNIQUE(model_call_id,manifest_kind,ordinal),
    CHECK((context_kind='invocation_context' AND context_manifest_id IS NOT NULL AND provider_probe_context_id IS NULL)
       OR (context_kind='provider_probe_context' AND context_manifest_id IS NULL AND provider_probe_context_id IS NOT NULL))
) STRICT;

CREATE TABLE model_calls (
    model_call_id TEXT PRIMARY KEY,
    action_id TEXT NOT NULL UNIQUE REFERENCES actions(action_id),
    owner_kind TEXT NOT NULL CHECK (owner_kind IN ('invocation', 'provider_probe')),
    invocation_id TEXT REFERENCES invocations(invocation_id),
    provider_probe_id TEXT REFERENCES provider_probes(probe_id),
    parent_model_call_id TEXT REFERENCES model_calls(model_call_id),
    trigger_event_id TEXT NOT NULL REFERENCES events(event_id),
    state TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    CHECK ((owner_kind = 'invocation' AND invocation_id IS NOT NULL AND provider_probe_id IS NULL)
        OR (owner_kind = 'provider_probe' AND provider_probe_id IS NOT NULL AND invocation_id IS NULL))
) STRICT;

CREATE TABLE model_catalog_snapshots (
    catalog_id TEXT NOT NULL,
    catalog_version TEXT NOT NULL,
    digest TEXT NOT NULL,
    source_kind TEXT NOT NULL CHECK (source_kind IN ('ovpt_release', 'user_import', 'user_declared')),
    published_at_ms INTEGER NOT NULL,
    valid_until_ms INTEGER NOT NULL,
    imported_at_ms INTEGER NOT NULL,
    content_ref TEXT NOT NULL,
    PRIMARY KEY (catalog_id, catalog_version)
) STRICT;

CREATE TABLE object_deletions (
    delete_operation_id TEXT PRIMARY KEY,
    object_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    object_generation INTEGER NOT NULL CHECK (object_generation >= 1),
    relative_path TEXT NOT NULL,
    reason TEXT NOT NULL,
    decision_receipt_id TEXT REFERENCES command_receipts(receipt_id),
    state TEXT NOT NULL CHECK (state IN ('prepared', 'unlinked', 'completed')),
    created_at_ms INTEGER NOT NULL,
    completed_at_ms INTEGER,
    UNIQUE (object_hash, object_generation)
) STRICT;

CREATE TABLE object_pins (
    pin_id TEXT PRIMARY KEY,
    pin_kind TEXT NOT NULL CHECK (pin_kind IN ('preparation', 'read', 'backup', 'backup_barrier')),
    object_hash TEXT REFERENCES object_records(object_hash),
    object_generation INTEGER CHECK (object_generation IS NULL OR object_generation >= 1),
    owner_kind TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    authority_generation TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('held', 'reconciling', 'released')),
    created_at_ms INTEGER NOT NULL,
    released_at_ms INTEGER,
    CHECK ((pin_kind = 'backup_barrier' AND object_hash IS NULL AND object_generation IS NULL)
        OR (pin_kind != 'backup_barrier' AND object_hash IS NOT NULL AND object_generation IS NOT NULL))
) STRICT;

CREATE TABLE object_records (
    object_hash TEXT PRIMARY KEY,
    object_generation INTEGER NOT NULL CHECK (object_generation >= 1),
    relative_path TEXT NOT NULL UNIQUE,
    byte_length INTEGER NOT NULL CHECK (byte_length >= 0),
    media_type TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('prepared', 'live', 'deleting', 'tombstone', 'quarantined')),
    delete_operation_id TEXT,
    created_at_ms INTEGER NOT NULL
, retention_class TEXT NOT NULL DEFAULT 'general', keep_by_policy INTEGER NOT NULL DEFAULT 0 CHECK (keep_by_policy IN (0, 1)), project_id TEXT) STRICT;

CREATE TABLE object_references (
    reference_id TEXT PRIMARY KEY,
    object_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    owner_kind TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    source_field TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('live', 'tombstone')),
    tombstone_reason TEXT,
    UNIQUE (owner_kind, owner_id, source_field, object_hash)
) STRICT;

CREATE TABLE outbox (
    event_id TEXT NOT NULL REFERENCES events(event_id),
    destination TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'leased', 'acked', 'dead_letter')),
    delivery_attempt INTEGER NOT NULL DEFAULT 0 CHECK (delivery_attempt >= 0),
    permanent_failures INTEGER NOT NULL DEFAULT 0 CHECK (permanent_failures BETWEEN 0 AND delivery_attempt),
    next_attempt_at_ms INTEGER NOT NULL,
    authority_generation TEXT,
    lease_epoch INTEGER,
    consumer_version TEXT,
    delivery_key TEXT NOT NULL UNIQUE,
    acked_at_ms INTEGER,
    last_error TEXT,
    rearm_count INTEGER NOT NULL DEFAULT 0 CHECK (rearm_count IN (0, 1)),
    PRIMARY KEY (event_id, destination)
) STRICT;

CREATE TABLE principals (
    principal_id TEXT PRIMARY KEY,
    principal_kind TEXT NOT NULL CHECK (principal_kind IN ('user', 'service', 'agent', 'system')),
    actor_id TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL DEFAULT 'active',
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE processes (
    process_id TEXT PRIMARY KEY,
    action_id TEXT NOT NULL REFERENCES actions(action_id),
    process_run_uuid TEXT NOT NULL UNIQUE,
    authority_generation TEXT NOT NULL,
    host_id TEXT,
    pid INTEGER CHECK (pid IS NULL OR pid > 0),
    pgid INTEGER CHECK (pgid IS NULL OR pgid > 0),
    boot_identity TEXT,
    start_identity TEXT,
    identity_backend TEXT NOT NULL,
    owner_uid INTEGER NOT NULL CHECK (owner_uid >= 0),
    cwd_ref TEXT NOT NULL,
    worktree_id TEXT REFERENCES worktrees(worktree_id),
    state TEXT NOT NULL CHECK (state IN ('prepared', 'live', 'exited', 'lost', 'suspect', 'identity_mismatch', 'unknown')),
    last_observed_at_ms INTEGER NOT NULL,
    exit_code INTEGER,
    exit_signal INTEGER
) STRICT;

CREATE TABLE projects (
    project_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    weight INTEGER NOT NULL DEFAULT 1 CHECK (weight BETWEEN 1 AND 10),
    state TEXT NOT NULL DEFAULT 'active',
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL
, description TEXT NOT NULL DEFAULT '', primary_root_path TEXT, sources_json TEXT NOT NULL DEFAULT '[]', repositories_json TEXT NOT NULL DEFAULT '[]', settings_json TEXT NOT NULL DEFAULT '{}', updated_at_ms INTEGER NOT NULL DEFAULT 0) STRICT;

CREATE TABLE integration_candidates (
    candidate_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    project_revision INTEGER NOT NULL CHECK (project_revision >= 0),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    repo_id TEXT NOT NULL CHECK (length(repo_id) > 0),
    repository_root_path TEXT NOT NULL CHECK (length(repository_root_path) > 0),
    target_ref TEXT NOT NULL CHECK (length(target_ref) > 0),
    git_profile_digest TEXT NOT NULL CHECK (length(git_profile_digest) > 0),
    old_oid_json TEXT CHECK (old_oid_json IS NULL OR json_type(old_oid_json) = 'object'),
    source_oid_json TEXT NOT NULL CHECK (json_type(source_oid_json) = 'object'),
    new_oid_json TEXT NOT NULL CHECK (json_type(new_oid_json) = 'object')
) STRICT;
CREATE TABLE provider_probe_contexts (
    probe_id TEXT PRIMARY KEY REFERENCES provider_probes(probe_id),
    receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    actor_id TEXT NOT NULL,
    principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    project_id TEXT REFERENCES projects(project_id),
    profile_version_ref TEXT NOT NULL REFERENCES provider_profiles(profile_version_ref),
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK(daemon_epoch>=0),
    action_id TEXT NOT NULL UNIQUE,
    model_call_id TEXT NOT NULL UNIQUE,
    manifest_id TEXT NOT NULL UNIQUE,
    preparation_digest TEXT NOT NULL,
    context_digest TEXT NOT NULL UNIQUE,
    context_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE provider_probe_mandates (
 mandate_ref TEXT PRIMARY KEY REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 scope_kind TEXT NOT NULL CHECK(scope_kind IN ('global','project')),
 scope_id TEXT NOT NULL CHECK(length(scope_id)>0 AND (scope_kind!='global' OR scope_id='global')),
 authority_generation TEXT NOT NULL,
 principal_id TEXT NOT NULL REFERENCES principals(principal_id),
 profile_version_ref TEXT NOT NULL REFERENCES provider_profiles(profile_version_ref),
 profile_id TEXT NOT NULL,
 profile_version INTEGER NOT NULL CHECK(profile_version>=1),
 configuration_digest TEXT NOT NULL,
 phase TEXT NOT NULL CHECK(phase IN ('connect','inventory','generation_probe')),
 expires_at_ms INTEGER NOT NULL,
 issued_by_actor TEXT NOT NULL,
 issued_at_ms INTEGER NOT NULL CHECK(expires_at_ms>issued_at_ms),
 mandate_digest TEXT NOT NULL,
 grant_json TEXT NOT NULL CHECK(json_valid(grant_json)),
 revocation_receipt_id TEXT UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 revocation_digest TEXT,
 revocation_json TEXT CHECK(revocation_json IS NULL OR json_valid(revocation_json)),
 CHECK(revocation_receipt_id IS NULL OR revocation_receipt_id!=mandate_ref),
 CHECK(COALESCE(json_extract(grant_json,'$.schema_version')=1
   AND json_extract(grant_json,'$.mandate_ref')=mandate_ref
   AND json_extract(grant_json,'$.scope_kind')=scope_kind
   AND json_extract(grant_json,'$.scope_id')=scope_id
   AND json_extract(grant_json,'$.authority_generation')=authority_generation
   AND json_extract(grant_json,'$.permission.principal_id')=principal_id
   AND json_extract(grant_json,'$.profile_version_ref')=profile_version_ref
   AND json_extract(grant_json,'$.permission.profile_id')=profile_id
   AND json_extract(grant_json,'$.permission.profile_version')=profile_version
   AND json_extract(grant_json,'$.configuration_digest')=configuration_digest
   AND json_extract(grant_json,'$.permission.phase')=phase
   AND json_extract(grant_json,'$.permission.expires_at_ms')=expires_at_ms
   AND json_extract(grant_json,'$.issued_by_actor')=issued_by_actor
   AND json_extract(grant_json,'$.issued_at_ms')=issued_at_ms,0)),
 CHECK((revocation_receipt_id IS NULL AND revocation_digest IS NULL AND revocation_json IS NULL)
   OR (revocation_receipt_id IS NOT NULL AND revocation_digest IS NOT NULL AND revocation_json IS NOT NULL
     AND COALESCE(json_extract(revocation_json,'$.schema_version')=1
       AND json_extract(revocation_json,'$.mandate_ref')=mandate_ref
       AND json_extract(revocation_json,'$.mandate_digest')=mandate_digest
       AND json_extract(revocation_json,'$.revocation_receipt_id')=revocation_receipt_id
       AND json_extract(revocation_json,'$.authority_generation')=authority_generation
       AND json_extract(revocation_json,'$.scope_kind')=scope_kind
       AND json_extract(revocation_json,'$.scope_id')=scope_id,0))),
 FOREIGN KEY(scope_kind,scope_id) REFERENCES security_policies(scope_kind,scope_id)
) STRICT;

CREATE TABLE provider_probe_transport_contexts (
 probe_id TEXT PRIMARY KEY REFERENCES provider_probes(probe_id),
 receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 actor_id TEXT NOT NULL,
 principal_id TEXT NOT NULL REFERENCES principals(principal_id),
 project_id TEXT REFERENCES projects(project_id),
 profile_version_ref TEXT NOT NULL REFERENCES provider_profiles(profile_version_ref),
 authority_generation TEXT NOT NULL,
 daemon_epoch INTEGER NOT NULL CHECK(daemon_epoch>=0),
 action_id TEXT NOT NULL UNIQUE,
 mandate_ref TEXT NOT NULL REFERENCES provider_probe_mandates(mandate_ref),
 phase TEXT NOT NULL CHECK(phase IN ('connect','inventory')),
 context_digest TEXT NOT NULL UNIQUE,
 context_json TEXT NOT NULL CHECK(json_valid(context_json)),
 created_at_ms INTEGER NOT NULL,
 claim_state TEXT NOT NULL DEFAULT 'reserved' CHECK(claim_state IN ('reserved','claimed')),
 claim_revision INTEGER NOT NULL DEFAULT 0 CHECK(claim_revision>=0),
 claim_id TEXT UNIQUE,
 claimed_at_ms INTEGER,
 CHECK((claim_state='reserved' AND claim_revision=0 AND claim_id IS NULL AND claimed_at_ms IS NULL)
  OR (claim_state='claimed' AND claim_revision=1 AND claim_id IS NOT NULL AND claimed_at_ms IS NOT NULL)),
 CHECK(COALESCE(json_extract(context_json,'$.schema_version')=1
  AND json_extract(context_json,'$.probe_id')=probe_id
  AND json_extract(context_json,'$.receipt_id')=receipt_id
  AND json_extract(context_json,'$.actor_id')=actor_id
  AND json_extract(context_json,'$.principal_id')=principal_id
  AND json_extract(context_json,'$.project_id') IS project_id
  AND json_extract(context_json,'$.profile_version_ref')=profile_version_ref
  AND json_extract(context_json,'$.authority_generation')=authority_generation
  AND json_extract(context_json,'$.daemon_epoch')=daemon_epoch
  AND json_extract(context_json,'$.action_id')=action_id
  AND json_extract(context_json,'$.phase')=phase
  AND json_extract(context_json,'$.mandate_ref')=mandate_ref,0))
) STRICT;

CREATE TABLE provider_probes (
    probe_id TEXT PRIMARY KEY,
    command_receipt_id TEXT NOT NULL REFERENCES command_receipts(receipt_id),
    principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    source_run_id TEXT REFERENCES workflow_runs(run_id),
    profile_version_ref TEXT NOT NULL REFERENCES provider_profiles(profile_version_ref),
    context_hash TEXT NOT NULL,
    phase TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued', 'admitted', 'running', 'reconciling', 'ended', 'failed', 'cancelled')),
    wait_reason TEXT,
    admission_class TEXT CHECK (admission_class IS NULL OR admission_class = 'work'),
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK (daemon_epoch >= 0),
    fence INTEGER NOT NULL CHECK (fence >= 0),
    revision INTEGER NOT NULL CHECK (revision >= 0), queued_at_ms INTEGER,
    CHECK (state NOT IN ('queued', 'admitted', 'running', 'reconciling') OR admission_class = 'work')
) STRICT;

CREATE TABLE provider_profiles (
    profile_version_ref TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL,
    locality TEXT NOT NULL CHECK (locality IN ('local_only', 'approved_remote')),
    pricing_version TEXT NOT NULL,
    price_valid_until_ms INTEGER,
    source_kind TEXT NOT NULL CHECK (source_kind IN ('ovpt_release', 'user_import', 'user_declared')),
    pricing_stale_policy TEXT NOT NULL DEFAULT 'block' CHECK (pricing_stale_policy IN ('block', 'warn')),
    created_at_ms INTEGER NOT NULL,
    -- Identité configurée : toujours présente (REQ-MODEL-012). Une ligne sans elle est refusée à
    -- l'écriture ; aucune lecture ne tient la seule référence pour une version configurée.
    profile_id TEXT NOT NULL CHECK (length(profile_id) > 0),
    profile_version INTEGER NOT NULL CHECK (profile_version >= 1),
    config_object_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    config_digest TEXT NOT NULL CHECK (length(config_digest) > 0),
    config_json TEXT NOT NULL CHECK (json_valid(config_json)),
    preparation_digest TEXT NOT NULL CHECK (length(preparation_digest) > 0),
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('user','project')),
    scope_owner_key TEXT NOT NULL CHECK (length(scope_owner_key) > 0),
    principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    actor_id TEXT NOT NULL,
    receipt_id TEXT NOT NULL REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    catalog_id TEXT,
    catalog_version TEXT,
    CHECK (scope_kind != 'user' OR scope_owner_key = 'default'),
    CHECK ((catalog_id IS NULL AND catalog_version IS NULL)
        OR (catalog_id IS NOT NULL AND catalog_version IS NOT NULL AND length(catalog_id) > 0))
) STRICT;

CREATE TABLE provider_service_launches (
 launch_id TEXT PRIMARY KEY,
 receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 action_id TEXT NOT NULL UNIQUE,
 profile_version_ref TEXT NOT NULL REFERENCES provider_profiles(profile_version_ref),
 context_digest TEXT NOT NULL,
 context_json TEXT NOT NULL CHECK(json_valid(context_json)),
 CHECK(COALESCE(json_extract(context_json,'$.schema_version')=1
  AND json_extract(context_json,'$.launch_id')=launch_id
  AND json_extract(context_json,'$.receipt_id')=receipt_id
  AND json_extract(context_json,'$.action_id')=action_id
  AND json_extract(context_json,'$.profile_version_ref')=profile_version_ref,0))
) STRICT;

CREATE TABLE recovery_scope_dispositions (
    scope_id TEXT NOT NULL REFERENCES recovery_scope_freezes(scope_id),
    restore_id TEXT NOT NULL REFERENCES restore_imports(restore_id),
    decision_receipt_id TEXT NOT NULL REFERENCES command_receipts(receipt_id),
    decided_by_actor TEXT NOT NULL,
    decision_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (scope_id, restore_id)
) STRICT;

CREATE TABLE recovery_scope_freezes (
    scope_id TEXT PRIMARY KEY,
    restore_id TEXT NOT NULL REFERENCES restore_imports(restore_id),
    reason TEXT NOT NULL,
    global_freeze INTEGER NOT NULL CHECK (global_freeze IN (0, 1)),
    state TEXT NOT NULL CHECK (state IN ('frozen', 'disposed')),
    created_at_ms INTEGER NOT NULL,
    disposed_at_ms INTEGER,
    disposition_receipt_id TEXT REFERENCES command_receipts(receipt_id)
) STRICT;

CREATE TABLE registry_aliases (
    alias_id TEXT PRIMARY KEY,
    entry_kind TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_owner_key TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('version', 'draft')),
    target_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    FOREIGN KEY (entry_kind, scope_kind, scope_owner_key, entry_id)
        REFERENCES registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id)
) STRICT;

CREATE TABLE registry_bindings (
    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id),
    slot_id TEXT NOT NULL,
    bound_versions_hash TEXT NOT NULL,
    bound_event_id TEXT NOT NULL REFERENCES events(event_id),
    state TEXT NOT NULL,
    PRIMARY KEY (run_id, slot_id)
) STRICT;

CREATE TABLE registry_drafts (
    draft_id TEXT PRIMARY KEY,
    entry_kind TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_owner_key TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    validation_report_id TEXT REFERENCES evaluation_reports(evaluation_report_id),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    FOREIGN KEY (entry_kind, scope_kind, scope_owner_key, entry_id)
        REFERENCES registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id)
) STRICT;

CREATE TABLE registry_entries (
    entry_kind TEXT NOT NULL CHECK (entry_kind IN ('skill', 'role', 'contract', 'automation', 'technical_resource')),
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'project', 'repository')),
    scope_owner_key TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    state TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    PRIMARY KEY (entry_kind, scope_kind, scope_owner_key, entry_id),
    CHECK ((scope_kind = 'global' AND scope_owner_key = 'global') OR (scope_kind != 'global' AND length(scope_owner_key) > 0))
) STRICT;

CREATE TABLE registry_versions (
    registry_version_id TEXT PRIMARY KEY,
    entry_kind TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_owner_key TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    version INTEGER NOT NULL CHECK (version >= 1),
    schema_version INTEGER NOT NULL CHECK (schema_version >= 1),
    content_hash TEXT NOT NULL,
    publication_state TEXT NOT NULL CHECK (publication_state IN ('published', 'deprecated', 'revoked')),
    author_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    discovery_receipt_id TEXT NOT NULL REFERENCES discovery_receipts(discovery_receipt_id),
    evaluation_report_id TEXT NOT NULL REFERENCES evaluation_reports(evaluation_report_id),
    published_at_ms INTEGER NOT NULL,
    UNIQUE (entry_kind, scope_kind, scope_owner_key, entry_id, version),
    FOREIGN KEY (entry_kind, scope_kind, scope_owner_key, entry_id)
        REFERENCES registry_entries(entry_kind, scope_kind, scope_owner_key, entry_id)
) STRICT;

CREATE TABLE replay_workers (
    replay_worker_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id),
    step_id TEXT NOT NULL REFERENCES step_instances(step_id),
    attempt_ordinal INTEGER NOT NULL CHECK (attempt_ordinal >= 1),
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK (daemon_epoch >= 0),
    fence INTEGER NOT NULL CHECK (fence >= 0),
    process_id TEXT REFERENCES processes(process_id),
    checkpoint_hash TEXT,
    state TEXT NOT NULL CHECK (state IN ('queued', 'admitted', 'running', 'checkpointing', 'waiting_durable', 'reconciling', 'ended', 'failed', 'fenced')),
    wait_reason TEXT,
    admission_class TEXT CHECK (admission_class IS NULL OR admission_class = 'work'),
    revision INTEGER NOT NULL CHECK (revision >= 0), queued_at_ms INTEGER,
    CHECK (state NOT IN ('queued', 'admitted', 'running', 'checkpointing', 'reconciling') OR admission_class = 'work')
) STRICT;

CREATE TABLE resource_fences (
    authority_generation TEXT NOT NULL,
    resource_kind TEXT NOT NULL,
    resource_key TEXT NOT NULL,
    last_fence INTEGER NOT NULL CHECK (last_fence >= 0),
    PRIMARY KEY (authority_generation, resource_kind, resource_key)
) STRICT;

CREATE TABLE resource_leases (
    lease_id TEXT PRIMARY KEY,
    authority_generation TEXT NOT NULL,
    resource_kind TEXT NOT NULL,
    resource_key TEXT NOT NULL,
    owner_type TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK (daemon_epoch >= 0),
    fence INTEGER NOT NULL CHECK (fence >= 0),
    boot_identity TEXT NOT NULL,
    ttl_ms INTEGER NOT NULL CHECK (ttl_ms > 0),
    last_heartbeat_seq INTEGER NOT NULL CHECK (last_heartbeat_seq >= 0),
    expires_at_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('held', 'suspect', 'reconciling', 'released', 'revoked')),
    FOREIGN KEY (authority_generation, resource_kind, resource_key)
        REFERENCES resource_fences(authority_generation, resource_kind, resource_key)
) STRICT;

CREATE TABLE restore_imports (
    restore_id TEXT PRIMARY KEY,
    command_receipt_id TEXT NOT NULL,
    backup_id TEXT NOT NULL,
    source_authority_generation TEXT NOT NULL,
    target_authority_generation TEXT NOT NULL,
    capsule_object_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    coverage TEXT NOT NULL CHECK (coverage IN ('complete', 'partial', 'unknown')),
    state TEXT NOT NULL CHECK (state IN ('prepared', 'activated')),
    frozen_scopes_json TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0), imported_manifest_json TEXT,
    CHECK (target_authority_generation != source_authority_generation)
) STRICT;

CREATE TABLE restore_manifest_records (
    entry_id TEXT PRIMARY KEY,
    imported_by_restore_id TEXT NOT NULL REFERENCES restore_imports(restore_id) ON DELETE CASCADE,
    source_restore_id TEXT NOT NULL,
    command_receipt_id TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    command_id TEXT NOT NULL,
    command_digest TEXT NOT NULL,
    backup_id TEXT NOT NULL,
    source_authority_generation TEXT NOT NULL,
    state TEXT NOT NULL,
    blocked_reason TEXT,
    updated_at_ms INTEGER NOT NULL,
    imported_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE restore_requests (
    restore_id TEXT PRIMARY KEY,
    command_receipt_id TEXT NOT NULL REFERENCES command_receipts(receipt_id),
    backup_id TEXT NOT NULL,
    source_authority_generation TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('requested', 'neutralizing', 'capsule_ready', 'blocked', 'handed_over', 'aborted')),
    blocked_reason TEXT,
    capsule_object_hash TEXT REFERENCES object_records(object_hash),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    CHECK ((state = 'blocked' AND blocked_reason IS NOT NULL AND capsule_object_hash IS NULL) OR (state != 'blocked'))
) STRICT;

CREATE TABLE retention_purges (
    purge_id TEXT PRIMARY KEY,
    policy_version TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    requested_by_actor TEXT NOT NULL,
    command_receipt_id TEXT REFERENCES command_receipts(receipt_id) ON DELETE RESTRICT DEFERRABLE INITIALLY DEFERRED,
    requested_older_than_ms INTEGER,
    effective_cutoffs_json TEXT NOT NULL,
    events_tombstoned_count INTEGER NOT NULL CHECK (events_tombstoned_count >= 0),
    receipts_tombstoned_count INTEGER NOT NULL CHECK (receipts_tombstoned_count >= 0),
    objects_purged_count INTEGER NOT NULL CHECK (objects_purged_count >= 0),
    protected_skipped_count INTEGER NOT NULL CHECK (protected_skipped_count >= 0),
    affected_backups_json TEXT NOT NULL DEFAULT '[]',
    limitations_json TEXT NOT NULL DEFAULT '[]',
    wal_checkpoint_truncated INTEGER NOT NULL DEFAULT 0 CHECK (wal_checkpoint_truncated IN (0, 1)),
    executed_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE secret_references (
    secret_ref_id TEXT PRIMARY KEY,
    opaque_secret_ref TEXT NOT NULL UNIQUE,
    namespace TEXT NOT NULL,
    purpose TEXT NOT NULL,
    secret_kind TEXT NOT NULL,
    target_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    scope_kind TEXT NOT NULL DEFAULT 'user',
    scope_id TEXT NOT NULL DEFAULT 'default',
    backend_kind TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending_import', 'active', 'locked', 'revoked_local', 'revoked_remote')),
    local_revoked_at_ms INTEGER,
    remote_revocation_state TEXT NOT NULL DEFAULT 'not_applicable' CHECK (remote_revocation_state IN ('not_applicable', 'unsupported', 'pending', 'confirmed', 'failed')),
    local_purge_pending INTEGER NOT NULL DEFAULT 0 CHECK (local_purge_pending IN (0, 1)),
    local_purge_error TEXT,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE security_policies (
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'project')),
    scope_id TEXT NOT NULL,
    isolation_mode TEXT NOT NULL DEFAULT 'standard' CHECK (isolation_mode IN ('standard', 'strict')),
    policy_version TEXT NOT NULL,
    policy_digest TEXT NOT NULL CHECK (length(policy_digest) >= 16),
    reason TEXT NOT NULL,
    updated_by_actor TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (scope_kind, scope_id)
) STRICT;

CREATE TABLE session_entries (
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    entry_seq INTEGER NOT NULL CHECK (entry_seq >= 1),
    entry_kind TEXT NOT NULL,
    object_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    causation_event_id TEXT REFERENCES events(event_id),
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (session_id, entry_seq)
) STRICT;

CREATE TABLE sessions (
    session_id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL REFERENCES agents(agent_id),
    head_manifest_id TEXT,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    state TEXT NOT NULL CHECK (state IN ('open', 'closed', 'retired')),
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE settings (
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('user', 'project', 'repository', 'workspace')),
    scope_id TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    execution_pool_json TEXT NOT NULL,
    retention_policy_version TEXT NOT NULL DEFAULT 'unleash.retention.default.v1',
    retention_policy_json TEXT NOT NULL,
    pending_retention_policy_json TEXT,
    pending_effective_at_ms INTEGER,
    analyzer_paths_json TEXT NOT NULL DEFAULT '[]',
    model_selection_bindings_json TEXT NOT NULL DEFAULT '[]',
    extra_typed_json TEXT NOT NULL DEFAULT '{}',
    updated_at_ms INTEGER NOT NULL,
    updated_by_actor TEXT NOT NULL, model_policy_history_json TEXT NOT NULL DEFAULT '[]'
    CHECK (
        CASE WHEN json_valid(model_policy_history_json)
            THEN json_type(model_policy_history_json) = 'array'
            ELSE 0
        END
    ),
    PRIMARY KEY (scope_kind, scope_id)
) STRICT;

CREATE TABLE source_bindings (
    source_binding_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    kind TEXT NOT NULL,
    target_ref TEXT NOT NULL,
    state TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE step_instances (
    step_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id),
    iteration_id TEXT REFERENCES workflow_iterations(iteration_id),
    definition_node_id TEXT NOT NULL,
    iteration_vector TEXT NOT NULL,
    step_attempt INTEGER NOT NULL CHECK (step_attempt >= 1),
    state TEXT NOT NULL CHECK (state IN ('ready', 'queued', 'running', 'waiting_evidence', 'awaiting_decision', 'blocked', 'succeeded', 'failed', 'cancelled')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    UNIQUE (run_id, definition_node_id, iteration_vector, step_attempt)
) STRICT;

CREATE TABLE store_runtime_manifests (
    manifest_seq INTEGER PRIMARY KEY AUTOINCREMENT,
    sqlite_version TEXT NOT NULL,
    sqlite_source_id TEXT NOT NULL,
    expected_source_id TEXT NOT NULL,
    compile_options_json TEXT NOT NULL,
    effective_pragmas_json TEXT NOT NULL,
    authority_generation TEXT,
    daemon_epoch INTEGER,
    qualified_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE subject_suspensions (
    suspension_id TEXT PRIMARY KEY,
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('active', 'suspended', 'revoked')),
    reason TEXT NOT NULL,
    guard_propagation_state TEXT NOT NULL DEFAULT 'local_only' CHECK (guard_propagation_state IN ('local_only', 'propagated', 'unnegotiated_warning')),
    acted_by_actor TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    UNIQUE (subject_kind, subject_id, scope_kind, scope_id)
) STRICT;

CREATE TABLE tasks (
    task_id TEXT PRIMARY KEY,
    mission_id TEXT NOT NULL REFERENCES missions(mission_id),
    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id),
    step_id TEXT REFERENCES step_instances(step_id),
    contract_version_id TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    scope_revision INTEGER NOT NULL CHECK (scope_revision >= 0),
    state TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;

CREATE TABLE terminal_allocations (
 terminal_id TEXT PRIMARY KEY,
 receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 action_id TEXT NOT NULL UNIQUE,
 process_id TEXT NOT NULL UNIQUE,
 process_run_uuid TEXT NOT NULL UNIQUE,
 principal_id TEXT NOT NULL REFERENCES principals(principal_id),
 mission_id TEXT NOT NULL REFERENCES missions(mission_id),
 project_id TEXT NOT NULL REFERENCES projects(project_id),
 purpose_key TEXT NOT NULL,
 lease_id TEXT NOT NULL UNIQUE REFERENCES resource_leases(lease_id),
 preparation_digest TEXT NOT NULL,
 context_digest TEXT NOT NULL UNIQUE,
 context_json TEXT NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('allocated','launch_resolved','retired')),
 revision INTEGER NOT NULL CHECK(revision>=1),
 dispatch_id TEXT UNIQUE REFERENCES action_dispatches(dispatch_id),
 resolved_at_ms INTEGER,
 retirement_evidence_id TEXT REFERENCES evidence(evidence_id),
 retired_at_ms INTEGER,
 CHECK((state='allocated' AND revision=1 AND dispatch_id IS NULL AND resolved_at_ms IS NULL AND retirement_evidence_id IS NULL AND retired_at_ms IS NULL)
    OR (state='launch_resolved' AND revision=2 AND dispatch_id IS NOT NULL AND resolved_at_ms IS NOT NULL AND retirement_evidence_id IS NULL AND retired_at_ms IS NULL)
    OR (state='retired' AND revision IN (2,3) AND retirement_evidence_id IS NOT NULL AND retired_at_ms IS NOT NULL AND ((dispatch_id IS NULL AND resolved_at_ms IS NULL) OR (dispatch_id IS NOT NULL AND resolved_at_ms IS NOT NULL))))
) STRICT;

CREATE TABLE terminal_control_intents (
 action_id TEXT PRIMARY KEY,
 terminal_id TEXT NOT NULL REFERENCES terminal_sessions(terminal_id),
 receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 command_id TEXT NOT NULL,
 actor_id TEXT NOT NULL,
 principal_id TEXT NOT NULL REFERENCES principals(principal_id),
 authority_generation TEXT NOT NULL,
 daemon_epoch INTEGER NOT NULL CHECK(daemon_epoch>=0),
 context_digest TEXT NOT NULL,
 context_json TEXT NOT NULL CHECK(json_valid(context_json)),
 previous_lease_id TEXT NOT NULL REFERENCES resource_leases(lease_id),
 next_lease_id TEXT NOT NULL UNIQUE CHECK(next_lease_id!=previous_lease_id),
 next_fence INTEGER NOT NULL CHECK(next_fence>0),
 state TEXT NOT NULL CHECK(state IN ('prepared','handshake_resolved','observed','outcome_unknown','disposed')),
 revision INTEGER NOT NULL CHECK(revision>=1),
 dispatch_id TEXT UNIQUE REFERENCES action_dispatches(dispatch_id),
 observation_object_hash TEXT REFERENCES object_records(object_hash),
 CHECK(COALESCE(json_extract(context_json,'$.schema_version')=1
   AND json_extract(context_json,'$.action_id')=action_id
   AND json_extract(context_json,'$.initial_action_id')!=action_id
   AND json_extract(context_json,'$.terminal_id')=terminal_id
   AND json_extract(context_json,'$.receipt_id')=receipt_id
   AND json_extract(context_json,'$.command_id')=command_id
   AND json_extract(context_json,'$.actor_id')=actor_id
   AND json_extract(context_json,'$.principal_id')=principal_id
   AND json_extract(context_json,'$.authority_generation')=authority_generation
   AND json_extract(context_json,'$.daemon_epoch')=daemon_epoch
   AND json_extract(context_json,'$.previous_lease_id')=previous_lease_id
   AND json_extract(context_json,'$.next_lease_id')=next_lease_id
   AND json_extract(context_json,'$.next_fence')=next_fence
   AND json_extract(context_json,'$.previous_fence')<next_fence,0)),
 CHECK((state='prepared' AND dispatch_id IS NULL AND observation_object_hash IS NULL)
    OR (state IN ('handshake_resolved','outcome_unknown') AND dispatch_id IS NOT NULL AND observation_object_hash IS NULL)
    OR (state='observed' AND dispatch_id IS NOT NULL AND observation_object_hash IS NOT NULL)
    OR (state='disposed' AND observation_object_hash IS NOT NULL))
) STRICT;

CREATE TABLE terminal_disposition_observations (
 evidence_id TEXT PRIMARY KEY REFERENCES evidence(evidence_id) DEFERRABLE INITIALLY DEFERRED,
 terminal_id TEXT NOT NULL REFERENCES terminal_allocations(terminal_id),
 context_digest TEXT NOT NULL,
 observation_object_hash TEXT NOT NULL REFERENCES object_records(object_hash),
 dispatch_id TEXT REFERENCES action_dispatches(dispatch_id)
) STRICT;

CREATE TABLE terminal_input_intents (
 action_id TEXT PRIMARY KEY,
 terminal_id TEXT NOT NULL REFERENCES terminal_sessions(terminal_id),
 receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 command_id TEXT NOT NULL,
 actor_id TEXT NOT NULL,
 principal_id TEXT NOT NULL REFERENCES principals(principal_id),
 authority_generation TEXT NOT NULL,
 daemon_epoch INTEGER NOT NULL CHECK(daemon_epoch>=0),
 lease_id TEXT NOT NULL REFERENCES resource_leases(lease_id),
 resource_fence INTEGER NOT NULL CHECK(resource_fence BETWEEN 1 AND 9007199254740991),
 input_seq INTEGER NOT NULL CHECK(input_seq BETWEEN 1 AND 9007199254740991),
 payload_digest TEXT NOT NULL,
 payload_byte_length INTEGER NOT NULL CHECK(payload_byte_length BETWEEN 1 AND 65536),
 context_digest TEXT NOT NULL,
 context_json TEXT NOT NULL CHECK(json_valid(context_json)),
 state TEXT NOT NULL CHECK(state IN ('prepared','write_resolved','observed','outcome_unknown','not_dispatched','disposed')),
 revision INTEGER NOT NULL CHECK(revision>=1),
 dispatch_id TEXT UNIQUE REFERENCES action_dispatches(dispatch_id),
 observation_object_hash TEXT REFERENCES object_records(object_hash),
 renewal TEXT CHECK(renewal IS NULL OR renewal IN ('renewed','lease_expired','controller_changed','authority_changed','clock_uncertain','authority_blocked')),
 renewed_lease_expires_at INTEGER,
 disposition_evaluation_id TEXT,
 CHECK(COALESCE(json_extract(context_json,'$.schema_version')=1
  AND json_extract(context_json,'$.action_id')=action_id
  AND json_extract(context_json,'$.initial_action_id')!=action_id
  AND json_extract(context_json,'$.terminal_id')=terminal_id
  AND json_extract(context_json,'$.receipt_id')=receipt_id
  AND json_extract(context_json,'$.command_id')=command_id
  AND json_extract(context_json,'$.actor_id')=actor_id
  AND json_extract(context_json,'$.principal_id')=principal_id
  AND json_extract(context_json,'$.authority_generation')=authority_generation
  AND json_extract(context_json,'$.daemon_epoch')=daemon_epoch
  AND json_extract(context_json,'$.lease_id')=lease_id
  AND json_extract(context_json,'$.resource_fence')=resource_fence
  AND json_extract(context_json,'$.input_seq')=input_seq
  AND json_extract(context_json,'$.payload_digest')=payload_digest
  AND json_extract(context_json,'$.payload_byte_length')=payload_byte_length,0)),
 CHECK(json_type(context_json,'$.payload_bytes') IS NULL),
 CHECK((state='prepared' AND dispatch_id IS NULL AND observation_object_hash IS NULL AND disposition_evaluation_id IS NULL)
  OR(state IN ('write_resolved','outcome_unknown') AND dispatch_id IS NOT NULL AND observation_object_hash IS NULL AND disposition_evaluation_id IS NULL)
  OR(state='observed' AND dispatch_id IS NOT NULL AND observation_object_hash IS NOT NULL AND renewal IS NOT NULL AND disposition_evaluation_id IS NULL)
  OR(state='not_dispatched' AND dispatch_id IS NULL AND observation_object_hash IS NULL AND disposition_evaluation_id IS NOT NULL)
  OR(state='disposed' AND observation_object_hash IS NOT NULL)),
 CHECK((state='observed' AND renewal IS NOT NULL) OR (state!='observed' AND renewal IS NULL AND renewed_lease_expires_at IS NULL)),
 CHECK((renewal IS 'renewed' AND renewed_lease_expires_at IS NOT NULL) OR (renewal IS NOT 'renewed' AND renewed_lease_expires_at IS NULL))
) STRICT;

CREATE TABLE terminal_release_intents (
 action_id TEXT PRIMARY KEY,
 terminal_id TEXT NOT NULL REFERENCES terminal_sessions(terminal_id),
 receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 command_id TEXT NOT NULL,
 actor_id TEXT NOT NULL,
 principal_id TEXT NOT NULL REFERENCES principals(principal_id),
 authority_generation TEXT NOT NULL,
 daemon_epoch INTEGER NOT NULL CHECK(daemon_epoch>=0),
 lease_id TEXT NOT NULL REFERENCES resource_leases(lease_id),
 resource_fence INTEGER NOT NULL CHECK(resource_fence BETWEEN 1 AND 9007199254740991),
 control_revision INTEGER NOT NULL CHECK(control_revision BETWEEN 0 AND 9007199254740990),
 source_expires_at_ms INTEGER NOT NULL,
 context_digest TEXT NOT NULL,
 context_json TEXT NOT NULL CHECK(json_valid(context_json)),
 state TEXT NOT NULL CHECK(state IN ('prepared','retire_resolved','observed','outcome_unknown','not_dispatched','disposed')),
 revision INTEGER NOT NULL CHECK(revision>=1),
 dispatch_id TEXT UNIQUE REFERENCES action_dispatches(dispatch_id),
 observation_object_hash TEXT REFERENCES object_records(object_hash),
 refusal_event_id TEXT UNIQUE REFERENCES events(event_id),
 disposition_event_id TEXT UNIQUE REFERENCES events(event_id),
 CHECK(COALESCE(json_extract(context_json,'$.schema_version')=1
  AND json_extract(context_json,'$.action_id')=action_id
  AND json_extract(context_json,'$.initial_action_id')!=action_id
  AND json_extract(context_json,'$.terminal_id')=terminal_id
  AND json_extract(context_json,'$.receipt_id')=receipt_id
  AND json_extract(context_json,'$.command_id')=command_id
  AND json_extract(context_json,'$.actor_id')=actor_id
  AND json_extract(context_json,'$.principal_id')=principal_id
  AND json_extract(context_json,'$.authority_generation')=authority_generation
  AND json_extract(context_json,'$.daemon_epoch')=daemon_epoch
  AND json_extract(context_json,'$.lease_id')=lease_id
  AND json_extract(context_json,'$.resource_fence')=resource_fence
  AND json_extract(context_json,'$.control_revision')=control_revision
  AND json_extract(context_json,'$.source_expires_at_ms')=source_expires_at_ms,0)),
 CHECK((state='prepared' AND dispatch_id IS NULL AND observation_object_hash IS NULL AND refusal_event_id IS NULL AND disposition_event_id IS NULL)
  OR(state IN ('retire_resolved','outcome_unknown') AND dispatch_id IS NOT NULL AND observation_object_hash IS NULL AND refusal_event_id IS NULL AND disposition_event_id IS NULL)
  OR(state='observed' AND dispatch_id IS NOT NULL AND observation_object_hash IS NOT NULL AND refusal_event_id IS NULL AND disposition_event_id IS NULL)
  OR(state='not_dispatched' AND dispatch_id IS NULL AND observation_object_hash IS NULL AND refusal_event_id IS NOT NULL AND disposition_event_id IS NULL)
  OR(state='disposed' AND dispatch_id IS NOT NULL AND observation_object_hash IS NOT NULL AND refusal_event_id IS NULL AND disposition_event_id IS NOT NULL))
) STRICT;

CREATE TABLE terminal_renewal_intents (
 action_id TEXT PRIMARY KEY,
 terminal_id TEXT NOT NULL REFERENCES terminal_sessions(terminal_id),
 receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 command_id TEXT NOT NULL,
 actor_id TEXT NOT NULL,
 principal_id TEXT NOT NULL REFERENCES principals(principal_id),
 authority_generation TEXT NOT NULL,
 daemon_epoch INTEGER NOT NULL CHECK(daemon_epoch>=0),
 lease_id TEXT NOT NULL REFERENCES resource_leases(lease_id),
 resource_fence INTEGER NOT NULL CHECK(resource_fence BETWEEN 1 AND 9007199254740991),
 control_revision INTEGER NOT NULL CHECK(control_revision BETWEEN 0 AND 9007199254740991),
 previous_expires_at_ms INTEGER NOT NULL,
 proposed_expires_at_ms INTEGER NOT NULL CHECK(proposed_expires_at_ms>=previous_expires_at_ms),
 context_digest TEXT NOT NULL,
 context_json TEXT NOT NULL CHECK(json_valid(context_json)),
 state TEXT NOT NULL CHECK(state IN ('prepared','handshake_resolved','observed','outcome_unknown','disposed')),
 revision INTEGER NOT NULL CHECK(revision>=1),
 dispatch_id TEXT UNIQUE REFERENCES action_dispatches(dispatch_id),
 observation_object_hash TEXT REFERENCES object_records(object_hash),
 disposition_object_hash TEXT REFERENCES object_records(object_hash),
 disposition_receipt_id TEXT REFERENCES command_receipts(receipt_id), refusal_event_id TEXT REFERENCES events(event_id),
 CHECK(COALESCE(json_extract(context_json,'$.schema_version')=1
  AND json_extract(context_json,'$.action_id')=action_id
  AND json_extract(context_json,'$.initial_action_id')!=action_id
  AND json_extract(context_json,'$.terminal_id')=terminal_id
  AND json_extract(context_json,'$.receipt_id')=receipt_id
  AND json_extract(context_json,'$.command_id')=command_id
  AND json_extract(context_json,'$.actor_id')=actor_id
  AND json_extract(context_json,'$.principal_id')=principal_id
  AND json_extract(context_json,'$.authority_generation')=authority_generation
  AND json_extract(context_json,'$.daemon_epoch')=daemon_epoch
  AND json_extract(context_json,'$.lease_id')=lease_id
  AND json_extract(context_json,'$.resource_fence')=resource_fence
  AND json_extract(context_json,'$.control_revision')=control_revision
  AND json_extract(context_json,'$.previous_expires_at_ms')=previous_expires_at_ms
  AND json_extract(context_json,'$.proposed_expires_at_ms')=proposed_expires_at_ms,0)),
 CHECK((state='prepared' AND dispatch_id IS NULL AND observation_object_hash IS NULL AND disposition_object_hash IS NULL AND disposition_receipt_id IS NULL)
  OR(state IN ('handshake_resolved','outcome_unknown') AND dispatch_id IS NOT NULL AND observation_object_hash IS NULL AND disposition_object_hash IS NULL AND disposition_receipt_id IS NULL)
  OR(state='observed' AND dispatch_id IS NOT NULL AND observation_object_hash IS NOT NULL AND disposition_object_hash IS NULL AND disposition_receipt_id IS NULL)
  OR(state='disposed' AND dispatch_id IS NOT NULL AND observation_object_hash IS NULL AND disposition_object_hash IS NOT NULL AND disposition_receipt_id IS NOT NULL))
) STRICT;

CREATE TABLE terminal_renewal_transfer_links (
 renewal_action_id TEXT PRIMARY KEY REFERENCES terminal_renewal_intents(action_id),
 renewal_dispatch_id TEXT NOT NULL UNIQUE REFERENCES action_dispatches(dispatch_id),
 renewal_context_digest TEXT NOT NULL,
 transfer_action_id TEXT NOT NULL UNIQUE REFERENCES terminal_control_intents(action_id) DEFERRABLE INITIALLY DEFERRED,
 transfer_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED
) STRICT;

CREATE TABLE terminal_sessions (
    terminal_id TEXT PRIMARY KEY,
    process_id TEXT NOT NULL REFERENCES processes(process_id),
    owner_agent_id TEXT REFERENCES agents(agent_id),
    mission_id TEXT NOT NULL REFERENCES missions(mission_id),
    purpose_key TEXT NOT NULL,
    rows INTEGER NOT NULL CHECK (rows BETWEEN 1 AND 500),
    cols INTEGER NOT NULL CHECK (cols BETWEEN 1 AND 1000),
    lease_id TEXT NOT NULL REFERENCES resource_leases(lease_id),
    input_seq INTEGER NOT NULL CHECK (input_seq >= 0),
    durable_log_seq INTEGER NOT NULL CHECK (durable_log_seq >= 0),
    state TEXT NOT NULL CHECK (state IN ('preparing', 'ready', 'busy', 'detached', 'stopping', 'exited', 'suspect', 'unavailable'))
, control_revision INTEGER NOT NULL DEFAULT 0 CHECK(control_revision>=0)) STRICT;

CREATE TABLE work_intents (
 intent_id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES projects(project_id),
 mission_id TEXT REFERENCES missions(mission_id),
 category TEXT NOT NULL CHECK(length(category) > 0),
 objective TEXT NOT NULL CHECK(length(objective) > 0),
 constraints_json TEXT NOT NULL CHECK(json_valid(constraints_json) AND json_type(constraints_json) = 'array'),
 deadline_at_ms INTEGER,
 owner_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
 authority_generation TEXT NOT NULL,
 command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 revision INTEGER NOT NULL CHECK(revision >= 1),
 created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE workflow_drafts (
 draft_id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES projects(project_id),
 source_kind TEXT NOT NULL CHECK(source_kind IN ('text')),
 text_hash TEXT NOT NULL,
 text_utf8 BLOB NOT NULL CHECK(length(text_utf8)<=1048576),
 revision INTEGER NOT NULL CHECK(revision>=1),
 created_by_actor TEXT NOT NULL,
 created_at_ms INTEGER NOT NULL,
 updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE workflow_iterations (
    iteration_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id),
    loop_node_id TEXT NOT NULL,
    iteration_vector TEXT NOT NULL,
    state TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    UNIQUE (run_id, loop_node_id, iteration_vector)
) STRICT;

CREATE TABLE workflow_publication_versions (
    workflow_version_id TEXT PRIMARY KEY REFERENCES workflow_versions(workflow_version_id),
    workflow_id TEXT NOT NULL,
    version INTEGER NOT NULL CHECK (version BETWEEN 1 AND 4294967295),
    validation_report_id TEXT NOT NULL REFERENCES workflow_validation_reports(validation_report_id),
    UNIQUE (workflow_id, version)
) STRICT;

CREATE TABLE workflow_runs (
    run_id TEXT PRIMARY KEY,
    mission_id TEXT NOT NULL REFERENCES missions(mission_id),
    workflow_version_id TEXT NOT NULL REFERENCES workflow_versions(workflow_version_id),
    purpose TEXT NOT NULL DEFAULT 'operational' CHECK (purpose IN ('operational', 'evaluation')),
    candidate_ref TEXT,
    predecessor_run_id TEXT REFERENCES workflow_runs(run_id),
    selection_reason TEXT NOT NULL,
    selected_via_alias TEXT,
    effective_bundle_hash TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('prepared', 'running', 'paused', 'blocked', 'cancelling', 'succeeded', 'failed', 'cancelled')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    started_at_ms INTEGER NOT NULL,
    ended_at_ms INTEGER, max_step_activations INTEGER
    CHECK(max_step_activations BETWEEN 1 AND 100000), step_activations_used INTEGER
    CHECK(
        (max_step_activations IS NULL AND step_activations_used IS NULL)
        OR (max_step_activations IS NOT NULL AND step_activations_used IS NOT NULL
            AND step_activations_used BETWEEN 0 AND max_step_activations)
    ),
    data_workspace_id TEXT,
    CHECK (ended_at_ms IS NULL OR ended_at_ms >= started_at_ms)
) STRICT;

CREATE TABLE workflow_timers (
    timer_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id),
    step_id TEXT REFERENCES step_instances(step_id),
    timer_kind TEXT NOT NULL,
    due_at_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('armed', 'fired', 'cancelled')),
    fired_event_id TEXT REFERENCES events(event_id),
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;

CREATE TABLE workflow_validation_catalogues (
 project_id TEXT NOT NULL REFERENCES projects(project_id),
 catalogue_digest TEXT NOT NULL,
 manifest_jcs BLOB NOT NULL CHECK(length(manifest_jcs) > 0),
 PRIMARY KEY (project_id, catalogue_digest)
) STRICT;

CREATE TABLE workflow_validation_reports (
 validation_report_id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL,
 catalogue_digest TEXT NOT NULL,
 report_json TEXT NOT NULL CHECK(json_valid(report_json)),
 FOREIGN KEY (project_id, catalogue_digest)
   REFERENCES workflow_validation_catalogues(project_id, catalogue_digest)
) STRICT;

CREATE TABLE workflow_version_drafts (
 draft_id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES projects(project_id),
 workflow_version_id TEXT NOT NULL REFERENCES workflow_versions(workflow_version_id),
 source_workflow_id TEXT NOT NULL,
 source_version INTEGER NOT NULL CHECK (source_version BETWEEN 1 AND 4294967295),
 text_hash TEXT NOT NULL REFERENCES object_records(object_hash),
 revision INTEGER NOT NULL CHECK (revision >= 1),
 created_by_actor TEXT NOT NULL,
 created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE workflow_versions (
    workflow_version_id TEXT PRIMARY KEY,
    registry_version_id TEXT,
    schema_version INTEGER NOT NULL CHECK (schema_version >= 1),
    visibility TEXT NOT NULL DEFAULT 'published' CHECK (visibility IN ('published', 'qualification_only', 'deprecated', 'revoked')),
    content_hash TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
, publication_project_id TEXT REFERENCES projects(project_id)) STRICT;

CREATE TABLE worktrees (
    worktree_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    repo_id TEXT NOT NULL,
    canonical_path TEXT NOT NULL,
    state TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE integration_preparations (
    attempt_id TEXT PRIMARY KEY,
    actor_id TEXT NOT NULL,
    command_id TEXT NOT NULL,
    action_id TEXT NOT NULL UNIQUE,
    worktree_id TEXT NOT NULL UNIQUE REFERENCES worktrees(worktree_id),
    reservation_json TEXT NOT NULL CHECK (json_type(reservation_json) = 'object'),
    observation_json TEXT CHECK (observation_json IS NULL OR json_type(observation_json) = 'object'),
    UNIQUE (actor_id, command_id)
) STRICT;

-- ============================================================================
-- Catalogue V1 complet (schéma 33, ADR-23) : 25 tables STRICT complémentaires
-- ============================================================================

-- A. Autorisation, découverte, snapshots, index, dépendances & espaces de travail (6 tables)

CREATE TABLE authorization_evaluations (
    authorization_evaluation_id TEXT PRIMARY KEY,
    action_id TEXT NOT NULL REFERENCES actions(action_id),
    predecessor_id TEXT UNIQUE REFERENCES authorization_evaluations(authorization_evaluation_id),
    authority_generation TEXT NOT NULL,
    intent_digest TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('authorizing', 'authorized', 'approval_required', 'denied', 'retryable')),
    outcome TEXT,
    backoff_until_ms INTEGER,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    CHECK (predecessor_id IS NULL OR predecessor_id != authorization_evaluation_id)
) STRICT;

CREATE TABLE discovery_uses (
    use_id TEXT PRIMARY KEY,
    discovery_receipt_id TEXT NOT NULL REFERENCES discovery_receipts(discovery_receipt_id),
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    use_kind TEXT NOT NULL CHECK (use_kind IN ('authorization', 'creation_observation', 'completion_revalidation')),
    predecessor_use_id TEXT REFERENCES discovery_uses(use_id),
    action_id TEXT REFERENCES actions(action_id),
    target_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    target_version TEXT,
    target_digest TEXT,
    before_cursor_json TEXT CHECK (before_cursor_json IS NULL OR json_valid(before_cursor_json)),
    after_cursor_json TEXT CHECK (after_cursor_json IS NULL OR json_valid(after_cursor_json)),
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    recorded_at_ms INTEGER NOT NULL,
    CHECK (predecessor_use_id IS NULL OR predecessor_use_id != use_id)
) STRICT;

CREATE TABLE source_snapshots (
    snapshot_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    source_kind TEXT NOT NULL CHECK (source_kind IN ('git_snapshot', 'resource_snapshot', 'file_snapshot', 'registry_version')),
    source_ref TEXT NOT NULL,
    content_digest TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK (generation >= 1),
    consistency TEXT NOT NULL CHECK (consistency IN ('git_tree_coherent', 'atomic_fs_coherent', 'immutable_version_coherent', 'unverified', 'inconsistent')),
    manifest_object_hash TEXT REFERENCES object_records(object_hash),
    policy_revision INTEGER NOT NULL CHECK (policy_revision >= 0),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    observed_at_ms INTEGER NOT NULL,
    retained_until_ms INTEGER,
    state TEXT NOT NULL CHECK (state IN ('live', 'tombstone'))
) STRICT;

CREATE TABLE index_generations (
    generation_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    snapshot_id TEXT NOT NULL REFERENCES source_snapshots(snapshot_id),
    index_db_relpath TEXT NOT NULL,
    analyzer_profile_json TEXT NOT NULL CHECK (json_valid(analyzer_profile_json)),
    watermark_stream_id TEXT NOT NULL,
    watermark_sequence INTEGER NOT NULL CHECK (watermark_sequence >= 0),
    state TEXT NOT NULL CHECK (state IN ('building', 'active', 'previous', 'obsolete', 'failed')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    activated_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL,
    command_receipt_id TEXT REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED
) STRICT;

CREATE TABLE dependency_edges (
    dependency_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    producer_mission_id TEXT NOT NULL REFERENCES missions(mission_id),
    consumer_mission_id TEXT NOT NULL REFERENCES missions(mission_id),
    expected_resource_ref TEXT NOT NULL,
    condition_json TEXT NOT NULL CHECK (json_valid(condition_json)),
    state TEXT NOT NULL CHECK (state IN ('pending', 'satisfied', 'blocked', 'cancelled')),
    satisfied_evidence_id TEXT REFERENCES evidence(evidence_id),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    CHECK (producer_mission_id != consumer_mission_id)
) STRICT;

CREATE TABLE workspaces (
    workspace_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    kind TEXT NOT NULL CHECK (kind IN ('git_worktree', 'directory', 'document_scope')),
    worktree_id TEXT REFERENCES worktrees(worktree_id),
    root_path TEXT NOT NULL,
    active_snapshot_id TEXT REFERENCES source_snapshots(snapshot_id),
    state TEXT NOT NULL CHECK (state IN ('active', 'stale', 'retired')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

-- B. Connecteurs documentaires F013 (6 tables)

CREATE TABLE connector_accounts (
    connector_account_id TEXT PRIMARY KEY,
    provider_kind TEXT NOT NULL CHECK (provider_kind IN ('google_drive', 'microsoft_graph', 'notion', 'mcp')),
    client_profile TEXT NOT NULL CHECK (client_profile IN ('ovpt_official', 'bring_your_own', 'internal_token')),
    profile_ref TEXT,
    principal_issuer TEXT NOT NULL,
    principal_subject_type TEXT NOT NULL CHECK (principal_subject_type IN ('user', 'integration', 'service')),
    principal_subject_id TEXT NOT NULL,
    tenant_or_workspace_id TEXT,
    binding_digest TEXT NOT NULL,
    auth_generation INTEGER NOT NULL CHECK (auth_generation >= 1),
    secret_ref_id TEXT REFERENCES secret_references(secret_ref_id),
    consented_scopes_json TEXT NOT NULL CHECK (json_valid(consented_scopes_json)),
    state TEXT NOT NULL CHECK (state IN ('active', 'auth_required', 'access_revoked', 'access_unverified', 'identity_mismatch', 'disconnected')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE connector_account_connections (
    connection_id TEXT PRIMARY KEY,
    connector_account_id TEXT REFERENCES connector_accounts(connector_account_id),
    provider_kind TEXT NOT NULL CHECK (provider_kind IN ('google_drive', 'microsoft_graph', 'notion', 'mcp')),
    client_profile TEXT NOT NULL CHECK (client_profile IN ('ovpt_official', 'bring_your_own', 'internal_token')),
    profile_ref TEXT,
    requested_scopes_json TEXT NOT NULL CHECK (json_valid(requested_scopes_json)),
    state TEXT NOT NULL CHECK (state IN ('pending', 'user_action_required', 'connected', 'cancelled', 'expired', 'failed')),
    consent_url TEXT,
    remediation_json TEXT CHECK (remediation_json IS NULL OR json_valid(remediation_json)),
    failure_reason_code TEXT,
    command_receipt_id TEXT REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    expires_at_ms INTEGER NOT NULL,
    created_by_actor TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE connector_resources (
    resource_id TEXT PRIMARY KEY,
    connector_account_id TEXT NOT NULL REFERENCES connector_accounts(connector_account_id),
    provider_kind TEXT NOT NULL CHECK (provider_kind IN ('google_drive', 'microsoft_graph', 'notion', 'mcp')),
    resource_kind TEXT NOT NULL,
    provider_object_id TEXT NOT NULL,
    container_id TEXT,
    title TEXT NOT NULL,
    mime_type TEXT,
    parent_refs_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(parent_refs_json)),
    display_url TEXT,
    revision_hint TEXT,
    capabilities_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(capabilities_json)),
    access_state TEXT NOT NULL CHECK (access_state IN ('accessible', 'revoked', 'unverified', 'missing_or_hidden')),
    permissions_observed_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE connector_resource_snapshots (
    snapshot_id TEXT PRIMARY KEY,
    resource_id TEXT NOT NULL REFERENCES connector_resources(resource_id),
    connector_account_id TEXT NOT NULL REFERENCES connector_accounts(connector_account_id),
    auth_generation INTEGER NOT NULL CHECK (auth_generation >= 1),
    revision_ref TEXT NOT NULL,
    content_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    extraction_version TEXT NOT NULL,
    capture_consistency TEXT NOT NULL CHECK (capture_consistency IN ('immutable_version_coherent', 'unverified', 'inconsistent')),
    byte_count INTEGER NOT NULL CHECK (byte_count >= 0),
    evidence_ref TEXT REFERENCES evidence(evidence_id),
    observed_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE connector_assignments (
    assignment_id TEXT PRIMARY KEY,
    connector_account_id TEXT NOT NULL REFERENCES connector_accounts(connector_account_id),
    target_kind TEXT NOT NULL CHECK (target_kind IN ('resource', 'document_scope')),
    resource_id TEXT REFERENCES connector_resources(resource_id),
    scope_descriptor_json TEXT CHECK (scope_descriptor_json IS NULL OR json_valid(scope_descriptor_json)),
    owner_type TEXT NOT NULL CHECK (owner_type IN ('project', 'mission', 'agent', 'run', 'role', 'skill', 'workflow')),
    owner_id TEXT NOT NULL,
    access_mode TEXT NOT NULL CHECK (access_mode IN ('read_only', 'read_snapshot_pinned')),
    revision_policy TEXT NOT NULL CHECK (revision_policy IN ('latest_at_activation', 'pinned_revision')),
    pinned_snapshot_id TEXT REFERENCES connector_resource_snapshots(snapshot_id),
    state TEXT NOT NULL CHECK (state IN ('active', 'removed', 'access_revoked')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    CHECK ((target_kind = 'resource' AND resource_id IS NOT NULL AND scope_descriptor_json IS NULL)
        OR (target_kind = 'document_scope' AND resource_id IS NULL AND scope_descriptor_json IS NOT NULL))
) STRICT;

CREATE TABLE connector_watches (
    watch_id TEXT PRIMARY KEY,
    connector_account_id TEXT NOT NULL REFERENCES connector_accounts(connector_account_id),
    scope_json TEXT NOT NULL CHECK (json_valid(scope_json)),
    provider_cursor TEXT,
    poll_interval_s INTEGER NOT NULL CHECK (poll_interval_s BETWEEN 30 AND 86400),
    state TEXT NOT NULL CHECK (state IN ('active', 'paused', 'resync_required', 'error')),
    last_poll_at_ms INTEGER,
    last_error_code TEXT,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    updated_at_ms INTEGER NOT NULL
) STRICT;

-- C. Conversations, décisions, rapports & préparation guidée F004/F016 (6 tables)

CREATE TABLE conversations (
    conversation_id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(project_id),
    mission_id TEXT REFERENCES missions(mission_id),
    subject_kind TEXT NOT NULL CHECK (subject_kind IN ('project', 'mission', 'agent', 'goal', 'global')),
    subject_id TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    participants_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(participants_json)),
    state TEXT NOT NULL CHECK (state IN ('open', 'archived')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE conversation_messages (
    message_id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES conversations(conversation_id),
    sender_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    recipient_agent_id TEXT REFERENCES agents(agent_id),
    audience TEXT NOT NULL CHECK (audience IN ('direct', 'mission', 'n2_visible', 'project')),
    body_text TEXT NOT NULL,
    attachments_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(attachments_json)),
    visible_to_n2 INTEGER NOT NULL DEFAULT 1 CHECK (visible_to_n2 IN (0, 1)),
    needs_processing INTEGER NOT NULL DEFAULT 0 CHECK (needs_processing IN (0, 1)),
    scheduled_invocation_id TEXT REFERENCES invocations(invocation_id),
    causation_event_id TEXT REFERENCES events(event_id),
    command_receipt_id TEXT REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE conversation_turns (
    turn_id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES conversations(conversation_id),
    message_id TEXT NOT NULL UNIQUE REFERENCES conversation_messages(message_id),
    response_message_id TEXT UNIQUE REFERENCES conversation_messages(message_id),
    invocation_id TEXT NOT NULL UNIQUE REFERENCES invocations(invocation_id),
    agent_id TEXT NOT NULL REFERENCES agents(agent_id),
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    action_id TEXT NOT NULL UNIQUE,
    principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    command_receipt_id TEXT NOT NULL REFERENCES command_receipts(receipt_id),
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK(daemon_epoch>=0),
    context_json TEXT NOT NULL CHECK(json_valid(context_json)),
    context_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    state TEXT NOT NULL CHECK(state IN ('queued','running','succeeded','failed','cancelled','outcome_unknown')),
    cancel_requested INTEGER NOT NULL DEFAULT 0 CHECK(cancel_requested IN (0,1)),
    reason TEXT,
    output_json TEXT CHECK(output_json IS NULL OR json_valid(output_json)),
    transport_digest TEXT,
    local_server_key TEXT,
    local_attestation_json TEXT CHECK(local_attestation_json IS NULL OR json_valid(local_attestation_json)),
    response_object_hash TEXT REFERENCES object_records(object_hash),
    created_at_ms INTEGER NOT NULL,
    started_at_ms INTEGER,
    finished_at_ms INTEGER
) STRICT;
CREATE UNIQUE INDEX idx_conversation_turns_active ON conversation_turns(conversation_id) WHERE state IN ('queued','running');
CREATE INDEX idx_conversation_turns_invocation ON conversation_turns(invocation_id);
CREATE TRIGGER conversation_turn_context_immutable BEFORE UPDATE ON conversation_turns
WHEN NEW.turn_id IS NOT OLD.turn_id OR NEW.conversation_id IS NOT OLD.conversation_id
 OR NEW.message_id IS NOT OLD.message_id OR NEW.invocation_id IS NOT OLD.invocation_id
 OR NEW.agent_id IS NOT OLD.agent_id OR NEW.session_id IS NOT OLD.session_id
 OR NEW.action_id IS NOT OLD.action_id OR NEW.principal_id IS NOT OLD.principal_id
 OR NEW.command_receipt_id IS NOT OLD.command_receipt_id OR NEW.context_json IS NOT OLD.context_json
 OR NEW.context_hash IS NOT OLD.context_hash OR NEW.authority_generation IS NOT OLD.authority_generation
 OR NEW.daemon_epoch IS NOT OLD.daemon_epoch OR NEW.created_at_ms IS NOT OLD.created_at_ms
BEGIN SELECT RAISE(ABORT,'conversation turn context is immutable'); END;
CREATE TRIGGER conversation_turn_response_immutable BEFORE UPDATE ON conversation_turns
WHEN (OLD.response_message_id IS NOT NULL AND NEW.response_message_id IS NOT OLD.response_message_id)
 OR (OLD.output_json IS NOT NULL AND NEW.output_json IS NOT OLD.output_json)
 OR (OLD.transport_digest IS NOT NULL AND NEW.transport_digest IS NOT OLD.transport_digest)
 OR (OLD.local_server_key IS NOT NULL AND NEW.local_server_key IS NOT OLD.local_server_key)
 OR (OLD.local_attestation_json IS NOT NULL AND NEW.local_attestation_json IS NOT OLD.local_attestation_json)
 OR (OLD.response_object_hash IS NOT NULL AND NEW.response_object_hash IS NOT OLD.response_object_hash)
BEGIN SELECT RAISE(ABORT,'conversation response observation is immutable'); END;

CREATE TABLE domain_decisions (
    decision_id TEXT PRIMARY KEY,
    decision_kind TEXT NOT NULL CHECK (decision_kind IN ('goal_decision', 'mission_decision', 'accept_step', 'request_correction', 'declassification')),
    project_id TEXT REFERENCES projects(project_id),
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    verdict TEXT NOT NULL,
    owner_epoch INTEGER CHECK (owner_epoch IS NULL OR owner_epoch >= 0),
    reviewed_revision INTEGER NOT NULL CHECK (reviewed_revision >= 0),
    evidence_bundle_id TEXT,
    reason TEXT NOT NULL,
    payload_json TEXT NOT NULL CHECK (json_valid(payload_json)),
    decided_by_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE report_snapshots (
    report_id TEXT PRIMARY KEY,
    project_id TEXT REFERENCES projects(project_id),
    subject_kind TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    schema_version INTEGER NOT NULL CHECK (schema_version >= 1),
    boundary TEXT NOT NULL CHECK (boundary = 'current_transactional_snapshot'),
    as_of_stream_id TEXT NOT NULL,
    as_of_sequence INTEGER NOT NULL CHECK (as_of_sequence >= 0),
    access_policy_revision INTEGER NOT NULL CHECK (access_policy_revision >= 0),
    format TEXT NOT NULL CHECK (format IN ('json', 'markdown', 'html')),
    sections_json TEXT NOT NULL CHECK (json_valid(sections_json)),
    missing_sources_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(missing_sources_json)),
    source_evidence_ids_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(source_evidence_ids_json)),
    content_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    created_by_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    created_at_ms INTEGER NOT NULL,
    data_workspace_id TEXT
) STRICT;

CREATE TABLE guided_setup_validations (
    validation_id TEXT PRIMARY KEY,
    draft_id TEXT NOT NULL REFERENCES guided_setup_drafts(draft_id),
    draft_revision INTEGER NOT NULL CHECK (draft_revision >= 0),
    content_hash TEXT NOT NULL,
    template_version_id TEXT NOT NULL,
    catalogue_digest TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('valid', 'invalid', 'needs_prerequisites')),
    diagnostics_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(diagnostics_json)),
    missing_prerequisites_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(missing_prerequisites_json)),
    preview_digest TEXT NOT NULL,
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    validated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE guided_setup_applications (
    application_id TEXT PRIMARY KEY,
    draft_id TEXT NOT NULL UNIQUE REFERENCES guided_setup_drafts(draft_id),
    draft_revision INTEGER NOT NULL CHECK (draft_revision >= 0),
    content_hash TEXT NOT NULL,
    validation_id TEXT NOT NULL REFERENCES guided_setup_validations(validation_id),
    preview_digest TEXT NOT NULL,
    project_id TEXT REFERENCES projects(project_id),
    goal_id TEXT REFERENCES goals(goal_id),
    mission_id TEXT REFERENCES missions(mission_id),
    prepared_run_id TEXT REFERENCES workflow_runs(run_id),
    created_refs_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(created_refs_json)),
    reused_refs_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(reused_refs_json)),
    remaining_steps_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(remaining_steps_json)),
    applied_by_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    applied_at_ms INTEGER NOT NULL
) STRICT;

-- D. Simulations F006, publications Git F010, sécurité/reprise F017/F018 & automatisations F019 (7 tables)

CREATE TABLE workflow_simulations (
    simulation_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    draft_id TEXT REFERENCES workflow_drafts(draft_id),
    workflow_version_id TEXT REFERENCES workflow_versions(workflow_version_id),
    validation_report_id TEXT REFERENCES workflow_validation_reports(validation_report_id),
    source_digest TEXT NOT NULL,
    scenario_name TEXT NOT NULL,
    fixture_seed INTEGER NOT NULL,
    max_paths INTEGER NOT NULL CHECK (max_paths >= 1),
    explored_paths_count INTEGER NOT NULL CHECK (explored_paths_count >= 0),
    unexplored_branches_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(unexplored_branches_json)),
    assumptions_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(assumptions_json)),
    trace_json TEXT NOT NULL CHECK (json_valid(trace_json)),
    limitations_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(limitations_json)),
    result_status TEXT NOT NULL CHECK (result_status IN ('completed', 'bounded_partial', 'failed')),
    content_hash TEXT REFERENCES object_records(object_hash),
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    created_by_actor TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    CHECK ((draft_id IS NOT NULL) != (workflow_version_id IS NOT NULL)),
    CHECK (explored_paths_count <= max_paths)
) STRICT;

CREATE TABLE integration_publications (
    publication_id TEXT PRIMARY KEY,
    candidate_id TEXT NOT NULL REFERENCES integration_candidates(candidate_id),
    candidate_revision INTEGER NOT NULL CHECK (candidate_revision >= 0),
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    repo_id TEXT NOT NULL CHECK (length(repo_id) > 0),
    target_ref TEXT NOT NULL CHECK (length(target_ref) > 0),
    action_id TEXT NOT NULL UNIQUE REFERENCES actions(action_id),
    lease_id TEXT NOT NULL REFERENCES resource_leases(lease_id),
    lease_epoch INTEGER NOT NULL CHECK (lease_epoch >= 0),
    scope_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('intended', 'in_flight', 'published', 'failed', 'outcome_unknown', 'reconciled')),
    reconciliation_status TEXT CHECK (reconciliation_status IS NULL OR reconciliation_status IN ('effect_observed', 'desired_state_present', 'candidate_included', 'target_diverged', 'observation_unavailable', 'outcome_unknown')),
    observed_old_oid_json TEXT CHECK (observed_old_oid_json IS NULL OR json_valid(observed_old_oid_json)),
    observed_new_oid_json TEXT CHECK (observed_new_oid_json IS NULL OR json_valid(observed_new_oid_json)),
    evidence_id TEXT REFERENCES evidence(evidence_id),
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE secret_import_sessions (
    import_session_id TEXT PRIMARY KEY,
    namespace TEXT NOT NULL,
    purpose TEXT NOT NULL,
    secret_kind TEXT NOT NULL,
    target_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    scope_kind TEXT NOT NULL DEFAULT 'user',
    scope_id TEXT NOT NULL DEFAULT 'default',
    client_kind TEXT NOT NULL CHECK (client_kind IN ('gui_native', 'tui', 'cli')),
    secret_ref_id TEXT REFERENCES secret_references(secret_ref_id),
    state TEXT NOT NULL CHECK (state IN ('pending', 'awaiting_input', 'completed', 'cancelled', 'expired', 'failed')),
    failure_reason_code TEXT,
    expires_at_ms INTEGER NOT NULL,
    requested_by_actor TEXT NOT NULL,
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    CHECK (state != 'completed' OR secret_ref_id IS NOT NULL)
) STRICT;

CREATE TABLE recovery_reports (
    recovery_id TEXT PRIMARY KEY,
    authority_generation TEXT NOT NULL,
    daemon_epoch INTEGER NOT NULL CHECK (daemon_epoch >= 0),
    restore_id TEXT REFERENCES restore_imports(restore_id),
    state TEXT NOT NULL CHECK (state IN ('in_progress', 'degraded', 'blocked', 'completed')),
    inventory_coverage TEXT NOT NULL CHECK (inventory_coverage IN ('complete', 'partial', 'unknown')),
    unresolved_count INTEGER NOT NULL CHECK (unresolved_count >= 0),
    items_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(items_json)),
    frozen_scopes_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(frozen_scopes_json)),
    ready_scopes_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(ready_scopes_json)),
    capsule_ref TEXT,
    content_hash TEXT REFERENCES object_records(object_hash),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    started_at_ms INTEGER NOT NULL,
    completed_at_ms INTEGER,
    updated_at_ms INTEGER NOT NULL,
    CHECK (completed_at_ms IS NULL OR completed_at_ms >= started_at_ms)
) STRICT;

CREATE TABLE automation_drafts (
    draft_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    entry_id TEXT NOT NULL,
    origin_kind TEXT NOT NULL CHECK (origin_kind IN ('manual', 'learn', 'repair', 'derived')),
    source_automation_version_id TEXT REFERENCES automation_versions(automation_version_id),
    source_run_id TEXT REFERENCES workflow_runs(run_id),
    discovery_receipt_id TEXT REFERENCES discovery_receipts(discovery_receipt_id),
    design_invocation_id TEXT REFERENCES invocations(invocation_id),
    content_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    supported_modes_json TEXT NOT NULL DEFAULT '["replay"]' CHECK (json_valid(supported_modes_json)),
    validation_report_id TEXT REFERENCES evaluation_reports(evaluation_report_id),
    state TEXT NOT NULL CHECK (state IN ('draft', 'validated', 'published', 'archived')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_by_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE automation_evaluations (
    evaluation_id TEXT PRIMARY KEY,
    draft_id TEXT NOT NULL REFERENCES automation_drafts(draft_id),
    draft_revision INTEGER NOT NULL CHECK (draft_revision >= 0),
    candidate_content_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    qualification_workflow_version_id TEXT NOT NULL REFERENCES workflow_versions(workflow_version_id),
    evaluation_run_id TEXT NOT NULL UNIQUE REFERENCES workflow_runs(run_id),
    data_revision_id TEXT REFERENCES automation_data_revisions(data_revision_id),
    automation_mode TEXT NOT NULL CHECK (automation_mode IN ('replay', 'supervised')),
    model_policy TEXT NOT NULL CHECK (model_policy IN ('forbidden', 'allowed_bounded')),
    target_category TEXT NOT NULL CHECK (target_category IN ('simulation', 'fixture', 'test_service', 'live')),
    target_ref TEXT NOT NULL,
    evaluation_report_id TEXT REFERENCES evaluation_reports(evaluation_report_id),
    model_dispatch_count INTEGER NOT NULL DEFAULT 0 CHECK (model_dispatch_count >= 0),
    model_denied_attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (model_denied_attempt_count >= 0),
    state TEXT NOT NULL CHECK (state IN ('prepared', 'running', 'passed', 'failed', 'inconclusive', 'cancelled')),
    limitations_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(limitations_json)),
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    completed_at_ms INTEGER,
    CHECK ((automation_mode = 'replay' AND model_policy = 'forbidden')
        OR (automation_mode = 'supervised' AND model_policy = 'allowed_bounded')),
    CHECK (automation_mode != 'replay' OR model_dispatch_count = 0),
    CHECK (completed_at_ms IS NULL OR completed_at_ms >= created_at_ms)
) STRICT;

CREATE TABLE supervision_checkpoints (
    checkpoint_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id),
    step_id TEXT NOT NULL REFERENCES step_instances(step_id),
    checkpoint_name TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 1),
    observation_status TEXT NOT NULL CHECK (observation_status IN ('observed', 'unknown', 'expected_failure')),
    safe_to_continue INTEGER NOT NULL CHECK (safe_to_continue IN (0, 1)),
    effect_state TEXT NOT NULL,
    observation_evidence_id TEXT REFERENCES evidence(evidence_id),
    supervisor_invocation_id TEXT REFERENCES invocations(invocation_id),
    decision TEXT CHECK (decision IS NULL OR decision IN ('continue', 'reconcile', 'correct', 'escalate')),
    decision_reason TEXT,
    decision_evidence_bundle_id TEXT,
    state TEXT NOT NULL CHECK (state IN ('open', 'awaiting_supervision', 'decided', 'blocked', 'closed')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    created_at_ms INTEGER NOT NULL,
    decided_at_ms INTEGER,
    data_workspace_id TEXT,
    UNIQUE (run_id, step_id, ordinal),
    CHECK (decided_at_ms IS NULL OR decided_at_ms >= created_at_ms),
    CHECK (observation_status != 'unknown' OR safe_to_continue = 0),
    CHECK (decision IS NULL OR decision != 'continue' OR safe_to_continue = 1)
) STRICT;
CREATE UNIQUE INDEX configured_provider_profile_receipt ON provider_profiles(receipt_id);

CREATE UNIQUE INDEX configured_provider_profile_version ON provider_profiles(profile_id,profile_version);

CREATE INDEX idx_alerts_project
    ON alerts (project_id, state, created_at_ms DESC);

CREATE INDEX idx_alerts_state_blocking
    ON alerts (state, blocking, created_at_ms DESC);

CREATE UNIQUE INDEX idx_capacity_reservations_active_owner
ON capacity_reservations(pool_id, owner_type, owner_id)
WHERE state IN ('held', 'reconciling');

CREATE INDEX idx_command_receipts_lineage ON command_receipts(authority_generation, committed_at_ms);

CREATE INDEX idx_command_receipts_retention ON command_receipts(response_state, response_retained_until_ms);

CREATE UNIQUE INDEX idx_decision_chains_one_open
ON decision_chains(subject_kind, subject_id, category, coalesce(parent_chain_id, ''))
WHERE state IN ('open', 'stalled');

CREATE INDEX idx_events_aggregate ON events(aggregate_type, aggregate_id, aggregate_revision);

CREATE INDEX idx_events_recorded ON events(recorded_at_ms);

CREATE INDEX idx_events_stream_seq ON events(stream_id, sequence);

CREATE UNIQUE INDEX idx_invocation_attempts_one_active
ON invocation_attempts(invocation_id)
WHERE state IN ('admitted', 'running', 'checkpointing', 'reconciling');

CREATE UNIQUE INDEX idx_invocations_one_active_per_agent
ON invocations(agent_id) WHERE state NOT IN ('completed', 'failed', 'cancelled');

CREATE UNIQUE INDEX idx_mission_assignments_one_active
ON mission_assignments(mission_id, agent_id) WHERE state = 'active';

CREATE INDEX idx_object_pins_active ON object_pins(state, pin_kind, object_hash);

CREATE INDEX idx_outbox_state_next ON outbox(state, next_attempt_at_ms);

CREATE UNIQUE INDEX idx_resource_leases_one_active
ON resource_leases(authority_generation, resource_kind, resource_key)
WHERE state IN ('held', 'suspect', 'reconciling');

CREATE UNIQUE INDEX idx_sessions_one_open_per_agent
ON sessions(agent_id) WHERE state = 'open';

CREATE UNIQUE INDEX idx_terminal_sessions_reusable
ON terminal_sessions(mission_id, purpose_key)
WHERE state IN ('preparing', 'ready', 'busy', 'detached');

CREATE UNIQUE INDEX idx_workflow_runs_one_successor
ON workflow_runs(predecessor_run_id) WHERE predecessor_run_id IS NOT NULL;

CREATE INDEX provider_probe_mandates_scope ON provider_probe_mandates(scope_kind,scope_id);

CREATE UNIQUE INDEX terminal_allocations_active_property ON terminal_allocations(mission_id,purpose_key) WHERE state IN ('allocated','launch_resolved');

CREATE UNIQUE INDEX terminal_control_one_pending ON terminal_control_intents(terminal_id)
WHERE state IN ('prepared','handshake_resolved','outcome_unknown');

CREATE UNIQUE INDEX terminal_input_one_pending ON terminal_input_intents(terminal_id)
 WHERE state IN ('prepared','write_resolved','outcome_unknown');

CREATE UNIQUE INDEX terminal_input_sequence_reserved ON terminal_input_intents(terminal_id,input_seq)
 WHERE state!='not_dispatched';

CREATE UNIQUE INDEX terminal_release_command ON terminal_release_intents(actor_id,command_id,authority_generation);

CREATE UNIQUE INDEX terminal_release_one_pending ON terminal_release_intents(terminal_id)
 WHERE state IN ('prepared','retire_resolved','outcome_unknown');

CREATE UNIQUE INDEX terminal_renewal_command ON terminal_renewal_intents(actor_id,command_id,authority_generation);

CREATE UNIQUE INDEX terminal_renewal_one_pending ON terminal_renewal_intents(terminal_id)
 WHERE refusal_event_id IS NULL AND state IN ('prepared','handshake_resolved','outcome_unknown');

CREATE UNIQUE INDEX terminal_renewal_refusal_event ON terminal_renewal_intents(refusal_event_id)
 WHERE refusal_event_id IS NOT NULL;

CREATE INDEX workflow_drafts_project ON workflow_drafts(project_id, draft_id);

-- Index V1 (schéma 33)
CREATE INDEX idx_auth_eval_action ON authorization_evaluations(action_id, revision);

CREATE INDEX idx_discovery_uses_receipt ON discovery_uses(discovery_receipt_id, recorded_at_ms);

CREATE INDEX idx_discovery_uses_target ON discovery_uses(target_kind, target_id);

CREATE INDEX idx_source_snapshots_project ON source_snapshots(project_id, source_kind, observed_at_ms DESC);

CREATE UNIQUE INDEX idx_index_generations_one_active
ON index_generations(project_id) WHERE state = 'active';

CREATE INDEX idx_dep_edges_consumer ON dependency_edges(consumer_mission_id, state);

CREATE INDEX idx_dep_edges_producer ON dependency_edges(producer_mission_id, state);

CREATE INDEX idx_workspaces_project ON workspaces(project_id, state);

CREATE INDEX idx_connector_accounts_provider ON connector_accounts(provider_kind, state);

CREATE INDEX idx_connector_connections_state ON connector_account_connections(state, expires_at_ms);

CREATE INDEX idx_connector_resources_account ON connector_resources(connector_account_id, access_state);

CREATE UNIQUE INDEX idx_connector_resources_account_container_obj
ON connector_resources(connector_account_id, COALESCE(container_id, ''), provider_object_id);

CREATE INDEX idx_connector_snapshots_resource ON connector_resource_snapshots(resource_id, observed_at_ms DESC);

CREATE INDEX idx_connector_assignments_owner ON connector_assignments(owner_type, owner_id, state);

CREATE INDEX idx_connector_watches_account ON connector_watches(connector_account_id, state);

CREATE INDEX idx_conversations_project ON conversations(project_id, updated_at_ms DESC);

CREATE INDEX idx_conversations_mission ON conversations(mission_id);

CREATE INDEX idx_conv_messages_conv ON conversation_messages(conversation_id, created_at_ms);

CREATE INDEX idx_conv_messages_recipient ON conversation_messages(recipient_agent_id, needs_processing);

CREATE INDEX idx_domain_decisions_subject ON domain_decisions(subject_kind, subject_id, created_at_ms DESC);

CREATE INDEX idx_domain_decisions_project ON domain_decisions(project_id, decision_kind, created_at_ms DESC);

CREATE INDEX idx_report_snapshots_subject ON report_snapshots(subject_kind, subject_id, created_at_ms DESC);

CREATE INDEX idx_report_snapshots_project ON report_snapshots(project_id, created_at_ms DESC);

CREATE INDEX idx_guided_setup_drafts_project ON guided_setup_drafts(project_id, state, saved_at_ms DESC);

CREATE INDEX idx_guided_setup_validations_draft ON guided_setup_validations(draft_id, draft_revision, validated_at_ms DESC);

CREATE INDEX idx_guided_setup_applications_project ON guided_setup_applications(project_id, applied_at_ms DESC);

CREATE INDEX idx_workflow_simulations_project ON workflow_simulations(project_id, created_at_ms DESC);

CREATE INDEX idx_workflow_simulations_draft ON workflow_simulations(draft_id, created_at_ms DESC);

CREATE INDEX idx_integration_publications_candidate ON integration_publications(candidate_id, created_at_ms DESC);

CREATE INDEX idx_integration_publications_project ON integration_publications(project_id, state);

CREATE INDEX idx_secret_import_sessions_state ON secret_import_sessions(state, expires_at_ms);

CREATE INDEX idx_recovery_reports_lineage ON recovery_reports(authority_generation, daemon_epoch DESC);

CREATE INDEX idx_automation_data_revisions_source ON automation_data_revisions(source_binding_id, created_at_ms DESC);

CREATE INDEX idx_automation_drafts_project ON automation_drafts(project_id, state, updated_at_ms DESC);

CREATE INDEX idx_automation_drafts_entry ON automation_drafts(project_id, entry_id);

CREATE INDEX idx_automation_evaluations_draft ON automation_evaluations(draft_id, draft_revision, created_at_ms DESC);

CREATE INDEX idx_automation_evaluations_state ON automation_evaluations(state, created_at_ms DESC);

CREATE INDEX idx_supervision_checkpoints_run ON supervision_checkpoints(run_id, ordinal);

CREATE INDEX idx_supervision_checkpoints_state ON supervision_checkpoints(state, created_at_ms DESC);

-- Index chauds et partiels BUG-P1-8
CREATE INDEX idx_missions_project_state ON missions(project_id, state);

CREATE INDEX idx_workflow_runs_mission_run ON workflow_runs(mission_id, run_id);

CREATE INDEX idx_tasks_mission ON tasks(mission_id);

CREATE INDEX idx_actions_run ON actions(run_id);

CREATE INDEX idx_actions_invocation ON actions(invocation_id);

CREATE INDEX idx_actions_state ON actions(state);

CREATE INDEX idx_capacity_reservations_pool_state ON capacity_reservations(pool_id, state);

CREATE INDEX idx_events_tombstone_stream_seq ON events(stream_id, sequence) WHERE payload_state = 'tombstone';

CREATE TRIGGER trg_command_receipts_immutable_fields
BEFORE UPDATE ON command_receipts
FOR EACH ROW
WHEN NEW.actor_id != OLD.actor_id
  OR NEW.command_id != OLD.command_id
  OR NEW.authority_generation != OLD.authority_generation
  OR NEW.receipt_id != OLD.receipt_id
  OR NEW.command_digest != OLD.command_digest
  OR NEW.state != OLD.state
  OR NEW.response_retained_until_ms < OLD.response_retained_until_ms
  OR (OLD.response_state = 'tombstone' AND NEW.response_state = 'full')
BEGIN
    SELECT RAISE(ABORT, 'command_receipts immutable key/digest/lineage/retention violation');
END;

CREATE TRIGGER trg_events_no_physical_delete
BEFORE DELETE ON events
BEGIN
    SELECT RAISE(ABORT, 'events rows must never be physically deleted');
END;

CREATE TRIGGER trg_agents_immutable_creator
BEFORE UPDATE ON agents
FOR EACH ROW
WHEN NEW.created_by_agent_id IS NOT OLD.created_by_agent_id
BEGIN
    SELECT RAISE(ABORT, 'agents.created_by_agent_id is immutable');
END;

CREATE TRIGGER trg_evidence_no_claim_to_observation
BEFORE UPDATE ON evidence
FOR EACH ROW
WHEN OLD.kind = 'claim' AND NEW.kind = 'observation'
BEGIN
    SELECT RAISE(ABORT, 'cannot convert claim to observation by update');
END;

CREATE TRIGGER broker_intents_no_update BEFORE UPDATE ON broker_intents BEGIN SELECT RAISE(ABORT,'broker intent immutable'); END;

CREATE TRIGGER broker_intents_no_delete BEFORE DELETE ON broker_intents BEGIN SELECT RAISE(ABORT,'broker intent immutable'); END;

CREATE TRIGGER broker_phase_records_no_update BEFORE UPDATE ON broker_phase_records BEGIN SELECT RAISE(ABORT,'broker phase immutable'); END;

CREATE TRIGGER broker_phase_records_no_delete BEFORE DELETE ON broker_phase_records BEGIN SELECT RAISE(ABORT,'broker phase immutable'); END;

CREATE TRIGGER broker_dispatches_no_update BEFORE UPDATE ON broker_dispatches BEGIN SELECT RAISE(ABORT,'broker dispatch immutable'); END;

CREATE TRIGGER broker_dispatches_no_delete BEFORE DELETE ON broker_dispatches BEGIN SELECT RAISE(ABORT,'broker dispatch immutable'); END;

CREATE TRIGGER admission_evidence_insert AFTER INSERT ON evidence BEGIN UPDATE admission_observation_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_evidence_update AFTER UPDATE ON evidence BEGIN UPDATE admission_observation_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_evidence_delete AFTER DELETE ON evidence BEGIN UPDATE admission_observation_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_eligibility_insert AFTER INSERT ON admission_eligibility_observations BEGIN UPDATE admission_observation_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_eligibility_immutable BEFORE UPDATE ON admission_eligibility_observations BEGIN SELECT RAISE(ABORT,'eligibility observation immutable'); END;

CREATE TRIGGER admission_eligibility_durable BEFORE DELETE ON admission_eligibility_observations BEGIN SELECT RAISE(ABORT,'eligibility observation durable'); END;

CREATE TRIGGER execution_checkpoint_observation_immutable BEFORE UPDATE ON execution_checkpoint_observations BEGIN SELECT RAISE(ABORT,'checkpoint observation immutable'); END;

CREATE TRIGGER execution_checkpoint_observation_durable BEFORE DELETE ON execution_checkpoint_observations BEGIN SELECT RAISE(ABORT,'checkpoint observation durable'); END;

CREATE TRIGGER admission_source_actions_insert AFTER INSERT ON actions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_actions_update AFTER UPDATE ON actions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_actions_delete AFTER DELETE ON actions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_action_dispatches_insert AFTER INSERT ON action_dispatches BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_action_dispatches_update AFTER UPDATE ON action_dispatches BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_action_dispatches_delete AFTER DELETE ON action_dispatches BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_model_calls_insert AFTER INSERT ON model_calls BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_model_calls_update AFTER UPDATE ON model_calls BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_model_calls_delete AFTER DELETE ON model_calls BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_processes_insert AFTER INSERT ON processes BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_processes_update AFTER UPDATE ON processes BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_processes_delete AFTER DELETE ON processes BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_workflow_versions_insert AFTER INSERT ON workflow_versions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_workflow_versions_update AFTER UPDATE ON workflow_versions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_workflow_versions_delete AFTER DELETE ON workflow_versions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_workflow_timers_insert AFTER INSERT ON workflow_timers BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_workflow_timers_update AFTER UPDATE ON workflow_timers BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_workflow_timers_delete AFTER DELETE ON workflow_timers BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_registry_entries_insert AFTER INSERT ON registry_entries BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_registry_entries_update AFTER UPDATE ON registry_entries BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_registry_entries_delete AFTER DELETE ON registry_entries BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_registry_versions_insert AFTER INSERT ON registry_versions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_registry_versions_update AFTER UPDATE ON registry_versions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_registry_versions_delete AFTER DELETE ON registry_versions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_registry_bindings_insert AFTER INSERT ON registry_bindings BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_registry_bindings_update AFTER UPDATE ON registry_bindings BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_registry_bindings_delete AFTER DELETE ON registry_bindings BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_automation_versions_insert AFTER INSERT ON automation_versions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_automation_versions_update AFTER UPDATE ON automation_versions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_automation_versions_delete AFTER DELETE ON automation_versions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_automation_runs_insert AFTER INSERT ON automation_runs BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_automation_runs_update AFTER UPDATE ON automation_runs BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_automation_runs_delete AFTER DELETE ON automation_runs BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_events_insert AFTER INSERT ON events BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_events_update AFTER UPDATE ON events BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_events_delete AFTER DELETE ON events BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_checkpoint_requests_insert AFTER INSERT ON execution_checkpoint_requests BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_checkpoint_requests_update AFTER UPDATE ON execution_checkpoint_requests BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_checkpoint_requests_delete AFTER DELETE ON execution_checkpoint_requests BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_daemon_state_insert AFTER INSERT ON daemon_state BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_daemon_state_update AFTER UPDATE ON daemon_state BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_daemon_state_delete AFTER DELETE ON daemon_state BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_capacity_pools_insert AFTER INSERT ON capacity_pools BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_capacity_pools_update AFTER UPDATE ON capacity_pools BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_capacity_pools_delete AFTER DELETE ON capacity_pools BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_capacity_reservations_insert AFTER INSERT ON capacity_reservations BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_capacity_reservations_update AFTER UPDATE ON capacity_reservations BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_capacity_reservations_delete AFTER DELETE ON capacity_reservations BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_reservation_owners_insert AFTER INSERT ON execution_reservation_owners BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_reservation_owners_update AFTER UPDATE ON execution_reservation_owners BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_reservation_owners_delete AFTER DELETE ON execution_reservation_owners BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_projects_insert AFTER INSERT ON projects BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_projects_update AFTER UPDATE ON projects BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_projects_delete AFTER DELETE ON projects BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_principals_insert AFTER INSERT ON principals BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_principals_update AFTER UPDATE ON principals BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_principals_delete AFTER DELETE ON principals BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_agents_insert AFTER INSERT ON agents BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_agents_update AFTER UPDATE ON agents BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_agents_delete AFTER DELETE ON agents BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_sessions_insert AFTER INSERT ON sessions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_sessions_update AFTER UPDATE ON sessions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_sessions_delete AFTER DELETE ON sessions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_context_manifests_insert AFTER INSERT ON context_manifests BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_context_manifests_update AFTER UPDATE ON context_manifests BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_context_manifests_delete AFTER DELETE ON context_manifests BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_effective_bundles_insert AFTER INSERT ON effective_bundles BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_effective_bundles_update AFTER UPDATE ON effective_bundles BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_effective_bundles_delete AFTER DELETE ON effective_bundles BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_invocations_insert AFTER INSERT ON invocations BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_invocations_update AFTER UPDATE ON invocations BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_invocations_delete AFTER DELETE ON invocations BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_invocation_attempts_insert AFTER INSERT ON invocation_attempts BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_invocation_attempts_update AFTER UPDATE ON invocation_attempts BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_invocation_attempts_delete AFTER DELETE ON invocation_attempts BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_replay_workers_insert AFTER INSERT ON replay_workers BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_replay_workers_update AFTER UPDATE ON replay_workers BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_replay_workers_delete AFTER DELETE ON replay_workers BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_provider_probes_insert AFTER INSERT ON provider_probes BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_provider_probes_update AFTER UPDATE ON provider_probes BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_provider_probes_delete AFTER DELETE ON provider_probes BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_provider_profiles_insert AFTER INSERT ON provider_profiles BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_provider_profiles_update AFTER UPDATE ON provider_profiles BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_provider_profiles_delete AFTER DELETE ON provider_profiles BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_workflow_runs_insert AFTER INSERT ON workflow_runs BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_workflow_runs_update AFTER UPDATE ON workflow_runs BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_workflow_runs_delete AFTER DELETE ON workflow_runs BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_step_instances_insert AFTER INSERT ON step_instances BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_step_instances_update AFTER UPDATE ON step_instances BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_step_instances_delete AFTER DELETE ON step_instances BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_tasks_insert AFTER INSERT ON tasks BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_tasks_update AFTER UPDATE ON tasks BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_tasks_delete AFTER DELETE ON tasks BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_missions_insert AFTER INSERT ON missions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_missions_update AFTER UPDATE ON missions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_missions_delete AFTER DELETE ON missions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_security_policies_insert AFTER INSERT ON security_policies BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_security_policies_update AFTER UPDATE ON security_policies BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_security_policies_delete AFTER DELETE ON security_policies BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_subject_suspensions_insert AFTER INSERT ON subject_suspensions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_subject_suspensions_update AFTER UPDATE ON subject_suspensions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_subject_suspensions_delete AFTER DELETE ON subject_suspensions BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_settings_insert AFTER INSERT ON settings BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_settings_update AFTER UPDATE ON settings BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_settings_delete AFTER DELETE ON settings BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_guard_configs_insert AFTER INSERT ON guard_configs BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_guard_configs_update AFTER UPDATE ON guard_configs BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_guard_configs_delete AFTER DELETE ON guard_configs BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_secret_references_insert AFTER INSERT ON secret_references BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_secret_references_update AFTER UPDATE ON secret_references BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_secret_references_delete AFTER DELETE ON secret_references BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_recovery_scope_freezes_insert AFTER INSERT ON recovery_scope_freezes BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_recovery_scope_freezes_update AFTER UPDATE ON recovery_scope_freezes BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_recovery_scope_freezes_delete AFTER DELETE ON recovery_scope_freezes BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_resource_leases_insert AFTER INSERT ON resource_leases BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_resource_leases_update AFTER UPDATE ON resource_leases BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_resource_leases_delete AFTER DELETE ON resource_leases BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_resource_fences_insert AFTER INSERT ON resource_fences BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_resource_fences_update AFTER UPDATE ON resource_fences BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_resource_fences_delete AFTER DELETE ON resource_fences BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_budget_accounts_insert AFTER INSERT ON budget_accounts BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_budget_accounts_update AFTER UPDATE ON budget_accounts BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_budget_accounts_delete AFTER DELETE ON budget_accounts BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_budget_reservations_insert AFTER INSERT ON budget_reservations BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_budget_reservations_update AFTER UPDATE ON budget_reservations BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_budget_reservations_delete AFTER DELETE ON budget_reservations BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_object_records_insert AFTER INSERT ON object_records BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_object_records_update AFTER UPDATE ON object_records BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_object_records_delete AFTER DELETE ON object_records BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_fairness_insert AFTER INSERT ON execution_fairness BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_fairness_update AFTER UPDATE ON execution_fairness BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_fairness_delete AFTER DELETE ON execution_fairness BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_scheduler_state_insert AFTER INSERT ON execution_scheduler_state BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_scheduler_state_update AFTER UPDATE ON execution_scheduler_state BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_execution_scheduler_state_delete AFTER DELETE ON execution_scheduler_state BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER provider_probe_contexts_no_update BEFORE UPDATE ON provider_probe_contexts BEGIN SELECT RAISE(ABORT,'provider probe context immutable'); END;

CREATE TRIGGER provider_probe_contexts_no_delete BEFORE DELETE ON provider_probe_contexts BEGIN SELECT RAISE(ABORT,'provider probe context durable'); END;

CREATE TRIGGER admission_source_probe_context_insert AFTER INSERT ON provider_probe_contexts BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_probe_context_update AFTER UPDATE ON provider_probe_contexts BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_probe_context_delete AFTER DELETE ON provider_probe_contexts BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER model_call_context_owner BEFORE INSERT ON model_call_manifests
WHEN NOT EXISTS (
 SELECT 1 FROM model_calls c
 LEFT JOIN invocations i ON i.invocation_id=c.invocation_id
 LEFT JOIN context_manifests x ON x.manifest_id=NEW.context_manifest_id
 LEFT JOIN provider_probe_contexts p ON p.probe_id=NEW.provider_probe_context_id
 WHERE c.model_call_id=NEW.model_call_id AND
 ((NEW.context_kind='invocation_context' AND c.owner_kind='invocation' AND x.session_id=i.session_id)
 OR (NEW.context_kind='provider_probe_context' AND c.owner_kind='provider_probe' AND p.probe_id=c.provider_probe_id)))
BEGIN SELECT RAISE(ABORT,'model context does not belong to model origin'); END;

CREATE TRIGGER model_call_manifests_no_update BEFORE UPDATE ON model_call_manifests BEGIN SELECT RAISE(ABORT,'model call manifest immutable'); END;

CREATE TRIGGER model_call_manifests_no_delete BEFORE DELETE ON model_call_manifests BEGIN SELECT RAISE(ABORT,'model call manifest durable'); END;

CREATE TRIGGER admission_source_model_call_manifests_insert AFTER INSERT ON model_call_manifests BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_model_call_manifests_update AFTER UPDATE ON model_call_manifests BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_model_call_manifests_delete AFTER DELETE ON model_call_manifests BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER terminal_allocation_initial_state BEFORE INSERT ON terminal_allocations
WHEN NEW.state!='allocated' OR NEW.revision!=1 BEGIN SELECT RAISE(ABORT,'terminal preparation must start allocated'); END;

CREATE TRIGGER terminal_allocation_immutable BEFORE UPDATE ON terminal_allocations
WHEN NEW.terminal_id IS NOT OLD.terminal_id OR NEW.receipt_id IS NOT OLD.receipt_id OR NEW.action_id IS NOT OLD.action_id OR NEW.process_id IS NOT OLD.process_id OR NEW.process_run_uuid IS NOT OLD.process_run_uuid OR NEW.principal_id IS NOT OLD.principal_id OR NEW.mission_id IS NOT OLD.mission_id OR NEW.project_id IS NOT OLD.project_id OR NEW.purpose_key IS NOT OLD.purpose_key OR NEW.lease_id IS NOT OLD.lease_id OR NEW.preparation_digest IS NOT OLD.preparation_digest OR NEW.context_digest IS NOT OLD.context_digest OR NEW.context_json IS NOT OLD.context_json
BEGIN SELECT RAISE(ABORT,'terminal preparation immutable'); END;

CREATE TRIGGER terminal_allocation_transition BEFORE UPDATE ON terminal_allocations
WHEN NOT((OLD.state='allocated' AND NEW.state='launch_resolved' AND NEW.revision=OLD.revision+1) OR (OLD.state IN ('allocated','launch_resolved') AND NEW.state='retired' AND NEW.revision=OLD.revision+1 AND NEW.dispatch_id IS OLD.dispatch_id AND NEW.resolved_at_ms IS OLD.resolved_at_ms))
BEGIN SELECT RAISE(ABORT,'terminal preparation transition invalid'); END;

CREATE TRIGGER terminal_disposition_causality BEFORE INSERT ON terminal_disposition_observations
WHEN EXISTS(SELECT 1 FROM evidence WHERE evidence_id=NEW.evidence_id) OR NOT EXISTS(
 SELECT 1 FROM terminal_allocations t WHERE t.terminal_id=NEW.terminal_id AND t.context_digest=NEW.context_digest
 AND ((NEW.dispatch_id IS NULL AND t.state='allocated' AND NOT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id=t.action_id))
 OR (NEW.dispatch_id IS NOT NULL AND t.state='launch_resolved' AND t.dispatch_id=NEW.dispatch_id
 AND EXISTS(SELECT 1 FROM action_dispatches d WHERE d.dispatch_id=NEW.dispatch_id AND d.action_id=t.action_id))))
BEGIN SELECT RAISE(ABORT,'terminal disposition must precede its new evidence after the exact marker'); END;

CREATE TRIGGER terminal_disposition_evidence BEFORE INSERT ON evidence
WHEN EXISTS(SELECT 1 FROM terminal_disposition_observations o WHERE o.evidence_id=NEW.evidence_id) AND NOT EXISTS(
 SELECT 1 FROM terminal_disposition_observations o JOIN terminal_allocations t ON t.terminal_id=o.terminal_id
 JOIN principals p ON p.principal_id=NEW.producer_id JOIN object_records r ON r.object_hash=NEW.object_hash
 WHERE o.evidence_id=NEW.evidence_id AND NEW.kind='observation' AND NEW.schema_version=1 AND NEW.availability='available'
 AND p.state='active' AND p.principal_kind IN ('service','system') AND r.state='live' AND NEW.object_hash=o.observation_object_hash
 AND (o.dispatch_id IS NULL OR EXISTS(SELECT 1 FROM action_dispatches d WHERE d.dispatch_id=o.dispatch_id AND NEW.observed_at_ms>=d.started_at_ms))
 AND NEW.snapshot_ref='terminal-disposition:v1:'||o.context_digest
 AND (NEW.action_id=t.action_id OR (NEW.action_id IS NULL AND NOT EXISTS(SELECT 1 FROM actions WHERE action_id=t.action_id))))
BEGIN SELECT RAISE(ABORT,'terminal disposition evidence is not an attributable observation'); END;

CREATE TRIGGER terminal_disposition_immutable BEFORE UPDATE ON terminal_disposition_observations BEGIN SELECT RAISE(ABORT,'terminal disposition immutable'); END;

CREATE TRIGGER terminal_disposition_durable BEFORE DELETE ON terminal_disposition_observations BEGIN SELECT RAISE(ABORT,'terminal disposition durable'); END;

CREATE TRIGGER terminal_disposition_evidence_immutable BEFORE UPDATE ON evidence
WHEN EXISTS(SELECT 1 FROM terminal_disposition_observations WHERE evidence_id=OLD.evidence_id)
AND (NEW.evidence_id IS NOT OLD.evidence_id OR NEW.kind IS NOT OLD.kind OR NEW.action_id IS NOT OLD.action_id OR NEW.snapshot_ref IS NOT OLD.snapshot_ref OR NEW.object_hash IS NOT OLD.object_hash OR NEW.producer_id IS NOT OLD.producer_id OR NEW.observed_at_ms IS NOT OLD.observed_at_ms OR NEW.schema_version IS NOT OLD.schema_version)
BEGIN SELECT RAISE(ABORT,'terminal disposition evidence binding immutable'); END;

CREATE TRIGGER terminal_allocation_retirement_proof BEFORE UPDATE ON terminal_allocations
WHEN NEW.state='retired' AND NOT EXISTS(
 SELECT 1 FROM evidence e JOIN object_records r ON r.object_hash=e.object_hash JOIN principals p ON p.principal_id=e.producer_id
 JOIN terminal_disposition_observations o ON o.evidence_id=e.evidence_id
 WHERE e.evidence_id=NEW.retirement_evidence_id AND o.terminal_id=OLD.terminal_id AND o.context_digest=OLD.context_digest
 AND o.dispatch_id IS OLD.dispatch_id AND e.object_hash=o.observation_object_hash AND e.kind='observation' AND e.schema_version=1 AND e.availability='available'
 AND r.state='live' AND p.state='active' AND p.principal_kind IN ('service','system')
 AND e.snapshot_ref='terminal-disposition:v1:'||OLD.context_digest
 AND (e.action_id=OLD.action_id OR (e.action_id IS NULL AND NOT EXISTS(SELECT 1 FROM actions WHERE action_id=OLD.action_id)))
 AND (o.dispatch_id IS NOT NULL OR NOT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id=OLD.action_id))
 AND NOT EXISTS(SELECT 1 FROM actions a WHERE a.action_id=OLD.action_id AND (a.authority_generation IS NOT json_extract(OLD.context_json,'$.authority_generation') OR a.daemon_epoch IS NOT json_extract(OLD.context_json,'$.daemon_epoch') OR a.fence!=0 OR a.origin_kind!='control_plane' OR a.control_principal_id IS NOT OLD.principal_id))
 AND NOT EXISTS(SELECT 1 FROM terminal_sessions s WHERE s.terminal_id=OLD.terminal_id AND NOT EXISTS(
 SELECT 1 FROM processes q WHERE q.process_id=s.process_id AND q.process_id=OLD.process_id AND q.process_run_uuid=OLD.process_run_uuid
 AND q.action_id=OLD.action_id AND q.authority_generation=json_extract(OLD.context_json,'$.authority_generation') AND q.state='exited' AND s.state='exited' AND s.mission_id=OLD.mission_id
 AND s.purpose_key=OLD.purpose_key AND s.owner_agent_id IS NULL
 AND (s.lease_id=OLD.lease_id OR (OLD.dispatch_id IS NOT NULL AND EXISTS(
 SELECT 1 FROM terminal_control_intents control JOIN actions effect ON effect.action_id=control.action_id
 JOIN resource_leases current ON current.lease_id=control.next_lease_id
 JOIN resource_leases initial ON initial.lease_id=OLD.lease_id
 WHERE control.terminal_id=OLD.terminal_id AND control.next_lease_id=s.lease_id
 AND control.state='observed' AND control.observation_object_hash IS NOT NULL AND effect.state='observed_success'
 AND json_extract(control.context_json,'$.initial_context_digest')=OLD.context_digest
 AND json_extract(control.context_json,'$.process_run_uuid')=OLD.process_run_uuid
 AND control.principal_id=OLD.principal_id AND control.authority_generation=json_extract(OLD.context_json,'$.authority_generation')
 AND current.state='released' AND current.resource_kind='terminal' AND current.resource_key=initial.resource_key
 AND current.owner_type='principal' AND current.owner_id=OLD.principal_id
 AND current.authority_generation=control.authority_generation AND current.daemon_epoch=control.daemon_epoch
 AND current.fence=control.next_fence)))))
 AND NOT EXISTS(SELECT 1 FROM processes q WHERE (q.process_id=OLD.process_id OR q.process_run_uuid=OLD.process_run_uuid)
 AND (q.process_id!=OLD.process_id OR q.process_run_uuid!=OLD.process_run_uuid OR q.action_id!=OLD.action_id OR q.authority_generation IS NOT json_extract(OLD.context_json,'$.authority_generation') OR q.state!='exited')))
BEGIN SELECT RAISE(ABORT,'terminal retirement requires exact causal internal observation'); END;

CREATE TRIGGER terminal_allocation_durable BEFORE DELETE ON terminal_allocations BEGIN SELECT RAISE(ABORT,'terminal preparation durable'); END;

CREATE TRIGGER configured_provider_profile_sequence BEFORE INSERT ON provider_profiles
WHEN NEW.profile_version!=(SELECT COALESCE(MAX(profile_version),0)+1 FROM provider_profiles WHERE profile_id=NEW.profile_id)
 OR EXISTS(SELECT 1 FROM provider_profiles WHERE profile_id=NEW.profile_id AND (scope_kind!=NEW.scope_kind OR scope_owner_key!=NEW.scope_owner_key))
BEGIN SELECT RAISE(ABORT,'configured provider profile version or scope invalid'); END;

-- Une version de profil configurée est immuable (REQ-MODEL-012) : aucune ligne n'est mise à jour.
CREATE TRIGGER configured_provider_profile_immutable BEFORE UPDATE ON provider_profiles
BEGIN SELECT RAISE(ABORT,'configured provider profile immutable'); END;

CREATE TRIGGER configured_provider_profile_no_delete BEFORE DELETE ON provider_profiles
BEGIN SELECT RAISE(ABORT,'configured provider profile immutable'); END;

CREATE TRIGGER configured_provider_catalog_immutable BEFORE UPDATE ON model_catalog_snapshots
WHEN EXISTS(SELECT 1 FROM provider_profiles WHERE catalog_id=OLD.catalog_id AND catalog_version=OLD.catalog_version)
BEGIN SELECT RAISE(ABORT,'configured provider catalog immutable'); END;

CREATE TRIGGER configured_provider_catalog_no_delete BEFORE DELETE ON model_catalog_snapshots
WHEN EXISTS(SELECT 1 FROM provider_profiles WHERE catalog_id=OLD.catalog_id AND catalog_version=OLD.catalog_version)
BEGIN SELECT RAISE(ABORT,'configured provider catalog referenced'); END;

CREATE TRIGGER terminal_control_revision_monotone BEFORE UPDATE OF control_revision ON terminal_sessions
WHEN NEW.control_revision!=OLD.control_revision AND NEW.control_revision!=OLD.control_revision+1
BEGIN SELECT RAISE(ABORT,'terminal control revision must advance once'); END;

CREATE TRIGGER terminal_control_initial BEFORE INSERT ON terminal_control_intents
WHEN NEW.state!='prepared' OR NEW.revision!=1
BEGIN SELECT RAISE(ABORT,'terminal control must start prepared'); END;

CREATE TRIGGER terminal_control_immutable BEFORE UPDATE ON terminal_control_intents
WHEN NEW.action_id IS NOT OLD.action_id OR NEW.terminal_id IS NOT OLD.terminal_id
 OR NEW.receipt_id IS NOT OLD.receipt_id OR NEW.command_id IS NOT OLD.command_id
 OR NEW.actor_id IS NOT OLD.actor_id OR NEW.principal_id IS NOT OLD.principal_id
 OR NEW.authority_generation IS NOT OLD.authority_generation OR NEW.daemon_epoch IS NOT OLD.daemon_epoch
 OR NEW.context_digest IS NOT OLD.context_digest OR NEW.context_json IS NOT OLD.context_json
 OR NEW.previous_lease_id IS NOT OLD.previous_lease_id OR NEW.next_lease_id IS NOT OLD.next_lease_id
 OR NEW.next_fence IS NOT OLD.next_fence
BEGIN SELECT RAISE(ABORT,'terminal control intention immutable'); END;

CREATE TRIGGER terminal_control_transition BEFORE UPDATE ON terminal_control_intents
WHEN NOT(NEW.revision=OLD.revision+1 AND (
 (OLD.state='prepared' AND NEW.state='handshake_resolved' AND NEW.dispatch_id IS NOT NULL)
 OR (OLD.state='handshake_resolved' AND NEW.state IN ('observed','outcome_unknown') AND NEW.dispatch_id IS OLD.dispatch_id)
 OR (OLD.state='outcome_unknown' AND NEW.state='observed' AND NEW.dispatch_id IS OLD.dispatch_id)
 OR (OLD.state IN ('prepared','handshake_resolved','outcome_unknown') AND NEW.state='disposed' AND NEW.dispatch_id IS OLD.dispatch_id)))
BEGIN SELECT RAISE(ABORT,'terminal control transition invalid'); END;

CREATE TRIGGER terminal_control_durable BEFORE DELETE ON terminal_control_intents
BEGIN SELECT RAISE(ABORT,'terminal control intention durable'); END;

CREATE TRIGGER provider_probe_mandate_initial BEFORE INSERT ON provider_probe_mandates
WHEN NEW.revocation_receipt_id IS NOT NULL
 OR EXISTS(SELECT 1 FROM command_receipts WHERE receipt_id=NEW.mandate_ref)
 OR EXISTS(SELECT 1 FROM provider_probe_mandates WHERE revocation_receipt_id=NEW.mandate_ref)
BEGIN SELECT RAISE(ABORT,'provider probe mandate must precede its new receipt'); END;

CREATE TRIGGER provider_probe_mandate_profile_binding BEFORE INSERT ON provider_probe_mandates
WHEN NOT EXISTS(SELECT 1 FROM provider_profiles p WHERE p.profile_version_ref=NEW.profile_version_ref
 AND p.profile_id=NEW.profile_id AND p.profile_version=NEW.profile_version
 AND p.config_digest=NEW.configuration_digest
 AND ((NEW.scope_kind='global' AND p.scope_kind='user' AND p.scope_owner_key='default')
   OR (NEW.scope_kind='project' AND p.scope_kind='project' AND p.scope_owner_key=NEW.scope_id)))
BEGIN SELECT RAISE(ABORT,'provider probe mandate profile binding invalid'); END;

CREATE TRIGGER provider_probe_mandate_immutable BEFORE UPDATE ON provider_probe_mandates
WHEN NEW.mandate_ref IS NOT OLD.mandate_ref OR NEW.scope_kind IS NOT OLD.scope_kind
 OR NEW.scope_id IS NOT OLD.scope_id OR NEW.authority_generation IS NOT OLD.authority_generation
 OR NEW.principal_id IS NOT OLD.principal_id OR NEW.profile_version_ref IS NOT OLD.profile_version_ref
 OR NEW.profile_id IS NOT OLD.profile_id OR NEW.profile_version IS NOT OLD.profile_version
 OR NEW.configuration_digest IS NOT OLD.configuration_digest OR NEW.phase IS NOT OLD.phase
 OR NEW.expires_at_ms IS NOT OLD.expires_at_ms OR NEW.issued_by_actor IS NOT OLD.issued_by_actor
 OR NEW.issued_at_ms IS NOT OLD.issued_at_ms OR NEW.mandate_digest IS NOT OLD.mandate_digest
 OR NEW.grant_json IS NOT OLD.grant_json
BEGIN SELECT RAISE(ABORT,'provider probe mandate immutable'); END;

CREATE TRIGGER provider_probe_mandate_revocation_once
BEFORE UPDATE OF revocation_receipt_id,revocation_digest,revocation_json ON provider_probe_mandates
WHEN NOT(OLD.revocation_receipt_id IS NULL AND NEW.revocation_receipt_id IS NOT NULL
 AND NEW.revocation_digest IS NOT NULL AND NEW.revocation_json IS NOT NULL)
 OR EXISTS(SELECT 1 FROM command_receipts WHERE receipt_id=NEW.revocation_receipt_id)
 OR EXISTS(SELECT 1 FROM provider_probe_mandates WHERE mandate_ref=NEW.revocation_receipt_id)
BEGIN SELECT RAISE(ABORT,'provider probe mandate revocation immutable'); END;

CREATE TRIGGER provider_probe_mandate_durable BEFORE DELETE ON provider_probe_mandates
BEGIN SELECT RAISE(ABORT,'provider probe mandate durable'); END;

CREATE TRIGGER provider_probe_mandate_receipt_binding BEFORE INSERT ON command_receipts
WHEN EXISTS(SELECT 1 FROM provider_probe_mandates m WHERE m.mandate_ref=NEW.receipt_id
 AND NOT COALESCE(NEW.command_type='SetPolicy' AND NEW.actor_id=m.issued_by_actor
   AND NEW.command_id=json_extract(m.grant_json,'$.command_id')
   AND NEW.authority_generation=m.authority_generation AND NEW.state IN ('accepted','completed')
   AND NEW.aggregate_id=CASE WHEN m.scope_kind='global' THEN m.authority_generation ELSE m.scope_id END,0))
 OR EXISTS(SELECT 1 FROM provider_probe_mandates m WHERE m.revocation_receipt_id=NEW.receipt_id
 AND NOT COALESCE(NEW.command_type='SetPolicy' AND NEW.actor_id=json_extract(m.revocation_json,'$.revoked_by_actor')
   AND NEW.command_id=json_extract(m.revocation_json,'$.command_id')
   AND NEW.authority_generation=m.authority_generation AND NEW.state IN ('accepted','completed')
   AND NEW.aggregate_id=CASE WHEN m.scope_kind='global' THEN m.authority_generation ELSE m.scope_id END,0))
BEGIN SELECT RAISE(ABORT,'provider probe mandate receipt binding invalid'); END;

CREATE TRIGGER admission_source_mandate_insert AFTER INSERT ON provider_probe_mandates
BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_mandate_update AFTER UPDATE ON provider_probe_mandates
BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_mandate_delete AFTER DELETE ON provider_probe_mandates
BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER terminal_input_initial BEFORE INSERT ON terminal_input_intents
 WHEN NEW.state!='prepared' OR NEW.revision!=1
 BEGIN SELECT RAISE(ABORT,'terminal input must start prepared'); END;

CREATE TRIGGER terminal_input_immutable BEFORE UPDATE ON terminal_input_intents
 WHEN NEW.action_id IS NOT OLD.action_id OR NEW.terminal_id IS NOT OLD.terminal_id
 OR NEW.receipt_id IS NOT OLD.receipt_id OR NEW.command_id IS NOT OLD.command_id
 OR NEW.actor_id IS NOT OLD.actor_id OR NEW.principal_id IS NOT OLD.principal_id
 OR NEW.authority_generation IS NOT OLD.authority_generation OR NEW.daemon_epoch IS NOT OLD.daemon_epoch
 OR NEW.lease_id IS NOT OLD.lease_id OR NEW.resource_fence IS NOT OLD.resource_fence
 OR NEW.input_seq IS NOT OLD.input_seq OR NEW.payload_digest IS NOT OLD.payload_digest
 OR NEW.payload_byte_length IS NOT OLD.payload_byte_length
 OR NEW.context_digest IS NOT OLD.context_digest OR NEW.context_json IS NOT OLD.context_json
 BEGIN SELECT RAISE(ABORT,'terminal input intention immutable'); END;

CREATE TRIGGER terminal_input_transition BEFORE UPDATE ON terminal_input_intents
 WHEN NOT(NEW.revision=OLD.revision+1 AND (
  (OLD.state='prepared' AND NEW.state='write_resolved' AND NEW.dispatch_id IS NOT NULL)
  OR(OLD.state='prepared' AND NEW.state='not_dispatched' AND NEW.dispatch_id IS NULL)
  OR(OLD.state='write_resolved' AND NEW.state IN ('observed','outcome_unknown') AND NEW.dispatch_id IS OLD.dispatch_id)
  OR(OLD.state='outcome_unknown' AND NEW.state IN ('observed','disposed') AND NEW.dispatch_id IS OLD.dispatch_id)))
 BEGIN SELECT RAISE(ABORT,'terminal input transition invalid'); END;

CREATE TRIGGER terminal_input_durable BEFORE DELETE ON terminal_input_intents
 BEGIN SELECT RAISE(ABORT,'terminal input intention durable'); END;

CREATE TRIGGER provider_probe_transport_exclusive BEFORE INSERT ON provider_probe_transport_contexts
WHEN EXISTS(SELECT 1 FROM provider_probe_contexts WHERE probe_id=NEW.probe_id)
 OR NOT EXISTS(SELECT 1 FROM provider_probes p WHERE p.probe_id=NEW.probe_id
  AND p.command_receipt_id=NEW.receipt_id AND p.principal_id=NEW.principal_id
  AND p.profile_version_ref=NEW.profile_version_ref AND p.phase=NEW.phase
  AND p.authority_generation=NEW.authority_generation AND p.daemon_epoch=NEW.daemon_epoch)
BEGIN SELECT RAISE(ABORT,'transport probe context owner mismatch'); END;

CREATE TRIGGER provider_probe_generation_exclusive BEFORE INSERT ON provider_probe_contexts
WHEN EXISTS(SELECT 1 FROM provider_probe_transport_contexts WHERE probe_id=NEW.probe_id)
BEGIN SELECT RAISE(ABORT,'generation and transport contexts are exclusive'); END;

CREATE TRIGGER provider_probe_transport_immutable BEFORE UPDATE ON provider_probe_transport_contexts
WHEN OLD.probe_id IS NOT NEW.probe_id OR OLD.receipt_id IS NOT NEW.receipt_id
 OR OLD.actor_id IS NOT NEW.actor_id OR OLD.principal_id IS NOT NEW.principal_id
 OR OLD.project_id IS NOT NEW.project_id OR OLD.profile_version_ref IS NOT NEW.profile_version_ref
 OR OLD.authority_generation IS NOT NEW.authority_generation OR OLD.daemon_epoch IS NOT NEW.daemon_epoch
 OR OLD.action_id IS NOT NEW.action_id OR OLD.mandate_ref IS NOT NEW.mandate_ref
 OR OLD.phase IS NOT NEW.phase OR OLD.context_digest IS NOT NEW.context_digest
 OR OLD.context_json IS NOT NEW.context_json OR OLD.created_at_ms IS NOT NEW.created_at_ms
 OR (OLD.claim_state='claimed' AND (OLD.claim_state IS NOT NEW.claim_state
  OR OLD.claim_revision IS NOT NEW.claim_revision OR OLD.claim_id IS NOT NEW.claim_id
  OR OLD.claimed_at_ms IS NOT NEW.claimed_at_ms))
BEGIN SELECT RAISE(ABORT,'transport probe immutable identity and claim'); END;

CREATE TRIGGER provider_probe_transport_durable BEFORE DELETE ON provider_probe_transport_contexts
BEGIN SELECT RAISE(ABORT,'transport probe context durable'); END;

CREATE TRIGGER admission_source_probe_transport_insert AFTER INSERT ON provider_probe_transport_contexts
BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_probe_transport_update AFTER UPDATE ON provider_probe_transport_contexts
BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER admission_source_probe_transport_delete AFTER DELETE ON provider_probe_transport_contexts
BEGIN UPDATE admission_source_clock SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER terminal_renewal_initial BEFORE INSERT ON terminal_renewal_intents
 WHEN NEW.state!='prepared' OR NEW.revision!=1
 BEGIN SELECT RAISE(ABORT,'terminal renewal must start prepared'); END;

CREATE TRIGGER terminal_renewal_immutable BEFORE UPDATE ON terminal_renewal_intents
 WHEN NEW.action_id IS NOT OLD.action_id OR NEW.terminal_id IS NOT OLD.terminal_id
 OR NEW.receipt_id IS NOT OLD.receipt_id OR NEW.command_id IS NOT OLD.command_id
 OR NEW.actor_id IS NOT OLD.actor_id OR NEW.principal_id IS NOT OLD.principal_id
 OR NEW.authority_generation IS NOT OLD.authority_generation OR NEW.daemon_epoch IS NOT OLD.daemon_epoch
 OR NEW.lease_id IS NOT OLD.lease_id OR NEW.resource_fence IS NOT OLD.resource_fence
 OR NEW.control_revision IS NOT OLD.control_revision
 OR NEW.previous_expires_at_ms IS NOT OLD.previous_expires_at_ms
 OR NEW.proposed_expires_at_ms IS NOT OLD.proposed_expires_at_ms
 OR NEW.context_digest IS NOT OLD.context_digest OR NEW.context_json IS NOT OLD.context_json
 BEGIN SELECT RAISE(ABORT,'terminal renewal intention immutable'); END;

CREATE TRIGGER terminal_renewal_durable BEFORE DELETE ON terminal_renewal_intents
 BEGIN SELECT RAISE(ABORT,'terminal renewal intention durable'); END;

CREATE TRIGGER terminal_renewal_transfer_link_initial BEFORE INSERT ON terminal_renewal_transfer_links
 WHEN NOT EXISTS(SELECT 1 FROM terminal_renewal_intents r JOIN actions a ON a.action_id=r.action_id
  WHERE r.action_id=NEW.renewal_action_id AND r.state='outcome_unknown'
   AND r.dispatch_id=NEW.renewal_dispatch_id AND r.context_digest=NEW.renewal_context_digest
   AND a.state='outcome_unknown')
 BEGIN SELECT RAISE(ABORT,'renewal transfer requires quarantined exact dispatch'); END;

CREATE TRIGGER terminal_renewal_transfer_link_immutable BEFORE UPDATE ON terminal_renewal_transfer_links
 BEGIN SELECT RAISE(ABORT,'renewal transfer link immutable'); END;

CREATE TRIGGER terminal_renewal_transfer_link_durable BEFORE DELETE ON terminal_renewal_transfer_links
 BEGIN SELECT RAISE(ABORT,'renewal transfer link durable'); END;

CREATE TRIGGER terminal_renewal_exclusive BEFORE INSERT ON terminal_renewal_intents
 WHEN EXISTS(SELECT 1 FROM terminal_control_intents WHERE terminal_id=NEW.terminal_id AND state IN ('prepared','handshake_resolved','outcome_unknown'))
 OR EXISTS(SELECT 1 FROM terminal_input_intents WHERE terminal_id=NEW.terminal_id AND state IN ('prepared','write_resolved','outcome_unknown'))
 BEGIN SELECT RAISE(ABORT,'terminal effect requires observation before renewal'); END;

CREATE TRIGGER terminal_renewal_refusal_initial BEFORE INSERT ON terminal_renewal_intents
 WHEN NEW.refusal_event_id IS NOT NULL
 BEGIN SELECT RAISE(ABORT,'terminal refusal requires a prepared intention'); END;

CREATE TRIGGER terminal_renewal_transition BEFORE UPDATE ON terminal_renewal_intents
 WHEN NOT(NEW.revision=OLD.revision+1 AND OLD.refusal_event_id IS NULL AND (
  (NEW.refusal_event_id IS NULL AND (
   (OLD.state='prepared' AND NEW.state IN ('handshake_resolved','outcome_unknown') AND NEW.dispatch_id IS NOT NULL)
   OR(OLD.state='handshake_resolved' AND NEW.state IN ('observed','outcome_unknown') AND NEW.dispatch_id IS OLD.dispatch_id)
   OR(OLD.state='outcome_unknown' AND NEW.state='disposed' AND NEW.dispatch_id IS OLD.dispatch_id)))
  OR(NEW.refusal_event_id IS NOT NULL AND OLD.state='prepared' AND NEW.state='prepared'
   AND NEW.dispatch_id IS NULL
   AND NOT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id=OLD.action_id)
   AND NOT EXISTS(SELECT 1 FROM broker_dispatches WHERE action_id=OLD.action_id)
   AND NOT EXISTS(SELECT 1 FROM broker_phase_records WHERE action_id=OLD.action_id
                  AND (phase_key='dispatch' OR phase_key LIKE 'observation:%'))
   AND NOT EXISTS(SELECT 1 FROM actions a WHERE a.action_id=OLD.action_id
    AND (a.state NOT IN ('cancelled','denied')
     OR a.control_principal_id IS NOT OLD.principal_id
     OR a.authority_generation!=OLD.authority_generation OR a.daemon_epoch!=OLD.daemon_epoch))
   AND EXISTS(SELECT 1 FROM events e WHERE e.event_id=NEW.refusal_event_id
    AND e.event_type='TerminalControlDispatchRefused' AND e.aggregate_type='terminal_control_intent'
    AND e.aggregate_id=OLD.action_id AND e.aggregate_revision=NEW.revision
    AND e.causation_kind='command' AND e.causation_receipt_id=OLD.receipt_id
    AND e.actor_id=OLD.actor_id AND e.correlation_id=OLD.terminal_id
    AND e.project_id=json_extract(OLD.context_json,'$.project_id') AND e.payload_state='full'
    AND json_extract(e.payload_json,'$.action_id')=OLD.action_id
    AND json_extract(e.payload_json,'$.receipt_id')=OLD.receipt_id
    AND json_extract(e.payload_json,'$.command_id')=OLD.command_id
    AND json_extract(e.payload_json,'$.terminal_id')=OLD.terminal_id
    AND json_extract(e.payload_json,'$.reason') IN ('daemon_superseded','policy_changed','authorization_denied')
    AND json_extract(e.payload_json,'$.operation')=CASE WHEN json_type(OLD.context_json,'$.resize')='object'
      THEN 'resize' ELSE 'renewal' END
    AND json_extract(e.payload_json,'$.context_digest')=OLD.context_digest))))
 BEGIN SELECT RAISE(ABORT,'terminal renewal transition invalid'); END;

CREATE TRIGGER terminal_control_no_pending_renewal BEFORE INSERT ON terminal_control_intents
 WHEN EXISTS(SELECT 1 FROM terminal_renewal_intents r
  WHERE r.terminal_id=NEW.terminal_id AND r.refusal_event_id IS NULL
  AND r.state IN ('prepared','handshake_resolved','outcome_unknown')
  AND NOT EXISTS(SELECT 1 FROM terminal_renewal_transfer_links link
   WHERE link.renewal_action_id=r.action_id AND link.renewal_dispatch_id=r.dispatch_id
    AND link.renewal_context_digest=r.context_digest AND link.transfer_action_id=NEW.action_id
    AND link.transfer_receipt_id=NEW.receipt_id AND r.state='outcome_unknown'
    AND NEW.authority_generation=r.authority_generation AND NEW.daemon_epoch>r.daemon_epoch
    AND NEW.actor_id=r.actor_id AND NEW.principal_id=r.principal_id
    AND NEW.previous_lease_id=r.lease_id AND NEW.next_fence>r.resource_fence
    AND json_extract(NEW.context_json,'$.daemon_boot_identity')=json_extract(r.context_json,'$.daemon_boot_identity')
    AND json_extract(NEW.context_json,'$.process_run_uuid')=json_extract(r.context_json,'$.process_run_uuid')
    AND json_extract(NEW.context_json,'$.initial_context_digest')=json_extract(r.context_json,'$.initial_context_digest')))
 BEGIN SELECT RAISE(ABORT,'terminal renewal requires observation before transfer'); END;

CREATE TRIGGER terminal_input_no_pending_renewal BEFORE INSERT ON terminal_input_intents
 WHEN EXISTS(SELECT 1 FROM terminal_renewal_intents WHERE terminal_id=NEW.terminal_id
  AND refusal_event_id IS NULL AND state IN ('prepared','handshake_resolved','outcome_unknown'))
 BEGIN SELECT RAISE(ABORT,'terminal renewal requires observation before input'); END;

CREATE TRIGGER terminal_refusal_blocks_action_dispatch BEFORE INSERT ON action_dispatches
 WHEN EXISTS(SELECT 1 FROM terminal_renewal_intents WHERE action_id=NEW.action_id AND refusal_event_id IS NOT NULL)
 BEGIN SELECT RAISE(ABORT,'terminal refusal forbids a dispatch'); END;

CREATE TRIGGER terminal_refusal_blocks_dispatch_reassignment BEFORE UPDATE OF action_id ON action_dispatches
 WHEN EXISTS(SELECT 1 FROM terminal_renewal_intents WHERE action_id=NEW.action_id AND refusal_event_id IS NOT NULL)
 BEGIN SELECT RAISE(ABORT,'terminal refusal forbids a dispatch'); END;

CREATE TRIGGER terminal_refusal_blocks_broker_dispatch BEFORE INSERT ON broker_dispatches
 WHEN EXISTS(SELECT 1 FROM terminal_renewal_intents WHERE action_id=NEW.action_id AND refusal_event_id IS NOT NULL)
 BEGIN SELECT RAISE(ABORT,'terminal refusal forbids a broker dispatch'); END;

CREATE TRIGGER terminal_refusal_blocks_effect_phase BEFORE INSERT ON broker_phase_records
 WHEN (NEW.phase_key='dispatch' OR NEW.phase_key LIKE 'observation:%')
 AND EXISTS(SELECT 1 FROM terminal_renewal_intents WHERE action_id=NEW.action_id AND refusal_event_id IS NOT NULL)
 BEGIN SELECT RAISE(ABORT,'terminal refusal forbids a broker effect phase'); END;

CREATE TRIGGER terminal_refusal_event_header BEFORE UPDATE ON events
 WHEN (NEW.event_type='TerminalControlDispatchRefused' OR OLD.event_type='TerminalControlDispatchRefused')
 AND (NEW.sequence IS NOT OLD.sequence OR NEW.event_id IS NOT OLD.event_id
  OR NEW.stream_id IS NOT OLD.stream_id OR NEW.aggregate_type IS NOT OLD.aggregate_type
  OR NEW.aggregate_id IS NOT OLD.aggregate_id OR NEW.aggregate_revision IS NOT OLD.aggregate_revision
  OR NEW.event_ordinal IS NOT OLD.event_ordinal OR NEW.event_type IS NOT OLD.event_type
  OR NEW.schema_version IS NOT OLD.schema_version OR NEW.project_id IS NOT OLD.project_id
  OR NEW.actor_ref IS NOT OLD.actor_ref OR NEW.actor_id IS NOT OLD.actor_id
  OR NEW.occurred_at_ms IS NOT OLD.occurred_at_ms OR NEW.recorded_at_ms IS NOT OLD.recorded_at_ms
  OR NEW.payload_hash IS NOT OLD.payload_hash OR NEW.sensitivity IS NOT OLD.sensitivity
  OR NEW.command_actor_id IS NOT OLD.command_actor_id OR NEW.command_id IS NOT OLD.command_id
  OR NEW.causation_kind IS NOT OLD.causation_kind OR NEW.causation_id IS NOT OLD.causation_id
  OR NEW.causation_receipt_id IS NOT OLD.causation_receipt_id OR NEW.correlation_id IS NOT OLD.correlation_id
  OR ((NEW.payload_state IS NOT OLD.payload_state OR NEW.payload_json IS NOT OLD.payload_json)
   AND NOT(OLD.payload_state='full' AND NEW.payload_state='tombstone' AND NEW.payload_json='{"tombstoned":true}')))
 BEGIN SELECT RAISE(ABORT,'terminal refusal event header is immutable'); END;

CREATE TRIGGER terminal_release_initial BEFORE INSERT ON terminal_release_intents
 WHEN NEW.state!='prepared' OR NEW.revision!=1
 BEGIN SELECT RAISE(ABORT,'terminal release must start prepared'); END;

CREATE TRIGGER terminal_release_immutable BEFORE UPDATE ON terminal_release_intents
 WHEN NEW.action_id IS NOT OLD.action_id OR NEW.terminal_id IS NOT OLD.terminal_id
 OR NEW.receipt_id IS NOT OLD.receipt_id OR NEW.command_id IS NOT OLD.command_id
 OR NEW.actor_id IS NOT OLD.actor_id OR NEW.principal_id IS NOT OLD.principal_id
 OR NEW.authority_generation IS NOT OLD.authority_generation OR NEW.daemon_epoch IS NOT OLD.daemon_epoch
 OR NEW.lease_id IS NOT OLD.lease_id OR NEW.resource_fence IS NOT OLD.resource_fence
 OR NEW.control_revision IS NOT OLD.control_revision OR NEW.source_expires_at_ms IS NOT OLD.source_expires_at_ms
 OR NEW.context_digest IS NOT OLD.context_digest OR NEW.context_json IS NOT OLD.context_json
 BEGIN SELECT RAISE(ABORT,'terminal release intention immutable'); END;

CREATE TRIGGER terminal_release_transition BEFORE UPDATE ON terminal_release_intents
 WHEN NOT(NEW.revision=OLD.revision+1 AND (
  (OLD.state='prepared' AND NEW.state IN ('retire_resolved','outcome_unknown') AND NEW.dispatch_id IS NOT NULL)
  OR(OLD.state='retire_resolved' AND NEW.state IN ('observed','outcome_unknown') AND NEW.dispatch_id IS OLD.dispatch_id)
  OR(OLD.state IN ('retire_resolved','outcome_unknown') AND NEW.state='disposed' AND NEW.dispatch_id IS OLD.dispatch_id
   AND EXISTS(SELECT 1 FROM actions a WHERE a.action_id=OLD.action_id AND a.state='observed_success')
   AND EXISTS(SELECT 1 FROM object_records o JOIN object_references f ON f.object_hash=o.object_hash
    WHERE o.object_hash=NEW.observation_object_hash AND o.state='live' AND f.state='live'
     AND f.owner_kind='action' AND f.owner_id=OLD.action_id
     AND f.source_field='terminal_release_history:'||OLD.dispatch_id)
   AND EXISTS(SELECT 1 FROM events h WHERE h.event_type='TerminalReleaseHistoryObserved'
    AND h.aggregate_type='action' AND h.aggregate_id=OLD.action_id
    AND h.causation_kind='command' AND h.causation_receipt_id=OLD.receipt_id
    AND h.project_id=json_extract(OLD.context_json,'$.project_id') AND h.correlation_id=OLD.terminal_id
    AND h.payload_state='full' AND json_extract(h.payload_json,'$.context_digest')=OLD.context_digest
    AND json_extract(h.payload_json,'$.dispatch_id')=OLD.dispatch_id
    AND json_extract(h.payload_json,'$.observation_object_hash')=NEW.observation_object_hash)
   AND EXISTS(SELECT 1 FROM events e JOIN events r ON r.event_id=e.causation_id
    JOIN events hr ON hr.event_type='TerminalReleaseHistoryReferenced'
     AND hr.aggregate_type='action' AND hr.aggregate_id=OLD.action_id
     AND hr.causation_kind='command'
     AND hr.causation_receipt_id=json_extract(e.payload_json,'$.history_receipt_id')
     AND hr.project_id=json_extract(OLD.context_json,'$.project_id')
     AND hr.correlation_id=OLD.terminal_id
     AND hr.payload_state='full'
     AND json_extract(hr.payload_json,'$.source_action_id')=OLD.action_id
     AND json_extract(hr.payload_json,'$.source_dispatch_id')=OLD.dispatch_id
     AND json_extract(hr.payload_json,'$.observation_object_hash')=NEW.observation_object_hash
    WHERE e.event_id=NEW.disposition_event_id
     AND e.event_type='TerminalReleaseDispositionRecorded' AND e.aggregate_type='terminal_control'
     AND e.aggregate_id=OLD.terminal_id AND e.aggregate_revision=OLD.control_revision+1
     AND e.causation_kind='event' AND e.causation_receipt_id IS NULL
     AND e.project_id=json_extract(OLD.context_json,'$.project_id') AND e.correlation_id=OLD.terminal_id
     AND e.payload_state='full'
     AND json_extract(e.payload_json,'$.source_action_id')=OLD.action_id
     AND json_extract(e.payload_json,'$.source_dispatch_id')=OLD.dispatch_id
     AND json_extract(e.payload_json,'$.source_receipt_id')=OLD.receipt_id
     AND json_extract(e.payload_json,'$.observation_object_hash')=NEW.observation_object_hash
     AND r.event_type='ActionReconciled' AND r.aggregate_type='action'
     AND r.aggregate_id=OLD.action_id AND r.causation_kind='command'
     AND r.command_id=e.command_id AND r.command_actor_id=e.command_actor_id))
  OR(OLD.state='prepared' AND NEW.state='not_dispatched' AND NEW.dispatch_id IS NULL
   AND NOT EXISTS(SELECT 1 FROM action_dispatches WHERE action_id=OLD.action_id)
   AND NOT EXISTS(SELECT 1 FROM broker_dispatches WHERE action_id=OLD.action_id)
   AND NOT EXISTS(SELECT 1 FROM broker_phase_records WHERE action_id=OLD.action_id AND (phase_key='dispatch' OR phase_key LIKE 'observation:%'))
   AND NOT EXISTS(SELECT 1 FROM actions WHERE action_id=OLD.action_id AND state NOT IN ('prepared','authorizing','authorized','denied','cancelled'))
   AND EXISTS(SELECT 1 FROM events e WHERE e.event_id=NEW.refusal_event_id AND e.event_type='TerminalControlDispatchRefused'
    AND e.aggregate_type='terminal_control_intent' AND e.aggregate_id=OLD.action_id AND e.aggregate_revision=NEW.revision
    AND e.causation_kind='command' AND e.causation_receipt_id=OLD.receipt_id AND e.actor_id=OLD.actor_id
    AND e.project_id=json_extract(OLD.context_json,'$.project_id') AND e.correlation_id=OLD.terminal_id
    AND e.payload_state='full' AND json_extract(e.payload_json,'$.context_digest')=OLD.context_digest
    AND json_extract(e.payload_json,'$.operation')='release'))))
 BEGIN SELECT RAISE(ABORT,'terminal release transition invalid'); END;

CREATE TRIGGER terminal_release_durable BEFORE DELETE ON terminal_release_intents
 BEGIN SELECT RAISE(ABORT,'terminal release intention durable'); END;

CREATE TRIGGER terminal_release_exclusive BEFORE INSERT ON terminal_release_intents
 WHEN EXISTS(SELECT 1 FROM terminal_input_intents WHERE terminal_id=NEW.terminal_id AND state IN ('prepared','write_resolved','outcome_unknown'))
 OR EXISTS(SELECT 1 FROM terminal_control_intents WHERE terminal_id=NEW.terminal_id AND state IN ('prepared','handshake_resolved','outcome_unknown'))
 OR EXISTS(SELECT 1 FROM terminal_renewal_intents WHERE terminal_id=NEW.terminal_id AND refusal_event_id IS NULL AND state IN ('prepared','handshake_resolved','outcome_unknown'))
 BEGIN SELECT RAISE(ABORT,'terminal effect requires observation before release'); END;

CREATE TRIGGER terminal_input_no_pending_release BEFORE INSERT ON terminal_input_intents
 WHEN EXISTS(SELECT 1 FROM terminal_release_intents WHERE terminal_id=NEW.terminal_id AND state IN ('prepared','retire_resolved','outcome_unknown'))
 BEGIN SELECT RAISE(ABORT,'terminal release requires observation before input'); END;

CREATE TRIGGER terminal_control_no_pending_release BEFORE INSERT ON terminal_control_intents
 WHEN EXISTS(SELECT 1 FROM terminal_release_intents WHERE terminal_id=NEW.terminal_id AND state IN ('prepared','retire_resolved','outcome_unknown'))
 BEGIN SELECT RAISE(ABORT,'terminal release requires observation before control'); END;

CREATE TRIGGER terminal_renewal_no_pending_release BEFORE INSERT ON terminal_renewal_intents
 WHEN EXISTS(SELECT 1 FROM terminal_release_intents WHERE terminal_id=NEW.terminal_id AND state IN ('prepared','retire_resolved','outcome_unknown'))
 BEGIN SELECT RAISE(ABORT,'terminal release requires observation before renewal'); END;

CREATE TRIGGER terminal_release_refusal_blocks_dispatch BEFORE INSERT ON action_dispatches
 WHEN EXISTS(SELECT 1 FROM terminal_release_intents WHERE action_id=NEW.action_id AND state='not_dispatched')
 BEGIN SELECT RAISE(ABORT,'terminal release refusal forbids a dispatch'); END;

CREATE TRIGGER terminal_release_refusal_blocks_dispatch_move BEFORE UPDATE OF action_id ON action_dispatches
 WHEN EXISTS(SELECT 1 FROM terminal_release_intents WHERE action_id=NEW.action_id AND state='not_dispatched')
 BEGIN SELECT RAISE(ABORT,'terminal release refusal forbids a dispatch'); END;

CREATE TRIGGER terminal_release_refusal_blocks_broker_dispatch BEFORE INSERT ON broker_dispatches
 WHEN EXISTS(SELECT 1 FROM terminal_release_intents WHERE action_id=NEW.action_id AND state='not_dispatched')
 BEGIN SELECT RAISE(ABORT,'terminal release refusal forbids a broker dispatch'); END;

CREATE TRIGGER terminal_release_refusal_blocks_effect_phase BEFORE INSERT ON broker_phase_records
 WHEN (NEW.phase_key='dispatch' OR NEW.phase_key LIKE 'observation:%')
 AND EXISTS(SELECT 1 FROM terminal_release_intents WHERE action_id=NEW.action_id AND state='not_dispatched')
 BEGIN SELECT RAISE(ABORT,'terminal release refusal forbids an effect phase'); END;

CREATE TRIGGER backup_requests_immutable BEFORE UPDATE ON backup_requests
WHEN OLD.backup_id IS NOT NEW.backup_id OR OLD.receipt_id IS NOT NEW.receipt_id
 OR OLD.action_id IS NOT NEW.action_id OR OLD.actor_id IS NOT NEW.actor_id
 OR OLD.principal_id IS NOT NEW.principal_id OR OLD.authority_generation IS NOT NEW.authority_generation
 OR OLD.destination_path IS NOT NEW.destination_path OR OLD.payload_digest IS NOT NEW.payload_digest
 OR OLD.created_at_ms IS NOT NEW.created_at_ms
 OR (OLD.state != 'reserved' AND (OLD.daemon_epoch IS NOT NEW.daemon_epoch OR OLD.scope_revision IS NOT NEW.scope_revision OR OLD.policy_revision IS NOT NEW.policy_revision))
 OR (OLD.dispatch_id IS NOT NULL AND OLD.dispatch_id IS NOT NEW.dispatch_id)
 OR (OLD.barrier_pin_id IS NOT NULL AND OLD.barrier_pin_id IS NOT NEW.barrier_pin_id)
 OR (OLD.manifest_digest IS NOT NULL AND OLD.manifest_digest IS NOT NEW.manifest_digest)
 OR (OLD.manifest_json IS NOT NULL AND OLD.manifest_json IS NOT NEW.manifest_json)
 OR (OLD.state != 'reserved' AND NEW.state = 'reserved')
BEGIN SELECT RAISE(ABORT,'backup request immutable identity/provenance'); END;

CREATE TRIGGER backup_requests_no_delete BEFORE DELETE ON backup_requests BEGIN SELECT RAISE(ABORT,'backup request durable identity'); END;

CREATE TRIGGER backup_block_reason_immutable BEFORE UPDATE ON backup_requests
WHEN OLD.block_reason IS NOT NULL AND OLD.block_reason IS NOT NEW.block_reason
BEGIN SELECT RAISE(ABORT,'backup block reason immutable'); END;

CREATE TRIGGER discovery_receipt_details_no_update BEFORE UPDATE ON discovery_receipt_details
BEGIN
    SELECT RAISE(ABORT, 'discovery receipt immutable');
END;

CREATE TRIGGER discovery_receipts_v030_no_update BEFORE UPDATE ON discovery_receipts
WHEN EXISTS (
    SELECT 1 FROM discovery_receipt_details
    WHERE discovery_receipt_id = OLD.discovery_receipt_id
)
BEGIN
    SELECT RAISE(ABORT, 'discovery receipt immutable');
END;

-- Déclencheurs V1 (schéma 33) : immuabilité et append-only

CREATE TRIGGER trg_discovery_uses_no_update
BEFORE UPDATE ON discovery_uses
BEGIN
    SELECT RAISE(ABORT, 'discovery_uses rows are immutable');
END;

CREATE TRIGGER trg_discovery_uses_no_delete
BEFORE DELETE ON discovery_uses
BEGIN
    SELECT RAISE(ABORT, 'discovery_uses rows must never be deleted');
END;

CREATE TRIGGER trg_connector_accounts_immutable_principal_binding
BEFORE UPDATE ON connector_accounts
FOR EACH ROW
WHEN NEW.connector_account_id IS NOT OLD.connector_account_id
  OR NEW.provider_kind IS NOT OLD.provider_kind
  OR NEW.principal_issuer IS NOT OLD.principal_issuer
  OR NEW.principal_subject_type IS NOT OLD.principal_subject_type
  OR NEW.principal_subject_id IS NOT OLD.principal_subject_id
  OR NEW.tenant_or_workspace_id IS NOT OLD.tenant_or_workspace_id
  OR NEW.binding_digest IS NOT OLD.binding_digest
  OR NEW.created_at_ms IS NOT OLD.created_at_ms
BEGIN
    SELECT RAISE(ABORT, 'connector_accounts principal binding is immutable');
END;

CREATE TRIGGER trg_connector_resource_snapshots_no_update
BEFORE UPDATE ON connector_resource_snapshots
BEGIN
    SELECT RAISE(ABORT, 'connector_resource_snapshots rows are immutable');
END;

CREATE TRIGGER trg_connector_resource_snapshots_no_delete
BEFORE DELETE ON connector_resource_snapshots
BEGIN
    SELECT RAISE(ABORT, 'connector_resource_snapshots rows must never be deleted');
END;

CREATE TRIGGER trg_conversation_messages_immutable_content
BEFORE UPDATE ON conversation_messages
FOR EACH ROW
WHEN NEW.message_id IS NOT OLD.message_id
  OR NEW.conversation_id IS NOT OLD.conversation_id
  OR NEW.sender_principal_id IS NOT OLD.sender_principal_id
  OR NEW.recipient_agent_id IS NOT OLD.recipient_agent_id
  OR NEW.audience IS NOT OLD.audience
  OR NEW.body_text IS NOT OLD.body_text
  OR NEW.attachments_json IS NOT OLD.attachments_json
  OR NEW.visible_to_n2 IS NOT OLD.visible_to_n2
  OR NEW.causation_event_id IS NOT OLD.causation_event_id
  OR NEW.command_receipt_id IS NOT OLD.command_receipt_id
  OR NEW.created_at_ms IS NOT OLD.created_at_ms
BEGIN
    SELECT RAISE(ABORT, 'conversation_messages content and provenance are immutable');
END;

CREATE TRIGGER trg_conversation_messages_no_delete
BEFORE DELETE ON conversation_messages
BEGIN
    SELECT RAISE(ABORT, 'conversation_messages rows must never be deleted');
END;

CREATE TRIGGER trg_domain_decisions_no_update
BEFORE UPDATE ON domain_decisions
BEGIN
    SELECT RAISE(ABORT, 'domain_decisions rows are immutable');
END;

CREATE TRIGGER trg_domain_decisions_no_delete
BEFORE DELETE ON domain_decisions
BEGIN
    SELECT RAISE(ABORT, 'domain_decisions rows must never be deleted');
END;

CREATE TRIGGER trg_report_snapshots_no_update
BEFORE UPDATE ON report_snapshots
BEGIN
    SELECT RAISE(ABORT, 'report_snapshots rows are immutable');
END;

CREATE TRIGGER trg_report_snapshots_no_delete
BEFORE DELETE ON report_snapshots
BEGIN
    SELECT RAISE(ABORT, 'report_snapshots rows must never be deleted');
END;

CREATE TRIGGER trg_guided_setup_drafts_applied_immutable
BEFORE UPDATE ON guided_setup_drafts
FOR EACH ROW
WHEN OLD.state = 'applied'
BEGIN
    SELECT RAISE(ABORT, 'applied guided_setup_draft is immutable');
END;

CREATE TRIGGER trg_guided_setup_drafts_applied_no_delete
BEFORE DELETE ON guided_setup_drafts
FOR EACH ROW
WHEN OLD.state = 'applied'
BEGIN
    SELECT RAISE(ABORT, 'applied guided_setup_draft cannot be deleted');
END;

CREATE TRIGGER trg_guided_setup_validations_no_update
BEFORE UPDATE ON guided_setup_validations
BEGIN
    SELECT RAISE(ABORT, 'guided_setup_validations rows are immutable');
END;

CREATE TRIGGER trg_guided_setup_validations_no_delete
BEFORE DELETE ON guided_setup_validations
BEGIN
    SELECT RAISE(ABORT, 'guided_setup_validations rows must never be deleted');
END;

CREATE TRIGGER trg_guided_setup_applications_no_update
BEFORE UPDATE ON guided_setup_applications
BEGIN
    SELECT RAISE(ABORT, 'guided_setup_applications rows are immutable');
END;

CREATE TRIGGER trg_guided_setup_applications_no_delete
BEFORE DELETE ON guided_setup_applications
BEGIN
    SELECT RAISE(ABORT, 'guided_setup_applications rows must never be deleted');
END;

CREATE TRIGGER trg_workflow_simulations_no_update
BEFORE UPDATE ON workflow_simulations
BEGIN
    SELECT RAISE(ABORT, 'workflow_simulations rows are immutable');
END;

CREATE TRIGGER trg_workflow_simulations_no_delete
BEFORE DELETE ON workflow_simulations
BEGIN
    SELECT RAISE(ABORT, 'workflow_simulations rows must never be deleted');
END;

CREATE TRIGGER trg_automation_data_revisions_immutable
BEFORE UPDATE ON automation_data_revisions
FOR EACH ROW
WHEN NEW.data_revision_id IS NOT OLD.data_revision_id
  OR NEW.source_binding_id IS NOT OLD.source_binding_id
  OR NEW.parent_data_revision_id IS NOT OLD.parent_data_revision_id
  OR NEW.correction_provenance_ref IS NOT OLD.correction_provenance_ref
  OR NEW.schema_hash IS NOT OLD.schema_hash
  OR NEW.parser_profile_hash IS NOT OLD.parser_profile_hash
  OR NEW.content_hash IS NOT OLD.content_hash
  OR NEW.row_count IS NOT OLD.row_count
  OR NEW.validation_receipt_id IS NOT OLD.validation_receipt_id
  OR NEW.created_at_ms IS NOT OLD.created_at_ms
  OR NOT (OLD.validation_report_id IS NULL AND NEW.validation_report_id IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT, 'automation_data_revisions rows are immutable except initial validation_report_id attachment');
END;

CREATE TRIGGER trg_automation_data_revisions_no_delete
BEFORE DELETE ON automation_data_revisions
BEGIN
    SELECT RAISE(ABORT, 'automation_data_revisions rows must never be deleted');
END;

-- Horloges de la preuve d’admission sur une base neuve.
INSERT INTO admission_source_clock (singleton, revision) VALUES (1, 0);
INSERT INTO admission_observation_clock (singleton, revision) VALUES (1, 0);
