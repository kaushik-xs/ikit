-- Hooks ikit attaches itself, from a script's `attach:` header (e.g. create-service-dbs as
-- `service-dbs`, post-data, wherever a service has DB_NAME, DB_USER and DB_PASSWORD).
-- `auto` names the script; NULL for hooks a person added.
ALTER TABLE hooks ADD COLUMN auto TEXT;

-- Hooks someone removed after ikit attached them: ikit doesn't attach them to that
-- workload again. Adding the hook by hand clears it.
CREATE TABLE hook_optouts (
    workload_id INTEGER NOT NULL REFERENCES workloads (id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    created_at  TEXT    NOT NULL,
    PRIMARY KEY (workload_id, name)
) STRICT;
