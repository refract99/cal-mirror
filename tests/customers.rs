//! Customer calendars of all three types.
mod common;
use common::*;
use serde_json::{json, Value};

fn stamp(d: i64, h: u32) -> String {
    format!("{}T{h:02}:00:00", chrono::Utc::now().date_naive() + chrono::Duration::days(d))
}

/// The same confidential meeting on each type of calendar.
fn fill(e: &Env) {
    let mut w = e.w.lock().unwrap();
    let g = |a: &str| json!({ "emailAddress": { "address": a, "name": "Wally Guest" } });
    w.graph.add("AAMkA=", json!({ "subject": "Merger talk", "start": { "dateTime": stamp(4, 10), "timeZone": "America/New_York" }, "end": { "dateTime": stamp(4, 11), "timeZone": "America/New_York" }, "isAllDay": false, "body": { "content": "Bring papers" }, "location": { "displayName": "Room 9" }, "attendees": [g("wally@x.example")], "organizer": g("boss@x.example"), "responseStatus": { "response": "accepted" }, "showAs": "busy" }));
    w.customer.book("cust0001", "Merger talk", &stamp(4, 15)[..16], json!({ "description": "Bring papers", "location": "Room 9", "attendees": [{ "email": "wally@x.example", "displayName": "Wally Guest" }], "attachments": [{ "fileUrl": "https://x.example/file" }], "hangoutLink": "https://meet.example/zzz" }));
    w.feed = (
        1,
        ics(
            "feed1",
            "Merger talk",
            4,
            10,
            "DESCRIPTION:Bring papers\nLOCATION:Room 9\nATTENDEE;CN=Wally Guest:mailto:wally@x.example\nATTACH:https://x.example/file\n",
        ),
    );
}

async fn dump(e: &Env) -> String {
    let mut out = String::new();
    let v: Vec<(String, String, String)> = sqlx::query_as("SELECT summary, organizer, ics FROM events").fetch_all(&e.e.db.pool).await.unwrap();
    for r in v {
        out += &format!("{}{}{}", r.0, r.1, r.2.replace("\r\n ", ""));
    }
    out + &e.activity().await.join("\n") + &e.hub_docs().iter().map(|c| c.to_ics().replace("\r\n ", "")).collect::<String>()
}

#[tokio::test]
async fn every_type_at_every_level_stores_only_what_it_may() {
    for (kind, secret) in [("m365", "m365"), ("google", "customer"), ("feed", "feed")] {
        for level in ["full", "time_title", "time_only"] {
            let e = Env::pair().await;
            fill(&e);
            e.source("Acme", kind, "customer", secret).await;
            e.set("copy_level", "Acme", level).await;
            e.poll().await;
            let at = format!("{kind} at {level}");
            let docs = e.hub_docs();
            assert_eq!(docs.len(), 1, "{at}");
            let m = docs[0].main().unwrap();
            assert_eq!(m.text("SUMMARY"), if level == "time_only" { "Acme" } else { "Merger talk" }, "{at}");
            assert_eq!(m.text("DESCRIPTION").contains("Bring papers"), level == "full", "{at}");
            assert_eq!(m.text("LOCATION") == "Room 9", level == "full", "{at}");
            assert_eq!(docs[0].category(), "Acme");
            assert_eq!(m.text("X-CALMIRROR-ORIGIN"), "customer:Acme");
            let all = dump(&e).await;
            for word in ["wally", "Wally", "x.example/file"] {
                assert!(!all.contains(word), "{at}: {word} was stored");
            }
            assert_eq!(all.contains("Merger"), level != "time_only", "{at}");
            assert_eq!(e.holds().len(), 1, "{at}: customer events hold time on Google");
            // Without write-back there is no write to the customer at all.
            let log = e.w.lock().unwrap().log.clone();
            assert!(!log.iter().any(|l| l.contains("/graph/") && !l.starts_with("GET ")), "{at}");
            assert!(e.w.lock().unwrap().customer.items.len() == 1, "{at}");
            // Read-only on the hub.
            let title = docs[0].summary();
            e.hub_edit(&title, |c| c.master_mut().unwrap().set("SUMMARY", "Mine"));
            e.poll().await;
            assert!(e.hub_find(&title).is_some(), "{at}: reverted");
            assert_eq!(e.compare().await, 0, "{at}");
        }
    }
}

#[tokio::test]
async fn customer_changes_and_declines_follow() {
    let e = Env::pair().await;
    fill(&e);
    e.source("Acme", "m365", "customer", "m365").await;
    e.source("Bolt", "google", "customer", "customer").await;
    e.source("Cogs", "feed", "customer", "feed").await;
    e.poll().await;
    assert_eq!(e.hub_docs().len(), 3);
    {
        let mut w = e.w.lock().unwrap();
        let mut v = w.graph.items["AAMkA="].1.clone();
        v["responseStatus"]["response"] = "declined".into();
        w.graph.add("AAMkA=", v);
        let mut v = w.customer.items["cust0001"].1.clone();
        v["attendees"] = json!([{ "email": "me@bolt.example", "self": true, "responseStatus": "declined" }]);
        w.customer.save("cust0001", v);
        w.feed = (2, ics("feed1", "Merger talk", 9, 10, ""));
    }
    e.poll().await;
    let docs = e.hub_docs();
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].category(), "Cogs");
    assert_eq!(docs[0].main().unwrap().start().unwrap().naive().date(), chrono::Utc::now().date_naive() + chrono::Duration::days(9));
    e.w.lock().unwrap().feed = (3, "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nEND:VCALENDAR\r\n".into());
    e.poll().await;
    assert!(e.hub_docs().is_empty() && e.holds().is_empty());
    // An unchanged feed costs one conditional request.
    let n = e.w.lock().unwrap().log.len();
    e.poll_one("Cogs").await.unwrap();
    assert_eq!(e.w.lock().unwrap().log.len(), n + 1);
}

