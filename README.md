# cal-mirror

One calendar you host yourself, kept in step with every other calendar you have to use.

You keep your real calendar on a CalDAV server such as [Baïkal](https://sabre.io/baikal/) (the *hub*) and use any calendar app with it. cal-mirror does the rest:

- **Blocks your time elsewhere.** Every commitment on the hub appears on your Google calendar as "BLOCKED", with no other detail, so booking tools and colleagues see when you are busy and nothing more.
- **Brings bookings home.** What booking tools such as cal.com put on Google appears on the hub with guests, their answers and the call link.
- **Copies in other calendars.** Google, Microsoft 365 and calendar feeds (`.ics` links), each as full details, time and title, or time only. Optionally your busy times go back to them.
- **Answers invitations.** Accept or decline in your calendar app; the reply goes out from the address that was invited.
- **Invites your guests.** Meetings you organise on the hub send invitations, updates and cancellations.

![The overview in the console](docs/images/overview.png)

It is one program with a web console, storing its state in SQLite or Postgres. It has no telemetry and calls no AI service.

## Is it for you?

- It serves **one person**. There are no user accounts.
- You need a **CalDAV server**. It is tested against Baïkal; others may work.
- For Google or Microsoft calendars you create **your own app registration** ([how](docs/providers.md)).
- cal-mirror **does not read your mail**. Invitations that Google already shows on your calendar work by themselves. For others, a script or agent of yours hands the `.ics` attachment to the [API](docs/api.md).
- It polls; changes take up to a minute for the hub and Google, and up to the interval you choose for the others.
- It is young. Until 1.0, read the [changelog](CHANGELOG.md) before upgrading, and keep a [backup](docs/operations.md#backup-and-restore).

## Get started

| | |
|---|---|
| [Install](docs/install.md) | Docker Compose or Kubernetes |
| [Connect calendars](docs/providers.md) | Baïkal, Google, Microsoft 365, feeds |
| [Use it](docs/guide.md) | What blocks time, title rules, categories, invitations |
| [Settings](docs/configuration.md) | The bootstrap file and the secrets |
| [Operate it](docs/operations.md) | Backup, upgrades, monitoring, when something fails |
| [API](docs/api.md) | File invitations, propose events, look up events |
| [How it works](docs/how-it-works.md) | Design, and the [decisions](docs/decisions.md) behind it |

To look at the console with made-up data, without connecting anything:

```sh
mkdir -p /tmp/cm/secrets/dev
printf 'password_hash: "%s"\n' "$(printf 'my password' | cargo run -q -- hash-password)" > /tmp/cm/secrets/dev/admin.yaml
cargo run -- docs/demo.yaml      # http://localhost:8080
```

## The earlier cal-mirror

Versions up to 0.2 were a different program, written in Python, that mirrored several calendars of one Google account. It is archived under a new name. This is a new program with the same purpose, and there is no automatic upgrade: stop the old one, set this one up, then delete the old one's "BLOCKED" events with its own clean-up. cal-mirror ignores them in the meantime.

## Contributing and contact

Bug reports and ideas: [issues](https://github.com/refract99/cal-mirror/issues). Code: [CONTRIBUTING.md](CONTRIBUTING.md). Security problems: [SECURITY.md](SECURITY.md), not a public issue.

<!-- Contact details to be added here. -->

## License

[MIT](LICENSE). The fonts and htmx in `static/` have their own licenses, listed in [static/LICENSES.txt](static/LICENSES.txt).
