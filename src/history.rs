//! What Docket has seen of each review request, so that a reviewer's track
//! record (how often they declined, how late they were, how many reminders
//! they needed) still covers papers that have left the workspace, and so that
//! a review that has just come in can be told from one read for the first time.
//!
//! Built only from the review lists Docket reads anyway (and the dates of a
//! Review Details page when one is opened). Kept in this computer's settings
//! folder (and in a settings export); nothing is sent anywhere.

use crate::creds;
use crate::model::{LogEvent, Review, ReviewDates, state_is_open};
use anyhow::Result;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One review request as last seen.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Seen {
    pub journal: String,
    pub pin: String,
    pub name: String,
    pub paper_id: String,
    pub version: String,
    /// The earlier submission it was listed under ("" for the paper's own).
    pub from_submission: String,
    pub requested: Option<NaiveDate>,
    pub confirmed: Option<NaiveDate>,
    /// The due date first seen, and the last one seen while it was open.
    pub first_due: Option<NaiveDate>,
    pub due: Option<NaiveDate>,
    pub state: String,
    pub state_date: Option<NaiveDate>,
    pub reminders: u8,
    pub recommendation: String,
    pub first_seen: Option<NaiveDate>,
    pub last_seen: Option<NaiveDate>,
    /// From the paper's Log: when the reviewer answered the request, and
    /// how ("accepted" or "declined").
    pub answered: Option<NaiveDate>,
    pub answer: String,
}

/// Seen review requests by "site|journal|review id".
#[derive(Default, Serialize, Deserialize)]
pub struct History {
    #[serde(default)]
    pub reviews: BTreeMap<String, Seen>,
}

/// A review that was open when last seen and is now received.
#[derive(Clone, Debug, PartialEq)]
pub struct Arrived {
    pub review_id: String,
    pub paper_id: String,
}

fn path() -> std::path::PathBuf {
    creds::config_dir().join("history.json")
}

pub fn key(site: &str, journal: &str, review_id: &str) -> String {
    format!("{site}|{journal}|{review_id}")
}

fn starts(state: &str, words: &[&str]) -> bool {
    let s = state.to_lowercase();
    words.iter().any(|w| s.starts_with(w))
}

pub fn is_received(state: &str) -> bool {
    starts(state, &["received", "submitted"])
}

impl History {
    pub fn load() -> History {
        std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(creds::config_dir())?;
        std::fs::write(path(), serde_json::to_vec(self)?)?;
        Ok(())
    }

    /// Note what the review list shows; returns the reviews that were open
    /// when last seen and have been received since.
    pub fn observe(&mut self, site: &str, journal: &str, reviews: &[Review], today: NaiveDate) -> Vec<Arrived> {
        let mut arrived = Vec::new();
        for r in reviews.iter().filter(|r| !r.review_id.is_empty()) {
            let s = self.reviews.entry(key(site, journal, &r.review_id)).or_default();
            let was_open = s.first_seen.is_some() && state_is_open(&s.state);
            if s.first_seen.is_none() {
                s.first_seen = Some(today);
            }
            s.last_seen = Some(today);
            s.journal = journal.to_string();
            s.pin = r.pin.clone();
            s.name = r.reviewer.clone();
            s.paper_id = r.paper_id.clone();
            s.version = r.version.clone();
            s.from_submission = r.from_submission.clone();
            let state = r.state.to_lowercase();
            if state.starts_with("request") && s.requested.is_none() {
                s.requested = r.state_date;
            }
            if state.starts_with("confirm") && s.confirmed.is_none() {
                s.confirmed = r.state_date;
            }
            if r.is_open() && r.due.is_some() {
                if s.first_due.is_none() {
                    s.first_due = r.due;
                }
                s.due = r.due;
            }
            if was_open && is_received(&r.state) {
                arrived.push(Arrived { review_id: r.review_id.clone(), paper_id: r.paper_id.clone() });
            }
            s.state = r.state.clone();
            s.state_date = r.state_date;
            s.reminders = s.reminders.max(r.reminders);
            if !r.recommendation.is_empty() {
                s.recommendation = r.recommendation.clone();
            }
        }
        arrived
    }

