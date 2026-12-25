-- The owner's answers waiting to be given to Google, for invitations that Google owns. Apart from
-- the outbox on purpose: nothing here can ever be sent as mail. A row goes once Google has the
-- answer; without next_at the tries are used up. `was` is what Google had when the owner answered.
CREATE TABLE google_answers (
  reply_id TEXT PRIMARY KEY, event_id TEXT NOT NULL, slot BIGINT, status TEXT NOT NULL,
  was TEXT NOT NULL, next_at BIGINT
);
CREATE INDEX google_answers_event ON google_answers (event_id);
