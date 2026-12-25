//! Made-up data, for looking at the console without any calendar behind it.
use crate::db::{new_id, now, Db};
use crate::engine::Engine;
use crate::ics::{Cal, Comp, When};
use anyhow::Result;
use chrono::{Datelike, Duration, NaiveDate, NaiveTime, Utc, Weekday};

fn event(uid: &str, title: &str, day: NaiveDate, hm: (u32, u32), rule: Option<&str>, who: Option<&str>) -> Cal {
    let z = crate::tz::default_tz();
    let at = day.and_time(NaiveTime::from_hms_opt(hm.0, hm.1, 0).unwrap());
    let mut c = Comp::new("VEVENT");
    c.set("UID", uid);
    c.set("SUMMARY", title);
    c.set_when("DTSTART", &When::Zoned(at, z));
    c.set_when("DTEND", &When::Zoned(at + Duration::hours(1), z));
    if let Some(r) = rule {
        c.set("RRULE", r);
    }
    let mut cal = Cal::new();
    cal.0.comps.push(c);
    match who {
        Some(w) => crate::itip::first_request(cal, w),
        None => cal,
    }
}

pub async fn seed(db: &Db) -> Result<()> {
    if !db.sources().await?.is_empty() {
        return Ok(());
    }
    let n = now();
    let today = Utc::now().with_timezone(&crate::tz::default_tz()).date_naive();
    let next = |w: Weekday| today + Duration::days((w.num_days_from_monday() as i64 - today.weekday().num_days_from_monday() as i64 + 6) % 7 + 1);
    for (i, (id, name, kind, role, secs, level, paused, seen, status)) in [
        ("baikal", "Baïkal", "caldav", "hub", 20, "full", 0, 8, "healthy"),
        ("google", "Google primary", "google", "outside_tools", 45, "full", 0, 31, "healthy"),
        ("cust-a", "Customer A", "google", "customer", 600, "time_title", 0, 250, "healthy"),
        ("cust-b", "Customer B", "m365", "customer", 600, "time_only", 0, 440, "expiring"),
        ("cust-c", "Customer C", "feed", "customer", 900, "time_title", 0, 740, "healthy"),
        ("cust-d", "Customer D", "google", "customer", 600, "time_title", 1, 90_000, "healthy"),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query("INSERT INTO sources (id, name, type, role, secret_ref, poll_interval_s, copy_level, category, paused, created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(id).bind(name).bind(kind).bind(role).bind(format!("cal-mirror/{}{}", name.to_lowercase().replace(' ', "-").replace('ï', "i"), if matches!(kind, "google" | "m365") { "-oauth" } else { "" })).bind(secs).bind(level).bind(if role == "customer" { name } else { "" }).bind(paused).bind(i as i64).execute(&db.pool).await?;
        sqlx::query("INSERT INTO source_state (source_id, last_poll_at, last_success_at, status) VALUES ($1,$2,$2,$3)")
            .bind(id)
            .bind(n - seen)
            .bind(status)
            .execute(&db.pool)
            .await?;
    }
    for (id, agent, suffix, scopes, used) in [
        ("tok-1", "mail-inbox", "4f2a", "invitations:file proposals:create", Some(n - 370)),
        ("tok-2", "mail-assistant", "91c7", "events:read", Some(n - 7500)),
        ("tok-3", "mail-labeller", "d03e", "events:read events:categorize", None),
    ] {
        sqlx::query("INSERT INTO tokens (id, agent_name, token_hash, token_suffix, scopes, created_at, last_used_at) VALUES ($1,$2,$1,$3,$4,$5,$6)")
            .bind(id)
            .bind(agent)
            .bind(suffix)
            .bind(scopes)
            .bind(n)
            .bind(used)
            .execute(&db.pool)
            .await?;
    }
    let mut tx = db.pool.begin().await?;
    for i in 0..409 {
        let origin = if i < 24 { "google" } else { "hub" };
        let e =
            Engine::new_event(origin, "", &event(&format!("demo-{i}"), &format!("Event {i}"), today + Duration::days(1 + i % 170), (9, 0), None, None), None);
        crate::db::save_event(&mut tx, &e).await?;
        if i >= 24 {
            hold(&mut tx, &e.id).await?;
        }
    }
    let sat = next(Weekday::Sat);
    for (title, day, hm, rule, who, cat, filed) in [
        ("Q1 planning", next(Weekday::Tue) + Duration::days(7), (14, 0), None, "alex@studio.example", "Studio", n - 370),
        ("Weekly sync", next(Weekday::Mon), (9, 30), Some("FREQ=WEEKLY;BYDAY=MO"), "alex@work.example", "Work", n - 9000),
        ("Holiday dinner", sat, (18, 0), None, "alex@home.example", "Personal", n - 86_400),
    ] {
        let mut e = Engine::new_event("invitation", "", &event(title, title, day, hm, rule, Some(who)), Some(who));
        e.category = cat.into();
        crate::db::save_event(&mut tx, &e).await?;
        hold(&mut tx, &e.id).await?;
        sqlx::query("INSERT INTO invitations (id, event_id, message_id, invited_identity, filed_by_token_id, filed_at, sequence, state) VALUES ($1,$2,$1,$3,'tok-1',$4,0,'awaiting')").bind(new_id()).bind(&e.id).bind(who).bind(filed).execute(&mut *tx).await?;
    }
    let at = crate::tz::to_utc(crate::tz::default_tz(), (next(Weekday::Thu) + Duration::days(7)).and_hms_opt(10, 0, 0).unwrap()).timestamp();
    sqlx::query("INSERT INTO proposals (id, title, starts_at, ends_at, quote, source_message_id, identity, proposed_by_token_id, state, created_at) VALUES ('prop-1','Coffee with Customer A lead',$1,$2,'Can we meet Thursday at 10?','m1','alex@studio.example','tok-1','open',$3)").bind(at).bind(at + 3600).bind(n).execute(&mut *tx).await?;
    for (ev, ans, from, app, ago, d) in [
        ("Vendor review", "Accepted", "alex@work.example", "Thunderbird", 700, "sent"),
        ("Board prep", "Tentative", "alex@studio.example", "Business Calendar", 200_000, "sent"),
        ("Webinar invite", "Declined", "alex@home.example", "Thunderbird", 290_000, "sent"),
        ("Partner intro", "Accepted", "alex@studio.example", "Thunderbird", 300_000, "failed_retrying"),
    ] {
        sqlx::query("INSERT INTO replies (id, invitation_id, event_summary, answer, from_identity, answered_on, created_at, sent_at, delivery) VALUES ($1,'',$2,$3,$4,$5,$6,$6,$7)").bind(new_id()).bind(ev).bind(ans).bind(from).bind(app).bind(n - ago).bind(d).execute(&mut *tx).await?;
    }
    let base = super::web::midnight();
    for (h, m, action, ev, detail) in [
        (10, 42, "Hold created on Google", "Dentist", "Category Personal · copied as BLOCKED"),
        (10, 40, "Invitation filed", "Q1 planning", "By agent mail-inbox · invited alex@studio.example · unanswered"),
        (10, 31, "Reply sent", "Vendor review", "Accepted, from alex@work.example"),
        (10, 12, "Booking copied to hub", "Boardy intro call", "From Google primary · category Boardy"),
        (9, 58, "Edit reverted", "cal.com: 30 min chat", "Moved on the hub; Google owns this booking"),
        (9, 50, "Warning raised", "", "Customer B sign-in expires in 2 days"),
    ] {
        sqlx::query("INSERT INTO activity (id, at, action, event_summary, detail) VALUES ($1,$2,$3,$4,$5)")
            .bind(new_id())
            .bind(base + h * 3600 + m * 60)
            .bind(action)
            .bind(ev)
            .bind(detail)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "INSERT INTO alerts (id, kind, source_id, opened_at, message) VALUES ('al-1','credential_expiring','cust-b',$1,'Customer B sign-in expires in 2 days')",
    )
    .bind(n)
    .execute(&mut *tx)
    .await?;
    for (i, (k, p, c)) in [
        ("organizer_domain", "customer-a.example", "Customer A"),
        ("invited_address", "alex@studio.example", "Studio"),
        ("invited_address", "alex@work.example", "Work"),
        ("invited_address", "alex@home.example", "Personal"),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query("INSERT INTO rules (id, position, kind, pattern, category) VALUES ($1,$2,$3,$4,$5)")
            .bind(new_id())
            .bind(i as i64 + 3)
            .bind(k)
            .bind(p)
            .bind(c)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    db.set("last_comparison", &format!("{}|0|0", base + 7200)).await?;
    db.set("mirror_months", "6").await?;
    db.set("smtp", "mail.example.com:465").await
}

async fn hold(tx: &mut sqlx::AnyConnection, event: &str) -> Result<()> {
    let id = new_id();
    sqlx::query("INSERT INTO links (id, event_id, source_id, remote_id, kind, remote_fp) VALUES ($1,$2,'google',$1,'hold','x')")
        .bind(id)
        .bind(event)
        .execute(tx)
        .await?;
    Ok(())
}
