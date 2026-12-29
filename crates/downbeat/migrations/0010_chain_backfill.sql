-- A backfill's chains, in the order of its dates: how its dates came out when it ends, and its results.
CREATE INDEX CONCURRENTLY IF NOT EXISTS chain_backfill ON downbeat.chain (backfill_id, chain_id)
    WHERE backfill_id IS NOT NULL;
