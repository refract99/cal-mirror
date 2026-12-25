//! Invitations that Google owns: answered on the hub, sent by Google.
mod common;
use cal_mirror::db::now;
use common::google::ACCOUNT;
use common::*;
use serde_json::json;

const THREE: [(&str, &str, &str); 3] = [("ACCEPTED", "accepted", "Accepted"), ("TENTATIVE", "tentative", "Tentative"), ("DECLINED", "declined", "Declined")];

fn at(n: i64, t: &str) -> String {
    format!("{}T{t}", (chrono::Utc::now().date_naive() + chrono::Duration::days(n)).format("%Y-%m-%d"))
}

/// (answer, sent from, answered on, delivery, attempts), oldest first.
async fn replies(e: &Env) -> Vec<(String, String, String, String, i64)> {
    sqlx::query_as("SELECT answer, from_identity, answered_on, delivery, attempts FROM replies ORDER BY id").fetch_all(&e.e.db.pool).await.unwrap()
}
async fn state(e: &Env) -> String {
    sqlx::query_scalar("SELECT state FROM invitations").fetch_one(&e.e.db.pool).await.unwrap()
}
/// Answers written to Google, counted by the server.
fn told(e: &Env) -> usize {
    e.w.lock().unwrap().log.iter().filter(|l| l.starts_with("PATCH ")).count()
}
fn there(e: &Env, id: &str) -> String {
    e.w.lock().unwrap().google.answer_of(id)
}
fn here(e: &Env, title: &str) -> String {
    e.hub_find(title).unwrap_or_else(|| panic!("{title} is not on the hub")).1.main().unwrap().partstat(ACCOUNT).unwrap()
}
async fn asked(extra: serde_json::Value) -> Env {
    let e = Env::pair().await;
    e.w.lock().unwrap().google.invite("giq100", "Q1 planning", &at(5, "15:00"), "needsAction", extra);
    e.poll().await;
    e
}
/// Nothing more happens, however often everything runs, and no mail was ever sent.
async fn at_rest(e: &Env) {
    let before = (e.writes(), replies(e).await, e.activity().await, state(e).await);
    e.poll().await;
    e.poll().await;
    e.e.sweep().await.unwrap();
    assert_eq!((e.writes(), replies(e).await, e.activity().await, state(e).await), before);
    assert_eq!(e.compare().await, 0);
    assert_eq!((e.writes(), replies(e).await), (before.0, before.1));
    no_mail(e).await;
}
async fn no_mail(e: &Env) {
    assert_eq!(e.smtp.count(), 0);
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM outbox WHERE kind <> 'alert'").fetch_one(&e.e.db.pool).await.unwrap();
    assert_eq!(kept, 0, "nothing for the mail path to find");
}

#[tokio::test]
async fn it_arrives_as_an_unanswered_invitation() {
    let e = asked(json!({ "description": "Agenda", "organizer": { "email": "boardy@boardy.ai" } })).await;
    let c = e.hub_find("Q1 planning").unwrap().1;
    let m = c.main().unwrap();
    assert_eq!(m.partstat(ACCOUNT).as_deref(), Some("needs-action"));
    assert_eq!((c.organizer(), m.all("ATTENDEE").count()), ("boardy@boardy.ai".into(), 1), "other guests stay text");
    assert!(m.text("DESCRIPTION").contains("third@org.example"));
    assert_eq!(c.category(), "Boardy", "category rules still apply");
    assert_eq!(state(&e).await, "awaiting");
    let ev = e.events().await.remove(0);
    assert_eq!((ev.origin.as_str(), ev.owner_status.as_str()), ("google", "needs-action"));
    assert!(e.holds().is_empty());
    at_rest(&e).await;
}

