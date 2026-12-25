//! Random changes on every source, with outages, lost answers and restarts, ending in a full
//! comparison that must find nothing. `SOAK_STEPS` and `SOAK_SEEDS` lengthen it.
mod common;
use cal_mirror::ics::Cal;
use common::*;
use rand::rngs::StdRng;
use rand::seq::{IndexedMutRandom, IndexedRandom};
use rand::{RngExt, SeedableRng};
use serde_json::json;

fn env(k: &str, d: u64) -> u64 {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

struct Theirs {
    feed: Vec<(u32, i64)>,
    asked: Vec<(u32, u32, i64)>,
    /// The action on odd-numbered feed events, if any.
    odd: &'static str,
}

fn titles(e: &Env, origin: &str) -> Vec<String> {
    e.hub_docs().iter().filter(|c| c.main().unwrap().text("X-CALMIRROR-ORIGIN") == origin).map(|c| c.summary()).collect()
}

async fn step(e: &mut Env, r: &mut StdRng, t: &mut Theirs, n: u32) {
    let (d, h) = (r.random_range(1..60), r.random_range(7..20));
    let date = (chrono::Utc::now().date_naive() + chrono::Duration::days(d)).to_string();
    match r.random_range(0..25) {
        0..=2 => {
            let rule = if r.random_bool(0.3) {
                format!("RRULE:FREQ={};COUNT={}\n", ["DAILY", "WEEKLY", "MONTHLY"].choose(r).unwrap(), r.random_range(2..8))
            } else {
                String::new()
            };
            e.hub_put(&format!("e{n}.ics"), &ics(&format!("e{n}"), &format!("Own {n}"), d, h, &rule));
        }
        3 | 4 => {
            if let Some(x) = titles(e, "").choose(r) {
                let by = chrono::Duration::hours(r.random_range(1..40));
                e.hub_edit(x, |c| {
                    if c.is_series() && c.overrides().next().is_none() {
                        let slot = c.occurrences(None, None, 10).0[1].slot;
                        let mut o = cal_mirror::itip::occurrence(c, slot).unwrap();
                        let (a, z) = (o.start().unwrap().plus(by), o.end().unwrap().plus(by));
                        o.set_when("DTSTART", &a);
                        o.set_when("DTEND", &z);
                        c.0.comps.push(o);
                    } else {
                        c.0.comps.retain(|o| o.rid().is_none());
                        let m = c.master_mut().unwrap();
                        let (a, z) = (m.start().unwrap().plus(by), m.end().unwrap().plus(by));
                        m.set_when("DTSTART", &a);
                        m.set_when("DTEND", &z);
                    }
                });
            }
        }
        5 => {
            if let Some(x) = titles(e, "").choose(r) {
                e.hub_delete(x);
            }
        }
        6 | 7 => e.w.lock().unwrap().google.book(
            &format!("bk{n:05}"),
            &format!("Booking {n}"),
            &format!("{date}T{h:02}:00"),
            json!({ "iCalUID": format!("{n}@cal.com"), "attendees": [guest(r)] }),
        ),
        8 => {
            let mut w = e.w.lock().unwrap();
            let own: Vec<String> =
                w.google.live().iter().filter(|v| v["id"].as_str().unwrap().starts_with("bk")).map(|v| v["id"].as_str().unwrap().into()).collect();
            if let Some(id) = own.choose(r) {
                if r.random_bool(0.5) {
                    w.google.cancel(id);
                } else {
                    let title = w.google.items[id].1["summary"].as_str().unwrap().to_string();
                    w.google.book(id, &title, &format!("{date}T{h:02}:00"), json!({ "iCalUID": format!("{id}@cal.com"), "attendees": [guest(r)] }));
                }
            }
        }
        // Tampering that must be undone.
        9 => {
            let held = e.holds();
            if let Some(x) = held.choose(r) {
                let id = x["id"].as_str().unwrap();
                let g = &mut e.w.lock().unwrap().google;
                if r.random_bool(0.5) {
                    g.cancel(id);
                } else {
                    let mut v = g.items[id].1.clone();
                    v["summary"] = "changed".into();
                    g.save(id, v);
                }
            }
        }
        10 => {
            if let Some(x) = titles(e, "google").choose(r) {
                if r.random_bool(0.5) {
                    e.hub_delete(x);
                } else {
                    e.hub_edit(x, |c| c.master_mut().unwrap().set("SUMMARY", "tampered"));
                }
            }
        }
        11 | 12 => {
            if t.feed.len() > 5 || (r.random_bool(0.3) && !t.feed.is_empty()) {
                t.feed.remove(0);
            }
            t.feed.push((n, d));
            let mut doc = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\n");
            for (i, d) in &t.feed {
                let x = ics(&format!("f{i}"), &format!("Feed {i}"), *d, 10, "");
                doc += &x[x.find("BEGIN:VEVENT").unwrap()..x.find("END:VCALENDAR").unwrap()];
            }
            e.w.lock().unwrap().feed = (n as u64, doc + "END:VCALENDAR\r\n");
        }
        13 => {
            let t = |h: u32| json!({ "dateTime": format!("{date}T{h:02}:00:00"), "timeZone": "Europe/Berlin" });
            e.w.lock().unwrap().graph.add(
                &format!("AAMkC{}=", n % 7),
                json!({ "subject": format!("Graph {}", n % 7), "start": t(h), "end": t(h + 1), "responseStatus": { "response": "accepted" },
                    "attendees": [{ "emailAddress": { "address": "jane@x.example" }, "status": { "response": (answer(r)) } }], "onlineMeeting": meeting(r) }),
            );
        }
        14 | 15 => {
            t.asked.push((n, 0, d));
            e.file(&invite(&format!("i{n}"), &format!("Invited {n}"), d, h, 0, ME), ME, &format!("m{n}")).await;
        }
        16 => {
            if let Some(x) = t.asked.choose_mut(r) {
                x.1 += 1;
                let (i, seq, _) = *x;
                let mut doc = invite(&format!("i{i}"), &format!("Invited {i}"), d, h, seq, ME);
                if r.random_bool(0.4) {
                    doc = doc.replace("METHOD:REQUEST", "METHOD:CANCEL");
                }
                e.file(&doc, ME, &format!("m{n}")).await;
            }
        }
        17 => {
            if let Some(x) = titles(e, "invitation").choose(r) {
                e.answer(x, ME, ["ACCEPTED", "DECLINED", "TENTATIVE"].choose(r).unwrap());
            }
        }
        18 => {
            let mut w = e.w.lock().unwrap();
            if r.random_bool(0.5) {
                w.down.insert(["/google/", "/dav/", "/graph/"].choose(r).unwrap());
            } else {
                w.lose_answer = Some(r.random_range(0..4));
            }
        }
        // Invitations that Google owns: new, moved or cancelled, and answered on either side.
        20 => {
            let mut w = e.w.lock().unwrap();
            let ids = asked(&w.google);
            match ids.choose(r).filter(|_| r.random_bool(0.4)) {
                Some(id) if r.random_bool(0.3) => w.google.cancel(id),
                Some(id) => {
                    let title = w.google.items[id].1["summary"].as_str().unwrap().to_string();
                    w.google.invite(id, &title, &format!("{date}T{h:02}:00"), "needsAction", json!({}));
                }
                None => w.google.invite(&format!("gi{n:05}"), &format!("Ginv {n}"), &format!("{date}T{h:02}:00"), "needsAction", json!({})),
            }
        }
        21 => {
            let mut w = e.w.lock().unwrap();
            if let Some(id) = asked(&w.google).choose(r) {
                w.google.respond(id, ["accepted", "declined", "tentative"].choose(r).unwrap());
            }
        }
        22 => {
            let on_hub: Vec<String> = titles(e, "google").into_iter().filter(|t| t.starts_with("Ginv")).collect();
            if let Some(x) = on_hub.choose(r) {
                e.answer(x, google::ACCOUNT, ["ACCEPTED", "DECLINED", "TENTATIVE"].choose(r).unwrap());
            }
        }
        // A meeting the owner is invited to by mail is on the customer's calendar as well, or leaves it.
        23 => {
            if let Some((i, _, d)) = t.asked.choose(r) {
                let (id, date) = (format!("AAMkS{i}="), chrono::Utc::now().date_naive() + chrono::Duration::days(*d));
                let z = |h: u32| json!({ "dateTime": format!("{date}T{h:02}:00:00"), "timeZone": "America/New_York" });
                let g = &mut e.w.lock().unwrap().graph;
                if g.items.contains_key(&id) && r.random_bool(0.6) {
                    g.remove(&id);
                } else {
                    let what = json!({ "subject": format!("Invited {i}"), "iCalUId": format!("i{i}"), "start": z(h), "end": z(h + 1), "responseStatus": { "response": "accepted" }, "onlineMeeting": meeting(r) });
                    g.add(&id, what);
                }
            }
        }
        // Title rules change: odd feed events and some of the other customer's.
        24 => {
            t.odd = ["", "free", "skip", "block"].choose(r).unwrap();
            for (id, pattern) in [("Feed", "^Feed .*[13579]$"), ("Graph", "^Graph [0-3]")] {
                let list = if t.odd.is_empty() {
                    json!([])
                } else {
                    json!([{ "pattern": pattern, "action": t.odd }, { "pattern": pattern, "action": "category", "value": "Odd" }])
                };
                sqlx::query("UPDATE sources SET title_rules = $1 WHERE id = $2").bind(list.to_string()).bind(id).execute(&e.e.db.pool).await.unwrap();
                sqlx::query("UPDATE source_state SET sync_marker = NULL WHERE source_id = $1").bind(id).execute(&e.e.db.pool).await.unwrap();
            }
        }
        _ => e.restart().await,
    }
}

fn answer(r: &mut StdRng) -> &'static str {
    ["accepted", "declined"].choose(r).unwrap()
}
/// A guest of a booking, who comes or not.
fn guest(r: &mut StdRng) -> serde_json::Value {
    json!({ "email": "jane@x.example", "responseStatus": (answer(r)) })
}
/// Call information, one of a few, or none.
fn meeting(r: &mut StdRng) -> serde_json::Value {
    match r.random_range(0..3) {
        0 => json!(null),
        n => json!({ "joinUrl": format!("https://acme.zoom.us/j/{n}"), "conferenceId": "123", "tollNumber": "+1 240-555-0147" }),
    }
}

