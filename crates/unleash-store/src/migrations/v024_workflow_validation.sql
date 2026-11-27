-- REQ-COMP-002: rapport immuable et manifeste exact, propres au projet.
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