#[tokio::test]
async fn the_owners_own_bookings_are_no_invitations() {
    let e = Env::pair().await;
    let me = json!({ "email": ACCOUNT, "self": true, "responseStatus": "accepted" });
    e.w.lock().unwrap().google.book(
        "book100",
        "Intro",
        &at(4, "15:00"),
        json!({ "organizer": { "email": ACCOUNT, "self": true }, "attendees": [me, { "email": "x@y.example" }] }),
    );
    e.poll().await;
    let c = e.hub_find("Intro").unwrap().1;
    assert_eq!((c.main().unwrap().all("ATTENDEE").count(), c.organizer().as_str()), (0, ""));
    assert_eq!(e.e.db.count("SELECT COUNT(*) FROM invitations WHERE filed_at > $1", &[0]).await.unwrap(), 0);
}

// Requested tests 1, 4 and 5.
#[tokio::test]
async fn an_answer_on_the_hub_reaches_google_once() {
    for (hub, google, word) in THREE {
        let e = asked(json!({})).await;
        e.answer("Q1 planning", ACCOUNT, hub);
        e.poll().await;
        assert_eq!((there(&e, "giq100").as_str(), told(&e)), (google, 1));
        assert_eq!(replies(&e).await, [(word.into(), ACCOUNT.into(), "Unknown".into(), "sent".into(), 1)]);
        assert_eq!(state(&e).await, "answered");
        assert_eq!(e.activity().await.iter().filter(|a| a.starts_with("Reply sent")).count(), 1);
        at_rest(&e).await;
        assert_eq!(told(&e), 1, "the echo writes nothing");
        assert_eq!(here(&e, "Q1 planning"), google, "a declined one stays on the hub");
        let guests = e.w.lock().unwrap().google.items["giq100"].1["attendees"].as_array().unwrap().len();
        assert_eq!(guests, 3);
    }
}

#[tokio::test]
async fn every_change_of_mind_is_one_write() {
    let e = asked(json!({})).await;
    for (n, (hub, google, _)) in THREE.iter().chain(&THREE).enumerate() {
        e.answer("Q1 planning", ACCOUNT, hub);
        e.poll().await;
        assert_eq!((there(&e, "giq100").as_str(), told(&e), replies(&e).await.len()), (*google, n + 1, n + 1));
    }
    at_rest(&e).await;
}

// Requested tests 2 and 5.
#[tokio::test]
async fn an_answer_in_google_calendar_reaches_the_hub() {
    for (_, google, word) in THREE {
        let e = asked(json!({})).await;
        e.w.lock().unwrap().google.respond("giq100", google);
        e.poll().await;
        assert_eq!(here(&e, "Q1 planning"), google);
        assert_eq!((state(&e).await.as_str(), told(&e)), ("answered", 0));
        assert_eq!(replies(&e).await, [(word.into(), ACCOUNT.into(), "Google Calendar".into(), "sent".into(), 0)]);
        at_rest(&e).await;
        assert_eq!(told(&e), 0);
    }
}

#[tokio::test]
async fn answered_before_it_was_first_read() {
    let e = Env::pair().await;
    e.w.lock().unwrap().google.invite("giq100", "Yes", &at(5, "15:00"), "accepted", json!({}));
    e.w.lock().unwrap().google.invite("giq101", "No", &at(6, "15:00"), "declined", json!({}));
    e.poll().await;
    assert_eq!((here(&e, "Yes").as_str(), state(&e).await.as_str()), ("accepted", "answered"));
    assert!(e.hub_find("No").is_none(), "as before, declined events are not copied");
    assert!(replies(&e).await.is_empty(), "not a change");
    at_rest(&e).await;
}

// Requested test 3.
#[tokio::test]
async fn a_time_change_is_reverted_and_the_answer_kept() {
    for together in [true, false] {
        let e = asked(json!({})).await;
        let was = e.hub_find("Q1 planning").unwrap().1.time_fp();
        if !together {
            e.answer("Q1 planning", ACCOUNT, "ACCEPTED");
            e.poll().await;
        }
        e.hub_edit("Q1 planning", |c| {
            let m = c.master_mut().unwrap();
            let (a, z) = (m.start().unwrap().plus(chrono::Duration::hours(2)), m.end().unwrap().plus(chrono::Duration::hours(2)));
            m.set_when("DTSTART", &a);
            m.set_when("DTEND", &z);
            m.attendee_mut(ACCOUNT).unwrap().set_param("PARTSTAT", "ACCEPTED");
        });
        e.poll().await;
        assert_eq!(e.hub_find("Q1 planning").unwrap().1.time_fp(), was);
        assert_eq!((here(&e, "Q1 planning").as_str(), there(&e, "giq100").as_str(), told(&e)), ("accepted", "accepted", 1));
        assert!(e.had("Edit reverted").await);
        at_rest(&e).await;
    }
}

