-- The console's audit page reads entries between two dates, the last 7 days unless asked. Without this,
-- an old day is found by walking back over every newer entry.
CREATE INDEX audit_at ON downbeat.audit (at);
