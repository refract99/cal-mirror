# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/). Versions follow [Semantic Versioning](https://semver.org/): until 1.0, a new minor version (0.x) may change behaviour or settings, and says so here.

## [Unreleased]

## [0.3.0]

First public release of the new cal-mirror, written in Rust. It replaces the Python program published as 0.1 and 0.2; see the README.

- One CalDAV calendar as the hub, holds on Google, and bookings copied back with guests' answers and call information.
- Customer calendars from Google, Microsoft 365 and feeds at three levels of detail, with title rules, a first day, and optional holds.
- Invitations answered from any calendar app, both those filed through the API and those Google owns.
- Invitations, updates and cancellations for meetings organised on the hub.
- Web console, agent API, alerts by mail, Prometheus metrics, and a nightly comparison that repairs differences.

[Unreleased]: https://github.com/refract99/cal-mirror/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/refract99/cal-mirror/releases/tag/v0.3.0
