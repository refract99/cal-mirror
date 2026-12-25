//! The parts of Google Calendar v3 that matter: sync tokens, cancelled instances, exceptions, etags.
use super::json;
use axum::response::Response;
use cal_mirror::ics::{expand_rule, parse_naive};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{json as j, Value};
use std::collections::{BTreeMap, HashMap};

/// Address of the Google account, which is not one of the identities.
pub const ACCOUNT: &str = "me@gmail.example";

#[derive(Default)]
pub struct Google {
    /// id to (number of last change, event)
    pub items: BTreeMap<String, (u64, Value)>,
    pub n: u64,
    pub expire_tokens: bool,
    pub page: usize,
}

fn instant(v: &Value) -> DateTime<Utc> {
    match v["date"].as_str() {
        Some(d) => NaiveDate::parse_from_str(d, "%Y-%m-%d").unwrap().and_hms_opt(0, 0, 0).unwrap().and_utc(),
        None => DateTime::parse_from_rfc3339(v["dateTime"].as_str().unwrap()).unwrap().to_utc(),
    }
}

impl Google {
    pub fn save(&mut self, id: &str, mut v: Value) -> Value {
        self.n += 1;
        v["id"] = id.into();
        v["etag"] = format!("\"g{}\"", self.n).into();
        if v["iCalUID"].is_null() {
            v["iCalUID"] = format!("{id}@google.com").into();
        }
        if v["status"].is_null() {
            v["status"] = "confirmed".into();
        }
        self.items.insert(id.into(), (self.n, v.clone()));
        v
    }
    pub fn live(&self) -> Vec<Value> {
        self.items.values().map(|v| v.1.clone()).filter(|v| v["status"] != "cancelled" && v["recurringEventId"].is_null()).collect()
    }
    pub fn cancel(&mut self, id: &str) {
        let mut v = self.items[id].1.clone();
        v["status"] = "cancelled".into();
        // The changed occurrences of a series go with it.
        self.items.retain(|_, x| x.1["recurringEventId"] != id);
        self.save(id, v);
    }
    /// A booking made by an outside tool. `t` is "2027-01-05T10:00".
    pub fn book(&mut self, id: &str, title: &str, t: &str, extra: Value) {
        let n = chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M").unwrap().and_utc();
        let f = |d: DateTime<Utc>| j!({ "dateTime": d.to_rfc3339(), "timeZone": "America/New_York" });
        let mut v = j!({ "summary": title, "start": f(n), "end": f(n + chrono::Duration::minutes(30)), "organizer": { "email": "someone@x.example" } });
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        self.save(id, v);
    }

    /// Google's own invitation: the owner is a guest, someone else organises.
    pub fn invite(&mut self, id: &str, title: &str, t: &str, answer: &str, extra: Value) {
        let guest = |m: &str| j!({ "email": m, "responseStatus": "accepted" });
        let mut v = j!({ "organizer": { "email": "olga@org.example" },
            "attendees": [guest("olga@org.example"), { "email": ACCOUNT, "self": true, "responseStatus": answer }, guest("third@org.example")] });
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        self.book(id, title, t, v);
    }
    /// The owner's answer to an event or an occurrence.
    pub fn answer_of(&self, id: &str) -> String {
        let a = self.items[id].1["attendees"].as_array().unwrap().iter().find(|a| a["self"] == true).unwrap();
        a["responseStatus"].as_str().unwrap().into()
    }
    /// The owner answers in Google Calendar.
    pub fn respond(&mut self, id: &str, answer: &str) {
        let mut v = self.items.get(id).map(|x| x.1.clone()).unwrap_or_else(|| self.instance(id).expect("no such event"));
        v["attendees"].as_array_mut().unwrap().iter_mut().find(|a| a["self"] == true).unwrap()["responseStatus"] = answer.into();
        self.save(id, v);
    }
    /// An occurrence nobody has touched, as Google shows it when asked by id.
    fn instance(&self, id: &str) -> Option<Value> {
        let (mid, slot) = id.rsplit_once('_')?;
        let ma = &self.items.get(mid)?.1;
        let t = cal_mirror::tz::to_utc(chrono_tz::UTC, parse_naive(slot)?);
        if !ma["recurrence"].is_array() || !Self::slots(ma).contains(&t) {
            return None;
        }
        let mut v = ma.clone();
        let len = instant(&ma["end"]) - instant(&ma["start"]);
        for (k, x) in [("start", t), ("end", t + len), ("originalStartTime", t)] {
            v[k] = if slot.len() == 8 {
                j!({ "date": x.format("%Y-%m-%d").to_string() })
            } else {
                j!({ "dateTime": x.to_rfc3339(), "timeZone": ma["start"]["timeZone"] })
            };
        }
        v.as_object_mut().unwrap().remove("recurrence");
        v["recurringEventId"] = mid.into();
        v["id"] = id.into();
        Some(v)
    }

