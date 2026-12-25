# Decisions

Cases where more than one behaviour would be reasonable, what cal-mirror does, and why.

| Subject | What it does | Why |
|---|---|---|
| Role of a source | The first CalDAV source is the hub, the first Google source receives the holds, all others are customers. This cannot be changed afterwards; the hub cannot be removed | Swapping roles later would leave copies of copies behind |
| Repeated filings | Recognised by message id plus the attachment's content. Sequence and timestamp decide what is newer | `(uid, sequence, method)` is not unique: replies of two guests, or cancellations of two occurrences, share it |
| Guests on copies | Listed as text in the description. On an invitation Google owns, the organizer and the owner are real entries as well | Real guest lines would make Baïkal and calendar apps treat a copy as a meeting to manage; the owner's own is needed to answer |
| Invitation deleted on the hub by the owner | It stays deleted, its hold goes, and no reply is sent. The same message does not bring it back; a newer revision does | Decline it to tell the organizer |
| Same meeting on both paths | If a filed invitation is already a Google booking it is ignored, and the other way round | One meeting, one event |
| First reading of a source | Meetings already on the hub count as announced: no guest is mailed | Otherwise the first start would invite everyone again |
| A listing that lacks more than half of the known events | Believed only when a second reading agrees | A server fault should not empty the calendars |
| Replies and crashes | If the service dies between the mail server's acceptance and recording it, the reply goes out again with the same Message-ID | SMTP offers nothing stronger |
| Events marked "free" | No hold, decided for each occurrence | You marked them free |
| All-day events | No hold unless "All-day events block time" is on | Most all-day events are birthdays and reminders |
| Free series with several busy occurrences | Held as one event with extra dates. Microsoft 365 cannot store that, so there it is a failed write with a warning | One event has one hold |
| Leftovers of the earlier mirrors on Google | Ignored, recognised by `cal_mirror_source` (`legacy_markers` in the bootstrap file) | They would be read as bookings |
| Customer sign-in | Asks for read access only, unless write-back is on. After turning write-back on, sign in again | Least privilege |
| Microsoft 365 holds | A repeat rule or extra dates that Graph cannot express are reported as a failed write, not approximated | A wrong hold is worse than a visible warning |
| Google-owned invitations: first reading | An answer already given in Google is shown but writes no reply row. One already declined is not copied | It was not answered while cal-mirror was watching |
| Google-owned invitations: declined later | Stays on the hub as declined and holds no time on customer calendars. Declined single dates of a series stay too | So that the owner can still change the answer |
| Google-owned invitations: answers on both sides | An answer given in Google wins over a hub answer not yet delivered. A newer hub answer replaces an undelivered older one | The latest word counts, and the organizer hears it once |
| Google-owned invitations: before writing | The event is read first, and nothing is written if Google already has the answer | No second notification after a crash or a lost response |
| Google-owned invitations: rescheduled | If Google resets the owner's answer, the invitation awaits a reply again | Google's status leads |
| Google-owned invitations: answer to a series | Dates answered one by one keep their own answer | Same as for filed invitations |
| "Reply from the address that was invited" | Has no effect on Google-owned invitations | Google always answers as its own account |
| "Start from" and the hub | The hub has no first day; each other source has one | The hub is the full record. The day of the calendar written to decides about holds |
| "Start from" at midnight | An event still running when the day begins counts as part of it | It takes time on that day |
| Series with more than one repeat rule | Keep their start; the earlier dates are excluded one by one | The rules share one start, which can fit only one of them |
| Choosing a calendar | Google and Microsoft sources do nothing until account and calendar are confirmed. Both are fixed once in use | Holds in the wrong calendar are visible to others |
| Same meeting on several calendars | Order: the hub's own events and invitations, Google bookings, then customers by age. Times are not compared, except to match single occurrences | One meeting, one event |
| Same meeting declined on the hub | The hub's answer counts: no hold, and the customer's copy stays away | The hub is where the owner answers |
| Title rules and a category chosen by the owner | The owner's category stays, whatever the rules or the source's category become | As for every copy: the hub is where the owner labels |
| "Do not copy" | The event stays in the database, hidden. Its title is stored only if the copy level copies titles | Otherwise a meeting that is also on the hub would get a hold beside itself on the customer's calendar |
| "Do not copy" and the same meeting elsewhere | It hides only this source's copy; another calendar with the same meeting shows it | Rules belong to one source |
| "Block time" on an event marked free | The copy on the hub is marked busy as well | Hub and holds should agree |
| Declined events of a customer whose source also copies declined ones | On the hub marked free, no hold | Declined events never block time |
| What a rule matches | Read from the customer's calendar when the panel opens, not stored | Also covers rules not saved yet and titles that may not be stored |
| Everyone has declined | An organizer who is not the owner and not a booking tool counts as coming, also where the calendar does not list them as a guest | Otherwise a meeting that takes place would read "DECLINED" |
| Call information added to the owner's own event | Marked on the event (`X-CALMIRROR-CALL`) and remembered in the database | It can be replaced or removed later without touching the owner's words, also after a crash or in an app that drops the mark |
| Call information in texts | Only with a link of Zoom, Meet, Teams or Webex; a phone number only with a PIN | A number alone may be anybody's |
| Series on two calendars | The call information of the series is added to every occurrence that has none | One link per series is the usual case |
