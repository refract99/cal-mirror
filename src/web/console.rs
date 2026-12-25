//! The four screens of the console.
use super::auth::Session;
use super::{ago, day_label, interval, interval_long, midnight, parse_interval, render, when_words, App, Page, Web};
use crate::adapters::oauth::{self, Account, Calendar, MAIN};
use crate::adapters::AErr;
use crate::db::{self, now, Db, Settings, Source, SourceState};
use crate::engine::Engine;
use crate::ics::Cal;
use crate::titles::{self, TitleRule, ACTIONS};
use askama::Template;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect};
use axum::routing::{get, post};
use axum::{Extension, Form, Router};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub type Fields = HashMap<String, String>;
type Chip = (&'static str, String);

pub struct Chrome {
    pub at: &'static str,
    pub csrf: String,
    pub version: String,
    pub flash: &'static str,
    pub bad: bool,
}

/// Messages shown after a redirect, by code, so that a link cannot put words on the page.
fn flash(code: &str) -> (&'static str, bool) {
    match code {
        "saved" => ("Saved", false),
        "added" => ("Source added. The first poll starts now.", false),
        "added-signin" => ("Source added. Sign in to the provider to start polling.", false),
        "added-choose" => ("Source added. Check the account, choose the calendar and press Save.", false),
        "signed-in" => ("Signed in. The first poll starts now.", false),
        "signed-in-choose" => ("Signed in. Check the account, choose the calendar and press Save.", false),
        "removing" => ("The source is being removed together with its copies and holds.", false),
        "proposal" => ("Added to the calendar", false),
        "dismissed" => ("Proposal dismissed", false),
        "revoked" => ("Token revoked", false),
        "rule" => ("Rules updated", false),
        "no-hub" => ("Add a hub calendar on Sources first, and check that it can be reached", true),
        "e-title" => ("Not saved: the hold title is empty", true),
        "e-smtp" => ("Not saved: write the mail server as host:port, for example mail.example.com:465", true),
        "e-polls" => ("Not saved: write how many polls may fail as a number from 1 to 1000", true),
        "e-days" => ("Not saved: write the days without an invitation as a number from 1 to 365", true),
        "e-notify" => ("Not saved: the address to notify is not valid", true),
        "e-time" => ("Not saved: write the comparison time as HH:MM", true),
        _ => ("", false),
    }
}

pub fn chrome(w: &Web, at: &'static str, s: &Session, q: &Fields) -> Chrome {
    let v = env!("CARGO_PKG_VERSION");
    let kube = w.engine.cfg.secrets.provider == "kubernetes" || w.engine.cfg.demo;
    let (flash, bad) = flash(q.get("m").map_or("", |m| m));
    Chrome { at, csrf: s.csrf.clone(), version: format!("v{v}{}", if kube { " on Kubernetes" } else { "" }), flash, bad }
}

pub fn go(to: &str) -> Page {
    Ok(Redirect::to(to).into_response())
}

pub fn routes() -> Router<Arc<Web>> {
    Router::new()
        .route("/", get(overview))
        .route("/overview/live", get(live))
        .route("/pause", post(pause_all))
        .route("/compare", post(compare))
        .route("/signout", post(super::auth::sign_out))
        .route("/sources", get(sources).post(create))
        .route("/sources/rules", post(edit_rules))
        .route("/sources/{id}", post(save))
        .route("/sources/{id}/matches", post(matches))
        .route("/sources/{id}/test", post(test))
        .route("/sources/{id}/pause", post(pause))
        .route("/sources/{id}/remove", post(remove))
        .route("/sources/{id}/signin", post(sign_in))
        .route("/oauth/callback", get(callback))
        .route("/invitations", get(invitations))
        .route("/rules", get(rules))
        .route("/settings", post(settings))
}

// ---- Overview ---------------------------------------------------------------------------------

struct Health {
    name: String,
    kind: &'static str,
    role: String,
    interval: String,
    last: String,
    chip: Chip,
    detail: String,
}

struct View {
    subtitle: String,
    paused: bool,
    comparing: String,
    events: i64,
    window: String,
    hold_title: String,
    holds: i64,
    bookings: i64,
    awaiting: i64,
    alerts: usize,
    alert: String,
    sources: Vec<Health>,
    activity: Vec<(String, String, String, String)>,
    hub: String,
    hub_polled: String,
}

#[derive(Template)]
#[template(path = "overview.html")]
struct Overview {
    p: Chrome,
    v: View,
}
#[derive(Template)]
#[template(path = "live_swap.html")]
struct Live {
    p: Chrome,
    v: View,
}

pub const KINDS: [(&str, &str); 4] = [("google", "Google Calendar"), ("m365", "Microsoft 365"), ("feed", "Calendar feed link"), ("caldav", "CalDAV")];
fn kind_name(k: &str) -> &'static str {
    KINDS.iter().find(|x| x.0 == k).map_or("Unknown", |x| x.1)
}

fn chip(s: &Source, st: &SourceState, all_paused: bool) -> Chip {
    if s.removing == 1 {
        return ("idle", "Removing".into());
    }
    if s.paused == 1 || all_paused {
        return ("idle", "❙❙ Paused".into());
    }
    if s.confirmed == 0 {
        return ("warn", "▲ Not set up".into());
    }
    match st.status.as_str() {
        "failing" => ("err", "✕ Failing".into()),
        "expiring" => ("warn", "▲ Sign-in expiring".into()),
        "healthy" => ("ok", "● Healthy".into()),
        _ if st.consecutive_failures > 0 => ("warn", "▲ Not connected".into()),
        _ => ("idle", "Not polled yet".into()),
    }
}

fn level(s: &Source) -> &'static str {
    match s.copy_level.as_str() {
        "full" => "full details",
        "time_title" if s.include_call == 1 => "time, title and call information",
        "time_title" => "time and title",
        _ => "time only",
    }
}

