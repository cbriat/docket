//! Notifications about the reviews: one has come in, one is past its due
//! date, or all the reviews of a paper's current version are in. Each is
//! told once (remembered in alerts.json); what is already the case the
//! first time Docket looks is not told.

use crate::creds;
use crate::history::{Arrived, is_received};
use crate::model::{Assignment, Paper, Review, state_is_open};
use anyhow::Result;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Received,
    Overdue,
    Ready,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub kind: Kind,
    pub subtitle: String,
    pub text: String,
}

/// What was already told, by key, with the day it was.
#[derive(Default, Serialize, Deserialize)]
pub struct Alerts {
    #[serde(default)]
    pub told: BTreeMap<String, NaiveDate>,
    /// Set once the reviews have been looked at a first time.
    #[serde(default)]
    pub started: bool,
    /// The same, for your own reviews (reviewer role).
    #[serde(default)]
    pub started_mine: bool,
}

fn path() -> std::path::PathBuf {
    creds::config_dir().join("alerts.json")
}

pub fn paper_version(p: &Paper) -> &str {
    p.number.rsplit('.').next().unwrap_or("")
}

fn short(name: &str) -> String {
    let (first, last) = crate::model::split_first_last(name);
    if first.is_empty() { last } else { format!("{first} {last}") }
}

impl Alerts {
    pub fn load() -> Alerts {
        std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(creds::config_dir())?;
        std::fs::write(path(), serde_json::to_vec(self)?)?;
        Ok(())
    }

    /// The alerts for one journal's papers and reviews just read.
    pub fn check(&mut self, site: &str, journal: &str, papers: &[Paper], reviews: &[Review], arrived: &[Arrived], today: NaiveDate) -> Vec<Alert> {
        let quiet = !self.started;
        self.started = true;
        self.told.retain(|_, d| (today - *d).num_days() < 400);
        let paper = |id: &str| papers.iter().find(|p| p.id == id);
        let number = |id: &str| paper(id).map_or(id.to_string(), |p| p.number.clone());
        let mut out = Vec::new();

        // Reviews that came in.
        let got: Vec<&Review> = arrived.iter().filter_map(|a| reviews.iter().find(|r| r.review_id == a.review_id)).collect();
        let mut fresh = Vec::new();
        for r in got {
            if self.told.insert(format!("{site}|{journal}|{}|received", r.review_id), today).is_none() {
                fresh.push(r);
            }
        }
        if let [r] = fresh.as_slice() {
            let rec = if r.recommendation.is_empty() { String::new() } else { format!(": {}", r.recommendation) };
            out.push(Alert { kind: Kind::Received, subtitle: number(&r.paper_id), text: format!("Review from {} received{rec}", short(&r.reviewer)) });
        } else if !fresh.is_empty() {
            let list: Vec<String> = fresh.iter().map(|r| format!("{} ({})", number(&r.paper_id), short(&r.reviewer))).collect();
            out.push(Alert { kind: Kind::Received, subtitle: journal.to_string(), text: format!("{} reviews received: {}", fresh.len(), list.join(", ")) });
        }

        // Papers whose current version has all its reviews.
        for p in papers {
            let v = paper_version(p);
            let own: Vec<&Review> = reviews.iter().filter(|r| r.paper_id == p.id && r.of_version(v)).collect();
            let live: Vec<&&Review> = own.iter().filter(|r| !r.state.to_lowercase().starts_with("cancel") && !r.state.to_lowercase().starts_with("declin")).collect();
            let all_in = !live.is_empty() && live.iter().all(|r| is_received(&r.state));
            let just = arrived.iter().any(|a| a.paper_id == p.id);
            if all_in && just && self.told.insert(format!("{site}|{journal}|{}|{v}|ready", p.id), today).is_none() {
                out.push(Alert { kind: Kind::Ready, subtitle: p.number.clone(), text: if live.len() == 1 { "Its review is in: ready for a decision".into() } else { format!("All {} reviews are in: ready for a decision", live.len()) } });
            }
        }

        // Open reviews of the current versions past their due date (again after an extension).
        let mut late = Vec::new();
        for r in reviews.iter().filter(|r| r.is_open()) {
            let Some(p) = paper(&r.paper_id) else { continue };
            let Some(due) = r.due.filter(|d| *d < today) else { continue };
            if !r.of_version(paper_version(p)) {
                continue;
            }
            if self.told.insert(format!("{site}|{journal}|{}|{due}|overdue", r.review_id), today).is_none() && !quiet {
                late.push((p, r, due));
            }
        }
        if let [(p, r, due)] = late.as_slice() {
            out.push(Alert { kind: Kind::Overdue, subtitle: p.number.clone(), text: format!("Review from {} was due {}", short(&r.reviewer), due.format("%-d %B")) });
        } else if !late.is_empty() {
            let list: Vec<String> = late.iter().map(|(p, r, _)| format!("{} ({})", p.number, short(&r.reviewer))).collect();
            out.push(Alert { kind: Kind::Overdue, subtitle: journal.to_string(), text: format!("{} reviews past their due date: {}", late.len(), list.join(", ")) });
        }
        out
    }
}

