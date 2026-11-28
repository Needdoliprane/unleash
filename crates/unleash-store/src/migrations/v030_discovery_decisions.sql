-- REQ-KNOW-009 : décision immuable liée à la recherche, au reçu de commande et au CAS.
CREATE TABLE discovery_receipts (
    receipt_id TEXT PRIMARY KEY,
    decision_id TEXT NOT NULL UNIQUE,
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    authority_generation TEXT NOT NULL,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    query_id TEXT NOT NULL REFERENCES discovery_query_access_observations(query_id),
    owner_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    content_object_hash TEXT NOT NULL REFERENCES object_records(object_hash),
    object_generation INTEGER NOT NULL CHECK (object_generation >= 1),
    recorded_at_ms INTEGER NOT NULL,
    valid_until_ms INTEGER NOT NULL CHECK (valid_until_ms > recorded_at_ms),
    CHECK (receipt_id != command_receipt_id AND decision_id != query_id)
) STRICT;

CREATE TRIGGER discovery_receipts_no_update BEFORE UPDATE ON discovery_receipts
BEGIN
    SELECT RAISE(ABORT, 'discovery receipt immutable');
END;
