//! Rules on the titles of a customer's events.
mod common;
use cal_mirror::ics::Cal;
use cal_mirror::titles::{check, TitleRule};
use common::*;
use serde_json::json;

fn rule(pattern: &str, action: &str) -> TitleRule {
    let (action, value) = action.split_once('=').unwrap_or((action, ""));
    TitleRule { pattern: pattern.into(), action: action.into(), value: value.into() }
}
/// Save rules as the console does: stored, and the source read again.
async fn rules(e: &Env, id: &str, list: &[(&str, &str)]) {
    let v: Vec<TitleRule> = list.iter().map(|r| rule(r.0, r.1)).collect();
    sqlx::query("UPDATE sources SET title_rules = $1 WHERE id = $2").bind(check(&v).unwrap()).bind(id).execute(&e.e.db.pool).await.unwrap();
    sqlx::query("UPDATE source_state SET sync_marker = NULL WHERE source_id = $1").bind(id).execute(&e.e.db.pool).await.unwrap();
}
fn at(n: i64, h: u32) -> String {
    let d = chrono::Utc::now().date_naive() + chrono::Duration::days(n);
    let t = cal_mirror::tz::to_utc(chrono_tz::America::New_York, d.and_hms_opt(h, 0, 0).unwrap());
    t.format("%Y-%m-%dT%H:%M").to_string()
}
/// Start of a booking made with `at`.
fn on(n: i64, h: u32) -> i64 {
    chrono::NaiveDateTime::parse_from_str(&at(n, h), "%Y-%m-%dT%H:%M").unwrap().and_utc().timestamp()
}
fn starts(e: &Env) -> Vec<i64> {
    e.w.lock().unwrap().google.busy(true).iter().map(|b| b.0).collect()
}
fn titles(e: &Env) -> Vec<String> {
    let mut v: Vec<String> = e.hub_docs().iter().map(|c| c.summary()).collect();
    v.sort();
    v
}
fn book(e: &Env, id: &str, title: &str, n: i64, h: u32) {
    e.w.lock().unwrap().customer.book(id, title, &at(n, h), json!({}));
}
async fn family() -> Env {
    let e = Env::pair().await;
    e.source("Family", "google", "customer", "customer").await;
    e
}
async fn at_rest(e: &Env) {
    e.poll().await;
    let w = e.writes();
    e.poll().await;
    e.e.sweep().await.unwrap();
    assert_eq!(e.writes(), w, "nothing left to do");
    assert_eq!(e.compare().await, 0);
}
/// What was written to the customer's calendar.
fn touched(e: &Env) -> Vec<String> {
    let w = e.w.lock().unwrap();
    w.customer.items.values().map(|v| v.1.to_string()).filter(|v| v.contains("calmirror")).collect()
}
/// A series, days 3 to 3 + n - 1 at 10, with one occurrence under another title.
fn series(master: &str, n: u32, other: &[(i64, &str)], extra: &str) -> String {
    let mut doc = ics("s", master, 3, 10, &format!("RRULE:FREQ=DAILY;COUNT={n}\n{extra}")).replace("END:VCALENDAR\r\n", "");
    for (k, title) in other {
        let one = ics("s", title, *k, 10, "");
        let slot = one.lines().find_map(|l| l.strip_prefix("DTSTART")).unwrap();
        doc += &one[one.find("BEGIN:VEVENT").unwrap()..one.find("END:VCALENDAR").unwrap()].replace("SUMMARY", &format!("RECURRENCE-ID{slot}\r\nSUMMARY"));
    }
    doc + "END:VCALENDAR\r\n"
}

#[test]
fn patterns_are_taken_as_written() {
    let hits = |p: &str, t: &str| rule(p, "free").regex().unwrap().is_match(t);
    for (t, want) in [
        ("N dentist", true),
        ("N - Speech Retreat", true),
        ("N. hearing eval", false),
        ("Nora and Sam dinner", false),
        ("N8N demo", false),
        ("Lunch, N late", false),
        ("n dentist", false),
    ] {
        assert_eq!(hits(r"^N\s", t), want, "{t}");
        assert_eq!(hits("^N ", t), want, "{t}: the space at the end counts");
    }
    assert!(hits("(?i)^n ", "N dentist") && hits("(?i)^n ", "n dentist"));
    assert!(hits("late", "Lunch, N late") && !hits("late$", "later"));
}

