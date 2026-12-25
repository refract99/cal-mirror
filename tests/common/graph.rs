//! The parts of Microsoft Graph that matter: calendar view delta, series, occurrences, transactionId.
use super::json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use cal_mirror::adapters::m365::rule_from;
use cal_mirror::ics::expand_rule;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::{json as j, Value};
use std::collections::{BTreeMap, HashMap};

#[derive(Default)]
pub struct Graph {
    pub items: BTreeMap<String, (u64, Value)>,
    pub gone: BTreeMap<String, u64>,
    pub n: u64,
    pub expire_tokens: bool,
}

fn naive(s: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(s.trim_end_matches('Z').split('.').next().unwrap(), "%Y-%m-%dT%H:%M:%S").unwrap()
}
fn to_utc(v: &mut Value, k: &str) -> String {
    let z: chrono_tz::Tz = v[k]["timeZone"].as_str().unwrap().parse().unwrap();
    let t = cal_mirror::tz::to_utc(z, naive(v[k]["dateTime"].as_str().unwrap()));
    v[k] = j!({ "dateTime": t.format("%Y-%m-%dT%H:%M:%S.0000000").to_string(), "timeZone": "UTC" });
    z.name().to_string()
}

impl Graph {
    pub fn add(&mut self, id: &str, mut v: Value) -> Value {
        if v["start"]["timeZone"] != "UTC" || v["originalStartTimeZone"].is_null() {
            v["originalStartTimeZone"] = to_utc(&mut v, "start").into();
            to_utc(&mut v, "end");
        }
        v["id"] = id.into();
        v["type"] = if v["recurrence"].is_object() { "seriesMaster" } else { "singleInstance" }.into();
        if v["iCalUId"].is_null() {
            v["iCalUId"] = format!("uid-{id}").into();
        }
        self.n += 1;
        self.items.insert(id.into(), (self.n, v.clone()));
        v
    }
    pub fn remove(&mut self, id: &str) {
        self.n += 1;
        self.items.remove(id).unwrap();
        self.gone.insert(id.into(), self.n);
    }
    fn slots(v: &Value) -> Vec<DateTime<Utc>> {
        let z: chrono_tz::Tz = v["originalStartTimeZone"].as_str().unwrap().parse().unwrap();
        let day = v["isAllDay"] == true;
        let s = naive(v["start"]["dateTime"].as_str().unwrap()).and_utc();
        expand_rule(
            if day { chrono_tz::UTC } else { z },
            if day { s.naive_utc() } else { s.with_timezone(&z).naive_local() },
            day,
            &rule_from(&v["recurrence"]).unwrap(),
            None,
            None,
            200,
        )
    }

