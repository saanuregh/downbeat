-- Leave 20% free space on hot-updated tables so heartbeats, checkpoints, schedule refreshes,
-- worker heartbeats, and delivery claims stay HOT updates without rewriting every index.
ALTER TABLE downbeat.run SET (fillfactor = 80);
ALTER TABLE downbeat.schedule_state SET (fillfactor = 80);
ALTER TABLE downbeat.worker SET (fillfactor = 80);
ALTER TABLE downbeat.run_delivery SET (fillfactor = 80);
ALTER TABLE downbeat.event_delivery SET (fillfactor = 80);