#[test]
fn wrong_rules_are_named() {
    let bad = |list: &[(&str, &str)]| check(&list.iter().map(|r| rule(r.0, r.1)).collect::<Vec<_>>()).unwrap_err();
    assert!(bad(&[("a", "free"), ("", "free")]).contains("Title rule 2: the pattern is empty"));
    let m = bad(&[("a", "free"), ("b", "skip"), ("(", "free")]);
    assert!(m.contains("Title rule 3: the pattern is not valid: unclosed group"), "{m}");
    assert!(bad(&[("a", "category")]).contains("Title rule 1: the category is empty"));
    assert!(bad(&[("a", "explode")]).contains("Title rule 1: choose an action"));
    assert!(bad(&[(&"a".repeat(501), "free")]).contains("longer than 500"));
    assert!(bad(&[(r"(\w{900}){900}", "free")]).contains("not valid"), "patterns that need too much memory are refused");
    assert!(check(&[rule(" ", "free")]).is_ok(), "one space is a pattern");
}

#[tokio::test]
async fn her_own_appointments_show_but_take_no_time() {
    let e = family().await;
    book(&e, "fam00001", "N dentist", 3, 9);
    book(&e, "fam00002", "N - Speech Retreat", 4, 9);
    book(&e, "fam00003", "N. hearing eval", 5, 9);
    book(&e, "fam00004", "Nora and Sam dinner", 6, 9);
    book(&e, "fam00005", "N8N demo", 7, 9);
    e.poll().await;
    assert_eq!(starts(&e).len(), 5, "no rules, as before");
    // Events that are copied already follow the new rule, though nothing changed over there.
    rules(&e, "Family", &[(r"^N\s", "free")]).await;
    e.poll().await;
    assert_eq!(starts(&e), [on(5, 9), on(6, 9), on(7, 9)]);
    assert_eq!(e.hub_docs().len(), 5);
    for c in e.hub_docs() {
        assert_eq!(c.main().unwrap().is_free(), c.summary().starts_with("N "), "{}", c.summary());
        assert!(!c.to_ics().contains("X-CALMIRROR-RULE"));
    }
    assert!(!e.had("Customer event changed").await, "it was not the customer who changed it");
    at_rest(&e).await;
    // Renamed over there, both ways.
    book(&e, "fam00001", "Dentist", 3, 9);
    book(&e, "fam00005", "N demo", 7, 9);
    e.poll().await;
    assert_eq!(starts(&e), [on(3, 9), on(5, 9), on(6, 9)]);
    at_rest(&e).await;
    rules(&e, "Family", &[]).await;
    e.poll().await;
    assert_eq!(starts(&e).len(), 5);
    assert!(e.hub_docs().iter().all(|c| !c.main().unwrap().is_free()));
    at_rest(&e).await;
    assert!(touched(&e).is_empty());
}

#[tokio::test]
async fn block_time_overrides_free_and_all_day() {
    let e = family().await;
    let day = |n: i64| (chrono::Utc::now().date_naive() + chrono::Duration::days(n)).to_string();
    e.w.lock().unwrap().customer.book(
        "fam00001",
        "Trip",
        &at(3, 9),
        json!({ "start": { "date": day(3) }, "end": { "date": day(5) }, "transparency": "transparent" }),
    );
    e.w.lock().unwrap().customer.book("fam00002", "Trip planning", &at(8, 9), json!({ "transparency": "transparent" }));
    e.w.lock().unwrap().customer.book("fam00003", "Trip off", &at(9, 9), json!({}));
    e.w.lock().unwrap().customer.book(
        "fam00004",
        "Trip declined",
        &at(10, 9),
        json!({ "attendees": [{ "email": "x@y", "self": true, "responseStatus": "declined" }] }),
    );
    e.poll().await;
    assert_eq!(starts(&e), [on(9, 9)]);
    rules(&e, "Family", &[("^Trip", "block")]).await;
    e.poll().await;
    assert_eq!(starts(&e).len(), 3);
    assert!(!e.hub_find("Trip").unwrap().1.main().unwrap().is_free());
    // Cancelled and declined events never take time, also when declined ones are copied.
    e.w.lock().unwrap().customer.cancel("fam00003");
    e.set("skip_declined", "Family", "0").await;
    rules(&e, "Family", &[("^Trip", "block")]).await;
    e.poll().await;
    assert_eq!(starts(&e).len(), 2);
    assert!(e.hub_find("Trip declined").unwrap().1.main().unwrap().is_free());
    at_rest(&e).await;
}