    /// Slots of a series, before exceptions.
    fn slots(m: &Value) -> Vec<DateTime<Utc>> {
        let s = instant(&m["start"]);
        let day = m["start"]["date"].is_string();
        let z: chrono_tz::Tz = m["start"]["timeZone"].as_str().unwrap_or("UTC").parse().expect("Google needs a named zone for a series");
        let (mut out, mut ex) = (vec![], vec![]);
        for r in m["recurrence"].as_array().unwrap() {
            let r = r.as_str().unwrap();
            if let Some(rule) = r.strip_prefix("RRULE:") {
                if let Some(u) = rule.split("UNTIL=").nth(1) {
                    assert_eq!(u.split(';').next().unwrap().ends_with('Z'), !day, "Google rejects this UNTIL: {rule}");
                }
                out.extend(expand_rule(z, s.with_timezone(&z).naive_local(), day, rule, None, None, 500));
            } else {
                let (head, vals) = r.split_once(':').unwrap();
                let dz: chrono_tz::Tz = head.split("TZID=").nth(1).map_or(chrono_tz::UTC, |t| t.parse().unwrap());
                let v = vals.split(',').map(|v| cal_mirror::tz::to_utc(dz, parse_naive(v).unwrap()));
                if head.starts_with("EXDATE") {
                    ex.extend(v)
                } else {
                    out.extend(v)
                }
            }
        }
        // The start is the first occurrence of a series that has extra dates only.
        if !m["recurrence"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().starts_with("RRULE")) {
            out.push(s);
        }
        out.retain(|t| !ex.contains(t));
        out
    }

    fn check(v: &Value) -> Option<Response> {
        (v["start"].is_null() || v["end"].is_null() || instant(&v["end"]) < instant(&v["start"]))
            .then(|| json(400, j!({ "error": { "code": 400, "errors": [{ "reason": "timeRangeEmpty" }] } })))
    }

