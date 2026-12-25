//! Replies, organising, proposals and alerts.
mod common;
use cal_mirror::ics::Cal;
use common::*;
use std::sync::atomic::Ordering;

fn status(c: &Cal, who: &str) -> String {
    c.main().unwrap().partstat(who).unwrap()
}

#[tokio::test]
async fn an_answer_sends_one_reply_from_the_invited_address() {
    let e = Env::pair().await;
    assert_eq!(e.file(&invite("i", "Meet, greet; äöü", 5, 9, 0, ME2), ME2, "m").await, "created");
    let (_, c) = e.hub_find("Meet, greet; äöü").unwrap();
    assert_eq!(status(&c, ME2), "needs-action");
    assert_eq!(c.category(), "Two", "the identity's own category when no rule matches");
    e.poll().await;
    assert_eq!(e.holds().len(), 1);
    assert_eq!(e.smtp.count(), 0);
    e.hub_edit("Meet, greet; äöü", |c| {
        c.0.set("PRODID", "-//Mozilla.org/NONSGML Mozilla Calendar V1.1//EN");
        c.master_mut().unwrap().attendee_mut(ME2).unwrap().set_param("PARTSTAT", "ACCEPTED");
    });
    e.poll().await;
    e.poll().await;
    let got = e.smtp.all();
    assert_eq!(got.len(), 1);
    let m = &got[0];
    assert_eq!((m.user.as_str(), m.from.as_str(), m.to.as_str()), ("u2", ME2, "olga@org.example"));
    let r = Cal::parse(&m.ics()).unwrap();
    assert_eq!(r.method(), "REPLY");
    let ev = r.main().unwrap();
    assert_eq!((ev.text("UID"), ev.all("ATTENDEE").count()), ("i", 1));
    assert_eq!(status(&r, ME2), "accepted");
    assert_eq!(ev.prop("ORGANIZER").unwrap().address(), "olga@org.example");
    assert!(m.raw.contains("method=REPLY"));
    let (ans, app, del): (String, String, String) = sqlx::query_as("SELECT answer, answered_on, delivery FROM replies").fetch_one(&e.e.db.pool).await.unwrap();
    assert_eq!((ans.as_str(), app.as_str(), del.as_str()), ("Accepted", "Thunderbird", "sent"));
    // Declining frees the time, and tells the organizer once.
    e.answer("Meet, greet; äöü", ME2, "DECLINED");
    e.poll().await;
    assert_eq!(e.smtp.count(), 2);
    assert!(e.holds().is_empty());
    assert_eq!(e.compare().await, 0);
    // With the setting off, the first identity sends.
    e.e.db.set("reply_from_invited", "0").await.unwrap();
    e.answer("Meet, greet; äöü", ME2, "TENTATIVE");
    e.poll().await;
    assert_eq!(e.smtp.all()[2].from, ME);
    assert_eq!(e.holds().len(), 1);
}

#[tokio::test]
async fn unanswered_invitations_block_time_only_when_asked_to() {
    let e = Env::pair().await;
    e.e.db.set("unanswered_block", "0").await.unwrap();
    e.file(&invite("i", "Meet", 5, 9, 0, ME), ME, "m").await;
    e.poll().await;
    assert!(e.holds().is_empty());
    e.answer("Meet", ME, "TENTATIVE");
    e.poll().await;
    assert_eq!(e.holds().len(), 1);
}

#[tokio::test]
async fn the_organizer_owns_everything_but_the_answer() {
    let e = Env::pair().await;
    e.file(&invite("i", "Meet", 5, 9, 0, ME), ME, "m").await;
    e.poll().await;
    let before = e.hub_find("Meet").unwrap().1;
    e.hub_edit("Meet", |c| {
        let m = c.master_mut().unwrap();
        let s = m.start().unwrap().plus(chrono::Duration::minutes(30));
        m.set_when("DTSTART", &s);
        m.set("SUMMARY", "My name");
        m.attendee_mut(ME).unwrap().set_param("PARTSTAT", "ACCEPTED");
        c.set_category("Clients");
    });
    e.poll().await;
    let after = e.hub_find("Meet").expect("the title is back").1;
    assert_eq!(after.time_fp(), before.time_fp());
    assert_eq!((status(&after, ME).as_str(), after.category().as_str()), ("accepted", "Clients"));
    assert_eq!(e.smtp.count(), 1);
    assert!(e.had("Edit reverted").await);
}

