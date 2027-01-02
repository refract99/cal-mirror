//! iCalendar documents. Parsing is done by the `icalendar` crate and recurrence by `rrule`;
//! this module holds the owned tree and the calendar semantics cal-mirror needs on top.
use crate::tz;
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt::Write;

/// Stands for "no end" in stored timestamps (2100-01-01).
pub const FAR: i64 = 4_102_444_800;
const EXPAND_CAP: usize = 5000;
/// On an event that is one occurrence of a series the calendar does not hold: its original start.
pub const SLOT: &str = "X-CALMIRROR-SLOT";
/// What a title rule decided about an event or occurrence of a customer: BLOCK or SKIP. Stored only.
pub const RULE: &str = "X-CALMIRROR-RULE";
/// Occurrences counted before a start day; beyond this a rule is not a real calendar entry.
const COUNT_CAP: usize = 65_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Prop {
    pub name: String,
    pub params: Vec<(String, Option<String>)>,
    /// Unescaped for text properties, raw otherwise.
    pub val: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Comp {
    pub name: String,
    pub props: Vec<Prop>,
    pub comps: Vec<Comp>,
}

/// A VCALENDAR.
#[derive(Clone, Debug, PartialEq)]
pub struct Cal(pub Comp);

#[derive(Clone, Debug, PartialEq)]
pub enum When {
    Date(NaiveDate),
    Utc(NaiveDateTime),
    Zoned(NaiveDateTime, Tz),
    Floating(NaiveDateTime),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Occurrence {
    pub slot: DateTime<Utc>,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub summary: String,
}

impl Prop {
    pub fn new(name: &str, val: &str) -> Self {
        Prop { name: name.into(), params: vec![], val: val.into() }
    }
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).and_then(|(_, v)| v.as_deref())
    }
    pub fn set_param(&mut self, key: &str, val: &str) {
        self.params.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
        self.params.push((key.into(), Some(val.into())));
    }
    /// Lower-case address of an ORGANIZER or ATTENDEE.
    pub fn address(&self) -> String {
        let v = self.val.trim();
        let v = if v.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:")) { &v[7..] } else { v };
        v.trim().to_lowercase()
    }
    /// Whether the parser unescapes this property, so that writing must escape it again.
    fn is_text(&self) -> bool {
        if let Some(v) = self.param("VALUE") {
            return v.eq_ignore_ascii_case("TEXT");
        }
        !self.name.chars().any(char::is_lowercase)
            && (self.name.starts_with("X-")
                || matches!(
                    self.name.as_str(),
                    "CALSCALE"
                        | "METHOD"
                        | "PRODID"
                        | "VERSION"
                        | "CLASS"
                        | "COMMENT"
                        | "DESCRIPTION"
                        | "LOCATION"
                        | "STATUS"
                        | "SUMMARY"
                        | "TRANSP"
                        | "TZID"
                        | "TZNAME"
                        | "CONTACT"
                        | "RELATED-TO"
                        | "UID"
                        | "ACTION"
                        | "REQUEST-STATUS"
                ))
    }
}

impl Comp {
    pub fn new(name: &str) -> Self {
        Comp { name: name.into(), ..Default::default() }
    }
    pub fn prop(&self, name: &str) -> Option<&Prop> {
        self.props.iter().find(|p| p.name.eq_ignore_ascii_case(name))
    }
    pub fn prop_mut(&mut self, name: &str) -> Option<&mut Prop> {
        self.props.iter_mut().find(|p| p.name.eq_ignore_ascii_case(name))
    }
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Prop> + 'a {
        self.props.iter().filter(move |p| p.name.eq_ignore_ascii_case(name))
    }
    pub fn get(&self, name: &str) -> Option<&str> {
        self.prop(name).map(|p| p.val.as_str())
    }
    pub fn text(&self, name: &str) -> &str {
        self.get(name).unwrap_or("")
    }
    pub fn remove(&mut self, name: &str) {
        self.props.retain(|p| !p.name.eq_ignore_ascii_case(name));
    }
    pub fn set(&mut self, name: &str, val: &str) {
        self.set_prop(Prop::new(name, val));
    }
    pub fn set_prop(&mut self, p: Prop) {
        self.remove(&p.name);
        self.props.push(p);
    }
    pub fn set_when(&mut self, name: &str, w: &When) {
        self.set_prop(w.prop(name));
    }
    pub fn start(&self) -> Option<When> {
        self.prop("DTSTART").and_then(|p| When::parse(p, &p.val))
    }
    pub fn rid(&self) -> Option<When> {
        self.prop("RECURRENCE-ID").and_then(|p| When::parse(p, &p.val))
    }
    /// End instant, from DTEND, DURATION, or the defaults of RFC 5545.
    pub fn end(&self) -> Option<When> {
        if let Some(e) = self.prop("DTEND").and_then(|p| When::parse(p, &p.val)) {
            return Some(e);
        }
        let s = self.start()?;
        match self.get("DURATION").and_then(parse_duration) {
            Some(d) => Some(s.plus(d)),
            None if matches!(s, When::Date(_)) => Some(s.plus(Duration::days(1))),
            None => Some(s),
        }
    }
    pub fn seq(&self) -> i64 {
        self.text("SEQUENCE").trim().parse().unwrap_or(0)
    }
    pub fn stamp(&self) -> i64 {
        self.prop("DTSTAMP").and_then(|p| When::parse(p, &p.val)).map_or(0, |w| w.utc().timestamp())
    }
    pub fn cancelled(&self) -> bool {
        self.text("STATUS").eq_ignore_ascii_case("CANCELLED")
    }
    pub fn attendee(&self, addr: &str) -> Option<&Prop> {
        self.all("ATTENDEE").find(|a| a.address() == addr)
    }
    pub fn attendee_mut(&mut self, addr: &str) -> Option<&mut Prop> {
        self.props.iter_mut().find(|p| p.name.eq_ignore_ascii_case("ATTENDEE") && p.address() == addr)
    }
    /// Participation status of `addr` in lower case, `needs-action` when unset.
    pub fn partstat(&self, addr: &str) -> Option<String> {
        self.attendee(addr).map(|a| a.param("PARTSTAT").unwrap_or("NEEDS-ACTION").to_lowercase())
    }
    /// Marked "free": it takes no time.
    pub fn is_free(&self) -> bool {
        self.text("TRANSP").trim().eq_ignore_ascii_case("TRANSPARENT")
    }
    /// The slot of a series this occupies, also when only this occurrence is on the calendar.
    fn slot(&self) -> Option<DateTime<Utc>> {
        self.rid().or_else(|| self.prop(SLOT).and_then(|p| When::parse(p, &p.val))).map(|w| w.utc())
    }
    pub fn is_series(&self) -> bool {
        self.prop("RRULE").is_some() || self.prop("RDATE").is_some()
    }

    fn write(&self, out: &mut String) {
        let _ = write!(out, "BEGIN:{}\r\n", self.name);
        for p in &self.props {
            let mut line = p.name.clone();
            for (k, v) in &p.params {
                line.push(';');
                line.push_str(k);
                if let Some(v) = v {
                    let v: String = v.chars().filter(|c| *c != '"' && !c.is_control()).collect();
                    let q = v.contains([':', ';', ',']);
                    let _ = if q { write!(line, "=\"{v}\"") } else { write!(line, "={v}") };
                }
            }
            line.push(':');
            if p.is_text() {
                for c in p.val.chars() {
                    match c {
                        '\\' => line.push_str("\\\\"),
                        ';' => line.push_str("\\;"),
                        ',' => line.push_str("\\,"),
                        '\n' => line.push_str("\\n"),
                        c if c.is_control() && c != '\t' => {}
                        c => line.push(c),
                    }
                }
            } else {
                line.extend(p.val.chars().filter(|c| !c.is_control()));
            }
            fold(&line, out);
        }
        for c in &self.comps {
            c.write(out);
        }
        let _ = write!(out, "END:{}\r\n", self.name);
    }
}

