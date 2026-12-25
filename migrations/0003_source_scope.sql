-- Which part of a source is used: from which day on, which calendar, of which account.
-- Sources that exist already keep working as they did: no first day, the account's main calendar.
ALTER TABLE sources ADD COLUMN start_from TEXT NOT NULL DEFAULT '';
ALTER TABLE sources ADD COLUMN account TEXT NOT NULL DEFAULT '';
ALTER TABLE sources ADD COLUMN calendar_name TEXT NOT NULL DEFAULT '';
-- 0 until the owner has seen the account and chosen the calendar; nothing is read or written before.
ALTER TABLE sources ADD COLUMN confirmed BIGINT NOT NULL DEFAULT 1;
-- 1 for a customer's event that another calendar already shows.
ALTER TABLE events ADD COLUMN hidden BIGINT NOT NULL DEFAULT 0;
CREATE INDEX events_same ON events (uid);
