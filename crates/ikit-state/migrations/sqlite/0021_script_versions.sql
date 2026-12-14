-- Every saved version of each script, so a bad edit can be compared and undone. A version is
-- kept whenever `script add` changes the body (the whole file); the newest is the current one.
-- saved_by is who added it (`cli:user@host`, the console, `up`); '' when unknown.
CREATE TABLE script_versions (
    id        INTEGER PRIMARY KEY,
    script_id INTEGER NOT NULL REFERENCES scripts (id) ON DELETE CASCADE,
    checksum  TEXT    NOT NULL,
    body      TEXT    NOT NULL,
    source    TEXT,
    saved_by  TEXT    NOT NULL DEFAULT '',
    saved_at  TEXT    NOT NULL
) STRICT;

CREATE INDEX script_versions_script ON script_versions (script_id, id);

-- What each script is now is its first version.
INSERT INTO script_versions (script_id, checksum, body, source, saved_by, saved_at)
SELECT id, checksum, body, source, '', updated_at FROM scripts;
