-- Rules on titles, per customer source: a JSON list of {pattern, action, value}, first one first.
ALTER TABLE sources ADD COLUMN title_rules TEXT NOT NULL DEFAULT '[]';
-- The category the source or its rules gave a customer's event. While `category` is still the same,
-- the owner has not chosen another one, and it follows the rules.
ALTER TABLE events ADD COLUMN given TEXT NOT NULL DEFAULT '';
UPDATE events SET given = COALESCE((SELECT s.category FROM sources s WHERE s.id = events.owner_source_id), '') WHERE origin LIKE 'customer:%';
