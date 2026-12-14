-- A workload service's resource can be put on another backend after it exists: the old row
-- stays, orphaned, with replaced_by pointing at the new one until `ikit res rm --replaced`.
-- So (workload, service, name) is unique only among rows not replaced, and resources can be on
-- amqp too. A resource that others were replaced by can't be deleted before them. SQLite can't
-- change a CHECK or drop a UNIQUE in place, so the table is rebuilt; nothing else references
-- workload_resources, so dropping it with foreign keys on is safe.
CREATE TABLE workload_resources_new (
    id           INTEGER PRIMARY KEY,
    workload_id  INTEGER NOT NULL REFERENCES workloads (id) ON DELETE CASCADE,
    service      TEXT    NOT NULL,
    name         TEXT    NOT NULL,
    api          TEXT    NOT NULL CHECK (api IN ('s3', 'sqs', 'amqp')),
    backend_id   INTEGER REFERENCES resource_backends (id) ON DELETE RESTRICT,
    external_id  TEXT    NOT NULL,
    outputs_json TEXT    NOT NULL DEFAULT '{}',
    origin       TEXT    NOT NULL CHECK (origin IN ('created', 'adopted')),
    status       TEXT    NOT NULL CHECK (status IN ('pending', 'ready')),
    orphaned     INTEGER NOT NULL DEFAULT 0,
    replaced_by  INTEGER REFERENCES workload_resources (id),
    created_at   TEXT    NOT NULL,
    updated_at   TEXT    NOT NULL
) STRICT;

INSERT INTO workload_resources_new
    (id, workload_id, service, name, api, backend_id, external_id, outputs_json, origin, status,
     orphaned, created_at, updated_at)
SELECT id, workload_id, service, name, api, backend_id, external_id, outputs_json, origin, status,
       orphaned, created_at, updated_at
FROM workload_resources;

DROP TABLE workload_resources;
ALTER TABLE workload_resources_new RENAME TO workload_resources;

CREATE INDEX workload_resources_backend ON workload_resources (backend_id);
CREATE UNIQUE INDEX workload_resources_current
    ON workload_resources (workload_id, service, name) WHERE replaced_by IS NULL;
