//! Call information of a meeting: join link, meeting ID, passcode, phone numbers. Found in what each
//! provider has for it, and in the text of the usual invitations.
use crate::ics::{hash, Cal, Comp};
use regex::Regex;
use std::sync::LazyLock;

/// Call information in the form `Call::text` gives it. On stored events; on the hub only on the
/// owner's own events, to recognise what was added to them.
pub const CALL: &str = "X-CALMIRROR-CALL";
pub const HEADING: &str = "Call information";
const PHONES: usize = 5;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub link: String,
    pub id: String,
    pub passcode: String,
    /// Number and PIN; the PIN may be empty.
    pub phones: Vec<(String, String)>,
}

macro_rules! re {
    ($n:ident, $p:literal) => {
        static $n: LazyLock<Regex> = LazyLock::new(|| Regex::new($p).expect("the pattern is valid"));
    };
}
re!(URL, r#"https://[^\s<>"'\\]+"#);
re!(
    KNOWN,
    r"^https://(?:(?:[\w-]+\.)*zoom(?:gov)?\.(?:us|com)/(?:j|my|w|s|wc)/|meet\.google\.com/(?:[a-z]{3}-?[a-z]{4}-?[a-z]{3}\b|lookup/)|teams\.(?:microsoft|live)\.(?:com|us)/(?:l/meetup-join|meet)/|[\w.-]+\.webex\.com/.*(?:j\.php|\bmeet/|\bjoin/|joinservice))"
);
re!(TAG, r"</?[a-zA-Z][a-zA-Z0-9]*(?:\s[^>]*)?/?>");
re!(BREAK, r"(?i)<br\s*/?>|</(?:p|div|li)>");
re!(ID, r"(?i)^\W*(?:meeting|webinar)\s+(?:id|number)(?:\s*\(access code\))?\s*:\s*(\d[\d -]{5,20}\d)");
re!(PASS, r"(?i)^\W*(?:(?:meeting\s+|webinar\s+)?passcode|(?:meeting|webinar)\s+password)\s*:\s*(\S{3,40})");
re!(BARE_PASS, r"(?i)^\W*password\s*:\s*(\S{3,40})");
re!(TAP, r"(\+\d[\d ().-]{6,20}\d)\s*,,+\s*(\d[\d ]*#?)");
re!(PIN, r"(?i)(\+?\d[\d ().-]{6,20}\d)\W{0,12}PIN:?\s*(\d[\d ]{2,}#?)");

fn digits(s: &str) -> String {
    s.chars().filter(char::is_ascii_digit).collect()
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
}

/// The first link in `text` that opens a call with one of the usual services.
fn known_link(text: &str) -> Option<String> {
    URL.find_iter(text).find_map(|m| {
        let raw = m.as_str().trim_end_matches(['.', ',', ';', ':', ')', ']', '!', '?', '*']);
        if KNOWN.is_match(raw) {
            return Some(raw.to_string());
        }
        // Mail filters and Google wrap links in their own.
        let u = url::Url::parse(raw).ok()?;
        let wraps = u.host_str().is_some_and(|h| h.ends_with(".safelinks.protection.outlook.com") || h == "www.google.com");
        let inner = u.query_pairs().filter(|_| wraps).find(|(k, _)| k == "url" || k == "q")?.1.into_owned();
        KNOWN.is_match(&inner).then_some(inner)
    })
}

impl Call {
    pub fn is_empty(&self) -> bool {
        self.link.is_empty() && self.phones.is_empty() && self.id.is_empty() && self.passcode.is_empty()
    }

    pub fn set_link(&mut self, link: &str) {
        let l = link.trim();
        if self.link.is_empty() && l.starts_with("https://") && !l.contains(char::is_whitespace) && l.len() < 2000 {
            self.link = l.into();
        }
    }
    pub fn set_id(&mut self, id: &str) {
        // A Meet code is the end of its link.
        let id = id.trim();
        if self.id.is_empty() && !(id.contains(char::is_alphabetic) && self.link.contains(id)) {
            self.id = one_line(id);
        }
    }
    pub fn set_passcode(&mut self, p: &str) {
        if self.passcode.is_empty() {
            self.passcode = one_line(p);
        }
    }
    pub fn add_phone(&mut self, number: &str, pin: &str) {
        let (n, p) = (one_line(number), one_line(pin));
        let d = digits(&n);
        if d.len() >= 5 && self.phones.len() < PHONES && !self.phones.iter().any(|x| digits(&x.0) == d) {
            self.phones.push((n, p));
        }
    }
    /// "tel:+1-234-567-8901,,123456#" and the like.
    pub fn add_tel(&mut self, uri: &str) {
        let t = uri.trim();
        let t = t.strip_prefix("tel:").unwrap_or(t);
        let (n, rest) = t.split_once(',').unwrap_or((t, ""));
        let pin = rest.trim_start_matches(',').split(',').next().unwrap_or("");
        self.add_phone(n.split(';').next().unwrap_or(n), pin);
    }

    fn lines(&self) -> Vec<String> {
        let mut v = vec![];
        for (k, x) in [("Join", &self.link), ("Meeting ID", &self.id), ("Passcode", &self.passcode)] {
            if !x.is_empty() {
                v.push(format!("{k}: {x}"));
            }
        }
        v.extend(self.phones.iter().map(|(n, p)| if p.is_empty() { format!("Phone: {n}") } else { format!("Phone: {n}, PIN: {p}") }));
        v
    }
    pub fn text(&self) -> String {
        self.lines().join("\n")
    }
    pub fn parse(text: &str) -> Call {
        let mut c = Call::default();
        for l in text.lines() {
            match l.split_once(": ") {
                Some(("Join", x)) => c.set_link(x),
                Some(("Meeting ID", x)) => c.id = x.into(),
                Some(("Passcode", x)) => c.passcode = x.into(),
                Some(("Phone", x)) => {
                    let (n, p) = x.split_once(", PIN: ").unwrap_or((x, ""));
                    c.add_phone(n, p);
                }
                _ => {}
            }
        }
        c
    }

    /// Take from a text only what belongs to a call. Without a link to one, nothing does: a number
    /// may then be anybody's.
    fn scan(&mut self, text: &str) {
        let text = unescape(text);
        if let Some(l) = known_link(&text) {
            self.set_link(&l);
        } else if self.link.is_empty() {
            return;
        }
        let plain = BREAK.replace_all(&text, "\n");
        let plain = TAG.replace_all(&plain, "");
        let mut after_id = false;
        for l in plain.lines().filter(|l| !l.trim().is_empty()) {
            if let Some(m) = ID.captures(l) {
                self.set_id(&m[1]);
                after_id = true;
                continue;
            }
            if let Some(m) = PASS.captures(l).or_else(|| BARE_PASS.captures(l).filter(|_| after_id)) {
                self.set_passcode(&m[1]);
            }
            after_id = false;
            if let Some(m) = TAP.captures(l).or_else(|| PIN.captures(l)) {
                self.add_phone(&m[1], &m[2]);
            }
        }
    }

    /// This call without what `there` already says.
    fn beyond(&self, there: &str) -> Call {
        let there = unescape(there);
        let tight: String = there.chars().filter(|c| !matches!(c, ' ' | '-' | '(' | ')' | '.' | '\u{a0}')).collect();
        let has = |s: &str| there.contains(s);
        let has_no = |s: &str| !digits(s).is_empty() && tight.contains(&digits(s));
        let mut c = self.clone();
        if has(&c.link) || known_link(&there).as_ref() == Some(&c.link) {
            c.link.clear();
        }
        if has(&c.id) || (!c.id.contains(char::is_alphabetic) && has_no(&c.id)) {
            c.id.clear();
        }
        if has(&c.passcode) {
            c.passcode.clear();
        }
        c.phones.retain(|(n, p)| !(has_no(n) && (p.is_empty() || has_no(p))));
        c
    }

    /// Put this on a hub event: the link where apps look for it, and all of it into the notes.
    /// What the event says already is not repeated.
    pub fn put_on(&self, e: &mut Comp) {
        let notes = e.text("DESCRIPTION").trim_end().to_string();
        let more = self.beyond(&format!("{notes}\n{}", e.text("LOCATION")));
        if e.text("LOCATION").trim().is_empty() && !self.link.is_empty() {
            e.set("LOCATION", &self.link);
        }
        if !more.is_empty() {
            let gap = if notes.is_empty() { "" } else { "\n\n" };
            e.set("DESCRIPTION", &format!("{notes}{gap}{HEADING}\n{}", more.text()));
        }
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect()
}

/// Everything an event says about its call.
pub fn of(e: &Comp) -> Call {
    let mut c = Call::parse(e.text(CALL));
    for n in ["X-CONFERENCE-LINK", "X-GOOGLE-CONFERENCE", "X-MICROSOFT-SKYPETEAMSMEETINGURL"] {
        c.set_link(e.text(n));
    }
    for p in e.all("CONFERENCE") {
        if p.val.trim_start().starts_with("tel:") {
            c.add_tel(&p.val);
        } else {
            c.set_link(&p.val);
        }
    }
    for n in ["URL", "LOCATION"] {
        if let Some(l) = known_link(&unescape(e.text(n))) {
            c.set_link(&l);
        }
    }
    c.scan(e.text("LOCATION"));
    c.scan(e.text("DESCRIPTION"));
    c
}

pub fn of_main(cal: &Cal) -> Call {
    cal.main().map(of).unwrap_or_default()
}

/// Add `call` to every part of an event that has none of its own.
pub fn lend(cal: &mut Cal, call: &Call) {
    for e in cal.events_mut().filter(|e| !e.cancelled()) {
        if of(e).is_empty() {
            call.put_on(e);
        }
    }
}

/// The owner's own event without what was added to it. `added` is `Call::text` of that.
pub fn take_back(cal: &mut Cal, added: &str) {
    let mark = cal.main().map(|m| m.text(CALL).to_string()).unwrap_or_default();
    let added = if mark.is_empty() { added } else { &mark };
    let link = Call::parse(added).link;
    let block = format!("{HEADING}\n{added}");
    for e in cal.events_mut() {
        e.remove(CALL);
        if added.is_empty() {
            continue;
        }
        if !link.is_empty() && e.text("LOCATION").trim() == link {
            e.remove("LOCATION");
        }
        let notes = e.text("DESCRIPTION").replace('\r', "");
        if let Some((a, z)) = notes.split_once(&block) {
            let (a, z) = (a.trim_end(), z.trim_start_matches('\n').trim_end());
            let left = if a.is_empty() || z.is_empty() { format!("{a}{z}") } else { format!("{a}\n\n{z}") };
            if left.is_empty() {
                e.remove("DESCRIPTION");
            } else {
                e.set("DESCRIPTION", &left);
            }
        }
    }
}

/// What the other fingerprints leave out, for sources whose version is made from the content.
pub fn details_fp(cal: &Cal) -> String {
    let mut s = String::new();
    for e in cal.events() {
        s.push_str(&format!("{:?}|{}|", e.rid().map(|r| r.utc()), of(e).text()));
        for a in e.all("ATTENDEE") {
            s.push_str(&format!("{}={};", a.address(), crate::guests::answer(a)));
        }
    }
    hash(&s)
}
