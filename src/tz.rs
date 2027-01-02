//! Time zone names: IANA names, vendor prefixes, Windows names, and embedded definitions.
use crate::ics::{parse_naive, Comp};
use chrono::{DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use std::sync::OnceLock;

static DEFAULT: OnceLock<Tz> = OnceLock::new();

/// Zone used for floating times and for display. Set once from the bootstrap file.
pub fn default_tz() -> Tz {
    *DEFAULT.get().unwrap_or(&chrono_tz::America::Chicago)
}
pub fn set_default(tz: Tz) {
    let _ = DEFAULT.set(tz);
}

/// Local wall time to UTC. Ambiguous times take the first instant; times in a gap move forward.
pub fn to_utc(tz: Tz, n: NaiveDateTime) -> DateTime<Utc> {
    match tz.from_local_datetime(&n) {
        LocalResult::Single(d) => d.with_timezone(&Utc),
        LocalResult::Ambiguous(a, _) => a.with_timezone(&Utc),
        LocalResult::None => {
            let before = tz.offset_from_utc_datetime(&(n - Duration::hours(12))).fix();
            Utc.from_utc_datetime(&(n - Duration::seconds(before.local_minus_utc() as i64)))
        }
    }
}

/// Resolve a TZID, using the VTIMEZONE definitions of the calendar when the name is unknown.
pub fn resolve(tzid: &str, defs: &[&Comp], year: i32) -> Tz {
    if let Some(z) = by_name(tzid) {
        return z;
    }
    let def = defs.iter().find(|c| c.get("TZID") == Some(tzid));
    if let Some(def) = def {
        if let Some(z) = def.get("X-LIC-LOCATION").and_then(by_name) {
            return z;
        }
        if let Some(z) = match_definition(def, year) {
            return z;
        }
    }
    default_tz()
}

fn by_name(name: &str) -> Option<Tz> {
    let name = name.trim().trim_matches('"');
    if let Ok(z) = name.parse::<Tz>() {
        return Some(z);
    }
    if let Some((_, z)) = WINDOWS.iter().find(|(w, _)| w.eq_ignore_ascii_case(name)) {
        return z.parse().ok();
    }
    // "/mozilla.org/20050126_1/Europe/Berlin", "tzone://Microsoft/Utc"
    if name.to_ascii_lowercase().ends_with("microsoft/utc") {
        return Some(Tz::UTC);
    }
    let parts: Vec<&str> = name.split('/').collect();
    (1..parts.len()).filter(|i| parts.len() - i >= 2).find_map(|i| parts[i..].join("/").parse().ok())
}

fn parse_offset(s: &str) -> Option<i64> {
    let (sign, d) = match s.split_at_checked(1)? {
        ("-", d) => (-1, d),
        ("+", d) => (1, d),
        _ => (1, s),
    };
    let n = |r: std::ops::Range<usize>| d.get(r).and_then(|x| x.parse::<i64>().ok());
    Some(sign * (n(0..2)? * 3600 + n(2..4)? * 60 + n(4..6).unwrap_or(0)))
}

/// Transitions (instant, offset after) that a VTIMEZONE defines around `year`.
fn transitions(def: &Comp, year: i32) -> Option<(i64, Vec<(DateTime<Utc>, i64)>)> {
    let mut out = vec![];
    let mut standard = None;
    for c in def.comps.iter().filter(|c| c.name == "STANDARD" || c.name == "DAYLIGHT") {
        let from = parse_offset(c.get("TZOFFSETFROM")?)?;
        let to = parse_offset(c.get("TZOFFSETTO")?)?;
        if c.name == "STANDARD" || standard.is_none() {
            standard = Some(to);
        }
        let start = parse_naive(c.get("DTSTART")?)?;
        let mut push = |local: NaiveDateTime| out.push((Utc.from_utc_datetime(&local) - Duration::seconds(from), to));
        match c.get("RRULE") {
            Some(rule) => {
                let y = start.year().max(year - 2);
                let day = if start.year() < y { NaiveDate::from_ymd_opt(y, 1, 1)? } else { start.date() };
                let first = day.and_time(start.time());
                let until = Utc.with_ymd_and_hms(year + 2, 1, 1, 0, 0, 0).single()?;
                for d in crate::ics::expand_rule(Tz::UTC, first, false, rule, None, Some(until), 20) {
                    push(d.naive_utc());
                }
            }
            None => push(start),
        }
        for r in c.all("RDATE") {
            for v in r.val.split(',') {
                if let Some(n) = parse_naive(v) {
                    push(n);
                }
            }
        }
    }
    out.sort();
    Some((standard?, out))
}

fn match_definition(def: &Comp, year: i32) -> Option<Tz> {
    let (base, trans) = transitions(def, year)?;
    let from = Utc.with_ymd_and_hms(year, 1, 1, 12, 0, 0).single()?;
    let want: Vec<(DateTime<Utc>, i64)> = (0..61)
        .map(|w| {
            let t = from + Duration::days(w * 6);
            (t, trans.iter().rev().find(|(x, _)| *x <= t).map_or(base, |x| x.1))
        })
        .collect();
    let fits = |z: &Tz| want.iter().all(|(t, o)| z.offset_from_utc_datetime(&t.naive_utc()).fix().local_minus_utc() as i64 == *o);
    if fits(&default_tz()) {
        return Some(default_tz());
    }
    WINDOWS.iter().filter_map(|(_, z)| z.parse().ok()).find(|z| fits(z)).or_else(|| chrono_tz::TZ_VARIANTS.iter().copied().find(|z| fits(z)))
}

fn fmt_offset(s: i32) -> String {
    let a = s.abs();
    format!("{}{:02}{:02}", if s < 0 { '-' } else { '+' }, a / 3600, a % 3600 / 60)
}

/// A VTIMEZONE for an IANA zone, valid from `year` on under the rules in force that year. It begins
/// with the changes of the year before: the time before the first change of `year` needs one too.
pub fn definition(tz: Tz, year: i32) -> Comp {
    let mut def = Comp::new("VTIMEZONE");
    def.set("TZID", tz.name());
    let off = |t: DateTime<Utc>| tz.offset_from_utc_datetime(&t.naive_utc()).fix().local_minus_utc();
    let start = Utc.with_ymd_and_hms(year, 1, 1, 0, 0, 0).unwrap();
    let mut found = vec![];
    for d in 0..366 {
        let (mut lo, mut hi) = (start + Duration::days(d), start + Duration::days(d + 1));
        if off(lo) == off(hi) {
            continue;
        }
        while hi - lo > Duration::minutes(1) {
            let mid = lo + (hi - lo) / 2;
            if off(mid) == off(lo) {
                lo = mid
            } else {
                hi = mid
            }
        }
        found.push((hi, off(lo), off(hi)));
    }
    if found.len() != 2 {
        let o = fmt_offset(off(start));
        let mut c = Comp::new("STANDARD");
        c.set("DTSTART", "19700101T000000");
        c.set("TZOFFSETFROM", &o);
        c.set("TZOFFSETTO", &o);
        def.comps.push(c);
        return def;
    }
    for (at, from, to) in found {
        let mut c = Comp::new(if to > from { "DAYLIGHT" } else { "STANDARD" });
        let local = (at + Duration::seconds(from as i64 + 30)).naive_utc();
        let last = local.date() + Duration::days(7);
        let nth = if last.month() != local.month() { -1 } else { (local.day() as i32 - 1) / 7 + 1 };
        let wd = match local.weekday() {
            Weekday::Mon => "MO",
            Weekday::Tue => "TU",
            Weekday::Wed => "WE",
            Weekday::Thu => "TH",
            Weekday::Fri => "FR",
            Weekday::Sat => "SA",
            Weekday::Sun => "SU",
        };
        let on = |n| NaiveDate::from_weekday_of_month_opt(year - 1, local.month(), local.weekday(), n);
        let first = if nth < 0 { on(5).or(on(4)) } else { on(nth as u8) }.unwrap_or(local.date());
        c.set("DTSTART", &first.and_time(local.time()).format("%Y%m%dT%H%M00").to_string());
        c.set("TZOFFSETFROM", &fmt_offset(from));
        c.set("TZOFFSETTO", &fmt_offset(to));
        c.set("RRULE", &format!("FREQ=YEARLY;BYMONTH={};BYDAY={nth}{wd}", local.month()));
        def.comps.push(c);
    }
    def
}

/// Windows zone names, from the CLDR windowsZones table (territory 001). Common zones first.
pub const WINDOWS: &[(&str, &str)] = &[
    ("Central Standard Time", "America/Chicago"),
    ("Eastern Standard Time", "America/New_York"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Mountain Standard Time", "America/Denver"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("UTC", "Etc/UTC"),
    ("GMT Standard Time", "Europe/London"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("India Standard Time", "Asia/Kolkata"),
    ("China Standard Time", "Asia/Shanghai"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("US Eastern Standard Time", "America/Indiana/Indianapolis"),
    ("Canada Central Standard Time", "America/Regina"),
    ("Dateline Standard Time", "Etc/GMT+12"),
    ("UTC-11", "Etc/GMT+11"),
    ("Aleutian Standard Time", "America/Adak"),
    ("Marquesas Standard Time", "Pacific/Marquesas"),
    ("UTC-09", "Etc/GMT+9"),
    ("UTC-08", "Etc/GMT+8"),
    ("Pacific Standard Time (Mexico)", "America/Tijuana"),
    ("Mountain Standard Time (Mexico)", "America/Mazatlan"),
    ("Yukon Standard Time", "America/Whitehorse"),
    ("Central America Standard Time", "America/Guatemala"),
    ("Easter Island Standard Time", "Pacific/Easter"),
    ("Central Standard Time (Mexico)", "America/Mexico_City"),
    ("SA Pacific Standard Time", "America/Bogota"),
    ("Eastern Standard Time (Mexico)", "America/Cancun"),
    ("Haiti Standard Time", "America/Port-au-Prince"),
    ("Cuba Standard Time", "America/Havana"),
    ("Turks And Caicos Standard Time", "America/Grand_Turk"),
    ("Paraguay Standard Time", "America/Asuncion"),
    ("Venezuela Standard Time", "America/Caracas"),
    ("Central Brazilian Standard Time", "America/Cuiaba"),
    ("SA Western Standard Time", "America/La_Paz"),
    ("Pacific SA Standard Time", "America/Santiago"),
    ("Tocantins Standard Time", "America/Araguaina"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("SA Eastern Standard Time", "America/Cayenne"),
    ("Argentina Standard Time", "America/Buenos_Aires"),
    ("Greenland Standard Time", "America/Godthab"),
    ("Montevideo Standard Time", "America/Montevideo"),
    ("Magallanes Standard Time", "America/Punta_Arenas"),
    ("Saint Pierre Standard Time", "America/Miquelon"),
    ("Bahia Standard Time", "America/Bahia"),
    ("UTC-02", "Etc/GMT+2"),
    ("Azores Standard Time", "Atlantic/Azores"),
    ("Cape Verde Standard Time", "Atlantic/Cape_Verde"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("Sao Tome Standard Time", "Africa/Sao_Tome"),
    ("Morocco Standard Time", "Africa/Casablanca"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("Jordan Standard Time", "Asia/Amman"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("Middle East Standard Time", "Asia/Beirut"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("Syria Standard Time", "Asia/Damascus"),
    ("West Bank Standard Time", "Asia/Hebron"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("FLE Standard Time", "Europe/Kiev"),
    ("South Sudan Standard Time", "Africa/Juba"),
    ("Kaliningrad Standard Time", "Europe/Kaliningrad"),
    ("Sudan Standard Time", "Africa/Khartoum"),
    ("Libya Standard Time", "Africa/Tripoli"),
    ("Namibia Standard Time", "Africa/Windhoek"),
    ("Arabic Standard Time", "Asia/Baghdad"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("Belarus Standard Time", "Europe/Minsk"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("E. Africa Standard Time", "Africa/Nairobi"),
    ("Iran Standard Time", "Asia/Tehran"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Astrakhan Standard Time", "Europe/Astrakhan"),
    ("Azerbaijan Standard Time", "Asia/Baku"),
    ("Russia Time Zone 3", "Europe/Samara"),
    ("Mauritius Standard Time", "Indian/Mauritius"),
    ("Saratov Standard Time", "Europe/Saratov"),
    ("Georgian Standard Time", "Asia/Tbilisi"),
    ("Volgograd Standard Time", "Europe/Volgograd"),
    ("Caucasus Standard Time", "Asia/Yerevan"),
    ("Afghanistan Standard Time", "Asia/Kabul"),
    ("West Asia Standard Time", "Asia/Tashkent"),
    ("Ekaterinburg Standard Time", "Asia/Yekaterinburg"),
    ("Pakistan Standard Time", "Asia/Karachi"),
    ("Qyzylorda Standard Time", "Asia/Qyzylorda"),
    ("Sri Lanka Standard Time", "Asia/Colombo"),
    ("Nepal Standard Time", "Asia/Kathmandu"),
    ("Central Asia Standard Time", "Asia/Bishkek"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("Omsk Standard Time", "Asia/Omsk"),
    ("Myanmar Standard Time", "Asia/Yangon"),
    ("SE Asia Standard Time", "Asia/Bangkok"),
    ("Altai Standard Time", "Asia/Barnaul"),
    ("W. Mongolia Standard Time", "Asia/Hovd"),
    ("North Asia Standard Time", "Asia/Krasnoyarsk"),
    ("N. Central Asia Standard Time", "Asia/Novosibirsk"),
    ("Tomsk Standard Time", "Asia/Tomsk"),
    ("North Asia East Standard Time", "Asia/Irkutsk"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("W. Australia Standard Time", "Australia/Perth"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("Ulaanbaatar Standard Time", "Asia/Ulaanbaatar"),
    ("Aus Central W. Standard Time", "Australia/Eucla"),
    ("Transbaikal Standard Time", "Asia/Chita"),
    ("North Korea Standard Time", "Asia/Pyongyang"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Yakutsk Standard Time", "Asia/Yakutsk"),
    ("Cen. Australia Standard Time", "Australia/Adelaide"),
    ("AUS Central Standard Time", "Australia/Darwin"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("West Pacific Standard Time", "Pacific/Port_Moresby"),
    ("Tasmania Standard Time", "Australia/Hobart"),
    ("Vladivostok Standard Time", "Asia/Vladivostok"),
    ("Lord Howe Standard Time", "Australia/Lord_Howe"),
    ("Bougainville Standard Time", "Pacific/Bougainville"),
    ("Russia Time Zone 10", "Asia/Srednekolymsk"),
    ("Magadan Standard Time", "Asia/Magadan"),
    ("Norfolk Standard Time", "Pacific/Norfolk"),
    ("Sakhalin Standard Time", "Asia/Sakhalin"),
    ("Central Pacific Standard Time", "Pacific/Guadalcanal"),
    ("Russia Time Zone 11", "Asia/Kamchatka"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("UTC+12", "Etc/GMT-12"),
    ("Fiji Standard Time", "Pacific/Fiji"),
    ("Chatham Islands Standard Time", "Pacific/Chatham"),
    ("UTC+13", "Etc/GMT-13"),
    ("Tonga Standard Time", "Pacific/Tongatapu"),
    ("Samoa Standard Time", "Pacific/Apia"),
    ("Line Islands Standard Time", "Pacific/Kiritimati"),
];
