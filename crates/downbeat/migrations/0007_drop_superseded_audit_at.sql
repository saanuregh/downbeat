-- Replaced by audit_at_id (at DESC, audit_id DESC), which serves every query on audit(at) as well.
DROP INDEX CONCURRENTLY IF EXISTS downbeat.audit_at;