#[tokio::test]
async fn do_not_copy_removes_the_copy_and_brings_it_back() {
    let e = family().await;
    e.set("write_back", "Family", "1").await;
    book(&e, "fam00001", "Secret party", 3, 9);
    book(&e, "fam00002", "Dinner", 4, 9);
    e.poll().await;
    assert_eq!((titles(&e), starts(&e).len()), (vec!["Dinner".to_string(), "Secret party".into()], 2));
    rules(&e, "Family", &[("Secret", "skip")]).await;
    e.poll().await;
    assert_eq!((titles(&e), starts(&e)), (vec!["Dinner".to_string()], vec![on(4, 9)]));
    assert!(e.activity().await.iter().any(|a| a.contains("Secret party|Left out by a title rule")));
    // A new one never appears; one renamed does.
    book(&e, "fam00003", "Secret gift", 5, 9);
    e.poll().await;
    assert_eq!(titles(&e), ["Dinner"]);
    at_rest(&e).await;
    book(&e, "fam00003", "Gift", 5, 9);
    e.poll().await;
    assert_eq!(titles(&e), ["Dinner", "Gift"]);
    // Deleted over there while left out: forgotten here, and nothing else happens.
    e.w.lock().unwrap().customer.cancel("fam00001");
    e.poll().await;
    assert_eq!(e.events().await.len(), 2);
    book(&e, "fam00004", "Secret trip", 6, 9);
    e.poll().await;
    rules(&e, "Family", &[]).await;
    e.poll().await;
    assert_eq!((titles(&e).len(), starts(&e).len()), (3, 3));
    at_rest(&e).await;
    assert!(touched(&e).is_empty(), "{:?}", touched(&e));
}

#[tokio::test]
async fn a_left_out_meeting_gets_no_hold_beside_itself() {
    let e = family().await;
    e.set("write_back", "Family", "1").await;
    e.hub_put("a.ics", &ics("lunch@x", "Lunch", 6, 12, "CATEGORIES:X\n"));
    e.w.lock().unwrap().customer.book("fam00001", "Lunch", &at(6, 12), json!({ "iCalUID": "lunch@x" }));
    rules(&e, "Family", &[("Lunch", "skip")]).await;
    e.poll().await;
    e.poll().await;
    assert_eq!((titles(&e), starts(&e).len()), (vec!["Lunch".to_string()], 1), "the hub's own event is not the customer's to hide");
    assert!(touched(&e).is_empty(), "never written to because of a rule: {:?}", touched(&e));
    // Left out on the calendar that would show it, the other calendar with the same meeting shows it.
    e.source("Feed", "feed", "customer", "feed").await;
    e.w.lock().unwrap().feed = (1, ics("both@x", "Joint", 7, 9, ""));
    e.w.lock().unwrap().customer.book("fam00002", "Joint", &at(7, 9), json!({ "iCalUID": "both@x" }));
    e.poll().await;
    e.poll().await;
    assert_eq!(e.hub_find("Joint").unwrap().1.category(), "Family");
    rules(&e, "Family", &[("Lunch|Joint", "skip")]).await;
    e.poll().await;
    assert_eq!(e.hub_find("Joint").unwrap().1.category(), "Feed");
    assert_eq!(starts(&e).len(), 2);
    assert!(touched(&e).is_empty());
    at_rest(&e).await;
}

#[tokio::test]
async fn categories_follow_the_rules_until_the_owner_chooses() {
    let e = family().await;
    book(&e, "fam00001", "N dentist", 3, 9);
    book(&e, "fam00002", "N haircut", 4, 9);
    book(&e, "fam00003", "Dinner", 5, 9);
    e.poll().await;
    e.hub_edit("N haircut", |c| c.set_category("Mine"));
    e.poll().await;
    rules(&e, "Family", &[(r"^N\s", "free"), ("dentist", "category=Health"), (r"^N\s", "category=Nora")]).await;
    e.poll().await;
    let cat = |t: &str| e.hub_find(t).unwrap().1.category();
    assert_eq!((cat("N dentist"), cat("N haircut"), cat("Dinner")), ("Health".into(), "Mine".into(), "Family".into()));
    assert_eq!(starts(&e), [on(5, 9)], "both actions apply");
    // The other order.
    rules(&e, "Family", &[(r"^N\s", "category=Nora"), ("dentist", "category=Health")]).await;
    e.poll().await;
    assert_eq!((cat("N dentist"), starts(&e).len()), ("Nora".into(), 3));
    at_rest(&e).await;
    rules(&e, "Family", &[]).await;
    e.poll().await;
    assert_eq!((cat("N dentist"), cat("N haircut")), ("Family".into(), "Mine".into()));
    at_rest(&e).await;
}

