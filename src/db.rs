//! Persistence. One set of statements serves SQLite and Postgres through sqlx's `Any` driver.
use anyhow::{Context, Result};
use chrono::Utc;
use sqlx::any::{AnyConnectOptions, AnyPoolOptions};
use sqlx::{AnyConnection, AnyPool, FromRow};
use std::str::FromStr;

pub fn now() -> i64 {
    Utc::now().timestamp()
}
pub fn new_id() -> String {
    uuid::Uuid::now_v7().simple().to_string()
}

#[derive(Clone, Debug, FromRow, PartialEq)]
pub struct Source {
    pub id: String,
    pub name: String,
    #[sqlx(rename = "type")]
    pub kind: String,
    pub role: String,
    pub secret_ref: String,
    pub calendar_ref: String,
    pub poll_interval_s: i64,
    pub copy_level: String,
    pub category: String,
    pub skip_declined: i64,
    pub write_back: i64,
    pub paused: i64,
    pub removing: i64,
    pub created_at: i64,
    /// First day that is read or written, as YYYY-MM-DD; empty for no limit. Never set for the hub.
    pub start_from: String,
    /// Address of the account signed in, once known.
    pub account: String,
    pub calendar_name: String,
    pub confirmed: i64,
    /// See `titles`; JSON.
    pub title_rules: String,
    /// Whether a copy of time and title also gets the call information.
    pub include_call: i64,
}

impl Source {
    pub fn is_hub(&self) -> bool {
        self.role == "hub"
    }
    pub fn is_outside(&self) -> bool {
        self.role == "outside_tools"
    }
    pub fn is_customer(&self) -> bool {
        self.role == "customer"
    }
    pub fn first_day(&self) -> Option<chrono::NaiveDate> {
        chrono::NaiveDate::parse_from_str(&self.start_from, "%Y-%m-%d").ok()
    }
    /// Whether this source is read at all.
    pub fn active(&self) -> bool {
        self.paused == 0 && self.removing == 0 && self.confirmed == 1
    }
    pub fn writes_holds(&self) -> bool {
        self.is_outside() || (self.is_customer() && self.write_back == 1 && matches!(self.kind.as_str(), "google" | "m365"))
    }
}

#[derive(Clone, Debug, FromRow, Default)]
pub struct SourceState {
    pub source_id: String,
    pub sync_marker: Option<String>,
    pub last_poll_at: Option<i64>,
    pub last_success_at: Option<i64>,
    pub consecutive_failures: i64,
    pub status: String,
    pub status_detail: String,
    pub credential_expires_at: Option<i64>,
}

#[derive(Clone, Debug, FromRow)]
pub struct Event {
    pub id: String,
    pub origin: String,
    pub owner_source_id: String,
    pub uid: String,
    pub recurrence_id: String,
    pub summary: String,
    pub starts_at: i64,
    pub ends_at: i64,
    pub all_day: i64,
    pub category: String,
    pub owner_status: String,
    pub organizer: String,
    pub is_series: i64,
    pub updated_at: i64,
    pub ics: String,
    pub organised: String,
    pub deleted: i64,
    pub dirty: i64,
    pub retry_at: i64,
    pub attempts: i64,
    /// Another calendar already shows this event. Set by the reconciler only.
    pub hidden: i64,
    /// The category its source gave it; `category` differs once the owner chose another.
    pub given: String,
    /// See `call`: what was added to the owner's own hub event.
    pub call_added: String,
}

#[derive(Clone, Debug, FromRow)]
pub struct Link {
    pub id: String,
    pub event_id: String,
    pub source_id: String,
    pub remote_id: String,
    pub remote_version: String,
    pub kind: String,
    pub last_written_at: i64,
    pub desired_fp: String,
    pub remote_fp: String,
}

#[derive(Clone, Debug, FromRow)]
pub struct Invitation {
    pub id: String,
    pub event_id: String,
    pub message_id: String,
    pub invited_identity: String,
    pub filed_by_token_id: String,
    pub filed_at: i64,
    pub sequence: i64,
    pub state: String,
}

#[derive(Clone, Debug, FromRow)]
pub struct Rule {
    pub id: String,
    pub position: i64,
    pub kind: String,
    pub pattern: String,
    pub category: String,
}

#[derive(Clone, Debug, FromRow)]
pub struct Signature {
    pub name: String,
    pub match_field: String,
    pub pattern: String,
}

#[derive(Clone, Debug, FromRow)]
pub struct Token {
    pub id: String,
    pub agent_name: String,
    pub token_suffix: String,
    pub scopes: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
}

#[derive(Clone, Debug, FromRow)]
pub struct Mail {
    pub id: String,
    pub kind: String,
    pub reply_id: String,
    pub sender: String,
    pub recipient: String,
    pub subject: String,
    pub body: String,
    pub ics: String,
    pub method: String,
    pub created_at: i64,
    pub attempts: i64,
}

