//! Supporting dialogs and the actions behind them: rules, tokens, proposals, removal.
use super::api::SCOPES;
use super::auth::{random, sha, Session};
use super::console::{go, when_name, Fields};
use super::{render, App, Page, Web};
use crate::db::{self, now, Rule};
use askama::Template;
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Extension, Form, Router};
use chrono::{NaiveDate, NaiveTime};
use std::sync::Arc;

enum Dialog {
    Remove { id: String, name: String, copies: i64, holds: i64 },
    Rule { id: String, kind: String, pattern: String, category: String },
    RuleMenu { id: String, title: String, fallback: bool, first: bool, last: bool },
    NewToken { error: String },
    Token { agent: String, token: String },
    TokenMenu { id: String, agent: String },
    Proposal { id: String, title: String, date: String, start: String, end: String, error: String },
}

#[derive(Template)]
#[template(path = "dialog.html")]
struct D {
    csrf: String,
    d: Dialog,
}

fn show(s: Session, d: Dialog) -> Page {
    render(D { csrf: s.csrf, d })
}

/// Leave the page from inside an htmx request.
fn leave(to: &str) -> Page {
    Ok(([("hx-redirect", to.to_string())], "").into_response())
}

pub fn routes() -> Router<Arc<Web>> {
    Router::new()
        .route("/sources/{id}/remove", get(remove))
        .route("/rules/new", get(rule_new))
        .route("/rules", post(rule_add))
        .route("/rules/{id}", post(rule_save))
        .route("/rules/{id}/menu", get(rule_menu))
        .route("/rules/{id}/edit", get(rule_edit))
        .route("/rules/{id}/up", post(|w: App, p: Path<String>| shift(w, p, -1)))
        .route("/rules/{id}/down", post(|w: App, p: Path<String>| shift(w, p, 1)))
        .route("/rules/{id}/delete", post(rule_delete))
        .route("/tokens/new", get(token_new))
        .route("/tokens", post(token_add))
        .route("/tokens/{id}/menu", get(token_menu))
        .route("/tokens/{id}/revoke", post(token_revoke))
        .route("/proposals/{id}/add", post(proposal_add))
        .route("/proposals/{id}/dismiss", post(proposal_dismiss))
        .route("/proposals/{id}/edit", get(proposal_edit).post(proposal_save))
}

async fn remove(State(w): App, Extension(s): Extension<Session>, Path(id): Path<String>) -> Page {
    let db = &w.engine.db;
    let Some(src) = db.source(&id).await?.filter(|x| x.is_customer()) else { return leave("/sources") };
    let copies: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM links l JOIN events e ON e.id = l.event_id WHERE e.owner_source_id = $1 AND l.kind = 'copy'")
        .bind(&id)
        .fetch_one(&db.pool)
        .await?;
    let holds: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM links WHERE source_id = $1 AND kind = 'hold'").bind(&id).fetch_one(&db.pool).await?;
    show(s, Dialog::Remove { id, name: src.name, copies, holds })
}

// ---- Rules ------------------------------------------------------------------------------------

async fn rule_new(Extension(s): Extension<Session>) -> Page {
    show(s, Dialog::Rule { id: String::new(), kind: "created_by".into(), pattern: String::new(), category: String::new() })
}

async fn rule_edit(State(w): App, Extension(s): Extension<Session>, Path(id): Path<String>) -> Page {
    let Some(r) = w.engine.db.rules().await?.into_iter().find(|r| r.id == id) else { return leave("/rules") };
    show(s, Dialog::Rule { id, kind: r.kind, pattern: r.pattern, category: r.category })
}

async fn rule_menu(State(w): App, Extension(s): Extension<Session>, Path(id): Path<String>) -> Page {
    let all = w.engine.db.rules().await?;
    let Some(i) = all.iter().position(|r| r.id == id) else { return leave("/rules") };
    let r = &all[i];
    let title = format!("{} {}", when_name(&r.kind), r.pattern).trim().to_string();
    show(s, Dialog::RuleMenu { id, title, fallback: r.kind == "fallback", first: i == 0, last: i + 2 >= all.len() })
}

