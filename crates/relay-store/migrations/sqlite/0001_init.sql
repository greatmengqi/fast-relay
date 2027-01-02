-- fast-relay authoritative state (SQLite).

CREATE TABLE IF NOT EXISTS cells (
    cell_id TEXT PRIMARY KEY,
    advertise_url TEXT NOT NULL,
    internal_url TEXT NOT NULL,
    capacity BIGINT NOT NULL,
    max_hosts BIGINT NOT NULL,
    active_splices BIGINT NOT NULL,
    incarnation TEXT NOT NULL,
    incarnations_seen BIGINT NOT NULL,
    ready BOOLEAN NOT NULL,
    draining BOOLEAN NOT NULL,
    drain_deadline_ms BIGINT,
    -- Counts drain and undrain decisions, so a Cell can tell a stale one from the current one.
    drain_generation BIGINT NOT NULL DEFAULT 0,
    admission TEXT NOT NULL,
    last_heartbeat_ms BIGINT NOT NULL,
    seat_incarnation TEXT,
    seat_seq BIGINT NOT NULL,
    created_at_ms BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS seats (
    cell_id TEXT NOT NULL,
    endpoint_id TEXT NOT NULL,
    route_epoch BIGINT,
    generation BIGINT NOT NULL,
    state TEXT NOT NULL,
    joined_at_ms BIGINT NOT NULL,
    host_public_key TEXT NOT NULL,
    fenced_at_ms BIGINT,
    updated_at_ms BIGINT NOT NULL,
    PRIMARY KEY (cell_id, endpoint_id)
);

CREATE INDEX IF NOT EXISTS idx_seats_endpoint ON seats (endpoint_id);

CREATE INDEX IF NOT EXISTS idx_seats_fenced ON seats (cell_id) WHERE fenced_at_ms IS NOT NULL;

CREATE TABLE IF NOT EXISTS route_epochs (
    endpoint_id TEXT PRIMARY KEY,
    epoch BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS routes (
    endpoint_id TEXT PRIMARY KEY,
    cell_id TEXT NOT NULL,
    epoch BIGINT NOT NULL,
    updated_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_routes_cell ON routes (cell_id);

CREATE TABLE IF NOT EXISTS leases (
    lease_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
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

CREATE INDEX IF NOT EXISTS idx_leases_cell ON leases (cell_id, kind);

CREATE TABLE IF NOT EXISTS revocations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    lease_id TEXT,
    endpoint_id TEXT,
    reason TEXT NOT NULL,
    revoked_at_ms BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_revocations_lease ON revocations (lease_id) WHERE lease_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_revocations_endpoint ON revocations (endpoint_id, revoked_at_ms) WHERE lease_id IS NULL;

CREATE INDEX IF NOT EXISTS idx_revocations_time ON revocations (revoked_at_ms);

CREATE TABLE IF NOT EXISTS revoked_tokens (
    jti TEXT PRIMARY KEY,
    reason TEXT NOT NULL,
    revoked_at_ms BIGINT NOT NULL,
    expires_at_ms BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS admission_selector (
    selector_id TEXT PRIMARY KEY,
    generation BIGINT NOT NULL,
    attempt_id TEXT,
    membership_json TEXT NOT NULL,
    updated_at_ms BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS admission_intents (
    attempt_id TEXT PRIMARY KEY,
    expected_generation BIGINT NOT NULL,
    previous_membership_json TEXT NOT NULL,
    membership_json TEXT NOT NULL,
    adds_cells BOOLEAN NOT NULL,
    created_at_ms BIGINT NOT NULL,
    committed_at_ms BIGINT
);
