-- What the person chose for a backfill's tasks, needed again on every date: which run first, whose runs
-- check no conditions, and which are left out.
ALTER TABLE downbeat.backfill
    ADD COLUMN IF NOT EXISTS run_first text[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS ignore_conditions_of text[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS leave_out text[] NOT NULL DEFAULT '{}';
