-- Immutable logical coordinates for exact publications (REQ-COMP-009).
CREATE TABLE workflow_publication_versions (
    workflow_version_id TEXT PRIMARY KEY REFERENCES workflow_versions(workflow_version_id),
    workflow_id TEXT NOT NULL,
    version INTEGER NOT NULL CHECK (version BETWEEN 1 AND 4294967295),
    validation_report_id TEXT NOT NULL REFERENCES workflow_validation_reports(validation_report_id),
    UNIQUE (workflow_id, version)
) STRICT;
