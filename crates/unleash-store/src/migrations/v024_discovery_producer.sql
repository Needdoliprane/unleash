-- REQ-KNOW-005, REQ-KNOW-008 : intentions de travail, recherches et reçus de découverte.
-- Chaque ligne est engagée dans la transaction du reçu de commande qui la décide.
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

CREATE TABLE discovery_queries (
 query_id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES projects(project_id),
 intent_id TEXT NOT NULL REFERENCES work_intents(intent_id),
 intent_revision INTEGER NOT NULL CHECK(intent_revision >= 1),
 command_id TEXT NOT NULL,
 actor_id TEXT NOT NULL,
 command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 request_json TEXT NOT NULL CHECK(json_valid(request_json)),
 coverage_json TEXT NOT NULL CHECK(json_valid(coverage_json)),
 coverage_ref TEXT NOT NULL,
 catalog_revision INTEGER NOT NULL CHECK(catalog_revision >= 0),
 observed_at_ms INTEGER NOT NULL
) STRICT;

-- Le reçu discovery_receipts reste immuable ; ses octets canoniques sont conservés à part.
CREATE TABLE discovery_receipt_documents (
 discovery_receipt_id TEXT PRIMARY KEY REFERENCES discovery_receipts(discovery_receipt_id),
 project_id TEXT NOT NULL REFERENCES projects(project_id),
 intent_id TEXT NOT NULL REFERENCES work_intents(intent_id),
 command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
 receipt_json TEXT NOT NULL CHECK(json_valid(receipt_json)),
 valid_until_ms INTEGER NOT NULL,
 recorded_at_ms INTEGER NOT NULL
) STRICT;
