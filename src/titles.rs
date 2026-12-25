//! Rules on the titles of a customer's events: a regular expression and what to do with a match.
use crate::db::Source;
use crate::ics::{Cal, Comp, RULE};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

/// `value` belongs to the action, for example the category to set.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TitleRule {
    pub pattern: String,
    pub action: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    /// On the hub, but marked free.
    Free,
    /// Takes time, even all-day or marked free.
    Block,
    /// Neither on the hub nor held.
    Skip,
    Category,
}

pub struct Action {
    pub id: &'static str,
    pub label: &'static str,
    pub effect: Effect,
}

/// A new action needs a line here, an effect, and its handling in `judge`.
pub const ACTIONS: [Action; 4] = [
    Action { id: "free", label: "Do not block time", effect: Effect::Free },
    Action { id: "block", label: "Block time", effect: Effect::Block },
    Action { id: "skip", label: "Do not copy", effect: Effect::Skip },
    Action { id: "category", label: "Set category", effect: Effect::Category },
];

const LONGEST: usize = 500;

impl TitleRule {
    pub fn effect(&self) -> Option<Effect> {
        ACTIONS.iter().find(|a| a.id == self.action).map(|a| a.effect)
    }

    /// The pattern, ready to use. Patterns are taken as written: a space at the end counts.
    pub fn regex(&self) -> Result<Regex, String> {
        // Every event of a reading is tested, so each pattern is compiled once.
        static SEEN: Mutex<Option<HashMap<String, Regex>>> = Mutex::new(None);
        if self.pattern.is_empty() {
            return Err("the pattern is empty".into());
        }
        if self.pattern.chars().count() > LONGEST {
            return Err(format!("the pattern is longer than {LONGEST} characters"));
        }
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let seen = seen.get_or_insert_default();
        if let Some(r) = seen.get(&self.pattern) {
            return Ok(r.clone());
        }
        let r = Regex::new(&self.pattern).map_err(|e| {
            // The last line says what is wrong; those before it draw the place.
            let e = e.to_string();
            let why = e.lines().last().unwrap_or("").trim().trim_start_matches("error: ").to_string();
            format!("the pattern is not valid: {why}")
        })?;
        if seen.len() >= 200 {
            seen.clear();
        }
        seen.insert(self.pattern.clone(), r.clone());
        Ok(r)
    }

    fn matches(&self, title: &str) -> bool {
        self.regex().is_ok_and(|r| r.is_match(title))
    }
}

/// The rules in their stored form, or which one is wrong and why.
pub fn check(rules: &[TitleRule]) -> Result<String, String> {
    for (i, r) in rules.iter().enumerate() {
        let wrong = match r.effect() {
            None => Some("choose an action".to_string()),
            Some(Effect::Category) if r.value.trim().is_empty() => Some("the category is empty".into()),
            _ => r.regex().err(),
        };
        if let Some(w) = wrong {
            return Err(format!("Not saved. Title rule {}: {w}", i + 1));
        }
    }
    Ok(serde_json::to_string(rules).expect("rules are plain text"))
}

pub fn of(src: &Source) -> Vec<TitleRule> {
    serde_json::from_str(&src.title_rules).unwrap_or_else(|e| {
        tracing::error!(source_id = src.id, error = %e, "the title rules cannot be read");
        vec![]
    })
}

/// Apply the source's rules to an event that still has its titles, and return its category.
/// Time and copying are decided for each occurrence, the category by the title of the series.
/// `declined` events never take time.
pub fn judge(src: &Source, cal: &mut Cal, declined: impl Fn(&Comp) -> bool) -> String {
    let rules = of(src);
    let title = cal.summary();
    for c in cal.events_mut() {
        c.remove(RULE);
        if c.cancelled() {
            continue;
        }
        let no = declined(c);
        if no {
            c.set("TRANSP", "TRANSPARENT");
        }
        // These three exclude each other: the first match counts.
        let first = rules.iter().filter(|r| r.matches(c.text("SUMMARY"))).filter_map(TitleRule::effect).find(|e| *e != Effect::Category);
        match first {
            Some(Effect::Free) => c.set("TRANSP", "TRANSPARENT"),
            Some(Effect::Block) if !no => {
                c.set("TRANSP", "OPAQUE");
                c.set(RULE, "BLOCK");
            }
            Some(Effect::Skip) => c.set(RULE, "SKIP"),
            _ => {}
        }
    }
    let own = rules.iter().find(|r| r.effect() == Some(Effect::Category) && r.matches(&title));
    own.map_or(src.category.clone(), |r| r.value.trim().to_string())
}

/// What a rule matches among the events still to come.
#[derive(Default)]
pub struct Found {
    pub error: String,
    pub count: usize,
    /// First matching occurrence of each event, in order. Empty when titles are not to be copied.
    pub items: Vec<Hit>,
}

pub struct Hit {
    pub start: i64,
    pub all_day: bool,
    pub series: bool,
    pub title: String,
}

/// Add to `found`, one per rule, what the rules match in `cal` after `from`.
pub fn collect(rules: &[TitleRule], cal: &Cal, from: i64, titles: bool, found: &mut [Found]) {
    let at = chrono::DateTime::from_timestamp(from, 0);
    let mut dates = None;
    for (r, f) in rules.iter().zip(found) {
        let Ok(re) = r.regex() else { continue };
        if !cal.events().any(|c| re.is_match(c.text("SUMMARY"))) {
            continue;
        }
        let dates = dates.get_or_insert_with(|| cal.occurrences(at, None, 400).0);
        let Some(o) = dates.iter().find(|o| re.is_match(&o.summary)) else { continue };
        f.count += 1;
        if titles {
            f.items.push(Hit { start: o.start.timestamp(), all_day: cal.all_day(), series: cal.is_series(), title: o.summary.clone() });
        }
    }
}