    pub fn handle(&mut self, host: &str, m: &str, path: &str, q: &HashMap<String, String>, body: &[u8]) -> Response {
        let seg: Vec<&str> = path.trim_start_matches("/graph/v1.0/me/").split('/').collect();
        let body: Value = serde_json::from_slice(body).unwrap_or_default();
        match (m, seg.as_slice()) {
            ("GET", ["calendar"]) => json(200, j!({ "name": "Calendar" })),
            ("GET", ["calendarView", "delta"]) => {
                let since: u64 = q.get("$deltatoken").and_then(|t| t.parse().ok()).unwrap_or(0);
                if since > 0 && std::mem::take(&mut self.expire_tokens) {
                    return json(410, j!({ "error": { "code": "syncStateNotFound" } }));
                }
                let mut out = vec![];
                for (id, (n, v)) in &self.items {
                    if *n > since {
                        out.push(j!({ "id": id, "type": v["type"], "subject": v["subject"] }));
                        if v["recurrence"].is_object() {
                            out.push(j!({ "id": format!("{id}!x"), "type": "occurrence", "seriesMasterId": id }));
                        }
                    }
                }
                if since > 0 {
                    out.extend(self.gone.iter().filter(|x| *x.1 > since).map(|(id, _)| j!({ "id": id, "@removed": { "reason": "deleted" } })));
                }
                json(200, j!({ "value": out, "@odata.deltaLink": format!("http://{host}/graph/v1.0/me/calendarView/delta?$deltatoken={}", self.n) }))
            }
            ("POST", ["events"]) => {
                let tx = body["transactionId"].as_str().unwrap().to_string();
                if let Some((_, v)) = self.items.values().find(|(_, v)| v["transactionId"] == tx.as_str()) {
                    return json(201, v.clone());
                }
                let id = format!("AAMk{}=", self.n + 1);
                json(201, self.add(&id, body))
            }
            ("GET", ["events", id, "instances"]) => {
                let Some((_, v)) = self.items.get(*id) else { return json(404, j!({})) };
                let (a, z) = (naive(&q["startDateTime"]).and_utc(), naive(&q["endDateTime"]).and_utc());
                let out: Vec<Value> = Self::slots(v).into_iter().filter(|s| *s >= a && *s < z).map(|s| {
                    let t = s.format("%Y-%m-%dT%H:%M:%S.0000000").to_string();
                    j!({ "id": format!("{id}!{}", s.timestamp()), "originalStart": format!("{}Z", s.format("%Y-%m-%dT%H:%M:%S")), "start": { "dateTime": t, "timeZone": "UTC" } })
                }).collect();
                json(200, j!({ "value": out }))
            }
            ("GET", ["events", id]) => self.items.get(*id).map_or(json(404, j!({ "error": { "code": "ErrorItemNotFound" } })), |v| json(200, v.1.clone())),
            ("PATCH", ["events", id]) => {
                if let Some((mid, t)) = id.split_once('!') {
                    let Some((_, mut v)) = self.items.get(mid).cloned() else { return json(404, j!({})) };
                    let mut e = v.clone();
                    e["start"] = body["start"].clone();
                    e["end"] = body["end"].clone();
                    e["originalStartTimeZone"] = to_utc(&mut e, "start").into();
                    to_utc(&mut e, "end");
                    e["id"] = (*id).into();
                    e["recurrence"] = Value::Null;
                    e["originalStart"] = DateTime::from_timestamp(t.parse().unwrap(), 0).unwrap().format("%Y-%m-%dT%H:%M:%SZ").to_string().into();
                    e.as_object_mut().unwrap().remove("exceptionOccurrences");
                    let mut list = v["exceptionOccurrences"].as_array().cloned().unwrap_or_default();
                    list.retain(|x| x["id"] != *id);
                    list.push(e);
                    v["exceptionOccurrences"] = list.into();
                    self.add(mid, v);
                    return json(200, j!({}));
                }
                let Some((_, mut v)) = self.items.get(*id).cloned() else { return json(404, j!({})) };
                for (k, x) in body.as_object().unwrap() {
                    v[k] = x.clone();
                }
                if body["start"].is_object() {
                    v["originalStartTimeZone"] = to_utc(&mut v, "start").into();
                    to_utc(&mut v, "end");
                }
                json(200, self.add(id, v))
            }
            ("DELETE", ["events", id]) => {
                if let Some((mid, t)) = id.split_once('!') {
                    let Some((_, mut v)) = self.items.get(mid).cloned() else { return json(404, j!({})) };
                    let z: chrono_tz::Tz = v["originalStartTimeZone"].as_str().unwrap().parse().unwrap();
                    let d = DateTime::from_timestamp(t.parse().unwrap(), 0).unwrap().with_timezone(&z).format("%Y-%m-%d").to_string();
                    let mut list = v["cancelledOccurrences"].as_array().cloned().unwrap_or_default();
                    list.push(format!("OID.{mid}.{d}").into());
                    v["cancelledOccurrences"] = list.into();
                    self.add(mid, v);
                } else if self.items.contains_key(*id) {
                    self.remove(id);
                } else {
                    return json(404, j!({}));
                }
                StatusCode::NO_CONTENT.into_response()
            }
            _ => json(405, j!({})),
        }
    }
}
