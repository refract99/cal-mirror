//! What agents hand over: invitations, cancellations, guests' answers, and proposals.
use crate::db::{self, now, Link, Proposal, Token};
use crate::engine::Engine;
use crate::ics::{Cal, Comp, When};
use crate::itip::{self, Cancel, Merge};
use anyhow::Result;
use chrono::DateTime;
use serde_json::{json, Value};

pub enum Refusal {
    Unreadable(String),
    UnknownIdentity,
}

pub struct Filing<'a> {
    pub ics: &'a str,
    pub invited: &'a str,
    pub message_id: &'a str,
    pub suggested: &'a str,
    pub token: &'a Token,
}

impl Engine {
    /// File one calendar attachment. A repeat returns the original result.
    pub async fn file(&self, f: Filing<'_>) -> Result<Result<Value, Refusal>> {
        let invited = f.invited.trim().to_lowercase();
        if !self.identities().contains(&invited) {
            return Ok(Err(Refusal::UnknownIdentity));
        }
        let cal = match Cal::parse(f.ics) {
            Ok(c) => c.normalize(),
            Err(e) => return Ok(Err(Refusal::Unreadable(format!("The attachment is {e}")))),
        };
        let method = cal.method();
        let bad = |m: &str| Ok(Err(Refusal::Unreadable(m.into())));
        if !matches!(method.as_str(), "REQUEST" | "CANCEL" | "REPLY") {
            return bad("The attachment's method must be REQUEST, CANCEL or REPLY");
        }
        let uid = cal.uid();
        if uid.is_empty() {
            return bad("The attachment holds no event with a UID");
        }
        if cal.events().any(|e| e.text("UID") != uid) {
            return bad("The attachment holds more than one event");
        }
        if method == "REQUEST" && cal.events().any(|e| e.start().is_none()) {
            return bad("The event has no start time");
        }
        let _g = self.lock.lock().await;
        let hash = crate::ics::hash(f.ics);
        let old: Option<(String,)> = sqlx::query_as("SELECT result FROM filings WHERE message_id = $1 AND content_hash = $2")
            .bind(f.message_id)
            .bind(&hash)
            .fetch_optional(&self.db.pool)
            .await?;
        if let Some((r,)) = old {
            return Ok(Ok(serde_json::from_str(&r)?));
        }
        let seq = cal.main().map_or(0, |m| m.seq());
        let (result, event, category) = match method.as_str() {
            "REQUEST" => self.request(&cal, &uid, seq, &invited, &f).await?,
            "CANCEL" => self.cancelled(&cal, &uid, seq).await?,
            _ => self.answered(&cal, &uid).await?,
        };
        let out = json!({ "result": result, "event_id": event, "category": category });
        sqlx::query("INSERT INTO filings (message_id, content_hash, uid, sequence, method, result, filed_at) VALUES ($1,$2,$3,$4,$5,$6,$7)")
            .bind(f.message_id)
            .bind(&hash)
            .bind(&uid)
            .bind(seq)
            .bind(&method)
            .bind(out.to_string())
            .bind(now())
            .execute(&self.db.pool)
            .await?;
        let agent = &f.token.agent_name;
        let (action, detail) = match result {
            "created" => ("Invitation filed", format!("By agent {agent} · invited {invited} · unanswered")),
            "updated" => ("Invitation updated", format!("By agent {agent} · invited {invited}")),
            "cancelled" => ("Invitation cancelled", format!("By agent {agent} · cancelled by the organizer")),
            "reply_recorded" => ("Guest's answer recorded", format!("By agent {agent}")),
            _ => ("Filing ignored", format!("By agent {agent} · nothing new in it")),
        };
        self.db.log(action, &cal.summary(), &detail, "info", "").await?;
        if let Some(id) = &event {
            // The filing is stored; if the hub cannot be reached now, the write is retried.
            self.reconcile_locked(id).await?;
        }
        Ok(Ok(out))
    }

