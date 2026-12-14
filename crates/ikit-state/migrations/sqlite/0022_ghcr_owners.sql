-- GitHub users and orgs whose GHCR packages the org lists (`ikit registry ghcr add-owner`),
-- besides the ghcr.io login's own user and the owners of the registry's GHCR images. They use
-- the one ghcr.io login, and stay when it is replaced. Stored lowercase.
CREATE TABLE ghcr_owners (
    owner    TEXT PRIMARY KEY,
    added_at TEXT NOT NULL
) STRICT;
