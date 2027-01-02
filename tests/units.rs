//! Rules, order of revisions, holds, time zones and back-off, without any server.
use cal_mirror::db::{Rule, Signature};
use cal_mirror::ics::{Cal, Comp, When};
use cal_mirror::itip::{apply_request, first_request, Merge};
use cal_mirror::rules::{category, Facts};

fn ev(extra: &str) -> Cal {
    Cal::parse(&format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nBEGIN:VEVENT\r\nUID:u\r\nDTSTAMP:20310101T000000Z\r\nSUMMARY:S\r\n{}END:VEVENT\r\nEND:VCALENDAR\r\n",
        extra.replace('\n', "\r\n")
    ))
    .unwrap()
    .normalize()
}
const T: &str = "DTSTART:20310107T190000Z\nDTEND:20310107T200000Z\n";

#[test]
fn the_first_matching_rule_wins() {
    let r = |k: &str, p: &str, c: &str| Rule { id: String::new(), position: 0, kind: k.into(), pattern: p.into(), category: c.into() };
    let sigs = [("Boardy", "organizer", "boardy@boardy.ai"), ("cal.com", "uid", "@cal.com")].map(|s| Signature {
        name: s.0.into(),
        match_field: s.1.into(),
        pattern: s.2.into(),
    });
    let rules = [
        r("created_by", "boardy", "Boardy"),
        r("created_by", "cal.com", "Bookings"),
        r("organizer_domain", "acme.example", "Acme"),
        r("invited_address", "Me@one.example", "Me"),
        r("fallback", "", "Rest"),
    ];
    let cat = |x: &str, who: &str| category(&rules, &sigs, &Facts { cal: &ev(&format!("{T}{x}")), invited: who });
    assert_eq!(cat("ORGANIZER:mailto:Boardy@boardy.ai\n", "me@one.example"), "Boardy");
    assert_eq!(cat("ORGANIZER:mailto:x@ACME.example\n", "me@one.example"), "Acme");
    assert_eq!(cat("ORGANIZER:mailto:x@notacme.example\n", ""), "Rest", "a domain is matched whole");
    assert_eq!(cat("ORGANIZER:mailto:x@y.example\n", "me@one.example"), "Me");
    assert_eq!(cat("", ""), "Rest");
}

#[test]
fn revisions_apply_in_order_only() {
    let who = "me@one.example";
    let v = |seq: u32, stamp: &str, t: &str, title: &str| ev(&format!("{t}SEQUENCE:{seq}\nLOCATION:{title}\n")).to_ics().replace("20310101T000000Z", stamp);
    let doc = |s: String| Cal::parse(&s).unwrap().normalize();
    let mut k = first_request(doc(v(1, "20310102T000000Z", T, "A")), who);
    let moved = T.replace("T19", "T18");
    assert_eq!(apply_request(&mut k, &doc(v(0, "20310105T000000Z", &moved, "old")), who), Merge::Ignored);
    assert_eq!(apply_request(&mut k, &doc(v(1, "20310102T000000Z", T, "same")), who), Merge::Ignored);
    assert_eq!(apply_request(&mut k, &doc(v(1, "20310103T000000Z", T, "B")), who), Merge::Updated);
    k.master_mut().unwrap().attendee_mut(who).unwrap().set_param("PARTSTAT", "ACCEPTED");
    assert_eq!(apply_request(&mut k, &doc(v(2, "20310101T000000Z", T, "C")), who), Merge::Updated);
    assert_eq!(k.main().unwrap().partstat(who).as_deref(), Some("accepted"));
    assert_eq!(apply_request(&mut k, &doc(v(3, "20310104T000000Z", &moved, "D")), who), Merge::Moved);
    assert_eq!(k.main().unwrap().partstat(who).as_deref(), Some("needs-action"));
}

#[test]
fn a_hold_has_times_and_a_title_only() {
    let c = ev(&format!("{T}DESCRIPTION:d\nLOCATION:l\nATTENDEE:mailto:a@b.example\nX-ANY:x\nTRANSP:TRANSPARENT\nBEGIN:VALARM\nACTION:DISPLAY\nEND:VALARM\n"));
    let h = c.hold("h", "BLOCKED", |_| false);
    let m = h.main().unwrap();
    let mut names: Vec<&str> = m.props.iter().map(|p| p.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["DTEND", "DTSTAMP", "DTSTART", "SUMMARY", "TRANSP", "UID"]);
    assert!(m.comps.is_empty());
    assert_eq!((m.text("SUMMARY"), m.text("TRANSP")), ("BLOCKED", "OPAQUE"));
    assert_eq!(h.time_fp(), c.time_fp());
}

