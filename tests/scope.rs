//! Which events take time, from which day on, on which calendar, and one meeting on two calendars.
mod common;
use common::google::ACCOUNT;
use common::*;
use serde_json::{json, Value};

fn day(n: i64) -> chrono::NaiveDate {
    chrono::Utc::now().with_timezone(&chrono_tz::America::New_York).date_naive() + chrono::Duration::days(n)
}
fn on(n: i64, h: u32) -> i64 {
    cal_mirror::tz::to_utc(chrono_tz::America::New_York, day(n).and_hms_opt(h, 0, 0).unwrap()).timestamp()
}
fn at(n: i64, h: u32) -> String {
    chrono::DateTime::from_timestamp(on(n, h), 0).unwrap().format("%Y-%m-%dT%H:%M").to_string()
}
/// One hour at `h` o'clock in New York, `n` days from today.
fn doc(uid: &str, title: &str, n: i64, h: u32, extra: &str) -> String {
    let d = day(n).format("%Y%m%d");
    ics(uid, title, 0, h, &format!("CATEGORIES:X\n{extra}")).lines().fold(String::new(), |s, l| {
        let l = match l.split_once(':') {
            Some((k, v)) if k.starts_with("DTSTART;") || k.starts_with("DTEND;") => format!("{k}:{d}{}", &v[8..]),
            _ => l.to_string(),
        };
        s + &l + "\r\n"
    })
}
fn all_day(uid: &str, title: &str, n: i64, extra: &str) -> String {
    let (a, z) = (day(n).format("%Y%m%d"), day(n + 1).format("%Y%m%d"));
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20260101T000000Z\r\nSUMMARY:{title}\r\nCATEGORIES:X\r\nDTSTART;VALUE=DATE:{a}\r\nDTEND;VALUE=DATE:{z}\r\n{extra}END:VEVENT\r\nEND:VCALENDAR\r\n")
}
fn busy(e: &Env) -> Vec<(i64, i64)> {
    e.w.lock().unwrap().google.busy(true)
}
fn there(e: &Env) -> Vec<(i64, i64)> {
    e.w.lock().unwrap().customer.busy(true)
}
fn hour(n: i64, h: u32) -> (i64, i64) {
    (on(n, h), on(n, h) + 3600)
}
async fn at_rest(e: &Env) {
    e.poll().await;
    let w = e.writes();
    e.poll().await;
    e.e.sweep().await.unwrap();
    assert_eq!(e.writes(), w, "nothing left to do");
    assert_eq!(e.compare().await, 0);
}
fn titles(e: &Env) -> Vec<String> {
    let mut v: Vec<String> = e.hub_docs().iter().map(|c| c.summary()).collect();
    v.sort();
    v
}
async fn bolt(e: &Env, start: &str, write: bool) {
    e.source("Bolt", "google", "customer", "customer").await;
    if !start.is_empty() {
        e.set("start_from", "Bolt", start).await;
    }
    if write {
        e.set("write_back", "Bolt", "1").await;
    }
    e.e.db.mark_all_dirty().await.unwrap();
}

// ---- 1. What takes time --------------------------------------------------------------------

#[tokio::test]
async fn events_marked_free_take_no_time() {
    let e = Env::pair().await;
    e.hub_put("a.ics", &doc("a", "Maybe", 3, 10, ""));
    e.hub_put("b.ics", &doc("b", "Free", 4, 10, "TRANSP:TRANSPARENT\n"));
    e.poll().await;
    assert_eq!(busy(&e), [hour(3, 10)]);
    e.hub_edit("Maybe", |c| c.master_mut().unwrap().set("TRANSP", "TRANSPARENT"));
    e.poll().await;
    assert!(busy(&e).is_empty(), "an existing hold goes");
    e.hub_edit("Maybe", |c| c.master_mut().unwrap().set("TRANSP", "OPAQUE"));
    e.poll().await;
    assert_eq!(busy(&e), [hour(3, 10)]);
    at_rest(&e).await;
}