    pub fn handle(&mut self, m: &str, path: &str, q: &HashMap<String, String>, body: &[u8]) -> Response {
        let seg: Vec<&str> = path.trim_start_matches("/google/v3/calendars/").split('/').collect();
        let body: Value = serde_json::from_slice(body).unwrap_or_default();
        if m == "PATCH" {
            assert_eq!(q.get("sendUpdates").map(String::as_str), Some("all"), "Google tells the organizer");
        } else if m != "GET" {
            assert_eq!(q.get("sendUpdates").map(String::as_str), Some("none"), "holds never mail anyone");
        }
        match (m, seg.as_slice()) {
            ("GET", [_]) => json(200, j!({ "summary": "Primary" })),
            ("GET", [_, "events"]) => {
                let since = q.get("syncToken").map(|t| t.trim_start_matches("st-").parse::<u64>().unwrap());
                if since.is_some() && std::mem::take(&mut self.expire_tokens) {
                    return json(410, j!({ "error": { "code": 410, "errors": [{ "reason": "fullSyncRequired" }] } }));
                }
                let all: Vec<Value> =
                    self.items
                        .values()
                        .filter(|(n, v)| {
                            since.is_none_or(|s| *n > s) && q.get("iCalUID").is_none_or(|u| v["iCalUID"] == u.as_str())
                        // Cancelled instances are listed even when deleted events are not.
                        && (since.is_some() || v["status"] != "cancelled" || !v["recurringEventId"].is_null())
                        })
                        .map(|(_, v)| {
                            if v["status"] == "cancelled" && v["recurringEventId"].is_null() {
                                j!({ "id": v["id"], "status": "cancelled" })
                            } else {
                                v.clone()
                            }
                        })
                        .collect();
                let from: usize = q.get("pageToken").and_then(|p| p.parse().ok()).unwrap_or(0);
                let size = if self.page == 0 { 2500 } else { self.page };
                let mut out = j!({ "items": all.iter().skip(from).take(size).collect::<Vec<_>>() });
                if from + size < all.len() {
                    out["nextPageToken"] = (from + size).to_string().into()
                } else {
                    out["nextSyncToken"] = format!("st-{}", self.n).into()
                }
                json(200, out)
            }
            ("POST", [_, "events"]) => {
                if let Some(r) = Self::check(&body) {
                    return r;
                }
                let id = body["id"].as_str().unwrap().to_string();
                assert!(id.len() >= 5 && id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='v')), "not a valid Google id: {id}");
                if self.items.contains_key(&id) {
                    return json(409, j!({ "error": { "code": 409, "errors": [{ "reason": "duplicate" }] } }));
                }
                json(200, self.save(&id, body))
            }
            ("GET", [_, "events", id]) => match self.items.get(*id).map(|v| v.1.clone()).or_else(|| self.instance(id)) {
                Some(v) => json(200, v),
                None => json(404, j!({})),
            },
            // Only ever the owner's own answer. Without `attendeesOmitted` the list would replace all guests.
            ("PATCH", [_, "events", id]) => {
                assert_eq!(body["attendeesOmitted"], true, "the other guests must stay");
                assert_eq!(body.as_object().unwrap().len(), 2, "nothing but the answer: {body}");
                let list = body["attendees"].as_array().unwrap();
                assert!(list.len() == 1 && list[0]["email"] == ACCOUNT, "{body}");
                if !self.items.contains_key(*id) && self.instance(id).is_none() {
                    return json(404, j!({}));
                }
                self.respond(id, list[0]["responseStatus"].as_str().unwrap());
                json(200, self.items[*id].1.clone())
            }
            ("PUT", [_, "events", id]) => {
                if let Some(r) = Self::check(&body) {
                    return r;
                }
                let mut b = body;
                if let Some((_, old)) = self.items.get(*id) {
                    for k in ["iCalUID", "recurringEventId", "originalStartTime"] {
                        if !old[k].is_null() {
                            b[k] = old[k].clone();
                        }
                    }
                    if old["recurrence"].is_array() && (old["recurrence"] != b["recurrence"] || old["start"] != b["start"]) {
                        self.items.retain(|_, v| v.1["recurringEventId"] != *id);
                    }
                    return json(200, self.save(id, b));
                }
                // An instance that has not been touched before.
                let Some((mid, slot)) = id.rsplit_once('_') else { return json(404, j!({})) };
                let Some((_, ma)) = self.items.get(mid) else { return json(404, j!({})) };
                let t = cal_mirror::tz::to_utc(chrono_tz::UTC, parse_naive(slot).unwrap());
                if !ma["recurrence"].is_array() || !Self::slots(ma).contains(&t) {
                    return json(404, j!({}));
                }
                b["recurringEventId"] = mid.into();
                b["iCalUID"] = ma["iCalUID"].clone();
                b["originalStartTime"] = if slot.len() == 8 {
                    j!({ "date": t.format("%Y-%m-%d").to_string() })
                } else {
                    j!({ "dateTime": t.to_rfc3339(), "timeZone": ma["start"]["timeZone"] })
                };
                json(200, self.save(id, b))
            }
            ("DELETE", [_, "events", id]) => match self.items.get(*id) {
                Some((_, v)) if v["status"] != "cancelled" => {
                    self.items.retain(|_, v| v.1["recurringEventId"] != *id);
                    self.cancel(id);
                    axum::response::IntoResponse::into_response(axum::http::StatusCode::NO_CONTENT)
                }
                Some(_) => json(410, j!({ "error": { "code": 410, "errors": [{ "reason": "deleted" }] } })),
                None => json(404, j!({})),
            },
            _ => json(405, j!({})),
        }
    }

    /// Every busy slot between now and a year ahead, as Google would show them.
    pub fn busy(&self, only_ours: bool) -> Vec<(i64, i64)> {
        let mut out = vec![];
        let ours = |v: &Value| !only_ours || !v["extendedProperties"]["private"]["calmirror_link"].is_null();
        for (id, (_, v)) in self.items.iter().filter(|(_, (_, v))| v["status"] != "cancelled" && ours(v)) {
            let len = (instant(&v["end"]) - instant(&v["start"])).num_seconds();
            if v["recurrence"].is_array() {
                let ex: Vec<DateTime<Utc>> =
                    self.items.values().filter(|x| x.1["recurringEventId"] == id.as_str()).map(|x| instant(&x.1["originalStartTime"])).collect();
                out.extend(Self::slots(v).into_iter().filter(|s| !ex.contains(s)).map(|s| (s.timestamp(), s.timestamp() + len)));
            } else {
                let s = instant(&v["start"]).timestamp();
                out.push((s, s + len));
            }
        }
        out.sort();
        out
    }
}
