-- REQ-KNOW-005 : observation durable d'une page issue d'une intention déclarée.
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
