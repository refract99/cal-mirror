# Use it

Your calendar app talks to the hub, not to cal-mirror. The console is for setting things up and seeing what happened.

| On the hub | Elsewhere |
|---|---|
| Your own event | A hold titled "BLOCKED" on Google, and on every other calendar with write-back on |
| A booking made on Google | Stays as it is there; the hub shows a copy |
| A copy of a customer's event | A hold on Google and on the other customers' calendars |

Google bookings and customers' events belong to their calendar: move or delete the copy on the hub and it is put back. Categories, reminders and your answer to an invitation are yours and stay. "Customer" is what the console calls any calendar that is copied in.

## Adding another calendar

![A calendar's settings in the console](images/sources.png)

1. **Sources**, Add source. **Start from** is today unless you change it: nothing that ended before that day is copied in, and no hold is written before it. A series is held from its first occurrence on or after the day. Empty means no limit; the first reading then goes back 30 days.
2. For Google and Microsoft, **Sign in**. The provider asks which account to use.
3. The panel shows the account and its calendars. Choose one and **Save**. Until then nothing is read or written.

Things to know:

- A second calendar of an account that is signed in already can use the same secret; no new sign-in is needed. Signing in on one source renews it for all that share the secret.
- Once a source is in use, its calendar and account are fixed. To read another calendar, add another source.
- Holds are written to a customer's calendar only after it was read once.
- A meeting that is on the hub and on a customer's calendar (same UID) is shown once and gets no hold on that calendar. If it leaves the hub, the customer's copy appears. This also works when one calendar has the whole series and the other a single occurrence.

Copies carry full details (without guests and attachments), time and title, or only the time.

## What takes time

Events marked free get no hold. All-day events get one only with **All-day events block time** on **Rules and access** (off by default). Both are decided for each occurrence. Invitations count as free if you mark them free on the hub; an update from the organizer resets that.

On **Rules and access** you also choose whether unanswered invitations block time and how far ahead holds are written.

## Categories

Rules on **Rules and access** give invitations and bookings a category by organizer, invited address and the like; the first match counts. Customers' events get the category of their source. A category you set yourself in your calendar app stays.

## Invitations

![Invitations and replies in the console](images/invitations.png)

Accept, decline or answer "tentative" in your calendar app. cal-mirror sends the organizer one reply from the address that was invited. A declined meeting stays on the hub and frees its time.

- **Invitations to your Google address** appear by themselves. Google sends the answer. Your app offers Accept and Decline only if it knows the Google address as one of yours.
- **Invitations to other addresses** have to be handed to the [API](api.md) by a script or agent.
- **Meetings you organise:** add guests to an event on the hub. They get an invitation, and later updates and cancellations. Turn this off on **Rules and access** if another program does it.
- If you delete an invitation on the hub, no reply is sent. Decline it to tell the organizer.

## Call information and guests' answers

Copies on the hub carry the call information of a meeting: join link, meeting ID, passcode, phone numbers. The link also goes into the location if that is empty. Holds never carry any of it.

| What is copied | Call information |
|---|---|
| Full details | Always |
| Time and title | With **Include call information** on the source (on for new sources) |
| Time only | Never |

- With "Time and title" nothing else from the notes or the location is copied. In texts, links of Zoom, Meet, Teams and Webex are recognised, and numbers only next to such a link.
- If the hub's own event has no call information and the same meeting on a customer's calendar does, it is added to the hub's event. Guests get no mail about it. It follows changes at the customer; if you delete it on the hub, it stays away until the customer's version changes.
- For Google bookings the notes list the guests with their answers. If everyone but you has declined, the title on the hub starts with "DECLINED: "; for customers' events too, except with "Time only". The time stays blocked, and title rules see the title without the prefix. Meeting rooms do not count as guests.

## Title rules

A customer source can have rules on event titles: **Sources**, the source, **Add title rule**. Each is a regular expression and one action.

| Action | Effect |
|---|---|
| Do not block time | On the hub, marked free; no hold on any calendar |
| Block time | Gets a hold, even if all-day or marked free |
| Do not copy | Not on the hub, no hold; an existing copy is removed |
| Set category | This category instead of the source's |

- `^N\s` matches "N dentist" but not "Nora". `^` and `$` are the start and end of the title, capitals count unless the pattern starts with `(?i)`, and a space at the end of a pattern counts.
- All matching rules apply. The first three actions exclude each other, and so do two categories: the higher rule wins.
- The panel lists the upcoming events each rule matches. **Show what the rules match** does the same for rules not saved yet. It reads the customer's calendar and stores nothing; with "Time only" it shows numbers and no titles.
- After Save the calendar is read again at once, so copies made earlier follow. If the source is paused, that happens when it resumes.
- Occurrences of a series are decided one by one; the category follows the title of the series.
- Declined and cancelled events never take time.
