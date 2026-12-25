//! One in-process stand-in for every outside system, and an engine wired to it.
#![allow(dead_code)]
pub mod google;
pub mod graph;
pub mod smtp;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use cal_mirror::adapters::AErr;
use cal_mirror::db::{now, Event, Source};
use cal_mirror::engine::Engine;
use cal_mirror::ics::Cal;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

pub const ME: &str = "me@one.example";
pub const ME2: &str = "me@two.example";
pub const ME3: &str = "me@three.example";

#[derive(Default)]
pub struct Dav {
    /// href to (etag number, document)
    pub items: BTreeMap<String, (u64, String)>,
    /// href to the number of its last change, deletions included
    pub changed: BTreeMap<String, u64>,
    pub n: u64,
    pub no_sync: bool,
    pub expire_tokens: bool,
}

#[derive(Default)]
pub struct World {
    pub dav: Dav,
    pub google: google::Google,
    /// A second Google calendar, for a customer.
    pub customer: google::Google,
    /// A calendar shared with the first account, id `family@group.example`.
    pub family: google::Google,
    /// The first account may not change the shared calendar.
    pub family_read_only: bool,
    /// Address the token endpoint signs in; the default is the usual one.
    pub other_account: bool,
    pub graph: graph::Graph,
    pub feed: (u64, String),
    /// Path prefixes that answer 503, or 429 when paired with a number of seconds.
    pub down: HashSet<&'static str>,
    pub limit: HashMap<&'static str, u64>,
    /// Every request as "METHOD /path".
    pub log: Vec<String>,
    /// What the token endpoint reports as the life of the refresh token.
    pub refresh_life: Option<i64>,
    /// Fail the n-th write from now after carrying it out, as if the answer were lost.
    pub lose_answer: Option<u32>,
}
pub type Shared = Arc<Mutex<World>>;

pub fn q(uri: &Uri) -> HashMap<String, String> {
    url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect()
}
pub fn json(status: u16, v: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(v)).into_response()
}