impl Alerts {
    /// Your own reviews (reviewer role): a request not seen before, one due
    /// within three days, one past its due date. `names`: journal code → name.
    pub fn check_mine(&mut self, site: &str, list: &[Assignment], names: &std::collections::HashMap<String, String>, today: NaiveDate) -> Vec<Alert> {
        let quiet = !self.started_mine;
        self.started_mine = true;
        let mut out = Vec::new();
        for a in list.iter().filter(|a| state_is_open(&a.state)) {
            let journal = if a.venue.is_empty() { names.get(&a.journal).cloned().unwrap_or_else(|| a.journal.clone()) } else { a.venue.clone() };
            let base = format!("{}|mine|{}|{}", if a.site.is_empty() { site } else { &a.site }, a.journal, a.review_id);
            let subtitle = format!("{journal} {}", a.number);
            let due = a.due.map(|d| format!(", due {}", d.format("%-d %B"))).unwrap_or_default();
            if self.told.insert(format!("{base}|new"), today).is_none() && !quiet {
                out.push(Alert { kind: Kind::Received, subtitle: subtitle.clone(), text: format!("New review request from {}{due}", a.requested_by) });
            }
            let Some(d) = a.due else { continue };
            let left = (d - today).num_days();
            let (key, text) = if left < 0 {
                (format!("{base}|{d}|late"), format!("Your review was due {}", d.format("%-d %B")))
            } else if left <= 3 {
                (format!("{base}|{d}|soon"), if left == 0 { "Your review is due today".to_string() } else { format!("Your review is due in {left} day{}", if left == 1 { "" } else { "s" }) })
            } else {
                continue;
            };
            if self.told.insert(key, today).is_none() && !quiet {
                out.push(Alert { kind: Kind::Overdue, subtitle, text });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::History;
    use crate::model::parse_status;

    fn paper(id: &str, version: &str) -> Paper {
        Paper {
            id: id.into(),
            number: format!("{id}.{version}"),
            reviews_cmd: String::new(),
            kind: String::new(),
            status: String::new(),
            received: String::new(),
            latest_decision: String::new(),
            next_due: String::new(),
            editor: String::new(),
            handled_by: String::new(),
            authors: String::new(),
            title: String::new(),
            download_cmd: String::new(),
            tags: Vec::new(),
        }
    }

    fn review(paper: &str, id: &str, name: &str, status: &str) -> Review {
        let s = parse_status(status);
        Review {
            paper_id: paper.into(),
            paper_title: String::new(),
            reviews_cmd: String::new(),
            version: "1".into(),
            reviewer_no: String::new(),
            reviewer: name.into(),
            first_name: String::new(),
            last_name: String::new(),
            pin: "1".into(),
            review_id: id.into(),
            details_cmd: String::new(),
            status_raw: status.into(),
            state: s.state,
            state_date: s.date,
            due: s.due,
            reminders: 0,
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
    fn told_once_and_not_at_first_look() {
        let (mut h, mut a) = (History::default(), Alerts::default());
        let papers = [paper("A", "1"), paper("B", "1")];
        let first = [
            review("A", "1", "Doe, Jane", "Confirmed on September 2, 2026. Due on October 6, 2026"),
            review("A", "2", "Roe, Rick", "Declined on September 3, 2026"),
            review("B", "3", "Poe, Ann", "Confirmed on September 2, 2026. Due on September 30, 2026"),
        ];
        let got = h.observe("s", "J", &first, day(10, 1));
        assert!(a.check("s", "J", &papers, &first, &got, day(10, 1)).is_empty(), "what is already overdue at first is not told");
        // The next day Jane's review is in, so paper A is ready; Ann is still late (already known).
        let next = [
            review("A", "1", "Doe, Jane", "Received on October 2, 2026"),
            first[1].clone(),
            first[2].clone(),
        ];
        let got = h.observe("s", "J", &next, day(10, 2));
        let alerts = a.check("s", "J", &papers, &next, &got, day(10, 2));
        assert_eq!(alerts.iter().map(|x| (x.kind, x.subtitle.as_str(), x.text.as_str())).collect::<Vec<_>>(), [
            (Kind::Received, "A.1", "Review from Jane Doe received"),
            (Kind::Ready, "A.1", "Its review is in: ready for a decision"),
        ]);
        assert!(a.check("s", "J", &papers, &next, &got, day(10, 2)).is_empty(), "each is told once");
        // An extension that passes too is told again.
        let ext = [next[0].clone(), next[1].clone(), review("B", "3", "Poe, Ann", "Confirmed on September 2, 2026. Due on October 5, 2026")];
        let got = h.observe("s", "J", &ext, day(10, 7));
        let alerts = a.check("s", "J", &papers, &ext, &got, day(10, 7));
        assert_eq!(alerts.len(), 1);
        assert_eq!((alerts[0].kind, alerts[0].text.as_str()), (Kind::Overdue, "Review from Ann Poe was due 5 October"));
    }

    #[test]
    fn your_own_reviews() {
        let mut a = Alerts::default();
        let mk = |id: &str, status: &str| {
            let s = parse_status(status);
            Assignment {
                journal: "tac".into(), venue: String::new(), site: String::new(), review_id: id.into(), reviewer_no: String::new(), requested_by: "Doe, Jane".into(),
                requester_role: String::new(), requester_email: String::new(), authors: String::new(), title: String::new(),
                submission_id: String::new(), number: format!("26-{id}.1"), version: "1".into(), kind: String::new(),
                status_raw: status.into(), state: s.state, state_date: s.date, due: s.due, reminders: 0, overdue: false,
                recommendation: String::new(), other_actions: Vec::new(), can_inspect: false, details_cmd: String::new(),
            }
        };
        let names = std::collections::HashMap::from([("tac".to_string(), "IEEE-TAC".to_string())]);
        let first = [mk("1", "Confirmed on September 2, 2026. Due on October 6, 2026")];
        assert!(a.check_mine("s", &first, &names, day(10, 1)).is_empty(), "nothing at the first look");
        let next = [first[0].clone(), mk("2", "Requested on October 2, 2026. Due on November 2, 2026")];
        let got = a.check_mine("s", &next, &names, day(10, 3));
        assert_eq!(got.iter().map(|x| (x.subtitle.as_str(), x.text.as_str())).collect::<Vec<_>>(), [
            ("IEEE-TAC 26-1.1", "Your review is due in 3 days"),
            ("IEEE-TAC 26-2.1", "New review request from Doe, Jane, due 2 November"),
        ]);
        assert!(a.check_mine("s", &next, &names, day(10, 4)).is_empty(), "once");
        let got = a.check_mine("s", &next, &names, day(10, 7));
        assert_eq!(got.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), ["Your review was due 6 October"]);
    }
}
