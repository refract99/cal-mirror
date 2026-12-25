# Settings

Most settings are made in the console and kept in the database. What the service needs before that is in the bootstrap file, `/config/cal-mirror.yaml` unless the first argument or `CAL_MIRROR_CONFIG` names another. It is read once at start, and unknown keys are refused.

| Key | Meaning | Default |
|---|---|---|
| `listen` | Address and port | `0.0.0.0:8080` |
| `database_url` | `sqlite:///data/cal-mirror.db` or `postgres://user:password@host/name` | required |
| `timezone` | Yours, for example `Europe/Berlin` | required |
| `public_url` | The console's address in the browser; needed to sign in to Google and Microsoft | none |
| `admin.password_hash_secret` | The secret holding the console's password hash | required |
| `secrets.provider` | `kubernetes` or `file` | required |
| `secrets.namespace` | The only namespace secrets are read from | the pod's own |
| `secrets.path` | Directory of the file provider | `secrets` |
| `identities` | Your addresses, at least one | required |
| `identities[].address` | An address you are invited at | required |
| `identities[].smtp_secret` | The mail account that sends for it | required |
| `identities[].default_category` | Category for invitations to it that no rule matches | none |
| `legacy_markers` | Names of extended properties by which leftovers of another mirror on Google are ignored | `[cal_mirror_source]` |
| `allow_insecure` | **Development only.** Allows `http://` calendars and turns off encryption for **all** mail | `false` |
| `demo` | Console with made-up data; no polling, no mail | `false` |

A Google address whose invitations Google handles itself does not belong in `identities`.

`RUST_LOG` sets the log level, for example `RUST_LOG=debug`.

## Secrets

Everywhere, a secret is named `namespace/name`. With the provider `kubernetes` that is a Secret; with `file` it is `<path>/<namespace>/<name>.yaml`, a list of text values.

| For | Values |
|---|---|
| Console password | `password_hash`, made by `cal-mirror hash-password` |
| Mail account | `password`; `username` if it is not the address |
| CalDAV | `url`, `username`, `password` |
| Google | `client_id`, `client_secret` |
| Microsoft 365 | `client_id`, `client_secret`, optionally `tenant` |
| Feed | `link` |

After a sign-in cal-mirror adds `refresh_token` to the Google or Microsoft secret, so it needs permission to write there. Changed secrets are noticed within about two minutes.