async fn serve(State(w): State<Shared>, method: Method, uri: Uri, h: HeaderMap, body: Bytes) -> Response {
    let mut w = w.lock().unwrap();
    let path = uri.path().to_string();
    let m = method.as_str().to_string();
    w.log.push(format!("{m} {path}"));
    if w.down.iter().any(|d| path.starts_with(d)) {
        return (StatusCode::SERVICE_UNAVAILABLE, "down").into_response();
    }
    if let Some(s) = w.limit.iter().find(|(p, _)| path.starts_with(**p)).map(|(_, s)| *s) {
        return (StatusCode::TOO_MANY_REQUESTS, [("retry-after", s.to_string())], "slow down").into_response();
    }
    let write = matches!(m.as_str(), "PUT" | "POST" | "PATCH" | "DELETE") && !path.starts_with("/token") && !path.starts_with("/ms");
    let r = if path.starts_with("/dav/cal/") {
        dav(&mut w.dav, &m, &path, &h, &body)
    } else if path == "/token" || path.ends_with("/oauth2/v2.0/token") {
        let form: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
        if form.get("refresh_token").is_some_and(|t| t == "revoked") {
            return json(400, serde_json::json!({ "error": "invalid_grant" }));
        }
        let mut v = serde_json::json!({ "access_token": format!("at-{}", form.get("refresh_token").or(form.get("code")).cloned().unwrap_or_default()), "expires_in": 3600 });
        if form.get("grant_type").is_some_and(|g| g == "authorization_code") {
            v["refresh_token"] = "rt-main".into();
        }
        if let Some(l) = w.refresh_life {
            v["refresh_token_expires_in"] = l.into();
        }
        json(200, v)
    } else if path.ends_with("/users/me/calendarList") {
        let auth = h.get("authorization").unwrap().to_str().unwrap();
        // A finished sign-in comes back with the code as its token.
        let me = if auth.contains("customer") {
            "me@bolt.example"
        } else if w.other_account && auth.contains("at-abc") {
            "someone@else.example"
        } else {
            google::ACCOUNT
        };
        let role = if w.family_read_only { "reader" } else { "writer" };
        json(
            200,
            serde_json::json!({ "items": [
            { "id": "family@group.example", "summary": "Family", "accessRole": role },
            { "id": me, "summary": me, "primary": true, "accessRole": "owner" }] }),
        )
    } else if path.starts_with("/google/v3/calendars/family") {
        w.family.handle(&m, &path, &q(&uri), &body)
    } else if path == "/graph/v1.0/me/calendars" {
        json(
            200,
            serde_json::json!({ "value": [
            { "id": "AAsecond=", "name": "Team", "canEdit": true, "isDefaultCalendar": false, "owner": { "address": "Me@Corp.example" } },
            { "id": "AAmain=", "name": "Calendar", "canEdit": true, "isDefaultCalendar": true, "owner": { "address": "Me@Corp.example" } }] }),
        )
    } else if path.starts_with("/google/") {
        // The access token says whose "primary" calendar is meant.
        let customer = h.get("authorization").is_some_and(|a| a.to_str().unwrap().contains("customer"));
        let g = if customer { &mut w.customer } else { &mut w.google };
        g.handle(&m, &path, &q(&uri), &body)
    } else if path.starts_with("/graph/") {
        let host = h.get("host").unwrap().to_str().unwrap().to_string();
        w.graph.handle(&host, &m, &path, &q(&uri), &body)
    } else if path == "/feed.ics" {
        let tag = format!("\"f{}\"", w.feed.0);
        if h.get("if-none-match").is_some_and(|t| t.to_str().unwrap() == tag) {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            ([("etag", tag)], w.feed.1.clone()).into_response()
        }
    } else {
        StatusCode::NOT_FOUND.into_response()
    };
    if write {
        if let Some(n) = w.lose_answer {
            w.lose_answer = if n == 0 { None } else { Some(n - 1) };
            if n == 0 {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }
    r
}

impl Dav {
    pub fn put(&mut self, name: &str, ics: &str) {
        self.n += 1;
        self.items.insert(format!("/dav/cal/{name}"), (self.n, ics.into()));
        self.changed.insert(format!("/dav/cal/{name}"), self.n);
    }
    pub fn delete(&mut self, name: &str) {
        self.n += 1;
        assert!(self.items.remove(&format!("/dav/cal/{name}")).is_some(), "{name} is not on the hub");
        self.changed.insert(format!("/dav/cal/{name}"), self.n);
    }
}

fn dav(d: &mut Dav, m: &str, path: &str, h: &HeaderMap, body: &Bytes) -> Response {
    let b = String::from_utf8_lossy(body);
    let multi = |s: String| {
        (StatusCode::from_u16(207).unwrap(), format!("<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\" xmlns:s=\"http://calendarserver.org/ns/\">{s}</d:multistatus>")).into_response()
    };
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
    let ok = |href: &str, props: String| {
        format!("<d:response><d:href>{}</d:href><d:propstat><d:prop>{props}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>", esc(href))
    };
    let gone = |href: &str| format!("<d:response><d:href>{}</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>", esc(href));
    match m {
        "PROPFIND" if b.contains("getctag") => multi(ok(path, format!("<s:getctag>{}</s:getctag>", d.n))),
        "PROPFIND" if b.contains("resourcetype") => {
            multi(ok(path, "<d:displayname>Calendar</d:displayname><d:resourcetype><d:collection/><c:calendar/></d:resourcetype>".into()))
        }
        "PROPFIND" => multi(d.items.iter().map(|(k, (e, _))| ok(k, format!("<d:getetag>\"{e}\"</d:getetag>"))).collect()),
        "REPORT" if b.contains("sync-collection") => {
            if d.no_sync {
                return StatusCode::METHOD_NOT_ALLOWED.into_response();
            }
            let t = b.split("<d:sync-token>").nth(1).unwrap().split('<').next().unwrap();
            if !t.is_empty() && d.expire_tokens {
                d.expire_tokens = false;
                return StatusCode::FORBIDDEN.into_response();
            }
            let since: u64 = t.trim_start_matches("tok/").parse().unwrap_or(0);
            let mut s = String::new();
            for (k, n) in d.changed.iter().filter(|x| *x.1 > since) {
                match d.items.get(k) {
                    Some((e, _)) => s += &ok(k, format!("<d:getetag>\"{e}\"</d:getetag>")),
                    None if !t.is_empty() => s += &gone(k),
                    None => assert!(*n > 0),
                }
            }
            multi(format!("{s}<d:sync-token>tok/{}</d:sync-token>", d.n))
        }
        "REPORT" => multi(
            b.split("<d:href>")
                .skip(1)
                .map(|x| {
                    let k = x.split('<').next().unwrap().replace("&amp;", "&");
                    d.items
                        .get(&k)
                        .map_or_else(|| gone(&k), |(e, data)| ok(&k, format!("<d:getetag>\"{e}\"</d:getetag><c:calendar-data>{}</c:calendar-data>", esc(data))))
                })
                .collect(),
        ),
        "GET" => d.items.get(path).map_or(StatusCode::NOT_FOUND.into_response(), |(e, data)| ([("etag", format!("\"{e}\""))], data.clone()).into_response()),
        "PUT" => {
            if let Some(want) = h.get("if-match") {
                if d.items.get(path).is_none_or(|(e, _)| format!("\"{e}\"") != want.to_str().unwrap()) {
                    return StatusCode::PRECONDITION_FAILED.into_response();
                }
            }
            let new = Cal::parse(&b).expect("cal-mirror writes valid iCalendar");
            assert!(new.main().is_some());
            // As SabreDAV does: one UID may exist only once in a calendar.
            if d.items.iter().any(|(k, (_, x))| k != path && Cal::parse(x).is_ok_and(|c| c.uid() == new.uid())) {
                return StatusCode::CONFLICT.into_response();
            }
            let name = path.trim_start_matches("/dav/cal/").to_string();
            d.put(&name, &b);
            (StatusCode::CREATED, [("etag", format!("\"{}\"", d.n))]).into_response()
        }
        "DELETE" if d.items.contains_key(path) => {
            d.delete(path.trim_start_matches("/dav/cal/"));
            StatusCode::NO_CONTENT.into_response()
        }
        "DELETE" => StatusCode::NOT_FOUND.into_response(),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

pub struct Env {
    pub e: Arc<Engine>,
    pub w: Shared,
    pub smtp: smtp::Smtp,
    pub base: String,
    pub dir: tempfile::TempDir,
    pub yaml: String,
}

impl Env {
    pub async fn new() -> Env {
        Self::with_hub(None).await
    }

    /// `hub` replaces the fake CalDAV server: (address, username, password).
    pub async fn with_hub(hub: Option<(String, String, String)>) -> Env {
        let w: Shared = Default::default();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let app = axum::Router::new().fallback(serve).with_state(w.clone());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let smtp = smtp::Smtp::start().await;
        let dir = tempfile::tempdir().unwrap();
        let sec = dir.path().join("secrets/t");
        std::fs::create_dir_all(&sec).unwrap();
        let put = |n: &str, v: Value| std::fs::write(sec.join(format!("{n}.yaml")), serde_yaml_ng::to_string(&v).unwrap()).unwrap();
        let (url, user, pass) = hub.unwrap_or((format!("{base}/dav/cal/"), "u".into(), "p".into()));
        put("hub", serde_json::json!({ "url": url, "username": user, "password": pass }));
        put("google", serde_json::json!({ "client_id": "c", "client_secret": "s", "refresh_token": "rt-main" }));
        put("customer", serde_json::json!({ "client_id": "c", "client_secret": "s", "refresh_token": "rt-customer" }));
        put("m365", serde_json::json!({ "client_id": "c", "client_secret": "s", "refresh_token": "rt-ms" }));
        put("feed", serde_json::json!({ "link": format!("{base}/feed.ics") }));
        put("smtp", serde_json::json!({ "username": "u", "password": "p" }));
        put("smtp2", serde_json::json!({ "username": "u2", "password": "p" }));
        use argon2::PasswordHasher;
        put("admin", serde_json::json!({ "password_hash": argon2::Argon2::default().hash_password(b"open sesame").unwrap().to_string() }));
        let db = match std::env::var("TEST_POSTGRES") {
            Ok(url) => {
                let name = format!("t{}", uuid::Uuid::new_v4().simple());
                sqlx::any::install_default_drivers();
                let mut c = <sqlx::AnyConnection as sqlx::Connection>::connect(&format!("{url}/postgres")).await.unwrap();
                sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}"))).execute(&mut c).await.unwrap();
                format!("{url}/{name}")
            }
            Err(_) => format!("sqlite://{}/t.db", dir.path().display()),
        };
        let yaml = format!(
            "listen: 127.0.0.1:0\ndatabase_url: {db}\ntimezone: America/New_York\npublic_url: https://cal.example\nadmin: {{password_hash_secret: t/admin}}\nsecrets: {{provider: file, namespace: t, path: {}/secrets}}\nallow_insecure: true\nidentities:\n  - {{address: {ME}, smtp_secret: t/smtp}}\n  - {{address: {ME2}, smtp_secret: t/smtp2, default_category: Two}}\n  - {{address: {ME3}, smtp_secret: t/smtp}}\nendpoints: {{google_api: {base}/google/v3, google_auth: {base}/auth, google_token: {base}/token, graph_api: {base}/graph/v1.0, ms_login: {base}/ms}}\n",
            dir.path().display()
        );
        let e = cal_mirror::build(cal_mirror::config::Config::from_yaml(&yaml).unwrap()).await.unwrap();
        e.db.set("smtp", &smtp.addr).await.unwrap();
        Env { e, w, smtp, base, dir, yaml }
    }

    /// What a crash and a new start leave: the database only.
    pub async fn restart(&mut self) {
        self.e = cal_mirror::build(cal_mirror::config::Config::from_yaml(&self.yaml).unwrap()).await.unwrap();
    }

    pub async fn source(&self, id: &str, kind: &str, role: &str, secret: &str) -> Source {
        sqlx::query("INSERT INTO sources (id, name, type, role, secret_ref, poll_interval_s, copy_level, category, created_at) VALUES ($1,$1,$2,$3,$4,20,'time_title',$5,$6)")
            .bind(id).bind(kind).bind(role).bind(format!("t/{secret}")).bind(if role == "customer" { id } else { "" }).bind(now()).execute(&self.e.db.pool).await.unwrap();
        self.e.db.source(id).await.unwrap().unwrap()
    }
    pub async fn hub(&self) -> Source {
        self.source("hub", "caldav", "hub", "hub").await
    }
    pub async fn google(&self) -> Source {
        self.source("google", "google", "outside_tools", "google").await
    }
    /// Hub and outside-tools calendar, both read once.
    pub async fn pair() -> Env {
        let e = Env::new().await;
        e.hub().await;
        e.google().await;
        e.poll().await;
        e
    }
    pub async fn set(&self, col: &'static str, id: &str, val: &str) {
        let sql = format!("UPDATE sources SET {col} = {} WHERE id = '{id}'", if val.parse::<i64>().is_ok() { val.into() } else { format!("'{val}'") });
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&self.e.db.pool).await.unwrap();
    }

    pub async fn poll_one(&self, id: &str) -> Result<u32, AErr> {
        let s = self.e.db.source(id).await.unwrap().unwrap();
        self.e.poll_and_note(&s, false).await
    }
    /// Poll every source, retry what waits, and send mail, without waiting for any clock.
    pub async fn poll(&self) {
        for s in self.e.db.sources().await.unwrap() {
            if s.active() {
                self.e.poll_and_note(&s, false).await.unwrap();
            }
        }
        self.settle().await;
    }
    pub async fn settle(&self) {
        self.due().await;
        self.e.retry_dirty().await.unwrap();
        self.e.answer_due().await.unwrap();
        self.e.send_due().await.unwrap();
        self.due().await;
    }
    /// Let every waiting time pass.
    pub async fn due(&self) {
        for q in [
            "UPDATE events SET retry_at = 0",
            "UPDATE outbox SET next_at = 0",
            "UPDATE google_answers SET next_at = 0 WHERE next_at IS NOT NULL",
            "UPDATE links SET last_written_at = last_written_at - 5",
        ] {
            sqlx::query(q).execute(&self.e.db.pool).await.unwrap();
        }
        self.e.mem.lock().unwrap().not_before.clear();
    }
    /// Full comparison; returns the number of repairs.
    pub async fn compare(&self) -> u32 {
        let (r, missed) = self.e.compare_all().await.unwrap();
        assert_eq!(missed, 0);
        r
    }

    pub fn hub_docs(&self) -> Vec<Cal> {
        self.w.lock().unwrap().dav.items.values().map(|v| Cal::parse(&v.1).unwrap().normalize()).collect()
    }
    pub fn hub_find(&self, title: &str) -> Option<(String, Cal)> {
        self.w
            .lock()
            .unwrap()
            .dav
            .items
            .iter()
            .filter_map(|(k, v)| Some((k.trim_start_matches("/dav/cal/").to_string(), Cal::parse(&v.1).ok()?.normalize())))
            .find(|(_, c)| c.summary() == title)
    }
    pub fn hub_put(&self, name: &str, ics: &str) {
        self.w.lock().unwrap().dav.put(name, ics);
    }
    /// Change an item on the hub as a calendar app would.
    pub fn hub_edit(&self, title: &str, f: impl FnOnce(&mut Cal)) {
        let (name, mut c) = self.hub_find(title).unwrap_or_else(|| panic!("{title} is not on the hub"));
        f(&mut c);
        self.hub_put(&name, &c.to_ics());
    }
    pub fn hub_delete(&self, title: &str) {
        let name = self.hub_find(title).unwrap().0;
        self.w.lock().unwrap().dav.delete(&name);
    }
    pub fn holds(&self) -> Vec<Value> {
        self.w.lock().unwrap().google.live().into_iter().filter(|v| !v["extendedProperties"]["private"]["calmirror_link"].is_null()).collect()
    }
    pub fn writes(&self) -> usize {
        self.w
            .lock()
            .unwrap()
            .log
            .iter()
            .filter(|l| ["PUT ", "PATCH ", "DELETE "].iter().any(|m| l.starts_with(m)) || (l.starts_with("POST ") && !l.contains("token")))
            .count()
    }
    pub async fn events(&self) -> Vec<Event> {
        sqlx::query_as("SELECT * FROM events WHERE deleted = 0 ORDER BY starts_at, id").fetch_all(&self.e.db.pool).await.unwrap()
    }
    pub async fn activity(&self) -> Vec<String> {
        let v: Vec<(String, String, String)> =
            sqlx::query_as("SELECT action, event_summary, detail FROM activity ORDER BY id").fetch_all(&self.e.db.pool).await.unwrap();
        v.into_iter().map(|r| format!("{}|{}|{}", r.0, r.1, r.2)).collect()
    }
    pub async fn had(&self, action: &str) -> bool {
        self.activity().await.iter().any(|a| a.starts_with(action))
    }
    pub async fn token(&self) -> cal_mirror::db::Token {
        if self.e.db.tokens().await.unwrap().is_empty() {
            sqlx::query(
                "INSERT INTO tokens (id, agent_name, token_hash, token_suffix, scopes, created_at) VALUES ('tok','agent','h','abcd','invitations:file',$1)",
            )
            .bind(now())
            .execute(&self.e.db.pool)
            .await
            .unwrap();
        }
        self.e.db.tokens().await.unwrap().remove(0)
    }
    /// File an attachment; returns the result word, or "refused".
    pub async fn file(&self, ics: &str, who: &str, msg: &str) -> String {
        let t = self.token().await;
        match self.e.file(cal_mirror::filing::Filing { ics, invited: who, message_id: msg, suggested: "", token: &t }).await.unwrap() {
            Ok(v) => v["result"].as_str().unwrap().into(),
            Err(_) => "refused".into(),
        }
    }
    /// Answer an invitation on the hub.
    pub fn answer(&self, title: &str, who: &str, status: &str) {
        self.hub_edit(title, |c| {
            for e in c.events_mut() {
                e.attendee_mut(who).unwrap().set_param("PARTSTAT", status);
            }
        });
    }
}

/// A plain event `days` from today at `hour` New York time, one hour long. `extra` lines end in "\n".
pub fn ics(uid: &str, title: &str, days: i64, hour: u32, extra: &str) -> String {
    let d = (chrono::Utc::now().date_naive() + chrono::Duration::days(days)).format("%Y%m%d");
    format!("BEGIN:VCALENDAR\nVERSION:2.0\nPRODID:-//test//EN\nBEGIN:VEVENT\nUID:{uid}\nDTSTAMP:20260101T000000Z\nSUMMARY:{title}\nDTSTART;TZID=America/New_York:{d}T{hour:02}0000\nDTEND;TZID=America/New_York:{d}T{:02}0000\n{extra}END:VEVENT\nEND:VCALENDAR\n", hour + 1).replace('\n', "\r\n")
}

pub fn invite(uid: &str, title: &str, days: i64, hour: u32, seq: u32, who: &str) -> String {
    ics(uid, title, days, hour, &format!("SEQUENCE:{seq}\nORGANIZER;CN=Olga:mailto:olga@org.example\nATTENDEE;PARTSTAT=ACCEPTED:mailto:olga@org.example\nATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{who}\n")).replace("VERSION:2.0\r\n", "VERSION:2.0\r\nMETHOD:REQUEST\r\n")
}
