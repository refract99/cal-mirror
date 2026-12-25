//! Serves the console on a live engine with every outside system faked, for the browser tests:
//! `cargo test --test serve -- --ignored`, then `npx playwright test` in tests/e2e.
mod common;
use common::*;
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "runs until stopped"]
async fn serve() {
    let e = Env::new().await;
    e.hub().await;
    e.google().await;
    sqlx::query("UPDATE sources SET poll_interval_s = 1").execute(&e.e.db.pool).await.unwrap();
    e.w.lock().unwrap().feed = (1, ics("f", "Their event", 3, 10, ""));
    e.hub_put("a.ics", &ics("a", "Dentist", 3, 12, "CATEGORIES:Personal\n"));
    let day = (chrono::Utc::now().date_naive() + chrono::Duration::days(6)).to_string();
    e.w.lock().unwrap().google.book("booking1", "Boardy intro call", &format!("{day}T15:00"), json!({ "organizer": { "email": "boardy@boardy.ai" } }));
    e.file(&invite("i", "Q1 planning", 5, 9, 0, ME), ME, "m1").await;
    let t = cal_mirror::db::now() + 86_400;
    for (i, n) in ["Coffee", "Lunch", "Tea"].iter().enumerate() {
        sqlx::query("INSERT INTO proposals (id, title, starts_at, ends_at, quote, source_message_id, identity, proposed_by_token_id, state, created_at) VALUES ($1,$1,$2,$3,'Can we meet?','m',$4,'tok','open',0)")
            .bind(*n).bind(t + i as i64 * 7200).bind(t + i as i64 * 7200 + 3600).bind(ME).execute(&e.e.db.pool).await.unwrap();
    }
    e.e.start();
    let l = tokio::net::TcpListener::bind("127.0.0.1:18090").await.unwrap();
    axum::serve(l, cal_mirror::web::router(e.e.clone())).await.unwrap();
}
