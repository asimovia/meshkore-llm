//! Pool history for the dashboard: what the pool did over the last hours
//! and days, kept across restarts.
//!
//! Four rings: one-minute buckets for six hours, fifteen-minute buckets
//! for seven days, hours for thirty days and days for ten years. Every
//! closed minute is folded into the quarter, hour and day it belongs to,
//! so each longer bucket is exactly the sum of its minutes. Each bucket
//! holds aggregates only: requests at the front door by plan (`internal`,
//! `metered`, `demo`, `none` for no valid key) and outcome (`ok`, `4xx`,
//! `5xx`, `not_serving`, `queue_full`), what the heads finished (front door
//! and the members' own endpoints), tokens in and out, tokens per second
//! (mean and median of the 2 s samples), time to the first byte, the
//! longest queue, machines lending, copies serving and their machines, and
//! the model. No key, holder, prompt or address is ever recorded, so
//! `GET /pool/v1/history` can be public.
//!
//! Saved as JSON to `HYVERK_HISTORY_FILE` (default `hyverk-history.json`
//! beside `HYVERK_CREDITS_FILE`, else in `HYVERK_STATE_DIR`) from the tick
//! loop and when the hub stops; loaded at start.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tracing::{info, warn};

pub const MINUTE: u64 = 60;
pub const QUARTER: u64 = 900;
pub const MINUTES_KEPT: usize = 6 * 60;
pub const QUARTERS_KEPT: usize = 7 * 24 * 4;
pub const HOUR: u64 = 3600;
pub const DAY: u64 = 86400;
pub const HOURS_KEPT: usize = 30 * 24;
pub const DAYS_KEPT: usize = 3650;
/// The windows `GET /pool/v1/history` answers, shortest first.
pub const WINDOWS: [&str; 6] = ["1h", "6h", "24h", "7d", "30d", "all"];
/// A gap between samples longer than this (the hub was down) is not
/// counted as observed time.
const MAX_SAMPLE_GAP: u64 = 10;

pub const PLANS: [&str; 4] = ["internal", "metered", "demo", "none"];
pub const OUTCOMES: [&str; 5] = ["ok", "4xx", "5xx", "not_serving", "queue_full"];

/// Anything that is not one of the known plans counts as `none`: a holder
/// name or a key never reaches the history.
pub fn plan_label(plan: &str) -> &'static str {
    PLANS.iter().find(|p| **p == plan).copied().unwrap_or("none")
}