#[derive(Clone, Debug, FromRow)]
pub struct Proposal {
    pub id: String,
    pub title: String,
    pub starts_at: i64,
    pub ends_at: i64,
    pub quote: String,
    pub identity: String,
    pub proposed_by_token_id: String,
    pub state: String,
    pub event_id: String,
}

#[derive(Clone, Debug, FromRow)]
pub struct Alert {
    pub id: String,
    pub kind: String,
    pub source_id: String,
    pub message: String,
}

#[derive(Clone)]
pub struct Db {
    pub pool: AnyPool,
}

impl Db {
    pub async fn open(url: &str) -> Result<Db> {
        sqlx::any::install_default_drivers();
        let sqlite = url.starts_with("sqlite:");
        let mut url = url.to_string();
        if sqlite && !url.contains('?') && !url.contains(":memory:") {
            url.push_str("?mode=rwc");
        }
        let memory = url.contains(":memory:");
        let opts = AnyConnectOptions::from_str(&url).context("the database address is not valid")?;
        let mut pool = AnyPoolOptions::new().max_connections(if memory { 1 } else { 5 });
        if memory {
            pool = pool.idle_timeout(None).max_lifetime(None);
        }
        if sqlite {
            pool = pool.after_connect(|c: &mut AnyConnection, _| {
                Box::pin(async move {
                    // Temporary data in memory: the container has no directory to write it to.
                    for p in ["PRAGMA journal_mode = WAL", "PRAGMA synchronous = NORMAL", "PRAGMA busy_timeout = 10000", "PRAGMA temp_store = MEMORY"] {
                        sqlx::query(p).execute(&mut *c).await?;
                    }
                    Ok(())
                })
            });
        }
        let pool = pool.connect_with(opts).await.context("cannot open the database")?;
        sqlx::migrate!("./migrations").run(&pool).await.context("database migration failed")?;
        Ok(Db { pool })
    }

    pub async fn sources(&self) -> Result<Vec<Source>> {
        Ok(sqlx::query_as("SELECT * FROM sources ORDER BY CASE role WHEN 'hub' THEN 0 WHEN 'outside_tools' THEN 1 ELSE 2 END, created_at, id")
            .fetch_all(&self.pool)
            .await?)
    }
    pub async fn source(&self, id: &str) -> Result<Option<Source>> {
        Ok(sqlx::query_as("SELECT * FROM sources WHERE id = $1").bind(id).fetch_optional(&self.pool).await?)
    }
    pub async fn state(&self, id: &str) -> Result<SourceState> {
        Ok(sqlx::query_as("SELECT * FROM source_state WHERE source_id = $1").bind(id).fetch_optional(&self.pool).await?.unwrap_or_else(|| SourceState {
            source_id: id.into(),
            status: "new".into(),
            ..Default::default()
        }))
    }
    pub async fn event(&self, id: &str) -> Result<Option<Event>> {
        Ok(sqlx::query_as("SELECT * FROM events WHERE id = $1").bind(id).fetch_optional(&self.pool).await?)
    }
    /// Live events with this UID, from any origin.
    pub async fn events_by_uid(&self, uid: &str) -> Result<Vec<Event>> {
        Ok(sqlx::query_as("SELECT * FROM events WHERE uid = $1 AND deleted = 0").bind(uid).fetch_all(&self.pool).await?)
    }
    pub async fn links(&self, event: &str) -> Result<Vec<Link>> {
        Ok(sqlx::query_as("SELECT * FROM links WHERE event_id = $1").bind(event).fetch_all(&self.pool).await?)
    }
    pub async fn link(&self, id: &str) -> Result<Option<Link>> {
        Ok(sqlx::query_as("SELECT * FROM links WHERE id = $1").bind(id).fetch_optional(&self.pool).await?)
    }
    pub async fn link_by_remote(&self, source: &str, remote: &str) -> Result<Option<Link>> {
        Ok(sqlx::query_as("SELECT * FROM links WHERE source_id = $1 AND remote_id = $2").bind(source).bind(remote).fetch_optional(&self.pool).await?)
    }
    pub async fn save_link(&self, l: &Link) -> Result<()> {
        let mut c = self.pool.acquire().await?;
        save_link(&mut c, l).await
    }
    pub async fn delete_link(&self, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM links WHERE id = $1").bind(id).execute(&self.pool).await?;
        Ok(())
    }
    pub async fn save_event(&self, e: &Event) -> Result<()> {
        let mut c = self.pool.acquire().await?;
        save_event(&mut c, e).await
    }
    pub async fn invitation_of(&self, event: &str) -> Result<Option<Invitation>> {
        Ok(sqlx::query_as("SELECT * FROM invitations WHERE event_id = $1").bind(event).fetch_optional(&self.pool).await?)
    }
    pub async fn rules(&self) -> Result<Vec<Rule>> {
        Ok(sqlx::query_as("SELECT * FROM rules ORDER BY position, id").fetch_all(&self.pool).await?)
    }
    pub async fn signatures(&self) -> Result<Vec<Signature>> {
        Ok(sqlx::query_as("SELECT * FROM signatures").fetch_all(&self.pool).await?)
    }
    pub async fn tokens(&self) -> Result<Vec<Token>> {
        Ok(sqlx::query_as("SELECT id, agent_name, token_suffix, scopes, created_at, last_used_at FROM tokens WHERE revoked_at IS NULL ORDER BY created_at, id")
            .fetch_all(&self.pool)
            .await?)
    }
    pub async fn open_alerts(&self) -> Result<Vec<Alert>> {
        Ok(sqlx::query_as("SELECT id, kind, source_id, message FROM alerts WHERE closed_at IS NULL ORDER BY CASE kind WHEN 'source_failing' THEN 0 WHEN 'reply_failed' THEN 1 WHEN 'credential_expiring' THEN 2 ELSE 3 END, opened_at").fetch_all(&self.pool).await?)
    }
    pub async fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT value FROM settings WHERE key = $1").bind(key).fetch_optional(&self.pool).await?)
    }
    pub async fn set(&self, key: &str, val: &str) -> Result<()> {
        sqlx::query("INSERT INTO settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO UPDATE SET value = excluded.value")
            .bind(key)
            .bind(val)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
    pub async fn count(&self, sql: &'static str, bind: &[i64]) -> Result<i64> {
        let mut q = sqlx::query_scalar(sql);
        for b in bind {
            q = q.bind(*b);
        }
        Ok(q.fetch_one(&self.pool).await?)
    }
    pub async fn log(&self, action: &str, summary: &str, detail: &str, severity: &str, source: &str) -> Result<()> {
        let mut c = self.pool.acquire().await?;
        log(&mut c, action, summary, detail, severity, source).await
    }
    pub async fn mark_all_dirty(&self) -> Result<()> {
        sqlx::query("UPDATE events SET dirty = 1, retry_at = 0").execute(&self.pool).await?;
        Ok(())
    }
}

