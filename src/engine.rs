//! The reconciler: takes what adapters and agents report, and brings every counterpart in line.
use crate::adapters::{AErr, ARes, Adapter, Change, Factory, Marker, Remote};
use crate::answers;
use crate::call::{self, Call, CALL};
use crate::config::Config;
use crate::db::{self, now, Db, Event, Invitation, Link, Mail, Settings, Source};
use crate::guests;
use crate::ics::{Cal, Comp, Prop, RULE, SLOT};
use crate::itip::{self, Answer};
use crate::rules::{self, Facts};
use crate::titles::{self, Found, TitleRule};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

#[derive(Default)]
pub struct Mem {
    adapters: HashMap<String, (Source, Instant, Arc<dyn Adapter>)>,
    /// Providers that asked for a pause, and until when.
    pub not_before: HashMap<String, Instant>,
    /// Sources whose last listing lost most events; a second such listing is believed.
    suspicious: HashSet<String>,
    pub polling: HashSet<String>,
    pub next_poll: HashMap<String, Instant>,
    /// (done, total) of a running full comparison.
    pub comparing: Option<(usize, usize)>,
}

pub struct Engine {
    pub db: Db,
    pub cfg: Arc<Config>,
    pub factory: Factory,
    /// Held while one event is brought in line, so that every trigger sees settled state.
    pub lock: Mutex<()>,
    pub mem: std::sync::Mutex<Mem>,
    pub metrics: crate::metrics::Metrics,
}

enum Want {
    Have(Box<Cal>),
    Gone,
    /// Leave whatever is there.
    Keep,
}

/// How a counterpart is compared with what should be there.
fn compare(origin: &str, kind: &str, cal: &Cal) -> String {
    match (kind, origin) {
        ("hold", _) => cal.full_fp(),
        (_, o) if o.starts_with("customer:") => cal.full_fp(),
        _ => cal.core_fp(),
    }
}

/// Reduce a customer event to its copy level before anything is stored.
pub fn sanitize(src: &Source, cal: &Cal) -> Cal {
    let keep: &[&str] = match src.copy_level.as_str() {
        "full" => &["SUMMARY", "DESCRIPTION", "LOCATION", CALL, guests::DECLINED],
        "time_title" if src.include_call == 1 => &["SUMMARY", CALL, guests::DECLINED],
        "time_title" => &["SUMMARY", guests::DECLINED],
        _ => &[],
    };
    let mut out = Cal::new();
    for e in cal.events() {
        let mut n = Comp::new("VEVENT");
        n.props = e
            .props
            .iter()
            .filter(|p| {
                keep.contains(&p.name.as_str())
                    || matches!(
                        p.name.as_str(),
                        "UID" | "DTSTART" | "DTEND" | "DURATION" | "RRULE" | "RDATE" | "EXDATE" | "RECURRENCE-ID" | "TRANSP" | "STATUS" | SLOT | RULE
                    )
            })
            .cloned()
            .collect();
        if keep.is_empty() {
            n.set("SUMMARY", &src.name);
        }
        out.0.comps.push(n);
    }
    out
}

/// Where an event stands when several calendars hold the same meeting: the lowest one is shown.
fn rank(ev: &Event, sources: &[Source]) -> usize {
    match ev.origin.as_str() {
        "hub" | "invitation" => 0,
        "google" => 1,
        _ => 2 + sources.iter().position(|s| s.id == ev.owner_source_id).unwrap_or(sources.len()),
    }
}

/// What a source reports, from its first day on.
fn within(src: &Source, cal: Cal) -> Option<Cal> {
    match src.first_day().filter(|_| !src.is_hub()) {
        Some(d) => cal.from_day(d),
        None => Some(cal),
    }
}

/// The hub's version of an event owned elsewhere. Guests become text: real ATTENDEE lines would
/// make calendar servers and apps treat the copy as a meeting to manage. Only for an invitation
/// (`who` is the address invited) do the organizer and the owner stay, so that apps offer an answer.
/// `lent` is the call information of the same meeting elsewhere, for an event that has none.
fn copy_of(cal: &Cal, uid: &str, who: Option<&str>, lent: Option<&Call>) -> Cal {
    let mut out = Cal::new();
    for e in cal.events() {
        let mut n = Comp::new("VEVENT");
        n.props = e
            .props
            .iter()
            .filter(|p| {
                matches!(
                    p.name.as_str(),
                    "SUMMARY" | "LOCATION" | "DTSTART" | "DTEND" | "DURATION" | "RRULE" | "RDATE" | "EXDATE" | "RECURRENCE-ID" | "TRANSP" | "STATUS"
                )
            })
            .cloned()
            .collect();
        n.set("UID", uid);
        n.set("DTSTAMP", "19700101T000000Z");
        if e.prop(guests::DECLINED).is_some() && !e.text("SUMMARY").starts_with(guests::PREFIX) {
            n.set("SUMMARY", &format!("{}{}", guests::PREFIX, e.text("SUMMARY")));
        }
        let mut text = e.text("DESCRIPTION").trim().to_string();
        if !text.is_empty() {
            n.set("DESCRIPTION", &text);
        }
        let own = call::of(e);
        if let Some(c) = if own.is_empty() { lent } else { Some(&own) } {
            c.put_on(&mut n);
            text = n.text("DESCRIPTION").to_string();
        }
        let guests: Vec<String> = e.all("ATTENDEE").map(guests::line).collect();
        if !guests.is_empty() {
            let gap = if text.is_empty() { "" } else { "\n\n" };
            n.set("DESCRIPTION", &format!("{text}{gap}Guests: {}", guests.join(", ")));
        }
        if let Some(me) = who.and_then(|w| e.attendee(w)) {
            n.props.extend(e.prop("ORGANIZER").cloned());
            let mut me = me.clone();
            me.params.retain(|(k, _)| k != guests::ANSWER);
            n.props.push(me.clone());
            itip::ensure_attendee(&mut n, &me.address(), &e.partstat(&me.address()).unwrap_or_default());
        }
        out.0.comps.push(n);
    }
    out
}

/// Add category, marker, and the owner's reminders and app properties from the version on the hub.
fn dress(mut want: Cal, on_hub: Option<&Cal>, category: &str, origin: &str, link: &str) -> Cal {
    for e in want.events_mut() {
        let slot = e.rid().map(|r| r.utc());
        if let Some(old) = on_hub.and_then(|h| h.at(slot).or(h.main())) {
            e.comps.retain(|c| c.name != "VALARM");
            e.comps.extend(old.comps.iter().filter(|c| c.name == "VALARM").cloned());
            let mine: Vec<Prop> = old.props.iter().filter(|p| p.name.starts_with("X-MOZ-")).cloned().collect();
            e.props.retain(|p| !p.name.starts_with("X-MOZ-"));
            e.props.extend(mine);
        }
        e.set("X-CALMIRROR-ORIGIN", origin);
        e.set("X-CALMIRROR-LINK", link);
    }
    if !category.is_empty() {
        want.set_category(category);
    }
    want
}

impl Engine {
    pub fn new(db: Db, cfg: Arc<Config>, factory: Factory) -> Self {
        Engine { db, cfg, factory, lock: Mutex::new(()), mem: Default::default(), metrics: Default::default() }
    }

    pub fn identities(&self) -> Vec<String> {
        self.cfg.identities.iter().map(|i| i.address.clone()).collect()
    }

    pub async fn adapter(&self, s: &Source) -> ARes<Arc<dyn Adapter>> {
        {
            let m = self.mem.lock().unwrap();
            if let Some((was, at, a)) = m.adapters.get(&s.id) {
                if was == s && at.elapsed() < Duration::from_secs(60) {
                    return Ok(a.clone());
                }
            }
        }
        let a: Arc<dyn Adapter> = self.factory.build(s).await?.into();
        self.mem.lock().unwrap().adapters.insert(s.id.clone(), (s.clone(), Instant::now(), a.clone()));
        Ok(a)
    }

    pub fn forget_adapter(&self, s: &Source) {
        self.mem.lock().unwrap().adapters.remove(&s.id);
        self.factory.secrets.forget(&s.secret_ref);
    }