#[tokio::test]
async fn free_is_decided_per_occurrence() {
    let e = Env::pair().await;
    e.hub_put("s.ics", &doc("s", "Busy series", 2, 9, "RRULE:FREQ=DAILY;COUNT=4\n"));
    e.hub_put("f.ics", &doc("f", "Free series", 2, 14, "TRANSP:TRANSPARENT\nRRULE:FREQ=DAILY;COUNT=9\n"));
    e.poll().await;
    assert_eq!(busy(&e).len(), 4);
    let mark = |title: &str, n: i64, h: u32, v: &str, longer: i64| {
        e.hub_edit(title, |c| {
            let slot = chrono::DateTime::from_timestamp(on(n, h), 0).unwrap();
            let mut o = cal_mirror::itip::occurrence(c, slot).unwrap();
            o.set("TRANSP", v);
            let end = o.end().unwrap().plus(chrono::Duration::hours(longer));
            o.set_when("DTEND", &end);
            c.0.comps.push(o);
        });
    };
    mark("Busy series", 3, 9, "TRANSPARENT", 0);
    mark("Free series", 4, 14, "OPAQUE", 0);
    mark("Free series", 6, 14, "OPAQUE", 1);
    e.poll().await;
    let mut want = vec![hour(2, 9), hour(4, 9), hour(4, 14), hour(5, 9), (on(6, 14), on(6, 14) + 7200)];
    want.sort();
    assert_eq!(busy(&e), want);
    at_rest(&e).await;
}

#[tokio::test]
async fn all_day_events_take_time_only_when_asked() {
    let e = Env::pair().await;
    e.hub_put("h.ics", &all_day("h", "Holiday", 3, ""));
    e.hub_put("b.ics", &all_day("b", "Birthday", 5, "TRANSP:TRANSPARENT\r\n"));
    e.hub_put("a.ics", &doc("a", "Dentist", 3, 10, ""));
    e.poll().await;
    assert_eq!(busy(&e), [hour(3, 10)], "off by default");
    e.e.db.set("all_day_block", "1").await.unwrap();
    e.e.db.mark_all_dirty().await.unwrap();
    e.poll().await;
    assert_eq!(busy(&e).len(), 2, "never the one marked free");
    e.e.db.set("all_day_block", "0").await.unwrap();
    e.e.db.mark_all_dirty().await.unwrap();
    e.poll().await;
    assert_eq!(busy(&e), [hour(3, 10)]);
    at_rest(&e).await;
}

#[tokio::test]
async fn a_customers_free_events_take_no_time() {
    let e = Env::pair().await;
    e.source("Cogs", "feed", "customer", "feed").await;
    let series = |extra: &str| {
        let slot = format!("{}T100000", day(4).format("%Y%m%d"));
        let one = format!("BEGIN:VEVENT\r\nUID:f\r\nDTSTAMP:20260101T000000Z\r\nSUMMARY:Theirs\r\nRECURRENCE-ID;TZID=America/New_York:{slot}\r\nDTSTART;TZID=America/New_York:{slot}\r\nDTEND;TZID=America/New_York:{}T110000\r\n{extra}END:VEVENT\r\nEND:VCALENDAR", day(4).format("%Y%m%d"));
        doc("f", "Theirs", 3, 10, "RRULE:FREQ=DAILY;COUNT=3\n").replace("END:VCALENDAR", &one)
    };
    e.w.lock().unwrap().feed = (1, series(""));
    e.poll().await;
    assert_eq!(busy(&e).len(), 3);
    e.w.lock().unwrap().feed = (2, series("TRANSP:TRANSPARENT\r\n"));
    e.poll().await;
    assert_eq!(busy(&e), [hour(3, 10), hour(5, 10)], "one occurrence became free");
    e.w.lock().unwrap().feed = (3, doc("f", "Theirs", 3, 10, "TRANSP:TRANSPARENT\n"));
    e.poll().await;
    assert!(busy(&e).is_empty() && e.hub_docs().len() == 1);
    at_rest(&e).await;
}

