# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/). Versions follow [Semantic Versioning](https://semver.org/): until 1.0, a new minor version (0.x) may change behaviour or settings, and says so here.

## [Unreleased]

## [0.3.2]

- Fixed: upgrading an installation with events to 0.3.1 stopped at the start with "disk I/O error" (code 6410) where the container has no writable `/tmp`, as in the examples here. Nothing was lost; 0.3.2 completes the upgrade.

## [0.3.1]

- Fixed: events between January and the spring clock change could appear hours off in calendar apps (a 2:30 PM meeting in Chicago at 8:30 AM), because the time zone definition written with them began too late. Copies and invitations already on the hub are corrected at the first start.

## [0.3.0]

First public release.

- One CalDAV calendar as the hub, holds on Google, and bookings copied back with guests' answers and call information.
- Customer calendars from Google, Microsoft 365 and feeds at three levels of detail, with title rules, a first day, and optional holds.
- Invitations answered from any calendar app, both those filed through the API and those Google owns.
- Invitations, updates and cancellations for meetings organised on the hub.
- Web console, agent API, alerts by mail, Prometheus metrics, and a nightly comparison that repairs differences.

[Unreleased]: https://github.com/refract99/cal-mirror/compare/v0.3.2...HEAD
[0.3.2]: https://github.com/refract99/cal-mirror/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/refract99/cal-mirror/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/refract99/cal-mirror/releases/tag/v0.3.0