#[tokio::test]
async fn the_higher_rule_wins_a_conflict() {
    let e = family().await;
    book(&e, "fam00001", "N dentist", 3, 9);
    for (list, want) in [
        (["free", "block", "skip"], (1, 0)),
        (["block", "skip", "free"], (1, 1)),
        (["skip", "free", "block"], (0, 0)),
        (["category=X", "block", "free"], (1, 1)),
    ] {
        rules(&e, "Family", &list.map(|a| ("dentist", a))).await;
        e.poll().await;
        assert_eq!((e.hub_docs().len(), starts(&e).len()), want, "{list:?}");
        at_rest(&e).await;
    }
}

#[tokio::test]
async fn occurrences_are_decided_one_by_one() {
    let e = Env::pair().await;
    e.source("Feed", "feed", "customer", "feed").await;
    let n = std::cell::Cell::new(0);
    let feed = |doc: String| {
        n.set(n.get() + 1);
        e.w.lock().unwrap().feed = (n.get(), doc);
    };
    let slots = |e: &Env| -> Vec<i64> {
        let mut v: Vec<i64> = e.hub_docs().iter().flat_map(|c| c.occurrences(None, None, 99).0).map(|o| o.start.timestamp()).collect();
        v.sort();
        v
    };
    let days = |d: &[i64]| d.iter().map(|d| on(*d, 10)).collect::<Vec<_>>();
    // One occurrence of a busy series, then the opposite.
    feed(series("Gym", 4, &[(4, "N gym")], ""));
    rules(&e, "Feed", &[(r"^N\s", "free")]).await;
    e.poll().await;
    assert_eq!((slots(&e), starts(&e)), (days(&[3, 4, 5, 6]), days(&[3, 5, 6])));
    at_rest(&e).await;
    feed(series("N gym", 4, &[(4, "Gym")], ""));
    e.poll().await;
    assert_eq!((slots(&e), starts(&e)), (days(&[3, 4, 5, 6]), days(&[4])));
    // The same with "Do not copy".
    rules(&e, "Feed", &[(r"^N\s", "skip")]).await;
    e.poll().await;
    assert_eq!((slots(&e), starts(&e)), (days(&[4]), days(&[4])));
    assert_eq!(titles(&e), ["Gym"]);
    at_rest(&e).await;
    feed(series("N gym", 4, &[(4, "Gym"), (6, "Swim")], ""));
    e.poll().await;
    assert_eq!((slots(&e), starts(&e)), (days(&[4, 6]), days(&[4, 6])));
    at_rest(&e).await;
    feed(series("Gym", 4, &[(4, "N gym")], ""));
    e.poll().await;
    assert_eq!((slots(&e), starts(&e)), (days(&[3, 5, 6]), days(&[3, 5, 6])));
    at_rest(&e).await;
    feed(series("Gym", 2, &[(3, "N gym"), (4, "N swim")], ""));
    e.poll().await;
    assert!(e.hub_docs().is_empty() && starts(&e).is_empty(), "every occurrence is left out");
    at_rest(&e).await;
    // Blocked for one occurrence of a free series; the category is that of the series' title.
    feed(series("Gym", 4, &[(4, "N gym")], "TRANSP:TRANSPARENT\n"));
    rules(&e, "Feed", &[(r"^N\s", "block"), (r"^N\s", "category=Nora"), ("Gym", "category=Sport")]).await;
    e.poll().await;
    assert_eq!((slots(&e).len(), starts(&e)), (4, days(&[4])));
    assert_eq!(e.hub_find("Gym").unwrap().1.category(), "Sport");
    at_rest(&e).await;
}

