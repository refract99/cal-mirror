//! The agent API, `/api/v1`.
use super::{App, Web};
use crate::db::{self, now, Token};
use crate::filing::{Filing, Refusal};
use crate::ics::Cal;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use base64::prelude::{Engine as _, BASE64_STANDARD, BASE64_STANDARD_NO_PAD, BASE64_URL_SAFE};
use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const SCOPES: [(&str, &str); 4] = [
    ("invitations:file", "File invitations"),
    ("proposals:create", "Propose events"),
    ("events:read", "Look up events"),
    ("events:categorize", "Set category"),
];
const PER_MINUTE: usize = 60;

pub struct No(StatusCode, &'static str, String);
impl IntoResponse for No {
    fn into_response(self) -> Response {
        let mut r = (self.0, Json(json!({ "code": self.1, "message": self.2 }))).into_response();
        if self.0 == StatusCode::TOO_MANY_REQUESTS {
            r.headers_mut().insert("retry-after", "60".parse().unwrap());
        }
        r
    }
}
impl<E: Into<anyhow::Error>> From<E> for No {
    fn from(e: E) -> Self {
        tracing::error!(error = format!("{:#}", e.into()), "API call failed");
        No(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Something went wrong; try again later".into())
    }
}
fn no<T>(s: StatusCode, code: &'static str, m: impl Into<String>) -> Result<T, No> {
    Err(No(s, code, m.into()))
}
type Out = Result<Response, No>;

pub fn routes() -> Router<Arc<Web>> {
    Router::new()
        .route("/invitations", post(file))
        .route("/proposals", post(propose))
        .route("/events", get(events))
        .route("/events/{id}/category", patch(categorise))
        .route("/health", get(health))
        .fallback(|| async { No(StatusCode::NOT_FOUND, "not_found", "There is no such call".into()) })
        .method_not_allowed_fallback(|| async { No(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed", "This call uses another method".into()) })
        .layer(DefaultBodyLimit::max(3 << 20))
}

async fn who(w: &Web, h: &HeaderMap, scope: &str) -> Result<Token, No> {
    let r = check(w, h, scope).await;
    let status = match &r {
        Ok(_) => "accepted".to_string(),
        Err(e) => e.0.as_u16().to_string(),
    };
    w.engine.metrics.api_calls.with_label_values(&[status]).inc();
    r
}

async fn check(w: &Web, h: &HeaderMap, scope: &str) -> Result<Token, No> {
    let sent = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(k, _)| k.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim())
        .unwrap_or("");
    let t: Option<Token> = if sent.is_empty() {
        None
    } else {
        sqlx::query_as("SELECT id, agent_name, token_suffix, scopes, created_at, last_used_at FROM tokens WHERE token_hash = $1 AND revoked_at IS NULL")
            .bind(super::auth::sha(sent))
            .fetch_optional(&w.engine.db.pool)
            .await?
    };
    let Some(t) = t else { return no(StatusCode::UNAUTHORIZED, "unauthorized", "The token is missing, wrong or revoked") };
    {
        let mut calls = w.calls.lock().unwrap();
        let q = calls.entry(t.id.clone()).or_default();
        while q.front().is_some_and(|x| x.elapsed() > Duration::from_secs(60)) {
            q.pop_front();
        }
        if q.len() >= PER_MINUTE {
            return no(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "At most 60 calls a minute");
        }
        q.push_back(Instant::now());
    }
    sqlx::query("UPDATE tokens SET last_used_at = $1 WHERE id = $2").bind(now()).bind(&t.id).execute(&w.engine.db.pool).await?;
    if !scope.is_empty() && !t.scopes.split(' ').any(|s| s == scope) {
        w.engine.db.log("API call refused", "", &format!("Agent {} may not use {scope}", t.agent_name), "warning", "").await?;
        return no(StatusCode::FORBIDDEN, "forbidden", format!("This token lacks the scope {scope}"));
    }
    Ok(t)
}

fn body<T: for<'a> Deserialize<'a>>(b: &Bytes) -> Result<T, No> {
    serde_json::from_slice(b).or_else(|e| no(StatusCode::BAD_REQUEST, "bad_request", format!("The body is not valid: {e}")))
}

#[derive(Deserialize)]
struct FileBody {
    ics: String,
    invited_address: String,
    message_id: String,
    #[serde(default)]
    #[allow(dead_code)]
    mailbox: Option<String>,
    #[serde(default)]
    suggested_category: Option<String>,
}

async fn file(State(w): App, h: HeaderMap, b: Bytes) -> Out {
    let t = who(&w, &h, "invitations:file").await?;
    let f: FileBody = body(&b)?;
    if f.message_id.trim().is_empty() {
        return no(StatusCode::BAD_REQUEST, "bad_request", "message_id is empty");
    }
    let packed: String = f.ics.split_whitespace().collect();
    let raw = BASE64_STANDARD
        .decode(&packed)
        .or_else(|_| BASE64_STANDARD_NO_PAD.decode(&packed))
        .or_else(|_| BASE64_URL_SAFE.decode(&packed))
        .or_else(|_| no(StatusCode::BAD_REQUEST, "bad_attachment", "ics is not base64"))?;
    let text = String::from_utf8_lossy(&raw);
    let r = w
        .engine
        .file(Filing {
            ics: &text,
            invited: &f.invited_address,
            message_id: f.message_id.trim(),
            suggested: f.suggested_category.as_deref().unwrap_or(""),
            token: &t,
        })
        .await?;
    match r {
        Ok(v) => Ok(Json(v).into_response()),
        Err(refused) => {
            let e = match refused {
                Refusal::Unreadable(m) => No(StatusCode::BAD_REQUEST, "bad_attachment", m),
                Refusal::UnknownIdentity => {
                    No(StatusCode::UNPROCESSABLE_ENTITY, "unknown_identity", "invited_address is not one of the configured identities".into())
                }
            };
            w.engine.db.log("Filing refused", "", &format!("By agent {} · {}", t.agent_name, e.2), "warning", "").await?;
            Err(e)
        }
    }
}

fn time(s: &str) -> Option<i64> {
    if let Ok(d) = DateTime::parse_from_rfc3339(s.trim()) {
        return Some(d.timestamp());
    }
    let z = crate::tz::default_tz();
    let n = ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"]
        .iter()
        .find_map(|f| chrono::NaiveDateTime::parse_from_str(s.trim(), f).ok())
        .or_else(|| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0))?;
    Some(crate::tz::to_utc(z, n).timestamp())
}

#[derive(Deserialize)]
struct ProposeBody {
    title: String,
    start: String,
    end: String,
    identity: String,
    quote: String,
    source_message_id: String,
}

async fn propose(State(w): App, h: HeaderMap, b: Bytes) -> Out {
    let t = who(&w, &h, "proposals:create").await?;
    let p: ProposeBody = body(&b)?;
    let (Some(a), Some(z)) = (time(&p.start), time(&p.end)) else { return no(StatusCode::BAD_REQUEST, "bad_request", "start and end must be ISO 8601 times") };
    let title: String = p.title.trim().chars().take(200).collect();
    if title.is_empty() || z <= a || p.source_message_id.trim().is_empty() {
        return no(StatusCode::BAD_REQUEST, "bad_request", "A title, a message id and an end after the start are needed");
    }
    let who = p.identity.trim().to_lowercase();
    if !w.engine.identities().contains(&who) {
        return no(StatusCode::UNPROCESSABLE_ENTITY, "unknown_identity", "identity is not one of the configured identities");
    }
    let quote: String = p.quote.trim().chars().take(500).collect();
    let db = &w.engine.db;
    let new = sqlx::query("INSERT INTO proposals (id, title, starts_at, ends_at, quote, source_message_id, identity, proposed_by_token_id, state, created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'open',$9) ON CONFLICT (source_message_id, title, starts_at) DO NOTHING")
        .bind(db::new_id()).bind(&title).bind(a).bind(z).bind(quote).bind(p.source_message_id.trim()).bind(who).bind(&t.id).bind(now()).execute(&db.pool).await?.rows_affected();
    let id: String = sqlx::query_scalar("SELECT id FROM proposals WHERE source_message_id = $1 AND title = $2 AND starts_at = $3")
        .bind(p.source_message_id.trim())
        .bind(&title)
        .bind(a)
        .fetch_one(&db.pool)
        .await?;
    db.log(if new > 0 { "Event proposed" } else { "Proposal repeated" }, &title, &format!("By agent {}", t.agent_name), "info", "").await?;
    Ok((StatusCode::CREATED, Json(json!({ "proposal_id": id }))).into_response())
}

fn show(e: &db::Event, summary: &str, a: i64, z: i64) -> Value {
    let f = |t: i64| {
        let t = DateTime::<Utc>::from_timestamp(t, 0).unwrap_or_default();
        if e.all_day == 1 {
            t.format("%Y-%m-%d").to_string()
        } else {
            t.with_timezone(&crate::tz::default_tz()).to_rfc3339()
        }
    };
    json!({ "id": e.id, "summary": summary, "start": f(a), "end": f(z), "category": e.category, "origin": e.origin, "owner_status": e.owner_status })
}

async fn events(State(w): App, h: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Out {
    let t = who(&w, &h, "events:read").await?;
    let g = |k: &str| q.get(k).map(String::as_str).unwrap_or("");
    let (Some(from), Some(to)) = (time(g("from")), time(g("to"))) else {
        return no(StatusCode::BAD_REQUEST, "bad_request", "from and to must be ISO 8601 times");
    };
    let (text, cat) = (g("q").to_lowercase(), g("category").to_lowercase());
    let rows: Vec<db::Event> =
        sqlx::query_as("SELECT * FROM events WHERE deleted = 0 AND hidden = 0 AND starts_at < $1 AND ends_at > $2 ORDER BY starts_at, id")
            .bind(to)
            .bind(from)
            .fetch_all(&w.engine.db.pool)
            .await?;
    let at = |t| DateTime::<Utc>::from_timestamp(t, 0);
    let mut out: Vec<(i64, Value)> = vec![];
    for e in rows.iter().filter(|e| cat.is_empty() || e.category.to_lowercase() == cat) {
        let cal = Cal::parse(&e.ics).unwrap_or_default().shown().unwrap_or_default();
        for o in cal.occurrences(at(from), at(to), 1000).0 {
            if text.is_empty() || o.summary.to_lowercase().contains(&text) {
                out.push((o.start.timestamp(), show(e, &o.summary, o.start.timestamp(), o.end.timestamp())));
            }
        }
    }
    out.sort_by_key(|o| o.0);
    out.truncate(2000);
    w.engine.db.log("Events looked up", "", &format!("By agent {} · {} found", t.agent_name, out.len()), "info", "").await?;
    Ok(Json(out.into_iter().map(|o| o.1).collect::<Vec<_>>()).into_response())
}

async fn categorise(State(w): App, h: HeaderMap, Path(id): Path<String>, b: Bytes) -> Out {
    let t = who(&w, &h, "events:categorize").await?;
    let v: Value = body(&b)?;
    let cat: String = v["category"].as_str().unwrap_or("").trim().chars().take(80).collect();
    if cat.is_empty() {
        return no(StatusCode::BAD_REQUEST, "bad_request", "category is empty");
    }
    if !w.engine.set_category(&id, &cat).await? {
        return no(StatusCode::NOT_FOUND, "not_found", "There is no such event");
    }
    let Some(e) = w.engine.db.event(&id).await? else { return no(StatusCode::NOT_FOUND, "not_found", "There is no such event") };
    w.engine.db.log("Category set", &e.summary, &format!("{cat}, by agent {}", t.agent_name), "info", "").await?;
    Ok(Json(show(&e, &e.summary, e.starts_at, e.ends_at)).into_response())
}

async fn health(State(w): App, h: HeaderMap) -> Out {
    let t = who(&w, &h, "").await?;
    let db = &w.engine.db;
    let paused = db::Settings::load(db).await?.paused;
    let iso = |t: Option<i64>| t.and_then(|t| DateTime::<Utc>::from_timestamp(t, 0)).map(|d| d.to_rfc3339());
    let mut list = vec![];
    for s in db.sources().await? {
        let st = db.state(&s.id).await?;
        list.push(json!({ "name": s.name, "type": s.kind, "role": s.role, "status": if paused || s.paused == 1 { "paused" } else { &st.status }, "last_poll_at": iso(st.last_poll_at) }));
    }
    let last: Option<i64> = sqlx::query_scalar("SELECT MAX(filed_at) FROM filings").fetch_one(&db.pool).await?;
    db.log("Health checked", "", &format!("By agent {}", t.agent_name), "info", "").await?;
    Ok(Json(json!({ "sources": list, "last_invitation_filed_at": iso(last) })).into_response())
}
