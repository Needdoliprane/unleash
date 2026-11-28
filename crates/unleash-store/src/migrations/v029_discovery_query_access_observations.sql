-- REQ-KNOW-005/009 : révisions de suspension observées lors des nouvelles visites.
CREATE TABLE discovery_query_access_observations (
    query_id TEXT PRIMARY KEY REFERENCES discovery_queries(query_id) ON DELETE CASCADE,
    actor_suspensions_json TEXT NOT NULL
        CHECK (json_valid(actor_suspensions_json) AND json_type(actor_suspensions_json) = 'array')
) STRICT;
