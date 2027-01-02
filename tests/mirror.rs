//! Hub and outside-tools calendar: holds, bookings, restart and comparison.
mod common;
use cal_mirror::db::now;
use cal_mirror::ics::Cal;
use common::*;
use serde_json::json;

fn day(n: i64) -> String {
    (chrono::Utc::now().date_naive() + chrono::Duration::days(n)).format("%Y-%m-%d").to_string()
}
fn compact(n: i64) -> String {
    day(n).replace('-', "")
}

#[tokio::test]
async fn a_hold_follows_its_event_and_tells_nothing() {
    let e = Env::pair().await;
    e.hub_put("a.ics", &ics("a", "Secret dentist", 3, 10, "LOCATION:Main St\nDESCRIPTION:root canal\nATTENDEE:mailto:g@x.example\n"));
    e.poll().await;
    let h = e.holds();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0]["summary"], "BLOCKED");
    assert_eq!(h[0]["transparency"], "opaque");
    assert_eq!(h[0]["reminders"]["useDefault"], false);
    for word in ["Secret", "dentist", "Main St", "root", "g@x"] {
        assert!(!h[0].to_string().contains(word), "{word} leaked");
    }
    for k in ["description", "location", "attendees", "conferenceData"] {
        assert!(h[0][k].is_null());
    }
    // Moving moves, and nothing else happens afterwards.
    e.hub_put("a.ics", &ics("a", "Secret dentist", 4, 12, "CATEGORIES:X\n"));
    e.poll().await;
    assert_eq!(e.holds().len(), 1);
    assert!(e.holds()[0]["start"]["dateTime"].as_str().unwrap().starts_with(&format!("{}T12", day(4))));
    let w = e.writes();
    e.poll().await;
    e.poll().await;
    assert_eq!(e.writes(), w, "a settled system writes nothing");
    // Only the title changed: the hold is not touched.
    e.hub_put("a.ics", &ics("a", "Another title", 4, 12, "CATEGORIES:X\n"));
    e.poll().await;
    assert_eq!(e.writes(), w);
    e.hub_delete("Another title");
    e.poll().await;
    assert!(e.holds().is_empty());
    assert_eq!(e.compare().await, 0);
}

#[tokio::test]
async fn a_quiet_poll_is_one_request() {
    let e = Env::pair().await;
    e.hub_put("a.ics", &ics("a", "A", 3, 10, ""));
    e.poll().await;
    e.poll().await;
    for s in ["hub", "google"] {
        let n = e.w.lock().unwrap().log.len();
        assert_eq!(e.poll_one(s).await.unwrap(), 0);
        assert_eq!(e.w.lock().unwrap().log.len(), n + 1, "{s}");
    }
}

#[tokio::test]
async fn series_keep_rule_exclusions_and_moves() {
    let e = Env::pair().await;
    let (d, z) = (compact(7), compact(14));
    let s = ics("s", "Standup", 0, 9, &format!("RRULE:FREQ=WEEKLY;COUNT=5\nEXDATE;TZID=America/New_York:{z}T090000\n"))
        .replace("END:VCALENDAR", &format!("BEGIN:VEVENT\r\nUID:s\r\nDTSTAMP:20260101T000000Z\r\nSUMMARY:Standup late\r\nRECURRENCE-ID;TZID=America/New_York:{d}T090000\r\nDTSTART;TZID=America/New_York:{d}T150000\r\nDTEND;TZID=America/New_York:{d}T160000\r\nEND:VEVENT\r\nEND:VCALENDAR"));
    e.hub_put("s.ics", &s);
    e.poll().await;
    let want: Vec<(i64, i64)> = {
        let mut v: Vec<_> = e.hub_find("Standup").unwrap().1.occurrences(None, None, 50).0.iter().map(|o| (o.start.timestamp(), o.end.timestamp())).collect();
        v.sort();
        v
    };
    assert_eq!(want.len(), 4);
    assert_eq!(e.w.lock().unwrap().google.busy(true), want);
    assert_eq!(e.holds()[0]["start"]["timeZone"], "America/New_York");
    let w = e.writes();
    e.poll().await;
    assert_eq!(e.writes(), w);
    assert_eq!(e.compare().await, 0);
    // The moved occurrence goes back to its place.
    e.hub_put("s.ics", &ics("s", "Standup", 0, 9, &format!("RRULE:FREQ=WEEKLY;COUNT=5\nEXDATE;TZID=America/New_York:{z}T090000\n")));
    e.poll().await;
    let want: Vec<i64> = e.hub_find("Standup").unwrap().1.occurrences(None, None, 50).0.iter().map(|o| o.start.timestamp()).collect();
    assert_eq!(e.w.lock().unwrap().google.busy(true).iter().map(|x| x.0).collect::<Vec<_>>(), want);
    assert_eq!(e.compare().await, 0);
}

