-- REQ-COMP-010: existing publications have no inferred project authority.
ALTER TABLE workflow_versions
 ADD COLUMN publication_project_id TEXT REFERENCES projects(project_id);

-- Version-derived drafts own the exact published content by digest in CAS.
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
