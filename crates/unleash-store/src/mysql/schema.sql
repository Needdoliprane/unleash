CREATE TABLE mysql_project_ledger (
    singleton TINYINT UNSIGNED PRIMARY KEY CHECK (singleton = 1),
    schema_version BIGINT NOT NULL,
    schema_digest CHAR(71) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    authority_generation CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    stream_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    writer_epoch BIGINT UNSIGNED NOT NULL,
    last_sequence BIGINT UNSIGNED NOT NULL CHECK (last_sequence <= 9007199254740991),
    owner_uid INT UNSIGNED NOT NULL,
    daemon_epoch BIGINT UNSIGNED NOT NULL CHECK (daemon_epoch BETWEEN 1 AND 9007199254740991),
    daemon_instance_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    boot_identity LONGTEXT NOT NULL,
    daemon_mode VARCHAR(16) CHARACTER SET ascii COLLATE ascii_bin NOT NULL
        CHECK (daemon_mode IN ('ready', 'recovering')),
    daemon_revision BIGINT UNSIGNED NOT NULL CHECK (daemon_revision <= 9007199254740991),
    daemon_started_at_ms BIGINT NOT NULL
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4;

CREATE TABLE principals (
    principal_id VARCHAR(255) PRIMARY KEY,
    principal_kind VARCHAR(16) NOT NULL CHECK (principal_kind IN ('user', 'service', 'agent', 'system')),
    actor_id VARCHAR(255) NOT NULL UNIQUE,
    state VARCHAR(16) NOT NULL DEFAULT 'active',
    created_at_ms BIGINT NOT NULL
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

CREATE TABLE projects (
    project_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin PRIMARY KEY,
    name LONGTEXT NOT NULL,
    weight BIGINT NOT NULL CHECK (weight BETWEEN 1 AND 10),
    revision BIGINT UNSIGNED NOT NULL CHECK (revision = 1),
    created_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4;

CREATE TABLE command_receipts (
    actor_key BINARY(32) NOT NULL,
    actor_id LONGTEXT NOT NULL,
    command_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    receipt_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    authority_generation CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    command_digest CHAR(71) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    committed_at_ms BIGINT NOT NULL,
    response_retained_until_ms BIGINT NOT NULL,
    response_json LONGTEXT NOT NULL CHECK (JSON_VALID(response_json)),
    PRIMARY KEY (actor_key, command_id),
    UNIQUE KEY receipt_identity (receipt_id),
    UNIQUE KEY receipt_cause (actor_key, command_id, receipt_id)
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4;

CREATE TABLE events (
    stream_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    sequence_number BIGINT UNSIGNED NOT NULL CHECK (sequence_number BETWEEN 1 AND 9007199254740991),
    event_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    event_type VARCHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    project_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    actor_key BINARY(32),
    command_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    causation_receipt_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    causation_instance_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    causation_event_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin,
    recorded_at_ms BIGINT NOT NULL,
    envelope_json LONGTEXT NOT NULL CHECK (JSON_VALID(envelope_json)),
    PRIMARY KEY (stream_id, sequence_number),
    UNIQUE KEY event_identity (event_id),
    UNIQUE KEY event_in_stream (stream_id, event_id),
    UNIQUE KEY project_creation (project_id),
    UNIQUE KEY event_command (actor_key, command_id),
    UNIQUE KEY recovery_completion (stream_id, causation_event_id),
    KEY events_by_type (stream_id, event_type),
    FOREIGN KEY (project_id) REFERENCES projects(project_id),
    FOREIGN KEY (actor_key, command_id, causation_receipt_id)
        REFERENCES command_receipts(actor_key, command_id, receipt_id),
    FOREIGN KEY (stream_id, causation_event_id) REFERENCES events(stream_id, event_id),
    CHECK (
        (event_type = 'ProjectCreated' AND project_id IS NOT NULL AND actor_key IS NOT NULL
         AND command_id IS NOT NULL AND causation_receipt_id IS NOT NULL
         AND causation_instance_id IS NULL AND causation_event_id IS NULL)
        OR
        (event_type = 'DaemonRecoveryStarted' AND project_id IS NULL AND actor_key IS NULL
         AND command_id IS NULL AND causation_receipt_id IS NULL
         AND causation_instance_id IS NOT NULL AND causation_event_id IS NULL)
        OR
        (event_type = 'DaemonReady' AND project_id IS NULL AND actor_key IS NULL
         AND command_id IS NULL AND causation_receipt_id IS NULL
         AND causation_instance_id IS NULL AND causation_event_id IS NOT NULL)
    )
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4;