    /// The dates of a Review Details page, for a review already seen.
    pub fn add_dates(&mut self, site: &str, journal: &str, review_id: &str, d: &ReviewDates) -> bool {
        let Some(s) = self.reviews.get_mut(&key(site, journal, review_id)) else { return false };
        let before = (s.requested, s.confirmed);
        s.requested = d.requested.or(s.requested);
        s.confirmed = d.confirmed.or(s.confirmed);
        before != (s.requested, s.confirmed)
    }

    /// What a paper's Log tells of the reviews already seen: when each was
    /// requested and answered. True if anything was learnt.
    pub fn add_log(&mut self, site: &str, journal: &str, events: &[LogEvent]) -> bool {
        let mut changed = false;
        for e in events.iter().filter(|e| !e.review_id.is_empty()) {
            let Some(s) = self.reviews.get_mut(&key(site, journal, &e.review_id)) else { continue };
            let before = (s.requested, s.confirmed, s.answered);
            match e.kind.as_str() {
                "requested" => s.requested = Some(e.date),
                "accepted" | "declined" if s.answered.is_none() => {
                    s.answered = Some(e.date);
                    s.answer = e.kind.clone();
                    if e.kind == "accepted" && s.confirmed.is_none() {
                        s.confirmed = Some(e.date);
                    }
                }
                _ => {}
            }
            changed |= before != (s.requested, s.confirmed, s.answered);
        }
        changed
    }

    /// The track record of every reviewer seen on this site (PIN, name,
    /// record without its list of requests), for the reviewers' table.
    pub fn all_records(&self, site: &str) -> Vec<(String, String, Record)> {
        let prefix = format!("{site}|");
        let mut by_pin: BTreeMap<&str, Vec<&Seen>> = BTreeMap::new();
        for (k, s) in &self.reviews {
            if k.starts_with(&prefix) && !s.pin.is_empty() {
                by_pin.entry(s.pin.as_str()).or_default().push(s);
            }
        }
        by_pin
            .into_iter()
            .map(|(pin, seen)| {
                let name = seen.iter().rev().find(|s| !s.name.is_empty()).map(|s| s.name.clone()).unwrap_or_default();
                let mut r = Record::of(&seen);
                r.items.clear();
                (pin.to_string(), name, r)
            })
            .collect()
    }

    /// Everything seen of the reviewer with this PIN on this site, in any journal.
    pub fn record(&self, site: &str, pin: &str) -> Record {
        let prefix = format!("{site}|");
        let seen: Vec<&Seen> = self.reviews.iter().filter(|(k, s)| k.starts_with(&prefix) && s.pin == pin).map(|(_, s)| s).collect();
        Record::of(&seen)
    }

    /// Track records of several reviewers at once (PIN → record), only those seen.
    pub fn records(&self, site: &str, pins: &[&str]) -> BTreeMap<String, Record> {
        pins.iter().map(|p| (p.to_string(), self.record(site, p))).filter(|(_, r)| r.requests > 0).collect()
    }
}

/// A reviewer's track record, from what Docket has seen.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Record {
    pub requests: usize,
    pub received: usize,
    pub declined: usize,
    pub canceled: usize,
    pub open: usize,
    /// Received reviews whose due date Docket saw: how many came after it,
    /// and by how many days on average.
    pub timed: usize,
    pub late: usize,
    pub avg_days_late: Option<f64>,
    /// Days from confirming to sending the review (where both dates were seen).
    pub avg_days_to_review: Option<f64>,
    /// Reminder marks per received review.
    pub avg_reminders: Option<f64>,
    /// Deadlines extended (a later due date than the first one seen).
    pub extended: usize,
    /// Requests whose answer date is known (from the paper's Log or the
    /// dates seen), and the median days from request to answer.
    pub answered: usize,
    pub median_days_to_answer: Option<f64>,
    /// Requests canceled without any answer from the reviewer.
    pub unanswered: usize,
    /// Of the received reviews whose due date was seen: the share on time,
    /// and the median days after the due date (negative: early).
    pub on_time_share: Option<f64>,
    pub median_days_late: Option<f64>,
    /// Timeliness, 0 to 1, and its grade A (best) to E; none when too little
    /// was seen (see `Record::grade`).
    pub score: Option<f64>,
    pub grade: Option<String>,
    pub summary: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Item {
    pub journal: String,
    pub paper_id: String,
    pub version: String,
    pub state: String,
    pub date: Option<NaiveDate>,
    pub due: Option<NaiveDate>,
    /// Days after the due date (negative: early), when received and the due date was seen.
    pub days_late: Option<i64>,
    pub reminders: u8,
    pub recommendation: String,
}