#[test]
fn a_series_keeps_its_wall_time_across_clock_changes() {
    let c = ev("DTSTART;TZID=America/New_York:20310302T090000\nDTEND;TZID=America/New_York:20310302T100000\nRRULE:FREQ=WEEKLY;COUNT=3\n");
    let h: Vec<String> = c.occurrences(None, None, 9).0.iter().map(|o| o.start.format("%d %H").to_string()).collect();
    assert_eq!(h, ["02 14", "09 13", "16 13"], "the clocks change on 9 March 2031");
}

#[test]
fn values_survive_writing_and_reading() {
    for t in
        ["plain", "a, b; c\\d", "two\nlines", "“quotes” and 🏔 — long enough to be folded over more than one line of output, twice at least, yes", "trailing\\"]
    {
        let mut c = ev(T);
        c.master_mut().unwrap().set("SUMMARY", t);
        c.set_category(t);
        let s = c.to_ics();
        assert!(s.split("\r\n").all(|l| l.len() <= 75), "lines are folded");
        let d = Cal::parse(&s).unwrap();
        assert_eq!(d.summary(), t);
        if !t.contains('\n') {
            assert_eq!(d.category(), t);
        }
    }
    // A title cannot add lines of its own.
    let mut c = ev(T);
    c.master_mut().unwrap().set("SUMMARY", "x\r\nATTENDEE:mailto:evil@x.example");
    assert!(Cal::parse(&c.to_ics()).unwrap().main().unwrap().prop("ATTENDEE").is_none());
}

#[test]
fn hostile_input_is_survived() {
    for rule in [
        "FREQ=SECONDLY",
        "FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30",
        "FREQ=DAILY;INTERVAL=0",
        "FREQ=WEEKLY;COUNT=99999999",
        "FREQ=MONTHLY;BYDAY=é",
        "FREQ=",
        "BYDAY=ü",
    ] {
        let t = std::time::Instant::now();
        let c = ev(&format!("{T}RRULE:{rule}\n"));
        let _ = (c.full_fp(), c.span(), c.hold("h", "B", |_| false).to_ics());
        let _ = cal_mirror::ics::rule_words(rule, &When::Utc(Default::default()));
        let _ = cal_mirror::adapters::m365::rule_to(rule, &When::Utc(Default::default()));
        assert!(t.elapsed().as_secs() < 3, "{rule} took {:?}", t.elapsed());
    }
    for text in [
        "",
        "BEGIN:VCALENDAR",
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART:99999999T999999\r\nEND:VEVENT\r\nEND:VCALENDAR",
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART;TZID=:20310101T000000\r\nDURATION:P99999999999W\r\nEND:VEVENT\r\nEND:VCALENDAR",
    ] {
        if let Ok(c) = Cal::parse(text) {
            let _ = (c.clone().normalize().full_fp(), c.span());
        }
    }
}

#[test]
fn back_off_is_capped() {
    use cal_mirror::jobs::backoff;
    assert_eq!([0, 1, 2, 3, 4, 50].map(|f| backoff(20, f)), [20, 40, 80, 160, 200, 200]);
    assert_eq!([0, 1, 2, 9].map(|f| backoff(600, f)), [600, 1200, 1800, 1800]);
}

#[test]
fn microsoft_rules_go_there_and_back() {
    use cal_mirror::adapters::m365::{rule_from, rule_to};
    let s = When::Zoned("2031-01-06T09:30:00".parse().unwrap(), chrono_tz::America::New_York);
    for r in [
        "FREQ=DAILY;INTERVAL=3;COUNT=5",
        "FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20310301T143000Z",
        "FREQ=MONTHLY;BYDAY=1MO",
        "FREQ=MONTHLY;BYDAY=-1FR;COUNT=4",
        "FREQ=MONTHLY;BYMONTHDAY=6",
        "FREQ=YEARLY",
    ] {
        let back = rule_from(&rule_to(r, &s).unwrap()).unwrap();
        let times = |r: &str| cal_mirror::ics::expand_rule(s.tz(), s.naive(), false, r, None, None, 12);
        assert_eq!(times(&back), times(r), "{r} became {back}");
    }
    assert!(rule_to("FREQ=MONTHLY;BYMONTHDAY=1,15", &s).is_none(), "what Graph cannot say is refused, not approximated");
    let _ = Comp::new("X");
}