pub async fn log(c: &mut AnyConnection, action: &str, summary: &str, detail: &str, severity: &str, source: &str) -> Result<()> {
    sqlx::query("INSERT INTO activity (id, at, action, event_summary, detail, severity, source_id) VALUES ($1,$2,$3,$4,$5,$6,$7)")
        .bind(new_id())
        .bind(now())
        .bind(action)
        .bind(summary)
        .bind(detail)
        .bind(severity)
        .bind(source)
        .execute(c)
        .await?;
    tracing::info!(action, detail, severity, source_id = source, "activity");
    Ok(())
}

pub async fn save_link(c: &mut AnyConnection, l: &Link) -> Result<()> {
    sqlx::query("INSERT INTO links (id, event_id, source_id, remote_id, remote_version, kind, last_written_at, desired_fp, remote_fp) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT (id) DO UPDATE SET remote_id = excluded.remote_id, remote_version = excluded.remote_version, last_written_at = excluded.last_written_at, desired_fp = excluded.desired_fp, remote_fp = excluded.remote_fp")
        .bind(&l.id).bind(&l.event_id).bind(&l.source_id).bind(&l.remote_id).bind(&l.remote_version).bind(&l.kind).bind(l.last_written_at).bind(&l.desired_fp).bind(&l.remote_fp)
        .execute(c).await?;
    Ok(())
}

