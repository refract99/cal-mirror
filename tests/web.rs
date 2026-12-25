//! The console and the agent API over HTTP.
mod common;
use base64::Engine;
use common::*;
use serde_json::{json, Value};
use std::collections::HashMap;

struct Site {
    e: Env,
    url: String,
    c: reqwest::Client,
    cookie: String,
}

async fn site() -> Site {
    let e = Env::new().await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let app = cal_mirror::web::router(e.e.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    Site { e, url, c: reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap(), cookie: String::new() }
}

fn token(html: &str) -> String {
    html.split("name=\"csrf\" value=\"").nth(1).unwrap().split('"').next().unwrap().into()
}
fn cookie(r: &reqwest::Response) -> String {
    let c = r.headers()["set-cookie"].to_str().unwrap();
    assert!(c.contains("HttpOnly") && c.contains("Secure") && c.contains("SameSite"));
    c.split(';').next().unwrap().into()
}

impl Site {
    async fn sign_in(&self, pw: &str) -> reqwest::Response {
        let r = self.c.get(format!("{}/signin", self.url)).send().await.unwrap();
        let k = cookie(&r);
        let t = token(&r.text().await.unwrap());
        self.c.post(format!("{}/signin", self.url)).header("cookie", k).form(&[("csrf", t.as_str()), ("password", pw)]).send().await.unwrap()
    }
    async fn open(&mut self) {
        let r = self.sign_in("open sesame").await;
        assert_eq!(r.status(), 303);
        self.cookie = cookie(&r);
    }
    async fn get(&self, p: &str) -> String {
        let r = self.c.get(format!("{}{p}", self.url)).header("cookie", &self.cookie).send().await.unwrap();
        assert_eq!(r.status(), 200, "{p}");
        r.text().await.unwrap()
    }
    /// Post a form; returns the page it leads to.
    async fn post(&self, p: &str, f: &[(&str, &str)]) -> String {
        let mut f: HashMap<&str, &str> = f.iter().copied().collect();
        let t = token(&self.get("/rules").await);
        f.insert("csrf", &t);
        let r = self.c.post(format!("{}{p}", self.url)).header("cookie", &self.cookie).form(&f).send().await.unwrap();
        match r.headers().get("location").or(r.headers().get("hx-redirect")).map(|l| l.to_str().unwrap().to_string()) {
            Some(l) => self.get(&l).await,
            None => r.text().await.unwrap(),
        }
    }
    async fn call(&self, m: &str, p: &str, tok: &str, b: Value) -> (u16, Value) {
        let mut r = self.c.request(m.parse().unwrap(), format!("{}/api/v1{p}", self.url));
        if !tok.is_empty() {
            r = r.bearer_auth(tok);
        }
        let r = if b.is_null() { r } else { r.json(&b) }.send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }
    async fn new_token(&self, scopes: &[&str]) -> String {
        let mut f = vec![("agent", "mail-inbox")];
        f.extend(scopes.iter().map(|s| (*s, "on")));
        let page = self.post("/tokens", &f).await;
        let i = page.find("cm_").expect("the token is shown");
        page[i..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect()
    }
}

fn b64(s: &str) -> String {
    base64::prelude::BASE64_STANDARD.encode(s)
}

#[tokio::test]
async fn sign_in_lockout_and_csrf() {
    let mut s = site().await;
    for p in ["/", "/sources", "/invitations", "/rules", "/tokens/new", "/overview/live"] {
        let r = s.c.get(format!("{}{p}", s.url)).send().await.unwrap();
        assert_eq!((r.status().as_u16(), r.headers()["location"].to_str().unwrap()), (303, "/signin"), "{p}");
    }
    s.open().await;
    s.get("/").await;
    // No CSRF token, no change.
    for body in [vec![], vec![("csrf", "wrong")]] {
        let r = s.c.post(format!("{}/pause", s.url)).header("cookie", &s.cookie).form(&body).send().await.unwrap();
        assert_eq!(r.status(), 403);
    }
    assert!(!cal_mirror::db::Settings::load(&s.e.e.db).await.unwrap().paused);
    s.post("/signout", &[]).await;
    let r = s.c.get(format!("{}/", s.url)).header("cookie", &s.cookie).send().await.unwrap();
    assert_eq!(r.status(), 303, "the old cookie no longer works");
    for i in 0..5 {
        assert_eq!(s.sign_in("wrong").await.status(), 401, "{i}");
    }
    assert_eq!(s.sign_in("open sesame").await.status(), 429, "locked, even with the right password");
    // Locked out in the database, so a restart does not help an attacker.
    sqlx::query("UPDATE settings SET value = '0|1' WHERE key = 'signin_fails'").execute(&s.e.e.db.pool).await.unwrap();
    assert_eq!(s.sign_in("open sesame").await.status(), 303);
}

#[tokio::test]
async fn sources_from_the_console() {
    let mut s = site().await;
    s.open().await;
    assert!(s.get("/sources?new=1&type=caldav").await.contains("becomes the hub"));
    let page = s.post("/sources", &[("type", "caldav"), ("name", "Baïkal"), ("secret_ref", "t/hub"), ("interval", "5 seconds")]).await;
    assert!(page.contains("shortest interval is 10 seconds") && page.contains("Baïkal"), "the entry is kept");
    let page = s.post("/sources", &[("type", "caldav"), ("name", "Baïkal"), ("secret_ref", "t/hub"), ("interval", "20 seconds")]).await;
    assert!(page.contains("Source added") && page.contains("Everything, both ways"));
    let google = [("type", "google"), ("name", "Google primary"), ("secret_ref", "t/google"), ("interval", "45 s")];
    let page = s.post("/sources", &google).await;
    assert!(page.contains("Nothing is read or written until") && page.contains("me@gmail.example"), "{page}");
    let g = s.e.e.db.sources().await.unwrap()[1].id.clone();
    s.post(&format!("/sources/{g}"), &[&google[..], &[("calendar", "primary")]].concat()).await;
    s.post(
        "/sources",
        &[
            ("type", "feed"),
            ("name", "Cu <b>st</b>"),
            ("secret_ref", "t/feed"),
            ("interval", "15 minutes"),
            ("category", "Cust"),
            ("copy_level", "time_title"),
            ("skip_declined", "on"),
            ("write_back", "on"),
        ],
    )
    .await;
    let all = s.e.e.db.sources().await.unwrap();
    assert_eq!(all.iter().map(|x| x.role.as_str()).collect::<Vec<_>>(), ["hub", "outside_tools", "customer"]);
    let c = &all[2];
    assert_eq!((c.poll_interval_s, c.write_back), (900, 0), "a feed cannot be written to");
    assert!(!s.get("/sources").await.contains("<b>st"), "names are escaped");
    s.e.w.lock().unwrap().feed = (1, ics("f", "Theirs", 3, 10, ""));
    s.e.hub_put("a.ics", &ics("a", "Mine", 3, 12, "CATEGORIES:X\n"));
    s.e.poll().await;
    let page = s.get("/").await;
    assert!(page.contains("3 of 3 sources healthy"), "{page}");
    assert!(page.contains("Copy in, time and title"));
    // Test connection: a good and a bad secret.
    assert!(s.post(&format!("/sources/{}/test", all[0].id), &[]).await.contains("● Connected to “Calendar”"));
    s.post(&format!("/sources/{}", all[0].id), &[("name", "Baïkal"), ("secret_ref", "t/nothing"), ("interval", "20 s")]).await;
    let page = s.post(&format!("/sources/{}/test", all[0].id), &[]).await;
    assert!(page.contains("✕ the secret t/nothing does not exist"), "{page}");
    s.post(&format!("/sources/{}", all[0].id), &[("name", "Baïkal"), ("secret_ref", "t/hub"), ("interval", "20 s")]).await;
    // Copy level and category reach what is copied already.
    let save = |level: &'static str, cat: &'static str| {
        vec![("name", "Acme"), ("secret_ref", "t/feed"), ("interval", "15 minutes"), ("category", cat), ("copy_level", level)]
    };
    s.post(&format!("/sources/{}", c.id), &save("time_only", "Acme Inc")).await;
    s.e.poll().await;
    let d = s.e.hub_find("Acme").expect("titles are gone").1;
    assert_eq!(d.category(), "Acme Inc");
    // Call information: on for new sources, stored as ticked, and existing copies follow.
    let page = s.get("/sources?new=1&type=feed").await;
    assert!(page.contains(r#"name="include_call" value="1" checked"#), "{page}");
    s.e.w.lock().unwrap().feed = (2, ics("f", "Theirs", 3, 10, "LOCATION:https://acme.zoom.us/j/81234567890\n"));
    for (tick, there) in [(false, false), (true, true), (false, false)] {
        let mut form = save("time_title", "Acme Inc");
        form.extend(tick.then_some(("include_call", "1")));
        s.post(&format!("/sources/{}", c.id), &form).await;
        assert_eq!(s.e.e.db.source(&c.id).await.unwrap().unwrap().include_call, tick as i64);
        assert_eq!(s.get(&format!("/sources?sel={}", c.id)).await.contains(r#"name="include_call" value="1" checked"#), tick);
        s.e.poll().await;
        assert_eq!(s.e.hub_find("Theirs").unwrap().1.to_ics().contains("zoom.us"), there);
    }
    // Pause and resume.
    assert!(s.post(&format!("/sources/{}/pause", c.id), &[]).await.contains("❙❙ Paused"));
    assert!(s.post(&format!("/sources/{}/pause", c.id), &[]).await.contains(">Pause<"));
    // The hub cannot be removed; a customer can, after a question.
    s.post(&format!("/sources/{}/remove", all[0].id), &[]).await;
    assert!(s.get(&format!("/sources/{}/remove", c.id)).await.contains("Acme"));
    s.post(&format!("/sources/{}/remove", c.id), &[]).await;
    s.e.settle().await;
    s.e.settle().await;
    assert_eq!(s.e.e.db.sources().await.unwrap().len(), 2);
    assert_eq!(s.e.hub_docs().len(), 1);
}

#[tokio::test]
async fn a_failing_source_is_read_at_once_after_save_or_test() {
    let mut s = site().await;
    s.open().await;
    let sec = s.e.dir.path().join("secrets/t");
    let form = [("type", "caldav"), ("name", "Hub"), ("secret_ref", "t/late"), ("interval", "30 s")];
    s.post("/sources", &form).await;
    let src = s.e.e.db.sources().await.unwrap().remove(0);
    let due = |s: &Site| s.e.e.mem.lock().unwrap().next_poll[&src.id] <= std::time::Instant::now();
    for path in ["", "/test"] {
        std::fs::remove_file(sec.join("late.yaml")).ok();
        s.e.e.forget_adapter(&src);
        assert!(s.e.e.poll_and_note(&src, false).await.is_err());
        assert!(!due(&s), "it waits after a failure");
        std::fs::copy(sec.join("hub.yaml"), sec.join("late.yaml")).unwrap();
        s.post(&format!("/sources/{}{path}", src.id), &form).await;
        assert!(due(&s), "after {path:?}");
        s.e.e.poll_and_note(&src, false).await.unwrap();
    }
}

#[tokio::test]
async fn provider_sign_in() {
    let mut s = site().await;
    s.open().await;
    let sec = s.e.dir.path().join("secrets/t/new.yaml");
    std::fs::write(&sec, "client_id: c\nclient_secret: s\n").unwrap();
    s.post("/sources", &[("type", "google"), ("name", "G"), ("secret_ref", "t/new"), ("interval", "45 s")]).await;
    let id = s.e.e.db.sources().await.unwrap()[0].id.clone();
    let t = token(&s.get("/rules").await);
    let r = s.c.post(format!("{}/sources/{id}/signin", s.url)).header("cookie", &s.cookie).form(&[("csrf", t)]).send().await.unwrap();
    let to = url::Url::parse(r.headers()["location"].to_str().unwrap()).unwrap();
    let q: HashMap<_, _> = to.query_pairs().into_owned().collect();
    assert_eq!(
        (q["scope"].as_str(), q["code_challenge_method"].as_str(), q["redirect_uri"].as_str()),
        ("https://www.googleapis.com/auth/calendar", "S256", "https://cal.example/oauth/callback")
    );
    assert!(s.get("/oauth/callback?state=forged&code=x").await.contains("Sign-in did not work"));
    let r = s.c.get(format!("{}/oauth/callback?state={}&code=abc", s.url, q["state"])).header("cookie", &s.cookie).send().await.unwrap();
    assert!(r.headers()["location"].to_str().unwrap().contains("signed-in"));
    assert!(std::fs::read_to_string(&sec).unwrap().contains("rt-main"));
    assert!(s.get(&format!("/oauth/callback?state={}&code=abc", q["state"])).await.contains("did not work"), "a state works once");
    s.e.poll().await;
}

#[tokio::test]
async fn the_agent_api() {
    let mut s = site().await;
    s.open().await;
    s.e.hub().await;
    s.e.google().await;
    s.e.poll().await;
    let t = s.new_token(&["invitations:file", "proposals:create", "events:read", "events:categorize"]).await;
    assert!(!s.get("/rules").await.contains(&t), "shown once");
    let body =
        |ics: &str, who: &str, m: &str| json!({ "ics": b64(ics), "invited_address": who, "message_id": m, "mailbox": "in", "suggested_category": "Hint" });
    let (code, v) = s.call("POST", "/invitations", &t, body(&invite("i", "Meet", 5, 9, 0, ME), &ME.to_uppercase(), "m1")).await;
    assert_eq!((code, v["result"].as_str(), v["category"].as_str()), (200, Some("created"), Some("Hint")));
    let id = v["event_id"].as_str().unwrap().to_string();
    assert!(s.e.hub_find("Meet").is_some());
    let (_, again) = s.call("POST", "/invitations", &t, body(&invite("i", "Meet", 5, 9, 0, ME), ME, "m1")).await;
    assert_eq!(again, v);
    for (b, want, code) in [
        (body("junk", ME, "m2"), 400, "bad_attachment"),
        (json!({ "ics": "%%%", "invited_address": ME, "message_id": "m" }), 400, "bad_attachment"),
        (json!({ "nothing": 1 }), 400, "bad_request"),
        (body(&invite("j", "M", 5, 9, 0, ME), "who@else.example", "m3"), 422, "unknown_identity"),
    ] {
        let (c, v) = s.call("POST", "/invitations", &t, b).await;
        assert_eq!((c, v["code"].as_str().unwrap()), (want, code));
        assert!(!v["message"].as_str().unwrap().is_empty());
    }
    let page = s.get("/invitations").await;
    assert!(page.contains("1 unanswered") && page.contains("mail-inbox"));

    let day = chrono::Utc::now().date_naive() + chrono::Duration::days(5);
    let (from, to) = (day.to_string(), (day + chrono::Duration::days(1)).to_string());
    s.e.hub_put("w.ics", &ics("w", "Weekly", -2, 13, "CATEGORIES:Team\nRRULE:FREQ=WEEKLY\n"));
    s.e.poll().await;
    let (_, v) = s.call("GET", &format!("/events?from={from}&to={to}"), &t, Value::Null).await;
    let names: Vec<&str> = v.as_array().unwrap().iter().map(|x| x["summary"].as_str().unwrap()).collect();
    assert_eq!(names, ["Meet", "Weekly"], "an occurrence of a series is listed at its own time");
    assert!(v[1]["start"].as_str().unwrap().starts_with(&format!("{from}T13:00")));
    assert_eq!(v[0]["owner_status"], "needs-action");
    let (_, v) = s.call("GET", &format!("/events?from={from}&to={to}&q=WEEK"), &t, Value::Null).await;
    assert_eq!(v.as_array().unwrap().len(), 1);
    let (_, v) = s.call("GET", &format!("/events?from={from}&to={to}&category=hint"), &t, Value::Null).await;
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(s.call("GET", "/events?from=x&to=y", &t, Value::Null).await.0, 400);

    let (c, v) = s.call("PATCH", &format!("/events/{id}/category"), &t, json!({ "category": "Acme, Inc" })).await;
    assert_eq!((c, v["category"].as_str()), (200, Some("Acme, Inc")));
    assert_eq!(s.e.hub_find("Meet").unwrap().1.category(), "Acme, Inc");
    assert_eq!(s.call("PATCH", "/events/none/category", &t, json!({ "category": "X" })).await.0, 404);

    let p = json!({ "title": "Coffee", "start": format!("{from}T10:00"), "end": format!("{from}T11:00"), "identity": ME, "quote": "10?", "source_message_id": "q1" });
    let (c, v) = s.call("POST", "/proposals", &t, p.clone()).await;
    assert_eq!(c, 201);
    assert_eq!(s.call("POST", "/proposals", &t, p).await, (201, v.clone()));
    let pid = v["proposal_id"].as_str().unwrap();
    assert_eq!(s.e.hub_docs().len(), 2, "nothing is written until the owner agrees");
    assert!(s.get(&format!("/proposals/{pid}/edit")).await.contains("10:00"));
    let page = s.post(&format!("/proposals/{pid}/edit"), &[("title", "Coffee!"), ("date", &from), ("start", "11:00"), ("end", "10:30")]).await;
    assert!(page.contains("end must be after"));
    s.post(&format!("/proposals/{pid}/edit"), &[("title", "Coffee!"), ("date", &from), ("start", "11:00"), ("end", "11:30")]).await;
    assert!(s.e.hub_find("Coffee!").is_some());

    let (c, v) = s.call("GET", "/health", &t, Value::Null).await;
    assert_eq!((c, v["sources"].as_array().unwrap().len(), v["sources"][0]["status"].as_str()), (200, 2, Some("healthy")));
    assert!(v["last_invitation_filed_at"].is_string());

    // Scopes, revocation, rate limit.
    let r = s.new_token(&["events:read"]).await;
    assert_eq!(s.call("POST", "/invitations", &r, json!({})).await.0, 403);
    assert_eq!(s.call("GET", "/health", "", Value::Null).await.0, 401);
    assert_eq!(s.call("GET", "/health", "cm_guess", Value::Null).await.0, 401);
    let mut limited = 0;
    for _ in 0..62 {
        limited += (s.call("GET", "/health", &r, Value::Null).await.0 == 429) as i32;
    }
    assert_eq!(limited, 3, "60 in a minute, one of which was refused above");
    let tid: String = sqlx::query_scalar("SELECT id FROM tokens WHERE scopes = 'events:read'").fetch_one(&s.e.e.db.pool).await.unwrap();
    s.post(&format!("/tokens/{tid}/revoke"), &[]).await;
    assert_eq!(s.call("GET", "/health", &r, Value::Null).await.0, 401);
    let log = s.e.activity().await.join("\n");
    assert!(log.contains("Health checked||By agent mail-inbox") && log.contains("Event proposed|Coffee|"));
    let hashes: Vec<(String,)> = sqlx::query_as("SELECT token_hash FROM tokens").fetch_all(&s.e.e.db.pool).await.unwrap();
    assert!(hashes.iter().all(|h| !h.0.contains("cm_")));
}

#[tokio::test]
async fn rules_and_settings() {
    let mut s = site().await;
    s.open().await;
    s.e.hub().await;
    s.e.google().await;
    s.e.poll().await;
    s.post("/rules", &[("kind", "organizer_domain"), ("pattern", "org.example"), ("category", "Org")]).await;
    s.post("/rules", &[("kind", "invited_address"), ("pattern", ME), ("category", "Main")]).await;
    let order = || async { s.e.e.db.rules().await.unwrap().into_iter().map(|r| r.category).collect::<Vec<_>>() };
    assert_eq!(order().await, ["Boardy", "Bookings", "Org", "Main", "Unsorted"]);
    s.e.file(&invite("i", "One", 5, 9, 0, ME), ME, "m1").await;
    assert_eq!(s.e.hub_find("One").unwrap().1.category(), "Org");
    let rules = s.e.e.db.rules().await.unwrap();
    s.post(&format!("/rules/{}/up", rules[3].id), &[]).await;
    assert_eq!(order().await, ["Boardy", "Bookings", "Main", "Org", "Unsorted"]);
    s.e.file(&invite("j", "Two", 5, 9, 0, ME), ME, "m2").await;
    assert_eq!(s.e.hub_find("Two").unwrap().1.category(), "Main");
    // The fallback stays, and stays last.
    s.post(&format!("/rules/{}/delete", rules[4].id), &[]).await;
    s.post(&format!("/rules/{}/up", rules[4].id), &[]).await;
    s.post(&format!("/rules/{}/down", rules[2].id), &[]).await;
    s.post(&format!("/rules/{}", rules[4].id), &[("category", "Other")]).await;
    s.post(&format!("/rules/{}/delete", rules[3].id), &[]).await;
    assert_eq!(order().await, ["Boardy", "Bookings", "Org", "Other"]);
    s.post(&format!("/rules/{}", rules[2].id), &[("kind", "organizer_domain"), ("pattern", "x.example"), ("category", "Ex")]).await;
    assert!(s.get(&format!("/rules/{}/menu", rules[2].id)).await.contains("Delete"));
    assert!(s.get("/rules").await.contains("x.example"));

    let good = [
        ("hold_title", "BUSY"),
        ("mirror_months", "6"),
        ("unanswered_block", "on"),
        ("put_back_holds", "on"),
        ("revert_bookings", "on"),
        ("smtp", "mail.example.com:465"),
        ("reply_from_invited", "on"),
        ("fail_polls", "7 polls"),
        ("quiet_days", "2 days"),
        ("notify", ME),
        ("nightly", "03:30"),
    ];
    for (k, v, m) in [
        ("hold_title", " ", "hold title is empty"),
        ("smtp", "nohost", "host:port"),
        ("fail_polls", "many", "how many polls"),
        ("quiet_days", "0", "days without"),
        ("notify", "nobody", "not valid"),
        ("nightly", "25:00", "HH:MM"),
    ] {
        let mut f = good.to_vec();
        f.iter_mut().find(|x| x.0 == k).unwrap().1 = v;
        assert!(s.post("/settings", &f).await.contains(m), "{k}");
    }
    assert!(s.post("/settings", &good).await.contains("● Saved"));
    let set = cal_mirror::db::Settings::load(&s.e.e.db).await.unwrap();
    assert_eq!(
        (set.hold_title.as_str(), set.mirror_months, set.fail_polls, set.quiet_days, set.organise, set.nightly.as_str()),
        ("BUSY", 6, 7, 2, false, "03:30")
    );
    s.e.poll().await;
    assert!(s.e.holds().iter().all(|h| h["summary"] == "BUSY"));
    // Pause and resume everything.
    assert!(s.post("/pause", &[]).await.contains("Resume polling"));
    assert!(s.post("/pause", &[]).await.contains("Pause all polling"));
}

#[tokio::test]
async fn probes_and_metrics_hold_no_secrets() {
    let s = site().await;
    for (p, part) in [("/healthz", "ok"), ("/readyz", "ready"), ("/metrics", "")] {
        let r = s.c.get(format!("{}{p}", s.url)).send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert!(r.text().await.unwrap().contains(part));
    }
    for f in ["app.css", "app.js", "htmx.min.js", "fonts/inter.woff2"] {
        assert_eq!(s.c.get(format!("{}/static/{f}", s.url)).send().await.unwrap().status(), 200);
    }
    assert_eq!(s.c.get(format!("{}/static/../Cargo.toml", s.url)).send().await.unwrap().status(), 404);
}

async fn signed(s: &Site, id: &str) -> String {
    let t = token(&s.get("/rules").await);
    let r = s.c.post(format!("{}/sources/{id}/signin", s.url)).header("cookie", &s.cookie).form(&[("csrf", t)]).send().await.unwrap();
    let to = url::Url::parse(r.headers()["location"].to_str().unwrap()).unwrap();
    let q: HashMap<_, _> = to.query_pairs().into_owned().collect();
    assert!(q["prompt"].contains("select_account"), "the owner picks the account");
    let r = s.c.get(format!("{}/oauth/callback?state={}&code=abc", s.url, q["state"])).header("cookie", &s.cookie).send().await.unwrap();
    match r.headers().get("location") {
        Some(l) => s.get(l.to_str().unwrap()).await,
        None => r.text().await.unwrap(),
    }
}

#[tokio::test]
async fn the_owner_chooses_account_calendar_and_first_day() {
    let mut s = site().await;
    s.open().await;
    s.e.hub().await;
    s.e.w.lock().unwrap().family.book("fam00001", "School play", "2099-01-05T18:00", json!({}));
    std::fs::write(s.e.dir.path().join("secrets/t/new.yaml"), "client_id: c\nclient_secret: s\n").unwrap();
    s.post("/sources", &[("type", "google"), ("name", "Main"), ("secret_ref", "t/google"), ("interval", "45 s"), ("calendar", "primary")]).await;
    let main = s.e.e.db.sources().await.unwrap()[1].clone();
    assert_eq!(main.confirmed, 0, "only once the page has shown the account");
    let today = chrono::Utc::now().with_timezone(&chrono_tz::America::New_York).format("%Y-%m-%d").to_string();
    assert!(s.get("/sources?new=1&type=feed").await.contains(&format!("name=\"start_from\" value=\"{today}\"")), "from the day it is added");
    assert!(!s.get("/sources?new=1&type=caldav").await.contains("becomes the hub"), "there is one already");
    let form = |more: &[(&'static str, &'static str)]| -> Vec<(&'static str, &'static str)> {
        let mut f =
            vec![("type", "google"), ("name", "Family"), ("secret_ref", "t/new"), ("interval", "10 minutes"), ("category", "Family"), ("copy_level", "full")];
        f.extend(more);
        f
    };
    assert!(s.post("/sources", &form(&[("start_from", "24.12.2026")])).await.contains("Write the first day as"));
    let page = s.post("/sources", &form(&[("start_from", "2026-12-24")])).await;
    assert!(page.contains("Sign in, then choose the calendar here"), "{page}");
    let id = s.e.e.db.sources().await.unwrap()[2].id.clone();
    let src = || async { s.e.e.db.source(&id).await.unwrap().unwrap() };
    assert_eq!(src().await.start_from, "2026-12-24");
    let page = signed(&s, &id).await;
    assert!(page.contains("Signed in as <b>me@gmail.example</b>") && page.contains("Family</option>") && page.contains("Not set up"), "{page}");
    s.e.poll().await;
    assert!(s.e.hub_docs().is_empty() && s.e.w.lock().unwrap().log.iter().all(|l| !l.contains("/events")), "nothing is read yet");
    // Not a calendar of this account, one that cannot be written to, and one in use.
    s.e.w.lock().unwrap().family_read_only = true;
    let save = format!("/sources/{id}");
    assert!(s.post(&save, &form(&[("calendar", "other@x")])).await.contains("Choose one of the account"));
    assert!(s.post(&save, &form(&[("calendar", "family@group.example"), ("write_back", "1")])).await.contains("may only read"));
    s.post(&format!("/sources/{}", main.id), &[("name", "Main"), ("secret_ref", "t/google"), ("interval", "45 s"), ("calendar", "primary")]).await;
    assert!(s.post(&save, &form(&[("calendar", "primary")])).await.contains("reads this calendar already"));
    assert_eq!(src().await.confirmed, 0);
    let page = s.post(&save, &form(&[("calendar", "family@group.example"), ("start_from", "2026-12-24")])).await;
    assert!(page.contains("Saved"), "{page}");
    s.e.poll().await;
    assert_eq!(s.e.hub_find("School play").unwrap().1.category(), "Family");
    let page = s.get(&format!("/sources?sel={id}")).await;
    assert!(page.contains("calendar <b>Family</b>") && !page.contains("name=\"calendar\""), "in use, so it stays");
    assert!(s.post(&save, &form(&[("calendar", "primary")])).await.contains("This source is in use"));
    // Turning write-back on for a calendar that can only be read is refused as well.
    assert!(s.post(&save, &form(&[("write_back", "1")])).await.contains("may only read"));
    // Signing in as somebody else changes nothing.
    let secret = s.e.dir.path().join("secrets/t/new.yaml");
    let before = std::fs::read_to_string(&secret).unwrap();
    s.e.w.lock().unwrap().other_account = true;
    let page = signed(&s, &id).await;
    assert!(page.contains("You signed in as someone@else.example") && page.contains("belongs to me@gmail.example"), "{page}");
    assert_eq!((std::fs::read_to_string(&secret).unwrap(), src().await.account), (before, "me@gmail.example".into()));
    s.e.w.lock().unwrap().other_account = false;
    assert!(signed(&s, &id).await.contains("The first poll starts now"));
    // A new first day reaches what is copied already.
    s.post(&save, &form(&[("start_from", "2099-02-01")])).await;
    s.e.poll().await;
    s.e.poll().await;
    assert!(s.e.hub_docs().is_empty());
    s.post(&save, &form(&[("start_from", "")])).await;
    s.e.poll().await;
    assert_eq!(s.e.hub_docs().len(), 1);
}

#[tokio::test]
async fn sources_sharing_a_secret_ask_for_what_any_of_them_needs() {
    let mut s = site().await;
    s.open().await;
    s.e.google().await;
    s.e.source("Family", "google", "customer", "google").await;
    s.e.source("Other", "google", "customer", "customer").await;
    let t = token(&s.get("/rules").await);
    for (id, scope) in [("Family", "https://www.googleapis.com/auth/calendar"), ("Other", "https://www.googleapis.com/auth/calendar.readonly")] {
        let r = s.c.post(format!("{}/sources/{id}/signin", s.url)).header("cookie", &s.cookie).form(&[("csrf", &t)]).send().await.unwrap();
        let to = url::Url::parse(r.headers()["location"].to_str().unwrap()).unwrap();
        assert_eq!(to.query_pairs().find(|p| p.0 == "scope").unwrap().1, scope);
    }
}

#[tokio::test]
async fn a_source_from_before_shows_its_account_and_keeps_its_calendar() {
    let mut s = site().await;
    s.open().await;
    s.e.hub().await;
    s.e.google().await;
    let m = s.e.source("Acme", "m365", "customer", "m365").await;
    s.e.w.lock().unwrap().google.book("booking1", "Intro", "2099-01-05T18:00", json!({}));
    s.e.poll().await;
    assert!(s.get("/sources?sel=google").await.contains("Signed in as <b>me@gmail.example</b> · calendar <b>me@gmail.example</b>"));
    let g = s.e.e.db.source("google").await.unwrap().unwrap();
    assert_eq!((g.confirmed, g.calendar_ref.as_str(), g.start_from.as_str(), g.account.as_str()), (1, "", "", "me@gmail.example"));
    // Not used yet, so there is a choice.
    let page = s.get(&format!("/sources?sel={}", m.id)).await;
    assert!(page.contains("me@corp.example") && page.contains("Calendar (main)") && page.contains("Team"), "{page}");
}

#[tokio::test]
async fn title_rules_are_edited_checked_and_applied() {
    let mut s = site().await;
    s.open().await;
    s.e.hub().await;
    s.e.google().await;
    s.e.source("Family", "google", "customer", "customer").await;
    s.e.w.lock().unwrap().customer.book("fam00001", "N dentist <b>", "2099-01-05T18:00", json!({}));
    s.e.w.lock().unwrap().customer.book("fam00002", "N8N demo", "2099-01-06T18:00", json!({}));
    s.e.poll().await;
    s.e.poll().await;
    assert_eq!(s.e.holds().len(), 2);
    let stored = || async { cal_mirror::titles::of(&s.e.e.db.source("Family").await.unwrap().unwrap()) };
    assert!(stored().await.is_empty());
    assert!(s.get("/sources?sel=Family").await.contains("Add title rule"));
    assert!(!s.get("/sources?sel=hub").await.contains("Add title rule") && !s.get("/sources?sel=google").await.contains("Add title rule"));
    // The buttons change the form only.
    let two =
        [("rules", "1"), ("rule_0_pattern", "^N "), ("rule_0_action", "free"), ("rule_1_pattern", "b"), ("rule_1_action", "category"), ("rule_1_value", "Bee")];
    let with = |more: &[(&'static str, &'static str)]| [&two[..], more].concat();
    let order = |page: &str| (page.find("value=\"^N \""), page.find("value=\"b\""));
    let page = s.post("/sources/rules", &with(&[("do", "down"), ("n", "0")])).await;
    let (n, b) = order(&page);
    assert!(b.unwrap() < n.unwrap() && page.contains("value=\"Bee\""), "{page}");
    assert_eq!(s.post("/sources/rules", &with(&[("do", "add")])).await.matches("Title matches").count(), 3);
    assert_eq!(order(&s.post("/sources/rules", &with(&[("do", "delete"), ("n", "1")])).await).1, None);
    for n in ["0", "9", "x"] {
        let (a, b) = order(&s.post("/sources/rules", &with(&[("do", "up"), ("n", n)])).await);
        assert!(a.unwrap() < b.unwrap());
    }
    assert!(stored().await.is_empty());

    let base = [("name", "Family"), ("secret_ref", "t/customer"), ("interval", "10 minutes"), ("category", "Family"), ("copy_level", "time_title")];
    let save = |more: Vec<(&'static str, &'static str)>| [&base[..], &more].concat();
    let page = s.post("/sources/Family", &save(two.to_vec())).await;
    assert!(page.contains("● Saved") && page.contains("hx-trigger=\"load\""), "{page}");
    assert_eq!((stored().await.len(), stored().await[0].pattern.as_str()), (2, "^N "), "the space at the end stays");
    s.e.poll().await;
    assert_eq!(s.e.holds().len(), 1);
    // A wrong one changes nothing, and what was typed stays on the page.
    for (p, m) in [("(", "Title rule 2: the pattern is not valid"), ("", "Title rule 2: the pattern is empty")] {
        let mut f = two.to_vec();
        f[3].1 = p;
        f[1].1 = "other";
        let page = s.post("/sources/Family", &save(f)).await;
        assert!(page.contains(m) && page.contains("value=\"other\""), "{page}");
        assert_eq!(stored().await[0].pattern, "^N ");
    }
    // What the rules match, before they are saved.
    let page = s
        .post("/sources/Family/matches", &with(&[("rule_2_pattern", "["), ("rule_2_action", "skip"), ("rule_3_pattern", "zzz"), ("rule_3_action", "skip")]))
        .await;
    assert!(page.contains("1 upcoming event matches") && page.contains("Mon 5 Jan 2099") && page.contains("not valid"), "{page}");
    assert!(page.contains("No upcoming event matches") && !page.contains("dentist <b>") && !page.contains("N8N"), "{page}");
    s.e.w.lock().unwrap().down.insert("/google/");
    assert!(s.post("/sources/Family/matches", &two).await.contains("could not be read"));
    s.e.w.lock().unwrap().down.clear();
    // A form without the rules leaves them alone; an emptied list takes them away.
    s.post("/sources/Family", &save(vec![])).await;
    assert_eq!(stored().await.len(), 2);
    // An agent does not see what is left out.
    s.post("/sources/Family", &save(vec![("rules", "1"), ("rule_0_pattern", "^N "), ("rule_0_action", "skip")])).await;
    s.e.poll().await;
    let tok = s.new_token(&["events:read"]).await;
    let (_, v) = s.call("GET", "/events?from=2099-01-01&to=2099-02-01", &tok, Value::Null).await;
    assert_eq!(v.as_array().unwrap().iter().map(|e| e["summary"].as_str().unwrap()).collect::<Vec<_>>(), ["N8N demo"]);
    s.post("/sources/Family", &save(vec![("rules", "1")])).await;
    assert!(stored().await.is_empty());
    s.e.poll().await;
    assert_eq!((s.e.hub_docs().len(), s.e.holds().len()), (2, 2));
    // Another category for the source reaches its events, but not the one the owner labelled.
    s.e.hub_edit("N8N demo", |c| c.set_category("Work"));
    s.e.poll().await;
    let mut f = save(vec![]);
    f[3].1 = "Home";
    s.post("/sources/Family", &f).await;
    s.e.poll().await;
    assert_eq!(s.e.hub_find("N8N demo").unwrap().1.category(), "Work");
    assert_eq!(s.e.hub_docs().iter().filter(|c| c.category() == "Home").count(), 1);
}
