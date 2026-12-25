//! Against a real Baïkal. Set `TEST_BAIKAL` to "address of calendar 1|user|password", where the address
//! ends in `c1/` and calendars c1 to c8 exist and are empty. Without it these tests do nothing.
mod common;
use cal_mirror::adapters::{caldav::CalDav, Adapter, Http};
use cal_mirror::ics::Cal;
use common::*;
use std::sync::Arc;

/// The owner's calendar app, talking to Baïkal directly.
struct App {
    dav: CalDav,
    path: String,
}

async fn hub(n: u32) -> Option<(Env, App)> {
    let Ok(v) = std::env::var("TEST_BAIKAL") else {
        eprintln!("skipped: TEST_BAIKAL is not set");
        return None;
    };
    let p: Vec<&str> = v.split('|').collect();
    let url = p[0].replace("c1/", &format!("c{n}/"));
    let e = Env::with_hub(Some((url.clone(), p[1].into(), p[2].into()))).await;
    let http = Arc::new(Http::new(true));
    let dav = CalDav::new(http, &url, p[1].into(), p[2].into(), vec![]).unwrap();
    let path = url::Url::parse(&url).unwrap().path().to_string();
    Some((e, App { dav, path }))
}

impl App {
    async fn put(&self, name: &str, ics: &str) {
        let m = cal_mirror::adapters::Marker { kind: String::new(), link: String::new() };
        self.dav.put(&format!("{}{name}", self.path), &Cal::parse(ics).unwrap(), &m, None).await.unwrap();
    }
    async fn all(&self) -> Vec<(String, Cal)> {
        self.dav
            .changes_since(None)
            .await
            .unwrap()
            .items
            .into_iter()
            .filter_map(|c| match c {
                cal_mirror::adapters::Change::Upsert(r) => Some((r.id, r.cal.normalize())),
                _ => None,
            })
            .collect()
    }
    async fn find(&self, title: &str) -> Option<(String, Cal)> {
        self.all().await.into_iter().find(|c| c.1.summary() == title)
    }
    async fn edit(&self, title: &str, f: impl FnOnce(&mut Cal)) {
        let (id, mut c) = self.find(title).await.unwrap();
        f(&mut c);
        self.put(id.trim_start_matches(&self.path), &c.to_ics()).await;
    }
    async fn clear(&self) {
        use futures::StreamExt;
        futures::stream::iter(self.all().await).for_each_concurrent(8, |(id, _)| async move { self.dav.delete(&id).await.unwrap() }).await;
    }
}

#[tokio::test]
async fn holds_bookings_and_edits() {
    let Some((mut e, app)) = hub(1).await else { return };
    app.clear().await;
    e.hub().await;
    e.google().await;
    e.poll().await;
    assert_eq!(app.dav.test().await.unwrap(), "Cal 1");
    app.put("a.ics", &ics("a", "Dentist; näher, bitte", 3, 10, "X-CUSTOM;A=b:kept\nRRULE:FREQ=WEEKLY;COUNT=3\n")).await;
    e.poll().await;
    assert_eq!(e.w.lock().unwrap().google.busy(true).len(), 3);
    let (_, c) = app.find("Dentist; näher, bitte").await.unwrap();
    assert_eq!((c.category().as_str(), c.main().unwrap().text("X-CUSTOM")), ("Unsorted", "kept"));
    let day = (chrono::Utc::now().date_naive() + chrono::Duration::days(5)).to_string();
    e.w.lock().unwrap().google.book(
        "booking1",
        "Boardy intro",
        &format!("{day}T15:00"),
        serde_json::json!({ "organizer": { "email": "boardy@boardy.ai" }, "attendees": [{ "email": "x@y.example" }] }),
    );
    e.poll().await;
    app.edit("Boardy intro", |c| c.master_mut().unwrap().set("SUMMARY", "Tampered")).await;
    e.poll().await;
    assert!(app.find("Boardy intro").await.is_some());
    // An invitation Google owns, answered in the calendar app: Google is told once and no mail goes out.
    e.w.lock().unwrap().google.invite("ginv1", "Q1 planning", &format!("{day}T17:00"), "needsAction", serde_json::json!({}));
    e.poll().await;
    app.edit("Q1 planning", |c| {
        c.master_mut().unwrap().attendee_mut(google::ACCOUNT).unwrap().set_param("PARTSTAT", "ACCEPTED");
    })
    .await;
    for _ in 0..3 {
        e.poll().await;
    }
    let told = e.w.lock().unwrap().log.iter().filter(|l| l.starts_with("PATCH ")).count();
    assert_eq!((e.w.lock().unwrap().google.answer_of("ginv1").as_str(), told, e.smtp.count()), ("accepted", 1, 0));
    assert_eq!(app.find("Q1 planning").await.unwrap().1.main().unwrap().partstat(google::ACCOUNT).as_deref(), Some("accepted"));
    // A quiet poll after a restart goes on from the stored marker.
    e.restart().await;
    e.poll().await;
    let w = e.writes();
    e.poll().await;
    assert_eq!(e.writes(), w);
    assert_eq!(e.compare().await, 0);
    let (id, _) = app.find("Dentist; näher, bitte").await.unwrap();
    app.dav.delete(&id).await.unwrap();
    e.poll().await;
    assert!(e.holds().is_empty());
    app.clear().await;
}