fn fold(line: &str, out: &mut String) {
    let mut width = 0;
    for c in line.chars() {
        if width + c.len_utf8() > 74 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += c.len_utf8();
    }
    out.push_str("\r\n");
}

pub fn parse_naive(s: &str) -> Option<NaiveDateTime> {
    let s = s.trim().trim_end_matches('Z');
    NaiveDateTime::parse_from_str(s, "%Y%m%dT%H%M%S").ok().or_else(|| NaiveDate::parse_from_str(s, "%Y%m%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)))
}

fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let neg = s.starts_with('-');
    let (mut total, mut num) = (0i64, String::new());
    for c in s.trim_start_matches(['+', '-']).strip_prefix('P')?.chars() {
        let unit = match c {
            '0'..='9' if num.len() < 9 => {
                num.push(c);
                continue;
            }
            'T' => continue,
            'W' => 604_800,
            'D' => 86_400,
            'H' => 3600,
            'M' => 60,
            'S' => 1,
            _ => return None,
        };
        total += num.parse::<i64>().ok()? * unit;
        num.clear();
    }
    Some(Duration::seconds(if neg { -total } else { total }))
}

impl When {
    fn parse(p: &Prop, val: &str) -> Option<When> {
        let v = val.trim();
        if v.len() == 8 {
            return NaiveDate::parse_from_str(v, "%Y%m%d").ok().map(When::Date);
        }
        let n = parse_naive(v)?;
        if v.ends_with('Z') {
            return Some(When::Utc(n));
        }
        Some(match p.param("TZID") {
            Some(t) => When::Zoned(n, t.parse().unwrap_or_else(|_| tz::default_tz())),
            None => When::Floating(n),
        })
    }
    pub fn is_date(&self) -> bool {
        matches!(self, When::Date(_))
    }
    pub fn tz(&self) -> Tz {
        match self {
            When::Zoned(_, z) => *z,
            When::Floating(_) => tz::default_tz(),
            _ => Tz::UTC,
        }
    }
    pub fn naive(&self) -> NaiveDateTime {
        match self {
            When::Date(d) => d.and_hms_opt(0, 0, 0).unwrap(),
            When::Utc(n) | When::Zoned(n, _) | When::Floating(n) => *n,
        }
    }
    /// The instant. All-day dates are represented by midnight UTC.
    pub fn utc(&self) -> DateTime<Utc> {
        tz::to_utc(self.tz(), self.naive())
    }
    /// The same kind of value as `self` (date, UTC, zoned) for another instant.
    pub fn like(&self, t: DateTime<Utc>) -> When {
        match self {
            When::Date(_) => When::Date(t.date_naive()),
            When::Utc(_) => When::Utc(t.naive_utc()),
            When::Zoned(_, z) => When::Zoned(t.with_timezone(z).naive_local(), *z),
            When::Floating(_) => When::Floating(t.with_timezone(&tz::default_tz()).naive_local()),
        }
    }
    /// Like `like`, for a slot of the series that begins at `self`: where a clock change moved the
    /// slot, the time of day stays that of the series.
    fn slot_like(&self, t: DateTime<Utc>) -> When {
        let w = self.like(t);
        let (When::Zoned(n, _) | When::Floating(n)) = &w else { return w };
        let usual = n.date().and_time(self.naive().time());
        if tz::to_utc(self.tz(), usual) != t {
            return w;
        }
        match self {
            When::Zoned(_, z) => When::Zoned(usual, *z),
            _ => When::Floating(usual),
        }
    }
    pub fn plus(&self, d: Duration) -> When {
        self.like(self.utc() + d)
    }
    pub fn value(&self) -> String {
        match self {
            When::Date(d) => d.format("%Y%m%d").to_string(),
            When::Utc(n) => n.format("%Y%m%dT%H%M%SZ").to_string(),
            When::Zoned(n, _) | When::Floating(n) => n.format("%Y%m%dT%H%M%S").to_string(),
        }
    }
    pub fn prop(&self, name: &str) -> Prop {
        let mut p = Prop::new(name, &self.value());
        match self {
            When::Date(_) => p.set_param("VALUE", "DATE"),
            When::Zoned(_, z) => p.set_param("TZID", z.name()),
            _ => {}
        }
        p
    }
}

/// Expand one RRULE with the `rrule` crate. `start` is wall time in `z`.
pub fn expand_rule(
    z: Tz,
    start: NaiveDateTime,
    date_only: bool,
    rule: &str,
    after: Option<DateTime<Utc>>,
    before: Option<DateTime<Utc>>,
    cap: usize,
) -> Vec<DateTime<Utc>> {
    let parts: Vec<String> = rule
        .split(';')
        .filter_map(|p| {
            let (k, v) = p.trim().split_once('=')?;
            let (k, v) = (k.to_uppercase(), v.trim().to_uppercase());
            if k == "UNTIL" {
                let n = parse_naive(&v)?;
                let u = if date_only {
                    Utc.from_utc_datetime(&n)
                } else if v.len() == 8 {
                    tz::to_utc(z, n + Duration::seconds(86_399))
                } else if v.ends_with('Z') {
                    Utc.from_utc_datetime(&n)
                } else {
                    tz::to_utc(z, n)
                };
                return Some(format!("UNTIL={}", u.format("%Y%m%dT%H%M%SZ")));
            }
            Some(format!("{k}={v}"))
        })
        .collect();
    let dt = if z == Tz::UTC {
        format!("DTSTART:{}Z", start.format("%Y%m%dT%H%M%S"))
    } else {
        format!("DTSTART;TZID={}:{}", z.name(), start.format("%Y%m%dT%H%M%S"))
    };
    let Ok(mut set) = format!("{dt}\nRRULE:{}", parts.join(";")).parse::<rrule::RRuleSet>() else { return vec![] };
    if let Some(a) = after {
        set = set.after(a.with_timezone(&rrule::Tz::UTC));
    }
    if let Some(b) = before {
        set = set.before(b.with_timezone(&rrule::Tz::UTC));
    }
    set.all(cap.min(u16::MAX as usize) as u16).dates.into_iter().map(|d| d.with_timezone(&Utc)).collect()
}

fn infinite(rule: &str) -> bool {
    let r = rule.to_uppercase();
    !r.contains("UNTIL=") && !r.contains("COUNT=")
}

impl Cal {
    pub fn new() -> Self {
        let mut c = Comp::new("VCALENDAR");
        c.set("VERSION", "2.0");
        c.set("PRODID", "-//cal-mirror//EN");
        Cal(c)
    }

    pub fn parse(s: &str) -> Result<Cal, String> {
        let s = s.trim_start_matches('\u{feff}').trim();
        // The parser recurses per nested component; bound that before handing it untrusted input.
        let (mut depth, mut max) = (0i32, 0);
        for l in s.lines() {
            let head = l.get(..6).unwrap_or("").to_ascii_uppercase();
            if head == "BEGIN:" {
                depth += 1;
                max = max.max(depth);
            } else if head.starts_with("END:") {
                depth -= 1;
            }
        }
        if max > 8 {
            return Err("components are nested too deeply".into());
        }
        // XML turns CRLF into LF, and some senders never wrote CRLF; the parser insists on it.
        let text = s.lines().filter(|l| !l.is_empty()).fold(String::with_capacity(s.len() + 2), |mut t, l| {
            t.push_str(l);
            t.push_str("\r\n");
            t
        });
        let text = icalendar::parser::unfold(&text);
        let cal = icalendar::parser::read_calendar(&text).map_err(|_| "not a valid iCalendar document".to_string())?;
        fn conv(name: String, props: &[icalendar::parser::Property], comps: &[icalendar::parser::Component]) -> Comp {
            Comp {
                name,
                props: props
                    .iter()
                    .map(|p| Prop {
                        name: p.name.as_str().to_string(),
                        params: p.params.iter().map(|x| (x.key.as_str().to_string(), x.val.as_ref().map(|v| v.as_str().to_string()))).collect(),
                        val: p.val.as_str().to_string(),
                    })
                    .collect(),
                comps: comps.iter().map(|c| conv(c.name.as_str().to_uppercase(), &c.properties, &c.components)).collect(),
            }
        }
        Ok(Cal(conv("VCALENDAR".into(), &cal.properties, &cal.components)))
    }

    /// Rewrite every TZID to an IANA name and drop the embedded definitions.
    pub fn normalize(mut self) -> Cal {
        let defs: Vec<Comp> = self.0.comps.iter().filter(|c| c.name == "VTIMEZONE").cloned().collect();
        let refs: Vec<&Comp> = defs.iter().collect();
        for c in self.0.comps.iter_mut().filter(|c| c.name == "VEVENT") {
            for p in c.props.iter_mut() {
                let Some(t) = p.param("TZID").map(str::to_string) else { continue };
                let year = p.val.get(..4).and_then(|y| y.parse().ok()).unwrap_or(2026);
                p.set_param("TZID", tz::resolve(&t, &refs, year).name());
            }
        }
        self.0.comps.retain(|c| c.name != "VTIMEZONE");
        self
    }

    pub fn events(&self) -> impl Iterator<Item = &Comp> {
        self.0.comps.iter().filter(|c| c.name == "VEVENT")
    }
    pub fn events_mut(&mut self) -> impl Iterator<Item = &mut Comp> {
        self.0.comps.iter_mut().filter(|c| c.name == "VEVENT")
    }
    pub fn method(&self) -> String {
        self.0.text("METHOD").trim().to_uppercase()
    }
    pub fn master(&self) -> Option<&Comp> {
        self.events().find(|c| c.rid().is_none())
    }
    pub fn master_mut(&mut self) -> Option<&mut Comp> {
        self.events_mut().find(|c| c.rid().is_none())
    }
    /// The master, or the first occurrence when only single occurrences are known.
    pub fn main(&self) -> Option<&Comp> {
        self.master().or_else(|| self.events().next())
    }
    pub fn overrides(&self) -> impl Iterator<Item = &Comp> {
        self.events().filter(|c| c.rid().is_some())
    }
    pub fn at(&self, rid: Option<DateTime<Utc>>) -> Option<&Comp> {
        self.events().find(|c| c.rid().map(|r| r.utc()) == rid)
    }
    pub fn at_mut(&mut self, rid: Option<DateTime<Utc>>) -> Option<&mut Comp> {
        self.events_mut().find(|c| c.rid().map(|r| r.utc()) == rid)
    }
    pub fn uid(&self) -> String {
        self.main().map(|m| m.text("UID").to_string()).unwrap_or_default()
    }
    pub fn summary(&self) -> String {
        self.main().map(|m| m.text("SUMMARY").to_string()).unwrap_or_default()
    }
    pub fn category(&self) -> String {
        let raw = self.main().map(|m| m.text("CATEGORIES")).unwrap_or("");
        let mut out = String::new();
        let mut it = raw.chars();
        while let Some(c) = it.next() {
            match c {
                '\\' => out.extend(it.next()),
                ',' => break,
                c => out.push(c),
            }
        }
        out.trim().to_string()
    }
    pub fn set_category(&mut self, cat: &str) {
        let esc = cat.replace('\\', "\\\\").replace(',', "\\,").replace(';', "\\;");
        for c in self.events_mut() {
            c.set("CATEGORIES", &esc);
        }
    }
    pub fn all_day(&self) -> bool {
        self.main().and_then(|m| m.start()).is_some_and(|s| s.is_date())
    }
    pub fn is_series(&self) -> bool {
        self.master().is_some_and(|m| m.is_series())
    }
    pub fn organizer(&self) -> String {
        self.main().and_then(|m| m.prop("ORGANIZER")).map(|p| p.address()).unwrap_or_default()
    }

    /// Remove one occurrence: drop its override and exclude it from the master.
    pub fn exclude(&mut self, slot: DateTime<Utc>) {
        self.0.comps.retain(|c| c.name != "VEVENT" || c.rid().map(|r| r.utc()) != Some(slot));
        if let Some(m) = self.master_mut() {
            if m.is_series() {
                if let Some(s) = m.start() {
                    m.props.push(s.like(slot).prop("EXDATE"));
                }
            }
        }
    }

    /// Occurrences in order of slot, overrides applied, with an end after `from` and a start before `to`.
    /// The second value is false when the cap cut the list short.
    pub fn occurrences(&self, from: Option<DateTime<Utc>>, to: Option<DateTime<Utc>>, cap: usize) -> (Vec<Occurrence>, bool) {
        let mut out = vec![];
        let mut complete = true;
        let mut taken = BTreeSet::new();
        for o in self.overrides() {
            let (Some(r), Some(s), Some(e)) = (o.rid(), o.start(), o.end()) else { continue };
            taken.insert(r.utc());
            if !o.cancelled() {
                out.push(Occurrence { slot: r.utc(), start: s.utc(), end: e.utc(), summary: o.text("SUMMARY").into() });
            }
        }
        if let Some(m) = self.master().filter(|m| !m.cancelled()) {
            if let (Some(s), Some(e)) = (m.start(), m.end()) {
                let len = (e.utc() - s.utc()).max(Duration::zero());
                let days = s.is_date();
                let mut slots = BTreeSet::new();
                if m.prop("RRULE").is_none() {
                    slots.insert(s.utc());
                }
                for r in m.all("RRULE") {
                    let after = from.map(|f| f - len - Duration::days(1));
                    let got = expand_rule(s.tz(), s.naive(), days, &r.val, after, to, cap + 1);
                    complete &= got.len() <= cap;
                    slots.extend(got);
                }
                slots.extend(dates(m, "RDATE"));
                for x in dates(m, "EXDATE") {
                    slots.remove(&x);
                }
                let zone = s.tz();
                let wall = e.naive() - s.naive();
                for t in slots {
                    if !taken.contains(&t) {
                        // Zoned series keep their wall-clock length across clock changes when the end shares the zone.
                        let end = if e.tz() == zone { tz::to_utc(zone, t.with_timezone(&zone).naive_local() + wall) } else { t + len };
                        out.push(Occurrence { slot: t, start: t, end: end.max(t), summary: m.text("SUMMARY").into() });
                    }
                }
            }
        }
        out.retain(|o| from.is_none_or(|f| o.end > f || (o.start == o.end && o.start >= f)) && to.is_none_or(|t| o.start < t));
        out.sort_by_key(|o| (o.start, o.slot));
        complete &= out.len() <= cap;
        out.truncate(cap);
        (out, complete)
    }

    /// First start and last end as Unix seconds. The end is `FAR` for endless series.
    pub fn span(&self) -> (i64, i64) {
        let start = self.main().and_then(|m| m.start()).map_or(0, |s| s.utc().timestamp());
        if let Some(m) = self.master() {
            if m.all("RRULE").any(|r| infinite(&r.val)) {
                return (start, FAR);
            }
        }
        let (occ, complete) = self.occurrences(None, None, EXPAND_CAP);
        let first = occ.iter().map(|o| o.start.timestamp()).min().unwrap_or(start);
        let last = occ.iter().map(|o| o.end.timestamp()).max().unwrap_or(start);
        (first, if complete { last } else { FAR })
    }

    /// Identity of the times alone: the same for two documents that occupy the same slots,
    /// however each provider spells the rule.
    pub fn time_fp(&self) -> String {
        let (occ, _) = self.occurrences(None, None, 400);
        let mut s = format!("{}|{}", self.all_day(), self.span().1);
        for o in occ {
            let _ = write!(s, "|{}-{}", o.start.timestamp(), o.end.timestamp());
        }
        for o in self.real_overrides() {
            if let (Some(r), Some(a), Some(b)) = (o.rid(), o.start(), o.end()) {
                let _ = write!(s, "|{}@{}-{}{}", r.utc().timestamp(), a.utc().timestamp(), b.utc().timestamp(), o.cancelled());
            }
        }
        hash(&s)
    }
    /// Overrides that move or cancel their slot.
    pub fn real_overrides(&self) -> Vec<&Comp> {
        let Some(m) = self.master() else { return self.overrides().collect() };
        let len = m.end().zip(m.start()).map(|(e, s)| e.utc() - s.utc());
        let mut v: Vec<_> = self
            .overrides()
            .filter(|o| {
                let (r, s, e) = (o.rid().map(|w| w.utc()), o.start().map(|w| w.utc()), o.end().map(|w| w.utc()));
                o.cancelled() || r != s || e.zip(s).map(|(e, s)| e - s) != len
            })
            .collect();
        v.sort_by_key(|o| o.rid().map(|r| r.utc()));
        v
    }
    /// Time and title.
    pub fn core_fp(&self) -> String {
        let mut s = format!("{}|{}", self.time_fp(), clean(&self.summary()));
        for o in self.titled_overrides() {
            s.push_str(&o);
        }
        hash(&s)
    }
    fn titled_overrides(&self) -> Vec<String> {
        let base = clean(&self.summary());
        let mut v: Vec<String> = self
            .overrides()
            .filter(|o| !o.cancelled() && clean(o.text("SUMMARY")) != base)
            .filter_map(|o| Some(format!("|{}:{}", o.rid()?.utc().timestamp(), clean(o.text("SUMMARY")))))
            .collect();
        v.sort();
        v
    }
    /// Everything cal-mirror writes into a copy or a hold.
    pub fn full_fp(&self) -> String {
        let mut s = self.core_fp();
        if let Some(m) = self.main() {
            let _ = write!(s, "|{}|{}|{}|{}", clean(m.text("DESCRIPTION")), clean(m.text("LOCATION")), m.is_free(), m.all("ATTENDEE").count());
            let mut other: Vec<i64> =
                self.overrides().filter(|o| !o.cancelled() && o.is_free() != m.is_free()).filter_map(|o| o.rid()).map(|r| r.utc().timestamp()).collect();
            other.sort();
            if !other.is_empty() {
                let _ = write!(s, "|{other:?}");
            }
            // Notes and place of single occurrences, where they differ.
            let text = |c: &Comp| format!("{}|{}", clean(c.text("DESCRIPTION")), clean(c.text("LOCATION")));
            let base = text(m);
            let mut own: Vec<(i64, String)> =
                self.overrides().filter(|o| !o.cancelled() && text(o) != base).filter_map(|o| Some((o.rid()?.utc().timestamp(), text(o)))).collect();
            own.sort();
            if !own.is_empty() {
                let _ = write!(s, "|{own:?}");
            }
        }
        hash(&s)
    }

    /// An event carrying only the times of this one, titled `title`, shown as busy.
    /// `drop` says what leaves its time free, for example declined occurrences; asked for the
    /// series itself, it speaks for every occurrence that was not changed.
    pub fn hold(&self, uid: &str, title: &str, drop: impl Fn(&Comp) -> bool) -> Cal {
        let mut cal = Cal::new();
        let bare = |c: &Comp| {
            let mut n = Comp::new("VEVENT");
            n.set("UID", uid);
            n.set("DTSTAMP", "19700101T000000Z");
            n.set("SUMMARY", title);
            n.set("TRANSP", "OPAQUE");
            if let (Some(s), Some(e)) = (c.start(), c.end()) {
                n.set_when("DTSTART", &s);
                n.set_when("DTEND", &e);
            }
            n
        };
        let Some(m) = self.master().filter(|m| !drop(m)) else {
            // Only single occurrences: of someone else's series, or of one that is free otherwise.
            // The first, plus the rest as extra dates.
            let mut it = self.overrides().filter(|o| !o.cancelled() && !drop(o) && o.start().is_some());
            let Some(first) = it.next() else { return cal };
            let mut n = bare(first);
            let (a, z) = (first.start().unwrap(), first.end().unwrap());
            let mut own = vec![];
            for o in it {
                let (s, e) = (o.start().unwrap(), o.end().unwrap());
                let date = a.like(s.utc());
                n.props.push(date.prop("RDATE"));
                if e.utc() - s.utc() != z.utc() - a.utc() || date.utc() != s.utc() {
                    let mut x = bare(o);
                    x.set_when("RECURRENCE-ID", &date);
                    own.push(x);
                }
            }
            cal.0.comps.push(n);
            cal.0.comps.extend(own);
            return cal;
        };
        let mut n = bare(m);
        n.props.extend(m.props.iter().filter(|p| matches!(p.name.as_str(), "RRULE" | "RDATE" | "EXDATE")).cloned());
        cal.0.comps.push(n);
        let real: Vec<Comp> = self.real_overrides().into_iter().cloned().collect();
        for o in self.overrides() {
            let Some(r) = o.rid() else { continue };
            if o.cancelled() || drop(o) {
                cal.exclude(r.utc());
            } else if real.contains(o) {
                let mut n = bare(o);
                n.set_when("RECURRENCE-ID", &r);
                cal.0.comps.push(n);
            }
        }
        cal
    }

    /// What is left from `day` on: every occurrence that has not ended when the day begins, moved
    /// ones at their new time. `None` when nothing is left.
    pub fn from_day(&self, day: NaiveDate) -> Option<Cal> {
        let midnight = day.and_hms_opt(0, 0, 0).unwrap();
        let edge = |s: &When| if s.is_date() { midnight.and_utc() } else { tz::to_utc(tz::default_tz(), midnight) };
        let late = |c: &Comp| match (c.start(), c.end()) {
            (Some(s), Some(e)) => e.utc() > edge(&s) || s.utc() >= edge(&s),
            _ => true,
        };
        let with = |f: &dyn Fn(&Comp) -> bool| {
            let mut c = self.clone();
            c.0.comps.retain(|c| c.name != "VEVENT" || f(c));
            Some(c).filter(|c| c.events().next().is_some())
        };
        let Some(m) = self.master() else { return with(&late) };
        let (Some(s), Some(e)) = (m.start(), m.end()) else { return Some(self.clone()) };
        if !m.is_series() {
            return if late(m) { Some(self.clone()) } else { None };
        }
        let b = edge(&s);
        let len = (e.utc() - s.utc()).max(Duration::zero());
        let wall = (e.naive() - s.naive()).max(Duration::zero());
        let same_zone = e.tz() == s.tz();
        let usual = |t: DateTime<Utc>| {
            let end = if same_zone { tz::to_utc(s.tz(), t.with_timezone(&s.tz()).naive_local() + wall) } else { t + len };
            end > b || t >= b
        };
        let moved: std::collections::BTreeMap<DateTime<Utc>, &Comp> = self.overrides().filter_map(|o| Some((o.rid()?.utc(), o))).collect();
        let out: BTreeSet<DateTime<Utc>> = dates(m, "EXDATE").into_iter().collect();
        let extra: BTreeSet<DateTime<Utc>> = dates(m, "RDATE").into_iter().collect();
        let keeps = |t: DateTime<Utc>| !out.contains(&t) && moved.get(&t).map_or(usual(t), |o| !o.cancelled() && late(o));

        let rules: Vec<&Prop> = m.all("RRULE").collect();
        // Every slot of the rule before the first one that lies late enough, and that first one.
        let expand = |r: &Prop, a, z, cap| expand_rule(s.tz(), s.naive(), s.is_date(), &r.val, a, z, cap);
        let mut early = BTreeSet::new();
        let mut first = None;
        for r in &rules {
            let f = expand(r, Some(b - len - Duration::days(1)), None, EXPAND_CAP).into_iter().find(|t| usual(*t));
            let before = expand(r, None, f, COUNT_CAP);
            if before.len() >= COUNT_CAP {
                return Some(self.clone());
            }
            early.extend(before.into_iter().filter(|t| f.is_none_or(|f| *t < f)));
            first = match (first, f) {
                (Some(x), Some(f)) if x < f => Some(x),
                (x, None) => x,
                (_, f) => f,
            };
        }
        if rules.is_empty() {
            early = extra.iter().copied().chain([s.utc()]).collect();
        }
        if early.iter().all(|t| usual(*t)) && moved.values().all(|o| o.cancelled() || late(o)) && extra.iter().all(|t| usual(*t)) {
            return Some(self.clone());
        }
        // A rule may give no occurrence at all; what is left then are the extra dates.
        let ruled = first.is_some() || (!rules.is_empty() && !early.is_empty());
        // Occurrences before the first regular one that still count: moved to a later time, or extra dates.
        let stay: BTreeSet<DateTime<Utc>> = early.iter().chain(&extra).copied().filter(|t| (!ruled || first.is_none_or(|f| t < &f)) && keeps(*t)).collect();
        let anchor = if !ruled {
            *stay.first()?
        } else {
            match (first, stay.first()) {
                (None, None) => return None,
                (Some(f), None) => f,
                // The series must begin on a slot of its rule, or the rule would mean other days.
                (f, Some(x)) => early.range(..=*x).next_back().or(early.first()).copied().or(f)?,
            }
        };
        // Nor on a time of day that a clock change makes unclear or skips: then on the slot before.
        let clear = |t: &DateTime<Utc>| match s.slot_like(*t) {
            When::Zoned(..) | When::Floating(_) => s.tz().from_local_datetime(&s.slot_like(*t).naive()).single().is_some(),
            _ => true,
        };
        let anchor = if ruled && !clear(&anchor) { early.range(..anchor).rev().find(|t| clear(t)).copied().unwrap_or(anchor) } else { anchor };
        // A single extra date left is no longer a series, and what moved it is the event itself.
        if let Some(o) = moved.get(&anchor).filter(|_| !ruled && stay.len() == 1) {
            let mut cal = Cal(self.0.clone());
            cal.0.comps.retain(|c| c.name != "VEVENT");
            let mut o = (*o).clone();
            o.remove("RECURRENCE-ID");
            cal.0.comps.push(o);
            return Some(cal);
        }
        // Several rules share one start, which fits only one of them: such a series keeps its start.
        let anchor = if rules.len() > 1 { s.utc() } else { anchor };
        let passed = early.iter().filter(|t| **t < anchor).count();
        let mut n = m.clone();
        for p in ["DURATION", "RDATE", "EXDATE"] {
            n.remove(p);
        }
        if !ruled {
            n.remove("RRULE");
        }
        let begin = if anchor == s.utc() { s.clone() } else { s.slot_like(anchor) };
        let end = if same_zone && !s.is_date() {
            match &begin {
                When::Zoned(t, z) => When::Zoned(*t + wall, *z),
                When::Floating(t) => When::Floating(*t + wall),
                w => w.plus(len),
            }
        } else {
            e.like(anchor + len)
        };
        n.set_when("DTSTART", &begin);
        n.set_when("DTEND", &end);
        if let Some(r) = n.prop_mut("RRULE").filter(|_| passed > 0) {
            r.val = r
                .val
                .split(';')
                .map(|p| match p.split_once('=') {
                    Some((k, v)) if k.trim().eq_ignore_ascii_case("COUNT") => {
                        format!("COUNT={}", v.trim().parse::<usize>().unwrap_or(0).saturating_sub(passed).max(1))
                    }
                    _ => p.to_string(),
                })
                .collect::<Vec<_>>()
                .join(";");
        }
        let after = |t: &DateTime<Utc>| first.is_some_and(|f| *t >= f);
        for t in extra.iter().chain(rules.is_empty().then_some(&s.utc())) {
            if *t != anchor && (stay.contains(t) || after(t) || (first.is_none() && keeps(*t))) {
                n.props.push(s.like(*t).prop("RDATE"));
            }
        }
        let mut gone: BTreeSet<DateTime<Utc>> = if !ruled { BTreeSet::new() } else { early.range(anchor..).copied().filter(|t| !stay.contains(t)).collect() };
        gone.extend(out.iter().filter(|t| after(t)));
        gone.extend(moved.iter().filter(|(t, o)| after(t) && !o.cancelled() && !late(o)).map(|(t, _)| *t));
        n.props.extend(gone.iter().map(|t| s.like(*t).prop("EXDATE")));
        let endless = rules.iter().any(|r| infinite(&r.val));
        let mut cal = Cal(self.0.clone());
        cal.0.comps.retain(|c| c.name != "VEVENT");
        cal.0.comps.push(n);
        cal.0
            .comps
            .extend(moved.iter().filter(|(t, o)| !gone.contains(t) && (stay.contains(t) || after(t)) && (o.cancelled() || late(o))).map(|(_, o)| (*o).clone()));
        if !endless && cal.occurrences(None, None, EXPAND_CAP).0.is_empty() {
            return None;
        }
        Some(cal)
    }

    /// This event without what a title rule left out. `None` when nothing is left.
    pub fn shown(&self) -> Option<Cal> {
        let out = |c: &Comp| c.text(RULE) == "SKIP";
        if !self.events().any(out) {
            return Some(self.clone());
        }
        let mut left = self.clone();
        if self.master().is_none_or(out) {
            left.0.comps.retain(|c| c.name != "VEVENT" || (c.rid().is_some() && !out(c) && !c.cancelled()));
            // One occurrence alone is an ordinary event.
            if left.events().count() == 1 {
                for c in left.events_mut() {
                    if let Some(r) = c.rid() {
                        c.set_when(SLOT, &r);
                        c.remove("RECURRENCE-ID");
                    }
                }
            }
            let any = left.events().next().is_some();
            return any.then_some(left);
        }
        for t in self.overrides().filter(|c| out(c)).filter_map(|c| c.rid()) {
            left.exclude(t.utc());
        }
        let endless = self.master().is_some_and(|m| m.all("RRULE").any(|r| infinite(&r.val)));
        (endless || !left.occurrences(None, None, EXPAND_CAP).0.is_empty()).then_some(left)
    }

    /// This event without the occurrences that `other`, the same meeting on another calendar, holds
    /// too. `None` when nothing is left. Whole events match whatever their times are.
    pub fn without(&self, other: &Cal) -> Option<Cal> {
        let near = |c: &Cal, t: DateTime<Utc>| c.occurrences(Some(t - Duration::days(2)), Some(t + Duration::days(2)), EXPAND_CAP).0;
        // The slot of `piece` in the series `c`, if the series still has it.
        let in_series = |c: &Cal, piece: &Comp| {
            let start = piece.start()?.utc();
            match piece.slot() {
                Some(t) => (c.at(Some(t)).is_some_and(|o| !o.cancelled()) || near(c, t).iter().any(|o| o.slot == t)).then_some(t),
                None => near(c, start).iter().find(|o| o.start == start).map(|o| o.slot),
            }
        };
        let live = |c: &&Comp| !c.cancelled();
        match (self.is_series(), other.is_series()) {
            (true, true) => None,
            (true, false) => {
                let mut left = self.clone();
                for p in other.events().filter(live) {
                    if let Some(t) = in_series(&left, p) {
                        left.exclude(t);
                    }
                }
                let endless = self.master().is_some_and(|m| m.all("RRULE").any(|r| infinite(&r.val)));
                (endless || !left.occurrences(None, None, EXPAND_CAP).0.is_empty()).then_some(left)
            }
            (false, series) => {
                let mut left = self.clone();
                left.0.comps.retain(|c| {
                    if c.name != "VEVENT" {
                        return true;
                    }
                    let there = if series {
                        in_series(other, c).is_some()
                    } else {
                        other.events().filter(live).any(|o| match (c.slot(), o.slot()) {
                            (Some(a), Some(b)) => a == b,
                            (None, None) => true,
                            (a, b) => {
                                let (s, t) = (c.start().map(|w| w.utc()), o.start().map(|w| w.utc()));
                                s == t || a == t && a.is_some() || b == s && b.is_some()
                            }
                        })
                    };
                    !there
                });
                let any = left.events().next().is_some();
                any.then_some(left)
            }
        }
    }

    /// Whether every embedded zone definition has begun by the earliest time that uses it. Where it
    /// has not, apps that go by the definition find no offset and show the event in UTC.
    pub fn zones_cover(&self) -> bool {
        self.0.comps.iter().filter(|c| c.name == "VTIMEZONE").all(|z| {
            let Some(begins) = z.comps.iter().filter_map(|c| parse_naive(c.get("DTSTART")?)).min() else { return true };
            let uses = self.events().flat_map(|e| &e.props).filter(|p| p.param("TZID").is_some_and(|t| t == z.text("TZID")));
            uses.flat_map(|p| p.val.split(',')).filter_map(parse_naive).all(|t| begins <= t)
        })
    }

    /// Text form, with a definition for every zone used.
    pub fn to_ics(&self) -> String {
        let mut c = self.0.clone();
        let have: BTreeSet<String> = c.comps.iter().filter(|z| z.name == "VTIMEZONE").map(|z| z.text("TZID").to_string()).collect();
        let mut need = std::collections::BTreeMap::new();
        for p in self.events().flat_map(|e| &e.props) {
            if let Some(t) = p.param("TZID").filter(|t| !have.contains(*t)) {
                let y: i32 = p.val.get(..4).and_then(|y| y.parse().ok()).unwrap_or(2026);
                let e = need.entry(t.to_string()).or_insert(y);
                *e = y.min(*e);
            }
        }
        for (t, y) in need {
            if let Ok(z) = t.parse::<Tz>() {
                c.comps.insert(0, tz::definition(z, y.max(1971)));
            }
        }
        let mut out = String::new();
        c.write(&mut out);
        out
    }
}

impl Default for Cal {
    fn default() -> Self {
        Self::new()
    }
}

/// Instants listed in RDATE or EXDATE properties.
pub fn dates(c: &Comp, name: &str) -> Vec<DateTime<Utc>> {
    c.all(name).flat_map(|p| p.val.split(',').filter_map(|v| When::parse(p, v.split('/').next().unwrap_or(v))).map(|w| w.utc()).collect::<Vec<_>>()).collect()
}

fn clean(s: &str) -> String {
    s.replace('\r', "").trim().to_string()
}

pub fn hash(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().take(16).fold(String::new(), |mut o, b| {
        let _ = write!(o, "{b:02x}");
        o
    })
}

/// A recurrence rule in words, for example "Mondays".
pub fn rule_words(rule: &str, start: &When) -> String {
    let get = |k: &str| rule.split(';').find_map(|p| p.split_once('=').filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.to_uppercase()));
    let every: u32 = get("INTERVAL").and_then(|i| i.parse().ok()).unwrap_or(1);
    let day = |d: &str| match d.get(d.len().saturating_sub(2)..).unwrap_or("") {
        "MO" => "Monday",
        "TU" => "Tuesday",
        "WE" => "Wednesday",
        "TH" => "Thursday",
        "FR" => "Friday",
        "SA" => "Saturday",
        "SU" => "Sunday",
        _ => "",
    };
    let own = start.naive().format("%A").to_string();
    let by: Vec<String> = get("BYDAY").map(|b| b.split(',').map(str::to_string).collect()).unwrap_or_default();
    let unit = |one: &str, many: &str| if every == 1 { one.to_string() } else { format!("Every {every} {many}") };
    match get("FREQ").as_deref() {
        Some("DAILY") => unit("Every day", "days"),
        Some("WEEKLY") => {
            let list = if by.is_empty() {
                format!("{own}s")
            } else if by.join(",") == "MO,TU,WE,TH,FR" {
                "Weekdays".into()
            } else if by.len() == 1 {
                format!("{}s", day(&by[0]))
            } else {
                by.iter().map(|d| day(d).get(..3).unwrap_or("")).collect::<Vec<_>>().join(", ")
            };
            if every == 1 {
                list
            } else {
                format!("{list}, every {every} weeks")
            }
        }
        Some("MONTHLY") => match by.first().filter(|d| d.len() > 2) {
            Some(d) => {
                let n = match d.get(..d.len() - 2).unwrap_or("") {
                    "1" | "+1" => "First",
                    "2" | "+2" => "Second",
                    "3" | "+3" => "Third",
                    "4" | "+4" => "Fourth",
                    "-1" => "Last",
                    _ => "Fifth",
                };
                format!("{n} {} {}", day(d), unit("monthly", "months").to_lowercase())
            }
            None => format!("{} on day {}", unit("Monthly", "months"), get("BYMONTHDAY").unwrap_or_else(|| start.naive().day().to_string())),
        },
        Some("YEARLY") => unit("Every year", "years"),
        _ => "Repeats".into(),
    }
}
