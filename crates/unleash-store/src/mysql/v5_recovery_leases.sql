CREATE TABLE mysql_schema_migrations (
    version BIGINT PRIMARY KEY,
    source_digest CHAR(71) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    target_digest CHAR(71) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    completed_steps TINYINT UNSIGNED NOT NULL
) ENGINE = InnoDB DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_bin;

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
