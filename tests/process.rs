//! The real binary as its own process: size, latency, and being killed at any moment.
//! `TEST_WRAP` puts a command in front of it, for example one that limits memory and CPU.
mod common;
use common::*;
use serde_json::json;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn start(e: &Env) -> Child {
    let conf = e.dir.path().join("c.yaml");
    std::fs::write(&conf, &e.yaml).unwrap();
    let wrap = std::env::var("TEST_WRAP").unwrap_or_default();
    let mut words: Vec<&str> = wrap.split_whitespace().collect();
    words.push(env!("CARGO_BIN_EXE_cal-mirror"));
    Command::new(words[0]).args(&words[1..]).arg(conf).env("RUST_LOG", "warn").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
}

/// (resident MB, CPU seconds) of the service itself.
fn usage(c: &Child) -> (f64, f64) {
    let read = |f: &str| std::fs::read_to_string(format!("/proc/{}/{f}", c.id())).unwrap();
    let kb: f64 = read("status").lines().find_map(|l| l.strip_prefix("VmHWM:")).unwrap().trim().trim_end_matches(" kB").parse().unwrap();
    let stat = read("stat");
    let f: Vec<f64> = stat.rsplit(") ").next().unwrap().split(' ').skip(11).take(2).map(|x| x.parse().unwrap()).collect();
    (kb / 1024.0, (f[0] + f[1]) / 100.0)
}

async fn until(what: &str, limit: u64, mut ok: impl FnMut() -> bool) -> Duration {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed().as_secs() < limit, "{what} took too long");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    t.elapsed()
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(debug_assertions, ignore = "measures the optimised build: run with --release")]
async fn ten_sources_and_five_thousand_events() {
    let e = Env::new().await;
    e.hub().await;
    e.google().await;
    for i in 0..8 {
        e.source(&format!("Feed{i}"), "feed", "customer", "feed").await;
    }
    let mut doc = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\n");
    for i in 0..125 {
        let x = ics(&format!("f{i}"), &format!("Feed {i}"), 1 + i % 200, 10, "");
        doc += &x[x.find("BEGIN:VEVENT").unwrap()..x.find("END:VCALENDAR").unwrap()];
    }
    e.w.lock().unwrap().feed = (1, doc + "END:VCALENDAR\r\n");
    // The eight feeds hold the same 125 meetings, which are shown and held once.
    for i in 0..4875 {
        e.hub_put(
            &format!("n{i}.ics"),
            &ics(
                &format!("n{i}"),
                &format!("Event {i}"),
                1 + i % 300,
                9,
                if i % 10 == 0 {
                    "CATEGORIES:X\nRRULE:FREQ=WEEKLY\nDESCRIPTION:Some text that describes the event at a usual length for a meeting\n"
                } else {
                    "CATEGORIES:X\n"
                },
            ),
        );
    }
    let mut c = start(&e);
    let google = |e: &Env| e.w.lock().unwrap().google.items.len();
    let first = until("the first sync", 300, || google(&e) >= 5000).await;
    let (_, cpu) = usage(&c);
    // Settled: what does idling cost?
    tokio::time::sleep(Duration::from_secs(20)).await;
    let (mb, after) = usage(&c);
    let idle = (after - cpu) / 20.0;
    // A change on the hub reaches Google.
    let mut worst = Duration::ZERO;
    for i in 0..2 {
        e.hub_put(&format!("x{i}.ics"), &ics(&format!("x{i}"), "New", 5, 11, "CATEGORIES:X\n"));
        worst = worst.max(until("a hold", 40, || google(&e) >= 5001 + i).await);
    }
    let t = Instant::now();
    Command::new("kill").arg(c.id().to_string()).status().unwrap();
    assert!(c.wait().unwrap().success(), "a clean stop");
    println!("first sync {first:?}; peak {mb:.0} MB; idle {:.1} % of a core; hold after {worst:?} (20 s polls); stop {:?}", idle * 100.0, t.elapsed());
    assert!(mb < 256.0);
    assert!(idle < 0.25);
    assert!(worst.as_secs() <= 30);
}

#[tokio::test(flavor = "multi_thread")]
async fn killed_at_any_moment() {
    let e = Env::new().await;
    e.hub().await;
    e.google().await;
    sqlx::query("UPDATE sources SET poll_interval_s = 1").execute(&e.e.db.pool).await.unwrap();
    e.poll().await;
    for i in 0..15 {
        e.file(&invite(&format!("i{i}"), &format!("Meeting {i}"), 3 + i, 9, 0, ME), ME, &format!("m{i}")).await;
    }
    let day = |n: i64| (chrono::Utc::now().date_naive() + chrono::Duration::days(n)).to_string();
    for round in 0..12u64 {
        for i in 0..15 {
            e.hub_put(&format!("r{round}-{i}.ics"), &ics(&format!("r{round}-{i}"), "Own", 2 + i, 12, "CATEGORIES:X\n"));
            e.w.lock().unwrap().google.book(&format!("bk{round}x{i}").replace('x', "0"), "Booked", &format!("{}T20:00", day(3 + i)), json!({}));
        }
        if round == 5 {
            for i in 0..15 {
                e.answer(&format!("Meeting {i}"), ME, "ACCEPTED");
            }
        }
        let mut c = start(&e);
        // Starting takes a moment; then the kill lands in the middle of the writes.
        tokio::time::sleep(Duration::from_millis(150 + round * 60)).await;
        c.kill().unwrap();
        c.wait().unwrap();
    }
    let mut c = start(&e);
    let n = 12 * 15;
    until("settling", 60, || e.holds().len() == n + 15 && e.hub_docs().len() == 2 * n + 15 && e.smtp.count() >= 15).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    c.kill().unwrap();
    c.wait().unwrap();
    assert_eq!((e.holds().len(), e.hub_docs().len()), (n + 15, 2 * n + 15));
    let mut ids: Vec<String> = e.smtp.all().iter().map(|m| m.header("Message-ID")).collect();
    println!("{} replies delivered for 15 answers", ids.len());
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 15, "a reply repeated after a crash carries the same id");
    sqlx::query("UPDATE links SET last_written_at = last_written_at - 5").execute(&e.e.db.pool).await.unwrap();
    assert_eq!(e.compare().await, 0);
}