pub async fn save_invitation(c: &mut AnyConnection, i: &Invitation) -> Result<()> {
    sqlx::query(
        "INSERT INTO invitations (id, event_id, message_id, invited_identity, filed_by_token_id, filed_at, sequence, state) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(&i.id)
    .bind(&i.event_id)
    .bind(&i.message_id)
    .bind(&i.invited_identity)
    .bind(&i.filed_by_token_id)
    .bind(i.filed_at)
    .bind(i.sequence)
    .bind(&i.state)
    .execute(c)
    .await?;
    Ok(())
}

pub async fn save_event(c: &mut AnyConnection, e: &Event) -> Result<()> {
    sqlx::query("INSERT INTO events (id, origin, owner_source_id, uid, recurrence_id, summary, starts_at, ends_at, all_day, category, owner_status, organizer, is_series, updated_at, ics, organised, deleted, dirty, retry_at, attempts, given, call_added) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22) ON CONFLICT (id) DO UPDATE SET uid = excluded.uid, recurrence_id = excluded.recurrence_id, summary = excluded.summary, starts_at = excluded.starts_at, ends_at = excluded.ends_at, all_day = excluded.all_day, category = excluded.category, owner_status = excluded.owner_status, organizer = excluded.organizer, is_series = excluded.is_series, updated_at = excluded.updated_at, ics = excluded.ics, organised = excluded.organised, deleted = excluded.deleted, dirty = excluded.dirty, retry_at = excluded.retry_at, attempts = excluded.attempts, given = excluded.given, call_added = excluded.call_added")
        .bind(&e.id).bind(&e.origin).bind(&e.owner_source_id).bind(&e.uid).bind(&e.recurrence_id).bind(&e.summary).bind(e.starts_at).bind(e.ends_at).bind(e.all_day).bind(&e.category)
        .bind(&e.owner_status).bind(&e.organizer).bind(e.is_series).bind(e.updated_at).bind(&e.ics).bind(&e.organised).bind(e.deleted).bind(e.dirty).bind(e.retry_at).bind(e.attempts).bind(&e.given).bind(&e.call_added)
        .execute(&mut *c).await?;
    // The same meeting on another calendar may have to appear, disappear, or free its time.
    sqlx::query("UPDATE events SET dirty = 1, retry_at = 0 WHERE uid = $1 AND id <> $2 AND deleted = 0").bind(&e.uid).bind(&e.id).execute(c).await?;
    Ok(())
}

pub async fn add_mail(c: &mut AnyConnection, m: &Mail) -> Result<()> {
    sqlx::query("INSERT INTO outbox (id, kind, reply_id, sender, recipient, subject, body, ics, method, created_at, next_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$10)")
        .bind(&m.id).bind(&m.kind).bind(&m.reply_id).bind(&m.sender).bind(&m.recipient).bind(&m.subject).bind(&m.body).bind(&m.ics).bind(&m.method).bind(m.created_at)
        .execute(c).await?;
    Ok(())
}

/// The settings, typed.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub hold_title: String,
    /// Months ahead; 0 means all.
    pub mirror_months: i64,
    pub unanswered_block: bool,
    pub all_day_block: bool,
    pub put_back_holds: bool,
    pub revert_bookings: bool,
    pub smtp: String,
    pub reply_from_invited: bool,
    pub organise: bool,
    pub fail_polls: i64,
    pub quiet_days: i64,
    pub notify: String,
    pub nightly: String,
    pub paused: bool,
}

impl Settings {
    pub async fn load(db: &Db) -> Result<Settings> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM settings").fetch_all(&db.pool).await?;
        let get = |k: &str, d: &str| rows.iter().find(|r| r.0 == k).map_or(d.to_string(), |r| r.1.clone());
        let on = |k: &str, d: &str| get(k, d) == "1";
        Ok(Settings {
            hold_title: get("hold_title", "BLOCKED"),
            mirror_months: get("mirror_months", "0").parse().unwrap_or(0),
            unanswered_block: on("unanswered_block", "1"),
            all_day_block: on("all_day_block", "0"),
            put_back_holds: on("put_back_holds", "1"),
            revert_bookings: on("revert_bookings", "1"),
            smtp: get("smtp", ""),
            reply_from_invited: on("reply_from_invited", "1"),
            organise: on("organise", "1"),
            fail_polls: get("fail_polls", "5").parse().unwrap_or(5),
            quiet_days: get("quiet_days", "3").parse().unwrap_or(3),
            notify: get("notify", ""),
            nightly: get("nightly", "02:00"),
            paused: on("paused", "0"),
        })
    }
    pub async fn save(&self, db: &Db) -> Result<()> {
        let b = |v: bool| if v { "1" } else { "0" }.to_string();
        for (k, v) in [
            ("hold_title", self.hold_title.clone()),
            ("mirror_months", self.mirror_months.to_string()),
            ("unanswered_block", b(self.unanswered_block)),
            ("all_day_block", b(self.all_day_block)),
            ("put_back_holds", b(self.put_back_holds)),
            ("revert_bookings", b(self.revert_bookings)),
            ("smtp", self.smtp.clone()),
            ("reply_from_invited", b(self.reply_from_invited)),
            ("organise", b(self.organise)),
            ("fail_polls", self.fail_polls.to_string()),
            ("quiet_days", self.quiet_days.to_string()),
            ("notify", self.notify.clone()),
            ("nightly", self.nightly.clone()),
            ("paused", b(self.paused)),
        ] {
            db.set(k, &v).await?;
        }
        Ok(())
    }
    /// Latest start that is mirrored.
    pub fn horizon(&self) -> i64 {
        if self.mirror_months == 0 {
            crate::ics::FAR
        } else {
            (Utc::now() + chrono::Months::new(self.mirror_months as u32)).timestamp()
        }
    }
}
