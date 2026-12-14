-- Env history: every change to env, at both levels, with who made it (`cli:alice`,
-- `console:alice`). An environment's rows have a workload and service; the image's
-- (a registry version's declarations) have neither. A secret's value is never kept:
-- old_value and new_value are NULL for secrets. One action shares a batch.
-- Rows go with their workload or registry service.
CREATE TABLE env_changes (
    id                  INTEGER PRIMARY KEY,
    batch               TEXT    NOT NULL,
    workload_id         INTEGER REFERENCES workloads (id) ON DELETE CASCADE,
    service             TEXT,
    registry_service_id INTEGER NOT NULL REFERENCES registry_services (id) ON DELETE CASCADE,
    version             TEXT    NOT NULL,
    name                TEXT    NOT NULL,
    change              TEXT    NOT NULL,
    secret              INTEGER NOT NULL DEFAULT 0 CHECK (secret IN (0, 1)),
    old_value           TEXT,
    new_value           TEXT,
    detail              TEXT,
    actor               TEXT    NOT NULL,
    at                  TEXT    NOT NULL,
    CHECK ((workload_id IS NULL) = (service IS NULL)),
    CHECK (secret = 0 OR (old_value IS NULL AND new_value IS NULL))
) STRICT;

CREATE INDEX env_changes_workload ON env_changes (workload_id, service, id);
CREATE INDEX env_changes_registry ON env_changes (registry_service_id, id);
