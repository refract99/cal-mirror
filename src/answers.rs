//! Invitations that Google owns: Google put them on the owner's calendar, the owner
//! answers on the hub, and Google tells the organizer. No mail is ever sent from here.
use crate::adapters::AErr;
use crate::db::{self, now, Event, Invitation, Link, Settings, Source};
use crate::engine::Engine;
use crate::ics::{dates, Cal};
use crate::itip::{self, Answer};
use anyhow::Result;
use chrono::{DateTime, Utc};
use sqlx::AnyConnection;

/// Stands in the place of an agent's token for invitations that Google filed itself.
pub const FILED_BY: &str = "google";
const OPEN: &str = "needs-action";

/// An answer Google does not have yet.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Pending {
    pub reply_id: String,
    pub event_id: String,
    /// Start of the occurrence answered, or nothing for the whole event.
    pub slot: Option<i64>,
    pub status: String,
    pub was: String,
    pub next_at: Option<i64>,
}

impl Pending {
    fn at(&self) -> Option<DateTime<Utc>> {
        self.slot.and_then(|s| DateTime::from_timestamp(s, 0))
    }
}

/// What a new version from Google means for the owner's answers.
#[derive(Default)]
pub struct Merged {
    /// Given in Google Calendar itself.
    pub made_there: Vec<Answer>,
    /// Waiting answers that no longer count.
    pub dropped: Vec<String>,
}

fn status(cal: &Cal, slot: Option<DateTime<Utc>>, who: &str) -> Option<String> {
    cal.at(slot).or(cal.main()).and_then(|c| c.partstat(who))
}

/// Compare the answers in `new`, as read from Google, with the known ones in `old`, and leave in
/// `new` what counts: answers still on their way to Google stand, everything else is Google's.
pub fn merge(old: &Cal, new: &mut Cal, who: &str, waiting: &[Pending]) -> Merged {
    let mut out = Merged::default();
    let Some(main) = status(new, None, who) else { return out };
    let before = status(old, None, who);
    let moved = main == OPEN && old.time_fp() != new.time_fp();
    let stands = |p: &Pending, there: &str| there == p.was || there == p.status;
    let whole = waiting.iter().find(|p| p.slot.is_none() && !moved && stands(p, &main));
    let single: Vec<&Pending> = waiting
        .iter()
        .filter(|p| p.slot.is_some() && !moved)
        .filter(|p| status(new, p.at(), who).is_some_and(|s| stands(p, &s) || whole.is_some_and(|w| stands(w, &s))))
        .collect();
    out.dropped = waiting
        .iter()
        .filter(|p| !whole.is_some_and(|w| w.reply_id == p.reply_id) && !single.iter().any(|s| s.reply_id == p.reply_id))
        .map(|p| p.reply_id.clone())
        .collect();
    let all = whole.is_none() && main != OPEN && before.as_ref().is_some_and(|b| *b != main);
    if all {
        out.made_there.push(Answer { slot: None, status: main.clone() });
    }
    let slots: Vec<DateTime<Utc>> = new.overrides().filter_map(|o| o.rid()).map(|r| r.utc()).collect();
    for t in slots {
        let (there, known) = (status(new, Some(t), who), status(old, Some(t), who));
        let keep = match single.iter().find(|p| p.at() == Some(t)) {
            Some(p) => Some(p.status.clone()),
            None => whole.map(|w| old.at(Some(t)).and_then(|o| o.partstat(who)).unwrap_or(w.status.clone())),
        };
        if let Some(s) = keep {
            itip::ensure_attendee(new.at_mut(Some(t)).unwrap(), who, &s);
        } else if let Some(s) = there.filter(|s| s != OPEN && known.as_ref().is_some_and(|k| k != s) && !(all && *s == main)) {
            out.made_there.push(Answer { slot: Some(t), status: s });
        }
    }
    if let (Some(w), Some(m)) = (whole, new.master_mut()) {
        itip::ensure_attendee(m, who, &w.status);
    }
    for p in single {
        let Some(t) = p.at().filter(|t| new.at(Some(*t)).is_none()) else { continue };
        if new.master().is_some_and(|m| dates(m, "EXDATE").contains(&t)) {
            continue;
        }
        if let Some(mut o) = itip::occurrence(new, t) {
            itip::ensure_attendee(&mut o, who, &p.status);
            new.0.comps.push(o);
        }
    }
    out
}