#[tokio::test]
async fn all_day_and_until_rules_reach_google() {
    let e = Env::pair().await;
    e.e.db.set("all_day_block", "1").await.unwrap();
    e.hub_put("d.ics", &format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nBEGIN:VEVENT\r\nUID:d\r\nDTSTAMP:20260101T000000Z\r\nSUMMARY:Trip\r\nDTSTART;VALUE=DATE:{}\r\nDTEND;VALUE=DATE:{}\r\nRRULE:FREQ=DAILY;INTERVAL=7;UNTIL={}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n", compact(5), compact(8), compact(20)));
    e.hub_put("u.ics", &ics("u", "Run", 2, 7, &format!("RRULE:FREQ=DAILY;UNTIL={}\n", compact(6))));
    e.poll().await;
    let h = e.holds();
    assert_eq!(h.len(), 2);
    let trip = h.iter().find(|x| x["start"]["date"].is_string()).unwrap();
    assert_eq!((trip["start"]["date"].as_str().unwrap(), trip["end"]["date"].as_str().unwrap()), (day(5).as_str(), day(8).as_str()));
    assert_eq!(e.w.lock().unwrap().google.busy(true).len(), 3 + 5);
    assert_eq!(e.compare().await, 0);
}

#[tokio::test]
async fn holds_edited_or_deleted_on_google_come_back() {
    let e = Env::pair().await;
    e.hub_put("a.ics", &ics("a", "A", 3, 10, ""));
    e.hub_put("b.ics", &ics("b", "B", 4, 10, "RRULE:FREQ=WEEKLY;COUNT=4\n"));
    e.poll().await;
    let before = e.w.lock().unwrap().google.busy(true);
    let ids: Vec<String> = e.holds().iter().map(|h| h["id"].as_str().unwrap().into()).collect();
    {
        let g = &mut e.w.lock().unwrap().google;
        g.cancel(&ids[0]);
        let mut v = g.items[&ids[1]].1.clone();
        v["summary"] = "Mine".into();
        v["end"] = v["start"].clone();
        g.save(&ids[1], v);
    }
    e.poll().await;
    assert_eq!(e.w.lock().unwrap().google.busy(true), before);
    assert_eq!(e.activity().await.iter().filter(|a| a.starts_with("Hold restored")).count(), 2);
    // With the setting off, a deleted hold stays away.
    e.e.db.set("put_back_holds", "0").await.unwrap();
    let id = e.holds()[0]["id"].as_str().unwrap().to_string();
    e.w.lock().unwrap().google.cancel(&id);
    e.poll().await;
    assert_eq!(e.holds().len(), 1);
}

#[tokio::test]
async fn a_new_title_or_window_reaches_existing_holds() {
    let e = Env::pair().await;
    e.hub_put("a.ics", &ics("a", "A", 3, 10, ""));
    e.hub_put("b.ics", &ics("b", "B", 300, 10, ""));
    e.poll().await;
    e.e.db.set("hold_title", "BUSY").await.unwrap();
    e.e.db.mark_all_dirty().await.unwrap();
    e.settle().await;
    assert!(e.holds().iter().all(|h| h["summary"] == "BUSY"));
    e.e.db.set("mirror_months", "3").await.unwrap();
    e.e.db.mark_all_dirty().await.unwrap();
    e.settle().await;
    assert_eq!(e.holds().len(), 1);
    assert_eq!(e.compare().await, 0);
}

#[tokio::test]
async fn bookings_are_copied_updated_and_defended() {
    let e = Env::pair().await;
    e.w.lock().unwrap().google.book("booking1", "Boardy intro", &format!("{}T15:00", day(5)), json!({ "organizer": { "email": "boardy@boardy.ai" }, "description": "Hello", "location": "Zoom", "attendees": [{ "email": "x@y.example", "displayName": "Xa" }], "hangoutLink": "https://meet.example/abc" }));
    e.w.lock().unwrap().google.book("booking2", "30 min chat", &format!("{}T18:00", day(6)), json!({ "iCalUID": "abc123@Cal.com" }));
    e.poll().await;
    let (_, c) = e.hub_find("Boardy intro").unwrap();
    assert_eq!(c.category(), "Boardy");
    let m = c.main().unwrap();
    assert_eq!(m.text("LOCATION"), "Zoom");
    for part in ["Hello", "https://meet.example/abc", "Xa <x@y.example>"] {
        assert!(m.text("DESCRIPTION").contains(part));
    }
    assert!(m.prop("ATTENDEE").is_none());
    assert_eq!(m.text("X-CALMIRROR-ORIGIN"), "google");
    assert_eq!(e.hub_find("30 min chat").unwrap().1.category(), "Bookings");
    assert!(e.holds().is_empty(), "bookings are on Google already");

    // Moved, renamed or deleted on the hub: put back. Category and reminders: kept.
    e.hub_edit("Boardy intro", |c| {
        let s = c.main().unwrap().start().unwrap().plus(chrono::Duration::hours(2));
        c.master_mut().unwrap().set_when("DTSTART", &s);
        c.set_category("Networking");
        let mut a = cal_mirror::ics::Comp::new("VALARM");
        a.set("ACTION", "DISPLAY");
        a.set("TRIGGER", "-PT5M");
        c.master_mut().unwrap().comps.push(a);
    });
    e.hub_delete("30 min chat");
    e.poll().await;
    let (_, d) = e.hub_find("Boardy intro").unwrap();
    assert_eq!(d.time_fp(), c.time_fp());
    assert_eq!(d.category(), "Networking");
    assert_eq!(d.main().unwrap().comps.len(), 1, "the reminder stays");
    assert!(e.hub_find("30 min chat").is_some(), "{:?}", e.activity().await);
    assert_eq!(e.activity().await.iter().filter(|a| a.starts_with("Edit reverted")).count(), 2);

    // Changed and cancelled on Google.
    e.w.lock().unwrap().google.book("booking1", "Boardy intro (moved)", &format!("{}T16:00", day(5)), json!({ "organizer": { "email": "boardy@boardy.ai" } }));
    e.w.lock().unwrap().google.cancel("booking2");
    e.poll().await;
    let (_, m) = e.hub_find("Boardy intro (moved)").unwrap();
    assert_eq!(m.category(), "Networking", "the owner's category survives an update");
    assert_eq!(e.hub_docs().len(), 1);
    assert_eq!(e.compare().await, 0);
}

#[tokio::test]
async fn hub_events_without_a_category_get_one_and_others_keep_theirs() {
    let e = Env::pair().await;
    e.hub_put("a.ics", &ics("a", "A", 3, 10, "X-CUSTOM;FOO=bar:keep me\n"));
    e.hub_put("b.ics", &ics("b", "B", 3, 12, "CATEGORIES:Family\\, close\n"));
    e.poll().await;
    let a = e.hub_find("A").unwrap().1;
    assert_eq!(a.category(), "Unsorted");
    assert_eq!(a.main().unwrap().text("X-CUSTOM"), "keep me");
    assert_eq!(e.hub_find("B").unwrap().1.category(), "Family, close");
    let id = e.events().await.iter().find(|x| x.summary == "A").unwrap().id.clone();
    assert!(e.e.set_category(&id, "Work").await.unwrap());
    assert_eq!(e.hub_find("A").unwrap().1.category(), "Work");
    e.poll().await;
    assert_eq!(e.hub_find("A").unwrap().1.category(), "Work");
    assert_eq!(e.compare().await, 0);
}

#[tokio::test]
async fn an_outage_delays_and_loses_nothing() {
    let e = Env::pair().await;
    e.w.lock().unwrap().down.insert("/google/");
    e.hub_put("a.ics", &ics("a", "A", 3, 10, ""));
    e.hub_put("b.ics", &ics("b", "B", 4, 10, ""));
    e.poll_one("hub").await.unwrap();
    for _ in 0..5 {
        assert!(e.poll_one("google").await.is_err());
    }
    e.e.check_alerts().await.unwrap();
    assert_eq!(e.e.db.state("google").await.unwrap().status, "failing");
    e.e.send_due().await.unwrap();
    assert_eq!(e.smtp.count(), 1, "one mail for one alert");
    e.e.check_alerts().await.unwrap();
    e.w.lock().unwrap().down.clear();
    e.poll().await;
    assert_eq!(e.holds().len(), 2);
    assert_eq!(e.e.db.state("google").await.unwrap().status, "healthy");
    e.e.check_alerts().await.unwrap();
    e.e.send_due().await.unwrap();
    assert!(e.e.db.open_alerts().await.unwrap().is_empty());
    assert_eq!(e.smtp.count(), 1);
}

#[tokio::test]
async fn a_rate_limit_is_waited_out() {
    let e = Env::pair().await;
    e.w.lock().unwrap().limit.insert("/google/", 77);
    e.hub_put("a.ics", &ics("a", "A", 3, 10, ""));
    e.poll_one("hub").await.unwrap();
    let n = e.w.lock().unwrap().log.iter().filter(|l| l.contains("/google/")).count();
    e.e.retry_dirty().await.unwrap();
    sqlx::query("UPDATE events SET retry_at = 0").execute(&e.e.db.pool).await.unwrap();
    e.e.retry_dirty().await.unwrap();
    assert_eq!(e.w.lock().unwrap().log.iter().filter(|l| l.contains("/google/")).count(), n, "no request before the delay has passed");
    let left = e.e.mem.lock().unwrap().not_before["google"] - std::time::Instant::now();
    assert!(left.as_secs() > 70 && left.as_secs() <= 77);
    e.w.lock().unwrap().limit.clear();
    e.poll().await;
    assert_eq!(e.holds().len(), 1);
}

#[tokio::test]
async fn expired_markers_lead_to_a_full_reading() {
    let e = Env::pair().await;
    e.hub_put("a.ics", &ics("a", "A", 3, 10, ""));
    e.hub_put("b.ics", &ics("b", "B", 4, 10, ""));
    e.w.lock().unwrap().google.book("booking1", "K", &format!("{}T15:00", day(5)), json!({}));
    e.poll().await;
    e.hub_delete("B");
    {
        let mut w = e.w.lock().unwrap();
        w.dav.expire_tokens = true;
        w.google.expire_tokens = true;
        w.google.page = 1;
        w.google.items.remove("booking1");
    }
    e.poll().await;
    assert_eq!(e.holds().len(), 1);
    assert_eq!(e.hub_docs().len(), 1, "B is gone, and so is the copy of the booking");
}

#[tokio::test]
async fn a_server_without_sync_reports_works_too() {
    let e = Env::new().await;
    e.w.lock().unwrap().dav.no_sync = true;
    e.hub().await;
    e.google().await;
    e.hub_put("a.ics", &ics("a", "A", 3, 10, ""));
    e.poll().await;
    e.poll().await;
    let n = e.w.lock().unwrap().log.len();
    e.poll_one("hub").await.unwrap();
    assert_eq!(e.w.lock().unwrap().log.len(), n + 1);
    e.hub_put("a.ics", &ics("a", "A", 5, 10, ""));
    e.hub_put("b.ics", &ics("b", "B", 4, 10, ""));
    e.poll().await;
    assert_eq!(e.holds().len(), 2);
    e.hub_delete("A");
    e.poll().await;
    assert_eq!(e.holds().len(), 1);
}

#[tokio::test]
async fn a_suddenly_empty_listing_is_not_believed_at_once() {
    let e = Env::pair().await;
    for i in 0..20 {
        e.hub_put(&format!("{i}.ics"), &ics(&format!("u{i}"), "A", 3 + i, 10, ""));
    }
    e.poll().await;
    assert_eq!(e.holds().len(), 20);
    {
        let mut w = e.w.lock().unwrap();
        w.dav.items.clear();
        w.dav.changed.clear();
        w.dav.expire_tokens = true;
    }
    assert!(e.poll_one("hub").await.is_err());
    e.settle().await;
    assert_eq!(e.holds().len(), 20);
    e.w.lock().unwrap().dav.expire_tokens = true;
    e.poll().await;
    assert!(e.holds().is_empty());
}

#[tokio::test]
async fn a_lost_answer_or_a_crash_makes_no_duplicate() {
    // The n-th write is carried out but its answer never arrives; then the service starts anew.
    for n in 0..6 {
        let mut e = Env::pair().await;
        e.w.lock().unwrap().lose_answer = Some(n);
        e.hub_put("a.ics", &ics("a", "A", 3, 10, "CATEGORIES:X\n"));
        e.hub_put("b.ics", &ics("b", "B", 4, 10, "RRULE:FREQ=WEEKLY;COUNT=3\n"));
        e.w.lock().unwrap().google.book("booking1", "K", &format!("{}T15:00", day(5)), json!({}));
        let _ = e.poll_one("hub").await;
        let _ = e.poll_one("google").await;
        e.restart().await;
        e.poll().await;
        e.poll().await;
        assert_eq!(e.holds().len(), 2, "write {n}");
        assert_eq!(e.hub_docs().len(), 3, "write {n}");
        assert_eq!(e.compare().await, 0, "write {n}");
    }
}

#[tokio::test]
async fn an_event_and_its_link_are_stored_together() {
    if std::env::var("TEST_POSTGRES").is_ok() {
        return; // the triggers below are written for SQLite
    }
    // The database stops working between the two writes, as it does when the service is killed there.
    let stop = |when: &str| format!("CREATE TRIGGER stop BEFORE {when} BEGIN SELECT RAISE(ABORT, 'killed here'); END");
    let e = Env::pair().await;
    let run = |sql: String| {
        let pool = e.e.db.pool.clone();
        async move { sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&pool).await.unwrap() }
    };
    e.w.lock().unwrap().google.book("booking1", "K", &format!("{}T15:00", day(5)), json!({}));
    run(stop("INSERT ON links WHEN NEW.kind = 'original'")).await;
    let _ = e.poll_one("google").await;
    run("DROP TRIGGER stop".into()).await;
    e.poll().await;
    e.poll().await;
    assert_eq!((e.events().await.len(), e.hub_docs().len()), (1, 1), "a new booking is added once");
    // The other way round: a cancelled booking.
    e.w.lock().unwrap().google.cancel("booking1");
    run(stop("UPDATE ON events WHEN NEW.deleted = 1")).await;
    let _ = e.poll_one("google").await;
    run("DROP TRIGGER stop".into()).await;
    e.poll().await;
    e.poll().await;
    assert_eq!(e.hub_docs().len(), 0, "a cancelled booking leaves the hub");
}