#[tokio::test]
async fn one_occurrence_of_a_series_can_be_declined() {
    let e = Env::pair().await;
    e.file(&invite("i", "Weekly", 5, 9, 0, ME).replace("SEQUENCE:0", "SEQUENCE:0\r\nRRULE:FREQ=WEEKLY;COUNT=4"), ME, "m").await;
    e.poll().await;
    e.answer("Weekly", ME, "ACCEPTED");
    e.poll().await;
    assert_eq!(e.w.lock().unwrap().google.busy(true).len(), 4);
    e.hub_edit("Weekly", |c| {
        let slot = c.occurrences(None, None, 10).0[1].slot;
        let mut o = cal_mirror::itip::occurrence(c, slot).unwrap();
        o.attendee_mut(ME).unwrap().set_param("PARTSTAT", "DECLINED");
        c.0.comps.push(o);
    });
    e.poll().await;
    assert_eq!(e.w.lock().unwrap().google.busy(true).len(), 3);
    let got = e.smtp.all();
    assert_eq!(got.len(), 2);
    let r = Cal::parse(&got[1].ics()).unwrap();
    assert!(r.events().next().unwrap().rid().is_some());
    assert_eq!(status(&r, ME), "declined");
    assert_eq!(e.compare().await, 0);
}

#[tokio::test]
async fn two_hundred_status_changes_send_two_hundred_replies() {
    let mut e = Env::pair().await;
    let names: Vec<String> = (0..20).map(|i| format!("Meeting {i}")).collect();
    for (i, n) in names.iter().enumerate() {
        e.file(&invite(&format!("i{i}"), n, 3 + i as i64, 9, 0, ME), ME, &format!("m{i}")).await;
    }
    e.poll().await;
    for round in 0..10 {
        for n in &names {
            e.answer(n, ME, ["ACCEPTED", "TENTATIVE", "DECLINED"][round % 3]);
        }
        // Failures and restarts on the way must neither lose nor repeat a reply.
        e.smtp.down.store(round % 4 == 1, Ordering::SeqCst);
        if round % 3 == 2 {
            e.w.lock().unwrap().lose_answer = Some(3);
            let _ = e.poll_one("hub").await;
            e.restart().await;
        }
        e.poll().await;
    }
    e.smtp.down.store(false, Ordering::SeqCst);
    e.poll().await;
    assert_eq!(e.smtp.count(), 200);
    let mut ids: Vec<String> = e.smtp.all().iter().map(|m| m.header("Message-ID")).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 200);
    assert_eq!(e.compare().await, 0);
}

#[tokio::test]
async fn failed_mail_is_retried_then_given_up_with_an_alert() {
    let e = Env::pair().await;
    e.smtp.down.store(true, Ordering::SeqCst);
    for (i, n) in ["One", "Two"].iter().enumerate() {
        e.file(&invite(n, n, 5, 9, 0, ME), ME, &format!("m{i}")).await;
    }
    e.poll().await;
    e.answer("One", ME, "ACCEPTED");
    e.poll().await;
    let state = || async { sqlx::query_as::<_, (String, i64)>("SELECT delivery, attempts FROM replies ORDER BY id").fetch_all(&e.e.db.pool).await.unwrap() };
    assert_eq!(state().await, [("failed_retrying".into(), 1)]);
    let next: i64 = sqlx::query_scalar("SELECT next_at FROM outbox").fetch_one(&e.e.db.pool).await.unwrap();
    assert_eq!(next, 0, "the test clock has made it due");
    for _ in 0..4 {
        e.settle().await;
    }
    assert_eq!(state().await, [("failed".into(), 5)]);
    e.smtp.down.store(false, Ordering::SeqCst);
    e.settle().await;
    assert_eq!(e.smtp.count(), 0, "given up");
    e.e.check_alerts().await.unwrap();
    e.e.send_due().await.unwrap();
    assert_eq!(e.smtp.count(), 1);
    assert!(e.smtp.all()[0].header("Subject").contains("could not be sent"));
    // A later answer to the same invitation settles it.
    sqlx::query("UPDATE replies SET created_at = created_at - 5").execute(&e.e.db.pool).await.unwrap();
    e.answer("One", ME, "DECLINED");
    e.poll().await;
    e.e.check_alerts().await.unwrap();
    assert!(e.e.db.open_alerts().await.unwrap().is_empty());
}