    async fn request(&self, cal: &Cal, uid: &str, seq: i64, invited: &str, f: &Filing<'_>) -> Result<(&'static str, Option<String>, String)> {
        let known = self.db.events_by_uid(uid).await?;
        if let Some(e) = known.iter().find(|e| e.origin == "hub" || e.origin == "google") {
            return Ok(("ignored", Some(e.id.clone()), e.category.clone()));
        }
        if let Some(mut ev) = known.into_iter().find(|e| e.origin == "invitation") {
            let Some(inv) = self.db.invitation_of(&ev.id).await? else { return Ok(("ignored", Some(ev.id), ev.category)) };
            let who = inv.invited_identity.clone();
            let mut doc = Engine::doc(&ev);
            let m = itip::apply_request(&mut doc, cal, &who);
            if m == Merge::Ignored {
                return Ok(("ignored", Some(ev.id), ev.category));
            }
            Engine::fill(&mut ev, &doc, Some(&who));
            let mut tx = self.db.pool.begin().await?;
            db::save_event(&mut tx, &ev).await?;
            let state = if m == Merge::Moved { "awaiting" } else { &inv.state };
            sqlx::query("UPDATE invitations SET sequence = $1, state = $2, message_id = $3 WHERE id = $4")
                .bind(seq)
                .bind(state)
                .bind(f.message_id)
                .bind(&inv.id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(("updated", Some(ev.id), ev.category));
        }
        // Unknown now, but filed before: cancelled since, or deleted by the owner. Old mail does not bring it back.
        let newest: Option<i64> =
            sqlx::query_scalar("SELECT MAX(sequence) FROM filings WHERE uid = $1 AND method <> 'REPLY' AND result NOT LIKE '%\"ignored\"%'")
                .bind(uid)
                .fetch_one(&self.db.pool)
                .await?;
        if newest.is_some_and(|n| n >= seq) {
            return Ok(("ignored", None, String::new()));
        }
        let doc = itip::first_request(cal.clone(), invited);
        let mut ev = Engine::new_event("invitation", "", &doc, Some(invited));
        let rules = self.db.rules().await?;
        ev.category = self.categorise(&doc, invited).await?;
        let fallback = rules.last().map(|r| r.category.clone()).unwrap_or_default();
        if ev.category == fallback {
            let own = self.cfg.identities.iter().find(|i| i.address == invited).map(|i| i.default_category.as_str()).unwrap_or("");
            if let Some(c) = [f.suggested.trim(), own].into_iter().find(|c| !c.is_empty()) {
                ev.category = c.into();
            }
        }
        let mut tx = self.db.pool.begin().await?;
        db::save_event(&mut tx, &ev).await?;
        sqlx::query("INSERT INTO invitations (id, event_id, message_id, invited_identity, filed_by_token_id, filed_at, sequence, state) VALUES ($1,$2,$3,$4,$5,$6,$7,'awaiting')")
            .bind(db::new_id()).bind(&ev.id).bind(f.message_id).bind(invited).bind(&f.token.id).bind(now()).bind(seq).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(("created", Some(ev.id), ev.category))
    }

    async fn cancelled(&self, cal: &Cal, uid: &str, seq: i64) -> Result<(&'static str, Option<String>, String)> {
        let Some(mut ev) = self.db.events_by_uid(uid).await?.into_iter().find(|e| e.origin == "invitation") else {
            return Ok(("ignored", None, String::new()));
        };
        let (id, cat) = (ev.id.clone(), ev.category.clone());
        let mut doc = Engine::doc(&ev);
        Ok(match itip::apply_cancel(&mut doc, cal) {
            Cancel::Ignored => ("ignored", Some(id), cat),
            Cancel::Occurrences => {
                let who = self.db.invitation_of(&id).await?.map(|i| i.invited_identity);
                Engine::fill(&mut ev, &doc, who.as_deref());
                self.db.save_event(&ev).await?;
                ("cancelled", Some(id), cat)
            }
            Cancel::Whole => {
                sqlx::query("UPDATE invitations SET state = 'cancelled', sequence = $1 WHERE event_id = $2").bind(seq).bind(&id).execute(&self.db.pool).await?;
                // Its place on the hub is a counterpart to remove, so no link is given up here.
                self.drop_event(ev, "").await?;
                ("cancelled", Some(id), cat)
            }
        })
    }

    /// A guest's answer to a meeting the owner organises.
    async fn answered(&self, cal: &Cal, uid: &str) -> Result<(&'static str, Option<String>, String)> {
        let Some(ev) = self.db.events_by_uid(uid).await?.into_iter().find(|e| e.origin == "hub") else { return Ok(("ignored", None, String::new())) };
        let doc = Engine::doc(&ev);
        let mut hit = false;
        let mut tx = self.db.pool.begin().await?;
        for e in cal.events() {
            let slot = e.rid().map(|r| r.utc());
            for a in e.all("ATTENDEE") {
                let (who, status) = (a.address(), a.param("PARTSTAT").unwrap_or("NEEDS-ACTION").to_lowercase());
                let have = doc.at(slot).or(doc.master()).and_then(|m| m.partstat(&who));
                if have.is_none() || have.as_ref() == Some(&status) || !matches!(status.as_str(), "accepted" | "declined" | "tentative") {
                    continue;
                }
                sqlx::query("INSERT INTO hub_edits (id, event_id, kind, name, slot, value) VALUES ($1,$2,'guest',$3,$4,$5)")
                    .bind(db::new_id())
                    .bind(&ev.id)
                    .bind(&who)
                    .bind(slot.map(|s| s.timestamp().to_string()).unwrap_or_default())
                    .bind(&status)
                    .execute(&mut *tx)
                    .await?;
                hit = true;
            }
        }
        if hit {
            sqlx::query("UPDATE events SET dirty = 1, retry_at = 0 WHERE id = $1").bind(&ev.id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok((if hit { "reply_recorded" } else { "ignored" }, Some(ev.id), ev.category))
    }

    /// The event keeps this category until the owner or an agent changes it.
    pub async fn set_category(&self, id: &str, category: &str) -> Result<bool> {
        let _g = self.lock.lock().await;
        let Some(mut ev) = self.db.event(id).await?.filter(|e| e.deleted == 0) else { return Ok(false) };
        if ev.category == category {
            return Ok(true);
        }
        ev.dirty = 1;
        ev.retry_at = 0;
        ev.category = category.into();
        let mut tx = self.db.pool.begin().await?;
        if ev.origin == "hub" {
            sqlx::query("DELETE FROM hub_edits WHERE event_id = $1 AND kind = 'category'").bind(id).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO hub_edits (id, event_id, kind, value) VALUES ($1,$2,'category',$3)")
                .bind(db::new_id())
                .bind(id)
                .bind(category)
                .execute(&mut *tx)
                .await?;
        }
        db::save_event(&mut tx, &ev).await?;
        tx.commit().await?;
        self.reconcile_locked(id).await?;
        Ok(true)
    }

    pub async fn proposal(&self, id: &str) -> Result<Option<Proposal>> {
        Ok(sqlx::query_as("SELECT id, title, starts_at, ends_at, quote, identity, proposed_by_token_id, state, event_id FROM proposals WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.db.pool)
            .await?)
    }

    /// Turn a proposal into an event on the hub. Returns false when it is no longer open.
    pub async fn add_proposal(&self, id: &str) -> Result<bool> {
        let hub = self
            .db
            .sources()
            .await?
            .into_iter()
            .find(|s| s.is_hub())
            .ok_or_else(|| anyhow::anyhow!("There is no hub calendar yet. Add it on Sources first."))?;
        let a = self.adapter(&hub).await.map_err(|e| anyhow::anyhow!("The hub cannot be reached: {e}"))?;
        let _g = self.lock.lock().await;
        let Some(p) = self.proposal(id).await?.filter(|p| p.state == "open") else { return Ok(false) };
        let z = crate::tz::default_tz();
        let t = |s: i64| When::Zoned(DateTime::from_timestamp(s, 0).unwrap_or_default().with_timezone(&z).naive_local(), z);
        let mut c = Comp::new("VEVENT");
        c.set("UID", &format!("{}@proposal.cal-mirror", p.id));
        c.set_when("DTSTAMP", &When::Utc(chrono::Utc::now().naive_utc()));
        c.set("SUMMARY", &p.title);
        c.set_when("DTSTART", &t(p.starts_at));
        c.set_when("DTEND", &t(p.ends_at));
        let mut cal = Cal::new();
        cal.0.comps.push(c);
        let mut ev = Engine::new_event("hub", &hub.id, &cal, None);
        ev.category = self.categorise(&cal, &p.identity).await?;
        let link = db::new_id();
        let l = Link {
            remote_id: a.new_id(&link),
            id: link,
            event_id: ev.id.clone(),
            source_id: hub.id.clone(),
            remote_version: String::new(),
            kind: "original".into(),
            last_written_at: 0,
            desired_fp: String::new(),
            remote_fp: String::new(),
        };
        let mut tx = self.db.pool.begin().await?;
        db::save_event(&mut tx, &ev).await?;
        sqlx::query("INSERT INTO links (id, event_id, source_id, remote_id, kind) VALUES ($1,$2,$3,$4,$5)")
            .bind(&l.id)
            .bind(&l.event_id)
            .bind(&l.source_id)
            .bind(&l.remote_id)
            .bind(&l.kind)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE proposals SET state = 'added', event_id = $1 WHERE id = $2").bind(&ev.id).bind(id).execute(&mut *tx).await?;
        db::log(&mut tx, "Proposal added", &p.title, &format!("Category {}", ev.category), "info", "").await?;
        tx.commit().await?;
        self.reconcile_locked(&ev.id).await?;
        Ok(true)
    }
}