#[tokio::test]
async fn comparison_repairs_what_no_poll_reported() {
    let e = Env::pair().await;
    e.hub_put("a.ics", &ics("a", "A", 3, 10, ""));
    e.w.lock().unwrap().google.book("booking1", "K", &format!("{}T15:00", day(5)), json!({}));
    e.poll().await;
    assert_eq!(e.compare().await, 0);
    {
        // Broken behind the sync markers' back.
        let g = &mut e.w.lock().unwrap().google;
        let id = g.items.iter().find(|x| x.1 .1["summary"] == "BLOCKED").unwrap().0.clone();
        g.items.remove(&id);
    }
    assert_eq!(e.compare().await, 1);
    assert_eq!(e.holds().len(), 1);
    assert_eq!(e.compare().await, 0);
    assert!(e.e.db.setting("last_comparison").await.unwrap().unwrap().ends_with("|0|0"));
}

#[tokio::test]
async fn paused_means_no_writes_and_nothing_is_lost() {
    let e = Env::pair().await;
    e.hub_put("a.ics", &ics("a", "A", 3, 10, "CATEGORIES:X\n"));
    e.poll().await;
    e.e.db.set("paused", "1").await.unwrap();
    let w = e.writes();
    assert_eq!(e.file(&invite("i1", "Meet", 5, 9, 0, ME), ME, "m1").await, "created");
    e.settle().await;
    assert_eq!(e.writes(), w);
    e.e.db.set("paused", "0").await.unwrap();
    e.poll().await;
    assert!(e.hub_find("Meet").is_some());
    assert_eq!(e.holds().len(), 2);
}