#[tokio::test]
async fn retries_follow_the_schedule() {
    let e = Env::pair().await;
    e.smtp.down.store(true, Ordering::SeqCst);
    e.file(&invite("i", "Meet", 5, 9, 0, ME), ME, "m").await;
    e.poll_one("hub").await.unwrap();
    e.answer("Meet", ME, "ACCEPTED");
    e.poll_one("hub").await.unwrap();
    for wait in [1, 5, 15, 60] {
        let t = cal_mirror::db::now();
        e.e.send_due().await.unwrap();
        let next: i64 = sqlx::query_scalar("SELECT next_at FROM outbox").fetch_one(&e.e.db.pool).await.unwrap();
        assert!((next - t - wait * 60).abs() <= 1, "{wait} minutes");
        sqlx::query("UPDATE outbox SET next_at = 0").execute(&e.e.db.pool).await.unwrap();
    }
}

fn mine(title: &str, days: i64, guests: &[&str], extra: &str) -> String {
    let g: String = guests.iter().map(|g| format!("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:{g}\n")).collect();
    ics("mine", title, days, 9, &format!("CATEGORIES:X\nORGANIZER:mailto:{ME2}\n{g}{extra}"))
}

#[tokio::test]
async fn meetings_i_organise_are_mailed_to_guests() {
    let e = Env::pair().await;
    e.hub_put("m.ics", &mine("Review", 5, &["a@x.example", "b@x.example", ME], "X-SECRET:no\nBEGIN:VALARM\nACTION:DISPLAY\nTRIGGER:-PT5M\nEND:VALARM\n"));
    e.poll().await;
    e.poll().await;
    let got = e.smtp.all();
    assert_eq!(got.iter().map(|m| m.to.as_str()).collect::<Vec<_>>(), ["a@x.example", "b@x.example"]);
    assert!(got.iter().all(|m| m.from == ME2 && m.raw.contains("method=REQUEST")));
    let c = Cal::parse(&got[0].ics()).unwrap();
    assert_eq!((c.method().as_str(), c.main().unwrap().seq(), c.main().unwrap().comps.len()), ("REQUEST", 0, 0));
    assert!(c.main().unwrap().prop("X-SECRET").is_none() && c.category().is_empty());

    // A reminder is nobody else's business; a new time is.
    e.smtp.clear();
    e.hub_put("m.ics", &mine("Review", 5, &["a@x.example", "b@x.example", ME], ""));
    e.poll().await;
    assert_eq!(e.smtp.count(), 0);
    e.hub_put("m.ics", &mine("Review", 6, &["a@x.example", "b@x.example", ME], ""));
    e.poll().await;
    let got = e.smtp.all();
    assert_eq!(got.len(), 2);
    assert_eq!(Cal::parse(&got[0].ics()).unwrap().main().unwrap().seq(), 1);

    // A guest's answer is recorded, and is no reason to mail anyone.
    e.smtp.clear();
    let reply = ics("mine", "Review", 6, 9, "ATTENDEE;PARTSTAT=ACCEPTED:mailto:A@x.example\n").replace("VERSION:2.0", "VERSION:2.0\r\nMETHOD:REPLY");
    assert_eq!(e.file(&reply, ME2, "r1").await, "reply_recorded");
    assert_eq!(status(&e.hub_find("Review").unwrap().1, "a@x.example"), "accepted");
    e.poll().await;
    assert_eq!(e.smtp.count(), 0);

    // One guest removed, one added, then the meeting deleted.
    e.hub_put("m.ics", &mine("Review", 6, &["b@x.example", "c@x.example"], ""));
    e.poll().await;
    let mut got: Vec<_> = e.smtp.all().iter().map(|m| (m.to.clone(), Cal::parse(&m.ics()).unwrap().method())).collect();
    got.sort();
    assert_eq!(got, [("a@x.example".into(), "CANCEL".to_string()), ("c@x.example".into(), "REQUEST".into())]);
    e.smtp.clear();
    e.hub_delete("Review");
    e.poll().await;
    let got = e.smtp.all();
    assert_eq!(got.len(), 2);
    let c = Cal::parse(&got[0].ics()).unwrap();
    assert_eq!((c.method().as_str(), c.main().unwrap().text("STATUS")), ("CANCEL", "CANCELLED"));
    assert!(c.main().unwrap().seq() > 1);
}

