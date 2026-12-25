//! Google Calendar API v3.
use super::*;
use crate::call::{Call, CALL};
use crate::guests;
use crate::ics::{dates, Comp, Prop, When};
use chrono::{DateTime, Duration as Days, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// How far back a complete listing reaches.
const PAST_DAYS: i64 = 30;

pub struct Google {
    pub auth: oauth::Auth,
    pub calendar: String,
    pub legacy: Vec<String>,
    /// Answers to invitations are followed on this calendar.
    pub invites: bool,
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn when(v: &Value) -> Option<When> {
    if let Some(d) = v["date"].as_str() {
        return NaiveDate::parse_from_str(d, "%Y-%m-%d").ok().map(When::Date);
    }
    let t = DateTime::parse_from_rfc3339(v["dateTime"].as_str()?).ok()?.with_timezone(&Utc);
    Some(match v["timeZone"].as_str().and_then(|z| z.parse::<Tz>().ok()) {
        Some(z) if !matches!(z, Tz::UTC | Tz::Etc__UTC) => When::Zoned(t.with_timezone(&z).naive_local(), z),
        _ => When::Utc(t.naive_utc()),
    })
}

fn when_json(w: &When) -> Value {
    match w {
        When::Date(d) => json!({ "date": d.format("%Y-%m-%d").to_string() }),
        _ => {
            let z = w.tz();
            let name = if z == Tz::UTC { "Etc/UTC" } else { z.name() };
            json!({ "dateTime": w.utc().with_timezone(&z).to_rfc3339(), "timeZone": name })
        }
    }
}

fn comp(v: &Value) -> Comp {
    let mut c = Comp::new("VEVENT");
    c.set("UID", s(v, "iCalUID"));
    c.set("SUMMARY", v["summary"].as_str().unwrap_or("(No title)"));
    for (n, k) in [("DESCRIPTION", "description"), ("LOCATION", "location")] {
        if !s(v, k).is_empty() {
            c.set(n, s(v, k));
        }
    }
    for (n, k) in [("DTSTART", "start"), ("DTEND", "end")] {
        if let Some(w) = when(&v[k]) {
            c.set_when(n, &w);
        }
    }
    if s(v, "transparency") == "transparent" {
        c.set("TRANSP", "TRANSPARENT");
    }
    let org = s(&v["organizer"], "email");
    if !org.is_empty() {
        let mut p = Prop::new("ORGANIZER", &format!("mailto:{org}"));
        if !s(&v["organizer"], "displayName").is_empty() {
            p.set_param("CN", s(&v["organizer"], "displayName"));
        }
        c.props.push(p);
    }
    if !s(&v["creator"], "email").is_empty() {
        c.set("X-CREATOR", s(&v["creator"], "email"));
    }
    for a in v["attendees"].as_array().into_iter().flatten() {
        let mut p = Prop::new("ATTENDEE", &format!("mailto:{}", s(a, "email")));
        if !s(a, "displayName").is_empty() {
            p.set_param("CN", s(a, "displayName"));
        }
        if a["self"] == true {
            p.set_param(
                "PARTSTAT",
                if s(a, "responseStatus") == "needsAction" { "NEEDS-ACTION".into() } else { s(a, "responseStatus").to_uppercase() }.as_str(),
            );
            p.set_param(guests::ANSWER, "SELF");
        } else {
            p.set_param(guests::ANSWER, &s(a, "responseStatus").to_uppercase());
        }
        if a["resource"] == true {
            p.set_param("CUTYPE", "RESOURCE");
        }
        c.props.push(p);
    }
    let call = call(v);
    if !call.is_empty() {
        c.set(CALL, &call.text());
    }
    c
}

fn call(v: &Value) -> Call {
    let data = &v["conferenceData"];
    let points = || data["entryPoints"].as_array().into_iter().flatten();
    let first = |e: &Value, keys: &[&str]| keys.iter().map(|k| s(e, k)).find(|x| !x.is_empty()).unwrap_or("").to_string();
    let mut c = Call::default();
    for e in points().filter(|e| s(e, "entryPointType") == "video") {
        c.set_link(s(e, "uri"));
        c.set_id(&first(e, &["meetingCode", "accessCode"]));
        c.set_passcode(&first(e, &["passcode", "password"]));
    }
    c.set_link(s(v, "hangoutLink"));
    c.set_id(s(data, "conferenceId"));
    for e in points().filter(|e| s(e, "entryPointType") == "phone") {
        // The number to dial may be followed by the PIN; the label is the number as people write it.
        let mut p = Call::default();
        p.add_tel(s(e, "uri"));
        let Some((n, dialled)) = p.phones.pop() else { continue };
        let pin = Some(first(e, &["pin", "accessCode", "meetingCode"])).filter(|p| !p.is_empty()).unwrap_or(dialled);
        let pin = if pin.is_empty() || pin.ends_with('#') { pin } else { format!("{pin}#") };
        let label = s(e, "label");
        c.add_phone(if label.chars().filter(char::is_ascii_digit).count() >= 7 { label } else { &n }, &pin);
        c.set_passcode(&first(e, &["passcode", "password"]));
    }
    c
}

/// The owner's own entry among the guests.
fn own(v: &Value) -> Option<&Value> {
    v["attendees"].as_array()?.iter().find(|a| a["self"] == true)
}

impl Google {
    fn url(&self, tail: &[&str]) -> url::Url {
        let mut u = url::Url::parse(&self.auth.endpoints.google_api).expect("the Google address is valid");
        u.path_segments_mut().expect("the Google address has a path").pop_if_empty().push("calendars").push(&self.calendar).extend(tail);
        u
    }

    fn remote(&self, master: &Value, exceptions: &[Value]) -> Remote {
        let mut m = comp(master);
        let start = m.start();
        let invited = own(master).filter(|_| self.invites && master["organizer"]["self"] != true).map(|a| s(a, "email").to_lowercase());
        for line in master["recurrence"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            // Reuse the parser for "EXDATE;TZID=...:..." lines.
            if let Ok(c) = Cal::parse(&format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n{line}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")) {
                m.props.extend(c.normalize().events().flat_map(|e| e.props.clone()));
            }
        }
        if let Some(slot) = when(&master["originalStartTime"]) {
            m.set_when(crate::ics::SLOT, &start.as_ref().map_or(slot.clone(), |x| x.like(slot.utc())));
        }
        let mut version = s(master, "etag").to_string();
        let mut over = vec![];
        let mut sorted: Vec<&Value> = exceptions.iter().collect();
        sorted.sort_by_key(|e| s(e, "id"));
        for e in sorted {
            version.push_str(s(e, "etag"));
            let Some(slot) = when(&e["originalStartTime"]) else { continue };
            let slot = start.as_ref().map_or(slot.clone(), |x| x.like(slot.utc()));
            let own_no = own(e).is_some_and(|a| s(a, "responseStatus") == "declined");
            if s(e, "status") == "cancelled" || (own_no && invited.is_none()) {
                m.props.push(slot.prop("EXDATE"));
            } else {
                let mut c = comp(e);
                c.set_when("RECURRENCE-ID", &slot);
                over.push(c);
            }
        }
        if exceptions.len() > 1 {
            version = crate::ics::hash(&version);
        }
        let mut cal = Cal::new();
        cal.0.comps.push(m);
        cal.0.comps.extend(over);
        let private = &master["extendedProperties"]["private"];
        let marker = private["calmirror_link"].as_str().map(|l| Marker { kind: s(private, "calmirror_kind").into(), link: l.into() });
        let old = self.legacy.iter().any(|k| !private[k].is_null() || !master["extendedProperties"]["shared"][k].is_null());
        Remote {
            id: s(master, "id").into(),
            version,
            marker,
            declined: own(master).is_some_and(|a| s(a, "responseStatus") == "declined"),
            skip: old || matches!(s(master, "eventType"), "workingLocation" | "birthday"),
            invited,
            cal,
        }
    }

    async fn list(&self, query: &[(&str, String)]) -> ARes<(Vec<Value>, String)> {
        let mut items = vec![];
        let mut page = String::new();
        loop {
            let mut u = self.url(&["events"]);
            u.query_pairs_mut().extend_pairs(query).append_pair("maxResults", "2500");
            if !page.is_empty() {
                u.query_pairs_mut().append_pair("pageToken", &page);
            }
            let mut j = self.auth.send(|c| c.get(u.clone())).await?;
            if let Value::Array(a) = j["items"].take() {
                items.extend(a);
            }
            match j["nextPageToken"].as_str() {
                Some(p) => page = p.into(),
                None => return Ok((items, s(&j, "nextSyncToken").into())),
            }
        }
    }

    async fn event(&self, id: &str) -> ARes<Option<Value>> {
        let u = self.url(&["events", id]);
        match self.auth.send(|c| c.get(u.clone())).await {
            Ok(v) if s(&v, "status") == "cancelled" => Ok(None),
            Ok(v) => Ok(Some(v)),
            Err(AErr::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Changed occurrences of a series.
    async fn exceptions(&self, master: &Value) -> ARes<Vec<Value>> {
        if !master["recurrence"].is_array() {
            return Ok(vec![]);
        }
        let (items, _) = self.list(&[("iCalUID", s(master, "iCalUID").into()), ("showDeleted", "false".into())]).await?;
        Ok(items.into_iter().filter(|i| i["recurringEventId"] == master["id"]).collect())
    }

    fn body(&self, c: &Comp, marker: &Marker) -> Value {
        let mut b = json!({
            "summary": c.text("SUMMARY"), "status": "confirmed", "transparency": "opaque",
            "reminders": { "useDefault": false, "overrides": [] },
            "extendedProperties": { "private": { "calmirror_kind": marker.kind, "calmirror_link": marker.link } },
        });
        let start = c.start();
        if let (Some(a), Some(z)) = (&start, c.end()) {
            b["start"] = when_json(a);
            b["end"] = when_json(&z);
            let mut rec = vec![];
            for r in c.all("RRULE") {
                rec.push(format!("RRULE:{}", google_rule(&r.val, a)));
            }
            for n in ["RDATE", "EXDATE"] {
                rec.extend(dates(c, n).into_iter().map(|t| {
                    let p = a.like(t).prop(n);
                    match p.param("TZID") {
                        Some(z) => format!("{n};TZID={z}:{}", p.val),
                        None if a.is_date() => format!("{n};VALUE=DATE:{}", p.val),
                        None => format!("{n}:{}", p.val),
                    }
                }));
            }
            if !rec.is_empty() {
                b["recurrence"] = json!(rec);
                // A series needs a named zone.
                if !a.is_date() && matches!(a, When::Floating(_)) {
                    b["start"]["timeZone"] = json!(a.tz().name());
                }
            }
        }
        b
    }
}

/// UNTIL in the form Google accepts: a date for all-day events, UTC otherwise.
fn google_rule(rule: &str, start: &When) -> String {
    rule.split(';')
        .map(|p| match p.split_once('=') {
            Some((k, v)) if k.eq_ignore_ascii_case("UNTIL") => {
                let Some(n) = crate::ics::parse_naive(v) else { return p.to_string() };
                if start.is_date() {
                    format!("UNTIL={}", n.format("%Y%m%d"))
                } else if v.ends_with('Z') {
                    p.to_string()
                } else {
                    let n = if v.len() == 8 { n + Days::seconds(86_399) } else { n };
                    format!("UNTIL={}", crate::tz::to_utc(start.tz(), n).format("%Y%m%dT%H%M%SZ"))
                }
            }
            _ => p.to_string(),
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn instance_id(master: &str, slot: &When) -> String {
    if slot.is_date() {
        format!("{master}_{}", slot.value())
    } else {
        format!("{master}_{}", slot.utc().format("%Y%m%dT%H%M%SZ"))
    }
}

#[async_trait]
impl Adapter for Google {
    async fn changes_since(&self, marker: Option<&str>) -> ARes<Changes> {
        let mut out = vec![];
        if let Some(t) = marker {
            let (items, next) = self.list(&[("syncToken", t.into())]).await?;
            let mut series = BTreeSet::new();
            for i in &items {
                if let Some(m) = i["recurringEventId"].as_str() {
                    series.insert(m.to_string());
                } else if s(i, "status") == "cancelled" {
                    out.push(Change::Removed(s(i, "id").into()));
                } else if i["recurrence"].is_array() {
                    series.insert(s(i, "id").into());
                } else {
                    out.push(Change::Upsert(Box::new(self.remote(i, &[]))));
                }
            }
            for id in series {
                if out.iter().any(|c| matches!(c, Change::Removed(r) if *r == id)) {
                    continue;
                }
                match self.event(&id).await? {
                    Some(m) => {
                        let ex = self.exceptions(&m).await?;
                        out.push(Change::Upsert(Box::new(self.remote(&m, &ex))));
                    }
                    // Invited to single occurrences only: the series itself is not on this calendar.
                    None => {
                        for i in items.iter().filter(|i| i["recurringEventId"] == id.as_str()) {
                            out.push(if s(i, "status") == "cancelled" {
                                Change::Removed(s(i, "id").into())
                            } else {
                                Change::Upsert(Box::new(self.remote(i, &[])))
                            });
                        }
                    }
                }
            }
            return Ok(Changes { items: out, marker: next, full_since: None });
        }
        let since = Utc::now() - Days::days(PAST_DAYS);
        let (items, next) = self.list(&[("timeMin", since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)), ("showDeleted", "false".into())]).await?;
        let mut ex: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let mut masters = vec![];
        for i in items {
            match i["recurringEventId"].as_str() {
                Some(m) => ex.entry(m.into()).or_default().push(i),
                None if s(&i, "status") != "cancelled" => masters.push(i),
                None => {}
            }
        }
        for m in masters {
            let e = ex.remove(s(&m, "id")).unwrap_or_default();
            out.push(Change::Upsert(Box::new(self.remote(&m, &e))));
        }
        out.extend(ex.into_values().flatten().filter(|i| s(i, "status") != "cancelled").map(|i| Change::Upsert(Box::new(self.remote(&i, &[])))));
        Ok(Changes { items: out, marker: next, full_since: Some(since.timestamp() + 86_400) })
    }

    async fn get(&self, id: &str) -> ARes<Option<Remote>> {
        let Some(m) = self.event(id).await? else { return Ok(None) };
        let ex = self.exceptions(&m).await?;
        Ok(Some(self.remote(&m, &ex)))
    }

    fn new_id(&self, link: &str) -> String {
        link.into() // hexadecimal digits are valid in Google event ids
    }

    async fn put(&self, id: &str, cal: &Cal, marker: &Marker, _: Option<&str>) -> ARes<(String, String)> {
        let main = cal.main().ok_or(AErr::Other("nothing to write".into()))?;
        let body = self.body(main, marker);
        let mut one = self.url(&["events", id]);
        one.query_pairs_mut().append_pair("sendUpdates", "none");
        let mut all = self.url(&["events"]);
        all.query_pairs_mut().append_pair("sendUpdates", "none");
        let (v, existed) = match self.auth.send(|c| c.put(one.clone()).json(&body)).await {
            Ok(v) => (v, true),
            Err(AErr::NotFound | AErr::MarkerGone) => {
                let mut b = body.clone();
                b["id"] = json!(id);
                (self.auth.send(|c| c.post(all.clone()).json(&b)).await?, false)
            }
            Err(e) => return Err(e),
        };
        if !main.is_series() {
            return Ok((id.into(), s(&v, "etag").into()));
        }
        let start = main.start().ok_or(AErr::Other("nothing to write".into()))?;
        let mut wanted = BTreeSet::new();
        for o in cal.overrides() {
            let Some(r) = o.rid() else { continue };
            let iid = instance_id(id, &start.like(r.utc()));
            let mut u = self.url(&["events", &iid]);
            u.query_pairs_mut().append_pair("sendUpdates", "none");
            let b = self.body(o, marker);
            match self.auth.send(|c| c.put(u.clone()).json(&b)).await {
                Ok(_) => {}
                Err(AErr::NotFound) => tracing::warn!("an exception has no matching occurrence"),
                Err(e) => return Err(e),
            }
            wanted.insert(iid);
        }
        if existed {
            // Occurrences changed earlier that are back in their slot now.
            let len = main.end().map_or(Days::zero(), |e| e.utc() - start.utc());
            for e in self.exceptions(&v).await? {
                let iid = s(&e, "id").to_string();
                let Some(slot) = when(&e["originalStartTime"]) else { continue };
                let slot = start.like(slot.utc());
                if wanted.contains(&iid) || dates(main, "EXDATE").contains(&slot.utc()) {
                    continue;
                }
                let mut o = main.clone();
                for n in ["RRULE", "RDATE", "EXDATE"] {
                    o.remove(n);
                }
                o.set_when("DTSTART", &slot);
                o.set_when("DTEND", &slot.plus(len));
                let b = self.body(&o, marker);
                let mut u = self.url(&["events", &iid]);
                u.query_pairs_mut().append_pair("sendUpdates", "none");
                match self.auth.send(|c| c.put(u.clone()).json(&b)).await {
                    Ok(_) | Err(AErr::NotFound | AErr::MarkerGone) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        let version = self.get(id).await?.map(|r| r.version).unwrap_or_default();
        Ok((id.into(), version))
    }

    async fn delete(&self, id: &str) -> ARes<()> {
        let mut u = self.url(&["events", id]);
        u.query_pairs_mut().append_pair("sendUpdates", "none");
        match self.auth.send(|c| c.delete(u.clone())).await {
            Ok(_) | Err(AErr::NotFound | AErr::MarkerGone) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn respond(&self, id: &str, slot: Option<DateTime<Utc>>, status: &str) -> ARes<()> {
        let mut v = self.event(id).await?.ok_or(AErr::NotFound)?;
        if let Some(t) = slot {
            let start = when(&v["start"]).ok_or(AErr::NotFound)?;
            // The second half of a series that was split in two is named "id_R20270105T150000".
            let base = id.rsplit_once("_R").map_or(id, |(b, _)| b);
            v = self.event(&instance_id(base, &start.like(t))).await?.ok_or(AErr::NotFound)?;
        }
        let mut me = own(&v).cloned().ok_or(AErr::Other("Google no longer lists you as a guest".into()))?;
        me["responseStatus"] = json!(status);
        let mut u = self.url(&["events", s(&v, "id")]);
        u.query_pairs_mut().append_pair("sendUpdates", "all");
        // With `attendeesOmitted` Google takes over this one answer and leaves the other guests as they are.
        let b = json!({ "attendeesOmitted": true, "attendees": [me] });
        self.auth.send(|c| c.patch(u.clone()).json(&b)).await?;
        Ok(())
    }

    async fn test(&self) -> ARes<String> {
        let u = self.url(&[]);
        let v = self.auth.send(|c| c.get(u.clone())).await?;
        Ok(v["summary"].as_str().unwrap_or("Google Calendar").into())
    }
}