#[tokio::test]
async fn a_deleted_copy_comes_back_with_its_answer() {
    let e = asked(json!({})).await;
    e.answer("Q1 planning", ACCOUNT, "TENTATIVE");
    e.poll().await;
    e.hub_delete("Q1 planning");
    e.poll().await;
    assert_eq!((here(&e, "Q1 planning").as_str(), told(&e)), ("tentative", 1));
    at_rest(&e).await;
}

#[tokio::test]
async fn failures_follow_the_reply_schedule() {
    let e = asked(json!({})).await;
    e.answer("Q1 planning", ACCOUNT, "ACCEPTED");
    e.poll_one("hub").await.unwrap();
    e.w.lock().unwrap().down.insert("/google/");
    for (n, minutes) in [Some(1), Some(5), Some(15), Some(60), None].into_iter().enumerate() {
        e.due().await;
        e.e.answer_due().await.unwrap();
        let next: Option<i64> = sqlx::query_scalar("SELECT next_at FROM google_answers").fetch_one(&e.e.db.pool).await.unwrap();
        let wait = next.map(|t| (t - now() + 30) / 60);
        assert_eq!(wait, minutes, "after try {}", n + 1);
        let r = replies(&e).await.remove(0);
        assert_eq!((r.3.as_str(), r.4), (if minutes.is_some() { "failed_retrying" } else { "failed" }, n as i64 + 1));
        e.e.answer_due().await.unwrap();
        assert_eq!(replies(&e).await[0].4, n as i64 + 1, "not before its time");
    }
    e.e.check_alerts().await.unwrap();
    assert!(e.e.db.open_alerts().await.unwrap().iter().any(|a| a.kind == "reply_failed"));
    // Given up: the hub keeps the answer, and comparing does not start the tries again.
    e.w.lock().unwrap().down.clear();
    e.w.lock().unwrap().log.clear();
    e.compare().await;
    assert_eq!((here(&e, "Q1 planning").as_str(), told(&e)), ("accepted", 0));
    // Answering once more does.
    sqlx::query("UPDATE replies SET created_at = created_at - 60").execute(&e.e.db.pool).await.unwrap();
    e.answer("Q1 planning", ACCOUNT, "TENTATIVE");
    e.poll().await;
    assert_eq!((there(&e, "giq100").as_str(), told(&e)), ("tentative", 1));
    e.e.check_alerts().await.unwrap();
    assert!(e.e.db.open_alerts().await.unwrap().is_empty());
    no_answers_mailed(&e).await;
}
/// Alerts are mail; answers are not.
async fn no_answers_mailed(e: &Env) {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM outbox WHERE kind <> 'alert'").fetch_one(&e.e.db.pool).await.unwrap();
    assert_eq!(n, 0);
    assert!(e.smtp.all().iter().all(|m| m.header("Subject").starts_with("cal-mirror:")));
}

#[tokio::test]
async fn a_lost_confirmation_or_a_crash_does_not_write_twice() {
    for restart in [false, true] {
        let mut e = asked(json!({})).await;
        e.answer("Q1 planning", ACCOUNT, "ACCEPTED");
        e.poll_one("hub").await.unwrap();
        e.w.lock().unwrap().lose_answer = Some(0);
        e.e.answer_due().await.unwrap();
        assert_eq!((there(&e, "giq100").as_str(), replies(&e).await[0].3.as_str()), ("accepted", "failed_retrying"));
        if restart {
            e.restart().await;
        }
        e.poll().await;
        assert_eq!((told(&e), replies(&e).await.len(), replies(&e).await[0].3.as_str()), (1, 1, "sent"));
        at_rest(&e).await;
    }
}

