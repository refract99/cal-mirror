# How it works

```mermaid
flowchart LR
  app[Your calendar apps] <--> hub[(Hub<br>CalDAV)]
  hub <--> cm[cal-mirror]
  cm -- "BLOCKED holds" --> g[Google calendar]
  g -- "bookings, invitations" --> cm
  c["Customers' calendars<br>Google, Microsoft 365, feeds"] -- "copies" --> cm
  cm -. "optional holds" .-> c
  agent[Your script or agent] -- "invitations from mail" --> cm
  cm -- "replies, invitations" --> smtp[Mail server]
```

**Every event has one owner:** the hub, Google, a customer's calendar, or the organizer of an invitation. cal-mirror stores the owner's version, computes from it what every counterpart should look like, and writes only the difference. Running it again without a change writes nothing.

- **Polling.** It asks each calendar what changed since the last time. No provider has to reach your server.
- **Recognising its own work.** Each copy and hold carries a marker, so nothing becomes a copy of a copy, and a lost database can be rebuilt.
- **Crashes.** The new state is stored in one transaction, and unfinished work is repeated at the next start.
- **Nightly comparison.** Once a night everything is read in full and differences are repaired. It normally finds none.
- **Privacy.** A hold is built from the times only. Customers' events are cut down to the chosen level before they are stored. Logs contain no titles.

[Decisions](decisions.md) lists how the less obvious cases are handled.

## Code

| Path | What it does |
|---|---|
| `src/engine.rs` | The reconciler: takes in changes, computes what every counterpart should be, writes the difference |
| `src/filing.rs`, `src/itip.rs` | Invitations, cancellations, answers, proposals; the iTIP rules behind them |
| `src/rules.rs`, `src/titles.rs` | Category rules; title rules of a customer source |
| `src/call.rs`, `src/guests.rs` | Call information of a meeting; the answers of guests |
| `src/ics.rs`, `src/tz.rs` | iCalendar documents, recurrence, time zones, and the fingerprints used to compare events |
| `src/adapters/` | CalDAV, Google, Microsoft 365, feed links, and OAuth |
| `src/jobs.rs`, `src/mail.rs` | Polls, retries, nightly comparison, alerts, clean-up; the outbox |
| `src/web/`, `templates/`, `static/` | Console and agent API |
| `migrations/` | The schema, shared by SQLite and Postgres |

One lock is held while an event is reconciled, so there must be exactly one running instance.
