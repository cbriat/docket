//! What Docket has seen of each review request, so that a reviewer's track
//! record (how often they declined, how late they were, how many reminders
//! they needed) still covers papers that have left the workspace, and so that
//! a review that has just come in can be told from one read for the first time.
//!
//! Built only from the review lists Docket reads anyway (and the dates of a
//! Review Details page when one is opened). Kept in this computer's settings
//! folder (and in a settings export); nothing is sent anywhere.

use crate::creds;
use crate::model::{Review, ReviewDates, state_is_open};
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

fn key(site: &str, journal: &str, review_id: &str) -> String {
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

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

impl Record {
    fn of(seen: &[&Seen]) -> Record {
        let mut r = Record { requests: seen.len(), ..Default::default() };
        let (mut late_days, mut to_review, mut reminders) = (Vec::new(), Vec::new(), Vec::new());
        let mut items: Vec<Item> = Vec::new();
        for s in seen {
            let mut days_late = None;
            if is_received(&s.state) {
                r.received += 1;
                reminders.push(s.reminders as i64);
                if let (Some(done), Some(due)) = (s.state_date, s.due) {
                    let d = (done - due).num_days();
                    r.timed += 1;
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
            } else {
                r.open += 1;
            }
            if s.first_due.is_some() && s.due > s.first_due {
                r.extended += 1;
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
        r.summary = r.summarize();
        r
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
        assert_eq!(r.summary, "2 requests · 1 received (1 of 1 late, 4 days on average) · 1 declined · 2.0 reminders per review");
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
