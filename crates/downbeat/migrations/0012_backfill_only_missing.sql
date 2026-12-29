-- Whether the backfill passes over the dates on which nothing is missing, asked again before each date.
ALTER TABLE downbeat.backfill ADD COLUMN IF NOT EXISTS only_missing boolean NOT NULL DEFAULT false;