    pub fn note_limit(&self, src: &str, e: &AErr) {
        if let AErr::RateLimited(d) = e {
            self.mem.lock().unwrap().not_before.insert(src.into(), Instant::now() + *d);
        }
    }
    pub fn limited(&self, src: &str) -> bool {
        self.mem.lock().unwrap().not_before.get(src).is_some_and(|t| *t > Instant::now())
    }

    fn writable(&self, set: &Settings, s: &Source) -> bool {
        !set.paused && (s.paused == 0 || s.removing == 1) && !self.limited(&s.id)
    }

    /// Refresh the columns that are derived from the document.
    pub fn fill(ev: &mut Event, cal: &Cal, who: Option<&str>) {
        let (a, z) = cal.span();
        ev.uid = cal.uid();
        ev.summary = cal.summary();
        ev.starts_at = a;
        ev.ends_at = z;
        ev.all_day = cal.all_day() as i64;
        ev.is_series = cal.is_series() as i64;
        ev.organizer = cal.organizer();
        ev.owner_status = who.and_then(|w| cal.main().and_then(|m| m.partstat(w))).unwrap_or_default();
        ev.ics = cal.to_ics();
        ev.updated_at = now();
        ev.dirty = 1;
        ev.retry_at = 0;
        ev.attempts = 0;
    }

    pub fn new_event(origin: &str, owner: &str, cal: &Cal, who: Option<&str>) -> Event {
        let mut e = Event {
            id: db::new_id(),
            origin: origin.into(),
            owner_source_id: owner.into(),
            uid: String::new(),
            recurrence_id: String::new(),
            summary: String::new(),
            starts_at: 0,
            ends_at: 0,
            all_day: 0,
            category: String::new(),
            owner_status: String::new(),
            organizer: String::new(),
            is_series: 0,
            updated_at: 0,
            ics: String::new(),
            organised: String::new(),
            deleted: 0,
            dirty: 1,
            retry_at: 0,
            attempts: 0,
            hidden: 0,
            given: String::new(),
            call_added: String::new(),
        };
        Self::fill(&mut e, cal, who);
        if cal.master().is_none() {
            e.recurrence_id = cal.main().and_then(|m| m.rid()).map(|r| r.value()).unwrap_or_default();
        }
        e
    }

    pub fn doc(ev: &Event) -> Cal {
        Cal::parse(&ev.ics).map(Cal::normalize).unwrap_or_default()
    }

    pub async fn categorise(&self, cal: &Cal, invited: &str) -> Result<String> {
        Ok(rules::category(&self.db.rules().await?, &self.db.signatures().await?, &Facts { cal, invited }))
    }

    // ---- What a source reports ------------------------------------------------------------

    /// Take in one change. `listed_at` is when the listing was read, `first` marks the first
    /// complete reading of a source: what it holds then is taken as it is, and nobody is mailed.
    pub async fn ingest(&self, src: &Source, change: Change, listed_at: i64, first: bool, force: bool) -> Result<u32> {
        let _g = self.lock.lock().await;
        let mut change = change;
        let id = match &change {
            Change::Upsert(r) => r.id.clone(),
            Change::Removed(i) => i.clone(),
        };
        let mut link = self.db.link_by_remote(&src.id, &id).await?;
        // We wrote this item after the listing was read, so the listing is out of date.
        if link.as_ref().is_some_and(|l| l.last_written_at >= listed_at) && src.kind != "feed" {
            let fresh = match self.adapter(src).await {
                Ok(a) => a.get(&id).await,
                Err(e) => Err(e),
            };
            change = match fresh {
                Ok(Some(r)) => Change::Upsert(Box::new(r)),
                Ok(None) => Change::Removed(id.clone()),
                Err(e) => anyhow::bail!("{e}"),
            };
        }
        let r = match change {
            Change::Removed(_) => {
                let Some(l) = link else { return Ok(0) };
                return self.lost(src, l).await;
            }
            Change::Upsert(r) => *r,
        };
        if link.is_none() {
            if let Some(m) = &r.marker {
                match self.db.link(&m.link).await? {
                    Some(mut l) if l.source_id == src.id && l.remote_id.starts_with("pending-") => {
                        l.remote_id = r.id.clone();
                        self.db.save_link(&l).await?;
                        link = Some(l);
                    }
                    known => {
                        if let Some(n) = self.stray(src, &r, known).await? {
                            return Ok(n);
                        }
                    }
                }
            }
        }
        match link {
            Some(l) => {
                if !force && !r.version.is_empty() && l.remote_version == r.version {
                    return Ok(0);
                }
                self.known(src, l, r, first, false).await
            }
            None => self.unknown(src, r, first).await,
        }
    }

    /// Something that carries our marker but is not what its link points to.
    /// `None` means: treat it as an ordinary event.
    async fn stray(&self, src: &Source, r: &Remote, known: Option<Link>) -> Result<Option<u32>> {
        if src.is_hub() {
            // The owner may have duplicated a copy; only an item we created ourselves is ours to delete.
            let ours = r.cal.uid().ends_with("@cal-mirror") && known.is_none();
            if !ours {
                return Ok(None);
            }
        } else if !src.writes_holds() {
            return Ok(Some(0));
        }
        if !self.writable(&Settings::load(&self.db).await?, src) {
            return Ok(Some(0));
        }
        let a = self.adapter(src).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        a.delete(&r.id).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        self.db
            .log(
                "Stray copy removed",
                &if src.is_hub() { r.cal.summary() } else { String::new() },
                &format!("No longer linked to an event, on {}", src.name),
                "info",
                &src.id,
            )
            .await?;
        Ok(Some(1))
    }

    async fn lost(&self, src: &Source, mut l: Link) -> Result<u32> {
        let Some(ev) = self.db.event(&l.event_id).await? else {
            self.db.delete_link(&l.id).await?;
            return Ok(0);
        };
        if l.kind == "original" {
            if ev.origin == "invitation" {
                sqlx::query("UPDATE invitations SET state = 'removed' WHERE event_id = $1 AND state = 'awaiting'").bind(&ev.id).execute(&self.db.pool).await?;
            }
            let what = if src.is_hub() {
                "Event deleted on hub"
            } else if ev.origin == "google" {
                "Booking cancelled"
            } else {
                "Customer event removed"
            };
            self.db.log(what, &ev.summary, &format!("Gone from {}", src.name), "info", &src.id).await?;
            return self.drop_event(ev, &l.id).await;
        }
        l.remote_fp = String::new();
        l.remote_version = String::new();
        self.db.save_link(&l).await?;
        self.reconcile_locked(&ev.id).await
    }

