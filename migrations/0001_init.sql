-- Portable between SQLite and Postgres: text ids, epoch-second BIGINT times, 0/1 BIGINT flags.
CREATE TABLE sources (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, type TEXT NOT NULL, role TEXT NOT NULL,
  secret_ref TEXT NOT NULL, calendar_ref TEXT NOT NULL DEFAULT '', poll_interval_s BIGINT NOT NULL,
  copy_level TEXT NOT NULL DEFAULT 'full', category TEXT NOT NULL DEFAULT '',
  skip_declined BIGINT NOT NULL DEFAULT 1, write_back BIGINT NOT NULL DEFAULT 0,
  paused BIGINT NOT NULL DEFAULT 0, removing BIGINT NOT NULL DEFAULT 0, created_at BIGINT NOT NULL
);
-- Exactly one hub and one outside-tools calendar.
CREATE UNIQUE INDEX sources_single_role ON sources (role) WHERE role <> 'customer';
CREATE TABLE source_state (
  source_id TEXT PRIMARY KEY, sync_marker TEXT, last_poll_at BIGINT, last_success_at BIGINT,
  consecutive_failures BIGINT NOT NULL DEFAULT 0, status TEXT NOT NULL DEFAULT 'new',
  status_detail TEXT NOT NULL DEFAULT '', credential_expires_at BIGINT
);
CREATE TABLE events (
  id TEXT PRIMARY KEY, origin TEXT NOT NULL, owner_source_id TEXT NOT NULL DEFAULT '',
  uid TEXT NOT NULL, recurrence_id TEXT NOT NULL DEFAULT '', summary TEXT NOT NULL DEFAULT '',
  starts_at BIGINT NOT NULL, ends_at BIGINT NOT NULL, all_day BIGINT NOT NULL DEFAULT 0,
  category TEXT NOT NULL DEFAULT '', owner_status TEXT NOT NULL DEFAULT '', organizer TEXT NOT NULL DEFAULT '',
  is_series BIGINT NOT NULL DEFAULT 0, updated_at BIGINT NOT NULL, ics TEXT NOT NULL,
  organised TEXT NOT NULL DEFAULT '', deleted BIGINT NOT NULL DEFAULT 0,
  dirty BIGINT NOT NULL DEFAULT 0, retry_at BIGINT NOT NULL DEFAULT 0, attempts BIGINT NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX events_uid ON events (origin, uid, recurrence_id);
CREATE INDEX events_dirty ON events (dirty, retry_at);
CREATE INDEX events_span ON events (starts_at, ends_at);
CREATE TABLE links (
  id TEXT PRIMARY KEY, event_id TEXT NOT NULL, source_id TEXT NOT NULL, remote_id TEXT NOT NULL,
  remote_version TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL, last_written_at BIGINT NOT NULL DEFAULT 0,
  desired_fp TEXT NOT NULL DEFAULT '', remote_fp TEXT NOT NULL DEFAULT ''
);
CREATE UNIQUE INDEX links_remote ON links (source_id, remote_id);
CREATE UNIQUE INDEX links_event ON links (event_id, source_id, kind);
CREATE TABLE invitations (
  id TEXT PRIMARY KEY, event_id TEXT NOT NULL, message_id TEXT NOT NULL, invited_identity TEXT NOT NULL,
  filed_by_token_id TEXT NOT NULL, filed_at BIGINT NOT NULL, sequence BIGINT NOT NULL, state TEXT NOT NULL
);
CREATE UNIQUE INDEX invitations_event ON invitations (event_id);
-- One row per attachment filed, holding the original result so that a repeat returns it.
CREATE TABLE filings (
  message_id TEXT NOT NULL, content_hash TEXT NOT NULL, uid TEXT NOT NULL, sequence BIGINT NOT NULL,
  method TEXT NOT NULL, result TEXT NOT NULL, filed_at BIGINT NOT NULL, PRIMARY KEY (message_id, content_hash)
);
CREATE TABLE replies (
  id TEXT PRIMARY KEY, invitation_id TEXT NOT NULL, event_summary TEXT NOT NULL, answer TEXT NOT NULL,
  from_identity TEXT NOT NULL, answered_on TEXT NOT NULL, created_at BIGINT NOT NULL, sent_at BIGINT,
  delivery TEXT NOT NULL, attempts BIGINT NOT NULL DEFAULT 0, last_error TEXT NOT NULL DEFAULT ''
);
-- Mail waiting to go out. Written in the same transaction as the change that caused it.
CREATE TABLE outbox (
  id TEXT PRIMARY KEY, kind TEXT NOT NULL, reply_id TEXT NOT NULL DEFAULT '', sender TEXT NOT NULL,
  recipient TEXT NOT NULL, subject TEXT NOT NULL, body TEXT NOT NULL, ics TEXT NOT NULL DEFAULT '',
  method TEXT NOT NULL DEFAULT '', created_at BIGINT NOT NULL, next_at BIGINT NOT NULL,
  attempts BIGINT NOT NULL DEFAULT 0, state TEXT NOT NULL DEFAULT 'pending', last_error TEXT NOT NULL DEFAULT ''
);
CREATE INDEX outbox_due ON outbox (state, next_at);
CREATE TABLE proposals (
  id TEXT PRIMARY KEY, title TEXT NOT NULL, starts_at BIGINT NOT NULL, ends_at BIGINT NOT NULL,
  quote TEXT NOT NULL, source_message_id TEXT NOT NULL, identity TEXT NOT NULL,
  proposed_by_token_id TEXT NOT NULL, state TEXT NOT NULL, event_id TEXT NOT NULL DEFAULT '', created_at BIGINT NOT NULL
);
CREATE UNIQUE INDEX proposals_repeat ON proposals (source_message_id, title, starts_at);
CREATE TABLE rules (id TEXT PRIMARY KEY, position BIGINT NOT NULL, kind TEXT NOT NULL, pattern TEXT NOT NULL, category TEXT NOT NULL);
CREATE TABLE signatures (name TEXT PRIMARY KEY, match_field TEXT NOT NULL, pattern TEXT NOT NULL);
CREATE TABLE tokens (
  id TEXT PRIMARY KEY, agent_name TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE, token_suffix TEXT NOT NULL,
  scopes TEXT NOT NULL, created_at BIGINT NOT NULL, last_used_at BIGINT, revoked_at BIGINT
);
CREATE TABLE identities (address TEXT PRIMARY KEY, smtp_secret_ref TEXT NOT NULL, default_category TEXT NOT NULL DEFAULT '', position BIGINT NOT NULL);
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE activity (
  id TEXT PRIMARY KEY, at BIGINT NOT NULL, action TEXT NOT NULL, event_summary TEXT NOT NULL DEFAULT '',
  detail TEXT NOT NULL DEFAULT '', severity TEXT NOT NULL DEFAULT 'info', source_id TEXT NOT NULL DEFAULT ''
);
CREATE INDEX activity_at ON activity (at);
CREATE TABLE alerts (
  id TEXT PRIMARY KEY, kind TEXT NOT NULL, source_id TEXT NOT NULL DEFAULT '', opened_at BIGINT NOT NULL,
  closed_at BIGINT, message TEXT NOT NULL, notified_at BIGINT
);
CREATE TABLE sessions (id_hash TEXT PRIMARY KEY, csrf TEXT NOT NULL, expires_at BIGINT NOT NULL);

INSERT INTO signatures (name, match_field, pattern) VALUES
  ('Boardy', 'organizer', 'boardy@boardy.ai'), ('cal.com', 'uid', '@cal.com');
INSERT INTO rules (id, position, kind, pattern, category) VALUES
  ('rule-boardy', 1, 'created_by', 'Boardy', 'Boardy'),
  ('rule-calcom', 2, 'created_by', 'cal.com', 'Bookings'),
  ('rule-fallback', 1000000, 'fallback', '', 'Unsorted');
-- Small changes waiting to be made to the owner's own hub events (a category, a guest's answer).
CREATE TABLE hub_edits (id TEXT PRIMARY KEY, event_id TEXT NOT NULL, kind TEXT NOT NULL, name TEXT NOT NULL DEFAULT '', slot TEXT NOT NULL DEFAULT '', value TEXT NOT NULL);