#[tokio::test]
async fn an_invitation_marked_free_on_the_hub_takes_no_time() {
    let e = Env::pair().await;
    e.file(&invite("i", "Webinar", 5, 9, 0, ME), ME, "m1").await;
    assert_eq!(busy(&e).len(), 1);
    e.poll().await;
    e.hub_edit("Webinar", |c| c.master_mut().unwrap().set("TRANSP", "TRANSPARENT"));
    e.poll().await;
    assert!(busy(&e).is_empty());
    e.answer("Webinar", ME, "ACCEPTED");
    e.poll().await;
    assert!(busy(&e).is_empty() && e.smtp.count() == 1);
    assert!(!e.had("Edit reverted").await);
    at_rest(&e).await;
}

// ---- 2. Which calendar ----------------------------------------------------------------------

#[tokio::test]
async fn a_shared_calendar_is_read_by_its_id() {
    let e = Env::pair().await;
    {
        let mut w = e.w.lock().unwrap();
        w.family.book("fam00001", "School play", &at(3, 18), json!({}));
        w.google.book("own00001", "Boardy intro", &at(4, 9), json!({}));
    }
    e.source("Family", "google", "customer", "google").await;
    e.set("calendar_ref", "Family", "family@group.example").await;
    e.poll().await;
    assert_eq!(titles(&e), ["Boardy intro", "School play"]);
    assert_eq!(e.hub_find("School play").unwrap().1.category(), "Family");
    assert_eq!(busy(&e), [(on(3, 18), on(3, 18) + 1800)]);
    assert!(e.w.lock().unwrap().log.iter().all(|l| !l.contains("family") || l.starts_with("GET ")), "one way only");
    at_rest(&e).await;
}

#[tokio::test]
async fn nothing_happens_before_the_calendar_is_chosen() {
    let e = Env::pair().await;
    e.w.lock().unwrap().customer.book("cust0001", "Theirs", &at(3, 9), json!({}));
    bolt(&e, "", true).await;
    e.set("confirmed", "Bolt", "0").await;
    e.hub_put("a.ics", &doc("a", "Mine", 3, 12, ""));
    e.poll().await;
    assert!(e.poll_one("Bolt").await.is_err());
    e.e.compare_all().await.unwrap();
    assert_eq!((titles(&e), there(&e).len()), (vec!["Mine".to_string()], 0));
    assert!(e.w.lock().unwrap().customer.items.len() == 1);
}

// ---- 3. From which day on -------------------------------------------------------------------

/// Weekly since last year, with one occurrence moved and one cancelled, both still to come.
fn old_series(uid: &str) -> String {
    let (moved, gone) = (day(14).format("%Y%m%d"), day(21).format("%Y%m%d"));
    let to = day(15).format("%Y%m%d");
    let one = format!("BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20260101T000000Z\r\nSUMMARY:Weekly\r\nRECURRENCE-ID;TZID=America/New_York:{moved}T090000\r\nDTSTART;TZID=America/New_York:{to}T130000\r\nDTEND;TZID=America/New_York:{to}T143000\r\nEND:VEVENT\r\nEND:VCALENDAR");
    doc(uid, "Weekly", -371, 9, &format!("RRULE:FREQ=WEEKLY;COUNT=60\nEXDATE;TZID=America/New_York:{gone}T090000\n")).replace("END:VCALENDAR", &one)
}