#[tokio::test]
async fn invitations_replies_and_organising() {
    let Some((e, app)) = hub(2).await else { return };
    app.clear().await;
    e.hub().await;
    e.google().await;
    e.poll().await;
    // The account's own address is invited, so Baïkal's scheduling looks at the event too.
    let series = invite("i-1", "Weekly", 4, 9, 0, ME).replace("SEQUENCE:0", "SEQUENCE:0\r\nRRULE:FREQ=WEEKLY;COUNT=4");
    assert_eq!(e.file(&series, ME, "m1").await, "created");
    assert!(app.find("Weekly").await.is_some());
    e.poll().await;
    let w = e.writes();
    e.poll().await;
    assert_eq!(e.writes(), w);
    app.edit("Weekly", |c| {
        c.master_mut().unwrap().attendee_mut(ME).unwrap().set_param("PARTSTAT", "ACCEPTED");
    })
    .await;
    e.poll().await;
    e.poll().await;
    assert_eq!(e.smtp.count(), 1);
    app.edit("Weekly", |c| {
        let slot = c.occurrences(None, None, 9).0[2].slot;
        let mut o = cal_mirror::itip::occurrence(c, slot).unwrap();
        o.attendee_mut(ME).unwrap().set_param("PARTSTAT", "DECLINED");
        c.0.comps.push(o);
    })
    .await;
    e.poll().await;
    e.poll().await;
    assert_eq!(e.smtp.count(), 2);
    assert_eq!(e.w.lock().unwrap().google.busy(true).len(), 3);
    assert_eq!(e.compare().await, 0);
    let cancel = series.replace("METHOD:REQUEST", "METHOD:CANCEL").replace("SEQUENCE:0", "SEQUENCE:1");
    assert_eq!(e.file(&cancel, ME, "m2").await, "cancelled");
    assert!(app.find("Weekly").await.is_none() && e.holds().is_empty());

    e.smtp.clear();
    app.put(
        "mine.ics",
        &ics(
            "mine-1",
            "Review",
            5,
            9,
            &format!(
                "CATEGORIES:X\nORGANIZER:mailto:{ME}\nATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:a@x.example\nATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:b@x.example\n"
            ),
        ),
    )
    .await;
    e.poll().await;
    e.poll().await;
    assert_eq!(e.smtp.count(), 2);
    let reply = ics("mine-1", "Review", 5, 9, "ATTENDEE;PARTSTAT=ACCEPTED:mailto:a@x.example\n").replace("VERSION:2.0", "VERSION:2.0\r\nMETHOD:REPLY");
    assert_eq!(e.file(&reply, ME, "r").await, "reply_recorded");
    assert_eq!(app.find("Review").await.unwrap().1.main().unwrap().partstat("a@x.example").as_deref(), Some("accepted"));
    e.poll().await;
    assert_eq!(e.smtp.count(), 2);
    app.clear().await;
}

