//! Sign-in with one password, sessions, and CSRF.
use super::{render, App, Page, Web};
use crate::db::now;
use argon2::{Argon2, PasswordVerifier};
use askama::Template;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Form, Router};
use base64::prelude::{Engine as _, BASE64_URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;

const COOKIE: &str = "calmirror_session";
const PRE: &str = "calmirror_signin";
const LIFE: i64 = 12 * 3600;
const TRIES: i64 = 5;
const LOCK: i64 = 15 * 60;

#[derive(Template)]
#[template(path = "signin.html")]
struct SignIn {
    error: String,
    csrf: String,
}

/// The session of the current request.
#[derive(Clone)]
pub struct Session {
    pub csrf: String,
}

pub fn random() -> String {
    BASE64_URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}
pub fn sha(s: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(s.as_bytes()))
}
fn same(a: &str, b: &str) -> bool {
    !a.is_empty() && Sha256::digest(a.as_bytes()) == Sha256::digest(b.as_bytes())
}
fn cookie(h: &HeaderMap, name: &str) -> Option<String> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v.to_string()))
}

pub fn routes() -> Router<Arc<Web>> {
    Router::new().route("/signin", get(page).post(submit))
}

fn form(error: &str, status: StatusCode) -> Page {
    let csrf = random();
    let c = format!("{PRE}={csrf}; Path=/signin; Max-Age=3600; HttpOnly; Secure; SameSite=Strict");
    let body = render(SignIn { error: error.into(), csrf })?;
    Ok((status, [(header::SET_COOKIE, c)], body).into_response())
}

async fn page() -> Page {
    form("", StatusCode::OK)
}

async fn submit(State(w): App, h: HeaderMap, Form(f): Form<HashMap<String, String>>) -> Page {
    let get = |k: &str| f.get(k).map(String::as_str).unwrap_or("");
    if !cookie(&h, PRE).is_some_and(|c| same(&c, get("csrf"))) {
        return form("The page was open too long. Try again.", StatusCode::FORBIDDEN);
    }
    let db = &w.engine.db;
    let (fails, until) = db
        .setting("signin_fails")
        .await?
        .and_then(|s| s.split_once('|').and_then(|(a, b)| Some((a.parse::<i64>().ok()?, b.parse::<i64>().ok()?))))
        .unwrap_or((0, 0));
    if until > now() {
        return form(&format!("Too many failed attempts. Try again in {} minutes.", (until - now()) / 60 + 1), StatusCode::TOO_MANY_REQUESTS);
    }
    // Count before checking, so that parallel guesses cannot slip past the limit.
    let n = fails + 1;
    db.set("signin_fails", &if n >= TRIES { format!("0|{}", now() + LOCK) } else { format!("{n}|0") }).await?;
    let secret = w.engine.factory.secrets.get(&w.engine.cfg.admin.password_hash_secret).await?;
    let hash = secret.get("password_hash").cloned().unwrap_or_default();
    let pw = get("password").to_string();
    let good = tokio::task::spawn_blocking(move || Argon2::default().verify_password(pw.as_bytes(), hash.as_str()).is_ok()).await?;
    if !good {
        db.log("Sign-in failed", "", "Wrong password", "warning", "").await?;
        let m = if n >= TRIES { "Too many failed attempts. Try again in 15 minutes." } else { "That password is not right." };
        return form(m, StatusCode::UNAUTHORIZED);
    }
    db.set("signin_fails", "0|0").await?;
    let id = random();
    sqlx::query("INSERT INTO sessions (id_hash, csrf, expires_at) VALUES ($1,$2,$3)")
        .bind(sha(&id))
        .bind(random())
        .bind(now() + LIFE)
        .execute(&db.pool)
        .await?;
    let c = format!("{COOKIE}={id}; Path=/; Max-Age={LIFE}; HttpOnly; Secure; SameSite=Lax");
    Ok(([(header::SET_COOKIE, c)], Redirect::to("/")).into_response())
}

pub async fn sign_out(State(w): App, h: HeaderMap) -> Page {
    if let Some(c) = cookie(&h, COOKIE) {
        sqlx::query("DELETE FROM sessions WHERE id_hash = $1").bind(sha(&c)).execute(&w.engine.db.pool).await?;
    }
    Ok(([(header::SET_COOKIE, format!("{COOKIE}=; Path=/; Max-Age=0; HttpOnly; Secure; SameSite=Lax"))], Redirect::to("/signin")).into_response())
}

/// Every console route needs a session, and every change a matching CSRF token.
pub async fn require(State(w): App, mut req: Request, next: Next) -> Response {
    let row: Option<(String,)> = match cookie(req.headers(), COOKIE) {
        Some(c) => sqlx::query_as("SELECT csrf FROM sessions WHERE id_hash = $1 AND expires_at > $2")
            .bind(sha(&c))
            .bind(now())
            .fetch_optional(&w.engine.db.pool)
            .await
            .unwrap_or(None),
        None => None,
    };
    let Some((csrf,)) = row else {
        if req.headers().contains_key("hx-request") {
            return ([("hx-redirect", "/signin")], "").into_response();
        }
        return Redirect::to("/signin").into_response();
    };
    if req.method() != Method::GET && req.method() != Method::HEAD {
        let head = req.headers().get("x-csrf-token").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let (parts, body) = req.into_parts();
        let Ok(bytes) = axum::body::to_bytes(body, 256 << 10).await else { return StatusCode::PAYLOAD_TOO_LARGE.into_response() };
        let sent = if head.is_empty() {
            url::form_urlencoded::parse(&bytes).find(|(k, _)| k == "csrf").map(|(_, v)| v.into_owned()).unwrap_or_default()
        } else {
            head
        };
        if !same(&sent, &csrf) {
            return (StatusCode::FORBIDDEN, "This form has expired. Go back, reload the page and try again.").into_response();
        }
        req = Request::from_parts(parts, Body::from(bytes));
    }
    req.extensions_mut().insert(Session { csrf });
    next.run(req).await
}