#[tokio::test]
async fn only_the_last_of_several_unsent_answers_goes_out() {
    let e = asked(json!({})).await;
    e.w.lock().unwrap().down.insert("/google/");
    for a in ["ACCEPTED", "DECLINED", "TENTATIVE"] {
        e.answer("Q1 planning", ACCOUNT, a);
        e.poll_one("hub").await.unwrap();
        e.e.answer_due().await.unwrap();
    }
    e.w.lock().unwrap().down.clear();
    e.w.lock().unwrap().log.clear();
    e.poll().await;
    assert_eq!((there(&e, "giq100").as_str(), told(&e)), ("tentative", 1));
    let r = replies(&e).await;
    assert_eq!((r.len(), r[0].0.as_str(), r[0].3.as_str()), (1, "Tentative", "sent"));
    at_rest(&e).await;
}

#[tokio::test]
async fn an_answer_given_in_google_meanwhile_wins() {
    let e = asked(json!({})).await;
    e.answer("Q1 planning", ACCOUNT, "ACCEPTED");
    e.poll_one("hub").await.unwrap();
    e.w.lock().unwrap().google.respond("giq100", "declined");
    e.poll().await;
    assert_eq!((there(&e, "giq100").as_str(), here(&e, "Q1 planning").as_str(), told(&e)), ("declined", "declined", 0));
    let r = replies(&e).await;
    assert_eq!((r.len(), r[0].2.as_str()), (1, "Google Calendar"));
    at_rest(&e).await;
}

#[tokio::test]
async fn the_organizer_moves_or_cancels() {
    let e = asked(json!({})).await;
    e.answer("Q1 planning", ACCOUNT, "ACCEPTED");
    e.poll().await;
    // Google asks again after a move.
    e.w.lock().unwrap().google.invite("giq100", "Q1 planning", &at(7, "16:00"), "needsAction", json!({}));
    e.poll().await;
    assert_eq!((here(&e, "Q1 planning").as_str(), state(&e).await.as_str()), ("needs-action", "awaiting"));
    assert_eq!((replies(&e).await.len(), told(&e)), (1, 1));
    at_rest(&e).await;
    // An answer still waiting goes with the meeting.
    e.answer("Q1 planning", ACCOUNT, "TENTATIVE");
    e.poll_one("hub").await.unwrap();
    e.w.lock().unwrap().google.cancel("giq100");
    e.poll().await;
    assert!(e.hub_docs().is_empty());
    assert_eq!((state(&e).await.as_str(), told(&e), replies(&e).await.len()), ("cancelled", 1, 1));
    no_mail(&e).await;
}

#[tokio::test]
async fn paused_means_the_answer_waits() {
    let e = asked(json!({})).await;
    e.answer("Q1 planning", ACCOUNT, "ACCEPTED");
    e.poll_one("hub").await.unwrap();
    e.e.db.set("paused", "1").await.unwrap();
    e.settle().await;
    assert_eq!((told(&e), replies(&e).await[0].3.as_str()), (0, "queued"));
    e.e.db.set("paused", "0").await.unwrap();
    e.poll().await;
    assert_eq!((told(&e), replies(&e).await[0].3.as_str()), (1, "sent"));
    at_rest(&e).await;
}

