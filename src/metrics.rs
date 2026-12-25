//! Prometheus metrics. Labels carry source ids, never names or titles.
use prometheus::{Encoder, IntCounter, IntCounterVec, IntGauge, Opts, Registry, TextEncoder};

pub struct Metrics {
    registry: Registry,
    pub polls: IntCounterVec,
    pub writes: IntCounter,
    pub mails: IntCounterVec,
    pub api_calls: IntCounterVec,
    pub open_alerts: IntGauge,
    pub waiting_events: IntGauge,
}

impl Default for Metrics {
    fn default() -> Self {
        let registry = Registry::new();
        let vec = |n: &str, h: &str, l: &[&str]| IntCounterVec::new(Opts::new(n, h), l).unwrap();
        let m = Metrics {
            polls: vec("calmirror_polls_total", "Polls by source and result", &["source", "result"]),
            writes: IntCounter::new("calmirror_calendar_writes_total", "Writes and deletions made on calendars").unwrap(),
            mails: vec("calmirror_mails_total", "Mail sending attempts by result", &["result"]),
            api_calls: vec("calmirror_api_calls_total", "Agent API calls by status", &["status"]),
            open_alerts: IntGauge::new("calmirror_open_alerts", "Alerts that are open").unwrap(),
            waiting_events: IntGauge::new("calmirror_waiting_events", "Events with a write still to be made").unwrap(),
            registry,
        };
        let r = &m.registry;
        r.register(Box::new(m.polls.clone())).unwrap();
        r.register(Box::new(m.writes.clone())).unwrap();
        r.register(Box::new(m.mails.clone())).unwrap();
        r.register(Box::new(m.api_calls.clone())).unwrap();
        r.register(Box::new(m.open_alerts.clone())).unwrap();
        r.register(Box::new(m.waiting_events.clone())).unwrap();
        m
    }
}

impl Metrics {
    pub fn text(&self) -> String {
        let mut b = vec![];
        let _ = TextEncoder::new().encode(&self.registry.gather(), &mut b);
        String::from_utf8(b).unwrap_or_default()
    }
}