/// Answering a series leaves occurrences alone that were answered on their own before.
pub fn keep_own_answers(old: &Cal, doc: &mut Cal, who: &str, answers: &[Answer]) {
    if !answers.iter().any(|a| a.slot.is_none()) {
        return;
    }
    let base = status(old, None, who);
    for o in old.overrides() {
        let (slot, st) = (o.rid().map(|r| r.utc()), o.partstat(who));
        if st == base || answers.iter().any(|a| a.slot == slot) {
            continue;
        }
        if let (Some(c), Some(st)) = (doc.at_mut(slot), st) {
            itip::ensure_attendee(c, who, &st);
        }
    }
}

/// The owner's answers on a hub copy, as part of its identity.
pub fn own_statuses(cal: &Cal, who: &str) -> String {
    let main = status(cal, None, who).unwrap_or_default();
    let mut v: Vec<String> = cal
        .overrides()
        .filter_map(|o| Some((o.rid()?.utc().timestamp(), o.partstat(who).unwrap_or_default())))
        .filter(|(_, s)| *s != main)
        .map(|(t, s)| format!(";{t}={s}"))
        .collect();
    v.sort();
    format!("{main}{}", v.concat())
}

fn state(doc: &Cal, who: &str) -> &'static str {
    if status(doc, None, who).is_none_or(|s| s == OPEN) {
        "awaiting"
    } else {
        "answered"
    }
}