fn read_rule(f: &Fields) -> Option<(String, String, String)> {
    let g = |k: &str| f.get(k).map(|v| v.trim().chars().take(200).collect::<String>()).unwrap_or_default();
    let (kind, pattern, category) = (g("kind"), g("pattern"), g("category"));
    (["created_by", "organizer_domain", "invited_address"].contains(&kind.as_str()) && !pattern.is_empty() && !category.is_empty())
        .then_some((kind, pattern, category))
}

/// Number the rules 1, 2, 3 in the given order; the fallback stays last.
async fn renumber(w: &Web, rules: &[Rule]) -> anyhow::Result<()> {
    let mut tx = w.engine.db.pool.begin().await?;
    for (i, r) in rules.iter().enumerate() {
        let p = if r.kind == "fallback" { 1_000_000 } else { i as i64 + 1 };
        sqlx::query("UPDATE rules SET position = $1 WHERE id = $2").bind(p).bind(&r.id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn rule_add(State(w): App, Form(f): Form<Fields>) -> Page {
    if let Some((k, p, c)) = read_rule(&f) {
        let n = w.engine.db.rules().await?.len() as i64;
        sqlx::query("INSERT INTO rules (id, position, kind, pattern, category) VALUES ($1,$2,$3,$4,$5)")
            .bind(db::new_id())
            .bind(n)
            .bind(k)
            .bind(p)
            .bind(c)
            .execute(&w.engine.db.pool)
            .await?;
    }
    go("/rules?m=rule")
}

async fn rule_save(State(w): App, Path(id): Path<String>, Form(f): Form<Fields>) -> Page {
    let db = &w.engine.db;
    let cat = f.get("category").map(|c| c.trim().to_string()).unwrap_or_default();
    match db.rules().await?.into_iter().find(|r| r.id == id) {
        Some(r) if r.kind == "fallback" && !cat.is_empty() => {
            sqlx::query("UPDATE rules SET category = $1 WHERE id = $2").bind(cat).bind(&id).execute(&db.pool).await?;
        }
        Some(r) if r.kind != "fallback" => {
            if let Some((k, p, c)) = read_rule(&f) {
                sqlx::query("UPDATE rules SET kind = $1, pattern = $2, category = $3 WHERE id = $4")
                    .bind(k)
                    .bind(p)
                    .bind(c)
                    .bind(&id)
                    .execute(&db.pool)
                    .await?;
            }
        }
        _ => {}
    }
    go("/rules?m=rule")
}

async fn shift(State(w): App, Path(id): Path<String>, by: i64) -> Page {
    let mut all = w.engine.db.rules().await?;
    if let Some(i) = all.iter().position(|r| r.id == id) {
        let j = i as i64 + by;
        if j >= 0 && (j as usize) < all.len() && all[i].kind != "fallback" && all[j as usize].kind != "fallback" {
            all.swap(i, j as usize);
            renumber(&w, &all).await?;
        }
    }
    go("/rules?m=rule")
}

async fn rule_delete(State(w): App, Path(id): Path<String>) -> Page {
    sqlx::query("DELETE FROM rules WHERE id = $1 AND kind <> 'fallback'").bind(&id).execute(&w.engine.db.pool).await?;
    let all = w.engine.db.rules().await?;
    renumber(&w, &all).await?;
    go("/rules?m=rule")
}

// ---- Tokens -----------------------------------------------------------------------------------

async fn token_new(Extension(s): Extension<Session>) -> Page {
    show(s, Dialog::NewToken { error: String::new() })
}

async fn token_add(State(w): App, Extension(s): Extension<Session>, Form(f): Form<Fields>) -> Page {
    let agent: String = f.get("agent").map(|a| a.trim().chars().take(60).collect()).unwrap_or_default();
    let scopes: Vec<&str> = SCOPES.iter().map(|x| x.0).filter(|x| f.contains_key(*x)).collect();
    if agent.is_empty() || scopes.is_empty() {
        return show(s, Dialog::NewToken { error: "Give the agent a name and at least one permission".into() });
    }
    let token = format!("cm_{}", random().replace(['-', '_'], "x"));
    sqlx::query("INSERT INTO tokens (id, agent_name, token_hash, token_suffix, scopes, created_at) VALUES ($1,$2,$3,$4,$5,$6)")
        .bind(db::new_id())
        .bind(&agent)
        .bind(sha(&token))
        .bind(&token[token.len() - 4..])
        .bind(scopes.join(" "))
        .bind(now())
        .execute(&w.engine.db.pool)
        .await?;
    w.engine.db.log("Token created", "", &format!("For agent {agent}"), "info", "").await?;
    show(s, Dialog::Token { agent, token })
}

async fn token_menu(State(w): App, Extension(s): Extension<Session>, Path(id): Path<String>) -> Page {
    let Some(t) = w.engine.db.tokens().await?.into_iter().find(|t| t.id == id) else { return leave("/rules") };
    show(s, Dialog::TokenMenu { id, agent: t.agent_name })
}

async fn token_revoke(State(w): App, Path(id): Path<String>) -> Page {
    let db = &w.engine.db;
    if let Some(t) = db.tokens().await?.into_iter().find(|t| t.id == id) {
        sqlx::query("UPDATE tokens SET revoked_at = $1 WHERE id = $2").bind(now()).bind(&id).execute(&db.pool).await?;
        db.log("Token revoked", "", &format!("Of agent {}", t.agent_name), "info", "").await?;
    }
    go("/rules?m=revoked")
}

// ---- Proposals --------------------------------------------------------------------------------

async fn proposal_add(State(w): App, Path(id): Path<String>) -> Page {
    match w.engine.add_proposal(&id).await {
        Ok(_) => go("/invitations?m=proposal"),
        Err(e) => {
            tracing::warn!(error = %e, "proposal not added");
            go("/invitations?m=no-hub")
        }
    }
}

async fn proposal_dismiss(State(w): App, Path(id): Path<String>) -> Page {
    sqlx::query("UPDATE proposals SET state = 'dismissed' WHERE id = $1 AND state = 'open'").bind(&id).execute(&w.engine.db.pool).await?;
    go("/invitations?m=dismissed")
}

async fn proposal_edit(State(w): App, Extension(s): Extension<Session>, Path(id): Path<String>) -> Page {
    let Some(p) = w.engine.proposal(&id).await?.filter(|p| p.state == "open") else { return leave("/invitations") };
    let (a, z) = (super::local(p.starts_at), super::local(p.ends_at));
    show(
        s,
        Dialog::Proposal {
            id,
            title: p.title,
            date: a.format("%Y-%m-%d").to_string(),
            start: a.format("%H:%M").to_string(),
            end: z.format("%H:%M").to_string(),
            error: String::new(),
        },
    )
}

async fn proposal_save(State(w): App, Extension(s): Extension<Session>, Path(id): Path<String>, Form(f): Form<Fields>) -> Page {
    let g = |k: &str| f.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
    let time = |k: &str| NaiveTime::parse_from_str(g(k).get(..5).unwrap_or(""), "%H:%M").ok();
    let again = |error: &str| {
        show(s.clone(), Dialog::Proposal { id: id.clone(), title: g("title"), date: g("date"), start: g("start"), end: g("end"), error: error.into() })
    };
    let (Ok(day), Some(a), Some(z)) = (NaiveDate::parse_from_str(&g("date"), "%Y-%m-%d"), time("start"), time("end")) else {
        return again("Give a date, a start and an end");
    };
    if z <= a {
        return again("The end must be after the start");
    }
    if g("title").is_empty() {
        return again("The title is empty");
    }
    let tz = crate::tz::default_tz();
    let t = |n: NaiveTime| crate::tz::to_utc(tz, day.and_time(n)).timestamp();
    let title: String = g("title").chars().take(200).collect();
    let r = sqlx::query("UPDATE proposals SET title = $1, starts_at = $2, ends_at = $3 WHERE id = $4 AND state = 'open'")
        .bind(title)
        .bind(t(a))
        .bind(t(z))
        .bind(&id)
        .execute(&w.engine.db.pool)
        .await;
    if r.is_err() {
        return again("The same event has already been proposed");
    }
    match w.engine.add_proposal(&id).await {
        Ok(_) => leave("/invitations?m=proposal"),
        Err(e) => again(&e.to_string()),
    }
}
