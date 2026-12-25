# API

For scripts and agents, under `<public_url>/api/v1`. Make a token on **Rules and access → New token**; it is shown once. Send it as `Authorization: Bearer <token>`. Each token has only the permissions you tick and may make 60 calls a minute.

| Call | Permission |
|---|---|
| `POST /invitations` | File invitations |
| `POST /proposals` | Propose events |
| `GET /events` | Look up events |
| `PATCH /events/{id}/category` | Set category |
| `GET /health` | any token |

Times are ISO 8601. Without an offset they are in the configured time zone.

## File an invitation

Hand over the `text/calendar` part of a mail, unchanged. Requests, cancellations and guests' replies all go here.

```sh
curl -s "$URL/api/v1/invitations" -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' -d @- <<EOF
{ "ics": "$(base64 -w0 invite.ics)", "invited_address": "you@example.com", "message_id": "<abc@mail.example>" }
EOF
```

| Field | |
|---|---|
| `ics` | The attachment, base64 |
| `invited_address` | Which of your identities it was sent to |
| `message_id` | The mail's Message-ID. Sending the same mail twice is harmless and returns the first result |
| `suggested_category` | Optional; used if no rule matches |

```json
{ "result": "created", "event_id": "...", "category": "Work" }
```

`result` is `created`, `updated`, `cancelled`, `reply_recorded`, or `ignored` if there was nothing new in it.

## Propose an event

Someone suggests a time in a mail without sending an invitation. The proposal waits in the console until you add or dismiss it.

```json
{ "title": "Coffee", "start": "2027-01-14T10:00", "end": "2027-01-14T10:30",
  "identity": "you@example.com", "quote": "Can we meet Thursday at 10?", "source_message_id": "<abc@mail.example>" }
```

Returns 201 and `{ "proposal_id": "..." }`.

## Look up events

`GET /events?from=2027-01-14&to=2027-01-15`, optionally with `q` (part of the title) and `category`. Repeating events are listed as single occurrences, 2,000 at most.

```json
[{ "id": "...", "summary": "Dentist", "start": "2027-01-14T10:00:00-05:00", "end": "2027-01-14T11:00:00-05:00",
   "category": "Personal", "origin": "hub", "owner_status": "" }]
```

## Set a category

`PATCH /events/{id}/category` with `{ "category": "Personal" }`. Returns the event.

## Errors

`{ "code": "...", "message": "..." }`

| Status | `code` |
|---|---|
| 400 | `bad_request`, `bad_attachment` |
| 401 | `unauthorized` |
| 403 | `forbidden`: the token lacks the permission |
| 404, 405 | `not_found`, `method_not_allowed` |
| 422 | `unknown_identity`: the address is not one of your identities |
| 429 | `rate_limited`: wait as long as `Retry-After` says |
| 500 | `internal`: try again later |
