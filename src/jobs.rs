//! Everything that runs on a clock: polls, retries, the nightly comparison, alerts and clean-up.
use crate::adapters::AErr;
use crate::db::{self, now, Mail, Settings, Source};
use crate::engine::Engine;
use anyhow::Result;
use futures::FutureExt;
use rand::RngExt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DAY: i64 = 86_400;

/// Wait after `failures` failures in a row: exponential, at most 10 intervals or 30 minutes.
pub fn backoff(interval: i64, failures: i64) -> i64 {
    if failures == 0 {
        return interval;
    }
    let cap = (interval * 10).min(1800).max(interval);
    interval.saturating_mul(1 << failures.min(10)).min(cap)
}

impl Engine {
    fn schedule(&self, s: &Source, failures: i64) {
        let base = backoff(s.poll_interval_s, failures) as f64;
        let wait = base * rand::rng().random_range(0.9..=1.1);
        let mut m = self.mem.lock().unwrap();
        let mut at = Instant::now() + Duration::from_secs_f64(wait);
        if let Some(t) = m.not_before.get(&s.id) {
            at = at.max(*t);
        }
        m.next_poll.insert(s.id.clone(), at);
    }

    pub fn poll_soon(&self, id: &str) {
        let mut m = self.mem.lock().unwrap();
        // Never before the time a provider asked to be left alone until.
        let at = m.not_before.get(id).copied().unwrap_or_else(Instant::now).max(Instant::now());
        m.next_poll.insert(id.into(), at);
    }

    /// Poll one source and record how it went. Polls of one source never overlap.
    pub async fn poll_and_note(&self, s: &Source, full: bool) -> Result<u32, AErr> {
        if !self.mem.lock().unwrap().polling.insert(s.id.clone()) {
            return Err(AErr::Other("a poll is already running".into()));
        }
        let started = now();
        // One unreadable event must not stop this source for good, so a panic counts as a failed poll.
        let r = AssertUnwindSafe(self.poll(s, full)).catch_unwind().await.unwrap_or_else(|_| Err(AErr::Other("an internal error stopped the poll".into())));
        if let Err(e) = &r {
            self.note_limit(&s.id, e);
        }
        let failures = self.note(s, started, r.as_ref().err()).await.unwrap_or(1);
        self.schedule(s, failures);
        if r.is_ok() && self.db.source(&s.id).await.is_ok_and(|n| n.is_some_and(|n| n != *s)) {
            // Its settings changed during the poll, so what was read may be out of date.
            self.poll_soon(&s.id);
        }
        self.mem.lock().unwrap().polling.remove(&s.id);
        r
    }

    async fn note(&self, s: &Source, started: i64, err: Option<&AErr>) -> Result<i64> {
        self.metrics.polls.with_label_values(&[s.id.as_str(), if err.is_none() { "ok" } else { "failed" }]).inc();
        let was = self.db.state(&s.id).await?;
        let limit = Settings::load(&self.db).await?.fail_polls;
        // Being asked to slow down is not a fault.
        let limited = matches!(err, Some(AErr::RateLimited(_)));
        let failures = if err.is_none() {
            0
        } else if limited {
            was.consecutive_failures
        } else {
            was.consecutive_failures + 1
        };
        let exp = self.factory.tokens.expiry.lock().unwrap().get(&s.id).copied();
        let status = if failures >= limit {
            "failing"
        } else if exp.is_some_and(|e| e < now() + 3 * DAY) {
            "expiring"
        } else if err.is_some() && was.status == "new" {
            "new"
        } else {
            "healthy"
        };
        let ok_at = if err.is_none() { Some(started) } else { was.last_success_at };
        sqlx::query("INSERT INTO source_state (source_id, last_poll_at, last_success_at, consecutive_failures, status, status_detail, credential_expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (source_id) DO UPDATE SET last_poll_at = excluded.last_poll_at, last_success_at = excluded.last_success_at, consecutive_failures = excluded.consecutive_failures, status = excluded.status, status_detail = excluded.status_detail, credential_expires_at = excluded.credential_expires_at")
            .bind(&s.id).bind(started).bind(ok_at).bind(failures).bind(status).bind(err.map(|e| e.to_string()).unwrap_or_default()).bind(exp).execute(&self.db.pool).await?;
        if err.is_none() && was.last_success_at.is_none() && s.is_customer() && s.writes_holds() {
            // Holds waited for this first reading.
            self.db.mark_all_dirty().await?;
        }
        if was.status == "failing" && status != "failing" {
            self.db.log("Source recovered", "", &s.name, "info", &s.id).await?;
        }
        if let Some(e) = err {
            tracing::warn!(source_id = s.id, failures, error = %e, "poll failed");
        }
        Ok(failures)
    }

    async fn tick(self: &Arc<Self>) -> Result<()> {
        if Settings::load(&self.db).await?.paused {
            return Ok(());
        }
        for s in self.db.sources().await? {
            if !s.active() {
                continue;
            }
            let due = {
                let m = self.mem.lock().unwrap();
                !m.polling.contains(&s.id) && m.next_poll.get(&s.id).is_none_or(|t| *t <= Instant::now())
            };
            if due {
                let e = self.clone();
                self.schedule(&s, 0);
                tokio::spawn(async move {
                    let _ = e.poll_and_note(&s, false).await;
                });
            }
        }
        Ok(())
    }