#[tokio::test]
async fn leftovers_of_the_old_mirror_and_strays_are_not_bookings() {
    let e = Env::pair().await;
    {
        let g = &mut e.w.lock().unwrap().google;
        g.book("oldone1", "BLOCKED", &format!("{}T15:00", day(5)), json!({ "extendedProperties": { "private": { "cal_mirror_source": "x" } } }));
        g.book("oldone2", "BLOCKED", &format!("{}T16:00", day(5)), json!({ "extendedProperties": { "shared": { "cal_mirror_source": "x" } } }));
        g.book(
            "stray01",
            "BLOCKED",
            &format!("{}T17:00", day(5)),
            json!({ "extendedProperties": { "private": { "calmirror_kind": "hold", "calmirror_link": "nobody" } } }),
        );
        g.book("office1", "Office", &format!("{}T17:00", day(5)), json!({ "eventType": "workingLocation" }));
    }
    e.poll().await;
    assert!(e.hub_docs().is_empty());
    assert!(e.holds().is_empty(), "a hold that belongs to nothing is removed");
}

#[tokio::test]
async fn an_event_at_the_edges() {
    let e = Env::pair().await;
    e.hub_put("past.ics", &ics("p", "Past", -9, 10, ""));
    e.hub_put("bad.ics", "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:x\r\nSUMMARY:No time\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
    e.hub_put("junk.ics", "not a calendar");
    e.hub_put("odd.ics", &ics("odd", "Odd", 3, 10, "RRULE:FREQ=MONTHLY;BYDAY=é9;BYFOO=3\n"));
    e.hub_put("zero.ics", &ics("zero", "Zero", 3, 10, "").replace("T110000", "T100000"));
    e.hub_put("ok.ics", &ics("ok", "Fine", 3, 10, ""));
    e.poll().await;
    assert!(e.holds().len() >= 2);
    assert_eq!(e.e.db.state("hub").await.unwrap().status, "healthy");
    assert!(!e.holds().iter().any(|h| h["start"]["dateTime"].as_str().is_some_and(|s| chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp() < now())));
}

/// Versions up to 0.3.0 wrote zone definitions that began after events early in a year, and apps
/// showed those in UTC. The upgrade writes such copies again, and only those.
#[tokio::test]
async fn copies_with_a_late_zone_definition_are_written_again() {
    let e = Env::pair().await;
    let year = chrono::Datelike::year(&chrono::Utc::now()) + 1;
    for (id, title, month) in [("b1", "Call", 1), ("b2", "Lunch", 7)] {
        let at =
            |m: u32| json!({ "dateTime": format!("{year}-{month:02}-12T14:{m:02}:00-0{}:00", if month == 1 { 6 } else { 5 }), "timeZone": "America/Chicago" });
        e.w.lock().unwrap().google.book(id, title, "2030-01-01T10:00", json!({ "start": at(30), "end": at(45) }));
    }
    e.hub_put("own.ics", &ics("own", "Own", 3, 10, ""));
    assert_eq!(e.file(&invite("inv", "Invited", 5, 11, 0, ME), ME, "m1").await, "created");
    e.poll().await;
    let (name, _) = e.hub_find("Call").unwrap();
    let key = format!("/dav/cal/{name}");
    // As 0.3.0 wrote it. The etag stays: nobody changed anything since.
    {
        let mut w = e.w.lock().unwrap();
        let doc = &mut w.dav.items.get_mut(&key).unwrap().1;
        *doc = doc
            .replace(&format!("DTSTART:{}03", year - 1), &format!("DTSTART:{year}03"))
            .replace(&format!("DTSTART:{}11", year - 1), &format!("DTSTART:{year}11"));
        assert!(!Cal::parse(doc).unwrap().zones_cover());
    }
    assert_eq!(e.compare().await, 0, "the comparison alone does not see it");
    let (w, mails) = (e.writes(), e.smtp.count());
    sqlx::raw_sql(include_str!("../migrations/0006_zone_definitions.sql")).execute(&e.e.db.pool).await.unwrap();
    e.settle().await;
    assert_eq!(e.writes(), w + 1, "one copy was wrong");
    assert!(Cal::parse(&e.w.lock().unwrap().dav.items[&key].1).unwrap().zones_cover());
    assert_eq!(e.smtp.count(), mails);
    e.poll().await;
    assert_eq!(e.compare().await, 0);
    assert_eq!(e.writes(), w + 1);
    assert!(!e.had("Edit reverted").await);
}

/// The container's file system is read-only and has no /tmp. SQLite then fails an upgrade with
/// error 6410, unless it keeps temporary data in memory.
#[tokio::test]
async fn sqlite_needs_no_directory_for_temporary_files() {
    let dir = tempfile::tempdir().unwrap();
    let db = cal_mirror::db::Db::open(&format!("sqlite://{}/x.db", dir.path().display())).await.unwrap();
    let store: i64 = sqlx::query_scalar("PRAGMA temp_store").fetch_one(&db.pool).await.unwrap();
    assert_eq!(store, 2, "2 is MEMORY");
}
