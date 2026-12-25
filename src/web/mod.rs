//! HTTP: the admin console, the agent API, metrics and probes.
pub mod api;
pub mod auth;
pub mod console;
pub mod dialogs;

use crate::db::now;
use crate::engine::Engine;
use crate::ics::{Cal, When};
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use chrono::{DateTime, Datelike, Utc};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub struct Web {
    pub engine: Arc<Engine>,
    /// Recent calls per agent token, for the rate limit.
    pub calls: Mutex<HashMap<String, VecDeque<Instant>>>,
    /// Provider sign-ins under way: state to (source, verifier, started).
    pub signins: Mutex<HashMap<String, (String, String, Instant)>>,
}
pub type App = State<Arc<Web>>;

/// Any failure a handler cannot do something useful about.
pub struct Oops(anyhow::Error);
impl<E: Into<anyhow::Error>> From<E> for Oops {
    fn from(e: E) -> Self {
        Oops(e.into())
    }
}
impl IntoResponse for Oops {
    fn into_response(self) -> Response {
        tracing::error!(error = format!("{:#}", self.0), "request failed");
        (StatusCode::INTERNAL_SERVER_ERROR, Html("<p>Something went wrong. The log has the details.</p>")).into_response()
    }
}
pub type Page = Result<Response, Oops>;

pub fn render(t: impl askama::Template) -> Page {
    Ok(Html(t.render()?).into_response())
}

pub fn router(engine: Arc<Engine>) -> Router {
    let web = Arc::new(Web { engine, calls: Default::default(), signins: Default::default() });
    let console = console::routes().merge(dialogs::routes()).layer(middleware::from_fn_with_state(web.clone(), auth::require));
    Router::new()
        .merge(console)
        .merge(auth::routes())
        .nest("/api/v1", api::routes())
        .route("/static/{*path}", get(asset))
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(ready))
        .route("/metrics", get(metrics))
        .fallback(|| async { (StatusCode::NOT_FOUND, Html("<p>There is no such page. <a href=\"/\">Go to the overview</a></p>")) })
        .layer(middleware::from_fn(harden))
        .with_state(web)
}

async fn harden(req: Request, next: Next) -> Response {
    let asset = req.uri().path().starts_with("/static/");
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    let mut set = |k: header::HeaderName, v: &'static str| {
        h.insert(k, HeaderValue::from_static(v));
    };
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(header::REFERRER_POLICY, "same-origin");
    set(header::X_FRAME_OPTIONS, "DENY");
    set(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
    );
    set(header::CACHE_CONTROL, if asset { "public, max-age=3600" } else { "no-store" });
    r
}

async fn asset(axum::extract::Path(p): axum::extract::Path<String>) -> Response {
    let (kind, body): (&str, &'static [u8]) = match p.as_str() {
        "app.css" => ("text/css; charset=utf-8", include_bytes!("../../static/app.css")),
        "app.js" => ("text/javascript; charset=utf-8", include_bytes!("../../static/app.js")),
        "htmx.min.js" => ("text/javascript; charset=utf-8", include_bytes!("../../static/htmx.min.js")),
        "LICENSES.txt" => ("text/plain; charset=utf-8", include_bytes!("../../static/LICENSES.txt")),
        "fonts/inter.woff2" => ("font/woff2", include_bytes!("../../static/fonts/inter.woff2")),
        "fonts/jetbrains-mono-400.woff2" => ("font/woff2", include_bytes!("../../static/fonts/jetbrains-mono-400.woff2")),
        "fonts/jetbrains-mono-500.woff2" => ("font/woff2", include_bytes!("../../static/fonts/jetbrains-mono-500.woff2")),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, kind)], body).into_response()
}

async fn ready(State(w): App) -> Response {
    match w.engine.db.count("SELECT COUNT(*) FROM settings", &[]).await {
        Ok(_) => "ready".into_response(),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "the database cannot be reached").into_response(),
    }
}

async fn metrics(State(w): App) -> Response {
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], w.engine.metrics.text()).into_response()
}

// ---- Words for times --------------------------------------------------------------------------

pub fn local(t: i64) -> DateTime<chrono_tz::Tz> {
    DateTime::<Utc>::from_timestamp(t, 0).unwrap_or_default().with_timezone(&crate::tz::default_tz())
}

/// "8 s ago"
pub fn ago(t: Option<i64>) -> String {
    let Some(t) = t else { return "Never".into() };
    let s = (now() - t).max(0);
    match s {
        0..=59 => format!("{s} s ago"),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86_400),
    }
}

/// "20 s", "10 min"
pub fn interval(s: i64) -> String {
    if s >= 3600 && s % 3600 == 0 {
        format!("{} h", s / 3600)
    } else if s >= 60 && s % 60 == 0 {
        format!("{} min", s / 60)
    } else {
        format!("{s} s")
    }
}

/// "45 seconds", "10 minutes"
pub fn interval_long(s: i64) -> String {
    let (n, u) = if s >= 3600 && s % 3600 == 0 {
        (s / 3600, "hour")
    } else if s >= 60 && s % 60 == 0 {
        (s / 60, "minute")
    } else {
        (s, "second")
    };
    format!("{n} {u}{}", if n == 1 { "" } else { "s" })
}

pub fn parse_interval(s: &str) -> Option<i64> {
    let s = s.trim().to_lowercase();
    let cut = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let n: i64 = s[..cut].parse().ok()?;
    let f = match s[cut..].trim() {
        "" | "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hour" | "hours" => 3600,
        _ => return None,
    };
    n.checked_mul(f)
}

/// "Today 10:40", "Yesterday", "Tue 16:02", "12 Dec"
pub fn day_label(t: i64) -> String {
    let (d, n) = (local(t), local(now()));
    match (n.date_naive() - d.date_naive()).num_days() {
        0 => d.format("Today %H:%M").to_string(),
        1 => "Yesterday".into(),
        2..=6 => d.format("%a %H:%M").to_string(),
        _ => d.format("%-d %b").to_string(),
    }
}

/// "Tue 5 Jan, 14:00", or "Mondays, 09:30" for a series.
pub fn when_words(cal: &Cal) -> String {
    let Some(m) = cal.main() else { return String::new() };
    let Some(s) = m.start() else { return String::new() };
    let t = local(s.utc().timestamp());
    let time = if s.is_date() { String::new() } else { t.format(", %H:%M").to_string() };
    if let Some(r) = m.get("RRULE") {
        let shown = if s.is_date() { s } else { When::Zoned(t.naive_local(), crate::tz::default_tz()) };
        return format!("{}{time}", crate::ics::rule_words(r, &shown));
    }
    let day = if s.is_date() { s.naive() } else { t.naive_local() };
    let year = if day.year() == local(now()).year() || (day.date() - local(now()).date_naive()).num_days().abs() < 300 { "" } else { " %Y" };
    format!("{}{time}", day.format(&format!("%a %-d %b{year}")))
}

/// Start of today in the configured zone.
pub fn midnight() -> i64 {
    let z = crate::tz::default_tz();
    let d = Utc::now().with_timezone(&z).date_naive().and_hms_opt(0, 0, 0).unwrap();
    crate::tz::to_utc(z, d).timestamp()
}
