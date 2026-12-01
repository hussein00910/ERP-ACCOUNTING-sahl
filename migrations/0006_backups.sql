-- Backup runs: one row per backup attempt, manual or scheduled.
--
-- `error` holds the failure reason of a failed run, and the off-machine
-- failure of a succeeded run whose `offsite_status` is 'failed'. `warnings`
-- holds the pruning warnings of a run, one per line. Both are free of paths,
-- the encryption recipient and connection secrets, and at most 2,000
-- characters (enforced by the server).
CREATE TABLE backup_runs (
    id             BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    trigger        TEXT        NOT NULL CHECK (trigger IN ('scheduled', 'manual')),
    requested_by   BIGINT      REFERENCES users (id),
    started_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    finished_at    TIMESTAMPTZ,
    status         TEXT        NOT NULL CHECK (status IN ('running', 'succeeded', 'failed')),
    file_name      TEXT,
    size_bytes     BIGINT      CHECK (size_bytes >= 0),
    sha256         TEXT,
    offsite_status TEXT        CHECK (offsite_status IN ('not_configured', 'uploaded', 'failed')),
    error          TEXT,
    warnings       TEXT,
    -- A run is finished exactly when it is no longer running, and a
    -- succeeded run always names its archive.
    CHECK ((status = 'running') = (finished_at IS NULL)),
    CHECK (status <> 'succeeded' OR (file_name IS NOT NULL AND size_bytes IS NOT NULL
                                     AND sha256 IS NOT NULL AND offsite_status IS NOT NULL))
);

-- One run at a time: a second 'running' row violates this index.
CREATE UNIQUE INDEX backup_runs_one_running ON backup_runs ((true)) WHERE status = 'running';

INSERT INTO role_permissions (role_id, permission)
SELECT r.id, p.permission
FROM roles r
CROSS JOIN (VALUES ('backups.read'), ('backups.run')) AS p (permission)
WHERE r.name = 'admin';
