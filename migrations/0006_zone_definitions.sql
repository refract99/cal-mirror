-- Time zone definitions written before began after events early in a year, and apps showed those
-- events in UTC. Look at every copy and invitation on the hub once more; only wrong ones are written.
UPDATE events SET dirty = 1, retry_at = 0 WHERE id IN (SELECT event_id FROM links WHERE kind = 'copy') OR origin = 'invitation';
UPDATE links SET desired_fp = '' WHERE kind = 'copy' OR (kind = 'original' AND event_id IN (SELECT id FROM events WHERE origin = 'invitation'));
