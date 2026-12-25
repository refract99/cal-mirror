//! Guests who declined, and call information.
mod common;
use cal_mirror::call::{self, Call, HEADING};
use cal_mirror::ics::{Cal, Comp};
use common::*;
use serde_json::{json, Value};

fn at(n: i64, h: u32) -> String {
    format!("{}T{h:02}:00", chrono::Utc::now().date_naive() + chrono::Duration::days(n))
}
fn guest(who: &str, answer: &str) -> Value {
    json!({ "email": who, "displayName": who.split('@').next().unwrap(), "responseStatus": answer })
}
fn own() -> Value {
    json!({ "email": google::ACCOUNT, "self": true, "organizer": true, "responseStatus": "accepted" })
}
fn meet() -> Value {
    json!({ "conferenceId": "abc-defg-hij", "entryPoints": [
        { "entryPointType": "video", "uri": "https://meet.google.com/abc-defg-hij", "label": "meet.google.com/abc-defg-hij" },
        { "entryPointType": "more", "uri": "https://tel.meet/abc-defg-hij?pin=1" },
        { "entryPointType": "phone", "uri": "tel:+1-240-555-0147", "label": "+1 240-555-0147", "pin": "123456789" },
    ] })
}
async fn customer(level: &str, call: i64) -> Env {
    let e = Env::pair().await;
    e.source("Cust", "google", "customer", "customer").await;
    e.set("write_back", "Cust", "1").await;
    e.set("copy_level", "Cust", level).await;
    e.set("include_call", "Cust", &call.to_string()).await;
    e
}
fn theirs(e: &Env, id: &str, title: &str, n: i64, extra: Value) {
    e.w.lock().unwrap().customer.book(id, title, &at(n, 15), extra);
}
fn text(e: &Env, title: &str, name: &str) -> String {
    let (_, c) = e.hub_find(title).unwrap_or_else(|| panic!("{title} is not on the hub"));
    c.main().unwrap().text(name).to_string()
}
fn notes(e: &Env, title: &str) -> String {
    text(e, title, "DESCRIPTION")
}
async fn at_rest(e: &Env) {
    e.poll().await;
    let w = e.writes();
    e.poll().await;
    e.e.sweep().await.unwrap();
    assert_eq!(e.compare().await, 0);
    assert_eq!(e.writes(), w, "nothing left to do");
}
/// No hold anywhere, and no line in the log, says anything about a call.
async fn nothing_leaks(e: &Env) {
    let mut all = e.activity().await.join("\n");
    {
        let w = e.w.lock().unwrap();
        for g in [&w.google, &w.customer] {
            for (_, v) in g.items.values().filter(|v| v.1.to_string().contains("calmirror")) {
                assert_eq!(v["summary"], "BLOCKED");
                for k in ["description", "location", "attendees", "conferenceData", "hangoutLink"] {
                    assert!(v[k].is_null(), "{k} in a hold");
                }
                all += &v.to_string();
            }
        }
    }
    for word in ["meet.google", "zoom.us", "teams.microsoft", "0147", "123456789", HEADING] {
        assert!(!all.contains(word), "{word} leaked");
    }
}

// ---- Guests' answers ----------------------------------------------------------------------

#[tokio::test]
async fn a_guest_who_declines_shows_on_the_hub() {
    let e = Env::pair().await;
    e.source("Cust", "google", "customer", "customer").await;
    e.set("write_back", "Cust", "1").await;
    e.poll().await;
    let set = |jane: &str| {
        e.w.lock().unwrap().google.book("booking1", "Intro", &at(5, 15), json!({ "attendees": [own(), guest("jane@x.example", jane)] }));
    };
    set("needsAction");
    e.poll().await;
    assert!(notes(&e, "Intro").ends_with("jane <jane@x.example>"), "{}", notes(&e, "Intro"));
    let held = |e: &Env| e.w.lock().unwrap().customer.busy(true).len();
    assert_eq!(held(&e), 1);
    for (answer, title) in [("declined", "DECLINED: Intro"), ("accepted", "Intro"), ("declined", "DECLINED: Intro"), ("tentative", "Intro")] {
        set(answer);
        let w = e.writes();
        e.poll().await;
        assert_eq!(e.writes(), w + 1, "one write on the hub for {answer}");
        assert!(notes(&e, title).contains(&format!("jane <jane@x.example> ({answer})")));
        assert_eq!(held(&e), 1, "the time stays blocked");
        assert!(e.hub_find(title).unwrap().1.main().unwrap().all("ATTENDEE").all(|a| a.address() == google::ACCOUNT), "guests stay text");
        assert_eq!(e.hub_docs().len(), 1);
    }
    assert_eq!(e.smtp.count(), 0);
    set("declined");
    e.poll().await;
    // Edits on the hub do not carry the title anywhere.
    e.hub_edit("DECLINED: Intro", |c| c.set_category("Mine"));
    at_rest(&e).await;
    let c = e.hub_find("DECLINED: Intro").unwrap().1;
    assert_eq!(c.category(), "Mine");
    let w = e.w.lock().unwrap();
    assert!(!w.log.iter().any(|l| l.contains("/google/") && l.starts_with("PATCH") && l.contains("booking1")));
    assert_eq!(w.google.items["booking1"].1["summary"], "Intro");
    assert!(w.customer.items.values().all(|v| !v.1.to_string().contains("DECLINED")));
}