async fn view(e: &Engine) -> anyhow::Result<View> {
    let db = &e.db;
    let set = Settings::load(db).await?;
    let n = now();
    let (mut list, mut good, mut active) = (vec![], 0, 0);
    let (mut hub, mut hub_polled) = (String::new(), String::new());
    for s in db.sources().await? {
        let st = db.state(&s.id).await?;
        let c = chip(&s, &st, set.paused);
        if s.is_hub() {
            hub = s.name.clone();
            hub_polled = st.last_poll_at.map_or("not polled yet".into(), |t| format!("polled {}", ago(Some(t))));
        }
        if s.paused == 0 && s.removing == 0 {
            active += 1;
            good += (c.0 == "ok") as i32;
        }
        let role = match s.role.as_str() {
            "hub" => "Hub calendar".to_string(),
            "outside_tools" => "Holds out, bookings in".into(),
            _ => format!("Copy in, {}", level(&s)),
        };
        list.push(Health {
            name: s.name.clone(),
            kind: kind_name(&s.kind),
            role,
            interval: interval(s.poll_interval_s),
            last: st.last_poll_at.map_or("Never".into(), |t| ago(Some(t))),
            chip: c,
            detail: st.status_detail,
        });
    }
    let alerts = db.open_alerts().await?;
    let used: Option<i64> = sqlx::query_scalar("SELECT MAX(last_used_at) FROM tokens").fetch_one(&db.pool).await?;
    let quiet = alerts.iter().find(|a| a.kind == "no_invitations");
    let any_token = !db.tokens().await?.is_empty();
    let c: Chip = if quiet.is_some() {
        ("warn", "▲ Quiet".into())
    } else if any_token {
        ("ok", "● Healthy".into())
    } else {
        ("idle", "No agent yet".into())
    };
    if any_token {
        active += 1;
        good += (c.0 == "ok") as i32;
    }
    list.push(Health {
        name: "Agent API".into(),
        kind: "Inbound calls",
        role: "Invitations from agents".into(),
        interval: "on call".into(),
        last: ago(used),
        chip: c,
        detail: quiet.map(|a| a.message.clone()).unwrap_or_default(),
    });
    let (comparing, running) = match e.mem.lock().unwrap().comparing {
        Some((_, 0)) => ("Comparing…".to_string(), true),
        Some((d, t)) => (format!("Comparing {d} of {t}"), true),
        None => (String::new(), false),
    };
    let last = match db.setting("last_comparison").await? {
        _ if running => "full comparison running".to_string(),
        Some(v) => {
            let p: Vec<i64> = v.split('|').filter_map(|x| x.parse().ok()).collect();
            let t = super::local(p[0]);
            let day = if n - p[0] < 86_400 { String::new() } else { t.format("%-d %b ").to_string() };
            let what = match p.get(1).copied().unwrap_or(0) {
                0 => "no repairs needed".to_string(),
                1 => "1 repair".into(),
                k => format!("{k} repairs"),
            };
            let missed = p.get(2).copied().unwrap_or(0);
            format!("last full comparison {day}{}, {what}{}", t.format("%H:%M"), if missed > 0 { format!(", {missed} not reached") } else { String::new() })
        }
        None => "no full comparison yet".into(),
    };
    let rows: Vec<(i64, String, String, String)> =
        sqlx::query_as("SELECT at, action, event_summary, detail FROM activity WHERE at >= $1 ORDER BY at DESC, id DESC LIMIT 50")
            .bind(midnight())
            .fetch_all(&db.pool)
            .await?;
    Ok(View {
        subtitle: format!("{good} of {active} sources healthy · {last}"),
        paused: set.paused,
        comparing,
        events: db.count("SELECT COUNT(*) FROM events WHERE deleted = 0 AND hidden = 0 AND ends_at > $1 AND starts_at < $2", &[n, set.horizon()]).await?,
        window: if set.mirror_months == 0 { "all future events".into() } else { format!("next {} months", set.mirror_months) },
        hold_title: set.hold_title,
        holds: db.count("SELECT COUNT(*) FROM links l JOIN sources s ON s.id = l.source_id JOIN events e ON e.id = l.event_id WHERE l.kind = 'hold' AND l.remote_fp <> '' AND s.role = 'outside_tools' AND e.ends_at > $1", &[n]).await?,
        bookings: db.count("SELECT COUNT(*) FROM events WHERE origin = 'google' AND deleted = 0 AND ends_at > $1", &[n]).await?,
        awaiting: db.count("SELECT COUNT(*) FROM invitations WHERE state = 'awaiting'", &[]).await?,
        alert: alerts.first().map_or("Nothing open".into(), |a| a.message.clone()),
        alerts: alerts.len(),
        sources: list,
        activity: rows.into_iter().map(|r| (super::local(r.0).format("%H:%M").to_string(), r.1, r.2, r.3)).collect(),
        hub,
        hub_polled,
    })
}

async fn overview(State(w): App, Extension(s): Extension<Session>, Query(q): Query<Fields>) -> Page {
    render(Overview { p: chrome(&w, "overview", &s, &q), v: view(&w.engine).await? })
}
async fn live(State(w): App, Extension(s): Extension<Session>, Query(q): Query<Fields>) -> Page {
    render(Live { p: chrome(&w, "overview", &s, &q), v: view(&w.engine).await? })
}

async fn pause_all(State(w): App) -> Page {
    let db = &w.engine.db;
    let on = !Settings::load(db).await?.paused;
    db.set("paused", if on { "1" } else { "0" }).await?;
    if on {
        // Let a write that is under way finish before answering.
        drop(w.engine.lock.lock().await);
    } else {
        db.mark_all_dirty().await?;
    }
    db.log(if on { "Polling paused" } else { "Polling resumed" }, "", "All sources, from the console", "info", "").await?;
    go("/")
}

async fn compare(State(w): App) -> Page {
    if !w.engine.cfg.demo {
        w.engine.start_comparison().await?;
    }
    go("/")
}

// ---- Sources ----------------------------------------------------------------------------------

struct Row {
    id: String,
    name: String,
    under: &'static str,
    kind: &'static str,
    copies: String,
    interval: String,
    chip: Chip,
    detail: String,
    selected: bool,
}

