-- Sidecar keyed by immutable turn sequence. Existing text and FTS rows are untouched.
CREATE TABLE turn_parts (
    turn INTEGER PRIMARY KEY REFERENCES turns(seq) ON DELETE CASCADE,
    body TEXT NOT NULL CHECK(json_valid(body))
) STRICT;
PRAGMA user_version = 11;