async fn write_reply(c: &mut AnyConnection, id: &str, i: &Invitation, ev: &Event, a: &Answer, app: &str, sent: bool) -> Result<()> {
    let at = now();
    sqlx::query("INSERT INTO replies (id, invitation_id, event_summary, answer, from_identity, answered_on, created_at, sent_at, delivery) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(id).bind(&i.id).bind(&ev.summary).bind(itip::word(&a.status)).bind(&i.invited_identity).bind(app).bind(at).bind(sent.then_some(at))
        .bind(if sent { "sent" } else { "queued" })
        .execute(c).await?;
    Ok(())
}

/// Forget a waiting answer. One that was reported as failed stays in the list of replies.
async fn drop_answer(c: &mut AnyConnection, reply_id: &str) -> Result<()> {
    sqlx::query("DELETE FROM google_answers WHERE reply_id = $1").bind(reply_id).execute(&mut *c).await?;
    sqlx::query("DELETE FROM replies WHERE id = $1 AND delivery IN ('queued', 'failed_retrying')").bind(reply_id).execute(c).await?;
    Ok(())
}

/// Bring the invitation of a booking in line with the version just read from Google.
pub async fn record(c: &mut AnyConnection, ev: &Event, doc: &Cal, who: Option<&str>, known: Option<Invitation>, m: &Merged) -> Result<()> {
    for id in &m.dropped {
        drop_answer(c, id).await?;
    }
    let Some(who) = who else {
        // The owner is no longer a guest, so there is nothing to answer.
        if known.is_some() {
            forget(c, &ev.id).await?;
            sqlx::query("DELETE FROM invitations WHERE event_id = $1").bind(&ev.id).execute(c).await?;
        }
        return Ok(());
    };
    let st = state(doc, who);
    let i = match known {
        Some(mut i) => {
            sqlx::query("UPDATE invitations SET state = $1, invited_identity = $2 WHERE id = $3").bind(st).bind(who).bind(&i.id).execute(&mut *c).await?;
            i.invited_identity = who.into();
            i
        }
        None => {
            let i = Invitation {
                id: db::new_id(),
                event_id: ev.id.clone(),
                message_id: String::new(),
                invited_identity: who.into(),
                filed_by_token_id: FILED_BY.into(),
                filed_at: now(),
                sequence: 0,
                state: st.into(),
            };
            db::save_invitation(c, &i).await?;
            i
        }
    };
    for a in &m.made_there {
        write_reply(c, &db::new_id(), &i, ev, a, "Google Calendar", true).await?;
    }
    Ok(())
}

/// Drop everything still waiting for an event.
pub async fn forget(c: &mut AnyConnection, event: &str) -> Result<()> {
    let ids: Vec<(String,)> = sqlx::query_as("SELECT reply_id FROM google_answers WHERE event_id = $1").bind(event).fetch_all(&mut *c).await?;
    for (id,) in ids {
        drop_answer(c, &id).await?;
    }
    Ok(())
}

/// Store the owner's answers from the hub, to be given to Google. `old` is the event before them.
pub async fn queue(c: &mut AnyConnection, ev: &Event, i: &Invitation, old: &Cal, doc: &Cal, answers: &[Answer], app: &str) -> Result<()> {
    for a in answers {
        let slot = a.slot.map(|t| t.timestamp());
        let mut was = status(old, a.slot, &i.invited_identity).unwrap_or(OPEN.into());
        // A newer answer takes the place of one that Google never got.
        for p in waiting(c, &ev.id).await? {
            if p.slot == slot {
                was = p.was.clone();
            }
            if p.slot == slot || slot.is_none() {
                drop_answer(c, &p.reply_id).await?;
            }
        }
        let id = db::new_id();
        write_reply(c, &id, i, ev, a, app, false).await?;
        sqlx::query("INSERT INTO google_answers (reply_id, event_id, slot, status, was, next_at) VALUES ($1,$2,$3,$4,$5,$6)")
            .bind(&id)
            .bind(&ev.id)
            .bind(slot)
            .bind(&a.status)
            .bind(&was)
            .bind(now())
            .execute(&mut *c)
            .await?;
    }
    sqlx::query("UPDATE invitations SET state = $1 WHERE id = $2").bind(state(doc, &i.invited_identity)).bind(&i.id).execute(c).await?;
    Ok(())
}

pub async fn waiting(c: &mut AnyConnection, event: &str) -> Result<Vec<Pending>> {
    Ok(sqlx::query_as("SELECT * FROM google_answers WHERE event_id = $1 ORDER BY reply_id").bind(event).fetch_all(c).await?)
}

impl Engine {
    /// Give Google the answers that are due.
    pub async fn answer_due(&self) -> Result<()> {
        if Settings::load(&self.db).await?.paused {
            return Ok(());
        }
        let due: Vec<(String,)> =
            sqlx::query_as("SELECT reply_id FROM google_answers WHERE next_at <= $1 ORDER BY reply_id").bind(now()).fetch_all(&self.db.pool).await?;
        for (id,) in due {
            self.answer_one(&id).await?;
        }
        Ok(())
    }

    async fn answer_one(&self, id: &str) -> Result<()> {
        // Held throughout, so that no poll and no newer answer comes in between.
        let _g = self.lock.lock().await;
        let mut c = self.db.pool.acquire().await?;
        let Some(p) = sqlx::query_as::<_, Pending>("SELECT * FROM google_answers WHERE reply_id = $1").bind(id).fetch_optional(&mut *c).await? else {
            return Ok(());
        };
        // Answers to one event go in the order they were given.
        if waiting(&mut c, &p.event_id).await?.iter().any(|o| o.next_at.is_some() && o.reply_id < p.reply_id) {
            return Ok(());
        }
        drop(c);
        let Some((ev, link, src)) = self.at_google(&p.event_id).await? else {
            let mut tx = self.db.pool.begin().await?;
            forget(&mut tx, &p.event_id).await?;
            return Ok(tx.commit().await?);
        };
        if src.paused == 1 || self.limited(&src.id) {
            return Ok(());
        }
        match self.tell_google(&src, &ev, link, &p).await {
            Ok(None) => Ok(()),
            Ok(Some(wrote)) => {
                self.delivered(&src, &ev, &p).await?;
                if wrote {
                    // Take over what Google made of it now, so that the next poll has nothing to report.
                    // If this fails the poll does it: the answers agree, so nothing follows from it either.
                    if let Err(e) = self.reread(&src, &p.event_id).await {
                        tracing::debug!(error = %e, "answered event not read again");
                    }
                }
                Ok(())
            }
            Err(e) => {
                self.note_limit(&src.id, &e);
                self.unanswered(&ev, &p, &e).await
            }
        }
    }

    async fn at_google(&self, event: &str) -> Result<Option<(Event, Link, Source)>> {
        let Some(ev) = self.db.event(event).await?.filter(|e| e.deleted == 0) else { return Ok(None) };
        let Some(link) = self.db.links(&ev.id).await?.into_iter().find(|l| l.kind == "original") else { return Ok(None) };
        let Some(src) = self.db.source(&link.source_id).await?.filter(|s| s.is_outside()) else { return Ok(None) };
        Ok(Some((ev, link, src)))
    }

    /// `None` when the answer no longer counts, otherwise whether it had to be written: after a lost
    /// connection or a crash Google may have it already.
    async fn tell_google(&self, src: &Source, ev: &Event, link: Link, p: &Pending) -> Result<Option<bool>, AErr> {
        let local = |e: anyhow::Error| AErr::Other(e.to_string());
        let a = self.adapter(src).await?;
        let id = link.remote_id.clone();
        let Some(r) = a.get(&id).await? else { return Err(AErr::Other("the event is no longer on Google".into())) };
        let Some(who) = r.invited.clone() else { return Err(AErr::Other("Google no longer lists you as a guest".into())) };
        let there = status(&r.cal, p.at(), &who);
        if r.version != link.remote_version {
            // Changed since the last poll, perhaps by the owner answering there. That comes first.
            self.known(src, link, r, false, false).await.map_err(local)?;
            let mut c = self.db.pool.acquire().await.map_err(|e| local(e.into()))?;
            if !waiting(&mut c, &ev.id).await.map_err(local)?.iter().any(|w| w.reply_id == p.reply_id) {
                return Ok(None);
            }
        }
        if there.as_ref() == Some(&p.status) {
            return Ok(Some(false));
        }
        a.respond(&id, p.at(), &p.status).await?;
        self.metrics.writes.inc();
        Ok(Some(true))
    }

    async fn delivered(&self, src: &Source, ev: &Event, p: &Pending) -> Result<()> {
        let at = now();
        let mut tx = self.db.pool.begin().await?;
        sqlx::query("DELETE FROM google_answers WHERE reply_id = $1").bind(&p.reply_id).execute(&mut *tx).await?;
        if p.slot.is_none() {
            sqlx::query("UPDATE google_answers SET was = $1 WHERE event_id = $2").bind(&p.status).bind(&ev.id).execute(&mut *tx).await?;
        }
        sqlx::query("UPDATE replies SET delivery = 'sent', sent_at = $1, attempts = attempts + 1, last_error = '' WHERE id = $2")
            .bind(at)
            .bind(&p.reply_id)
            .execute(&mut *tx)
            .await?;
        // A listing read before this moment shows the old answer.
        sqlx::query("UPDATE links SET last_written_at = $1 WHERE event_id = $2 AND kind = 'original'").bind(at).bind(&ev.id).execute(&mut *tx).await?;
        let from: String = sqlx::query_scalar("SELECT from_identity FROM replies WHERE id = $1").bind(&p.reply_id).fetch_one(&mut *tx).await?;
        db::log(&mut tx, "Reply sent", &ev.summary, &format!("{}, from {from}", itip::word(&p.status)), "info", &src.id).await?;
        Ok(tx.commit().await?)
    }

    async fn unanswered(&self, ev: &Event, p: &Pending, e: &AErr) -> Result<()> {
        let mut tx = self.db.pool.begin().await?;
        let tried: i64 = sqlx::query_scalar("SELECT attempts FROM replies WHERE id = $1").bind(&p.reply_id).fetch_one(&mut *tx).await?;
        let wait = crate::mail::RETRY.get(tried as usize);
        let text: String = e.to_string().chars().take(300).collect();
        sqlx::query("UPDATE google_answers SET next_at = $1 WHERE reply_id = $2")
            .bind(wait.map(|m| now() + m * 60))
            .bind(&p.reply_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE replies SET delivery = $1, attempts = attempts + 1, last_error = $2 WHERE id = $3")
            .bind(if wait.is_some() { "failed_retrying" } else { "failed" })
            .bind(&text)
            .bind(&p.reply_id)
            .execute(&mut *tx)
            .await?;
        if wait.is_none() {
            db::log(&mut tx, "Reply failed", &ev.summary, &text, "error", "").await?;
        }
        tracing::warn!(attempt = tried + 1, error = text, "answer not given to Google");
        Ok(tx.commit().await?)
    }

    async fn reread(&self, src: &Source, event: &str) -> Result<()> {
        let Some((_, link, _)) = self.at_google(event).await? else { return Ok(()) };
        if let Some(r) = self.adapter(src).await?.get(&link.remote_id).await? {
            self.known(src, link, r, false, true).await?;
        }
        Ok(())
    }
}