/// What is left from a day on, against a plain filter over all occurrences.
/// `SCOPE_SEEDS` lengthens it, `SCOPE_FROM` moves it.
#[test]
fn a_start_day_keeps_exactly_the_later_occurrences() {
    let env = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let (from, n) = (env("SCOPE_FROM", 0), env("SCOPE_SEEDS", 320));
    std::thread::scope(|s| {
        for k in 0..8 {
            s.spawn(move || (from + k..from + n).step_by(8).for_each(start_day));
        }
    });
}

fn start_day(seed: u64) {
    use rand::seq::IndexedRandom;
    use rand::{rngs::StdRng, RngExt, SeedableRng};
    let z = cal_mirror::tz::default_tz();
    {
        let r = &mut StdRng::seed_from_u64(seed);
        let days = r.random_bool(0.2);
        // 2030 to 2031 in New York crosses four clock changes; 02:30 does not exist on two of the days.
        let start = chrono::NaiveDate::from_ymd_opt(2030, 1, 1).unwrap() + chrono::Duration::days(r.random_range(0..200));
        let time = *["T090000", "T023000", "T230000", "T013000"].choose(r).unwrap();
        let rule = *[
            "FREQ=DAILY",
            "FREQ=DAILY;INTERVAL=3",
            "FREQ=WEEKLY",
            "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH,SU",
            "FREQ=WEEKLY;INTERVAL=2;BYDAY=TU,SA;WKST=SU",
            "FREQ=MONTHLY",
            "FREQ=MONTHLY;BYDAY=2TU",
            "FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1",
            "FREQ=YEARLY",
            "",
        ]
        .choose(r)
        .unwrap();
        let line = |n: &str, d: chrono::NaiveDate, t: &str| {
            if days {
                format!("{n};VALUE=DATE:{}\n", d.format("%Y%m%d"))
            } else {
                format!("{n};TZID=America/New_York:{}{t}\n", d.format("%Y%m%d"))
            }
        };
        let until = start + chrono::Duration::days(r.random_range(20..500));
        let rule = match r.random_range(0..3) {
            _ if rule.is_empty() => String::new(),
            0 => format!("RRULE:{rule}\n"),
            1 => format!("RRULE:{rule};COUNT={}\n", r.random_range(1..60)),
            _ if days => format!("RRULE:{rule};UNTIL={}\n", until.format("%Y%m%d")),
            _ => format!("RRULE:{rule};UNTIL={}T120000Z\n", until.format("%Y%m%d")),
        };
        let hours = r.random_range(1..30);
        let end = if days { line("DTEND", start + chrono::Duration::days(1 + hours % 3), "") } else { format!("DURATION:PT{hours}H\n") };
        let mut head = format!("{}{end}{rule}", line("DTSTART", start, time));
        if rule.is_empty() || r.random_bool(0.2) {
            for _ in 0..2 {
                head += &line("RDATE", start + chrono::Duration::days(r.random_range(1..300)), time);
            }
        }
        let base = ev(&head);
        let far = chrono::DateTime::from_timestamp(1_988_150_400, 0).unwrap(); // 2033
        let slots = base.occurrences(None, Some(far), 5000).0;
        if slots.is_empty() {
            return;
        }
        let mut c = base.clone();
        let mut used = std::collections::BTreeSet::new();
        for _ in 0..r.random_range(0..5) {
            let s = slots[r.random_range(0..slots.len().min(40))].slot;
            if !used.insert(s) {
                continue;
            }
            match r.random_range(0..4) {
                0 => c.exclude(s),
                k => {
                    let Some(mut o) = cal_mirror::itip::occurrence(&c, s) else { continue };
                    if k == 1 {
                        o.set("STATUS", "CANCELLED");
                    } else {
                        let by = chrono::Duration::days(r.random_range(-200..200));
                        let (a, b) = (o.start().unwrap().plus(by), o.end().unwrap().plus(by));
                        o.set_when("DTSTART", &a);
                        o.set_when("DTEND", &b);
                    }
                    c.0.comps.push(o);
                }
            }
        }
        let day = start + chrono::Duration::days(r.random_range(-10..500));
        let midnight = day.and_hms_opt(0, 0, 0).unwrap();
        let edge = if days { midnight.and_utc() } else { cal_mirror::tz::to_utc(z, midnight) };
        let list = |c: &Cal| c.occurrences(None, Some(far), 5000).0.into_iter().map(|o| (o.start, o.end)).collect::<Vec<_>>();
        let want: Vec<_> = list(&c).into_iter().filter(|o| o.1 > edge || o.0 >= edge).collect();
        let got = c.from_day(day);
        let have = got.as_ref().map(list).unwrap_or_default();
        assert_eq!(have, want, "seed {seed}, from {day}:\n{}\nbecame\n{}", c.to_ics(), got.map(|g| g.to_ics()).unwrap_or_default());
        // Asking again changes nothing, and it survives being written and read.
        if let Some(g) = c.from_day(day) {
            let again = g.from_day(day).unwrap_or_else(|| panic!("seed {seed}, from {day}:\n{}\nbecame\n{}", c.to_ics(), g.to_ics()));
            assert_eq!(again.time_fp(), g.time_fp(), "seed {seed}");
            assert_eq!(list(&Cal::parse(&g.to_ics()).unwrap().normalize()), want, "seed {seed}");
        }
    }
}

