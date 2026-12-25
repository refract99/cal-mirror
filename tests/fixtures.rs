//! Every fixture against its expected hub state.
//! `cases.json` lists steps (files and expected results, or an answer by the owner), then the slots,
//! status and invitation state that must be on the hub, and that a hold must cover.
mod common;
use common::*;
use serde_json::Value;

fn read(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/{name}.ics", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

async fn run(c: &Value) {
    let name = c["name"].as_str().unwrap();
    let e = Env::pair().await;
    // The times of holds are checked for all-day events as well.
    e.e.db.set("all_day_block", "1").await.unwrap();
    for (n, s) in c["steps"].as_array().unwrap().iter().enumerate() {
        if let Some(answer) = s.as_str() {
            let title = e.hub_docs()[0].summary();
            e.answer(&title, ME, answer);
            e.poll().await;
            assert_eq!(e.smtp.count(), 1, "{name}: one reply");
            continue;
        }
        if let Some(h) = s["hub"].as_str() {
            e.hub_put("own.ics", &read(h));
            e.poll().await;
            continue;
        }
        let (text, want) = (read(s[0].as_str().unwrap()), s[1].as_str().unwrap());
        assert_eq!(e.file(&text, ME, &format!("m{n}")).await, want, "{name}: step {n}");
        // A repeat returns the first result and writes nothing.
        let w = e.writes();
        assert_eq!(e.file(&text, ME, &format!("m{n}")).await, want, "{name}: step {n} repeated");
        assert_eq!(e.writes(), w, "{name}");
    }
    e.poll().await;
    let docs = e.hub_docs();
    let busy = e.w.lock().unwrap().google.busy(true);
    let state: Option<(String,)> = sqlx::query_as("SELECT state FROM invitations ORDER BY id DESC LIMIT 1").fetch_optional(&e.e.db.pool).await.unwrap();
    let Some(slots) = c["slots"].as_array() else {
        assert!(docs.is_empty() && busy.is_empty(), "{name}: nothing is left");
        assert!(state.is_none_or(|s| s.0 == "cancelled"), "{name}");
        return;
    };
    let want: Vec<(i64, i64)> = slots.iter().map(|s| (s[0].as_i64().unwrap(), s[1].as_i64().unwrap())).collect();
    assert_eq!(docs.len(), 1, "{name}");
    let d = &docs[0];
    let mut got: Vec<(i64, i64)> = d.occurrences(None, None, 60).0.iter().map(|o| (o.start.timestamp(), o.end.timestamp())).collect();
    got.sort();
    let mut held = busy;
    if c["prefix"] == true {
        got.truncate(want.len());
        held.truncate(want.len());
    }
    assert_eq!(got, want, "{name}: on the hub");
    assert_eq!(held, if c["held"] == false { vec![] } else { want }, "{name}: holds");
    assert_eq!(d.all_day(), c["all_day"] == true, "{name}");
    if let Some(t) = c["title"].as_str() {
        assert_eq!(d.summary(), t);
    }
    if let Some(s) = c["status"].as_str() {
        for ev in d.events() {
            assert_eq!(ev.partstat(ME).as_deref(), Some(s), "{name}");
        }
        assert_eq!(d.main().unwrap().text("X-CALMIRROR-ORIGIN"), "invitation");
        assert_eq!(d.category(), "Unsorted");
    }
    if let Some(s) = c["guest"].as_str() {
        assert_eq!(d.main().unwrap().partstat("guest@org.example").as_deref(), Some(s), "{name}");
    }
    assert_eq!(state.map(|s| s.0).as_deref(), c["state"].as_str(), "{name}");
    assert_eq!(e.compare().await, 0, "{name}: a full comparison finds nothing to repair");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_fixture_gives_its_expected_state() {
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/cases.json")).unwrap()).unwrap();
    assert!(cases.len() >= 30);
    // A few at a time: each has its own pool, and Postgres allows 100 connections.
    let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
    let all: Vec<_> = cases
        .into_iter()
        .map(|c| {
            let gate = gate.clone();
            let name = c["name"].to_string();
            (
                name,
                tokio::spawn(async move {
                    let _turn = gate.acquire().await.unwrap();
                    run(&c).await
                }),
            )
        })
        .collect();
    let mut bad = vec![];
    for (n, t) in all {
        if t.await.is_err() {
            bad.push(n);
        }
    }
    assert!(bad.is_empty(), "failed: {bad:?}");
    // Alone, so that it measures the service and not how busy the machine is.
    let e = Env::pair().await;
    let t = std::time::Instant::now();
    assert_eq!(e.file(&invite("quick", "Quick", 5, 9, 0, ME), ME, "m").await, "created");
    assert!(t.elapsed().as_secs() < 2, "filing took {:?}", t.elapsed());
}
