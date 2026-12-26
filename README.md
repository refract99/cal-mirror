# cal-mirror

One calendar you host yourself, kept in step with every other calendar you have to use.

![The overview in the console](docs/images/overview.png)

## Why we built this

**The problem: your time is in many calendars, and nothing sees all of it.**

cal-mirror began with one person's working week: several calendars for different parts of life, more in customers' Google and Microsoft accounts, and invitations arriving at several mail addresses. Each piece worked. Together they did not:

- **Apps that see only one calendar.** Many tools connect to a single calendar, often just the default one. We ran into this with Boardy, Zoom and Fireflies ([one calendar per account](https://guide.fireflies.ai/articles/9554534786-how-fireflies-joins-and-records-your-meetings-faqs)). Whatever is on your other calendars does not exist for them: assistants offer times you do not have, and notetakers miss meetings.
- **Privacy or availability, but not both.** Putting everything on the calendar those tools read stops double bookings, but shows them your private life and one customer's meetings to the next.
- **Unreliable invitations.** Which calendar an invitation lands on, and which address the reply comes from, depends on the mail app you happened to open it in.
- **Customer calendars stay where they are.** Their accounts belong to them, so you check each one separately and compare by hand.
- **Your data is tied to one provider's rules.** From February 1, 2027, Google [requires outside AI agents](https://workspaceupdates.googleblog.com/2026/11/mcp-servers-cli-standardized-usage-tiers-now-available.html) to reach Workspace data, calendars included, through Google's own MCP servers or command-line tool. If your only complete calendar is there, Google decides which of your agents can work with it, and how. We wanted the full record on a server of our own, open to the tools we choose, with Google as one connection among several.

**The idea:** keep one complete calendar on your own server, and let a small service do the rest. It tells the other calendars only that you are busy, brings back what is booked there, and handles invitations in one place. You use the calendar apps you already like. Your own scripts and agents work with your calendar through [an API](docs/api.md) that you control. (cal-mirror itself still connects to Google through its Calendar API, under Google's terms.)

## Features

**Your time**
- **Holds.** Commitments on your own calendar appear on Google as "BLOCKED": the time and nothing else. Holds that someone edits or deletes are put back.
- **Bookings come home.** What booking tools such as cal.com put on Google is copied to your calendar with its guests, their answers and the call link.
- **Other calendars copied in.** Google, Microsoft 365 and `.ics` feeds, each as full details, time and title, or time only. Your busy times can go back to Google and Microsoft calendars, if you turn that on.

**Meetings**
- **Answer in any calendar app.** The reply goes out from the address that was invited.
- **Invite guests.** Meetings you organise on your calendar send invitations, updates and cancellations.
- **Call information.** Join link, phone numbers, meeting ID and passcode travel with the copy.

**Control**
- **Categories and title rules.** Label events by where they come from; block, free or leave out events by their title.
- **Web console.** The state of every calendar, a history of what was done, and all settings.
- **API for scripts and agents**, with a token and permissions for each: file an invitation, propose an event, look up events.
- **Repairs itself.** A nightly comparison corrects differences, and mail alerts tell you when a calendar cannot be read.
- **Yours.** One program, storing its state in SQLite or Postgres. No telemetry, and no AI service is called.

### Is it for you?

- It serves **one person**. There are no user accounts.
- You need a **CalDAV server** for your own calendar. It is tested against [Baïkal](https://sabre.io/baikal/); others may work.
- For Google or Microsoft calendars you create **your own app registration**.
- It **does not read your mail**. Invitations that Google already shows on your calendar work by themselves. For others, a script or agent of yours hands the `.ics` attachment to the [API](docs/api.md).
- It fixes **double bookings, not notetakers.** A hold has no call link, so a notetaker that reads Google still joins only the meetings booked there. Invite it to the others yourself.
- It **keeps a copy of your events**, on your server only. The database holds the events it works with, your own in full, and a history: 90 days of activity, a year of replies. It is not encrypted by cal-mirror, so protect the disk and the backups. The project's authors receive nothing.
- **Copying can spill information.** Whatever is copied to your calendar can be read by everyone and everything with access to it: your devices, people you share it with, backups, and agents with a token. Titles alone can give away a customer or a project, and call information includes passcodes. Choose "Time only" where that matters, and check that the calendar's owner allows copies. Writing your busy times back shows the other side when you are busy.
- It polls. By default your own calendar is read every 20 seconds, Google every 45 seconds, and other calendars every 10 minutes.
- It is young. Until 1.0, read the [changelog](CHANGELOG.md) before upgrading, and keep a [backup](docs/operations.md#backup-and-restore).

## How to use

Three words you will meet: the **hub** is your own calendar on the CalDAV server, a **hold** is a "BLOCKED" entry on another calendar, and a **source** is any calendar cal-mirror is connected to.

### 1. What you need

- A machine with Docker Compose that is always on. For a cluster, see [Kubernetes](docs/install.md#kubernetes).
- A calendar on a CalDAV server, reachable over `https`. **Turn off the server's own invitation mail**, or guests get everything twice: [how, for Baïkal](docs/providers.md#baïkal-or-another-caldav-server).
- A mail account (SMTP) for each address you are invited at.
- For Google or Microsoft: an app registration, about ten minutes. Follow [Google](docs/providers.md#google) or [Microsoft 365](docs/providers.md#microsoft-365), with the redirect address `http://localhost:8080/oauth/callback`.

### 2. Install

```sh
git clone https://github.com/refract99/cal-mirror && cd cal-mirror/compose
mkdir -p data secrets/cal-mirror && chmod 700 data secrets
export CM_UID=$(id -u) CM_GID=$(id -g)      # rootless Podman: CM_UID=0 CM_GID=0
```

Edit `cal-mirror.yaml`. These are the settings to look at; the [full list](docs/configuration.md) has the others:

| Setting | Set it to |
|---|---|
| `timezone` | Yours, for example `Europe/Berlin` |
| `public_url` | The console's address in your browser. Leave `http://localhost:8080` to try it on your own machine |
| `identities` | Each address you are invited at, with the secret of the mail account that sends for it. The first one also sends the alerts |

### 3. Add your passwords

Choose a password for the console. This asks for it without showing it, and stores only a hash:

```sh
read -rs PW; HASH=$(printf %s "$PW" | docker compose run --rm -T cal-mirror hash-password | tail -n 1); unset PW
printf "password_hash: '%s'\n" "$HASH" > secrets/cal-mirror/admin.yaml
```

Then write one small file per account into `secrets/cal-mirror/`. A file `hub.yaml` there is called `cal-mirror/hub` in the settings.

| File, for example | Contents |
|---|---|
| `smtp.yaml` | `username`, `password` of the mail account |
| `hub.yaml` | `url`, `username`, `password` of your calendar. For Baïkal the `url` is `https://HOST/dav.php/calendars/USER/CALENDAR/` |
| `google.yaml` | `client_id`, `client_secret` of your app |
| `microsoft.yaml` | `client_id`, `client_secret`, and `tenant` if the app is limited to one organisation |
| `feed.yaml` | `link`, the address of the `.ics` file |

```yaml
# secrets/cal-mirror/hub.yaml
url: https://dav.example.com/dav.php/calendars/you/default/
username: you
password: "..."
```

### 4. Start it

```sh
chmod 600 secrets/cal-mirror/*.yaml
docker compose up -d
```

Open `http://localhost:8080` and sign in with the console password. To reach it from other machines, put a reverse proxy with https in front and set `public_url` to that address; browsers refuse the sign-in over plain `http` anywhere but on `localhost`.

### 5. Connect your calendars

The order matters: the first CalDAV source becomes the hub, and the first Google source becomes the one that receives the holds. This cannot be changed later.

1. **Your own calendar.** **Sources → Add source → CalDAV**, credentials `cal-mirror/hub`, **Save**, then **Test connection**.
2. **Mail.** On **Rules and access**, fill in **Send through**, check **Notify**, and **Save changes**.
3. **Google.** **Add source → Google Calendar**, credentials `cal-mirror/google`, **Save**, then **Sign in**. Choose the calendar your booking tools read and **Save** again. Nothing is read or written before that.
4. **Other calendars**, added the same way. For each one, choose what to copy.

![The settings of a calendar in the console](docs/images/sources.png)

### 6. Choose your settings

For all calendars, on **Rules and access**:

| Setting | What it does | Default |
|---|---|---|
| Hold title | The title others see | `BLOCKED` |
| Mirror ahead | How far ahead holds are written | All future events |
| Unanswered invitations block time | Hold the time before you have answered | On |
| All-day events block time | Most are birthdays and reminders | Off |
| Send through | Your mail server: `host:465`, or `host:587` for STARTTLS | Empty: **fill in** |
| Send invitations for meetings I organise | Turn off if another program does it | On |
| Notify | Where alerts are mailed | Your first address |
| Category rules | Label invitations and bookings by organizer, invited address and the like | A few for booking tools; the rest is "Unsorted" |

For each additional calendar, on **Sources**:

| Setting | What it does | Default |
|---|---|---|
| Start from | Ignores everything before this day | Today |
| Poll every | How often it is read | 10 minutes |
| Copy to the hub | Full details, time and title, or time only | Time and title |
| Include call information | Adds the join link and phone numbers to "Time and title" | On |
| Skip events I declined there | | On |
| Write my busy times back to this calendar | Off means cal-mirror never writes to it | Off |
| Title rules | Block, free, leave out or label events by title | None |

### 7. Every day

Use your calendar app with the hub as usual. Add events there, and answer invitations there. You need the console only to change something or to see what happened.

### More

| | |
|---|---|
| [Install](docs/install.md) | Docker Compose and Kubernetes |
| [Connect calendars](docs/providers.md) | Baïkal, Google, Microsoft 365, feeds |
| [Use it](docs/guide.md) | What blocks time, title rules, categories, invitations |
| [Settings](docs/configuration.md) | The bootstrap file and the secrets |
| [Operate it](docs/operations.md) | Backup, upgrades, monitoring, when something fails |
| [API](docs/api.md) | File invitations, propose events, look up events |
| [How it works](docs/how-it-works.md) | Design, and the [decisions](docs/decisions.md) behind it |

To look at the console with made-up data, without connecting anything (needs Rust):

```sh
mkdir -p /tmp/cm/secrets/dev
printf 'password_hash: "%s"\n' "$(printf 'my password' | cargo run -q -- hash-password)" > /tmp/cm/secrets/dev/admin.yaml
cargo run -- docs/demo.yaml      # http://localhost:8080
```

## Contributing and contact

Bug reports and ideas: [issues](https://github.com/refract99/cal-mirror/issues). Code: [CONTRIBUTING.md](CONTRIBUTING.md). Security problems: [SECURITY.md](SECURITY.md), not a public issue.

Maintainer: [refract99](https://github.com/refract99).

## License

[MIT](LICENSE). The fonts and htmx in `static/` have their own licenses, listed in [static/LICENSES.txt](static/LICENSES.txt).