#[derive(Default)]
struct Edit {
    id: String,
    title: String,
    name: String,
    kind: String,
    role_note: &'static str,
    secret_ref: String,
    secret_hint: String,
    interval: String,
    category: String,
    copy_level: String,
    skip_declined: bool,
    write_back: bool,
    can_write: bool,
    customer: bool,
    oauth: bool,
    paused: bool,
    chip: Chip,
    error: String,
    detail: String,
    hub: bool,
    start_from: String,
    account: String,
    /// The calendar in use, once it can no longer be changed.
    calendar: String,
    /// The account's calendars to choose from.
    choice: Vec<Calendar>,
    chosen: String,
    confirmed: bool,
    list_error: String,
    rules: Vec<TitleRule>,
    include_call: bool,
}

#[derive(Template)]
#[template(path = "sources.html")]
struct Sources {
    p: Chrome,
    list: Vec<Row>,
    edit: Option<Edit>,
    kinds: &'static [(&'static str, &'static str)],
}

/// The first CalDAV calendar is the hub and the first Google calendar the outside-tools one.
fn role_for(kind: &str, have: &[Source]) -> &'static str {
    match kind {
        "caldav" if !have.iter().any(Source::is_hub) => "hub",
        "google" if !have.iter().any(Source::is_outside) => "outside_tools",
        _ => "customer",
    }
}

fn blank(w: &Web, kind: &str, have: &[Source]) -> Edit {
    let role = role_for(kind, have);
    let (secs, note) = match role {
        "hub" => (20, "This becomes the hub: the one calendar everything is kept consistent with."),
        "outside_tools" => (45, "This becomes the outside-tools calendar: holds go out to it and bookings come in from it."),
        _ => (600, "This becomes a customer calendar, copied one way to the hub."),
    };
    Edit {
        title: "Add source".into(),
        kind: kind.into(),
        role_note: note,
        interval: interval_long(secs),
        copy_level: "time_title".into(),
        include_call: true,
        skip_declined: true,
        can_write: matches!(kind, "google" | "m365"),
        customer: role == "customer",
        hub: role == "hub",
        start_from: super::local(now()).format("%Y-%m-%d").to_string(),
        confirmed: true,
        oauth: matches!(kind, "google" | "m365"),
        secret_hint: format!("{}/name", if w.engine.cfg.secrets.namespace.is_empty() { "cal-mirror" } else { &w.engine.cfg.secrets.namespace }),
        ..Default::default()
    }
}

async fn edit_of(db: &Db, s: &Source, set: &Settings) -> anyhow::Result<Edit> {
    let st = db.state(&s.id).await?;
    let c = chip(s, &st, set.paused);
    let words = if s.paused == 1 || set.paused {
        "❙❙ Paused".to_string()
    } else {
        let sym = c.1.split(' ').next().filter(|x| x.chars().count() == 1).map(|x| format!("{x} ")).unwrap_or_default();
        st.last_poll_at.map_or("Not polled yet".into(), |t| format!("{sym}Last poll {}", ago(Some(t))))
    };
    let oauth = matches!(s.kind.as_str(), "google" | "m365");
    Ok(Edit {
        id: s.id.clone(),
        title: s.name.clone(),
        name: s.name.clone(),
        kind: s.kind.clone(),
        role_note: "",
        secret_ref: s.secret_ref.clone(),
        secret_hint: String::new(),
        interval: interval_long(s.poll_interval_s),
        category: s.category.clone(),
        copy_level: s.copy_level.clone(),
        skip_declined: s.skip_declined == 1,
        write_back: s.write_back == 1,
        can_write: oauth,
        customer: s.is_customer(),
        oauth,
        paused: s.paused == 1,
        chip: (c.0, words),
        error: String::new(),
        detail: if s.paused == 1 { String::new() } else { st.status_detail },
        hub: s.is_hub(),
        start_from: s.start_from.clone(),
        account: s.account.clone(),
        calendar: s.calendar_name.clone(),
        choice: vec![],
        chosen: if s.calendar_ref.is_empty() { MAIN.into() } else { s.calendar_ref.clone() },
        confirmed: s.confirmed == 1,
        list_error: String::new(),
        rules: titles::of(s),
        include_call: s.include_call == 1,
    })
}

/// Whether anything was read from or written to the source's calendar.
async fn used(db: &Db, id: &str) -> anyhow::Result<bool> {
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM links WHERE source_id = $1").bind(id).fetch_one(&db.pool).await?;
    Ok(n > 0)
}

async fn calendars(w: &Web, s: &Source) -> Result<Account, AErr> {
    if w.engine.cfg.demo {
        return Err(AErr::Other("not available in the demo".into()));
    }
    let auth = w.engine.factory.auth(s);
    tokio::time::timeout(Duration::from_secs(10), auth.calendars(None)).await.unwrap_or_else(|_| Err(AErr::Other("the provider did not answer in time".into())))
}

async fn signed_in(w: &Web, s: &Source) -> bool {
    w.engine.factory.secrets.get(&s.secret_ref).await.is_ok_and(|v| v.get("refresh_token").is_some_and(|t| !t.is_empty()))
}

/// Fill in the account and what there is to choose. The provider is asked only when needed.
async fn show_calendars(w: &Web, e: &mut Edit) -> anyhow::Result<()> {
    let db = &w.engine.db;
    let Some(s) = db.source(&e.id).await?.filter(|s| matches!(s.kind.as_str(), "google" | "m365")) else { return Ok(()) };
    let fixed = s.confirmed == 1 && used(db, &s.id).await?;
    if w.engine.cfg.demo || (fixed && !s.account.is_empty()) || !signed_in(w, &s).await {
        return Ok(());
    }
    match calendars(w, &s).await {
        Ok(a) => {
            if s.account != a.address {
                sqlx::query("UPDATE sources SET account = $1 WHERE id = $2").bind(&a.address).bind(&s.id).execute(&db.pool).await?;
            }
            if fixed {
                let name = a.calendars.iter().find(|c| c.id == e.chosen).map(|c| c.name.clone()).unwrap_or_default();
                sqlx::query("UPDATE sources SET calendar_name = $1 WHERE id = $2").bind(&name).bind(&s.id).execute(&db.pool).await?;
                e.calendar = name;
            } else {
                e.choice = a.calendars;
            }
            e.account = a.address;
        }
        Err(x) => e.list_error = x.to_string(),
    }
    Ok(())
}

