//! Microsoft 365 through Graph.
use super::*;
use crate::call::{self, Call, CALL};
use crate::guests;
use crate::ics::{dates, Comp, Prop, When};
use chrono::{DateTime, Datelike, Duration as Days, NaiveDate, NaiveDateTime, Utc};
use chrono_tz::Tz;
use futures::{StreamExt, TryStreamExt};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const PAST_DAYS: i64 = 30;
/// A calendar view has fixed ends, so it is opened again after this long to move them.
const VIEW_LIFE: i64 = 7 * 86_400;
const AHEAD_DAYS: i64 = 730;
const LINK_PROP: &str = "String {6f0b2f6e-7a0c-4b7e-9a51-6c616d697272} Name calmirror_link";

pub struct M365 {
    pub auth: oauth::Auth,
    pub calendar: String,
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn stamp(t: &str) -> Option<DateTime<Utc>> {
    let t = t.trim_end_matches('Z').split('.').next()?;
    NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S").ok().map(|n| n.and_utc())
}

/// Graph answers in UTC; `zone` restores the zone the event was made in.
fn when(v: &Value, all_day: bool, zone: Tz) -> Option<When> {
    let t = stamp(s(v, "dateTime"))?;
    Some(if all_day {
        When::Date(t.date_naive())
    } else if zone == Tz::UTC {
        When::Utc(t.naive_utc())
    } else {
        When::Zoned(t.with_timezone(&zone).naive_local(), zone)
    })
}

const DAYS: [(&str, &str); 7] =
    [("MO", "monday"), ("TU", "tuesday"), ("WE", "wednesday"), ("TH", "thursday"), ("FR", "friday"), ("SA", "saturday"), ("SU", "sunday")];
const INDEX: [(&str, &str); 5] = [("1", "first"), ("2", "second"), ("3", "third"), ("4", "fourth"), ("-1", "last")];

pub fn rule_from(r: &Value) -> Option<String> {
    let (p, g) = (&r["pattern"], &r["range"]);
    let days: Vec<&str> = p["daysOfWeek"].as_array().into_iter().flatten().filter_map(|d| DAYS.iter().find(|x| Some(x.1) == d.as_str()).map(|x| x.0)).collect();
    let nth = INDEX.iter().find(|x| x.1 == s(p, "index")).map_or("1", |x| x.0);
    let by_nth = if days.len() == 1 { format!("BYDAY={nth}{}", days[0]) } else { format!("BYDAY={};BYSETPOS={nth}", days.join(",")) };
    let mut out = match s(p, "type") {
        "daily" => "FREQ=DAILY".to_string(),
        "weekly" => format!("FREQ=WEEKLY;BYDAY={};WKST={}", days.join(","), DAYS.iter().find(|x| x.1 == s(p, "firstDayOfWeek")).map_or("MO", |x| x.0)),
        "absoluteMonthly" => format!("FREQ=MONTHLY;BYMONTHDAY={}", p["dayOfMonth"]),
        "relativeMonthly" => format!("FREQ=MONTHLY;{by_nth}"),
        "absoluteYearly" => format!("FREQ=YEARLY;BYMONTH={};BYMONTHDAY={}", p["month"], p["dayOfMonth"]),
        "relativeYearly" => format!("FREQ=YEARLY;BYMONTH={};{by_nth}", p["month"]),
        _ => return None,
    };
    if let Some(i) = p["interval"].as_i64().filter(|i| *i > 1) {
        out.push_str(&format!(";INTERVAL={i}"));
    }
    match s(g, "type") {
        "endDate" => out.push_str(&format!(";UNTIL={}", s(g, "endDate").replace('-', ""))),
        "numbered" => out.push_str(&format!(";COUNT={}", g["numberOfOccurrences"])),
        _ => {}
    }
    Some(out)
}

/// The Graph form of a rule, or `None` when Graph cannot express it.
pub fn rule_to(rule: &str, start: &When) -> Option<Value> {
    let get = |k: &str| rule.split(';').find_map(|p| p.split_once('=').filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.to_uppercase()));
    let known = ["FREQ", "INTERVAL", "BYDAY", "BYMONTHDAY", "BYMONTH", "BYSETPOS", "COUNT", "UNTIL", "WKST"];
    if rule.split(';').any(|p| !known.contains(&p.split('=').next().unwrap_or("").to_uppercase().as_str())) {
        return None;
    }
    let own = start.naive().date();
    let mut days = vec![];
    let mut nth = get("BYSETPOS");
    for d in get("BYDAY").iter().flat_map(|b| b.split(',')) {
        let (n, d) = d.split_at_checked(d.len().checked_sub(2)?)?;
        if !n.is_empty() {
            let n = n.trim_start_matches('+').to_string();
            if nth.as_ref().is_some_and(|x| *x != n) {
                return None;
            }
            nth = Some(n);
        }
        days.push(DAYS.iter().find(|x| x.0 == d)?.1);
    }
    let one = |k: &str, d: u32| match get(k) {
        Some(v) => v.parse::<u32>().ok(),
        None => Some(d),
    };
    let index = |n: &Option<String>| n.as_ref().and_then(|n| INDEX.iter().find(|x| x.0 == n)).map(|x| x.1);
    let mut p = match get("FREQ")?.as_str() {
        "DAILY" if days.is_empty() && get("BYMONTH").is_none() && get("BYMONTHDAY").is_none() => json!({ "type": "daily" }),
        "DAILY" if !days.is_empty() && get("INTERVAL").is_none_or(|i| i == "1") && nth.is_none() => {
            json!({ "type": "weekly", "daysOfWeek": days, "firstDayOfWeek": "monday" })
        }
        "WEEKLY" if nth.is_none() && get("BYMONTH").is_none() => {
            if days.is_empty() {
                days.push(DAYS[own.weekday().num_days_from_monday() as usize].1);
            }
            let first = get("WKST").and_then(|w| DAYS.iter().find(|x| x.0 == w)).map_or("monday", |x| x.1);
            json!({ "type": "weekly", "daysOfWeek": days, "firstDayOfWeek": first })
        }
        "MONTHLY" if days.is_empty() && nth.is_none() && get("BYMONTH").is_none() => {
            json!({ "type": "absoluteMonthly", "dayOfMonth": one("BYMONTHDAY", own.day())? })
        }
        "MONTHLY" if !days.is_empty() && get("BYMONTHDAY").is_none() && get("BYMONTH").is_none() => {
            json!({ "type": "relativeMonthly", "daysOfWeek": days, "index": index(&nth)? })
        }
        "YEARLY" if days.is_empty() && nth.is_none() => {
            json!({ "type": "absoluteYearly", "month": one("BYMONTH", own.month())?, "dayOfMonth": one("BYMONTHDAY", own.day())? })
        }
        "YEARLY" if get("BYMONTHDAY").is_none() && get("BYMONTH").is_some() => {
            json!({ "type": "relativeYearly", "month": one("BYMONTH", own.month())?, "daysOfWeek": days, "index": index(&nth)? })
        }
        _ => return None,
    };
    p["interval"] = json!(get("INTERVAL").and_then(|i| i.parse::<u32>().ok()).unwrap_or(1));
    let mut g = json!({ "type": "noEnd", "startDate": own.format("%Y-%m-%d").to_string(), "recurrenceTimeZone": start.tz().name() });
    if let Some(c) = get("COUNT") {
        g["type"] = json!("numbered");
        g["numberOfOccurrences"] = json!(c.parse::<u32>().ok()?);
    } else if let Some(u) = get("UNTIL") {
        let n = crate::ics::parse_naive(&u)?;
        // The last day in the zone of the series; an UNTIL before that day's start time excludes it.
        let mut last = if u.ends_with('Z') && !start.is_date() { n.and_utc().with_timezone(&start.tz()).naive_local() } else { n };
        if u.len() > 8 && !start.is_date() && last.time() < start.naive().time() {
            last -= Days::days(1);
        }
        g["type"] = json!("endDate");
        g["endDate"] = json!(last.format("%Y-%m-%d").to_string());
    }
    Some(json!({ "pattern": p, "range": g }))
}