#[tokio::test]
async fn one_of_two_guests_changes_the_notes_only() {
    let e = Env::pair().await;
    let room = json!({ "email": "room@x.example", "resource": true, "responseStatus": "accepted" });
    let set = |a: &str, b: &str| {
        let list = json!([own(), guest("jane@x.example", a), guest("jo@x.example", b), room]);
        e.w.lock().unwrap().google.book("booking1", "Intro", &at(5, 15), json!({ "attendees": list }));
    };
    set("declined", "accepted");
    e.poll().await;
    let n = notes(&e, "Intro");
    assert!(n.contains("(declined)") && n.contains("jo <jo@x.example> (accepted)"), "{n}");
    set("declined", "declined");
    e.poll().await;
    assert!(e.hub_find("DECLINED: Intro").is_some(), "a room does not count");
    at_rest(&e).await;
}

#[tokio::test]
async fn the_owner_alone_is_nobody_declining() {
    let e = Env::pair().await;
    e.w.lock().unwrap().google.book("booking1", "Alone", &at(5, 15), json!({ "attendees": [own()] }));
    e.w.lock().unwrap().google.book("booking2", "Nobody", &at(6, 15), json!({}));
    // An alias of the owner on the list is the owner.
    e.w.lock().unwrap().google.book("booking3", "Alias", &at(7, 15), json!({ "attendees": [own(), guest(ME2, "declined")] }));
    e.w.lock().unwrap().google.book("booking4", "Tool", &at(8, 15),
        json!({ "organizer": { "email": "boardy@boardy.ai" }, "attendees": [own(), guest("boardy@boardy.ai", "accepted"), guest("jane@x.example", "declined")] }));
    e.poll().await;
    for t in ["Alone", "Nobody", "Alias", "DECLINED: Tool"] {
        assert!(e.hub_find(t).is_some(), "{t}");
    }
}