async fn sources_page(w: &Web, s: &Session, q: &Fields, over: Option<Edit>) -> Page {
    let db = &w.engine.db;
    let set = Settings::load(db).await?;
    let all = db.sources().await?;
    let new = q.contains_key("new");
    let sel = over.as_ref().map(|e| e.id.clone()).or_else(|| q.get("sel").cloned()).unwrap_or_default();
    let mut list = vec![];
    for x in &all {
        let st = db.state(&x.id).await?;
        let copies = match x.role.as_str() {
            "hub" => "Everything, both ways".to_string(),
            "outside_tools" => "Holds out, bookings in".into(),
            _ => format!("In: {}{}", level(x), if x.write_back == 1 { ", holds out" } else { "" }),
        };
        let selected = x.id == sel;
        let under = match x.role.as_str() {
            "hub" => "Hub",
            "outside_tools" => "Outside tools",
            _ if selected => "Selected",
            _ => "",
        };
        list.push(Row {
            id: x.id.clone(),
            name: x.name.clone(),
            under,
            kind: kind_name(&x.kind),
            copies,
            interval: interval(x.poll_interval_s),
            chip: chip(x, &st, set.paused),
            detail: st.status_detail,
            selected,
        });
    }
    let mut edit = match over {
        Some(e) => Some(e),
        None if new => match q.get("type").filter(|t| KINDS.iter().any(|k| k.0 == t.as_str())) {
            Some(k) => Some(blank(w, k, &all)),
            None => Some(Edit { title: "Add source".into(), ..Default::default() }),
        },
        None => match all.iter().find(|x| x.id == sel) {
            Some(x) => Some(edit_of(db, x, &set).await?),
            None => None,
        },
    };
    if let Some(e) = edit.as_mut().filter(|e| !e.id.is_empty()) {
        show_calendars(w, e).await?;
    }
    let mut p = chrome(w, "sources", s, q);
    if edit.as_ref().is_some_and(|e| !e.error.is_empty()) {
        p.flash = "";
    }
    render(Sources { p, list, edit, kinds: &KINDS })
}

async fn sources(State(w): App, Extension(s): Extension<Session>, Query(q): Query<Fields>) -> Page {
    sources_page(&w, &s, &q, None).await
}

/// The title rules in a form, in order and exactly as typed.
fn form_rules(f: &Fields) -> Vec<TitleRule> {
    let g = |n: usize, k: &str| f.get(&format!("rule_{n}_{k}")).cloned();
    (0..)
        .map_while(|n| Some(TitleRule { pattern: g(n, "pattern")?, action: g(n, "action").unwrap_or_default(), value: g(n, "value").unwrap_or_default() }))
        .collect()
}

/// Read the form into `src`; the error says what to correct.
fn read_form(f: &Fields, src: &mut Source) -> Result<(), String> {
    let g = |k: &str| f.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
    src.name = g("name").chars().take(80).collect();
    src.secret_ref = g("secret_ref");
    src.poll_interval_s = parse_interval(&g("interval")).ok_or("Write the interval as, for example, 45 seconds or 10 minutes")?;
    if !src.is_hub() && f.contains_key("start_from") {
        src.start_from = g("start_from");
        if !src.start_from.is_empty() && src.first_day().is_none_or(|d| d.format("%Y-%m-%d").to_string() != src.start_from) {
            return Err("Write the first day as, for example, 2026-12-24, or leave it empty".into());
        }
    }
    if src.is_customer() {
        src.category = g("category").chars().take(80).collect();
        src.copy_level = Some(g("copy_level")).filter(|c| ["full", "time_title", "time_only"].contains(&c.as_str())).ok_or("Choose what to copy to the hub")?;
        src.skip_declined = f.contains_key("skip_declined") as i64;
        src.include_call = f.contains_key("include_call") as i64;
        src.write_back = (f.contains_key("write_back") && matches!(src.kind.as_str(), "google" | "m365")) as i64;
        if src.category.is_empty() {
            return Err("The category is empty".into());
        }
        if f.contains_key("rules") {
            src.title_rules = titles::check(&form_rules(f))?;
        }
    }
    if src.name.is_empty() {
        return Err("The name is empty".into());
    }
    if src.poll_interval_s < 10 {
        return Err("The shortest interval is 10 seconds".into());
    }
    if src.poll_interval_s > 86_400 {
        return Err("The longest interval is 24 hours".into());
    }
    match src.secret_ref.split_once('/') {
        Some((a, b)) if !a.is_empty() && !b.is_empty() && !b.contains('/') => Ok(()),
        _ => Err("Write the secret as namespace/name".into()),
    }
}

fn refill(mut e: Edit, src: &Source, f: &Fields, error: &str) -> Edit {
    e.name = src.name.clone();
    e.secret_ref = src.secret_ref.clone();
    e.interval = f.get("interval").cloned().unwrap_or_default();
    e.category = src.category.clone();
    e.copy_level = src.copy_level.clone();
    e.skip_declined = src.skip_declined == 1;
    e.include_call = src.include_call == 1;
    e.write_back = src.write_back == 1;
    e.start_from = src.start_from.clone();
    if let Some(c) = f.get("calendar") {
        e.chosen = c.clone();
    }
    if f.contains_key("rules") {
        e.rules = form_rules(f);
    }
    e.error = error.into();
    e
}

