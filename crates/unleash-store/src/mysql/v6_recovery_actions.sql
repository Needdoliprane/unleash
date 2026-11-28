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

ALTER TABLE events
    ADD COLUMN ready_slot TINYINT GENERATED ALWAYS AS (IF(FIELD(event_type,'DaemonReady'),1,NULL)) STORED,
    ADD COLUMN action_parent_type VARCHAR(64) CHARACTER SET ascii COLLATE ascii_bin GENERATED ALWAYS AS
        (IF(FIELD(event_type,'ActionOutcomeUnknown'),'DaemonRecoveryStarted',NULL)) STORED,
    ADD UNIQUE KEY one_ready_per_start (stream_id, causation_event_id, ready_slot),
    ADD UNIQUE KEY typed_event_in_stream (stream_id, event_id, event_type),
    ADD KEY action_recovery_parent (stream_id, causation_event_id, action_parent_type),
    ADD CONSTRAINT action_recovery_parent FOREIGN KEY (stream_id, causation_event_id, action_parent_type)
        REFERENCES events (stream_id, event_id, event_type),
    DROP INDEX recovery_completion,
    DROP CHECK events_chk_3,
    ADD CONSTRAINT event_causal_shape CHECK (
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
    );