#[tokio::test]
async fn an_old_series_is_held_from_the_start_day_on() {
    // -371 + 7 * 60: the last of the 60 occurrences is 42 days ahead.
    let mut now_on: Vec<(i64, i64)> = [0, 7, 28, 35, 42].map(|n| hour(n, 9)).to_vec();
    now_on.push((on(15, 13), on(15, 13) + 5400));
    now_on.sort();
    let e = Env::pair().await;
    e.hub_put("s.ics", &old_series("s"));
    e.poll().await;
    let all = busy(&e);
    assert_eq!(all.len(), 59);
    // The same holds as before the change, less what lies before the day.
    assert_eq!(all.iter().copied().filter(|b| b.0 >= on(0, 0)).collect::<Vec<_>>(), now_on);
    bolt(&e, &day(0).to_string(), true).await;
    e.poll().await;
    e.poll().await;
    assert_eq!(there(&e), now_on);
    assert_eq!(busy(&e), all, "the other calendar is as it was");
    at_rest(&e).await;
    // A later day takes more away, and an earlier one gives it back.
    e.set("start_from", "Bolt", &day(10).to_string()).await;
    e.e.db.mark_all_dirty().await.unwrap();
    e.poll().await;
    assert_eq!(there(&e), now_on[2..]);
    e.set("start_from", "Bolt", &day(0).to_string()).await;
    e.e.db.mark_all_dirty().await.unwrap();
    e.poll().await;
    assert_eq!(there(&e), now_on);
    at_rest(&e).await;
}

#[tokio::test]
async fn a_microsoft_calendar_gets_the_series_from_the_start_day_on() {
    let e = Env::pair().await;
    e.hub_put("s.ics", &old_series("s"));
    e.source("Acme", "m365", "customer", "m365").await;
    e.set("write_back", "Acme", "1").await;
    e.set("start_from", "Acme", &day(0).to_string()).await;
    e.poll().await;
    e.poll().await;
    let held: Vec<Value> = e.w.lock().unwrap().graph.items.values().map(|v| v.1.clone()).collect();
    assert_eq!(held.len(), 1);
    let h = &held[0];
    assert_eq!(h["recurrence"]["range"]["startDate"], day(0).to_string());
    assert_eq!(h["recurrence"]["range"]["numberOfOccurrences"], 7);
    assert_eq!((h["cancelledOccurrences"].as_array().unwrap().len(), h["exceptionOccurrences"].as_array().unwrap().len()), (1, 1));
    at_rest(&e).await;
}

#[tokio::test]
async fn nothing_from_before_the_start_day_is_copied_in() {
    let e = Env::pair().await;
    {
        let g = &mut e.w.lock().unwrap().customer;
        g.book("old00001", "Last week", &at(-7, 10), json!({}));
        g.book("new00001", "Next week", &at(7, 10), json!({}));
        g.book("ser00001", "Standup", &at(-70, 10), json!({ "recurrence": ["RRULE:FREQ=WEEKLY;COUNT=20"] }));
    }
    bolt(&e, &day(0).to_string(), false).await;
    e.poll().await;
    assert_eq!(titles(&e), ["Next week", "Standup"]);
    let first = |e: &Env| e.hub_find("Standup").unwrap().1.occurrences(None, None, 99).0;
    let got = first(&e);
    assert_eq!((got.len(), got[0].start.timestamp()), (10, on(0, 10)));
    assert!(busy(&e).iter().all(|b| b.0 >= on(0, 0)));
    at_rest(&e).await;
    // Moved to before the day over there: it leaves the hub.
    e.w.lock().unwrap().customer.book("new00001", "Next week", &at(-2, 10), json!({}));
    e.poll().await;
    assert_eq!(titles(&e), ["Standup"]);
    // A later day also drops what was copied already, an earlier one brings it in.
    let reread = |d: i64| {
        let e = &e;
        async move {
            e.set("start_from", "Bolt", &day(d).to_string()).await;
            sqlx::query("UPDATE source_state SET sync_marker = NULL").execute(&e.e.db.pool).await.unwrap();
            e.e.db.mark_all_dirty().await.unwrap();
            e.poll().await;
        }
    };
    reread(20).await;
    assert_eq!(first(&e)[0].start.timestamp(), on(21, 10));
    reread(-10).await;
    assert_eq!(titles(&e), ["Last week", "Next week", "Standup"]);
    at_rest(&e).await;
    assert_eq!(e.w.lock().unwrap().customer.items.len(), 3, "their own events are untouched");
}