    /// The event is gone at its owner: forget the link `original` to it and remove every counterpart.
    pub async fn drop_event(&self, mut ev: Event, original: &str) -> Result<u32> {
        ev.deleted = 1;
        ev.dirty = 1;
        ev.retry_at = 0;
        // Free the UID: the same event may come back while its counterparts wait to be removed.
        ev.recurrence_id = format!("deleted-{}", ev.id);
        let mut tx = self.db.pool.begin().await?;
        db::save_event(&mut tx, &ev).await?;
        sqlx::query("DELETE FROM links WHERE id = $1").bind(original).execute(&mut *tx).await?;
        if ev.origin == "google" {
            answers::forget(&mut tx, &ev.id).await?;
            sqlx::query("UPDATE invitations SET state = 'cancelled' WHERE event_id = $1").bind(&ev.id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        self.reconcile_locked(&ev.id).await
    }

    /// `quiet`: the change is our own, so answers in it are not reported.
    pub async fn known(&self, src: &Source, mut l: Link, r: Remote, first: bool, quiet: bool) -> Result<u32> {
        let Some(mut ev) = self.db.event(&l.event_id).await? else { return Ok(0) };
        let cal = r.cal.clone().normalize();
        let changed_there = l.remote_version != r.version;
        l.remote_version = r.version.clone();
        if l.kind == "hold" {
            l.remote_fp = compare(&ev.origin, "hold", &cal);
            self.db.save_link(&l).await?;
            return self.reconcile_locked(&ev.id).await;
        }
        if src.is_hub() && ev.origin != "hub" {
            l.remote_fp = compare(&ev.origin, &l.kind, &cal);
            if changed_there {
                self.absorb(&mut ev, &cal, &l).await?;
            } else {
                self.db.save_link(&l).await?;
            }
            return self.reconcile_locked(&ev.id).await;
        }
        // The owner's own system changed the event.
        let Some(cal) = within(src, cal).filter(|_| !self.unwanted(src, &r, true)) else { return self.drop_event(ev, &l.id).await };
        let mut stored = cal;
        if !src.is_hub() {
            self.note_guests(src, &mut stored, r.invited.as_deref()).await?;
        }
        if src.is_customer() {
            let given;
            (stored, given) = self.take_in(src, stored, r.declined);
            // A category the owner chose stays.
            if ev.category == ev.given {
                ev.category = given.clone();
            }
            ev.given = given;
        }
        let before = Self::doc(&ev);
        let who = r.invited.as_deref();
        let inv = if src.is_outside() { self.db.invitation_of(&ev.id).await? } else { None };
        let mut merged = answers::Merged::default();
        if let (Some(w), Some(_)) = (who, &inv) {
            let waiting = answers::waiting(&mut *self.db.pool.acquire().await?, &ev.id).await?;
            merged = answers::merge(&before, &mut stored, w, &waiting);
            if quiet {
                merged.made_there.clear();
            }
        }
        Self::fill(&mut ev, &stored, who);
        if src.is_hub() {
            ev.category = stored.category();
            // Where an app dropped our mark, what is remembered here stays.
            if let Some(t) = stored.main().and_then(|m| m.get(CALL)) {
                ev.call_added = t.to_string();
            }
        }
        if first && ev.origin == "hub" {
            ev.organised = self.baseline(&stored);
        }
        let mut tx = self.db.pool.begin().await?;
        db::save_event(&mut tx, &ev).await?;
        db::save_link(&mut tx, &l).await?;
        if src.is_outside() {
            answers::record(&mut tx, &ev, &stored, who, inv, &merged).await?;
        }
        tx.commit().await?;
        // Read again because the source's settings changed: that is not the customer's doing.
        if !src.is_hub() && changed_there && before.full_fp() != stored.full_fp() {
            self.db
                .log(
                    if ev.origin == "google" { "Booking changed" } else { "Customer event changed" },
                    &ev.summary,
                    &format!("On {}", src.name),
                    "info",
                    &src.id,
                )
                .await?;
        }
        self.reconcile_locked(&ev.id).await
    }

    /// A customer's event as it is stored, and its category. The rules see the title before the copy
    /// level drops it.
    fn take_in(&self, src: &Source, mut cal: Cal, declined: bool) -> (Cal, String) {
        // Read before the copy level drops the texts it may stand in.
        for c in cal.events_mut() {
            let call = call::of(c).text();
            c.remove(CALL);
            if !call.is_empty() {
                c.set(CALL, &call);
            }
        }
        let mut me = self.identities();
        me.push(src.account.to_lowercase());
        let category = titles::judge(src, &mut cal, |c| {
            let said = |s: &[&str]| me.iter().filter_map(|a| c.partstat(a)).any(|p| s.contains(&p.as_str()));
            said(&["declined"]) || (declined && !said(&["accepted", "tentative"]))
        });
        (sanitize(src, &cal), category)
    }

    /// Note whether all guests have declined, while they are still known.
    async fn note_guests(&self, src: &Source, cal: &mut Cal, invited: Option<&str>) -> Result<()> {
        let mut me = self.identities();
        me.extend([src.account.to_lowercase(), invited.unwrap_or("").to_lowercase()]);
        let tools: Vec<String> =
            self.db.signatures().await?.into_iter().filter(|s| s.match_field == "organizer").map(|s| s.pattern.trim().to_lowercase()).collect();
        guests::note_declined(cal, &me, &tools);
        Ok(())
    }

    /// Call information for an event that has none, from the same meeting on a customer's calendar.
    /// `kin` are the other events with this UID.
    fn lent(ev: &Event, doc: &Cal, kin: &[Event], sources: &[Source]) -> Option<Call> {
        if ev.deleted == 1 || !call::of_main(doc).is_empty() {
            return None;
        }
        let mut list: Vec<&Event> = kin.iter().filter(|k| k.id != ev.id && k.origin.starts_with("customer:")).collect();
        list.retain(|k| sources.iter().any(|s| s.id == k.owner_source_id && s.removing == 0));
        list.sort_by_key(|k| rank(k, sources));
        list.into_iter().filter_map(|k| Self::doc(k).shown()).map(|c| call::of_main(&c)).find(|c| !c.is_empty())
    }

    /// The upcoming events on the customer's calendar that each of `rules` matches, read afresh and
    /// not stored.
    pub async fn title_matches(&self, src: &Source, rules: &[TitleRule]) -> ARes<Vec<Found>> {
        let mut found: Vec<Found> = rules.iter().map(|r| Found { error: r.regex().err().unwrap_or_default(), ..Default::default() }).collect();
        if found.iter().all(|f| !f.error.is_empty()) {
            return Ok(found);
        }
        if self.limited(&src.id) {
            return Err(AErr::Other("the provider asked to wait; try again later".into()));
        }
        let ch = self.adapter(src).await?.changes_since(None).await.inspect_err(|e| self.note_limit(&src.id, e))?;
        for c in ch.items {
            let Change::Upsert(r) = c else { continue };
            if r.marker.is_some() || self.unwanted(src, &r, false) {
                continue;
            }
            if let Some(cal) = within(src, r.cal.normalize()) {
                titles::collect(rules, &cal, now(), src.copy_level != "time_only", &mut found);
            }
        }
        for f in &mut found {
            f.items.sort_by(|a, b| (a.start, &a.title).cmp(&(b.start, &b.title)));
        }
        Ok(found)
    }

    fn unwanted(&self, src: &Source, r: &Remote, known: bool) -> bool {
        r.skip
            || r.cal.main().is_none_or(|m| m.cancelled() || m.start().is_none())
            || (r.declined && ((src.is_outside() && !(known && r.invited.is_some())) || (src.is_customer() && src.skip_declined == 1)))
    }

    /// What the owner did on the hub to an event owned elsewhere: their answer and category are kept.
    async fn absorb(&self, ev: &mut Event, hub: &Cal, l: &Link) -> Result<()> {
        let inv = self.answerable(ev).await?;
        // Set for an invitation that Google owns: it goes back to Google and not out as mail.
        let guest = inv.as_ref().filter(|_| ev.origin == "google").map(|i| i.invited_identity.as_str());
        let before = Self::doc(ev);
        let kin = if ev.uid.is_empty() { vec![] } else { self.db.events_by_uid(&ev.uid).await? };
        let lent = Self::lent(ev, &before, &kin, &self.db.sources().await?);
        let want = |doc: &Cal| hub_doc(doc, &l.kind, &l.id, guest, lent.as_ref());
        let was_right = l.desired_fp == hub_fp(&l.kind, &want(&before), &ev.category, guest);
        let cat = hub.category();
        if !cat.is_empty() {
            ev.category = cat;
        }
        let mut answers = vec![];
        let mut doc = before.clone();
        if let Some(i) = &inv {
            answers = itip::take_answers(&mut doc, hub, &i.invited_identity);
            if guest.is_some() {
                answers::keep_own_answers(&before, &mut doc, &i.invited_identity, &answers);
            }
            if !answers.is_empty() {
                let organizer = ev.organizer.clone();
                Self::fill(ev, &doc, Some(&i.invited_identity));
                ev.organizer = organizer;
            }
            // Whether an invitation takes time is the owner's own choice, like the answer.
            if ev.origin == "invitation" && take_free(&mut doc, hub) {
                ev.ics = doc.to_ics();
                ev.updated_at = now();
            }
        }
        // The hub has what was just taken over. Moving the target along with it keeps any other
        // edit made at the same time recognisable as one to revert.
        let same_answers = match guest {
            Some(w) => answers::own_statuses(hub, w) == answers::own_statuses(&doc, w),
            None => l.kind != "original" || statuses(hub) == statuses(&doc),
        };
        let desired = if was_right && same_answers { hub_fp(&l.kind, &want(&doc), &ev.category, guest) } else { l.desired_fp.clone() };
        ev.dirty = 1;
        ev.retry_at = 0;
        let set = Settings::load(&self.db).await?;
        let mut tx = self.db.pool.begin().await?;
        if let Some(i) = inv.as_ref().filter(|_| guest.is_some() && !answers.is_empty()) {
            answers::queue(&mut tx, ev, i, &before, &doc, &answers, itip::answered_on(hub)).await?;
        } else if let Some(i) = &inv {
            for a in &answers {
                self.queue_reply(&mut tx, ev, &doc, i, a, itip::answered_on(hub), &set).await?;
            }
            if !answers.is_empty() {
                sqlx::query("UPDATE invitations SET state = 'answered' WHERE id = $1").bind(&i.id).execute(&mut *tx).await?;
            }
        }
        db::save_event(&mut tx, ev).await?;
        sqlx::query("UPDATE links SET remote_version = $1, remote_fp = $2, desired_fp = $3 WHERE id = $4")
            .bind(&l.remote_version)
            .bind(&l.remote_fp)
            .bind(&desired)
            .bind(&l.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The invitation behind an event that someone else owns, if the owner can answer it.
    async fn answerable(&self, ev: &Event) -> Result<Option<Invitation>> {
        if !matches!(ev.origin.as_str(), "invitation" | "google") {
            return Ok(None);
        }
        self.db.invitation_of(&ev.id).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn queue_reply(&self, tx: &mut sqlx::AnyConnection, ev: &Event, doc: &Cal, i: &Invitation, a: &Answer, app: &str, set: &Settings) -> Result<()> {
        let to = doc.organizer();
        if !to.contains('@') {
            return Ok(());
        }
        let from = if set.reply_from_invited { i.invited_identity.clone() } else { self.cfg.identities[0].address.clone() };
        let at = now();
        let Some(ics) = itip::reply(doc, a, &i.invited_identity, at) else { return Ok(()) };
        let word = itip::word(&a.status);
        let rid = db::new_id();
        sqlx::query("INSERT INTO replies (id, invitation_id, event_summary, answer, from_identity, answered_on, created_at, delivery) VALUES ($1,$2,$3,$4,$5,$6,$7,'queued')")
            .bind(&rid).bind(&i.id).bind(&ev.summary).bind(word).bind(&from).bind(app).bind(at).execute(&mut *tx).await?;
        let when = a.slot.map(|s| format!(" on {}", s.with_timezone(&crate::tz::default_tz()).format("%a %-d %b %Y"))).unwrap_or_default();
        db::add_mail(
            tx,
            &Mail {
                id: db::new_id(),
                kind: "reply".into(),
                reply_id: rid,
                sender: from,
                recipient: to,
                subject: format!("{word}: {}{when}", ev.summary),
                body: format!("{} has answered \"{}\"{when}: {}.\n", i.invited_identity, ev.summary, word.to_lowercase()),
                ics: ics.to_ics(),
                method: "REPLY".into(),
                created_at: at,
                attempts: 0,
            },
        )
        .await
    }

    async fn unknown(&self, src: &Source, r: Remote, first: bool) -> Result<u32> {
        let cal = r.cal.clone().normalize();
        if self.unwanted(src, &r, false) || cal.uid().is_empty() {
            return Ok(0);
        }
        let Some(mut cal) = within(src, cal) else { return Ok(0) };
        if !src.is_hub() {
            self.note_guests(src, &mut cal, r.invited.as_deref()).await?;
        }
        let uid = cal.uid();
        let same = self.db.events_by_uid(&uid).await?;
        let mut link = Link {
            id: db::new_id(),
            event_id: String::new(),
            source_id: src.id.clone(),
            remote_id: r.id.clone(),
            remote_version: r.version.clone(),
            kind: "original".into(),
            last_written_at: 0,
            desired_fp: "seen".into(),
            remote_fp: String::new(),
        };
        let mut adopted = None;
        let mut ev = if src.is_hub() {
            if let Some(e) = same.iter().find(|e| e.origin == "hub" || e.origin == "invitation") {
                // Known by UID but at another address, for example after a move between apps.
                if let Some(old) = self.db.links(&e.id).await?.into_iter().find(|l| l.source_id == src.id && l.kind == "original") {
                    if old.remote_id != r.id {
                        sqlx::query("UPDATE links SET remote_id = $1, remote_version = '' WHERE id = $2")
                            .bind(&r.id)
                            .bind(&old.id)
                            .execute(&self.db.pool)
                            .await?;
                    }
                    let l = self.db.link(&old.id).await?.unwrap_or(old);
                    return Box::pin(self.known(src, l, r, first, false)).await;
                }
            }
            match self.adopt(&cal) {
                Some((e, i)) => {
                    adopted = Some(i);
                    e
                }
                None => {
                    let mut e = Self::new_event("hub", &src.id, &cal, None);
                    e.category = cal.category();
                    e.call_added = cal.main().map(|m| m.text(CALL).to_string()).unwrap_or_default();
                    if first {
                        e.organised = self.baseline(&cal);
                    }
                    e
                }
            }
        } else if src.is_outside() {
            if same.iter().any(|e| e.origin == "hub" || e.origin == "invitation") {
                return Ok(0); // the same meeting is already on the hub
            }
            let mut e = Self::new_event("google", &src.id, &cal, r.invited.as_deref());
            e.category = self.categorise(&cal, r.invited.as_deref().unwrap_or("")).await?;
            e
        } else {
            let (cal, given) = self.take_in(src, cal.clone(), r.declined);
            let mut e = Self::new_event(&format!("customer:{}", src.id), &src.id, &cal, None);
            e.category = given.clone();
            e.given = given;
            e
        };
        if same.iter().any(|e| e.origin == ev.origin && e.recurrence_id == ev.recurrence_id) {
            ev.recurrence_id = r.id.clone(); // one UID on two items
        }
        link.event_id = ev.id.clone();
        // Together, or a crash in between leaves an event nobody owns and the next reading adds it again.
        let mut tx = self.db.pool.begin().await?;
        db::save_event(&mut tx, &ev).await?;
        db::save_link(&mut tx, &link).await?;
        if let Some(i) = adopted {
            db::save_invitation(&mut tx, &i).await?;
        }
        if src.is_outside() {
            answers::record(&mut tx, &ev, &cal, r.invited.as_deref(), None, &Default::default()).await?;
        }
        tx.commit().await?;
        self.reconcile_locked(&ev.id).await
    }

    /// An invitation on the hub that the database no longer knows, for example after a restore.
    fn adopt(&self, cal: &Cal) -> Option<(Event, Invitation)> {
        let m = cal.main().filter(|m| m.text("X-CALMIRROR-ORIGIN") == "invitation")?;
        let who = self.identities().into_iter().find(|i| m.attendee(i).is_some())?;
        let mut e = Self::new_event("invitation", "", cal, Some(&who));
        e.category = cal.category();
        let state = if e.owner_status == "needs-action" { "awaiting" } else { "answered" };
        let i = Invitation {
            id: db::new_id(),
            event_id: e.id.clone(),
            message_id: String::new(),
            invited_identity: who,
            filed_by_token_id: String::new(),
            filed_at: now(),
            sequence: m.seq(),
            state: state.into(),
        };
        Some((e, i))
    }

    // ---- Organising -----------------------------------------------------------------------

    fn organised_by(&self, cal: &Cal) -> Option<String> {
        Some(cal.organizer()).filter(|o| self.identities().contains(o))
    }

    fn baseline(&self, cal: &Cal) -> String {
        let cal = &own_text(cal, "");
        if self.organised_by(cal).is_none() {
            return String::new();
        }
        serde_json::json!([cal.main().map_or(0, |m| m.seq()), itip::material(cal), itip::guests(cal, &self.identities())]).to_string()
    }

    /// Mail guests about a meeting the owner organises.
    async fn organise(&self, ev: &mut Event, cal: &Cal, set: &Settings) -> Result<()> {
        let old: Option<(i64, String, Vec<String>)> = serde_json::from_str(&ev.organised).ok();
        let me = self.organised_by(cal);
        if me.is_none() && old.is_none() {
            return Ok(());
        }
        let me = me.unwrap_or_else(|| ev.organizer.clone());
        let gone = ev.deleted == 1 || cal.main().is_none_or(|m| m.cancelled());
        let guests = if gone { vec![] } else { itip::guests(cal, &self.identities()) };
        let mat = itip::material(cal);
        let (seq, old_mat, before) = old.clone().unwrap_or((-1, String::new(), vec![]));
        let own_seq = cal.main().map_or(0, |m| m.seq());
        let changed = mat != old_mat && !before.is_empty();
        let added: Vec<String> = guests.iter().filter(|g| !before.contains(g)).cloned().collect();
        let removed: Vec<String> = before.iter().filter(|g| !guests.contains(g)).cloned().collect();
        if !changed && added.is_empty() && removed.is_empty() {
            return Ok(());
        }
        let next = if before.is_empty() && seq < 0 {
            own_seq
        } else if changed || !removed.is_empty() {
            own_seq.max(seq + 1)
        } else {
            seq.max(own_seq)
        };
        ev.organised = if gone { String::new() } else { serde_json::json!([next, mat, guests]).to_string() };
        let mut tx = self.db.pool.begin().await?;
        let past = ev.ends_at <= now();
        if set.organise && !past && self.identities().contains(&me) {
            let at = now();
            let mail = |to: &str, subject: String, body: String, ics: String, method: &str| Mail {
                id: db::new_id(),
                kind: method.to_lowercase(),
                reply_id: String::new(),
                sender: me.clone(),
                recipient: to.into(),
                subject,
                body,
                ics,
                method: method.into(),
                created_at: at,
                attempts: 0,
            };
            let when = crate::web::when_words(cal);
            let ask = itip::request(cal, next, at).to_ics();
            for g in if changed { &guests } else { &added } {
                let new = !before.contains(g);
                let word = if new { "Invitation" } else { "Updated invitation" };
                db::add_mail(
                    &mut tx,
                    &mail(
                        g,
                        format!("{word}: {}", ev.summary),
                        format!("{word} from {me}\n\n{}\n{when}\n{}\n", ev.summary, cal.main().map_or("", |m| m.text("LOCATION"))),
                        ask.clone(),
                        "REQUEST",
                    ),
                )
                .await?;
            }
            for g in &removed {
                let ics = itip::cancel(cal, next, std::slice::from_ref(g), at).to_ics();
                db::add_mail(
                    &mut tx,
                    &mail(g, format!("Cancelled: {}", ev.summary), format!("{me} has cancelled \"{}\" ({when}).\n", ev.summary), ics, "CANCEL"),
                )
                .await?;
            }
            let n = if changed { guests.len() } else { added.len() };
            if n > 0 {
                db::log(
                    &mut tx,
                    if old.is_none() { "Invitations sent" } else { "Updates sent" },
                    &ev.summary,
                    &format!("To {n} guest{}, from {me}", if n == 1 { "" } else { "s" }),
                    "info",
                    "",
                )
                .await?;
            }
            if !removed.is_empty() {
                db::log(
                    &mut tx,
                    "Cancellations sent",
                    &ev.summary,
                    &format!("To {} guest{}, from {me}", removed.len(), if removed.len() == 1 { "" } else { "s" }),
                    "info",
                    "",
                )
                .await?;
            }
        }
        db::save_event(&mut tx, ev).await?;
        tx.commit().await?;
        Ok(())
    }

    // ---- Bringing counterparts in line ----------------------------------------------------

    pub async fn reconcile(&self, id: &str) -> Result<u32> {
        let _g = self.lock.lock().await;
        self.reconcile_locked(id).await
    }

    /// Bring one event's counterparts in line. Returns the number of writes made. Running it
    /// again without outside changes makes none.
    pub async fn reconcile_locked(&self, id: &str) -> Result<u32> {
        let mut writes = 0;
        let mut trouble: Option<(String, AErr)> = None;
        let mut waiting = false;
        for _round in 0..4 {
            let set = Settings::load(&self.db).await?;
            let Some(mut ev) = self.db.event(id).await? else { return Ok(writes) };
            let sources = self.db.sources().await?;
            let doc = Self::doc(&ev);
            let owner = sources.iter().find(|s| s.id == ev.owner_source_id);
            if ev.deleted == 0 && !ev.owner_source_id.is_empty() && owner.is_none_or(|s| s.removing == 1) && ev.origin != "hub" {
                ev.deleted = 1;
            }
            // Copied before the owner chose a later first day.
            if owner.filter(|s| !s.is_hub()).and_then(Source::first_day).is_some_and(|d| doc.from_day(d).is_none()) {
                ev.deleted = 1;
                sqlx::query("UPDATE invitations SET state = 'cancelled' WHERE event_id = $1").bind(id).execute(&self.db.pool).await?;
            }
            // The same meeting on other calendars. What a better placed one shows is left out here.
            let mut kin = vec![];
            if ev.deleted == 0 && !ev.uid.is_empty() {
                kin = self.db.events_by_uid(&ev.uid).await?;
                kin.retain(|k| {
                    let gone = sources.iter().find(|s| s.id == k.owner_source_id).map_or(k.origin.starts_with("customer:"), |s| s.removing == 1);
                    k.id != ev.id && !gone
                });
            }
            // An event left out by a title rule stays known: it is still on the customer's calendar,
            // so nothing is held beside it there.
            let mut left = doc.shown();
            if ev.origin.starts_with("customer:") {
                for k in kin.iter().filter(|k| rank(k, &sources) < rank(&ev, &sources)) {
                    if let Some(k) = Self::doc(k).shown() {
                        left = left.and_then(|d| d.without(&k));
                    }
                }
            }
            let hidden = left.is_none() as i64;
            if hidden != ev.hidden {
                ev.hidden = hidden;
                sqlx::query("UPDATE events SET hidden = $1 WHERE id = $2").bind(hidden).bind(id).execute(&self.db.pool).await?;
            }
            let shown = left.unwrap_or_default();
            let lent = Self::lent(&ev, &if ev.origin == "hub" { own_text(&doc, &ev.call_added) } else { shown.clone() }, &kin, &sources);
            if ev.origin == "hub" {
                // Guests hear nothing of call information that was only added here.
                let own = own_text(&doc, &ev.call_added);
                self.organise(&mut ev, &own, &set).await?;
            }
            trouble = None;
            waiting = false;
            let mut again = false;
            let links = self.db.links(&ev.id).await?;
            for s in &sources {
                let mut kinds: Vec<(&str, Want)> = vec![];
                if s.is_hub() {
                    if ev.origin == "hub" {
                        kinds.push(("original", Want::Keep));
                    } else {
                        let kind = if ev.origin == "invitation" { "original" } else { "copy" };
                        kinds.push((kind, if ev.deleted == 1 || ev.hidden == 1 { Want::Gone } else { Want::Have(Box::default()) }));
                    }
                } else if s.id != ev.owner_source_id {
                    let link = links.iter().find(|l| l.source_id == s.id && l.kind == "hold");
                    // No hold beside the meeting itself.
                    let mut left = (ev.hidden == 0).then(|| shown.clone());
                    for k in kin.iter().filter(|k| k.owner_source_id == s.id && s.is_customer()) {
                        left = left.and_then(|d| d.without(&Self::doc(k)));
                    }
                    kinds.push(("hold", self.want_hold(&ev, left.as_ref(), &set, s, link).await?));
                }
                for (kind, want) in kinds {
                    let link = links.iter().find(|l| l.source_id == s.id && l.kind == kind).cloned();
                    let r = if s.is_hub() && ev.origin == "hub" {
                        self.own_event(&ev, &doc, s, link, &set, lent.as_ref()).await
                    } else {
                        self.apply(&ev, &shown, s, kind, link, want, &set, lent.as_ref()).await
                    };
                    match r {
                        Ok(Applied::Nothing) => {}
                        Ok(Applied::Wrote) => writes += 1,
                        Ok(Applied::Again) => again = true,
                        Ok(Applied::Waiting) => waiting = true,
                        Err(Fail::Remote(e)) => {
                            self.note_limit(&s.id, &e);
                            if matches!(e, AErr::Conflict) {
                                again = true;
                            }
                            trouble = Some((s.name.clone(), e));
                        }
                        Err(Fail::Local(e)) => return Err(e),
                    }
                }
            }
            if again {
                continue;
            }
            if trouble.is_none() && !waiting && ev.deleted == 1 {
                let left = self.db.links(&ev.id).await?;
                if left.iter().all(|l| l.kind == "original") {
                    let mut tx = self.db.pool.begin().await?;
                    for q in ["DELETE FROM links WHERE event_id = $1", "DELETE FROM hub_edits WHERE event_id = $1", "DELETE FROM events WHERE id = $1"] {
                        sqlx::query(q).bind(&ev.id).execute(&mut *tx).await?;
                    }
                    tx.commit().await?;
                    return Ok(writes);
                }
            }
            break;
        }
        match trouble {
            None if !waiting => {
                sqlx::query("UPDATE events SET dirty = 0, attempts = 0, retry_at = 0 WHERE id = $1").bind(id).execute(&self.db.pool).await?;
            }
            None => {
                sqlx::query("UPDATE events SET dirty = 1, retry_at = $1 WHERE id = $2").bind(now() + 5).bind(id).execute(&self.db.pool).await?;
            }
            Some((name, e)) => {
                let ev = self.db.event(id).await?;
                let n = ev.as_ref().map_or(0, |e| e.attempts) + 1;
                let wait = (5i64 << n.min(9)).min(1800);
                sqlx::query("UPDATE events SET dirty = 1, attempts = $1, retry_at = $2 WHERE id = $3")
                    .bind(n)
                    .bind(now() + wait)
                    .bind(id)
                    .execute(&self.db.pool)
                    .await?;
                if n == 3 {
                    self.db.log("Write failed, retrying", &ev.map(|e| e.summary).unwrap_or_default(), &format!("{name}: {e}"), "warning", "").await?;
                }
                tracing::warn!(target = name, error = %e, attempt = n, "write failed");
            }
        }
        Ok(writes)
    }

    /// `doc` is what the target does not hold itself, or `None` when it holds all of it.
    async fn want_hold(&self, ev: &Event, doc: Option<&Cal>, set: &Settings, target: &Source, link: Option<&Link>) -> Result<Want> {
        if ev.deleted == 1 || !target.writes_holds() || target.removing == 1 || (target.is_outside() && ev.origin == "google") {
            return Ok(Want::Gone);
        }
        let Some(doc) = doc else { return Ok(Want::Gone) };
        // Nothing is written before the owner has seen the account and chosen the calendar, nor
        // before a customer's calendar was read once: it may hold the same meeting.
        if link.is_none() && (target.confirmed == 0 || (target.is_customer() && self.db.state(&target.id).await?.last_success_at.is_none())) {
            return Ok(Want::Keep);
        }
        let who = self.answerable(ev).await?.map(|i| i.invited_identity);
        let free = |status: &str| status == "declined" || (status == "needs-action" && !set.unanswered_block);
        if doc.main().is_none_or(|m| m.cancelled()) || (who.is_some() && free(&ev.owner_status)) || ev.starts_at >= set.horizon() {
            return Ok(Want::Gone);
        }
        if ev.ends_at <= now() && link.is_none() {
            return Ok(Want::Keep);
        }
        let hold = doc.hold("hold@cal-mirror", &set.hold_title, |o| {
            o.is_free()
                || (!set.all_day_block && o.text(RULE) != "BLOCK" && o.start().is_some_and(|s| s.is_date()))
                || who.as_ref().and_then(|w| o.partstat(w)).is_some_and(|s| free(&s))
        });
        if hold.main().is_none() {
            return Ok(Want::Gone);
        }
        Ok(within(target, hold).map_or(Want::Gone, |h| Want::Have(Box::new(h))))
    }

    /// Writes to the owner's own hub event: creating one from a proposal, a category, a guest's answer.
    async fn own_event(&self, ev: &Event, doc: &Cal, hub: &Source, link: Option<Link>, set: &Settings, lent: Option<&Call>) -> Result<Applied, Fail> {
        let Some(mut link) = link else { return Ok(Applied::Nothing) };
        if ev.deleted == 1 {
            return Ok(Applied::Nothing);
        }
        if link.desired_fp.is_empty() {
            if !self.writable(set, hub) {
                return Ok(Applied::Waiting);
            }
            let mut cal = doc.clone();
            cal.set_category(&ev.category);
            let a = self.adapter(hub).await?;
            let (_, v) = a.put(&link.remote_id, &cal, &Marker { kind: "hub".into(), link: link.id.clone() }, None).await?;
            link.remote_version = v;
            link.desired_fp = "seen".into();
            link.last_written_at = now();
            self.db.save_link(&link).await?;
            return Ok(Applied::Wrote);
        }
        let mut edits: Vec<(String, String, String, String, String)> =
            sqlx::query_as("SELECT id, kind, name, slot, value FROM hub_edits WHERE event_id = $1 ORDER BY id")
                .bind(&ev.id)
                .fetch_all(&self.db.pool)
                .await
                .map_err(anyhow::Error::from)?;
        if ev.category.is_empty() && edits.is_empty() {
            let c = self.categorise(doc, "").await?;
            if !c.is_empty() {
                edits.push((String::new(), "category".into(), String::new(), String::new(), c));
            }
        }
        // Written when it changes, not when it is missing: the owner may have removed it.
        let call = lent.map(Call::text).unwrap_or_default();
        let new_call = call != ev.call_added && ev.ends_at > now();
        if edits.is_empty() && !new_call {
            return Ok(Applied::Nothing);
        }
        if !self.writable(set, hub) {
            return Ok(Applied::Waiting);
        }
        let a = self.adapter(hub).await?;
        let Some(cur) = a.get(&link.remote_id).await? else { return Ok(Applied::Nothing) };
        let mut cal = cur.cal.clone();
        for (_, kind, name, slot, value) in &edits {
            if kind == "category" {
                cal.set_category(value);
                continue;
            }
            let slot = slot.parse::<i64>().ok().and_then(|t| chrono::DateTime::from_timestamp(t, 0));
            if let Some(at) = slot.filter(|_| cal.at(slot).is_none()) {
                let made = itip::occurrence(&cal.clone().normalize(), at);
                cal.0.comps.extend(made);
            }
            let whole = slot.is_none();
            for c in cal.events_mut().filter(|c| whole || c.rid().map(|r| r.utc()) == slot) {
                if let Some(p) = c.attendee_mut(name) {
                    p.set_param("PARTSTAT", &value.to_uppercase());
                    p.params.retain(|(k, _)| k != "RSVP");
                }
            }
        }
        if new_call {
            call::take_back(&mut cal, &ev.call_added);
            if let Some(c) = lent.filter(|_| call::of_main(&cal).is_empty()) {
                call::lend(&mut cal, c);
                // Stands on the event itself too, so that a crash after the write loses nothing.
                for e in cal.events_mut() {
                    e.set(CALL, &call);
                }
            }
        }
        let settled = cur.version == link.remote_version;
        let v = if cal == cur.cal {
            cur.version.clone()
        } else {
            a.put(&link.remote_id, &cal, &Marker { kind: "hub".into(), link: link.id.clone() }, Some(&cur.version)).await?.1
        };
        // Whatever else had changed on the hub was read just now, so take it in.
        let mut e = ev.clone();
        Self::fill(&mut e, &cal.clone().normalize(), None);
        e.category = cal.category();
        if new_call {
            e.call_added = call;
        }
        link.remote_version = v;
        link.last_written_at = now();
        // Together: the new version without the new content would hide a change made on the hub.
        let mut tx = self.db.pool.begin().await.map_err(anyhow::Error::from)?;
        db::save_link(&mut tx, &link).await?;
        db::save_event(&mut tx, &e).await?;
        for (id, ..) in edits.iter().filter(|e| !e.0.is_empty()) {
            sqlx::query("DELETE FROM hub_edits WHERE id = $1").bind(id).execute(&mut *tx).await.map_err(anyhow::Error::from)?;
        }
        tx.commit().await.map_err(anyhow::Error::from)?;
        Ok(if settled { Applied::Wrote } else { Applied::Again })
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply(
        &self,
        ev: &Event,
        doc: &Cal,
        s: &Source,
        kind: &str,
        link: Option<Link>,
        want: Want,
        set: &Settings,
        lent: Option<&Call>,
    ) -> Result<Applied, Fail> {
        let want = match want {
            Want::Keep => return Ok(Applied::Nothing),
            Want::Gone => {
                let Some(l) = link else { return Ok(Applied::Nothing) };
                return self.take_away(ev, s, &l, set).await;
            }
            Want::Have(w) => w,
        };
        let fresh = link.is_none();
        let id = link.as_ref().map_or_else(db::new_id, |l| l.id.clone());
        let guest = if kind == "copy" { self.answerable(ev).await?.map(|i| i.invited_identity) } else { None };
        let guest = guest.as_deref();
        let want: Cal = if s.is_hub() { hub_doc(doc, kind, &id, guest, lent) } else { *want };
        let (full, cmp) = (want.full_fp(), compare(&ev.origin, kind, &want));
        let full = if s.is_hub() { hub_fp(kind, &want, &ev.category, guest) } else { full };
        let restore = match (kind, ev.origin.as_str()) {
            ("hold", _) => set.put_back_holds,
            ("copy", "google") => set.revert_bookings,
            _ => true,
        };
        let mut reverting = false;
        if let Some(l) = &link {
            let new_want = l.desired_fp != full;
            let drifted = l.remote_fp != cmp;
            if !(new_want && (drifted || s.is_hub()) || (drifted && restore)) {
                if new_want {
                    // Already as it should be; remember so.
                    let mut l = l.clone();
                    l.desired_fp = full;
                    self.db.save_link(&l).await?;
                }
                return Ok(Applied::Nothing);
            }
            reverting = !new_want && !l.desired_fp.is_empty();
        }
        if !self.writable(set, s) {
            return Ok(Applied::Waiting);
        }
        let a = self.adapter(s).await?;
        let mut l = link.unwrap_or_else(|| Link {
            remote_id: a.new_id(&id),
            id,
            event_id: ev.id.clone(),
            source_id: s.id.clone(),
            remote_version: String::new(),
            kind: kind.into(),
            last_written_at: 0,
            desired_fp: String::new(),
            remote_fp: String::new(),
        });
        let mut on_hub = None;
        if s.is_hub() && !fresh {
            on_hub = a.get(&l.remote_id).await?;
            if let Some(cur) = &on_hub {
                if !l.remote_version.is_empty() && cur.version != l.remote_version {
                    // The owner changed it since the last poll: take that in first.
                    l.remote_version = cur.version.clone();
                    let cal = cur.cal.clone().normalize();
                    l.remote_fp = compare(&ev.origin, kind, &cal);
                    let mut e = ev.clone();
                    self.absorb(&mut e, &cal, &l).await?;
                    return Ok(Applied::Again);
                }
                let cal = cur.cal.clone().normalize();
                if hub_fp(kind, &cal, &cal.category(), guest) == full && compare(&ev.origin, kind, &cal) == cmp && cur.cal.zones_cover() {
                    l.desired_fp = full;
                    l.remote_fp = cmp;
                    self.db.save_link(&l).await?;
                    return Ok(Applied::Nothing);
                }
            }
        }
        // Stored before the write, so that a crash in between leaves a link and no duplicate.
        l.last_written_at = now();
        self.db.save_link(&l).await?;
        let marker = Marker { kind: kind.into(), link: l.id.clone() };
        let out = if s.is_hub() { dress(want, on_hub.as_ref().map(|r| &r.cal), &ev.category, &ev.origin, &l.id) } else { want };
        let version = on_hub.as_ref().map(|r| r.version.clone());
        let (rid, v) = a.put(&l.remote_id, &out, &marker, version.as_deref()).await?;
        self.metrics.writes.inc();
        l.remote_id = rid;
        l.remote_version = v;
        l.desired_fp = full;
        l.remote_fp = cmp;
        l.last_written_at = now();
        self.db.save_link(&l).await?;
        let google = if s.is_outside() { "Google".to_string() } else { s.name.clone() };
        let owner = self.db.source(&ev.owner_source_id).await?.map(|o| o.name).unwrap_or_default();
        let (action, detail) = match (kind, reverting, fresh) {
            ("hold", true, _) => ("Hold restored".into(), format!("Edited or deleted on {google}")),
            ("hold", _, true) => (format!("Hold created on {google}"), format!("Category {} · copied as {}", ev.category, set.hold_title)),
            ("hold", ..) => (format!("Hold updated on {google}"), format!("Category {} · copied as {}", ev.category, set.hold_title)),
            (_, true, _) => (
                "Edit reverted".to_string(),
                if ev.origin == "invitation" {
                    "Changed on the hub; the organizer owns this event".into()
                } else {
                    format!(
                        "Changed on the hub; {} owns this {}",
                        if ev.origin == "google" { "Google" } else { &owner },
                        if ev.origin == "google" { "booking" } else { "event" }
                    )
                },
            ),
            ("copy", _, true) => (
                (if ev.origin == "google" { "Booking copied to hub" } else { "Event copied to hub" }).into(),
                format!("From {owner} · category {}", ev.category),
            ),
            ("copy", ..) => ("Copy updated on hub".into(), format!("From {owner} · category {}", ev.category)),
            // Filing an invitation writes its own row.
            _ => return Ok(Applied::Wrote),
        };
        self.db.log(&action, &ev.summary, &detail, "info", &s.id).await?;
        Ok(Applied::Wrote)
    }

    async fn take_away(&self, ev: &Event, s: &Source, l: &Link, set: &Settings) -> Result<Applied, Fail> {
        if !self.writable(set, s) {
            return Ok(Applied::Waiting);
        }
        let done = match self.adapter(s).await {
            Ok(a) => a.delete(&l.remote_id).await,
            Err(e) => Err(e),
        };
        match done {
            Ok(()) => {}
            // A source being removed whose sign-in no longer works can only be left as it is.
            Err(AErr::Auth(e) | AErr::Other(e)) if s.removing == 1 && ev.attempts >= 3 => {
                self.db.log("Hold left behind", &ev.summary, &format!("{} could not be reached: {e}", s.name), "warning", "").await?;
            }
            Err(e) => return Err(e.into()),
        }
        self.metrics.writes.inc();
        self.db.delete_link(&l.id).await?;
        let place = if s.is_hub() {
            "hub".to_string()
        } else if s.is_outside() {
            "Google".into()
        } else {
            s.name.clone()
        };
        let (what, why) = match (l.kind.as_str(), ev.deleted) {
            ("hold", 1) => ("Hold removed from", "The event is gone"),
            ("hold", _) => ("Hold removed from", "No longer blocks time"),
            ("original", _) => ("Invitation removed from", "Cancelled by the organizer"),
            _ if Self::doc(ev).shown().is_none() => ("Copy removed from", "Left out by a title rule"),
            _ if ev.hidden == 1 => ("Copy removed from", "The same meeting is there already"),
            _ => ("Copy removed from", "The original is gone"),
        };
        self.db.log(&format!("{what} {place}"), &ev.summary, why, "info", &s.id).await?;
        Ok(Applied::Wrote)
    }

    // ---- Polls ----------------------------------------------------------------------------

    /// Read one source and take in what changed. `full` ignores the marker and checks everything.
    pub async fn poll(&self, src: &Source, full: bool) -> Result<u32, AErr> {
        let st = self.db.state(&src.id).await.map_err(other)?;
        let first = st.last_success_at.is_none();
        let marker = if full { None } else { st.sync_marker.clone() };
        let listed_at = now();
        let a = self.adapter(src).await?;
        let ch = match a.changes_since(marker.as_deref()).await {
            Err(AErr::MarkerGone) if marker.is_some() => a.changes_since(None).await?,
            r => r?,
        };
        let mut writes = 0;
        let mut seen = HashSet::new();
        let mut resync = false;
        let total = ch.items.len();
        if let Some(since) = ch.full_since {
            self.check_loss(src, &ch.items, since, listed_at).await?;
        }
        for (n, c) in ch.items.into_iter().enumerate() {
            let id = match &c {
                Change::Upsert(r) => r.id.clone(),
                Change::Removed(i) => i.clone(),
            };
            if src.kind == "m365" && matches!(c, Change::Removed(_)) && self.db.link_by_remote(&src.id, &id).await.map_err(other)?.is_none() {
                // Graph names a removed occurrence without its series, so only a full reading helps.
                resync = marker.is_some();
            }
            if matches!(c, Change::Upsert(_)) {
                seen.insert(id);
            }
            writes += self.ingest(src, c, listed_at, first, ch.full_since.is_some()).await.map_err(other)?;
            if full {
                if let Some(p) = &mut self.mem.lock().unwrap().comparing {
                    *p = (n + 1, total);
                }
            }
        }
        if let Some(since) = ch.full_since {
            for l in self.missing(src, &seen, since, listed_at).await.map_err(other)? {
                writes += self.ingest(src, Change::Removed(l), listed_at, false, true).await.map_err(other)?;
            }
        }
        // Together with the check, so that a change of the source's settings is not passed over.
        let _g = self.lock.lock().await;
        let same = self.db.source(&src.id).await.map_err(other)?.as_ref() == Some(src);
        let next = if resync || !same { None } else { Some(ch.marker) };
        sqlx::query("INSERT INTO source_state (source_id, sync_marker, status) VALUES ($1, $2, 'healthy') ON CONFLICT (source_id) DO UPDATE SET sync_marker = excluded.sync_marker").bind(&src.id).bind(next).execute(&self.db.pool).await.map_err(|e| other(e.into()))?;
        Ok(writes)
    }

    /// Linked items that a complete listing should have shown but did not.
    async fn missing(&self, src: &Source, seen: &HashSet<String>, since: i64, listed_at: i64) -> Result<Vec<String>> {
        let rows: Vec<(String,)> = sqlx::query_as("SELECT l.remote_id FROM links l JOIN events e ON e.id = l.event_id WHERE l.source_id = $1 AND e.ends_at > $2 AND l.last_written_at < $3 AND l.remote_version <> '' AND e.deleted = 0").bind(&src.id).bind(since).bind(listed_at).fetch_all(&self.db.pool).await?;
        Ok(rows.into_iter().map(|r| r.0).filter(|r| !seen.contains(r)).collect())
    }

    /// A listing that suddenly lacks most events is more likely a server fault than a clear-out.
    async fn check_loss(&self, src: &Source, items: &[Change], since: i64, listed_at: i64) -> Result<(), AErr> {
        let seen: HashSet<String> = items.iter().filter_map(|c| if let Change::Upsert(r) = c { Some(r.id.clone()) } else { None }).collect();
        let lost = self.missing(src, &seen, since, listed_at).await.map_err(other)?.len();
        let known: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM links WHERE source_id = $1").bind(&src.id).fetch_one(&self.db.pool).await.map_err(|e| other(e.into()))?;
        let mut m = self.mem.lock().unwrap();
        if known >= 10 && lost as i64 * 2 > known && m.suspicious.insert(src.id.clone()) {
            return Err(AErr::Other(format!("{lost} of {known} events are missing from the listing; waiting for a second reading before removing them")));
        }
        m.suspicious.remove(&src.id);
        Ok(())
    }

    /// Retry events whose last write did not go through or had to wait.
    pub async fn retry_dirty(&self) -> Result<()> {
        let ids: Vec<(String,)> = sqlx::query_as("SELECT id FROM events WHERE dirty = 1 AND retry_at <= $1 ORDER BY retry_at, starts_at LIMIT 200")
            .bind(now())
            .fetch_all(&self.db.pool)
            .await?;
        for (id,) in ids {
            self.reconcile(&id).await?;
        }
        // Sources being removed go once nothing refers to them.
        for s in self.db.sources().await?.into_iter().filter(|s| s.removing == 1) {
            let left: i64 = sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM links l JOIN events e ON e.id = l.event_id WHERE l.source_id = $1) + (SELECT COUNT(*) FROM events WHERE owner_source_id = $1)").bind(&s.id).fetch_one(&self.db.pool).await?;
            if left == 0 {
                for q in ["DELETE FROM links WHERE source_id = $1", "DELETE FROM source_state WHERE source_id = $1", "DELETE FROM sources WHERE id = $1"] {
                    sqlx::query(q).bind(&s.id).execute(&self.db.pool).await?;
                }
                sqlx::query("UPDATE alerts SET closed_at = $1 WHERE source_id = $2 AND closed_at IS NULL")
                    .bind(now())
                    .bind(&s.id)
                    .execute(&self.db.pool)
                    .await?;
                self.db.log("Source removed", "", &format!("{} and everything copied from it", s.name), "info", "").await?;
            }
        }
        Ok(())
    }

    /// Check every event against its links without reading the providers.
    pub async fn sweep(&self) -> Result<u32> {
        let ids: Vec<(String,)> = sqlx::query_as("SELECT id FROM events").fetch_all(&self.db.pool).await?;
        let mut n = 0;
        for (id,) in ids {
            n += self.reconcile(&id).await?;
        }
        Ok(n)
    }
}

pub enum Applied {
    Nothing,
    Wrote,
    /// State changed underneath; compute again.
    Again,
    /// Paused or rate limited.
    Waiting,
}

pub enum Fail {
    Remote(AErr),
    Local(anyhow::Error),
}
impl From<AErr> for Fail {
    fn from(e: AErr) -> Self {
        Fail::Remote(e)
    }
}
impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Self {
        Fail::Local(e)
    }
}

fn other(e: anyhow::Error) -> AErr {
    AErr::Other(e.to_string())
}

/// An event owned elsewhere as it should be on the hub. An invitation (kind "original") is the
/// organizer's own document.
fn hub_doc(doc: &Cal, kind: &str, link: &str, guest: Option<&str>, lent: Option<&Call>) -> Cal {
    if kind != "original" {
        return copy_of(doc, &format!("cm-{link}@cal-mirror"), guest, lent);
    }
    let mut out = doc.clone();
    if let Some(c) = lent {
        call::lend(&mut out, c);
    }
    out
}

/// The owner's own event without call information that was added to it.
fn own_text(doc: &Cal, added: &str) -> Cal {
    let mut out = doc.clone();
    call::take_back(&mut out, added);
    out
}

/// Identity of a hub item, with what the general fingerprint leaves out: category and answers.
fn hub_fp(kind: &str, cal: &Cal, category: &str, guest: Option<&str>) -> String {
    let answers = match guest {
        Some(w) => answers::own_statuses(cal, w),
        None if kind == "original" => statuses(cal),
        None => String::new(),
    };
    crate::ics::hash(&format!("{}|{category}|{answers}", cal.full_fp()))
}

/// Take over what the owner marked free or busy on the hub. Returns whether anything changed.
fn take_free(doc: &mut Cal, hub: &Cal) -> bool {
    let mut any = false;
    for h in hub.events() {
        let slot = h.rid().map(|r| r.utc());
        let Some(have) = doc.at(slot).or(doc.master()) else { continue };
        if have.is_free() == h.is_free() {
            continue;
        }
        if let Some(t) = slot.filter(|_| doc.at(slot).is_none()) {
            let made = itip::occurrence(doc, t);
            doc.0.comps.extend(made);
        }
        if let Some(c) = doc.at_mut(slot) {
            c.set("TRANSP", if h.is_free() { "TRANSPARENT" } else { "OPAQUE" });
            any = true;
        }
    }
    any
}

fn statuses(cal: &Cal) -> String {
    cal.events()
        .map(|e| {
            format!(
                "{:?}{}{};",
                e.rid().map(|r| r.utc()),
                e.all("ATTENDEE").map(|a| format!("{}={}", a.address(), a.param("PARTSTAT").unwrap_or(""))).collect::<Vec<_>>().join(","),
                e.seq()
            )
        })
        .collect()
}