/// Check the calendar chosen in the form, or the one in use before holds are first written to it.
async fn choose(w: &Web, f: &Fields, old: &Source, src: &mut Source) -> anyhow::Result<Result<(), String>> {
    let db = &w.engine.db;
    let picked = f.get("calendar").filter(|c| !c.is_empty()).cloned();
    let first_writes = src.writes_holds() && !old.writes_holds();
    if src.secret_ref != old.secret_ref {
        w.engine.factory.tokens.tokens.lock().await.remove(&src.id);
        if !old.account.is_empty() && used(db, &old.id).await? {
            if let Ok(a) = calendars(w, src).await {
                if a.address != old.account {
                    return Ok(Err(format!("That secret belongs to {}, but this source to {}", a.address, old.account)));
                }
            }
        }
    }
    if !matches!(src.kind.as_str(), "google" | "m365") || (picked.is_none() && !first_writes) {
        return Ok(Ok(()));
    }
    let known = match calendars(w, src).await {
        Ok(a) => a,
        Err(_) if picked.is_none() => return Ok(Ok(())),
        Err(e) => return Ok(Err(format!("The calendar could not be checked: {e}"))),
    };
    let id = picked.clone().unwrap_or(if src.calendar_ref.is_empty() { MAIN.into() } else { src.calendar_ref.clone() });
    let Some(c) = known.calendars.iter().find(|c| c.id == id) else { return Ok(Err("Choose one of the account's calendars".into())) };
    if src.writes_holds() && !c.write {
        return Ok(Err(format!("This account may only read “{}”, so busy times cannot be written to it", c.name)));
    }
    if picked.is_none() {
        return Ok(Ok(()));
    }
    let to = if c.main { String::new() } else { c.id.clone() };
    if old.confirmed == 1 && to != old.calendar_ref && used(db, &old.id).await? {
        return Ok(Err("This source is in use. To read another calendar, add another source".into()));
    }
    for o in db.sources().await?.iter().filter(|o| o.id != src.id && o.kind == src.kind && o.confirmed == 1 && o.calendar_ref == to) {
        // Sources from before accounts were recorded: the same secret is the same account.
        if o.account == known.address || (o.account.is_empty() && o.secret_ref == src.secret_ref) {
            return Ok(Err(format!("“{}” reads this calendar already", o.name)));
        }
    }
    src.calendar_ref = to;
    src.calendar_name = c.name.clone();
    src.account = known.address;
    src.confirmed = 1;
    Ok(Ok(()))
}

async fn write_source(db: &Db, s: &Source) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO sources (id, name, type, role, secret_ref, calendar_ref, poll_interval_s, copy_level, category, skip_declined, write_back, paused, created_at, start_from, account, calendar_name, confirmed, title_rules, include_call) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19) ON CONFLICT (id) DO UPDATE SET name = excluded.name, secret_ref = excluded.secret_ref, poll_interval_s = excluded.poll_interval_s, copy_level = excluded.copy_level, category = excluded.category, skip_declined = excluded.skip_declined, write_back = excluded.write_back, calendar_ref = excluded.calendar_ref, start_from = excluded.start_from, account = excluded.account, calendar_name = excluded.calendar_name, confirmed = excluded.confirmed, title_rules = excluded.title_rules, include_call = excluded.include_call")
        .bind(&s.id).bind(&s.name).bind(&s.kind).bind(&s.role).bind(&s.secret_ref).bind(&s.calendar_ref).bind(s.poll_interval_s).bind(&s.copy_level).bind(&s.category).bind(s.skip_declined).bind(s.write_back).bind(s.paused).bind(s.created_at).bind(&s.start_from).bind(&s.account).bind(&s.calendar_name).bind(s.confirmed).bind(&s.title_rules).bind(s.include_call)
        .execute(&db.pool).await?;
    Ok(())
}

async fn create(State(w): App, Extension(s): Extension<Session>, Form(f): Form<Fields>) -> Page {
    let db = &w.engine.db;
    let all = db.sources().await?;
    let kind = f.get("type").filter(|t| KINDS.iter().any(|k| k.0 == t.as_str())).cloned().unwrap_or_default();
    if kind.is_empty() {
        return go("/sources?new=1");
    }
    let mut src = Source {
        id: db::new_id(),
        name: String::new(),
        kind: kind.clone(),
        role: role_for(&kind, &all).into(),
        secret_ref: String::new(),
        calendar_ref: String::new(),
        poll_interval_s: 0,
        copy_level: "full".into(),
        category: String::new(),
        skip_declined: 1,
        write_back: 0,
        paused: 0,
        removing: 0,
        created_at: now(),
        start_from: String::new(),
        account: String::new(),
        calendar_name: String::new(),
        confirmed: !matches!(kind.as_str(), "google" | "m365") as i64,
        title_rules: "[]".into(),
        include_call: 0,
    };
    if let Err(m) = read_form(&f, &mut src) {
        return sources_page(&w, &s, &f, Some(refill(blank(&w, &kind, &all), &src, &f, &m))).await;
    }
    write_source(db, &src).await?;
    db.log("Source added", "", &format!("{}, {}", src.name, kind_name(&src.kind)), "info", &src.id).await?;
    // Existing hub events need holds on a new writable calendar.
    db.mark_all_dirty().await?;
    let next = match src.confirmed {
        1 => "added",
        _ if signed_in(&w, &src).await => "added-choose",
        _ => "added-signin",
    };
    go(&format!("/sources?sel={}&m={next}", src.id))
}

async fn save(State(w): App, Extension(s): Extension<Session>, Path(id): Path<String>, Form(f): Form<Fields>) -> Page {
    let db = &w.engine.db;
    let Some(old) = db.source(&id).await? else { return go("/sources") };
    let mut src = old.clone();
    if let Err(m) = read_form(&f, &mut src) {
        let e = edit_of(db, &old, &Settings::load(db).await?).await?;
        return sources_page(&w, &s, &f, Some(refill(e, &src, &f, &m))).await;
    }
    if let Err(m) = choose(&w, &f, &old, &mut src).await? {
        let e = edit_of(db, &old, &Settings::load(db).await?).await?;
        return sources_page(&w, &s, &f, Some(refill(e, &src, &f, &m))).await;
    }
    // A poll that ends now must see either the old settings or a cleared marker.
    let guard = w.engine.lock.lock().await;
    write_source(db, &src).await?;
    w.engine.forget_adapter(&src);
    if old.calendar_ref != src.calendar_ref || old.confirmed != src.confirmed {
        // Another calendar: its first reading is still to come.
        sqlx::query("DELETE FROM source_state WHERE source_id = $1").bind(&id).execute(&db.pool).await?;
    }
    if old.copy_level != src.copy_level
        || old.skip_declined != src.skip_declined
        || old.secret_ref != src.secret_ref
        || old.start_from != src.start_from
        || old.title_rules != src.title_rules
        || old.include_call != src.include_call
        || old.category != src.category
        || (old.name != src.name && src.copy_level == "time_only")
    {
        // What is stored was read under the old choice, so read everything again.
        sqlx::query("UPDATE source_state SET sync_marker = NULL WHERE source_id = $1").bind(&id).execute(&db.pool).await?;
        w.engine.factory.tokens.tokens.lock().await.remove(&id);
    }
    // Also when nothing changed here: the secret may have, and a failing source waits long between polls.
    w.engine.poll_soon(&id);
    if old.category != src.category {
        // Where the owner or a rule set another category, that one stays.
        for q in [
            "UPDATE events SET category = $1, dirty = 1, retry_at = 0 WHERE owner_source_id = $2 AND category = $3 AND given = $3",
            "UPDATE events SET given = $1 WHERE owner_source_id = $2 AND given = $3",
        ] {
            sqlx::query(q).bind(&src.category).bind(&id).bind(&old.category).execute(&db.pool).await?;
        }
    }
    drop(guard);
    if old.write_back != src.write_back || old.start_from != src.start_from || old.confirmed != src.confirmed {
        db.mark_all_dirty().await?;
    }
    db.log("Source changed", "", &src.name, "info", &id).await?;
    go(&format!("/sources?sel={id}&m=saved"))
}

