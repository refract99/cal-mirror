//! Sending the outbox through the configured SMTP host.
use crate::db::{now, Mail, Settings};
use crate::engine::Engine;
use anyhow::{Context, Result};
use lettre::message::header::ContentType;
use lettre::message::{Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use std::time::Duration;

/// Minutes until the next try after each failure.
pub(crate) const RETRY: [i64; 4] = [1, 5, 15, 60];

pub fn split_host(s: &str) -> Option<(String, u16)> {
    let (h, p) = s.trim().rsplit_once(':')?;
    let ok = !h.is_empty() && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    ok.then_some((h.to_string(), p.parse().ok()?))
}

impl Engine {
    async fn deliver(&self, m: &Mail, set: &Settings) -> Result<()> {
        let (host, port) = split_host(&set.smtp).context("the SMTP host is not set")?;
        let id = self.cfg.identities.iter().find(|i| i.address == m.sender).context("the sender is not one of the identities")?;
        let v = self.factory.secrets.get(&id.smtp_secret).await?;
        let user = v.get("username").cloned().unwrap_or_else(|| m.sender.clone());
        let pass = v.get("password").cloned().context("the SMTP secret has no value named password")?;
        let from: Mailbox = m.sender.parse().context("the sender address is not valid")?;
        // The id is derived from the stored row: a mail repeated after a crash is recognisable as the same one.
        let b = Message::builder()
            .from(from)
            .to(m.recipient.parse().context("the recipient address is not valid")?)
            .subject(&m.subject)
            .message_id(Some(format!("<{}@cal-mirror>", m.id)));
        let msg = if m.ics.is_empty() {
            b.header(ContentType::TEXT_PLAIN).body(m.body.clone())?
        } else {
            let ct = ContentType::parse(&format!("text/calendar; charset=utf-8; method={}", m.method))?;
            b.multipart(
                MultiPart::alternative().singlepart(SinglePart::plain(m.body.clone())).singlepart(SinglePart::builder().header(ct).body(m.ics.clone())),
            )?
        };
        let t = if self.cfg.allow_insecure {
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&host)
        } else if port == 465 {
            AsyncSmtpTransport::<Tokio1Executor>::relay(&host)?
        } else {
            AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&host)?
        };
        let mut t = t.port(port).timeout(Some(Duration::from_secs(30)));
        if !self.cfg.allow_insecure || !pass.is_empty() {
            t = t.credentials(Credentials::new(user, pass));
        }
        t.build().send(msg).await?;
        Ok(())
    }

    /// Mail left half sent by a crash goes out again under the same message id.
    pub async fn recover_mail(&self) -> Result<()> {
        sqlx::query("UPDATE outbox SET state = 'pending' WHERE state = 'sending'").execute(&self.db.pool).await?;
        Ok(())
    }

    pub async fn send_due(&self) -> Result<()> {
        let set = Settings::load(&self.db).await?;
        if set.smtp.is_empty() {
            return Ok(());
        }
        let due: Vec<Mail> = sqlx::query_as("SELECT id, kind, reply_id, sender, recipient, subject, body, ics, method, created_at, attempts FROM outbox WHERE state = 'pending' AND next_at <= $1 ORDER BY created_at, id LIMIT 50").bind(now()).fetch_all(&self.db.pool).await?;
        for m in due {
            if set.paused && m.kind != "alert" {
                continue;
            }
            let claimed = sqlx::query("UPDATE outbox SET state = 'sending' WHERE id = $1 AND state = 'pending'")
                .bind(&m.id)
                .execute(&self.db.pool)
                .await?
                .rows_affected();
            if claimed == 0 {
                continue;
            }
            let r = self.deliver(&m, &set).await;
            let n = m.attempts + 1;
            let mut tx = self.db.pool.begin().await?;
            match r {
                Ok(()) => {
                    self.metrics.mails.with_label_values(&["sent"]).inc();
                    sqlx::query("UPDATE outbox SET state = 'sent', attempts = $1, last_error = '' WHERE id = $2").bind(n).bind(&m.id).execute(&mut *tx).await?;
                    if m.kind == "reply" {
                        sqlx::query("UPDATE replies SET delivery = 'sent', sent_at = $1, attempts = $2, last_error = '' WHERE id = $3")
                            .bind(now())
                            .bind(n)
                            .bind(&m.reply_id)
                            .execute(&mut *tx)
                            .await?;
                        let (event, answer): (String, String) =
                            sqlx::query_as("SELECT event_summary, answer FROM replies WHERE id = $1").bind(&m.reply_id).fetch_one(&mut *tx).await?;
                        crate::db::log(&mut tx, "Reply sent", &event, &format!("{answer}, from {}", m.sender), "info", "").await?;
                    }
                }
                Err(e) => {
                    self.metrics.mails.with_label_values(&["failed"]).inc();
                    let e: String = format!("{e:#}").chars().take(300).collect();
                    let wait = RETRY.get(m.attempts as usize);
                    let state = if wait.is_some() { "pending" } else { "failed" };
                    sqlx::query("UPDATE outbox SET state = $1, attempts = $2, next_at = $3, last_error = $4 WHERE id = $5")
                        .bind(state)
                        .bind(n)
                        .bind(now() + wait.unwrap_or(&0) * 60)
                        .bind(&e)
                        .bind(&m.id)
                        .execute(&mut *tx)
                        .await?;
                    if m.kind == "reply" {
                        let d = if wait.is_some() { "failed_retrying" } else { "failed" };
                        sqlx::query("UPDATE replies SET delivery = $1, attempts = $2, last_error = $3 WHERE id = $4")
                            .bind(d)
                            .bind(n)
                            .bind(&e)
                            .bind(&m.reply_id)
                            .execute(&mut *tx)
                            .await?;
                    }
                    if wait.is_none() {
                        crate::db::log(&mut tx, "Mail failed", &m.subject, &e, "error", "").await?;
                    }
                    tracing::warn!(attempt = n, error = e, "mail not sent");
                }
            }
            tx.commit().await?;
        }
        Ok(())
    }
}
