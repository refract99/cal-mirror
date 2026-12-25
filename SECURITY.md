# Security

Please report security problems privately, through **Security → Report a vulnerability** on the [GitHub repository](https://github.com/refract99/cal-mirror/security/advisories/new), not in a public issue. Leave out real calendar data, tokens and passwords.

Fixes are made for the latest release only.

## What to know when running it

- The console has one password, no second factor, and full control of the connected calendars. Five wrong passwords lock sign-in for 15 minutes. Put it behind https, and preferably behind a VPN or a proxy with its own sign-in.
- The database contains the titles, notes and guests of your events. It contains no passwords or sign-ins of calendars; those are in the secrets. Protect both, and their backups.
- `/healthz`, `/readyz` and `/metrics` need no sign-in. They show no event data, but `/metrics` need not be public.
- Agent tokens are stored as hashes, limited to chosen permissions and to 60 calls a minute, and can be revoked in the console.
- On Kubernetes the service may read and change the secrets of its own namespace. Give it a namespace of its own.