#[tokio::test]
async fn organising_can_be_off_and_a_first_reading_mails_nobody() {
    let e = Env::new().await;
    e.hub().await;
    e.google().await;
    e.hub_put("m.ics", &mine("Old meeting", 5, &["a@x.example"], ""));
    e.poll().await;
    assert_eq!(e.smtp.count(), 0, "what was there before is taken as already announced");
    e.e.db.set("organise", "0").await.unwrap();
    e.hub_put("m.ics", &mine("Old meeting", 7, &["a@x.example", "b@x.example"], ""));
    e.poll().await;
    e.hub_delete("Old meeting");
    e.poll().await;
    assert_eq!(e.smtp.count(), 0);
}

#[tokio::test]
async fn a_meeting_booked_on_google_is_not_filed_twice() {
    let e = Env::pair().await;
    let d = (chrono::Utc::now().date_naive() + chrono::Duration::days(5)).to_string();
    e.w.lock().unwrap().google.book("booking1", "Both", &format!("{d}T15:00"), serde_json::json!({ "iCalUID": "both" }));
    e.poll().await;
    assert_eq!(e.file(&invite("both", "Both", 5, 10, 0, ME), ME, "m").await, "ignored");
    assert_eq!(e.hub_docs().len(), 1);
}

#[tokio::test]
async fn unknown_addresses_and_unreadable_files_are_refused() {
    let e = Env::pair().await;
    for (text, who) in [
        (invite("i", "M", 5, 9, 0, ME), "x@else.example"),
        ("rubbish".into(), ME),
        (ics("i", "M", 5, 9, ""), ME),
        (format!("BEGIN:VCALENDAR\n{}", "BEGIN:X\n".repeat(5000)), ME),
    ] {
        assert_eq!(e.file(&text, who, "m").await, "refused");
    }
    assert!(e.hub_docs().is_empty());
}

#[tokio::test]
async fn an_invitation_the_owner_deletes_stays_gone() {
    let e = Env::pair().await;
    e.file(&invite("i", "Meet", 5, 9, 0, ME), ME, "m").await;
    e.poll().await;
    e.hub_delete("Meet");
    e.poll().await;
    // The organizer owns the event, but a deletion is the owner's to make, or it would come back forever.
    println!("{:?}", e.activity().await);
    assert!(e.hub_find("Meet").is_none());
    assert!(e.holds().is_empty());
    assert_eq!(e.file(&invite("i", "Meet", 5, 9, 0, ME), ME, "m-again").await, "ignored");
    assert_eq!(e.file(&invite("i", "Meet", 6, 9, 1, ME), ME, "m2").await, "created");
}