#[tokio::test]
async fn a_series_and_one_of_its_occurrences() {
    let day = at(5, "15:00");
    let e = asked(json!({ "recurrence": ["RRULE:FREQ=WEEKLY;COUNT=4"] })).await;
    e.answer("Q1 planning", ACCOUNT, "ACCEPTED");
    e.poll().await;
    assert_eq!((there(&e, "giq100").as_str(), told(&e)), ("accepted", 1));
    at_rest(&e).await;
    // The second week is declined on the hub, the third in Google Calendar.
    let slot = e.hub_find("Q1 planning").unwrap().1.occurrences(None, None, 10).0.iter().map(|o| o.slot).collect::<Vec<_>>();
    let id = |n: usize| format!("giq100_{}", slot[n].format("%Y%m%dT%H%M%SZ"));
    e.hub_edit("Q1 planning", |c| {
        let mut o = cal_mirror::itip::occurrence(c, slot[1]).unwrap();
        o.attendee_mut(ACCOUNT).unwrap().set_param("PARTSTAT", "DECLINED");
        c.0.comps.push(o);
    });
    e.poll().await;
    assert_eq!((there(&e, &id(1)).as_str(), there(&e, "giq100").as_str(), told(&e)), ("declined", "accepted", 2), "from {day}");
    at_rest(&e).await;
    e.w.lock().unwrap().google.respond(&id(2), "declined");
    e.poll().await;
    let c = e.hub_find("Q1 planning").unwrap().1;
    let on = |n: usize| c.at(Some(slot[n])).and_then(|o| o.partstat(ACCOUNT));
    assert_eq!((on(1).as_deref(), on(2).as_deref(), c.main().unwrap().partstat(ACCOUNT).as_deref()), (Some("declined"), Some("declined"), Some("accepted")));
    assert_eq!(c.occurrences(None, None, 10).0.len(), 4);
    let r = replies(&e).await;
    assert_eq!((told(&e), r.len(), r[2].2.as_str(), state(&e).await.as_str()), (2, 3, "Google Calendar", "answered"));
    at_rest(&e).await;
    // Another answer to the series is one write and leaves those two as they are.
    e.hub_edit("Q1 planning", |c| c.master_mut().unwrap().attendee_mut(ACCOUNT).unwrap().set_param("PARTSTAT", "TENTATIVE"));
    e.poll().await;
    assert_eq!((there(&e, "giq100").as_str(), there(&e, &id(1)).as_str(), told(&e), replies(&e).await.len()), ("tentative", "declined", 3, 4));
    at_rest(&e).await;
}

#[tokio::test]
async fn bookings_from_before_this_version_become_answerable() {
    let e = asked(json!({})).await;
    // As the earlier version left it: no invitation, and guests without answers.
    for q in ["DELETE FROM invitations", "UPDATE events SET ics = REPLACE(ics, ';PARTSTAT=NEEDS-ACTION', ''), owner_status = ''"] {
        sqlx::query(q).execute(&e.e.db.pool).await.unwrap();
    }
    e.w.lock().unwrap().google.respond("giq100", "accepted");
    e.compare().await;
    assert_eq!((state(&e).await.as_str(), here(&e, "Q1 planning").as_str()), ("answered", "accepted"));
    assert!(replies(&e).await.is_empty(), "nobody knows when that was answered");
    at_rest(&e).await;
}

#[tokio::test]
async fn declined_ones_free_the_time_on_customer_calendars() {
    let e = asked(json!({})).await;
    e.source("Bolt", "google", "customer", "customer").await;
    e.set("write_back", "Bolt", "1").await;
    e.poll().await;
    e.e.sweep().await.unwrap();
    let held = |e: &Env| e.w.lock().unwrap().customer.live().len();
    assert_eq!(held(&e), 1);
    e.answer("Q1 planning", ACCOUNT, "DECLINED");
    e.poll().await;
    assert_eq!((held(&e), here(&e, "Q1 planning").as_str()), (0, "declined"));
}

// Requested test 6.
#[tokio::test]
async fn agents_cannot_file_for_the_google_address() {
    let e = Env::pair().await;
    assert_eq!(e.file(&invite("x1", "Meet", 5, 9, 0, ACCOUNT), ACCOUNT, "m1").await, "refused");
    assert!(!e.e.identities().contains(&ACCOUNT.to_string()));
    assert!(e.hub_docs().is_empty());
    assert_eq!(e.e.db.count("SELECT COUNT(*) FROM invitations WHERE filed_at > $1", &[0]).await.unwrap(), 0);
}
