-- "Include call information" for sources copied as time and title. Off for sources that exist already.
ALTER TABLE sources ADD COLUMN include_call BIGINT NOT NULL DEFAULT 0;
-- Call information cal-mirror added to the owner's own hub event, taken from the same meeting on a customer's calendar.
ALTER TABLE events ADD COLUMN call_added TEXT NOT NULL DEFAULT '';
-- Guests' answers and call information were not stored before, so read the calendars again once.
UPDATE source_state SET sync_marker = NULL WHERE source_id IN (SELECT id FROM sources WHERE role <> 'hub');
