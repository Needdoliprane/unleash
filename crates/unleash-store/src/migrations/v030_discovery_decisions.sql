-- REQ-KNOW-009 : décision immuable liée à la recherche, au reçu de commande et au CAS.
CREATE TABLE discovery_receipt_details (
    discovery_receipt_id TEXT PRIMARY KEY REFERENCES discovery_receipts(discovery_receipt_id),
    decision_id TEXT NOT NULL UNIQUE,
    command_receipt_id TEXT NOT NULL UNIQUE REFERENCES command_receipts(receipt_id) DEFERRABLE INITIALLY DEFERRED,
    project_id TEXT NOT NULL REFERENCES projects(project_id),
    query_id TEXT NOT NULL REFERENCES discovery_query_access_observations(query_id),
    owner_principal_id TEXT NOT NULL REFERENCES principals(principal_id),
    object_generation INTEGER NOT NULL CHECK (object_generation >= 1),
    valid_until_ms INTEGER NOT NULL,
    CHECK (discovery_receipt_id != command_receipt_id AND decision_id != query_id)
) STRICT;

CREATE TRIGGER discovery_receipt_details_no_update BEFORE UPDATE ON discovery_receipt_details
BEGIN
    SELECT RAISE(ABORT, 'discovery receipt immutable');
END;

CREATE TRIGGER discovery_receipts_v030_no_update BEFORE UPDATE ON discovery_receipts
WHEN EXISTS (
    SELECT 1 FROM discovery_receipt_details
    WHERE discovery_receipt_id = OLD.discovery_receipt_id
)
BEGIN
    SELECT RAISE(ABORT, 'discovery receipt immutable');
END;
