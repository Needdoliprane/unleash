CREATE TABLE mysql_project_ledger (
    singleton TINYINT UNSIGNED PRIMARY KEY CHECK (singleton = 1),
    schema_version BIGINT NOT NULL,
    schema_digest CHAR(71) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    authority_generation CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    stream_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    writer_epoch BIGINT UNSIGNED NOT NULL,
    last_sequence BIGINT UNSIGNED NOT NULL
) ENGINE = InnoDB;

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
    sequence_number BIGINT UNSIGNED NOT NULL CHECK (sequence_number >= 1),
    event_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    event_type VARCHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    project_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    actor_key BINARY(32) NOT NULL,
    command_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    causation_receipt_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    recorded_at_ms BIGINT NOT NULL,
    envelope_json LONGTEXT NOT NULL CHECK (JSON_VALID(envelope_json)),
    PRIMARY KEY (stream_id, sequence_number),
    UNIQUE KEY event_identity (event_id),
    UNIQUE KEY project_creation (project_id),
    UNIQUE KEY event_command (actor_key, command_id),
    FOREIGN KEY (project_id) REFERENCES projects(project_id),
    FOREIGN KEY (actor_key, command_id, causation_receipt_id)
        REFERENCES command_receipts(actor_key, command_id, receipt_id)
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4;
