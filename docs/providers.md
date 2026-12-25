# Connect calendars

## Baïkal, or another CalDAV server

The hub is one calendar on this server. The secret needs its full address, for Baïkal `https://HOST/dav.php/calendars/USER/CALENDAR/`, and the user's name and password. The address must be https.

cal-mirror sends the mail to guests and organizers, so nothing else may:

- **The server must not send invitation mail.** In Baïkal's settings, leave "Email invite sender address" empty.
- **Leave the server's scheduling on** (Baïkal's default). Some apps, for example Thunderbird, mail a reply themselves when the server does not offer scheduling, and others then hide the Accept button.
- **The server should know all your addresses**, so that apps recognise you among the guests. Baïkal's own settings page allows one address per user.

Check it once: answer a test invitation and make sure exactly one reply arrives.

## Google

You register your own app; it takes about ten minutes and is free.

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project and enable the **Google Calendar API**.
2. Set up the OAuth consent screen, for external users unless your organisation is on Google Workspace.
3. **Set its publishing status to "In production".** While it is "Testing", each sign-in ends after 7 days. You do not need Google's verification for your own use; the warning shown at sign-in can be passed under "Advanced".
4. Create an OAuth client of type **Web application** with the redirect address `<public_url>/oauth/callback`, for example `http://localhost:8080/oauth/callback`.
5. Put `client_id` and `client_secret` in a secret, add the source in the console, and press **Sign in**.

cal-mirror asks for `calendar` where it writes and `calendar.readonly` where it does not. If you turn on write-back later, sign in again.

At the default interval it makes about 2,000 requests a day, far below Google's limits.

## Microsoft 365

1. In the [Entra admin center](https://entra.microsoft.com/), register an application with a **Web** redirect address `<public_url>/oauth/callback`.
2. Add the delegated Microsoft Graph permission `Calendars.Read`, or `Calendars.ReadWrite` if your busy times are to be written there.
3. Create a client secret and note when it expires.
4. Put `client_id`, `client_secret` and, for an app limited to one organisation, `tenant` in a secret. Add the source and press **Sign in**.

Some organisations allow such apps only with an administrator's consent.

## Calendar feeds

Any `https://` link to an `.ics` file, stored as `link` in a secret because such links are often private. Feeds are read only.

## Several calendars of one account

Sources of the same account can share a secret; one sign-in then serves all of them.