#[tokio::test]
async fn proposals_become_events_once() {
    let e = Env::pair().await;
    let t = cal_mirror::db::now() + 86_400;
    sqlx::query("INSERT INTO proposals (id, title, starts_at, ends_at, quote, source_message_id, identity, proposed_by_token_id, state, created_at) VALUES ('p','Coffee',$1,$2,'q','m',$3,'tok','open',0)").bind(t).bind(t + 3600).bind(ME).execute(&e.e.db.pool).await.unwrap();
    assert!(e.e.add_proposal("p").await.unwrap());
    assert!(!e.e.add_proposal("p").await.unwrap());
    let c = e.hub_find("Coffee").unwrap().1;
    assert_eq!(c.main().unwrap().start().unwrap().utc().timestamp(), t);
    assert_eq!(c.category(), "Unsorted");
    e.poll().await;
    assert_eq!((e.hub_docs().len(), e.holds().len()), (1, 1));
    assert_eq!(e.compare().await, 0);
}

#[tokio::test]
async fn silence_and_expiring_sign_ins_raise_alerts() {
    let e = Env::pair().await;
    e.e.check_alerts().await.unwrap();
    assert!(e.e.db.open_alerts().await.unwrap().is_empty(), "no agent, no expectation");
    e.token().await;
    sqlx::query("UPDATE tokens SET created_at = created_at - 400000").execute(&e.e.db.pool).await.unwrap();
    e.w.lock().unwrap().refresh_life = Some(2 * 86_400 + 600);
    e.e.factory.tokens.tokens.lock().await.clear();
    e.poll().await;
    assert_eq!(e.e.db.state("google").await.unwrap().status, "expiring");
    e.e.check_alerts().await.unwrap();
    let mut open: Vec<String> = e.e.db.open_alerts().await.unwrap().into_iter().map(|a| a.message).collect();
    open.sort();
    assert_eq!(open, ["No invitation filed in 3 days", "google sign-in expires in 2 days"]);
    e.e.send_due().await.unwrap();
    assert_eq!(e.smtp.count(), 2);
    e.file(&invite("i", "Meet", 5, 9, 0, ME), ME, "m").await;
    e.e.check_alerts().await.unwrap();
    assert_eq!(e.e.db.open_alerts().await.unwrap().len(), 1);
}

/// The runbook promises this for a lost database.
#[tokio::test]
async fn an_empty_database_recovers_without_mailing_anyone() {
    let mut e = Env::pair().await;
    let d = (chrono::Utc::now().date_naive() + chrono::Duration::days(5)).to_string();
    e.hub_put("a.ics", &ics("a", "Own", 3, 10, "CATEGORIES:X\n"));
    e.hub_put("m.ics", &mine("Review", 5, &["a@x.example"], ""));
    e.w.lock().unwrap().google.book("booking1", "Booked", &format!("{d}T15:00"), serde_json::json!({}));
    e.file(&invite("i", "Meet", 6, 9, 0, ME), ME, "m").await;
    e.poll().await;
    e.answer("Meet", ME, "ACCEPTED");
    e.poll().await;
    e.smtp.clear();
    // A new, empty database next to the old calendars.
    if e.yaml.contains("sqlite://") {
        e.yaml = e.yaml.replace("t.db", "t2.db");
        e.restart().await;
        e.e.db.set("smtp", &e.smtp.addr).await.unwrap();
        e.hub().await;
        e.google().await;
        for _ in 0..3 {
            e.poll().await;
        }
        assert_eq!((e.hub_docs().len(), e.holds().len()), (4, 3));
        assert_eq!(status(&e.hub_find("Meet").unwrap().1, ME), "accepted");
        assert_eq!(e.smtp.count(), 0);
        assert_eq!(e.compare().await, 0);
        // The adopted invitation still works.
        e.answer("Meet", ME, "DECLINED");
        e.poll().await;
        assert_eq!((e.smtp.count(), e.holds().len()), (1, 2));
    }
}