fn asked(g: &google::Google) -> Vec<String> {
    g.live().iter().filter_map(|v| v["id"].as_str()).filter(|i| i.starts_with("gi")).map(String::from).collect()
}

async fn soak(seed: u64, steps: u32) {
    let mut r = StdRng::seed_from_u64(seed);
    let mut e = Env::pair().await;
    e.source("Feed", "feed", "customer", "feed").await;
    e.source("Graph", "m365", "customer", "m365").await;
    e.set("write_back", "Graph", "1").await;
    e.set("include_call", "Graph", "1").await;
    e.w.lock().unwrap().feed = (0, "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nEND:VCALENDAR\r\n".into());
    let mut t = Theirs { feed: vec![], asked: vec![], odd: "" };
    for n in 1..=steps {
        step(&mut e, &mut r, &mut t, n).await;
        if r.random_bool(0.4) {
            let id = ["hub", "google", "Feed", "Graph"].choose(&mut r).unwrap();
            let _ = e.poll_one(id).await;
        }
        if r.random_bool(0.2) {
            e.due().await;
            e.e.retry_dirty().await.unwrap();
        }
        if r.random_bool(0.1) {
            e.w.lock().unwrap().down.clear();
        }
    }
    {
        let mut w = e.w.lock().unwrap();
        w.down.clear();
        w.lose_answer = None;
    }
    // The last changes settle in the ordinary way first.
    for _ in 0..2 {
        e.due().await;
        for s in ["hub", "google", "Feed", "Graph"] {
            // A listing that lost much needs its second reading.
            let _ = e.poll_one(s).await;
        }
        e.settle().await;
    }
    let repairs = e.compare().await;
    assert_eq!(repairs, 0, "seed {seed}: {:#?}", e.activity().await.iter().rev().take(12).collect::<Vec<_>>());
    // An independent look: what is busy on the hub is what is busy on Google, slot by slot.
    let mut want: Vec<(i64, i64)> = vec![];
    for c in e.hub_docs() {
        let m = c.main().unwrap();
        if m.text("X-CALMIRROR-ORIGIN") == "google" || m.partstat(ME).as_deref() == Some("declined") || m.is_free() {
            continue;
        }
        want.extend(c.occurrences(None, None, 100).0.iter().map(|o| (o.start.timestamp(), o.end.timestamp())));
    }
    want.sort();
    // Both sides agree on every answer, and nothing is still on its way.
    let open: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM google_answers").fetch_one(&e.e.db.pool).await.unwrap();
    assert_eq!(open, 0, "seed {seed}");
    let invited: Vec<(String, String, String)> = {
        let g = &e.w.lock().unwrap().google;
        asked(g).into_iter().map(|i| (g.items[&i].1["summary"].as_str().unwrap().into(), g.answer_of(&i).replace("needsAction", "needs-action"), i)).collect()
    };
    for (title, there, id) in invited {
        let here = e.hub_find(&title).and_then(|d| d.1.main().unwrap().partstat(google::ACCOUNT));
        // Declined before it was ever copied: it stays away.
        assert!(here.as_ref() == Some(&there) || (here.is_none() && there == "declined"), "seed {seed}: {id} {here:?} {there}");
    }
    assert!(e.smtp.all().iter().all(|m| !m.raw.contains("zoom") && !m.ics().contains("zoom")), "seed {seed}: call information in a mail");
    assert!(!e.activity().await.join("\n").contains("zoom"), "seed {seed}: call information in the log");
    let mut w = e.w.lock().unwrap();
    assert_eq!(w.google.busy(true), want, "seed {seed}");
    // Who declined shows in the title, for bookings and customers alike.
    let gone = w.google.live().iter().filter(|v| v["id"].as_str().unwrap().starts_with("bk") && v["attendees"][0]["responseStatus"] == "declined").count();
    let shown = |p: &str| w.dav.items.values().filter(|x| x.1.contains(&format!("SUMMARY:DECLINED: {p}"))).count();
    assert_eq!(shown("Booking"), gone, "seed {seed}");
    for x in w.dav.items.values_mut() {
        x.1 = x.1.replace("SUMMARY:DECLINED: ", "SUMMARY:");
    }
    // A meeting on both calendars has the customer's call information, and only the current one.
    for (k, v) in w.graph.items.iter().filter(|x| x.0.starts_with("AAMkS")) {
        let title = v.1["subject"].as_str().unwrap();
        let doc = w.dav.items.values().find(|x| x.1.contains(&format!("SUMMARY:{title}\r\n"))).map(|x| Cal::parse(&x.1).unwrap()).unwrap();
        let place = doc.main().unwrap().text("LOCATION").to_string();
        assert_eq!(place, v.1["onlineMeeting"]["joinUrl"].as_str().unwrap_or(""), "seed {seed}: {k} {title}");
    }
    for v in w.google.items.values().chain(w.graph.items.values()).map(|v| v.1.to_string()).filter(|v| v.contains("BLOCKED")) {
        assert!(!v.contains("zoom") && !v.contains("DECLINED"), "seed {seed}: a hold says too much");
    }
    let copies = |p: &str| w.dav.items.values().filter(|x| x.1.contains(&format!("SUMMARY:{p}"))).count();
    let bookings = w.google.live().iter().filter(|v| v["id"].as_str().unwrap().starts_with("bk")).count();
    let odd = t.feed.iter().filter(|f| f.0 % 2 == 1).count();
    let feed = t.feed.len() - if t.odd == "skip" { odd } else { 0 };
    assert_eq!((copies("Booking"), copies("Feed"), copies("tampered")), (bookings, feed, 0), "seed {seed}");
    let free = w.dav.items.values().filter(|x| x.1.contains("SUMMARY:Feed") && x.1.contains("TRANSP:TRANSPARENT")).count();
    assert_eq!(free, if t.odd == "free" { odd } else { 0 }, "seed {seed}");
    let labelled = w.dav.items.values().filter(|x| x.1.contains("SUMMARY:Feed") && x.1.contains("CATEGORIES:Odd")).count();
    assert_eq!(labelled, if matches!(t.odd, "free" | "block") { odd } else { 0 }, "seed {seed}");
    let held = w.graph.items.values().filter(|v| v.1["singleValueExtendedProperties"].is_array()).count();
    // One meeting is on the hub once, and gets no hold where it is itself.
    let both: Vec<String> = w.graph.items.keys().filter_map(|k| Some(format!("SUMMARY:Invited {}\r\n", k.strip_prefix("AAMkS")?.strip_suffix('=')?))).collect();
    for t in &both {
        assert_eq!(w.dav.items.values().filter(|x| x.1.contains(t)).count(), 1, "seed {seed}: {t}");
    }
    let itself = |x: &str| both.iter().any(|t| x.contains(t));
    let bases = w
        .dav
        .items
        .values()
        .filter(|x| !x.1.contains("SUMMARY:Graph") && !x.1.contains("PARTSTAT=DECLINED") && !x.1.contains("TRANSP:TRANSPARENT") && !itself(&x.1))
        .count();
    assert_eq!(held, bases, "seed {seed}: holds on the customer calendar");
}

#[tokio::test(flavor = "multi_thread")]
async fn random_changes_end_without_repairs() {
    let (steps, seeds) = (env("SOAK_STEPS", 150) as u32, env("SOAK_SEEDS", 12));
    let from = env("SOAK_FROM", 1);
    let all: Vec<_> = (from..from + seeds).map(|s| (s, tokio::spawn(soak(s, steps)))).collect();
    let mut bad = vec![];
    for (s, t) in all {
        if t.await.is_err() {
            bad.push(s);
        }
    }
    assert!(bad.is_empty(), "seeds that failed: {bad:?}");
}