#[tokio::test]
async fn removing_a_source_with_a_start_day_leaves_their_events() {
    let e = Env::pair().await;
    e.w.lock().unwrap().customer.book("old00001", "Last week", &at(-7, 10), json!({}));
    e.w.lock().unwrap().customer.book("new00001", "Next week", &at(7, 10), json!({}));
    e.hub_put("s.ics", &old_series("s"));
    bolt(&e, &day(0).to_string(), true).await;
    e.poll().await;
    e.poll().await;
    assert_eq!(there(&e).len(), 6);
    e.set("removing", "Bolt", "1").await;
    e.e.db.mark_all_dirty().await.unwrap();
    e.settle().await;
    e.settle().await;
    let left: Vec<String> = e.w.lock().unwrap().customer.live().iter().map(|v| v["summary"].as_str().unwrap().into()).collect();
    assert_eq!(left, ["Next week", "Last week"]);
    assert_eq!(titles(&e), ["Weekly"]);
}

// ---- 4. One meeting on two calendars ----------------------------------------------------------

#[tokio::test]
async fn the_same_meeting_is_shown_once_and_not_held_beside_itself() {
    let e = Env::pair().await;
    e.file(&invite("team@x", "Team Meeting", 5, 9, 0, ME2), ME2, "m1").await;
    e.hub_put("a.ics", &doc("a", "Dentist", 3, 10, ""));
    e.w.lock().unwrap().customer.book("cust0001", "Team Meeting", &at(5, 9), json!({ "iCalUID": "team@x" }));
    bolt(&e, "", true).await;
    e.settle().await;
    assert!(there(&e).is_empty(), "nothing is written before the calendar was read once");
    e.poll().await;
    e.poll().await;
    assert_eq!(titles(&e), ["Dentist", "Team Meeting"]);
    assert_eq!(there(&e), [hour(3, 10)]);
    assert_eq!(busy(&e).len(), 2);
    assert_eq!(e.w.lock().unwrap().log.iter().filter(|l| l.starts_with("DELETE")).count(), 0, "not even for a moment");
    at_rest(&e).await;
    // The organizer withdraws the invitation, but the customer's calendar still has the meeting.
    e.hub_delete("Team Meeting");
    e.poll().await;
    let c = e.hub_find("Team Meeting").expect("the customer's copy appears").1;
    assert_eq!(c.category(), "Bolt");
    assert_eq!((busy(&e).len(), there(&e).len()), (2, 1));
    at_rest(&e).await;
    e.w.lock().unwrap().customer.cancel("cust0001");
    e.poll().await;
    assert_eq!(titles(&e), ["Dentist"]);
    at_rest(&e).await;
}

#[tokio::test]
async fn it_does_not_matter_which_calendar_has_it_first() {
    let e = Env::pair().await;
    bolt(&e, "", true).await;
    e.w.lock().unwrap().customer.book("cust0001", "Sync", &at(5, 9), json!({ "iCalUID": "sync@x" }));
    e.poll().await;
    assert_eq!((e.hub_docs()[0].category().as_str(), busy(&e).len()), ("Bolt", 1));
    e.file(&invite("sync@x", "Sync", 5, 9, 0, ME), ME, "m1").await;
    e.poll().await;
    assert_eq!(titles(&e), ["Sync"]);
    assert_eq!(e.hub_docs()[0].main().unwrap().text("X-CALMIRROR-ORIGIN"), "invitation");
    assert_eq!((busy(&e).len(), there(&e).len()), (1, 0));
    // An owner's hub event that turns up on their calendar later loses the hold there.
    e.hub_put("a.ics", &doc("lunch@x", "Lunch", 6, 12, ""));
    e.poll().await;
    assert_eq!(there(&e), [hour(6, 12)]);
    e.w.lock().unwrap().customer.book("cust0002", "Lunch", &at(6, 12), json!({ "iCalUID": "lunch@x" }));
    e.poll().await;
    assert_eq!((titles(&e), there(&e).len()), (vec!["Lunch".to_string(), "Sync".into()], 0));
    e.w.lock().unwrap().customer.cancel("cust0002");
    e.poll().await;
    assert_eq!(there(&e), [hour(6, 12)]);
    at_rest(&e).await;
}

