//! Invitations as documents: merging requests and cancellations, reading answers, building mail.
use crate::ics::{Cal, Comp, Prop, When};
use chrono::{DateTime, Utc};

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Merge {
    /// Older than, or the same as, what is known.
    Ignored,
    /// Content changed; the owner's answers stand.
    Updated,
    /// The time changed; the owner must answer again.
    Moved,
}

/// Lower or equal revision than `old`?
fn stale(new: &Comp, old: &Comp) -> bool {
    (new.seq(), new.stamp()) <= (old.seq(), old.stamp())
}

pub(crate) fn ensure_attendee(c: &mut Comp, who: &str, status: &str) {
    if c.attendee(who).is_none() {
        // Reached the owner through a list or an alias: name them, so that calendar apps offer an answer.
        let mut p = Prop::new("ATTENDEE", &format!("mailto:{who}"));
        p.set_param("ROLE", "REQ-PARTICIPANT");
        c.props.push(p);
    }
    let p = c.attendee_mut(who).unwrap();
    p.set_param("PARTSTAT", &status.to_uppercase());
    if status == "needs-action" {
        p.set_param("RSVP", "TRUE");
    }
}

/// A first REQUEST as it is put on the hub.
pub fn first_request(mut cal: Cal, who: &str) -> Cal {
    cal.0.remove("METHOD");
    for c in cal.events_mut() {
        ensure_attendee(c, who, "needs-action");
    }
    cal
}

/// Apply a later REQUEST to the known event.
pub fn apply_request(known: &mut Cal, new: &Cal, who: &str) -> Merge {
    let before = known.time_fp();
    let mut result = Merge::Ignored;
    if let Some(m) = new.master() {
        match known.master() {
            Some(old) if stale(m, old) => {}
            old => {
                let status = old.and_then(|o| o.partstat(who)).unwrap_or("needs-action".into());
                let rule = |c: &Comp| (c.start(), c.end(), c.get("RRULE").map(str::to_string));
                let same_rule = old.is_some_and(|o| rule(o) == rule(m));
                let mut m = m.clone();
                ensure_attendee(&mut m, who, &status);
                // Exceptions belong to the old pattern; they survive only while it does.
                known.0.comps.retain(|c| c.name != "VEVENT" || (c.rid().is_some() && same_rule));
                known.0.comps.insert(0, m);
                result = Merge::Updated;
            }
        }
    }
    for o in new.overrides() {
        let slot = o.rid().map(|r| r.utc());
        let base = known.at(slot).or(known.master());
        // An exception is newer than the series it was cut from when it carries a new revision,
        // or when its slot has no exception yet.
        if known.at(slot).is_some_and(|k| stale(o, k)) || known.master().is_some_and(|m| known.at(slot).is_none() && o.seq() < m.seq()) {
            continue;
        }
        let unchanged = known.at(slot).is_none()
            && result == Merge::Ignored
            && known.master().is_some_and(|m| stale(o, m) && o.start().map(|s| s.utc()) == slot && o.text("SUMMARY") == m.text("SUMMARY"));
        if unchanged {
            continue;
        }
        let moved = known.at(slot).map_or(o.start().map(|s| s.utc()) != slot, |k| (k.start(), k.end()) != (o.start(), o.end()));
        let status = if moved { "needs-action".into() } else { base.and_then(|b| b.partstat(who)).unwrap_or("needs-action".into()) };
        let mut o = o.clone();
        ensure_attendee(&mut o, who, &status);
        if let Some(s) = slot {
            known.exclude(s);
            unexclude(known, s);
        }
        known.0.comps.push(o);
        if result == Merge::Ignored {
            result = Merge::Updated;
        }
    }
    if result != Merge::Ignored && known.time_fp() != before {
        let only_exceptions = new.master().is_none() && known.master().is_some();
        if !only_exceptions {
            for c in known.events_mut() {
                ensure_attendee(c, who, "needs-action");
            }
        }
        result = Merge::Moved;
    }
    result
}