/// Exchange wraps the UID of a meeting organised elsewhere in an id of its own; this unwraps it, so
/// that the meeting is recognised on other calendars.
pub fn plain_uid(id: &str) -> String {
    let own = || id.to_string();
    if !id.get(..32).is_some_and(|p| p.eq_ignore_ascii_case("040000008200E00074C5B7101A82E008")) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return own();
    }
    let raw: Vec<u8> = (0..id.len() / 2).filter_map(|i| u8::from_str_radix(&id[2 * i..2 * i + 2], 16).ok()).collect();
    // "vCal-Uid", a version of four bytes, the UID, and a zero.
    let Some(at) = raw.windows(8).position(|w| w == b"vCal-Uid") else { return own() };
    let uid: Vec<u8> = raw[at + 8..].iter().skip(4).copied().take_while(|b| *b != 0).collect();
    String::from_utf8(uid).ok().filter(|u| !u.is_empty()).unwrap_or_else(own)
}

fn comp(v: &Value) -> Option<Comp> {
    let mut c = Comp::new("VEVENT");
    let zone = crate::tz::resolve(v["originalStartTimeZone"].as_str().unwrap_or("UTC"), &[], 2026);
    let all_day = v["isAllDay"] == true;
    c.set("UID", &plain_uid(s(v, "iCalUId")));
    c.set("SUMMARY", v["subject"].as_str().filter(|x| !x.is_empty()).unwrap_or("(No title)"));
    let body = s(&v["body"], "content").trim();
    if !body.is_empty() {
        c.set("DESCRIPTION", &body.replace('\r', ""));
    }
    if !s(&v["location"], "displayName").is_empty() {
        c.set("LOCATION", s(&v["location"], "displayName"));
    }
    c.set_when("DTSTART", &when(&v["start"], all_day, zone)?);
    c.set_when("DTEND", &when(&v["end"], all_day, zone)?);
    if s(v, "showAs") == "free" {
        c.set("TRANSP", "TRANSPARENT");
    }
    if !s(&v["organizer"]["emailAddress"], "address").is_empty() {
        c.props.push(Prop::new("ORGANIZER", &format!("mailto:{}", s(&v["organizer"]["emailAddress"], "address"))));
    }
    // Customer copies drop the guests before anything is stored, and note only whether all declined.
    for a in v["attendees"].as_array().into_iter().flatten() {
        let mut p = Prop::new("ATTENDEE", &format!("mailto:{}", s(&a["emailAddress"], "address")));
        let said = match s(&a["status"], "response") {
            "accepted" | "organizer" => "ACCEPTED",
            "declined" => "DECLINED",
            "tentativelyAccepted" => "TENTATIVE",
            _ => "NEEDS-ACTION",
        };
        p.set_param(guests::ANSWER, said);
        if s(a, "type") == "resource" {
            p.set_param("CUTYPE", "RESOURCE");
        }
        c.props.push(p);
    }
    // Graph leaves the organizer out of the attendees.
    let host = c.prop("ORGANIZER").map(|o| o.address()).unwrap_or_default();
    if !host.is_empty() && v["isOrganizer"] != true && c.attendee(&host).is_none() && c.prop("ATTENDEE").is_some() {
        let mut p = Prop::new("ATTENDEE", &format!("mailto:{host}"));
        p.set_param(guests::ANSWER, "ACCEPTED");
        c.props.push(p);
    }
    let on = &v["onlineMeeting"];
    let mut k = Call::default();
    k.set_link(s(on, "joinUrl"));
    k.set_link(s(v, "onlineMeetingUrl"));
    let pin = s(on, "conferenceId");
    let pin = if pin.is_empty() { String::new() } else { format!("{}#", pin.trim_end_matches('#')) };
    for n in [s(on, "tollNumber"), s(on, "tollFreeNumber")] {
        k.add_phone(n, &pin);
    }
    k.add_tel(s(on, "quickDial"));
    if !k.is_empty() {
        c.set(CALL, &k.text());
    }
    if v["recurrence"].is_object() {
        c.set("RRULE", &rule_from(&v["recurrence"])?);
    }
    Some(c)
}