#[tokio::test]
async fn a_thousand_events_in_a_minute() {
    let Some((e, app)) = hub(3).await else { return };
    app.clear().await;
    let app = &app;
    futures::future::join_all((0..8).map(|k| async move {
        for i in (k..1000).step_by(8) {
            app.put(&format!("n{i}.ics"), &ics(&format!("n{i}"), &format!("Event {i}"), 1 + i as i64 % 300, 9, "CATEGORIES:X\n")).await;
        }
    }))
    .await;
    let s = e.hub().await;
    let t = std::time::Instant::now();
    e.e.poll_and_note(&s, false).await.unwrap();
    let took = t.elapsed();
    assert_eq!(e.events().await.len(), 1000);
    println!("1,000 events took {took:?}");
    assert!(took.as_secs() < 60);
    app.clear().await;
}

#[tokio::test]
async fn what_title_rules_leave_of_a_series() {
    let Some((e, app)) = hub(4).await else { return };
    app.clear().await;
    e.hub().await;
    e.google().await;
    e.source("Feed", "feed", "customer", "feed").await;
    let part = |x: String| x[x.find("BEGIN:VEVENT").unwrap()..x.find("END:VCALENDAR").unwrap()].to_string();
    let doc = |own: &[i64]| {
        let mut d = ics("s", "N gym", 3, 10, "RRULE:FREQ=DAILY;COUNT=5\n").replace("END:VCALENDAR\r\n", "");
        for k in own {
            let one = part(ics("s", "Swim", *k, 10, ""));
            let slot = one.lines().find_map(|l| l.strip_prefix("DTSTART")).unwrap().to_string();
            d += &one.replace("SUMMARY", &format!("RECURRENCE-ID{slot}\r\nSUMMARY"));
        }
        d + "END:VCALENDAR\r\n"
    };
    let steps: [(&str, &[i64], usize, usize); 6] =
        [("free", &[4], 5, 1), ("skip", &[4, 6], 2, 2), ("skip", &[4], 1, 1), ("skip", &[], 0, 0), ("skip", &[4, 6], 2, 2), ("block", &[4], 5, 5)];
    for (i, (action, own, shown, held)) in steps.into_iter().enumerate() {
        e.w.lock().unwrap().feed = (i as u64 + 1, doc(own));
        let list = format!(r#"[{{"pattern":"^N ","action":"{action}"}}]"#);
        sqlx::query("UPDATE sources SET title_rules = $1 WHERE id = 'Feed'").bind(list).execute(&e.e.db.pool).await.unwrap();
        sqlx::query("UPDATE source_state SET sync_marker = NULL WHERE source_id = 'Feed'").execute(&e.e.db.pool).await.unwrap();
        e.poll().await;
        e.poll().await;
        let there: usize = app.all().await.iter().map(|c| c.1.occurrences(None, None, 99).0.len()).sum();
        assert_eq!((there, e.w.lock().unwrap().google.busy(true).len()), (shown, held), "step {i}");
        let w = e.writes();
        assert_eq!(e.compare().await, 0, "step {i}");
        assert_eq!(e.writes(), w, "step {i}");
    }
    app.clear().await;
}

/// Call information is added to the owner's own meeting and taken away again on a real server.
#[tokio::test]
async fn call_information_comes_and_goes() {
    let Some((e, app)) = hub(5).await else { return };
    app.clear().await;
    e.hub().await;
    e.google().await;
    e.source("Feed", "feed", "customer", "feed").await;
    e.set("include_call", "Feed", "1").await;
    app.put("team.ics", &ics("team", "Team", 3, 10, "DESCRIPTION:Agenda\n")).await;
    let mut n = 0;
    for (extra, link) in [
        ("X-GOOGLE-CONFERENCE:https://meet.google.com/abc-defg-hij\n", "https://meet.google.com/abc-defg-hij"),
        ("LOCATION:https://acme.zoom.us/j/81234567890\n", "https://acme.zoom.us/j/81234567890"),
        ("", ""),
    ] {
        n += 1;
        e.w.lock().unwrap().feed = (n, ics("team", "Team", 3, 10, extra));
        for _ in 0..3 {
            e.poll().await;
        }
        let (_, c) = app.find("Team").await.unwrap();
        let m = c.main().unwrap();
        assert_eq!((app.all().await.len(), m.text("LOCATION")), (1, link));
        let want = if link.is_empty() { "Agenda".into() } else { format!("Agenda\n\nCall information\nJoin: {link}") };
        assert_eq!(m.text("DESCRIPTION"), want);
        let w = e.writes();
        assert_eq!(e.compare().await, 0);
        assert_eq!(e.writes(), w);
    }
    app.clear().await;
}
