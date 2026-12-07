-- Host roles (built into ikit) an org picked for a target, with the values each last ran with.
CREATE TABLE target_roles (
    target_id   INTEGER NOT NULL REFERENCES targets (id) ON DELETE CASCADE,
    role        TEXT    NOT NULL,
    params_json TEXT    NOT NULL DEFAULT '{}',
    updated_at  TEXT    NOT NULL,
    PRIMARY KEY (target_id, role)
) STRICT;

-- Every run of a role on a target.
CREATE TABLE role_runs (
    id          INTEGER PRIMARY KEY,
    target_id   INTEGER NOT NULL REFERENCES targets (id) ON DELETE CASCADE,
    role        TEXT    NOT NULL,
    action      TEXT    NOT NULL CHECK (action IN ('install', 'remove')),
    checksum    TEXT    NOT NULL,
    params_json TEXT    NOT NULL DEFAULT '{}',
    result      TEXT    NOT NULL,
    exit_code   INTEGER,
    error       TEXT,
    output_tail TEXT,
    ran_by      TEXT    NOT NULL DEFAULT '',
    ran_at      TEXT    NOT NULL
) STRICT;

CREATE INDEX role_runs_target ON role_runs (target_id, id);