#[derive(Template)]
#[template(path = "title_rules.html")]
struct RuleEditor {
    rules: Vec<TitleRule>,
}

/// Add, move or delete a rule in the form. Nothing is stored before Save.
async fn edit_rules(Form(f): Form<Fields>) -> Page {
    let mut rules = form_rules(&f);
    let n = f.get("n").and_then(|n| n.parse::<usize>().ok()).unwrap_or(usize::MAX);
    match f.get("do").map_or("", |d| d) {
        "add" => rules.push(TitleRule { action: ACTIONS[0].id.into(), ..Default::default() }),
        "up" if n > 0 && n < rules.len() => rules.swap(n, n - 1),
        "down" if n < rules.len().saturating_sub(1) => rules.swap(n, n + 1),
        "delete" if n < rules.len() => {
            rules.remove(n);
        }
        _ => {}
    }
    render(RuleEditor { rules })
}

struct MatchRow {
    pattern: String,
    error: String,
    words: String,
    items: Vec<(String, String)>,
    more: usize,
}

#[derive(Template)]
#[template(path = "title_matches.html")]
struct Matches {
    error: String,
    rows: Vec<MatchRow>,
}

/// What the rules in the form match, saved or not.
async fn matches(State(w): App, Path(id): Path<String>, Form(f): Form<Fields>) -> Page {
    let Some(src) = w.engine.db.source(&id).await?.filter(Source::is_customer) else { return go("/sources") };
    let bad = |e: &str| render(Matches { error: e.into(), rows: vec![] });
    if src.confirmed == 0 {
        return bad("no calendar is chosen yet");
    }
    if w.engine.cfg.demo {
        return bad("not available in the demo");
    }
    let rules = form_rules(&f);
    let found = match tokio::time::timeout(Duration::from_secs(30), w.engine.title_matches(&src, &rules)).await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return bad(&e.to_string()),
        Err(_) => return bad("the provider did not answer in time"),
    };
    const SHOWN: usize = 10;
    let rows = rules.into_iter().zip(found).map(|(r, f)| MatchRow {
        pattern: r.pattern,
        error: f.error,
        words: match f.count {
            0 => "No upcoming event matches".into(),
            1 => "1 upcoming event matches".into(),
            n => format!("{n} upcoming events match"),
        },
        more: f.items.len().saturating_sub(SHOWN),
        items: f
            .items
            .into_iter()
            .take(SHOWN)
            .map(|h| {
                // All-day dates are stored as midnight UTC.
                let day = |d: chrono::NaiveDateTime, form: &str| d.format(form).to_string();
                let when = match chrono::DateTime::from_timestamp(h.start, 0).filter(|_| h.all_day) {
                    Some(d) => day(d.naive_utc(), "%a %-d %b %Y"),
                    None => day(super::local(h.start).naive_local(), "%a %-d %b %Y %H:%M"),
                };
                (when, if h.series { format!("{} (repeats)", h.title) } else { h.title })
            })
            .collect(),
    });
    render(Matches { error: String::new(), rows: rows.collect() })
}

async fn test(State(w): App, Path(id): Path<String>) -> Page {
    let Some(s) = w.engine.db.source(&id).await? else { return go("/sources") };
    w.engine.forget_adapter(&s);
    let r = match w.engine.adapter(&s).await {
        Ok(a) => a.test().await,
        Err(e) => Err(e),
    };
    let (class, text) = match r {
        Ok(n) => {
            w.engine.poll_soon(&id);
            ("ok", format!("● Connected to “{n}”"))
        }
        Err(e) => ("err", format!("✕ {e}")),
    };
    #[derive(Template)]
    #[template(source = r#"<div class="msg {{ class }}" role="status">{{ text }}</div>"#, ext = "html")]
    struct T {
        class: &'static str,
        text: String,
    }
    render(T { class, text })
}

async fn pause(State(w): App, Path(id): Path<String>) -> Page {
    let db = &w.engine.db;
    let Some(s) = db.source(&id).await? else { return go("/sources") };
    sqlx::query("UPDATE sources SET paused = $1 WHERE id = $2").bind(1 - s.paused).bind(&id).execute(&db.pool).await?;
    if s.paused == 1 {
        db.mark_all_dirty().await?;
        w.engine.poll_soon(&id);
    }
    db.log(if s.paused == 1 { "Source resumed" } else { "Source paused" }, "", &s.name, "info", &id).await?;
    go(&format!("/sources?sel={id}"))
}

async fn remove(State(w): App, Path(id): Path<String>) -> Page {
    let db = &w.engine.db;
    if db.source(&id).await?.is_some_and(|s| s.is_customer()) {
        sqlx::query("UPDATE sources SET removing = 1 WHERE id = $1").bind(&id).execute(&db.pool).await?;
        db.mark_all_dirty().await?;
    }
    go("/sources?m=removing")
}

