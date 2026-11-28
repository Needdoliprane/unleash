-- REQ-KNOW-005 : intentions de travail déclarées avant découverte.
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