fn mean(v: &[i64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<i64>() as f64 / v.len() as f64)
}

fn median(v: &mut [i64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    let n = v.len();
    Some(if n % 2 == 1 { v[n / 2] as f64 } else { (v[n / 2 - 1] + v[n / 2]) as f64 / 2.0 })
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

impl Record {
    fn of(seen: &[&Seen]) -> Record {
        let mut r = Record { requests: seen.len(), ..Default::default() };
        let (mut late_days, mut to_review, mut reminders) = (Vec::new(), Vec::new(), Vec::new());
        let (mut all_late, mut to_answer) = (Vec::new(), Vec::new());
        let mut items: Vec<Item> = Vec::new();
        for s in seen {
            let mut days_late = None;
            if is_received(&s.state) {
                r.received += 1;
                reminders.push(s.reminders as i64);
                if let (Some(done), Some(due)) = (s.state_date, s.due) {
                    let d = (done - due).num_days();
                    r.timed += 1;
                    all_late.push(d);
                    if d > 0 {
                        r.late += 1;
                        late_days.push(d);
                    }
                    days_late = Some(d);
                }
                if let (Some(done), Some(c)) = (s.state_date, s.confirmed) {
                    to_review.push((done - c).num_days());
                }
            } else if starts(&s.state, &["declin"]) {
                r.declined += 1;
            } else if starts(&s.state, &["cancel"]) {
                r.canceled += 1;
                if s.answered.is_none() && s.confirmed.is_none() {
                    r.unanswered += 1;
                }
            } else {
                r.open += 1;
            }
            if s.first_due.is_some() && s.due > s.first_due {
                r.extended += 1;
            }
            // Answered: the Log's date, else the date it was seen confirmed or declined.
            let declined_on = if starts(&s.state, &["declin"]) { s.state_date } else { None };
            if let (Some(a), Some(q)) = (s.answered.or(s.confirmed).or(declined_on), s.requested) {
                r.answered += 1;
                to_answer.push((a - q).num_days().max(0));
            }
            items.push(Item {
                journal: s.journal.clone(),
                paper_id: if s.from_submission.is_empty() { s.paper_id.clone() } else { s.from_submission.clone() },
                version: s.version.clone(),
                state: s.state.clone(),
                date: s.state_date,
                due: s.due,
                days_late,
                reminders: s.reminders,
                recommendation: s.recommendation.clone(),
            });
        }
        items.sort_by_key(|b| std::cmp::Reverse(b.date));
        r.items = items;
        r.avg_days_late = mean(&late_days);
        r.avg_days_to_review = mean(&to_review);
        r.avg_reminders = mean(&reminders);
        r.median_days_to_answer = median(&mut to_answer);
        r.median_days_late = median(&mut all_late);
        r.on_time_share = (r.timed > 0).then(|| (r.timed - r.late) as f64 / r.timed as f64);
        r.score = r.timeliness();
        r.grade = r.score.map(|x| {
            match x {
                x if x >= 0.85 => "A",
                x if x >= 0.7 => "B",
                x if x >= 0.55 => "C",
                x if x >= 0.4 => "D",
                _ => "E",
            }
            .to_string()
        });
        r.summary = r.summarize();
        r
    }

    /// Timeliness from 0 to 1: the weighted mean of what is known of
    /// - on time: the share of reviews received by their due date (weight 4),
    /// - answering: median days to answer, 2 days or less = 1, 14 or more = 0 (weight 2.5),
    /// - reliability: the share of finished requests not left unanswered (weight 2),
    /// - reminders: per received review, none = 1, 3 or more = 0 (weight 1.5).
    /// None before two finished requests, or with neither of the first two known.
    pub fn timeliness(&self) -> Option<f64> {
        let finished = self.requests - self.open;
        if finished < 2 || (self.on_time_share.is_none() && self.median_days_to_answer.is_none()) {
            return None;
        }
        let mut parts: Vec<(f64, f64)> = Vec::new();
        if let Some(x) = self.on_time_share {
            parts.push((4.0, x));
        }
        if let Some(m) = self.median_days_to_answer {
            parts.push((2.5, ((14.0 - m) / 12.0).clamp(0.0, 1.0)));
        }
        parts.push((2.0, 1.0 - self.unanswered as f64 / finished as f64));
        if let Some(m) = self.avg_reminders {
            parts.push((1.5, (1.0 - m / 3.0).clamp(0.0, 1.0)));
        }
        let w: f64 = parts.iter().map(|p| p.0).sum();
        Some(parts.iter().map(|p| p.0 * p.1).sum::<f64>() / w)
    }

    fn summarize(&self) -> String {
        if self.requests == 0 {
            return String::new();
        }
        let mut parts = vec![plural(self.requests, "request")];
        let mut got = format!("{} received", self.received);
        if self.timed > 0 {
            got += &if self.late == 0 {
                " (all on time)".to_string()
            } else {
                format!(" ({} of {} late, {:.0} days on average)", self.late, self.timed, self.avg_days_late.unwrap_or(0.0))
            };
        }
        parts.push(got);
        if self.declined > 0 {
            parts.push(format!("{} declined", self.declined));
        }
        if self.canceled > 0 {
            parts.push(format!("{} canceled", self.canceled));
        }
        if self.open > 0 {
            parts.push(format!("{} open", self.open));
        }
        if let Some(m) = self.avg_reminders.filter(|m| *m > 0.0) {
            parts.push(format!("{m:.1} reminders per review"));
        }
        if let Some(m) = self.median_days_to_answer {
            parts.push(format!("answers in {m:.0} days"));
        }
        if self.unanswered > 0 {
            parts.push(format!("{} unanswered", self.unanswered));
        }
        if let Some(g) = &self.grade {
            parts.push(format!("timeliness {g}"));
        }
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::parse_status;

    fn review(id: &str, pin: &str, status: &str) -> Review {
        let s = parse_status(status);
        Review {
            paper_id: "P1".into(),
            paper_title: String::new(),
            reviews_cmd: String::new(),
            version: "1".into(),
            reviewer_no: String::new(),
            reviewer: "Doe, Jane".into(),
            first_name: String::new(),
            last_name: String::new(),
            pin: pin.into(),
            review_id: id.into(),
            details_cmd: String::new(),
            status_raw: status.into(),
            state: s.state,
            state_date: s.date,
            due: s.due,
            reminders: s.reminders,
            thanked: false,
            overdue: false,
            recommendation: String::new(),
            from_submission: String::new(),
            sent: Vec::new(),
        }
    }

    fn day(m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, m, d).unwrap()
    }

    #[test]
    fn answers_from_the_log() {
        let mut h = History::default();
        let seen = [
            review("1", "7", "Received on October 1, 2026"),
            review("2", "7", "Canceled on September 20, 2026"),
            review("3", "7", "Received on November 2, 2026"),
            review("4", "9", "Received on November 2, 2026"),
        ];
        h.observe("s", "J", &seen, day(11, 3));
        let ev = |date: NaiveDate, kind: &str, id: &str| LogEvent { date, kind: kind.into(), review_id: id.into(), pin: "7".into(), text: String::new() };
        let log = [ev(day(9, 1), "requested", "1"), ev(day(9, 4), "accepted", "1"), ev(day(9, 1), "requested", "2"), ev(day(10, 1), "requested", "3"), ev(day(10, 2), "accepted", "3"), ev(day(9, 1), "requested", "99")];
        assert!(h.add_log("s", "J", &log));
        assert!(!h.add_log("s", "J", &log), "nothing new the second time");
        let r = h.record("s", "7");
        assert_eq!((r.answered, r.unanswered, r.median_days_to_answer), (2, 1, Some(2.0)));
        assert_eq!(h.reviews[&key("s", "J", "1")].confirmed, Some(day(9, 4)), "agreed = confirmed");
        // No due date seen and no answer date: too little for a grade.
        assert_eq!(h.record("s", "9").grade, None);
        // Answering fast, one of three unanswered, no reminders: (2.5·1 + 2·(2/3) + 1.5·1) / 6 = 0.89, an A.
        assert_eq!(r.grade.as_deref(), Some("A"));
        let all = h.all_records("s");
        assert_eq!(all.iter().map(|(pin, _, _)| pin.as_str()).collect::<Vec<_>>(), ["7", "9"]);
        assert!(all.iter().all(|(_, _, r)| r.items.is_empty()));
    }

    #[test]
    fn arrivals_lateness_and_reminders() {
        let mut h = History::default();
        let first = [
            review("1", "7", "Confirmed on September 2, 2026. Due on October 6, 2026"),
            review("2", "7", "Requested on September 1, 2026. Due on October 6, 2026"),
            review("3", "8", "Received on September 20, 2026"),
        ];
        assert!(h.observe("s", "J", &first, day(9, 21)).is_empty(), "reviews read for the first time are not new arrivals");
        let later = [
            review("1", "7", "Received on October 10, 2026**"),
            review("2", "7", "Declined on September 3, 2026"),
            review("3", "8", "Received on September 20, 2026"),
        ];
        let got = h.observe("s", "J", &later, day(10, 11));
        assert_eq!(got, vec![Arrived { review_id: "1".into(), paper_id: "P1".into() }]);
        assert!(h.observe("s", "J", &later, day(10, 12)).is_empty(), "only once");
        let r = h.record("s", "7");
        assert_eq!((r.requests, r.received, r.declined, r.late, r.timed), (2, 1, 1, 1, 1));
        assert_eq!(r.avg_days_late, Some(4.0));
        assert_eq!(r.avg_days_to_review, Some(38.0));
        assert_eq!(r.avg_reminders, Some(2.0));
        // Answered in 2 days (declined); grade: on time 0 (weight 4), answer 1 (2.5),
        // answered 1 (2), reminders 1/3 (1.5): 5 of 10, a D.
        assert_eq!(r.median_days_to_answer, Some(2.0));
        assert_eq!(r.summary, "2 requests · 1 received (1 of 1 late, 4 days on average) · 1 declined · 2.0 reminders per review · answers in 2 days · timeliness D");
        assert_eq!(h.record("s", "8").summary, "1 request · 1 received");
        assert_eq!(h.record("other site", "7").requests, 0);
        assert_eq!(h.records("s", &["7", "9"]).len(), 1);
    }

    #[test]
    fn extensions_and_details_dates() {
        let mut h = History::default();
        h.observe("s", "J", &[review("1", "7", "Confirmed on September 2, 2026. Due on October 6, 2026")], day(9, 3));
        h.observe("s", "J", &[review("1", "7", "Confirmed on September 2, 2026. Due on October 20, 2026")], day(10, 7));
        h.observe("s", "J", &[review("1", "7", "Received on October 19, 2026")], day(10, 20));
        let r = h.record("s", "7");
        assert_eq!((r.extended, r.late, r.items[0].days_late), (1, 0, Some(-1)), "lateness counts from the extended date");
        assert_eq!(r.summary, "1 request · 1 received (all on time)");
        let d = ReviewDates { requested: Some(day(8, 30)), ..Default::default() };
        assert!(h.add_dates("s", "J", "1", &d));
        assert!(!h.add_dates("s", "J", "unknown", &d));
        assert_eq!(h.reviews["s|J|1"].requested, Some(day(8, 30)));
    }
}