impl M365 {
    fn root(&self) -> String {
        format!("{}/me", self.auth.endpoints.graph_api)
    }
    fn events(&self) -> String {
        if self.calendar.is_empty() {
            format!("{}/events", self.root())
        } else {
            format!("{}/calendars/{}/events", self.root(), self.calendar)
        }
    }
    fn at(&self, id: &str, tail: &str) -> url::Url {
        let mut u = url::Url::parse(&self.root()).expect("the Graph address is valid");
        {
            let mut p = u.path_segments_mut().expect("the Graph address has a path");
            p.push("events").push(id);
            if !tail.is_empty() {
                p.push(tail);
            }
        }
        u
    }

    async fn read(&self, u: url::Url) -> ARes<Value> {
        self.auth.http.check(u.as_str())?;
        self.auth.send(|c| c.get(u.clone()).header("Prefer", "outlook.timezone=\"UTC\", outlook.body-content-type=\"text\", odata.maxpagesize=200")).await
    }

    async fn full(&self, id: &str) -> ARes<Option<Remote>> {
        let mut u = self.at(id, "");
        u.query_pairs_mut().append_pair("$expand", &format!("singleValueExtendedProperties($filter=id eq '{LINK_PROP}')"));
        let mut v = match self.read(u).await {
            Ok(v) => v,
            Err(AErr::NotFound) => return Ok(None),
            Err(e) => return Err(e),
        };
        if v["isCancelled"] == true {
            return Ok(None);
        }
        if s(&v, "type") == "seriesMaster" {
            let mut u = self.at(id, "");
            u.query_pairs_mut().append_pair("$select", "id,cancelledOccurrences").append_pair("$expand", "exceptionOccurrences");
            let x = self.read(u).await?;
            v["cancelledOccurrences"] = x["cancelledOccurrences"].clone();
            v["exceptionOccurrences"] = x["exceptionOccurrences"].clone();
        }
        Ok(self.remote(&v))
    }

