//! Category rules.
use crate::db::{Rule, Signature};
use crate::ics::Cal;

/// The parts of an event a rule can look at.
pub struct Facts<'a> {
    pub cal: &'a Cal,
    pub invited: &'a str,
}

fn field(cal: &Cal, name: &str) -> String {
    let Some(m) = cal.main() else { return String::new() };
    match name {
        "organizer" => format!("{} {}", cal.organizer(), m.text("X-CREATOR")),
        "uid" => m.text("UID").to_string(),
        "summary" => m.text("SUMMARY").to_string(),
        "description" => m.text("DESCRIPTION").to_string(),
        _ => String::new(),
    }
    .to_lowercase()
}

fn matches(r: &Rule, f: &Facts, sigs: &[Signature]) -> bool {
    let pat = r.pattern.trim().to_lowercase();
    match r.kind.as_str() {
        "fallback" => true,
        _ if pat.is_empty() => false,
        "created_by" => sigs
            .iter()
            .filter(|s| s.name.to_lowercase() == pat)
            .any(|s| !s.pattern.is_empty() && field(f.cal, &s.match_field).contains(&s.pattern.to_lowercase())),
        "organizer_domain" => {
            let org = f.cal.organizer();
            org.rsplit_once('@').is_some_and(|(_, d)| d == pat || d.ends_with(&format!(".{pat}")))
        }
        "invited_address" => f.invited == pat,
        _ => false,
    }
}

/// First matching category, in position order. `rules` is already ordered, fallback last.
pub fn category(rules: &[Rule], sigs: &[Signature], f: &Facts) -> String {
    rules.iter().find(|r| matches(r, f, sigs)).map(|r| r.category.clone()).unwrap_or_default()
}
