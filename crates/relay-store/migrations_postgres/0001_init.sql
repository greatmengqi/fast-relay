-- fast-relay persistent state schema (PostgreSQL).

CREATE TABLE IF NOT EXISTS cells (
    cell_id TEXT PRIMARY KEY,
    advertise_url TEXT NOT NULL,
    internal_url TEXT NOT NULL,
    capacity BIGINT NOT NULL,
    active_splices BIGINT NOT NULL,
    epoch BIGINT NOT NULL,
    draining BOOLEAN NOT NULL DEFAULT FALSE,
    healthy BOOLEAN NOT NULL DEFAULT TRUE,
    last_heartbeat_ms BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    cell_incarnation TEXT NOT NULL DEFAULT '',
    ready BOOLEAN NOT NULL DEFAULT TRUE
);

CREATE TABLE IF NOT EXISTS cell_endpoints (
    cell_id TEXT NOT NULL,
    endpoint_id TEXT NOT NULL,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (cell_id, endpoint_id)
);

CREATE TABLE IF NOT EXISTS routes (
    endpoint_id TEXT PRIMARY KEY,
    cell_id TEXT NOT NULL,
    epoch BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS route_epochs (
    endpoint_id TEXT PRIMARY KEY,
    last_epoch BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS leases (
    lease_id TEXT PRIMARY KEY,
    endpoint_id TEXT NOT NULL,
    cell_id TEXT NOT NULL,
    subject TEXT NOT NULL,
    epoch BIGINT NOT NULL,
    issued_at_ms BIGINT NOT NULL,
    expires_at_ms BIGINT NOT NULL,
    revoked_at_ms BIGINT
);

CREATE INDEX IF NOT EXISTS idx_leases_endpoint ON leases (endpoint_id);
CREATE INDEX IF NOT EXISTS idx_leases_expires ON leases (expires_at_ms);

CREATE TABLE IF NOT EXISTS revocations (
    id BIGSERIAL PRIMARY KEY,
    lease_id TEXT,
    endpoint_id TEXT,
    reason TEXT NOT NULL,
    revoked_at_ms BIGINT NOT NULL
);