fn unexclude(cal: &mut Cal, slot: DateTime<Utc>) {
    if let Some(m) = cal.master_mut() {
        let keep: Vec<DateTime<Utc>> = crate::ics::dates(m, "EXDATE").into_iter().filter(|d| *d != slot).collect();
        if let Some(s) = m.start() {
            m.remove("EXDATE");
            m.props.extend(keep.into_iter().map(|d| s.like(d).prop("EXDATE")));
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Cancel {
    Ignored,
    Occurrences,
    Whole,
}

/// Apply a CANCEL to the known event.
pub fn apply_cancel(known: &mut Cal, new: &Cal) -> Cancel {
    if let Some(m) = new.master() {
        return if known.main().is_some_and(|k| m.seq() < k.seq()) { Cancel::Ignored } else { Cancel::Whole };
    }
    let mut hit = false;
    for o in new.overrides() {
        let Some(slot) = o.rid().map(|r| r.utc()) else { continue };
        let current = known.at(Some(slot));
        if current.is_some_and(|k| o.seq() < k.seq()) {
            continue;
        }
        let present = current.is_some() || known.occurrences(Some(slot), Some(slot + chrono::Duration::seconds(1)), 5).0.iter().any(|x| x.slot == slot);
        if present {
            known.exclude(slot);
            hit = true;
        }
    }
    if known.events().next().is_none() {
        Cancel::Whole
    } else if hit {
        Cancel::Occurrences
    } else {
        Cancel::Ignored
    }
}

/// A change of the owner's status, for the whole event or one occurrence.
#[derive(Debug, PartialEq, Clone)]
pub struct Answer {
    pub slot: Option<DateTime<Utc>>,
    pub status: String,
}

/// The answer in words, as the console and mails show it.
pub fn word(status: &str) -> &'static str {
    match status {
        "accepted" => "Accepted",
        "tentative" => "Tentative",
        _ => "Declined",
    }
}

/// Compare the owner's statuses on the hub with the known ones and take over the differences.
pub fn take_answers(known: &mut Cal, hub: &Cal, who: &str) -> Vec<Answer> {
    let mut out: Vec<Answer> = vec![];
    let base = known.main().and_then(|m| m.partstat(who));
    if let (Some(h), Some(old)) = (hub.main().and_then(|m| m.partstat(who)), &base) {
        let slot = hub.main().and_then(|m| m.rid()).map(|r| r.utc());
        if h != *old && matches!(h.as_str(), "accepted" | "tentative" | "declined") && known.at(slot).is_some() {
            out.push(Answer { slot, status: h });
        }
    }
    let whole = out.first().filter(|a| a.slot.is_none()).map(|a| a.status.clone());
    for o in hub.overrides() {
        let slot = o.rid().map(|r| r.utc());
        if out.iter().any(|a| a.slot == slot) {
            continue;
        }
        let Some(st) = o.partstat(who).filter(|s| matches!(s.as_str(), "accepted" | "tentative" | "declined")) else { continue };
        let old = known.at(slot).and_then(|k| k.partstat(who)).or(base.clone());
        if old.as_ref() != Some(&st) && whole.as_ref() != Some(&st) {
            out.push(Answer { slot, status: st });
        }
    }
    for a in &out {
        if a.slot.is_none() {
            // Answering a series answers its exceptions, as calendar apps do.
            for c in known.events_mut() {
                ensure_attendee(c, who, &a.status);
            }
        }
    }
    for a in out.iter().filter(|a| a.slot.is_some()) {
        if known.at(a.slot).is_none() {
            let Some(o) = occurrence(known, a.slot.unwrap()) else { continue };
            known.0.comps.push(o);
        }
        if let Some(c) = known.at_mut(a.slot) {
            ensure_attendee(c, who, &a.status);
        }
    }
    out
}

/// One occurrence of a series as an event of its own.
pub fn occurrence(cal: &Cal, slot: DateTime<Utc>) -> Option<Comp> {
    let m = cal.master()?;
    let (s, e) = (m.start()?, m.end()?);
    let mut o = m.clone();
    for n in ["RRULE", "RDATE", "EXDATE", "DURATION"] {
        o.remove(n);
    }
    o.set_when("DTSTART", &s.like(slot));
    o.set_when("DTEND", &s.like(slot + (e.utc() - s.utc())));
    o.set_when("RECURRENCE-ID", &s.like(slot));
    Some(o)
}

/// Best-effort name of the app that last changed an event.
pub fn answered_on(cal: &Cal) -> &'static str {
    let id = cal.0.text("PRODID").to_lowercase();
    let moz = cal.events().any(|e| e.props.iter().any(|p| p.name.starts_with("X-MOZ-")));
    let has = |s: &str| id.contains(s);
    if has("appgenix") || has("business calendar") || has("bizcal") {
        "Business Calendar"
    } else if has("mozilla") || has("thunderbird") || moz {
        "Thunderbird"
    } else if has("apple") {
        "Apple Calendar"
    } else if has("cal-mirror") {
        "Unknown"
    } else if has("davx5") {
        "Android"
    } else {
        "Unknown"
    }
}

fn copy(from: &Comp, to: &mut Comp, names: &[&str]) {
    to.props.extend(from.props.iter().filter(|p| names.contains(&p.name.as_str())).cloned());
}

fn stamp(c: &mut Comp, at: i64) {
    let t = DateTime::from_timestamp(at, 0).unwrap_or_default().naive_utc();
    c.set_when("DTSTAMP", &When::Utc(t));
}

/// An iTIP REPLY for one answer.
pub fn reply(known: &Cal, a: &Answer, who: &str, at: i64) -> Option<Cal> {
    let c = known.at(a.slot).or(known.master())?;
    let mut n = Comp::new("VEVENT");
    copy(c, &mut n, &["UID", "SEQUENCE", "ORGANIZER", "SUMMARY", "DTSTART", "DTEND", "DURATION", "RECURRENCE-ID"]);
    stamp(&mut n, at);
    let mut p = Prop::new("ATTENDEE", &format!("mailto:{who}"));
    if let Some(cn) = c.attendee(who).and_then(|x| x.param("CN")) {
        p.set_param("CN", cn);
    }
    p.set_param("PARTSTAT", &a.status.to_uppercase());
    n.props.push(p);
    Some(envelope("REPLY", vec![n]))
}

fn envelope(method: &str, comps: Vec<Comp>) -> Cal {
    let mut cal = Cal::new();
    cal.0.set("METHOD", method);
    cal.0.comps = comps;
    cal
}

/// The owner's event as a REQUEST, without anything private to the hub.
pub fn request(event: &Cal, seq: i64, at: i64) -> Cal {
    let comps = event
        .events()
        .map(|e| {
            let mut n = Comp::new("VEVENT");
            copy(
                e,
                &mut n,
                &[
                    "UID",
                    "SUMMARY",
                    "DESCRIPTION",
                    "LOCATION",
                    "DTSTART",
                    "DTEND",
                    "DURATION",
                    "RRULE",
                    "RDATE",
                    "EXDATE",
                    "RECURRENCE-ID",
                    "ORGANIZER",
                    "ATTENDEE",
                    "STATUS",
                    "URL",
                ],
            );
            n.set("SEQUENCE", &seq.to_string());
            stamp(&mut n, at);
            n
        })
        .collect();
    envelope("REQUEST", comps)
}

pub fn cancel(event: &Cal, seq: i64, guests: &[String], at: i64) -> Cal {
    let mut c = Comp::new("VEVENT");
    if let Some(e) = event.main() {
        copy(e, &mut c, &["UID", "SUMMARY", "DTSTART", "DTEND", "DURATION", "ORGANIZER"]);
    }
    c.props.extend(guests.iter().map(|g| Prop::new("ATTENDEE", &format!("mailto:{g}"))));
    c.set("SEQUENCE", &seq.to_string());
    c.set("STATUS", "CANCELLED");
    stamp(&mut c, at);
    envelope("CANCEL", vec![c])
}

/// Guests of an event organised by the owner, as addresses.
pub fn guests(cal: &Cal, identities: &[String]) -> Vec<String> {
    let mut v: Vec<String> =
        cal.events().flat_map(|e| e.all("ATTENDEE").map(|a| a.address()).collect::<Vec<_>>()).filter(|a| a.contains('@') && !identities.contains(a)).collect();
    v.sort();
    v.dedup();
    v
}

/// What must change before guests are told again.
pub fn material(cal: &Cal) -> String {
    crate::ics::hash(&format!("{}|{}", cal.core_fp(), cal.main().map_or("", |m| m.text("LOCATION"))))
}
