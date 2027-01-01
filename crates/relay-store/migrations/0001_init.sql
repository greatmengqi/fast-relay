-- fast-relay persistent state schema (SQLite; PostgreSQL-compatible types).

CREATE TABLE IF NOT EXISTS cells (
    cell_id TEXT PRIMARY KEY,
    advertise_url TEXT NOT NULL,
    internal_url TEXT NOT NULL,
    capacity INTEGER NOT NULL,
    active_splices INTEGER NOT NULL,
    epoch INTEGER NOT NULL,
    draining INTEGER NOT NULL DEFAULT 0,
    healthy INTEGER NOT NULL DEFAULT 1,
    last_heartbeat_ms INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS cell_endpoints (
    cell_id TEXT NOT NULL,
    endpoint_id TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (cell_id, endpoint_id)
);

CREATE TABLE IF NOT EXISTS routes (
    endpoint_id TEXT PRIMARY KEY,
    cell_id TEXT NOT NULL,
    epoch INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS leases (
    lease_id TEXT PRIMARY KEY,
    endpoint_id TEXT NOT NULL,
    cell_id TEXT NOT NULL,
    subject TEXT NOT NULL,
    epoch INTEGER NOT NULL,
    issued_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    revoked_at_ms INTEGER
);

CREATE INDEX IF NOT EXISTS idx_leases_endpoint ON leases (endpoint_id);
CREATE INDEX IF NOT EXISTS idx_leases_expires ON leases (expires_at_ms);

CREATE TABLE IF NOT EXISTS revocations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    lease_id TEXT,
    endpoint_id TEXT,
    reason TEXT NOT NULL,
    revoked_at_ms INTEGER NOT NULL
);