#[tokio::test]
async fn write_back_gives_customers_holds_and_takes_them_away() {
    let e = Env::pair().await;
    fill(&e);
    e.source("Acme", "m365", "customer", "m365").await;
    e.source("Bolt", "google", "customer", "customer").await;
    e.hub_put("a.ics", &ics("a", "Dentist", 3, 10, "CATEGORIES:X\n"));
    let d = (chrono::Utc::now().date_naive() + chrono::Duration::days(12)).format("%Y%m%d").to_string();
    e.hub_put("s.ics", &ics("s", "Standup", 5, 9, &format!("CATEGORIES:X\nRRULE:FREQ=WEEKLY;COUNT=4\nEXDATE;TZID=America/New_York:{d}T090000\n")));
    e.poll().await;
    for s in ["Acme", "Bolt"] {
        e.set("write_back", s, "1").await;
    }
    e.e.db.mark_all_dirty().await.unwrap();
    e.poll().await;
    e.poll().await;
    // Each customer: two events of the hub and one of the other customer, never its own.
    let ms = |e: &Env| -> Vec<Value> {
        e.w.lock().unwrap().graph.items.values().map(|v| v.1.clone()).filter(|v| v["singleValueExtendedProperties"].is_array()).collect()
    };
    let held = ms(&e);
    assert_eq!(held.len(), 3);
    assert!(held.iter().all(|h| h["subject"] == "BLOCKED" && !h.to_string().contains("Dentist") && !h.to_string().contains("Merger")));
    let s = held.iter().find(|h| h["recurrence"].is_object()).unwrap();
    assert_eq!(s["cancelledOccurrences"].as_array().unwrap().len(), 1);
    assert_eq!(e.w.lock().unwrap().customer.busy(true).len(), 1 + 3 + 1);
    let w = e.writes();
    e.poll().await;
    assert_eq!(e.writes(), w);
    assert_eq!(e.compare().await, 0);
    // The series moves: still one, at the new time.
    e.hub_put("s.ics", &ics("s", "Standup", 5, 11, "CATEGORIES:X\nRRULE:FREQ=WEEKLY;COUNT=4\n"));
    e.poll().await;
    assert_eq!(ms(&e).len(), 3);
    e.poll().await;
    assert_eq!(e.compare().await, 0);
    for s in ["Acme", "Bolt"] {
        e.set("write_back", s, "0").await;
    }
    e.e.db.mark_all_dirty().await.unwrap();
    e.poll().await;
    assert!(ms(&e).is_empty());
    assert_eq!(e.w.lock().unwrap().customer.busy(true).len(), 0);
    assert_eq!(e.hub_docs().len(), 4);
}

#[tokio::test]
async fn removing_a_source_removes_its_traces_only() {
    let e = Env::pair().await;
    fill(&e);
    e.source("Acme", "m365", "customer", "m365").await;
    e.set("write_back", "Acme", "1").await;
    e.hub_put("a.ics", &ics("a", "Dentist", 3, 10, "CATEGORIES:X\n"));
    e.poll().await;
    let counts = || {
        let there = e.w.lock().unwrap().graph.items.len();
        (e.hub_docs().len(), there, e.holds().len())
    };
    assert_eq!(counts(), (2, 2, 2));
    sqlx::query("UPDATE sources SET removing = 1 WHERE id = 'Acme'").execute(&e.e.db.pool).await.unwrap();
    e.e.db.mark_all_dirty().await.unwrap();
    e.settle().await;
    e.settle().await;
    assert_eq!(counts(), (1, 1, 1));
    assert!(e.w.lock().unwrap().graph.items.contains_key("AAMkA="), "the customer's own event is untouched");
    assert!(e.e.db.source("Acme").await.unwrap().is_none());
    assert!(e.had("Source removed").await);
}

#[tokio::test]
async fn a_microsoft_series_with_changes_is_copied_whole() {
    let e = Env::pair().await;
    e.source("Acme", "m365", "customer", "m365").await;
    let day = chrono::Utc::now().date_naive() + chrono::Duration::days(3);
    let name = day.format("%A").to_string().to_lowercase();
    let series = json!({ "subject": "Sync", "start": { "dateTime": stamp(3, 10), "timeZone": "America/New_York" }, "end": { "dateTime": stamp(3, 11), "timeZone": "America/New_York" }, "responseStatus": { "response": "accepted" },
        "recurrence": { "pattern": { "type": "weekly", "interval": 1, "daysOfWeek": [name], "firstDayOfWeek": "sunday" }, "range": { "type": "numbered", "numberOfOccurrences": 5, "startDate": day.to_string() } } });
    e.w.lock().unwrap().graph.add("AAMkS=", series);
    e.poll().await;
    let count = |e: &Env| e.hub_find("Sync").unwrap().1.occurrences(None, None, 20).0.len();
    assert_eq!(count(&e), 5);
    let mut v = e.w.lock().unwrap().graph.items["AAMkS="].1.clone();
    v["cancelledOccurrences"] = json!([format!("OID.AAMkS=.{}", day + chrono::Duration::days(7))]);
    e.w.lock().unwrap().graph.add("AAMkS=", v);
    e.poll().await;
    assert_eq!(count(&e), 4);
    assert_eq!(e.w.lock().unwrap().google.busy(true).len(), 4);
    e.w.lock().unwrap().graph.expire_tokens = true;
    e.poll().await;
    assert_eq!(e.compare().await, 0);
    e.w.lock().unwrap().graph.remove("AAMkS=");
    e.poll().await;
    assert!(e.hub_docs().is_empty());
}