    fn remote(&self, v: &Value) -> Option<Remote> {
        let mut m = comp(v)?;
        let start = m.start()?;
        let mut over = vec![];
        for c in v["cancelledOccurrences"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            // "OID.<series id>.2026-01-12"
            if let Some(d) = c.rsplit('.').next().and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()) {
                let slot = match &start {
                    When::Date(_) => When::Date(d),
                    w => w.like(crate::tz::to_utc(w.tz(), d.and_time(w.naive().time()))),
                };
                m.props.push(slot.prop("EXDATE"));
            }
        }
        for e in v["exceptionOccurrences"].as_array().into_iter().flatten() {
            let Some(slot) = stamp(s(e, "originalStart")) else { continue };
            let slot = start.like(slot);
            if s(&e["responseStatus"], "response") == "declined" || e["isCancelled"] == true {
                m.props.push(slot.prop("EXDATE"));
            } else if let Some(mut c) = comp(e) {
                c.set_when("RECURRENCE-ID", &slot);
                over.push(c);
            }
        }
        let link = v["singleValueExtendedProperties"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| s(p, "id").to_lowercase().contains("calmirror_link"))
            .map(|p| s(p, "value").to_string());
        let mut cal = Cal::new();
        cal.0.comps.push(m);
        cal.0.comps.extend(over);
        // changeKey does not cover changed occurrences, so the version follows the content.
        let declined = s(&v["responseStatus"], "response") == "declined";
        Some(Remote {
            id: s(v, "id").into(),
            version: format!("{}{declined}{}", cal.full_fp(), call::details_fp(&cal)),
            marker: link.map(|l| Marker { kind: "hold".into(), link: l }),
            declined,
            skip: false,
            invited: None,
            cal,
        })
    }

    fn body(&self, c: &Comp) -> ARes<Value> {
        let (Some(a), Some(z)) = (c.start(), c.end()) else { return Err(AErr::Other("nothing to write".into())) };
        let t = |w: &When| json!({ "dateTime": w.naive().format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": w.tz().name() });
        let mut b = json!({
            "subject": c.text("SUMMARY"), "start": t(&a), "end": t(&z), "isAllDay": a.is_date(), "showAs": "busy",
            "isReminderOn": false, "body": { "contentType": "text", "content": "" }, "location": { "displayName": "" }, "attendees": [],
        });
        if let Some(r) = c.get("RRULE") {
            if c.prop("RDATE").is_some() || c.all("RRULE").count() > 1 {
                return Err(AErr::Other("Microsoft 365 cannot hold a series with extra dates".into()));
            }
            b["recurrence"] = rule_to(r, &a).ok_or(AErr::Other("Microsoft 365 cannot express this repeat rule".into()))?;
        } else if c.prop("RDATE").is_some() {
            return Err(AErr::Other("Microsoft 365 cannot hold a series with extra dates".into()));
        }
        Ok(b)
    }

    async fn instance(&self, id: &str, slot: DateTime<Utc>) -> ARes<Option<String>> {
        let mut u = self.at(id, "instances");
        let f = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        u.query_pairs_mut().append_pair("startDateTime", &f(slot - Days::days(1))).append_pair("endDateTime", &f(slot + Days::days(2)));
        let v = self.read(u).await?;
        Ok(v["value"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| stamp(s(i, "originalStart")).or_else(|| stamp(s(&i["start"], "dateTime"))) == Some(slot))
            .map(|i| s(i, "id").to_string()))
    }
}

#[async_trait]
impl Adapter for M365 {
    async fn changes_since(&self, marker: Option<&str>) -> ARes<Changes> {
        let old: Option<(String, i64)> = marker.and_then(|m| serde_json::from_str(m).ok()).filter(|(_, at): &(String, i64)| crate::db::now() - at < VIEW_LIFE);
        let since = Utc::now() - Days::days(PAST_DAYS);
        let (mut next, opened) = match &old {
            Some((l, at)) => (l.clone(), *at),
            None => {
                let view = if self.calendar.is_empty() {
                    format!("{}/calendarView/delta", self.root())
                } else {
                    format!("{}/calendars/{}/calendarView/delta", self.root(), self.calendar)
                };
                let f = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
                (format!("{view}?startDateTime={}&endDateTime={}", f(since), f(Utc::now() + Days::days(AHEAD_DAYS))), crate::db::now())
            }
        };
        let (mut ids, mut gone) = (BTreeSet::new(), vec![]);
        let host = url::Url::parse(&self.auth.endpoints.graph_api).map(|u| u.origin());
        let link = loop {
            let u = url::Url::parse(&next).map_err(|_| AErr::MarkerGone)?;
            if Ok(u.origin()) != host {
                return Err(AErr::MarkerGone);
            }
            let v = self.read(u).await?;
            for i in v["value"].as_array().into_iter().flatten() {
                if i["@removed"].is_object() {
                    gone.push(s(i, "id").to_string());
                } else {
                    ids.insert(i["seriesMasterId"].as_str().unwrap_or(s(i, "id")).to_string());
                }
            }
            if let Some(n) = v["@odata.nextLink"].as_str() {
                next = n.into();
            } else {
                break s(&v, "@odata.deltaLink").to_string();
            }
        };
        let got: Vec<(String, Option<Remote>)> =
            futures::stream::iter(ids.into_iter().map(|id| async move { self.full(&id).await.map(|r| (id, r)) })).buffered(4).try_collect().await?;
        let mut items: Vec<Change> = got.into_iter().map(|(id, r)| r.map_or(Change::Removed(id), |r| Change::Upsert(Box::new(r)))).collect();
        items.extend(gone.into_iter().map(Change::Removed));
        Ok(Changes {
            items,
            marker: serde_json::to_string(&(link, opened)).unwrap_or_default(),
            full_since: old.is_none().then_some(since.timestamp() + 86_400),
        })
    }

    async fn get(&self, id: &str) -> ARes<Option<Remote>> {
        if id.starts_with("pending-") {
            Ok(None)
        } else {
            self.full(id).await
        }
    }

    fn new_id(&self, link: &str) -> String {
        format!("pending-{link}")
    }

    async fn put(&self, id: &str, cal: &Cal, marker: &Marker, _: Option<&str>) -> ARes<(String, String)> {
        let main = cal.main().ok_or(AErr::Other("nothing to write".into()))?;
        let mut b = self.body(main)?;
        let fresh = id.starts_with("pending-");
        if !fresh && !main.is_series() {
            b["recurrence"] = Value::Null;
            let u = self.at(id, "");
            match self.auth.send(|c| c.patch(u.clone()).json(&b)).await {
                Ok(_) => return Ok((id.into(), self.get(id).await?.map(|r| r.version).unwrap_or_default())),
                Err(AErr::NotFound) => {}
                Err(e) => return Err(e),
            }
        }
        // A changed series is written anew and the old one removed: patching a series master
        // leaves its earlier exceptions in an undefined state. Graph drops a repeated
        // transactionId, which makes this safe to repeat.
        b["transactionId"] = json!(crate::ics::hash(&format!("{}{id}{}", marker.link, cal.full_fp())));
        b["singleValueExtendedProperties"] = json!([{ "id": LINK_PROP, "value": marker.link }]);
        let url = self.events();
        let v = self.auth.send(|c| c.post(&url).json(&b)).await?;
        let new = s(&v, "id").to_string();
        for slot in dates(main, "EXDATE") {
            if let Some(i) = self.instance(&new, slot).await? {
                self.delete(&i).await?;
            }
        }
        for o in cal.overrides() {
            let Some(r) = o.rid() else { continue };
            if let Some(i) = self.instance(&new, r.utc()).await? {
                let p = self.body(o)?;
                let u = self.at(&i, "");
                self.auth.send(|c| c.patch(u.clone()).json(&json!({ "start": p["start"], "end": p["end"] }))).await?;
            }
        }
        if !fresh && new != id {
            self.delete(id).await?;
        }
        let version = self.get(&new).await?.map(|r| r.version).unwrap_or_default();
        Ok((new, version))
    }

    async fn delete(&self, id: &str) -> ARes<()> {
        if id.starts_with("pending-") {
            return Ok(());
        }
        let u = self.at(id, "");
        match self.auth.send(|c| c.delete(u.clone())).await {
            Ok(_) | Err(AErr::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn test(&self) -> ARes<String> {
        let u = if self.calendar.is_empty() { format!("{}/calendar", self.root()) } else { format!("{}/calendars/{}", self.root(), self.calendar) };
        let v = self.read(url::Url::parse(&u).map_err(|_| AErr::Other("the calendar reference is not valid".into()))?).await?;
        Ok(v["name"].as_str().unwrap_or("Microsoft 365").into())
    }
}
