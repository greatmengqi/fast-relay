CREATE TABLE IF NOT EXISTS pairing_invites (
    code_hash TEXT PRIMARY KEY,
    invite_id TEXT NOT NULL UNIQUE,
    role TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    pinned_pubkey TEXT,
    label TEXT,
    created_at BIGINT NOT NULL,
    expires_at BIGINT NOT NULL,
    used_at BIGINT
);

CREATE INDEX IF NOT EXISTS idx_pairing_invites_expires ON pairing_invites (expires_at);

CREATE INDEX IF NOT EXISTS idx_pairing_invites_used ON pairing_invites (used_at);

CREATE TABLE IF NOT EXISTS endpoint_hosts (
    endpoint TEXT PRIMARY KEY,
    host_pubkey TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS paired_devices (
    device_id TEXT PRIMARY KEY,
    role TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    label TEXT,
    pinned_host_pubkey TEXT,
    current_ver BIGINT NOT NULL,
    current_key_hash TEXT NOT NULL,
    current_exp BIGINT NOT NULL,
    grace_ver BIGINT NOT NULL DEFAULT 0,
    grace_key_hash TEXT,
    grace_exp BIGINT NOT NULL DEFAULT 0,
    last_rotated_at BIGINT NOT NULL,
    created_at BIGINT NOT NULL,
    last_seen_at BIGINT NOT NULL,
    revoked_at BIGINT
);

CREATE INDEX IF NOT EXISTS idx_paired_devices_endpoint ON paired_devices (endpoint);

CREATE INDEX IF NOT EXISTS idx_paired_devices_revoked ON paired_devices (revoked_at);
