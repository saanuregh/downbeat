-- Tracks which build planned each schedule's `next_due_at`, so a newer build wakes stale future
-- or null wakeups during rolling deploys without re-evaluating rules on every 60-second heartbeat.
ALTER TABLE downbeat.schedule_state ADD COLUMN planned_build text;
