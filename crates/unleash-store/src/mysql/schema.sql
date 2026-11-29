CREATE TABLE mysql_project_ledger (
    singleton TINYINT UNSIGNED PRIMARY KEY,
    schema_version BIGINT NOT NULL,
    schema_digest CHAR(71) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    authority_generation CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    stream_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    writer_epoch BIGINT UNSIGNED NOT NULL,
    last_sequence BIGINT UNSIGNED NOT NULL,
    owner_uid INT UNSIGNED NOT NULL,
    daemon_epoch BIGINT UNSIGNED NOT NULL,
    daemon_instance_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    boot_identity LONGTEXT NOT NULL,
    daemon_mode VARCHAR(16) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    daemon_revision BIGINT UNSIGNED NOT NULL,
    daemon_started_at_ms BIGINT NOT NULL,
    CONSTRAINT ledger_singleton CHECK (singleton = 1),
    CONSTRAINT ledger_sequence CHECK (last_sequence <= 9007199254740991),
    CONSTRAINT ledger_epoch CHECK (daemon_epoch BETWEEN 1 AND 9007199254740991),
    CONSTRAINT ledger_mode CHECK (daemon_mode IN ('ready', 'recovering')),
    CONSTRAINT ledger_revision CHECK (daemon_revision <= 9007199254740991)
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;

CREATE TABLE principals (
    principal_id VARCHAR(255) PRIMARY KEY,
    principal_kind VARCHAR(16) NOT NULL,
    actor_id VARCHAR(255) NOT NULL,
    state VARCHAR(16) NOT NULL DEFAULT 'active',
    created_at_ms BIGINT NOT NULL,
    UNIQUE KEY principal_actor (actor_id),
    CONSTRAINT principal_type CHECK (principal_kind IN ('user', 'service', 'agent', 'system'))
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

CREATE TABLE projects (
    project_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin PRIMARY KEY,
    name LONGTEXT NOT NULL,
    weight BIGINT NOT NULL,
    revision BIGINT UNSIGNED NOT NULL,
    created_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    CONSTRAINT project_weight CHECK (weight BETWEEN 1 AND 10),
    CONSTRAINT project_revision CHECK (revision = 1)
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;

CREATE TABLE command_receipts (
    actor_key BINARY(32) NOT NULL,
    actor_id LONGTEXT NOT NULL,
    command_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    receipt_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    authority_generation CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    command_digest CHAR(71) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    committed_at_ms BIGINT NOT NULL,
    response_retained_until_ms BIGINT NOT NULL,
    response_json LONGTEXT NOT NULL,
    PRIMARY KEY (actor_key, command_id),
    UNIQUE KEY receipt_identity (receipt_id),
    UNIQUE KEY receipt_cause (actor_key, command_id, receipt_id),
    CONSTRAINT receipt_json CHECK (JSON_VALID(response_json))
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;

CREATE TABLE events (
    stream_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    sequence_number BIGINT UNSIGNED NOT NULL,
    event_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    event_type VARCHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    project_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    actor_key BINARY(32),
    command_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    causation_receipt_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    causation_instance_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    causation_event_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    recorded_at_ms BIGINT NOT NULL,
    envelope_json LONGTEXT NOT NULL,
    ready_slot TINYINT GENERATED ALWAYS AS (IF(FIELD(event_type,'DaemonReady'),1,NULL)) STORED,
    action_parent_type VARCHAR(64) CHARACTER SET ascii COLLATE ascii_bin GENERATED ALWAYS AS
        (IF(FIELD(event_type,'ActionOutcomeUnknown'),'DaemonRecoveryStarted',NULL)) STORED,
    PRIMARY KEY (stream_id, sequence_number),
    UNIQUE KEY event_identity (event_id),
    UNIQUE KEY event_in_stream (stream_id, event_id),
    UNIQUE KEY project_creation (project_id),
    UNIQUE KEY event_command (actor_key, command_id),
    UNIQUE KEY one_ready_per_start (stream_id, causation_event_id, ready_slot),
    UNIQUE KEY typed_event_in_stream (stream_id, event_id, event_type),
    KEY action_recovery_parent (stream_id, causation_event_id, action_parent_type),
    KEY event_receipt (actor_key, command_id, causation_receipt_id),
    KEY events_by_type (stream_id, event_type),
    CONSTRAINT event_project FOREIGN KEY (project_id) REFERENCES projects(project_id),
    CONSTRAINT event_command_receipt FOREIGN KEY (actor_key, command_id, causation_receipt_id)
        REFERENCES command_receipts(actor_key, command_id, receipt_id),
    CONSTRAINT event_parent FOREIGN KEY (stream_id, causation_event_id) REFERENCES events(stream_id, event_id),
    CONSTRAINT action_recovery_parent FOREIGN KEY (stream_id, causation_event_id, action_parent_type)
        REFERENCES events (stream_id, event_id, event_type),
    CONSTRAINT event_sequence CHECK (sequence_number BETWEEN 1 AND 9007199254740991),
    CONSTRAINT event_json CHECK (JSON_VALID(envelope_json)),
    CONSTRAINT event_causal_shape CHECK (
        (event_type = 'ProjectCreated' AND project_id IS NOT NULL AND actor_key IS NOT NULL
         AND command_id IS NOT NULL AND causation_receipt_id IS NOT NULL
         AND causation_instance_id IS NULL AND causation_event_id IS NULL)
        OR
        (event_type = 'DaemonRecoveryStarted' AND project_id IS NULL AND actor_key IS NULL
         AND command_id IS NULL AND causation_receipt_id IS NULL
         AND causation_instance_id IS NOT NULL AND causation_event_id IS NULL)
        OR
        (event_type IN ('DaemonReady','ActionOutcomeUnknown') AND project_id IS NULL AND actor_key IS NULL
         AND command_id IS NULL AND causation_receipt_id IS NULL
         AND causation_instance_id IS NULL AND causation_event_id IS NOT NULL)
    )
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;

CREATE TABLE resource_fences (
    fence_row_id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
    authority_generation CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    resource_kind LONGTEXT NOT NULL,
    resource_key LONGTEXT NOT NULL,
    last_fence BIGINT UNSIGNED NOT NULL,
    kind_digest BINARY(32) GENERATED ALWAYS AS (UNHEX(SHA2(resource_kind, 256))) STORED,
    key_digest BINARY(32) GENERATED ALWAYS AS (UNHEX(SHA2(resource_key, 256))) STORED,
    UNIQUE KEY fence_identity (authority_generation, kind_digest, key_digest)
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

CREATE TABLE resource_leases (
    lease_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin PRIMARY KEY,
    authority_generation CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    resource_kind LONGTEXT NOT NULL,
    resource_key LONGTEXT NOT NULL,
    owner_type LONGTEXT NOT NULL,
    owner_id LONGTEXT NOT NULL,
    daemon_epoch BIGINT UNSIGNED NOT NULL,
    fence BIGINT UNSIGNED NOT NULL,
    boot_identity LONGTEXT NOT NULL,
    ttl_ms BIGINT UNSIGNED NOT NULL,
    last_heartbeat_seq BIGINT UNSIGNED NOT NULL,
    expires_at_ms BIGINT NOT NULL,
    state ENUM('held','suspect','reconciling','released','revoked') NOT NULL,
    kind_digest BINARY(32) GENERATED ALWAYS AS (UNHEX(SHA2(resource_kind, 256))) STORED,
    key_digest BINARY(32) GENERATED ALWAYS AS (UNHEX(SHA2(resource_key, 256))) STORED,
    active_slot TINYINT GENERATED ALWAYS AS (IF(FIELD(state, 'held', 'suspect', 'reconciling'), 1, NULL)) STORED,
    UNIQUE KEY one_active_lease (authority_generation, kind_digest, key_digest, active_slot),
    CONSTRAINT lease_fence FOREIGN KEY (authority_generation, kind_digest, key_digest)
        REFERENCES resource_fences (authority_generation, kind_digest, key_digest)
        ON UPDATE RESTRICT ON DELETE RESTRICT,
    CONSTRAINT lease_ttl_positive CHECK (ttl_ms > 0),
    CONSTRAINT lease_state_present CHECK (state <> '')
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

CREATE TABLE actions (
    action_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin PRIMARY KEY,
    origin_kind ENUM('control_plane') NOT NULL,
    control_principal_id VARCHAR(255) NOT NULL,
    action_type LONGTEXT NOT NULL,
    payload_hash CHAR(71) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    authorization_ref LONGTEXT,
    policy_revision BIGINT UNSIGNED NOT NULL,
    resource_lease_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    authority_generation CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    daemon_epoch BIGINT UNSIGNED NOT NULL,
    fence BIGINT UNSIGNED NOT NULL,
    state ENUM('prepared','authorizing','approval_required','authorized','denied','dispatching','in_flight','observed_success','observed_failure','outcome_unknown','cancel_requested','cancelled') NOT NULL,
    reconcile_strategy ENUM('read_only_retryable','local_compare_and_set','provider_idempotency','observe_then_decide','manual_reconciliation') NOT NULL,
    provider_idempotency_key LONGTEXT,
    revision BIGINT UNSIGNED NOT NULL,
    created_at_ms BIGINT NOT NULL,
    KEY action_principal (control_principal_id),
    KEY action_lease (resource_lease_id),
    KEY action_recovery (authority_generation, state),
    CONSTRAINT action_principal FOREIGN KEY (control_principal_id) REFERENCES principals (principal_id),
    CONSTRAINT action_lease FOREIGN KEY (resource_lease_id) REFERENCES resource_leases (lease_id),
    CONSTRAINT action_origin_known CHECK (origin_kind <> ''),
    CONSTRAINT action_state_known CHECK (state <> ''),
    CONSTRAINT action_strategy_known CHECK (reconcile_strategy <> ''),
    CONSTRAINT action_pre_authorization CHECK (authorization_ref IS NULL OR FIELD(state,'prepared','authorizing','approval_required') = 0)
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

CREATE TABLE budget_accounts (
    account_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin PRIMARY KEY,
    scope_type ENUM('global','project','provider') NOT NULL,
    scope_id LONGTEXT NOT NULL,
    currency LONGTEXT NOT NULL,
    limit_micros BIGINT UNSIGNED NOT NULL,
    spent_micros BIGINT UNSIGNED NOT NULL,
    reserved_micros BIGINT UNSIGNED NOT NULL,
    revision BIGINT UNSIGNED NOT NULL,
    scope_digest BINARY(32) GENERATED ALWAYS AS (UNHEX(SHA2(scope_id, 256))) STORED,
    currency_digest BINARY(32) GENERATED ALWAYS AS (UNHEX(SHA2(currency, 256))) STORED,
    UNIQUE KEY budget_scope (scope_type, scope_digest, currency_digest),
    CONSTRAINT budget_scope_known CHECK (scope_type <> '')
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

CREATE TABLE budget_reservations (
    reservation_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin PRIMARY KEY,
    account_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    action_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    reserved_micros BIGINT UNSIGNED NOT NULL,
    settled_micros BIGINT UNSIGNED,
    state ENUM('held','unknown','settled','released') NOT NULL,
    pricing_version LONGTEXT NOT NULL,
    max_request_hash CHAR(71) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    UNIQUE KEY reservation_account_action (account_id, action_id),
    KEY reservation_action (action_id),
    CONSTRAINT reservation_account FOREIGN KEY (account_id) REFERENCES budget_accounts (account_id),
    CONSTRAINT reservation_action FOREIGN KEY (action_id) REFERENCES actions (action_id),
    CONSTRAINT reservation_state_known CHECK (state <> '')
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;
