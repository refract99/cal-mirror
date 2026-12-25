# Operate it

Commands are shown for Kubernetes, with `k` for `kubectl -n cal-mirror`. With Compose, use `docker compose stop` and `docker compose up -d`.

## Upgrade

Read the [changelog](../CHANGELOG.md), make a backup, then set the new version of the image. The database is brought up to date at the start. It cannot go back: to return to an older version, restore the backup.

## Backup and restore

The database holds state and settings, no secret values. Back up the volume (or `compose/data`) and the secrets.

```sh
k scale deploy/cal-mirror --replicas=0        # a clean stop also folds SQLite's journal into the file
# copy /data/cal-mirror.db from the volume, for example with a volume snapshot or a helper pod
k scale deploy/cal-mirror --replicas=1
```

To restore, stop, put the file back (delete any `cal-mirror.db-wal` and `-shm` beside it), start, and press **Run full comparison**.

Without any backup, an empty database also recovers: add the sources again. Copies and holds of the lost database are recognised by their marker, removed and written again. Invitations on the hub are taken over with their answers, and no guest or organizer is mailed. Tokens, rules and settings must be entered again.

Postgres instead of SQLite: set `database_url: postgres://…`. This puts a password in the ConfigMap; mount the bootstrap file from a Secret in that case.

## Change the console password

Replace `password_hash` in the secret with a new hash (`cal-mirror hash-password`):

```sh
k create secret generic admin --from-file=password_hash=hash --dry-run=client -o yaml | k replace -f -
```

It works within a minute. Open sessions last until they expire (12 hours). Five wrong passwords lock sign-in for 15 minutes.

## Rotate an agent's token

Rules and access, New token with the same permissions; give it to the agent; then ⋯, Revoke token on the old one. A revoked token gets 401 at once.

## A source is failing

Point at the status on **Sources** to read the reason, and use **Test connection**.

- *"the sign-in has expired or was revoked"*, or **Sign-in expiring**: press **Sign in**. Nothing is lost; changes made meanwhile are picked up.
- *"the calendar server rejected the username or password"*: update the secret. It is read again within two minutes, or at once after **Save**.
- *"… events are missing from the listing"*: more than half of the known events disappeared. If you did that on purpose, wait for the next poll. If not, press **Pause all polling** and look at the server.
- *"the provider asked to wait"*: nothing to do.

Polls slow down while a source fails (at most ten intervals or 30 minutes). **Save** makes it try again at once.

## A reply could not be sent

Tries follow after 1, 5, 15 and 60 minutes; then the reply shows **Failed** and a warning opens. **Invitations** shows the reason.

1. Correct the cause (mail server on **Rules and access**, password in the identity's secret).
2. Send it again by answering once more in the calendar app (for example Tentative, then Accepted), or put it back in the queue:

```sh
k scale deploy/cal-mirror --replicas=0
# on the volume:
sqlite3 cal-mirror.db "UPDATE outbox SET state='pending', attempts=0, next_at=0 WHERE state='failed'; UPDATE replies SET delivery='queued' WHERE delivery='failed';"
k scale deploy/cal-mirror --replicas=1
```

For invitations that Google owns, the queue commands do not help. Correct the cause, usually **Sign in** on the Google source, and answer once more in the calendar app.

## Watching it

- `/healthz` (process), `/readyz` (database), `/metrics` (Prometheus: polls, writes, mails, API calls, open alerts, events waiting to be written). None needs a sign-in and none shows event data.
- Logs are JSON lines on standard output without event titles or secrets. `RUST_LOG=debug` for more.
- Kept: activity 90 days, replies 1 year.

cal-mirror mails you when a source keeps failing, a sign-in is about to expire, a reply cannot be sent, or no invitation was filed for some days. It cannot tell you that it is down itself; watch `/readyz` with something else.
