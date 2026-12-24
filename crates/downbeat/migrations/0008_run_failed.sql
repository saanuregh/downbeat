-- Serves failed-run list queries ordered by (finished_at DESC, run_id DESC) without unused disjuncts.
CREATE INDEX CONCURRENTLY IF NOT EXISTS run_failed ON downbeat.run (finished_at DESC, run_id DESC)
    WHERE status = 'failed';