#[tokio::test]
async fn customers_show_it_too_and_rules_see_the_real_title() {
    for level in ["time_title", "full"] {
        let e = customer(level, 0).await;
        e.set("title_rules", "Cust", r#"[{"pattern":"^Intro$","action":"category","value":"Seen"},{"pattern":"^DECLINED","action":"skip"}]"#).await;
        theirs(&e, "c0000001", "Intro", 5, json!({ "attendees": [own(), guest("jane@x.example", "declined")] }));
        e.poll().await;
        let (_, c) = e.hub_find("DECLINED: Intro").unwrap();
        assert_eq!(c.category(), "Seen");
        assert!(!c.to_ics().contains("jane"), "guests of a customer's event are not copied");
        assert_eq!(e.holds().len(), 1);
        theirs(&e, "c0000001", "Intro", 5, json!({ "attendees": [own(), guest("jane@x.example", "accepted")] }));
        e.poll().await;
        assert!(e.hub_find("Intro").is_some());
        at_rest(&e).await;
    }
    let e = customer("time_only", 0).await;
    theirs(&e, "c0000001", "Intro", 5, json!({ "attendees": [own(), guest("jane@x.example", "declined")] }));
    e.poll().await;
    assert!(!e.hub_docs()[0].to_ics().contains("DECLINED"), "time only says nothing else");
}

#[tokio::test]
async fn microsoft_and_feeds_report_answers() {
    let e = Env::pair().await;
    e.source("Graph", "m365", "customer", "m365").await;
    e.source("Feed", "feed", "customer", "feed").await;
    let set = |answer: &str, mine: bool, n: u64| {
        let t = |h: u32| json!({ "dateTime": format!("{}:00", at(5, h)), "timeZone": "UTC" });
        let org = if mine { "me@ms.example" } else { "boss@ms.example" };
        let a = json!([{ "emailAddress": { "address": "jane@x.example" }, "status": { "response": answer } }]);
        let mut w = e.w.lock().unwrap();
        w.graph.add("m1", json!({ "subject": "Plan", "start": t(15), "end": t(16), "isOrganizer": mine, "organizer": { "emailAddress": { "address": org } }, "attendees": a }));
        let part = answer.to_uppercase();
        let host = if mine { ME } else { "olga@org.example" };
        w.feed = (n, ics("f", "File", 6, 10, &format!("ORGANIZER:mailto:{host}\nATTENDEE;PARTSTAT={part}:mailto:jane@x.example\n")));
    };
    set("accepted", true, 1);
    e.poll().await;
    assert!(e.hub_find("Plan").is_some() && e.hub_find("File").is_some());
    set("declined", true, 2);
    e.poll().await;
    assert!(e.hub_find("DECLINED: Plan").is_some() && e.hub_find("DECLINED: File").is_some());
    // Somebody else's meeting: its organizer still comes.
    set("declined", false, 3);
    e.poll().await;
    assert!(e.hub_find("Plan").is_some() && e.hub_find("File").is_some());
    at_rest(&e).await;
}

// ---- Call information ---------------------------------------------------------------------

#[tokio::test]
async fn the_copy_level_decides_about_calls() {
    let event =
        || json!({ "description": "Secret agenda", "location": "Room 5", "hangoutLink": "https://meet.google.com/abc-defg-hij", "conferenceData": meet() });
    for (level, on, shown) in [("time_title", 1, true), ("time_title", 0, false), ("full", 0, true), ("time_only", 1, false)] {
        let e = customer(level, on).await;
        theirs(&e, "c0000001", "Plan", 5, event());
        e.poll().await;
        let doc = e.hub_docs().remove(0);
        let m = doc.main().unwrap();
        let (n, all) = (m.text("DESCRIPTION"), doc.to_ics());
        if shown {
            assert!(n.ends_with("Call information\nJoin: https://meet.google.com/abc-defg-hij\nPhone: +1 240-555-0147, PIN: 123456789#"), "{level}: {n}");
        } else {
            assert!(!all.contains("meet.google") && !all.contains("0147"), "{level}");
        }
        assert_eq!(all.contains("agenda"), level == "full");
        let place = match (level, shown) {
            ("full", _) => "Room 5",
            (_, true) => "https://meet.google.com/abc-defg-hij",
            _ => "",
        };
        assert_eq!(m.text("LOCATION"), place, "{level}");
        nothing_leaks(&e).await;
        at_rest(&e).await;
        if !shown {
            continue;
        }
        // It follows the source, also away.
        theirs(&e, "c0000001", "Plan", 5, json!({ "location": "https://us02web.zoom.us/j/81234567890?pwd=x" }));
        e.poll().await;
        assert!(!e.hub_docs()[0].to_ics().contains("meet.google"));
        assert_eq!(text(&e, "Plan", "LOCATION"), "https://us02web.zoom.us/j/81234567890?pwd=x");
        assert_eq!(notes(&e, "Plan").contains("Join:"), level != "full", "what the source's own place says is not repeated");
        theirs(&e, "c0000001", "Plan", 5, json!({}));
        e.poll().await;
        assert!(!e.hub_docs()[0].to_ics().contains("zoom"));
        at_rest(&e).await;
    }
}

#[tokio::test]
async fn zoom_in_the_place_and_teams_in_its_own_field() {
    let e = customer("time_title", 1).await;
    e.source("Graph", "m365", "customer", "m365").await;
    e.set("include_call", "Graph", "1").await;
    theirs(&e, "c0000001", "Zoom call", 5, json!({ "location": "Kitchen, https://acme.zoom.us/j/81234567890" }));
    let url = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_x%40thread.v2/0?context=%7b%7d";
    let t = |h: u32| json!({ "dateTime": format!("{}:00", at(6, h)), "timeZone": "UTC" });
    let on = |u: &str| json!({ "subject": "Teams call", "start": t(15), "end": t(16), "onlineMeeting": { "joinUrl": u, "conferenceId": "987654321", "tollNumber": "+1 323-555-0166" }, "body": { "content": "Private" } });
    e.w.lock().unwrap().graph.add("m1", on(url));
    e.poll().await;
    assert_eq!(text(&e, "Zoom call", "LOCATION"), "https://acme.zoom.us/j/81234567890");
    assert_eq!(text(&e, "Teams call", "LOCATION"), url);
    assert!(notes(&e, "Teams call").contains("Phone: +1 323-555-0166, PIN: 987654321#"));
    let all: String = e.hub_docs().iter().map(|c| c.to_ics()).collect();
    assert!(!all.contains("Kitchen") && !all.contains("Private"));
    // Nothing but the link changes.
    e.w.lock().unwrap().graph.add("m1", on(&url.replace("_x", "_y")));
    e.poll().await;
    assert!(text(&e, "Teams call", "LOCATION").contains("_y"));
    at_rest(&e).await;
    nothing_leaks(&e).await;
}

#[tokio::test]
async fn bookings_carry_all_of_it() {
    let e = Env::pair().await;
    e.w.lock().unwrap().google.book(
        "booking1",
        "Intro",
        &at(5, 15),
        json!({ "description": "Hello", "conferenceData": meet(), "attendees": [guest("jane@x.example", "accepted")] }),
    );
    e.poll().await;
    assert_eq!(
        notes(&e, "Intro"),
        "Hello\n\nCall information\nJoin: https://meet.google.com/abc-defg-hij\nPhone: +1 240-555-0147, PIN: 123456789#\n\nGuests: jane <jane@x.example> (accepted)"
    );
    at_rest(&e).await;
}

/// The same meeting on the hub without its link and at the customer's with it.
#[tokio::test]
async fn the_hubs_own_meeting_gets_the_call_quietly() {
    let e = customer("time_title", 1).await;
    // The owner organises and has guests, who must not hear of it.
    let doc = ics(
        "team",
        "Team Meeting",
        5,
        10,
        &format!("DESCRIPTION:Agenda\nORGANIZER:mailto:{ME}\nATTENDEE;PARTSTAT=ACCEPTED:mailto:jane@x.example\nRRULE:FREQ=WEEKLY;COUNT=4\n"),
    );
    e.hub_put("team.ics", &doc);
    e.poll().await;
    e.poll().await;
    let mails = e.smtp.count();
    let same = |x: Value| {
        let mut v = json!({ "iCalUID": "team" });
        v.as_object_mut().unwrap().extend(x.as_object().unwrap().clone());
        theirs(&e, "c0000001", "Team Meeting", 5, v);
    };
    same(json!({ "conferenceData": meet(), "description": "Not ours" }));
    e.poll().await;
    e.poll().await;
    assert_eq!(e.hub_docs().len(), 1);
    assert_eq!(notes(&e, "Team Meeting"), "Agenda\n\nCall information\nJoin: https://meet.google.com/abc-defg-hij\nPhone: +1 240-555-0147, PIN: 123456789#");
    assert_eq!(text(&e, "Team Meeting", "LOCATION"), "https://meet.google.com/abc-defg-hij");
    at_rest(&e).await;
    nothing_leaks(&e).await;
    // Follows a change, keeps the owner's own words.
    e.hub_edit("Team Meeting", |c| {
        let m = c.master_mut().unwrap();
        let n = m.text("DESCRIPTION").replace("Agenda", "New agenda");
        m.set("DESCRIPTION", &n);
    });
    same(json!({ "location": "https://acme.zoom.us/j/81234567890" }));
    e.poll().await;
    e.poll().await;
    let all = e.hub_docs()[0].to_ics();
    assert!(!all.contains("meet.google") && !all.contains("0147"), "{all}");
    assert_eq!(text(&e, "Team Meeting", "LOCATION"), "https://acme.zoom.us/j/81234567890");
    assert!(notes(&e, "Team Meeting").starts_with("New agenda"));
    // The owner takes it out: it stays out.
    e.hub_edit("Team Meeting", |c| {
        let m = c.master_mut().unwrap();
        m.remove("LOCATION");
        m.set("DESCRIPTION", "New agenda");
    });
    at_rest(&e).await;
    assert_eq!(text(&e, "Team Meeting", "LOCATION"), "");
    // Another link brings it back; no link removes it.
    same(json!({ "conferenceData": meet() }));
    e.poll().await;
    assert!(notes(&e, "Team Meeting").contains("0147"));
    same(json!({}));
    e.poll().await;
    e.poll().await;
    assert_eq!((notes(&e, "Team Meeting").as_str(), text(&e, "Team Meeting", "LOCATION").as_str()), ("New agenda", ""));
    at_rest(&e).await;
    assert_eq!(e.smtp.all().iter().skip(mails).filter(|m| m.raw.contains("meet.google") || m.raw.contains("zoom")).count(), 0);
}

#[tokio::test]
async fn adding_a_call_sends_no_mail_and_a_real_change_still_does() {
    let e = customer("time_title", 1).await;
    e.hub_put("t.ics", &ics("team", "Team Meeting", 5, 10, &format!("ORGANIZER:mailto:{ME}\nATTENDEE:mailto:jane@x.example\n")));
    e.poll().await;
    e.poll().await;
    let mails = e.smtp.count();
    theirs(&e, "c0000001", "Team Meeting", 5, json!({ "iCalUID": "team", "conferenceData": meet() }));
    e.poll().await;
    e.poll().await;
    assert!(notes(&e, "Team Meeting").contains("0147"));
    assert_eq!(e.smtp.count(), mails, "no mail for call information");
    // An app that drops what it does not know changes nothing about that.
    e.hub_edit("Team Meeting", |c| c.master_mut().unwrap().remove(call::CALL));
    e.poll().await;
    assert_eq!(e.smtp.count(), mails);
    e.hub_edit("Team Meeting", |c| {
        let m = c.master_mut().unwrap();
        let s = m.start().unwrap().plus(chrono::Duration::hours(1));
        let z = m.end().unwrap().plus(chrono::Duration::hours(1));
        m.set_when("DTSTART", &s);
        m.set_when("DTEND", &z);
    });
    e.poll().await;
    e.poll().await;
    assert_eq!(e.smtp.count(), mails + 1);
    assert!(!e.smtp.all().last().unwrap().ics().contains("meet.google"));
}

#[tokio::test]
async fn an_invitation_gets_the_call_and_answers_stay_clean() {
    let e = customer("time_title", 1).await;
    e.file(&invite("team", "Team Meeting", 5, 9, 0, ME), ME, "m").await;
    theirs(&e, "c0000001", "Team Meeting", 5, json!({ "iCalUID": "team", "conferenceData": meet() }));
    e.poll().await;
    e.poll().await;
    assert_eq!(e.hub_docs().len(), 1);
    assert!(notes(&e, "Team Meeting").contains("PIN: 123456789#"));
    assert_eq!(e.smtp.count(), 0);
    e.answer("Team Meeting", ME, "ACCEPTED");
    at_rest(&e).await;
    assert_eq!(e.smtp.count(), 1);
    assert!(!e.smtp.all()[0].raw.contains("meet.google") && !e.smtp.all()[0].ics().contains("meet.google"));
    // An update from the organizer keeps it, and a link of its own replaces it.
    e.file(&invite("team", "Team Meeting", 5, 11, 1, ME), ME, "m2").await;
    e.poll().await;
    assert!(notes(&e, "Team Meeting").contains("0147"));
    let own = invite("team", "Team Meeting", 5, 11, 2, ME).replace("SEQUENCE", "LOCATION:https://acme.zoom.us/j/81234567890\r\nSEQUENCE");
    e.file(&own, ME, "m3").await;
    e.poll().await;
    assert!(!e.hub_docs()[0].to_ics().contains("0147"));
    at_rest(&e).await;
    nothing_leaks(&e).await;
}

#[tokio::test]
async fn a_source_that_may_not_say_it_lends_nothing() {
    for (level, on) in [("time_title", 0), ("time_only", 1)] {
        let e = customer(level, on).await;
        e.hub_put("t.ics", &ics("team", "Team Meeting", 5, 10, ""));
        theirs(&e, "c0000001", "Team Meeting", 5, json!({ "iCalUID": "team", "conferenceData": meet() }));
        e.poll().await;
        at_rest(&e).await;
        assert!(!e.hub_docs()[0].to_ics().contains("meet.google"));
        // Switched on later, as the console does it.
        e.set("copy_level", "Cust", "time_title").await;
        e.set("include_call", "Cust", "1").await;
        sqlx::query("UPDATE source_state SET sync_marker = NULL WHERE source_id = 'Cust'").execute(&e.e.db.pool).await.unwrap();
        e.poll().await;
        e.poll().await;
        assert!(notes(&e, "Team Meeting").contains("0147"));
        // And with the source goes what it lent.
        e.set("removing", "Cust", "1").await;
        e.e.db.mark_all_dirty().await.unwrap();
        e.settle().await;
        assert!(!e.hub_docs()[0].to_ics().contains("meet.google"));
    }
}

#[tokio::test]
async fn a_crash_after_the_write_adds_nothing_twice() {
    let mut e = customer("time_title", 1).await;
    e.hub_put("t.ics", &ics("team", "Team Meeting", 5, 10, "DESCRIPTION:Agenda\n"));
    theirs(&e, "c0000001", "Team Meeting", 5, json!({ "iCalUID": "team", "conferenceData": meet() }));
    e.poll().await;
    e.poll().await;
    let want = notes(&e, "Team Meeting");
    // The write reached the hub, the database never learned of it.
    sqlx::query("UPDATE events SET call_added = '', dirty = 1 WHERE origin = 'hub'").execute(&e.e.db.pool).await.unwrap();
    sqlx::query("UPDATE links SET remote_version = 'old' WHERE source_id = 'hub'").execute(&e.e.db.pool).await.unwrap();
    e.restart().await;
    e.poll().await;
    e.poll().await;
    assert_eq!(notes(&e, "Team Meeting"), want);
    at_rest(&e).await;
}

// ---- Reading texts ------------------------------------------------------------------------

fn read(place: &str, notes: &str) -> Call {
    let mut c = Comp::new("VEVENT");
    c.set("LOCATION", place);
    c.set("DESCRIPTION", notes);
    call::of(&c)
}

#[test]
fn the_usual_invitations_are_understood() {
    let c = read("", "Join Zoom Meeting\nhttps://us02web.zoom.us/j/81234567890?pwd=abc.1\n\nMeeting ID: 812 3456 7890\nPasscode: 445566\n\n---\n\nOne tap mobile\n+13015550115,,81234567890#,,,,*445566# US\n\nDial by your location\n");
    assert_eq!(c.link, "https://us02web.zoom.us/j/81234567890?pwd=abc.1");
    assert_eq!((c.id.as_str(), c.passcode.as_str()), ("812 3456 7890", "445566"));
    assert_eq!(c.phones, [("+13015550115".to_string(), "81234567890#".to_string())]);

    let c = read("Microsoft Teams Meeting", "Join the meeting now <https://teams.microsoft.com/l/meetup-join/19%3ax/0?context=%7b%7d>\nMeeting ID: 234 567 890 12\nPasscode: aB3dE9\nDial in by phone\n+1 323-555-0166,,987654321# United States\n");
    assert_eq!(c.link, "https://teams.microsoft.com/l/meetup-join/19%3ax/0?context=%7b%7d");
    assert_eq!((c.id.as_str(), c.passcode.as_str(), c.phones.len()), ("234 567 890 12", "aB3dE9", 1));

    let c = read("", "<p>Video call: <a href=\"https://meet.google.com/abc-defg-hij\">join</a></p><p>Or dial: (US) +1 240-555-0147 PIN: 123 456 789#</p>");
    assert_eq!(c.link, "https://meet.google.com/abc-defg-hij");
    assert_eq!(c.phones[0].1, "123 456 789#");

    let c = read("https://acme.webex.com/acme/j.php?MTID=m1", "Meeting number (access code): 2550 123 4567\nMeeting password: Pw12345");
    assert_eq!((c.id.as_str(), c.passcode.as_str()), ("2550 123 4567", "Pw12345"));

    let safe = "https://nam02.safelinks.protection.outlook.com/?url=https%3A%2F%2Facme.zoom.us%2Fj%2F81234567890&data=05";
    assert_eq!(read(safe, "").link, "https://acme.zoom.us/j/81234567890");
}

#[test]
fn other_texts_are_left_alone() {
    for (p, n) in [
        ("Room 5", "Call me at +1 301 555 0100, PIN: 1234"),
        ("", "Password: hunter2, see https://docs.example.com/zoom.us/j/1"),
        ("https://zoom.us/pricing", "Meeting ID: 812 3456 7890"),
        ("https://evilzoom.us.example/j/1", ""),
        ("https://notzoom.us/j/81234567890", ""),
        ("", "https://meet.google.com/"),
    ] {
        assert!(read(p, n).is_empty(), "{p} {n}: {:?}", read(p, n));
    }
    let c = read("https://acme.zoom.us/j/1234567890", "The wifi password: hunter2\nPassword: hunter3");
    assert_eq!(c.passcode, "", "not known to belong to the call");
}

#[test]
fn calendar_files_have_fields_for_it() {
    for (line, link, phones) in [
        ("X-GOOGLE-CONFERENCE:https://meet.google.com/abc-defg-hij", "https://meet.google.com/abc-defg-hij", 0),
        ("X-MICROSOFT-SKYPETEAMSMEETINGURL:https://teams.microsoft.com/l/meetup-join/x", "https://teams.microsoft.com/l/meetup-join/x", 0),
        (
            "CONFERENCE;VALUE=URI;FEATURE=VIDEO:https://video.example/r/1\nCONFERENCE;VALUE=URI;FEATURE=PHONE:tel:+12405550147,,123#",
            "https://video.example/r/1",
            1,
        ),
        ("URL:https://acme.zoom.us/j/81234567890", "https://acme.zoom.us/j/81234567890", 0),
        ("URL:https://www.example.com/event/7", "", 0),
    ] {
        let c = call::of_main(&Cal::parse(&ics("a", "A", 3, 10, &format!("{line}\n"))).unwrap().normalize());
        assert_eq!((c.link.as_str(), c.phones.len()), (link, phones), "{line}");
        assert_eq!(Call::parse(&c.text()), c);
    }
}

#[test]
fn what_is_added_comes_off_again() {
    let c = Call {
        link: "https://acme.zoom.us/j/1234567890".into(),
        id: "123 456 7890".into(),
        passcode: "445566".into(),
        phones: vec![("+1 240-555-0147".into(), "123#".into())],
    };
    for (place, notes) in [("", ""), ("", "Agenda"), ("Room 5", "Line 1\n\nLine 2")] {
        let extra = [("LOCATION", place), ("DESCRIPTION", notes)]
            .iter()
            .filter(|x| !x.1.is_empty())
            .map(|x| format!("{}:{}\n", x.0, x.1.replace('\n', "\\n")))
            .collect::<String>();
        let before = Cal::parse(&ics("a", "A", 3, 10, &extra)).unwrap().normalize();
        let mut cal = before.clone();
        call::lend(&mut cal, &c);
        assert_eq!(call::of_main(&cal), c);
        let mut twice = cal.clone();
        call::lend(&mut twice, &c);
        assert_eq!(twice, cal, "nothing is said twice");
        call::take_back(&mut cal, &c.text());
        assert_eq!(cal.full_fp(), before.full_fp(), "{place} {notes}");
    }
}

/// A database of 0.1.4: existing sources keep the switch off, and everything is read once more.
#[tokio::test]
async fn the_upgrade_reads_everything_again() {
    let mut e = customer("full", 0).await;
    e.w.lock().unwrap().google.book("booking1", "Intro", &at(5, 15), json!({ "conferenceData": meet(), "attendees": [guest("jane@x.example", "declined")] }));
    theirs(&e, "c0000001", "Plan", 6, json!({ "conferenceData": meet() }));
    e.poll().await;
    for v in e.events().await {
        let old: Vec<&str> = v.ics.lines().filter(|l| !l.contains("X-CALMIRROR-DECLINED") && !l.contains("X-CALMIRROR-CALL")).collect();
        let old = old.join("\r\n").replace(";X-ANSWER=DECLINED", "") + "\r\n";
        assert_ne!(old.trim(), v.ics.trim());
        sqlx::query("UPDATE events SET ics = $1 WHERE id = $2").bind(old).bind(&v.id).execute(&e.e.db.pool).await.unwrap();
    }
    for q in ["ALTER TABLE sources DROP COLUMN include_call", "ALTER TABLE events DROP COLUMN call_added", "DELETE FROM _sqlx_migrations WHERE version = 5"] {
        sqlx::query(q).execute(&e.e.db.pool).await.unwrap();
    }
    e.restart().await;
    assert!(e.e.db.sources().await.unwrap().iter().all(|s| s.include_call == 0));
    e.poll().await;
    for v in e.events().await {
        assert!(v.ics.contains("X-CALMIRROR-CALL"), "{}", v.summary);
    }
    assert!(e.hub_find("DECLINED: Intro").is_some());
    assert!(!e.had("Booking changed").await && !e.had("Customer event changed").await, "the upgrade is nobody's change");
    at_rest(&e).await;
}
