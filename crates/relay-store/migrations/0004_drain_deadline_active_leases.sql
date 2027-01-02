ALTER TABLE cells ADD COLUMN drain_deadline_ms INTEGER;
ALTER TABLE cells ADD COLUMN active_lease_ids TEXT NOT NULL DEFAULT '[]';