    /// Start the full comparison. Returns false when one is already running or everything is paused.
    pub async fn start_comparison(self: &Arc<Self>) -> Result<bool> {
        if Settings::load(&self.db).await?.paused {
            return Ok(false);
        }
        {
            let mut m = self.mem.lock().unwrap();
            if m.comparing.is_some() {
                return Ok(false);
            }
            m.comparing = Some((0, 0));
        }
        let e = self.clone();
        tokio::spawn(async move {
            match AssertUnwindSafe(e.compare_all()).catch_unwind().await {
                Ok(Err(x)) => tracing::error!(error = %x, "full comparison failed"),
                Err(_) => tracing::error!("full comparison stopped by an internal error"),
                Ok(Ok(_)) => {}
            }
            e.mem.lock().unwrap().comparing = None;
        });
        Ok(true)
    }

    async fn wait_poll(&self, s: &Source, full: bool) -> Result<u32, AErr> {
        for _ in 0..600 {
            if !self.mem.lock().unwrap().polling.contains(&s.id) {
                return self.poll_and_note(s, full).await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(AErr::Other("the source stayed busy".into()))
    }

    pub async fn compare_all(&self) -> Result<(u32, usize)> {
        let sources: Vec<Source> = self.db.sources().await?.into_iter().filter(Source::active).collect();
        // Ordinary changes first, so that only real differences count as repairs.
        for s in &sources {
            let _ = self.wait_poll(s, false).await;
        }
        self.retry_dirty().await?;
        self.sweep().await?;
        let (mut repairs, mut missed) = (0, 0);
        for s in &sources {
            match self.wait_poll(s, true).await {
                Ok(n) => repairs += n,
                Err(e) => {
                    missed += 1;
                    self.db.log("Comparison incomplete", "", &format!("{}: {e}", s.name), "warning", &s.id).await?;
                }
            }
        }
        repairs += self.sweep().await?;
        self.db.set("last_comparison", &format!("{}|{repairs}|{missed}", now())).await?;
        self.db.log("Full comparison", "", &if repairs == 0 { "No repairs needed".to_string() } else { format!("{repairs} repairs") }, "info", "").await?;
        Ok((repairs, missed))
    }

    async fn nightly(self: &Arc<Self>) -> Result<()> {
        let set = Settings::load(&self.db).await?;
        let local = chrono::Utc::now().with_timezone(&crate::tz::default_tz());
        let today = local.format("%Y-%m-%d").to_string();
        if local.format("%H:%M").to_string() < set.nightly || self.db.setting("last_nightly").await?.as_deref() == Some(&today) {
            return Ok(());
        }
        // On the very first day there is nothing to compare before the chosen hour has passed once.
        if self.db.setting("last_nightly").await?.is_none() && local.format("%H:%M").to_string() > format!("{}~", set.nightly) {
            return self.db.set("last_nightly", &today).await;
        }
        if self.start_comparison().await? {
            self.db.set("last_nightly", &today).await?;
        }
        self.clean_up().await
    }

    async fn clean_up(&self) -> Result<()> {
        let n = now();
        for (q, t) in [
            ("DELETE FROM activity WHERE at < $1", n - 90 * DAY),
            ("DELETE FROM replies WHERE created_at < $1", n - 365 * DAY),
            ("DELETE FROM outbox WHERE state <> 'pending' AND created_at < $1", n - 30 * DAY),
            ("DELETE FROM filings WHERE filed_at < $1", n - 730 * DAY),
            ("DELETE FROM sessions WHERE expires_at < $1", n),
            ("DELETE FROM alerts WHERE closed_at IS NOT NULL AND closed_at < $1", n - 90 * DAY),
        ] {
            sqlx::query(q).bind(t).execute(&self.db.pool).await?;
        }
        sqlx::query("DELETE FROM google_answers WHERE reply_id NOT IN (SELECT id FROM replies)").execute(&self.db.pool).await?;
        Ok(())
    }

    /// Open what is wrong, close what has cleared.
    pub async fn check_alerts(&self) -> Result<()> {
        let set = Settings::load(&self.db).await?;
        let mut want: Vec<(&str, String, String)> = vec![];
        for s in self.db.sources().await?.into_iter().filter(Source::active) {
            let st = self.db.state(&s.id).await?;
            if st.consecutive_failures >= set.fail_polls {
                want.push(("source_failing", s.id.clone(), format!("{} has failed {} polls", s.name, st.consecutive_failures)));
            }
            if let Some(e) = st.credential_expires_at.filter(|e| *e < now() + 3 * DAY) {
                let d = (e - now()).max(0) / DAY;
                let m = if e < now() {
                    format!("{} sign-in has expired", s.name)
                } else if d == 0 {
                    format!("{} sign-in expires today", s.name)
                } else {
                    format!("{} sign-in expires in {d} day{}", s.name, if d == 1 { "" } else { "s" })
                };
                want.push(("credential_expiring", s.id, m));
            }
        }
        // Silence counts from the last filing, or from when an agent was first allowed to file.
        let last: Option<i64> = sqlx::query_scalar("SELECT MAX(filed_at) FROM filings").fetch_one(&self.db.pool).await?;
        let since: Option<i64> = sqlx::query_scalar("SELECT MIN(created_at) FROM tokens WHERE revoked_at IS NULL AND scopes LIKE '%invitations:file%'")
            .fetch_one(&self.db.pool)
            .await?;
        if let Some(t) = since.map(|s| s.max(last.unwrap_or(0))) {
            if now() - t > set.quiet_days * DAY {
                want.push((
                    "no_invitations",
                    String::new(),
                    format!("No invitation filed in {} day{}", set.quiet_days, if set.quiet_days == 1 { "" } else { "s" }),
                ));
            }
        }
        // A failed reply is settled by a later one for the same invitation, or by a week passing.
        let failed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM replies r WHERE r.delivery = 'failed' AND r.created_at > $1 AND NOT EXISTS (SELECT 1 FROM replies n WHERE n.invitation_id = r.invitation_id AND n.created_at > r.created_at AND n.delivery = 'sent')").bind(now() - 7 * DAY).fetch_one(&self.db.pool).await?;
        if failed > 0 {
            want.push(("reply_failed", String::new(), format!("{failed} repl{} could not be sent", if failed == 1 { "y" } else { "ies" })));
        }
        let open = self.db.open_alerts().await?;
        for a in &open {
            match want.iter().find(|w| w.0 == a.kind && w.1 == a.source_id) {
                Some(w) if w.2 != a.message => {
                    sqlx::query("UPDATE alerts SET message = $1 WHERE id = $2").bind(&w.2).bind(&a.id).execute(&self.db.pool).await?;
                }
                Some(_) => {}
                None => {
                    sqlx::query("UPDATE alerts SET closed_at = $1 WHERE id = $2").bind(now()).bind(&a.id).execute(&self.db.pool).await?;
                    self.db.log("Warning cleared", "", &a.message, "info", &a.source_id).await?;
                }
            }
        }
        for (kind, src, msg) in want {
            if open.iter().any(|a| a.kind == kind && a.source_id == src) {
                continue;
            }
            let mut tx = self.db.pool.begin().await?;
            let mailed = !set.notify.is_empty();
            sqlx::query("INSERT INTO alerts (id, kind, source_id, opened_at, message, notified_at) VALUES ($1,$2,$3,$4,$5,$6)")
                .bind(db::new_id())
                .bind(kind)
                .bind(&src)
                .bind(now())
                .bind(&msg)
                .bind(mailed.then(now))
                .execute(&mut *tx)
                .await?;
            if mailed {
                db::add_mail(
                    &mut tx,
                    &Mail {
                        id: db::new_id(),
                        kind: "alert".into(),
                        reply_id: String::new(),
                        sender: self.cfg.identities[0].address.clone(),
                        recipient: set.notify.clone(),
                        subject: format!("cal-mirror: {msg}"),
                        body: format!(
                            "{msg}.\n\nThe console shows the details{}\n",
                            if self.cfg.public_url.is_empty() { ".".into() } else { format!(": {}", self.cfg.public_url) }
                        ),
                        ics: String::new(),
                        method: String::new(),
                        created_at: now(),
                        attempts: 0,
                    },
                )
                .await?;
            }
            db::log(&mut tx, "Warning raised", "", &msg, "warning", &src).await?;
            tx.commit().await?;
        }
        self.metrics.open_alerts.set(self.db.open_alerts().await?.len() as i64);
        self.metrics.waiting_events.set(self.db.count("SELECT COUNT(*) FROM events WHERE dirty = 1", &[]).await?);
        Ok(())
    }

    /// Start all background work. Each job has its own loop, so a slow one holds up nothing else.
    pub fn start(self: &Arc<Self>) {
        macro_rules! every {
            ($secs:expr, $name:literal, $e:ident => $job:expr) => {{
                let $e = self.clone();
                tokio::spawn(async move {
                    loop {
                        match AssertUnwindSafe($job).catch_unwind().await {
                            Ok(Err(x)) => tracing::error!(job = $name, error = %x, "job failed"),
                            Err(_) => tracing::error!(job = $name, "job stopped by an internal error"),
                            Ok(Ok(_)) => {}
                        }
                        tokio::time::sleep(Duration::from_secs_f64($secs)).await;
                    }
                });
            }};
        }
        every!(0.5, "scheduler", e => e.tick());
        every!(2.0, "retries", e => e.retry_dirty());
        every!(1.0, "mail", e => e.send_due());
        every!(1.0, "answers", e => e.answer_due());
        every!(15.0, "alerts", e => e.check_alerts());
        every!(20.0, "nightly", e => e.nightly());
        // Events enter the mirror window, and leave the past, without anyone touching them.
        every!(3600.0, "window", e => e.sweep());
    }
}
