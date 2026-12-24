-- Pruning walks the oldest chains first; without this index, every 500-chain batch scans the whole chain table.
CREATE INDEX CONCURRENTLY IF NOT EXISTS chain_started_at ON downbeat.chain (started_at);