async fn sign_in(State(w): App, Path(id): Path<String>) -> Page {
    let e = &w.engine;
    let Some(s) = e.db.source(&id).await?.filter(|s| matches!(s.kind.as_str(), "google" | "m365")) else { return go("/sources") };
    if e.cfg.public_url.is_empty() {
        return note("public_url is not set in the bootstrap file, so the provider would not know where to return to");
    }
    e.factory.secrets.forget(&s.secret_ref);
    let v = match e.factory.secrets.get(&s.secret_ref).await {
        Ok(v) => v,
        Err(x) => return note(&x.to_string()),
    };
    let (state, verifier) = (super::auth::random(), super::auth::random());
    // Sources that share a secret share this sign-in, so it must allow what any of them needs.
    let write = e.db.sources().await?.iter().any(|x| x.secret_ref == s.secret_ref && x.writes_holds());
    let url = oauth::authorize_url(
        s.kind == "google",
        &e.cfg.endpoints,
        &v,
        &format!("{}/oauth/callback", e.cfg.public_url),
        &state,
        &super::auth::sha(&verifier),
        write,
    );
    let url = match url {
        Ok(u) => u,
        Err(x) => return note(&x.to_string()),
    };
    let mut m = w.signins.lock().unwrap();
    m.retain(|_, v| v.2.elapsed().as_secs() < 600);
    m.insert(state, (id, verifier, Instant::now()));
    drop(m);
    go(&url)
}

/// A plain page that says why a sign-in did not work.
fn note(text: &str) -> Page {
    #[derive(Template)]
    #[template(
        source = r#"<!doctype html><html lang="en"><meta charset="utf-8"><title>Sign-in · cal-mirror</title><link rel="stylesheet" href="/static/app.css"><div class="door"><div class="card pad"><h2>Sign-in did not work</h2><div class="msg err">✕ {{ text }}</div><a class="btn" href="/sources">Back to sources</a></div></div></html>"#,
        ext = "html"
    )]
    struct T<'a> {
        text: &'a str,
    }
    render(T { text })
}

async fn callback(State(w): App, Query(q): Query<Fields>) -> Page {
    let e = &w.engine;
    let started = w.signins.lock().unwrap().remove(q.get("state").map_or("", |s| s)).filter(|v| v.2.elapsed().as_secs() < 600);
    let Some((id, verifier, _)) = started else { return note("This sign-in was not started here, or took longer than 10 minutes") };
    let Some(s) = e.db.source(&id).await? else { return go("/sources") };
    let Some(code) = q.get("code") else { return note("The provider did not grant access") };
    let auth = e.factory.auth(&s);
    let granted = match auth.exchange(code, &format!("{}/oauth/callback", e.cfg.public_url), &verifier).await {
        Ok(g) => g,
        Err(x) => return note(&x.to_string()),
    };
    let account = match auth.calendars(Some(&granted)).await {
        Ok(a) => a.address,
        Err(x) => return note(&format!("Signed in, but the account's calendars could not be read: {x}")),
    };
    // A source must not move to another account's calendar with everything it has copied.
    let sharing: Vec<Source> = e.db.sources().await?.into_iter().filter(|x| x.secret_ref == s.secret_ref && x.kind == s.kind).collect();
    for x in &sharing {
        let mut was = x.account.clone();
        if was.is_empty() && x.confirmed == 1 {
            was = calendars(&w, x).await.map(|a| a.address).unwrap_or_default();
        }
        if !was.is_empty() && was != account && used(&e.db, &x.id).await? {
            return note(&format!("You signed in as {account}, but “{}” belongs to {was}. Nothing was changed", x.name));
        }
    }
    if let Err(x) = auth.keep(&granted).await {
        return note(&x.to_string());
    }
    let mut choose = false;
    for x in &sharing {
        let other = x.confirmed == 0 || (!x.account.is_empty() && x.account != account);
        if other {
            sqlx::query("UPDATE sources SET confirmed = 0, calendar_ref = '', calendar_name = '' WHERE id = $1").bind(&x.id).execute(&e.db.pool).await?;
            choose |= x.id == id;
        }
        sqlx::query("UPDATE sources SET account = $1 WHERE id = $2").bind(&account).bind(&x.id).execute(&e.db.pool).await?;
        e.factory.tokens.tokens.lock().await.remove(&x.id);
        e.forget_adapter(x);
    }
    e.db.log("Signed in to source", "", &s.name, "info", &id).await?;
    e.poll_soon(&id);
    go(&format!("/sources?sel={id}&m={}", if choose { "signed-in-choose" } else { "signed-in" }))
}

// ---- Invitations ------------------------------------------------------------------------------

struct Waiting {
    filed: String,
    event: String,
    when: String,
    address: String,
    category: String,
    agent: String,
}
struct Proposed {
    id: String,
    title: String,
    when: String,
    quote: String,
    identity: String,
    agent: String,
}
struct Sent {
    sent: String,
    event: String,
    answer: String,
    from: String,
    app: String,
    chip: Chip,
    error: String,
}

#[derive(Template)]
#[template(path = "invitations.html")]
struct Invitations {
    p: Chrome,
    awaiting: Vec<Waiting>,
    proposals: Vec<Proposed>,
    replies: Vec<Sent>,
}

