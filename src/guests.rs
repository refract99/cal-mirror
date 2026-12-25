//! What the guests of someone else's event, or of a booking, have answered.
use crate::ics::{Cal, Prop};

/// A guest's answer as Google and Microsoft report it. Kept apart from PARTSTAT, which stands for the
/// owner's own answer on these calendars. `SELF` marks the owner.
pub const ANSWER: &str = "X-ANSWER";
/// On a stored event: every guest has declined.
pub const DECLINED: &str = "X-CALMIRROR-DECLINED";
pub const PREFIX: &str = "DECLINED: ";

/// In lower case; empty when unknown.
pub fn answer(a: &Prop) -> String {
    a.param(ANSWER).or(a.param("PARTSTAT")).unwrap_or("").to_lowercase()
}

/// "Jane Doe <jane@example.com> (declined)". Nothing is added for the owner or without an answer.
pub fn line(a: &Prop) -> String {
    let who = a.param("CN").map_or(a.address(), |n| format!("{n} <{}>", a.address()));
    match a.param(ANSWER).unwrap_or("").to_lowercase().as_str() {
        s @ ("accepted" | "declined" | "tentative") => format!("{who} ({s})"),
        _ => who,
    }
}

/// Note on each part of an event whether everybody but the owner has declined. `me` are the owner's
/// addresses, `tools` those of services that only arrange meetings.
pub fn note_declined(cal: &mut Cal, me: &[String], tools: &[String]) {
    for e in cal.events_mut() {
        e.remove(DECLINED);
        let organizer = e.prop("ORGANIZER").map(|o| o.address()).unwrap_or_default();
        // Calendar files may name an organizer who comes but is not listed as a guest.
        let listed = e.all("ATTENDEE").any(|a| a.param(ANSWER).is_some() || a.address() == organizer);
        let host = !listed && !organizer.is_empty() && !me.contains(&organizer) && !tools.iter().any(|t| !t.is_empty() && organizer.contains(t.as_str()));
        let answers: Vec<String> = e
            .all("ATTENDEE")
            .filter(|a| {
                let who = a.address();
                let tool = who == organizer && tools.iter().any(|t| !t.is_empty() && who.contains(t.as_str()));
                let room = a.param("CUTYPE").is_some_and(|t| t.eq_ignore_ascii_case("RESOURCE") || t.eq_ignore_ascii_case("ROOM"));
                !me.contains(&who) && !tool && !room
            })
            .map(answer)
            .filter(|a| a != "self")
            .collect();
        if !host && !answers.is_empty() && answers.iter().all(|a| a == "declined") {
            e.set(DECLINED, "1");
        }
    }
}
