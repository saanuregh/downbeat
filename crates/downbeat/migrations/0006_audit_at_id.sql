-- Matches audit keyset pagination (at DESC, audit_id DESC) and oldest-first audit pruning without sorting.
CREATE INDEX CONCURRENTLY IF NOT EXISTS audit_at_id ON downbeat.audit (at DESC, audit_id DESC);