async fn invitations(State(w): App, Extension(s): Extension<Session>, Query(q): Query<Fields>) -> Page {
    let db = &w.engine.db;
    type R = (i64, String, String, String, String, i64, Option<String>, String);
    let rows: Vec<R> = sqlx::query_as("SELECT i.filed_at, e.summary, e.ics, i.invited_identity, e.category, e.is_series, t.agent_name, i.filed_by_token_id FROM invitations i JOIN events e ON e.id = i.event_id LEFT JOIN tokens t ON t.id = i.filed_by_token_id WHERE i.state = 'awaiting' AND e.deleted = 0 ORDER BY i.filed_at DESC, i.id DESC").fetch_all(&db.pool).await?;
    let awaiting = rows
        .into_iter()
        .map(|r| Waiting {
            filed: day_label(r.0),
            event: if r.5 == 1 { format!("{} (series)", r.1) } else { r.1 },
            when: when_words(&Cal::parse(&r.2).unwrap_or_default()),
            address: r.3,
            category: r.4,
            agent: if r.7 == crate::answers::FILED_BY { "Google".into() } else { r.6.unwrap_or_default() },
        })
        .collect();
    let rows: Vec<(String, String, i64, String, String, Option<String>)> = sqlx::query_as("SELECT p.id, p.title, p.starts_at, p.quote, p.identity, t.agent_name FROM proposals p LEFT JOIN tokens t ON t.id = p.proposed_by_token_id WHERE p.state = 'open' ORDER BY p.created_at DESC, p.id DESC").fetch_all(&db.pool).await?;
    let proposals = rows
        .into_iter()
        .map(|r| Proposed {
            id: r.0,
            title: r.1,
            when: super::local(r.2).format("%a %-d %b, %H:%M").to_string(),
            quote: r.3,
            identity: r.4,
            agent: r.5.unwrap_or_default(),
        })
        .collect();
    let rows: Vec<(i64, Option<i64>, String, String, String, String, String, String)> = sqlx::query_as("SELECT created_at, sent_at, event_summary, answer, from_identity, answered_on, delivery, last_error FROM replies WHERE created_at > $1 ORDER BY created_at DESC, id DESC").bind(now() - 7 * 86_400).fetch_all(&db.pool).await?;
    let replies = rows
        .into_iter()
        .map(|r| {
            let chip: Chip = match r.6.as_str() {
                "sent" => ("ok", "● Sent".into()),
                "failed_retrying" => ("err", "✕ Failed, retrying".into()),
                "failed" => ("err", "✕ Failed".into()),
                _ => ("idle", "Waiting to send".into()),
            };
            Sent { sent: day_label(r.1.unwrap_or(r.0)), event: r.2, answer: r.3, from: r.4, app: r.5, chip, error: r.7 }
        })
        .collect();
    render(Invitations { p: chrome(&w, "invitations", &s, &q), awaiting, proposals, replies })
}

// ---- Rules and access -------------------------------------------------------------------------

struct RuleRow {
    id: String,
    n: usize,
    when: &'static str,
    pattern: String,
    mono: bool,
    category: String,
}
struct TokenRow {
    id: String,
    agent: String,
    suffix: String,
    may: String,
    last: String,
}

#[derive(Template)]
#[template(path = "rules.html")]
struct Rules {
    p: Chrome,
    rules: Vec<RuleRow>,
    tokens: Vec<TokenRow>,
    s: Settings,
}

pub fn when_name(kind: &str) -> &'static str {
    match kind {
        "created_by" => "Created by",
        "organizer_domain" => "Organizer domain",
        "invited_address" => "Invited address",
        _ => "Anything else",
    }
}

async fn rules(State(w): App, Extension(s): Extension<Session>, Query(q): Query<Fields>) -> Page {
    let db = &w.engine.db;
    let rules = db
        .rules()
        .await?
        .into_iter()
        .enumerate()
        .map(|(i, r)| RuleRow {
            id: r.id,
            n: i + 1,
            when: when_name(&r.kind),
            mono: matches!(r.kind.as_str(), "organizer_domain" | "invited_address"),
            pattern: r.pattern,
            category: r.category,
        })
        .collect();
    let tokens = db
        .tokens()
        .await?
        .into_iter()
        .map(|t| {
            let may: Vec<&str> = super::api::SCOPES.iter().filter(|x| t.scopes.split(' ').any(|y| y == x.0)).map(|x| x.1).collect();
            let may = may
                .iter()
                .enumerate()
                .map(|(i, m)| if i == 0 { m.to_string() } else { format!("{}{}", m[..1].to_lowercase(), &m[1..]) })
                .collect::<Vec<_>>()
                .join(", ");
            TokenRow { id: t.id, agent: t.agent_name, suffix: t.token_suffix, may, last: ago(t.last_used_at) }
        })
        .collect();
    render(Rules { p: chrome(&w, "rules", &s, &q), rules, tokens, s: Settings::load(db).await? })
}

fn number(s: &str, unit: &str) -> Option<i64> {
    let s = s.trim().to_lowercase();
    let n = s.trim_end_matches(&format!("{unit}s")).trim_end_matches(unit).trim();
    n.parse().ok()
}

async fn settings(State(w): App, Form(f): Form<Fields>) -> Page {
    let db = &w.engine.db;
    let old = Settings::load(db).await?;
    let g = |k: &str| f.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
    let on = |k: &str| f.contains_key(k);
    let bad = |c: &str| go(&format!("/rules?m={c}"));
    let new = Settings {
        hold_title: g("hold_title").chars().take(80).collect(),
        mirror_months: g("mirror_months").parse().ok().filter(|m| [0, 3, 6].contains(m)).unwrap_or(0),
        unanswered_block: on("unanswered_block"),
        all_day_block: on("all_day_block"),
        put_back_holds: on("put_back_holds"),
        revert_bookings: on("revert_bookings"),
        smtp: g("smtp"),
        reply_from_invited: on("reply_from_invited"),
        organise: on("organise"),
        fail_polls: number(&g("fail_polls"), "poll").unwrap_or(0),
        quiet_days: number(&g("quiet_days"), "day").unwrap_or(0),
        notify: g("notify"),
        nightly: g("nightly"),
        paused: old.paused,
    };
    if new.hold_title.is_empty() {
        return bad("e-title");
    }
    if !new.smtp.is_empty() && crate::mail::split_host(&new.smtp).is_none() {
        return bad("e-smtp");
    }
    if !(1..=1000).contains(&new.fail_polls) {
        return bad("e-polls");
    }
    if !(1..=365).contains(&new.quiet_days) {
        return bad("e-days");
    }
    if !new.notify.is_empty() && new.notify.parse::<lettre::Address>().is_err() {
        return bad("e-notify");
    }
    if new.nightly.len() != 5 || chrono::NaiveTime::parse_from_str(&new.nightly, "%H:%M").is_err() {
        return bad("e-time");
    }
    new.save(db).await?;
    if new.nightly != old.nightly {
        // A time still to come today should run today.
        sqlx::query("DELETE FROM settings WHERE key = 'last_nightly'").execute(&db.pool).await?;
    }
    if (&new.hold_title, new.mirror_months, new.unanswered_block, new.all_day_block, new.put_back_holds, new.revert_bookings)
        != (&old.hold_title, old.mirror_months, old.unanswered_block, old.all_day_block, old.put_back_holds, old.revert_bookings)
    {
        // The retry job rewrites or prunes holds in the background.
        db.mark_all_dirty().await?;
    }
    db.log("Settings changed", "", "From the console", "info", "").await?;
    go("/rules?m=saved")
}