#[test]
fn a_series_can_start_on_the_night_the_clocks_go_back() {
    // 01:30 comes twice on 3 November 2030.
    let c = ev("DTSTART;TZID=America/New_York:20300106T013000\nDTEND;TZID=America/New_York:20300106T023000\nRRULE:FREQ=WEEKLY;COUNT=50\n");
    let got = c.from_day(chrono::NaiveDate::from_ymd_opt(2030, 11, 1).unwrap()).unwrap();
    let list = |c: &Cal| c.occurrences(None, None, 99).0.into_iter().map(|o| o.start).collect::<Vec<_>>();
    assert_eq!(list(&got), list(&c)[43..]);
}

/// The offset an app finds that knows a zone only by the definition in the document: that of the
/// last change before the event. Without one, apps fall back to UTC.
fn offset_by_definition(doc: &Cal, tzid: &str, local: chrono::NaiveDateTime) -> Option<String> {
    let def = doc.0.comps.iter().find(|c| c.name == "VTIMEZONE" && c.text("TZID") == tzid)?;
    let mut last: Option<(chrono::NaiveDateTime, String)> = None;
    for c in &def.comps {
        let start = cal_mirror::ics::parse_naive(c.text("DTSTART")).unwrap();
        let until = Some(local.and_utc());
        let onsets = match c.get("RRULE") {
            Some(r) => cal_mirror::ics::expand_rule(chrono_tz::Tz::UTC, start, false, r, None, until, 100).iter().map(|d| d.naive_utc()).collect(),
            None => vec![start],
        };
        for o in onsets.into_iter().filter(|o| *o <= local) {
            if last.as_ref().is_none_or(|(l, _)| o > *l) {
                last = Some((o, c.text("TZOFFSETTO").to_string()));
            }
        }
    }
    last.map(|l| l.1)
}

#[test]
fn a_zone_definition_covers_the_event_it_comes_with() {
    use chrono::{Offset, TimeZone};
    for zone in ["America/Chicago", "America/Los_Angeles", "Europe/Berlin", "Australia/Sydney", "Asia/Kolkata", "UTC"] {
        let z: chrono_tz::Tz = zone.parse().unwrap();
        for (y, m, d) in (2026..2029).flat_map(|y| (1..13).flat_map(move |m| [1, 15, 28].map(move |d| (y, m, d)))) {
            let local = chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(14, 30, 0).unwrap();
            let at = local.format("%Y%m%dT%H%M%S");
            let text = ev(&format!("DTSTART;TZID={zone}:{at}\nDURATION:PT15M\n")).to_ics();
            let doc = Cal::parse(&text).unwrap();
            let o = z.from_local_datetime(&local).unwrap().offset().fix().local_minus_utc();
            let want = format!("{}{:02}{:02}", if o < 0 { '-' } else { '+' }, o.abs() / 3600, o.abs() % 3600 / 60);
            assert_eq!(offset_by_definition(&doc, zone, local), Some(want), "{zone} {at}");
            assert!(doc.zones_cover(), "{zone} {at}");
        }
    }
}