#[tokio::test]
async fn one_shared_occurrence_does_not_hide_a_series() {
    let e = Env::pair().await;
    bolt(&e, "", true).await;
    // The hub has the series, their calendar one occurrence of it.
    e.hub_put("s.ics", &doc("s@x", "Weekly", 2, 9, "RRULE:FREQ=DAILY;COUNT=4\n"));
    let slot = chrono::DateTime::from_timestamp(on(3, 9), 0).unwrap();
    e.w.lock().unwrap().customer.book(
        &format!("cust0001_{}", slot.format("%Y%m%dT%H%M%SZ")),
        "Weekly",
        &at(3, 9),
        json!({ "iCalUID": "s@x", "recurringEventId": "cust0001", "originalStartTime": { "dateTime": slot.to_rfc3339(), "timeZone": "America/New_York" } }),
    );
    // And the other way round.
    e.file(&invite("r@x", "Daily", 3, 14, 0, ME), ME, "m1").await;
    e.w.lock().unwrap().customer.book("cust0002", "Daily", &at(2, 14), json!({ "iCalUID": "r@x", "recurrence": ["RRULE:FREQ=DAILY;COUNT=3"] }));
    e.poll().await;
    e.poll().await;
    assert_eq!(titles(&e), ["Daily", "Daily", "Weekly"], "their series beside the one invitation");
    let theirs = e.hub_docs().into_iter().find(|c| c.is_series() && c.summary() == "Daily").unwrap();
    assert_eq!(theirs.occurrences(None, None, 9).0.len(), 2, "without the occurrence that is there already");
    assert_eq!(there(&e), [hour(2, 9), hour(4, 9), hour(5, 9)]);
    assert_eq!(busy(&e).len(), 4 + 3);
    at_rest(&e).await;
}

#[tokio::test]
async fn two_customers_with_the_same_meeting() {
    let e = Env::pair().await;
    e.source("Acme", "m365", "customer", "m365").await;
    bolt(&e, "", true).await;
    e.w.lock().unwrap().customer.book("cust0001", "Joint", &at(5, 9), json!({ "iCalUID": "joint@x" }));
    let t = |h: u32| json!({ "dateTime": format!("{}T{h:02}:00:00", day(5)), "timeZone": "America/New_York" });
    // Exchange wraps the UID of a meeting organised elsewhere.
    let wrapped: String = "vCal-Uid".bytes().chain([1, 0, 0, 0]).chain("joint@x".bytes()).chain([0]).map(|b| format!("{b:02X}")).collect();
    let id = format!("040000008200E00074C5B7101A82E008{}{wrapped}", "0".repeat(40));
    e.w.lock()
        .unwrap()
        .graph
        .add("AAMkA=", json!({ "subject": "Joint", "iCalUId": id, "start": t(9), "end": t(10), "responseStatus": { "response": "accepted" } }));
    e.poll().await;
    e.poll().await;
    assert_eq!(titles(&e), ["Joint"]);
    assert_eq!((busy(&e).len(), there(&e).len()), (1, 0));
    assert_eq!(e.e.db.count("SELECT COUNT(*) FROM events WHERE hidden = 1", &[]).await.unwrap(), 1);
    at_rest(&e).await;
    let shown = e.hub_docs()[0].category();
    // Taking the source away that shows it lets the other one take over.
    e.set("removing", &shown, "1").await;
    e.e.db.mark_all_dirty().await.unwrap();
    e.settle().await;
    e.settle().await;
    e.poll().await;
    assert_eq!(e.hub_docs().len(), 1);
    assert_ne!(e.hub_docs()[0].category(), shown);
    let _ = ACCOUNT;
}