#[tokio::test]
async fn rules_work_when_only_the_time_is_copied() {
    let e = family().await;
    e.set("copy_level", "Family", "time_only").await;
    book(&e, "fam00001", "N dentist", 3, 9);
    book(&e, "fam00002", "Secret party", 4, 9);
    book(&e, "fam00003", "Dinner", 5, 9);
    let list = [(r"^N\s", "free"), ("Secret", "skip"), ("Dinner", "category=Eat"), ("(", "free")];
    rules(&e, "Family", &list[..3]).await;
    e.poll().await;
    assert_eq!((titles(&e), starts(&e)), (vec!["Family".to_string(); 2], vec![on(5, 9)]));
    assert_eq!(e.hub_docs().iter().filter(|c| c.category() == "Eat").count(), 1);
    at_rest(&e).await;
    let src = e.e.db.source("Family").await.unwrap().unwrap();
    let found = e.e.title_matches(&src, &list.map(|r| rule(r.0, r.1))).await.unwrap();
    assert_eq!(found.iter().map(|f| (f.count, f.items.len())).collect::<Vec<_>>(), [(1, 0), (1, 0), (1, 0), (0, 0)]);
    assert!(found[3].error.contains("not valid"));
    let stored = format!("{:?}{:?}", e.events().await, e.activity().await);
    assert!(["dentist", "Secret", "Dinner"].iter().all(|t| !stored.contains(t)), "no title is stored");
}

#[tokio::test]
async fn matches_show_what_is_to_come() {
    let e = Env::pair().await;
    let src = e.source("Feed", "feed", "customer", "feed").await;
    let part = |x: String| x[x.find("BEGIN:VEVENT").unwrap()..x.find("END:VCALENDAR").unwrap()].to_string();
    let doc = series("Gym", 9, &[(5, "N gym")], "").replace("END:VCALENDAR\r\n", "")
        + &part(ics("old", "N old", -9, 9, ""))
        + &part(ics("gone", "N gone", 9, 9, "STATUS:CANCELLED\n"))
        + &part(ics("ever", "N forever", -30, 9, "RRULE:FREQ=WEEKLY\n"))
        + "END:VCALENDAR\r\n";
    e.w.lock().unwrap().feed = (1, doc);
    let f = e.e.title_matches(&src, &[rule(r"^N\s", "skip"), rule("Gym", "free")]).await.unwrap();
    let show = |i: usize| f[i].items.iter().map(|h| (h.title.as_str(), h.start, h.series)).collect::<Vec<_>>();
    assert_eq!(f[0].count, 2);
    assert!(show(0).contains(&("N gym", on(5, 10), true)));
    assert!(show(0).iter().any(|h| h.0 == "N forever" && h.1 >= cal_mirror::db::now() - 3600 && h.1 < on(8, 0)));
    assert_eq!(show(1), [("Gym", on(3, 10), true)]);
    assert!(e.events().await.is_empty(), "looking stores nothing");
}

#[tokio::test]
async fn rules_saved_during_a_poll_are_not_passed_over() {
    let e = family().await;
    book(&e, "fam00001", "N dentist", 3, 9);
    let before = e.e.db.source("Family").await.unwrap().unwrap();
    rules(&e, "Family", &[(r"^N\s", "free")]).await;
    // This poll started with the source as it was.
    e.e.poll_and_note(&before, false).await.unwrap();
    assert_eq!(starts(&e).len(), 1);
    assert!(e.e.mem.lock().unwrap().next_poll["Family"] <= std::time::Instant::now(), "read again at once");
    e.poll().await;
    assert!(starts(&e).is_empty());
    at_rest(&e).await;
}

#[test]
fn what_is_left_of_a_series() {
    let mark = |mut c: Cal, slots: &[usize], master: bool| {
        for i in slots {
            c.0.comps.iter_mut().filter(|x| x.rid().is_some()).nth(*i).unwrap().set("X-CALMIRROR-RULE", "SKIP");
        }
        if master {
            c.master_mut().unwrap().set("X-CALMIRROR-RULE", "SKIP");
        }
        c
    };
    let c = Cal::parse(&series("A", 5, &[(4, "B"), (6, "C")], "")).unwrap().normalize();
    let left = |slots: &[usize], master| mark(c.clone(), slots, master).shown().map_or(0, |c| c.occurrences(None, None, 99).0.len());
    assert_eq!([left(&[], false), left(&[0], false), left(&[0, 1], false), left(&[], true), left(&[1], true), left(&[0, 1], true)], [5, 4, 3, 2, 1, 0]);
    assert!(mark(c.clone(), &[1], true).shown().unwrap().main().unwrap().rid().is_none(), "one alone is an ordinary event");
}