/// The outcome of a front-door answer from its status and error type.
pub fn outcome(status: u16, kind: &str) -> &'static str {
    match (status, kind) {
        (_, "pool_unavailable") => "not_serving",
        (_, "pool_busy") => "queue_full",
        (200..=399, _) => "ok",
        (400..=499, _) => "4xx",
        _ => "5xx",
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Bucket {
    /// Start, Unix seconds.
    pub t: u64,
    /// Length: 60 or 900.
    pub secs: u64,
    /// Front door: plan → outcome → requests.
    #[serde(default)]
    pub requests: BTreeMap<String, BTreeMap<String, u64>>,
    /// Requests the heads finished, front door and members' endpoints.
    #[serde(default)]
    pub head_requests: u64,
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
    #[serde(default)]
    pub tps_avg: f64,
    #[serde(default)]
    pub tps_p50: f64,
    /// Samples behind `tps_avg` (weights the roll-up).
    #[serde(default)]
    pub tps_n: u64,
    /// The highest sample: the network's peak output rate (1-minute
    /// average, all clusters) in the bucket. 0 in buckets saved before it.
    #[serde(default)]
    pub tps_max: f64,
    #[serde(default)]
    pub ttfb_ms_avg: f64,
    #[serde(default)]
    pub ttfb_n: u64,
    #[serde(default)]
    pub queue_max: u64,
    #[serde(default)]
    pub lending: u64,
    #[serde(default)]
    pub clusters: u64,
    #[serde(default)]
    pub members: u64,
    /// Machines connected, lending or not (most seen in the bucket).
    #[serde(default)]
    pub online: u64,
    /// Memory lent by the machines lending (most seen in the bucket).
    #[serde(default)]
    pub lent_bytes: u64,
    /// Seconds observed, and of those, seconds with a copy serving.
    #[serde(default)]
    pub observed_secs: u64,
    #[serde(default)]
    pub serving_secs: u64,
    #[serde(default)]
    pub model: Option<String>,
    /// Tokens-per-second samples of the open minute; summarised on close.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub samples: Vec<f64>,
}

impl Bucket {
    fn new(t: u64, secs: u64) -> Self {
        Self { t, secs, ..Default::default() }
    }

    /// Summarise the samples of a minute.
    fn close(&mut self) {
        if !self.samples.is_empty() {
            let mut s = std::mem::take(&mut self.samples);
            s.sort_by(f64::total_cmp);
            self.tps_n = s.len() as u64;
            self.tps_avg = s.iter().sum::<f64>() / s.len() as f64;
            self.tps_p50 = s[s.len() / 2];
            self.tps_max = s[s.len() - 1];
        }
    }

    /// Fold a closed minute into a longer bucket.
    fn absorb(&mut self, m: &Bucket) {
        for (plan, outcomes) in &m.requests {
            let e = self.requests.entry(plan.clone()).or_default();
            for (o, n) in outcomes {
                *e.entry(o.clone()).or_default() += n;
            }
        }
        self.head_requests += m.head_requests;
        self.tokens_in += m.tokens_in;
        self.tokens_out += m.tokens_out;
        let n = self.tps_n + m.tps_n;
        if n > 0 {
            self.tps_avg = (self.tps_avg * self.tps_n as f64 + m.tps_avg * m.tps_n as f64) / n as f64;
            // Median of a quarter, from its minutes' medians: weighted
            // toward the minute with more samples, close enough to show.
            if m.tps_n >= self.tps_n {
                self.tps_p50 = m.tps_p50;
            }
        }
        self.tps_n = n;
        self.tps_max = self.tps_max.max(m.tps_max);
        let n = self.ttfb_n + m.ttfb_n;
        if n > 0 {
            self.ttfb_ms_avg = (self.ttfb_ms_avg * self.ttfb_n as f64 + m.ttfb_ms_avg * m.ttfb_n as f64) / n as f64;
        }
        self.ttfb_n = n;
        self.queue_max = self.queue_max.max(m.queue_max);
        self.lending = self.lending.max(m.lending);
        self.clusters = self.clusters.max(m.clusters);
        self.members = self.members.max(m.members);
        self.online = self.online.max(m.online);
        self.lent_bytes = self.lent_bytes.max(m.lent_bytes);
        self.observed_secs += m.observed_secs;
        self.serving_secs += m.serving_secs;
        if m.model.is_some() {
            self.model = m.model.clone();
        }
    }

    pub fn requests_total(&self) -> u64 {
        self.requests.values().flat_map(|o| o.values()).sum()
    }
}

/// What the hub sees every couple of seconds.
#[derive(Debug, Clone, Default)]
pub struct Gauges {
    pub tokens_per_sec: f64,
    pub queue: u64,
    pub lending: u64,
    pub online: u64,
    pub lent_bytes: u64,
    pub clusters_serving: u64,
    pub members_serving: u64,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    /// Since when, Unix seconds.
    pub since: u64,
    pub requests: u64,
    pub head_requests: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    /// Mean tokens per second while a copy was serving.
    pub avg_tps: f64,
    /// Share of observed time with a copy serving, 0 to 100.
    pub uptime_pct: f64,
    /// The highest output rate sampled (network, 1-minute average), and the
    /// start of the bucket it was in. Counted from when the hub began
    /// keeping it; 0 before.
    #[serde(default)]
    pub tps_max: f64,
    #[serde(default)]
    pub tps_max_at: u64,
    pub observed_secs: u64,
    pub serving_secs: u64,
    #[serde(default)]
    tps_sum: f64,
    #[serde(default)]
    tps_n: u64,
}

impl Totals {
    fn add(&mut self, b: &Bucket) {
        self.requests += b.requests_total();
        self.head_requests += b.head_requests;
        self.tokens_in += b.tokens_in;
        self.tokens_out += b.tokens_out;
        self.observed_secs += b.observed_secs;
        self.serving_secs += b.serving_secs;
        let (sum, n) = if b.samples.is_empty() {
            (b.tps_avg * b.tps_n as f64, b.tps_n)
        } else {
            (b.samples.iter().sum(), b.samples.len() as u64)
        };
        self.tps_sum += sum;
        self.tps_n += n;
        let max = b.samples.iter().copied().fold(b.tps_max, f64::max);
        if max > self.tps_max {
            self.tps_max = max;
            self.tps_max_at = b.t;
        }
        self.finish();
    }

    fn finish(&mut self) {
        self.avg_tps = if self.tps_n > 0 { self.tps_sum / self.tps_n as f64 } else { 0.0 };
        self.uptime_pct =
            if self.observed_secs > 0 { 100.0 * self.serving_secs as f64 / self.observed_secs as f64 } else { 0.0 };
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Rings {
    #[serde(default)]
    minutes: VecDeque<Bucket>,
    #[serde(default)]
    quarters: VecDeque<Bucket>,
    /// The quarter the closed minutes are being folded into.
    #[serde(default)]
    quarter: Option<Bucket>,
    #[serde(default)]
    hours: VecDeque<Bucket>,
    #[serde(default)]
    hour: Option<Bucket>,
    #[serde(default)]
    days: VecDeque<Bucket>,
    #[serde(default)]
    day: Option<Bucket>,
    /// The minute being recorded.
    #[serde(default)]
    open: Option<Bucket>,
    /// Everything since the history began (closed minutes only).
    #[serde(default)]
    totals: Totals,
    #[serde(default)]
    last_sample: u64,
}

impl Rings {
    /// Close what `now` has moved past.
    fn roll(&mut self, now: u64) {
        let minute = now - now % MINUTE;
        if let Some(open) = &self.open {
            if open.t == minute {
                return;
            }
        }
        if let Some(mut done) = self.open.take() {
            done.close();
            self.totals.add(&done);
            self.fold_long(&done);
            push_capped(&mut self.minutes, done, MINUTES_KEPT);
        }
        // A longer bucket whose time is over, with no minute after it (the
        // hub was idle or down), is closed too.
        expire(&mut self.quarter, &mut self.quarters, now, QUARTERS_KEPT);
        expire(&mut self.hour, &mut self.hours, now, HOURS_KEPT);
        expire(&mut self.day, &mut self.days, now, DAYS_KEPT);
        if self.totals.since == 0 {
            self.totals.since = minute;
        }
        self.open = Some(Bucket::new(minute, MINUTE));
    }

    /// Fold a closed minute into its quarter, hour and day.
    fn fold_long(&mut self, done: &Bucket) {
        fold(&mut self.quarter, &mut self.quarters, done, QUARTER, QUARTERS_KEPT);
        fold(&mut self.hour, &mut self.hours, done, HOUR, HOURS_KEPT);
        fold(&mut self.day, &mut self.days, done, DAY, DAYS_KEPT);
    }

    /// A history saved before the hour and day rings existed: build them
    /// from the quarters it kept (each quarter is the exact sum of its
    /// minutes, so an hour of quarters is the exact sum of its minutes).
    fn backfill(&mut self) {
        if !self.hours.is_empty() || !self.days.is_empty() || self.hour.is_some() || self.day.is_some() {
            return;
        }
        let quarters: Vec<Bucket> = self.quarters.iter().chain(self.quarter.iter()).cloned().collect();
        for q in &quarters {
            fold(&mut self.hour, &mut self.hours, q, HOUR, HOURS_KEPT);
            fold(&mut self.day, &mut self.days, q, DAY, DAYS_KEPT);
        }
    }

    fn open(&mut self, now: u64) -> &mut Bucket {
        self.roll(now);
        self.open.as_mut().expect("rolled")
    }

    /// Drop what is older than each ring keeps.
    fn prune(&mut self, now: u64) {
        let keep_m = now.saturating_sub(MINUTES_KEPT as u64 * MINUTE);
        let keep_q = now.saturating_sub(QUARTERS_KEPT as u64 * QUARTER);
        self.minutes.retain(|b| b.t + MINUTE > keep_m);
        self.quarters.retain(|b| b.t + QUARTER > keep_q);
        let keep_h = now.saturating_sub(HOURS_KEPT as u64 * HOUR);
        self.hours.retain(|b| b.t + HOUR > keep_h);
    }
}

/// Fold `done` into the `secs`-long bucket it belongs to, closing the one
/// before into `ring` when `done` starts a new one.
fn fold(slot: &mut Option<Bucket>, ring: &mut VecDeque<Bucket>, done: &Bucket, secs: u64, cap: usize) {
    let t = done.t - done.t % secs;
    if slot.as_ref().is_some_and(|b| b.t != t) {
        push_capped(ring, slot.take().unwrap(), cap);
    }
    slot.get_or_insert_with(|| Bucket::new(t, secs)).absorb(done);
}

/// Close the open longer bucket once `now` is past its end.
fn expire(slot: &mut Option<Bucket>, ring: &mut VecDeque<Bucket>, now: u64, cap: usize) {
    if slot.as_ref().is_some_and(|b| now >= b.t + b.secs) {
        push_capped(ring, slot.take().unwrap(), cap);
    }
}

fn push_capped(ring: &mut VecDeque<Bucket>, b: Bucket, cap: usize) {
    ring.push_back(b);
    while ring.len() > cap {
        ring.pop_front();
    }
}

/// `GET /pool/v1/history`.
#[derive(Debug, Clone, Serialize)]
pub struct View {
    pub window: &'static str,
    pub bucket_secs: u64,
    pub now: u64,
    pub points: Vec<Bucket>,
    /// Sums over `points`: the same window as the charts (its first bucket
    /// may start a little before the window).
    pub totals: Totals,
    pub totals_24h: Totals,
    pub totals_all: Totals,
    /// The windows that hold more than the next shorter one: data goes
    /// back further than that shorter window (always `1h` and `6h` once
    /// there is any).
    pub available: Vec<&'static str>,
}

pub struct History {
    path: Option<PathBuf>,
    rings: Mutex<(Rings, bool)>,
}

/// Where the history lives, from the environment.
pub fn path_from_env() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("HYVERK_HISTORY_FILE")
        .or_else(|| var("HYVERK_CREDITS_FILE").and_then(|c| c.parent().map(|d| d.join("hyverk-history.json"))))
        .or_else(|| var("HYVERK_STATE_DIR").map(|d| d.join("hyverk-history.json")))
}

impl History {
    pub fn open(path: Option<PathBuf>, now: u64) -> Self {
        let mut rings = path.as_deref().map(load).unwrap_or_default();
        rings.backfill();
        rings.prune(now);
        Self { path, rings: Mutex::new((rings, false)) }
    }

    fn with<R>(&self, f: impl FnOnce(&mut Rings) -> R) -> R {
        let mut g = self.rings.lock().unwrap();
        g.1 = true;
        f(&mut g.0)
    }

    /// One front-door answer. `plan` is the key's plan; anything else is
    /// recorded as `none`.
    pub fn record_request(&self, now: u64, plan: &str, outcome: &str, ttfb_ms: Option<u64>) {
        let outcome = OUTCOMES.iter().find(|o| **o == outcome).copied().unwrap_or("5xx");
        self.with(|r| {
            let b = r.open(now);
            *b.requests.entry(plan_label(plan).into()).or_default().entry(outcome.into()).or_default() += 1;
            if let Some(ms) = ttfb_ms {
                b.ttfb_ms_avg = (b.ttfb_ms_avg * b.ttfb_n as f64 + ms as f64) / (b.ttfb_n + 1) as f64;
                b.ttfb_n += 1;
            }
        });
    }

    /// What the heads report having finished since their last report.
    pub fn record_heads(&self, now: u64, requests: u64, tokens_in: u64, tokens_out: u64) {
        if requests == 0 && tokens_in == 0 && tokens_out == 0 {
            return;
        }
        self.with(|r| {
            let b = r.open(now);
            b.head_requests += requests;
            b.tokens_in += tokens_in;
            b.tokens_out += tokens_out;
        });
    }

    /// The gauges, every couple of seconds.
    pub fn sample(&self, now: u64, g: &Gauges) {
        self.with(|r| {
            let gap = now.saturating_sub(r.last_sample);
            r.last_sample = now;
            let b = r.open(now);
            if (1..=MAX_SAMPLE_GAP).contains(&gap) {
                b.observed_secs += gap;
                if g.clusters_serving > 0 {
                    b.serving_secs += gap;
                }
            }
            if g.clusters_serving > 0 {
                b.samples.push(g.tokens_per_sec.max(0.0));
            }
            b.queue_max = b.queue_max.max(g.queue);
            b.lending = b.lending.max(g.lending);
            b.online = b.online.max(g.online);
            b.lent_bytes = b.lent_bytes.max(g.lent_bytes);
            b.clusters = b.clusters.max(g.clusters_serving);
            b.members = b.members.max(g.members_serving);
            if g.model.is_some() {
                b.model = g.model.clone();
            }
        });
    }

    /// The public view of `window`, one of [`WINDOWS`].
    pub fn view(&self, window: &str, now: u64) -> Option<View> {
        let (window, span, bucket) = match window {
            "1h" => ("1h", HOUR, MINUTE),
            "6h" => ("6h", 6 * HOUR, MINUTE),
            "24h" => ("24h", 24 * HOUR, QUARTER),
            "7d" => ("7d", 7 * DAY, QUARTER),
            "30d" => ("30d", 30 * DAY, HOUR),
            "all" => ("all", u64::MAX, DAY),
            _ => return None,
        };
        let mut g = self.rings.lock().unwrap();
        let r = &mut g.0;
        r.roll(now);
        let from = now.saturating_sub(span);
        let mut open = r.open.clone().unwrap_or_default();
        open.close();
        let coarse = |ring: &VecDeque<Bucket>, slot: &Option<Bucket>, secs: u64| -> Vec<Bucket> {
            let mut q = slot.clone().unwrap_or_else(|| Bucket::new(now - now % secs, secs));
            q.absorb(&open);
            ring.iter().cloned().chain(std::iter::once(q)).filter(|b| b.t + b.secs > from).collect()
        };
        let points: Vec<Bucket> = match bucket {
            MINUTE => {
                r.minutes.iter().cloned().chain(std::iter::once(open.clone())).filter(|b| b.t + b.secs > from).collect()
            }
            QUARTER => coarse(&r.quarters, &r.quarter, QUARTER),
            HOUR => coarse(&r.hours, &r.hour, HOUR),
            _ => coarse(&r.days, &r.day, DAY),
        };
        let mut totals =
            Totals { since: points.first().map_or(now, |b| b.t.max(from).max(r.totals.since)), ..Default::default() };
        for b in &points {
            totals.add(b);
        }
        // 24 h totals from the quarters, the folding quarter and the open
        // minute: every closed minute is in exactly one of them.
        let day_from = now.saturating_sub(24 * 3600);
        let mut totals_24h = Totals { since: day_from, ..Default::default() };
        for b in r.quarters.iter().chain(r.quarter.iter()).filter(|b| b.t + b.secs > day_from) {
            totals_24h.add(b);
        }
        totals_24h.add(&open);
        let mut totals_all = r.totals.clone();
        totals_all.add(&open);
        let since = r.totals.since;
        let age = if since > 0 { now.saturating_sub(since) } else { 0 };
        let available = WINDOWS
            .iter()
            .zip([0, 0, 6 * HOUR, 24 * HOUR, 7 * DAY, 30 * DAY])
            .filter(|(_, need)| since > 0 && age > *need)
            .map(|(w, _)| *w)
            .collect();
        let points = points.into_iter().map(|mut b| {
            b.samples.clear();
            b
        });
        Some(View { window, bucket_secs: bucket, now, points: points.collect(), totals, totals_24h, totals_all, available })
    }

    /// Save when anything changed since the last save.
    pub fn flush(&self) {
        let Some(path) = &self.path else { return };
        let json = {
            let mut g = self.rings.lock().unwrap();
            if !g.1 {
                return;
            }
            g.1 = false;
            serde_json::to_vec(&g.0)
        };
        let Ok(json) = json else { return };
        let tmp = path.with_extension("tmp");
        if let Err(e) = std::fs::write(&tmp, &json).and_then(|_| std::fs::rename(&tmp, path)) {
            warn!(path = %path.display(), error = %e, "History not saved; will retry");
            self.rings.lock().unwrap().1 = true;
        }
    }
}

fn load(path: &Path) -> Rings {
    let Ok(text) = std::fs::read_to_string(path) else { return Rings::default() };
    match serde_json::from_str::<Rings>(&text) {
        Ok(r) => {
            info!(path = %path.display(), minutes = r.minutes.len(), quarters = r.quarters.len(), "History loaded");
            r
        }
        Err(e) => {
            warn!(path = %path.display(), error = %e, "History file unreadable; starting a new one");
            let _ = std::fs::rename(path, path.with_extension("corrupt"));
            Rings::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_795_600_800; // a quarter boundary

    fn gauges(tps: f64) -> Gauges {
        Gauges {
            tokens_per_sec: tps,
            queue: 2,
            lending: 3,
            online: 4,
            lent_bytes: 96 << 30,
            clusters_serving: 1,
            members_serving: 2,
            model: Some("qwen".into()),
        }
    }

    /// Minutes close into the 1-min ring and fold into their quarter; a
    /// quarter is the sum of its minutes; medians and maxima come out right.
    #[test]
    fn minutes_roll_up_into_quarters() {
        let h = History::open(None, T0);
        for m in 0..16u64 {
            let t = T0 + m * 60;
            for s in 0..30u64 {
                h.sample(t + s * 2, &gauges(if s < 20 { 4.0 } else { 10.0 }));
            }
            h.record_request(t + 5, "internal", "ok", Some(800));
            h.record_request(t + 6, "metered", "not_serving", None);
            h.record_heads(t + 7, 2, 100, 50);
        }
        let v = h.view("6h", T0 + 16 * 60 + 1).unwrap();
        assert_eq!(v.bucket_secs, 60);
        assert_eq!(v.points.len(), 17, "16 closed minutes and the open one");
        let first = &v.points[0];
        assert_eq!(first.requests["internal"]["ok"], 1);
        assert_eq!(first.requests["metered"]["not_serving"], 1);
        assert_eq!((first.head_requests, first.tokens_in, first.tokens_out), (2, 100, 50));
        assert_eq!(first.tps_p50, 4.0, "20 of 30 samples at 4");
        assert!((first.tps_avg - 6.0).abs() < 1e-9);
        assert_eq!(first.observed_secs, 58, "first sample has no gap before it");
        assert_eq!((first.queue_max, first.lending, first.clusters, first.members), (2, 3, 1, 2));
        assert!(first.samples.is_empty(), "raw samples stay private to the hub");

        let q = h.view("24h", T0 + 16 * 60 + 1).unwrap();
        assert_eq!(q.bucket_secs, 900);
        let quarter = &q.points[0];
        assert_eq!(quarter.t, T0);
        assert_eq!(quarter.requests["internal"]["ok"], 15, "exactly its 15 minutes");
        assert_eq!(quarter.tokens_in, 1500);
        assert_eq!(q.totals_24h.requests, 32);
        assert_eq!(q.totals_24h.tokens_out, 800);
        assert_eq!(q.totals_all.requests, 32);
        assert!(q.totals_24h.uptime_pct > 99.0);
        assert!((q.totals_all.avg_tps - 6.0).abs() < 1e-6);
    }

    /// The rings keep 6 h of minutes and 7 d of quarters, nothing older.
    #[test]
    fn rings_are_capped() {
        let h = History::open(None, T0);
        let mut t = T0;
        while t < T0 + 8 * 24 * 3600 {
            h.record_request(t, "demo", "ok", None);
            t += 60;
        }
        let g = h.rings.lock().unwrap();
        assert_eq!(g.0.minutes.len(), MINUTES_KEPT);
        assert!(g.0.quarters.len() <= QUARTERS_KEPT);
        drop(g);
        let v = h.view("7d", t).unwrap();
        assert!(v.points.first().unwrap().t >= t - 7 * 24 * 3600 - QUARTER);
        assert!(h.view("1y", t).is_none(), "only the known windows");
        let g = h.rings.lock().unwrap();
        assert!(g.0.hours.len() <= HOURS_KEPT);
        drop(g);
        let v = h.view("30d", t).unwrap();
        assert_eq!(v.bucket_secs, HOUR);
        assert_eq!(v.points.len(), 8 * 24 + 1, "8 days of hours and the open one");
    }

    /// What one hub saved, the next loads; a broken file is set aside.
    #[test]
    fn history_survives_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("h.json");
        let h = History::open(Some(path.clone()), T0);
        h.sample(T0, &gauges(5.0));
        h.record_request(T0 + 1, "internal", "ok", Some(100));
        h.record_heads(T0 + 2, 1, 10, 20);
        h.record_request(T0 + 61, "internal", "ok", None);
        h.flush();
        let again = History::open(Some(path.clone()), T0 + 120);
        let v = again.view("6h", T0 + 121).unwrap();
        assert_eq!(v.totals_all.requests, 2);
        assert_eq!(v.points[0].tokens_out, 20);
        std::fs::write(&path, b"{oops").unwrap();
        let fresh = History::open(Some(path.clone()), T0);
        assert_eq!(fresh.view("6h", T0).unwrap().totals_all.requests, 0);
        assert!(path.with_extension("corrupt").is_file());
    }

    /// The public view carries no key, holder or prompt. Negative control:
    /// record with holder names and a key as the plan; none of them is in
    /// the output, and they count as `none`.
    #[test]
    fn the_public_view_exposes_nothing_private() {
        let h = History::open(None, T0);
        for secret in ["reddit-classifier", "sk-live-9f8e7d", "meshkore-agents", "203.0.113.7"] {
            h.record_request(T0 + 1, secret, "ok", None);
        }
        h.record_request(T0 + 1, "internal", "ok", None);
        for w in WINDOWS {
            let json = serde_json::to_string(&h.view(w, T0 + 2).unwrap()).unwrap();
            for secret in ["reddit", "sk-live", "meshkore-agents", "203.0.113"] {
                assert!(!json.contains(secret), "{w}: {secret} leaked: {json}");
            }
            assert!(!json.contains("\"samples\""), "{w}: raw samples");
        }
        let v = h.view("6h", T0 + 2).unwrap();
        assert_eq!(v.points.last().unwrap().requests["none"]["ok"], 4);
        let keys: Vec<&String> = v.points.last().unwrap().requests.keys().collect();
        assert!(keys.iter().all(|k| PLANS.contains(&k.as_str())), "{keys:?}");
    }

    /// Hours and days are the exact sums of their minutes, like quarters;
    /// the window totals match the points; machines and lent memory are
    /// kept per bucket. Negative control: a minute of the next hour does
    /// not land in this one.
    #[test]
    fn hours_and_days_are_sums_of_minutes() {
        let h = History::open(None, T0);
        for m in 0..61u64 {
            let t = T0 + m * 60;
            h.sample(t, &gauges(8.0));
            h.sample(t + 2, &gauges(8.0));
            h.record_request(t + 5, "internal", "ok", None);
            h.record_heads(t + 7, 1, 10, 30);
        }
        let now = T0 + 61 * 60 + 1;
        let v = h.view("30d", now).unwrap();
        assert_eq!(v.points.len(), 2, "the hour of T0, then the open one");
        assert_eq!(v.points[0].t, T0 - T0 % HOUR);
        let in_first: u64 = (0..61u64).filter(|m| T0 + m * 60 < v.points[0].t + HOUR).count() as u64;
        assert_eq!(v.points[0].requests["internal"]["ok"], in_first);
        assert_eq!(v.points[1].requests["internal"]["ok"], 61 - in_first, "the next hour holds the rest");
        assert_eq!((v.points[0].online, v.points[0].lent_bytes), (4, 96 << 30));
        assert_eq!(v.totals.requests, 61);
        assert_eq!(v.totals.tokens_out, 61 * 30);
        let all = h.view("all", now).unwrap();
        assert_eq!(all.bucket_secs, DAY);
        assert_eq!(all.totals.requests, 61);
        assert_eq!(all.totals_all.requests, 61);
        let one = h.view("1h", now).unwrap();
        assert_eq!(one.bucket_secs, MINUTE);
        assert!(one.points.len() <= 61 && one.points.len() >= 60);
        assert!(one.totals.requests >= 59);
    }

    /// A window is offered only when the history goes back further than
    /// the next shorter one. Negative control: no history, no window.
    #[test]
    fn windows_open_as_history_grows() {
        let h = History::open(None, T0);
        assert!(h.view("6h", T0).unwrap().available.iter().all(|w| ["1h", "6h"].contains(w)));
        h.record_request(T0, "demo", "ok", None);
        assert_eq!(h.view("1h", T0 + 60).unwrap().available, vec!["1h", "6h"]);
        assert_eq!(h.view("1h", T0 + 7 * HOUR).unwrap().available, vec!["1h", "6h", "24h"]);
        assert_eq!(h.view("1h", T0 + 8 * DAY).unwrap().available, vec!["1h", "6h", "24h", "7d", "30d"]);
        assert_eq!(h.view("1h", T0 + 31 * DAY).unwrap().available, WINDOWS.to_vec());
        let empty = History::open(None, T0);
        assert!(empty.view("1h", T0 + 31 * DAY).unwrap().available.len() <= 2);
    }

    /// A file saved before the hour and day rings gets them from its
    /// quarters, exactly. Negative control: a file that has them is left
    /// as it is.
    #[test]
    fn an_old_file_gets_hours_and_days() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("h.json");
        let h = History::open(Some(path.clone()), T0);
        for m in 0..120u64 {
            h.record_request(T0 + m * 60, "internal", "ok", None);
        }
        h.view("6h", T0 + 120 * 60).unwrap();
        h.flush();
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for k in ["hours", "hour", "days", "day"] {
            json.as_object_mut().unwrap().remove(k);
        }
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let again = History::open(Some(path.clone()), T0 + 120 * 60);
        let v = again.view("30d", T0 + 120 * 60 + 1).unwrap();
        let sum: u64 = v.points.iter().map(|b| b.requests_total()).sum();
        assert_eq!(sum, 120, "every minute, once");
        assert_eq!(again.view("all", T0 + 120 * 60 + 1).unwrap().totals.requests, 120);
        let g = again.rings.lock().unwrap();
        let hours = g.0.hours.len();
        drop(g);
        again.flush();
        let third = History::open(Some(path), T0 + 120 * 60);
        assert_eq!(third.rings.lock().unwrap().0.hours.len(), hours, "not built twice");
    }

    /// The peak output rate is the highest sample, kept through the roll-ups
    /// and in the totals with when it happened. Negative control: a lower
    /// later sample does not replace it.
    #[test]
    fn the_peak_output_rate_is_kept() {
        let h = History::open(None, T0);
        for (m, tps) in [(0u64, 3.0), (1, 9.5), (2, 4.0)] {
            for s in 0..5u64 {
                h.sample(T0 + m * 60 + s * 2, &gauges(if s == 2 { tps } else { 1.0 }));
            }
        }
        let now = T0 + 3 * 60 + 1;
        let v = h.view("1h", now).unwrap();
        assert_eq!(v.points[1].tps_max, 9.5);
        assert_eq!((v.totals_all.tps_max, v.totals_all.tps_max_at), (9.5, T0 + 60));
        assert_eq!(h.view("24h", now).unwrap().points[0].tps_max, 9.5, "kept in the quarter");
        assert_eq!(h.view("all", now).unwrap().totals.tps_max, 9.5);
    }

    #[test]
    fn outcomes_map() {
        assert_eq!(outcome(200, ""), "ok");
        assert_eq!(outcome(503, "pool_unavailable"), "not_serving");
        assert_eq!(outcome(503, "pool_busy"), "queue_full");
        assert_eq!(outcome(429, "rate_limit_exceeded"), "4xx");
        assert_eq!(outcome(502, "pool_error"), "5xx");
        assert_eq!(plan_label("Internal"), "none");
    }
}
