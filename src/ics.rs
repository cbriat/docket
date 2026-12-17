//! The deadlines as a calendar file (.ics) for any calendar app: the open
//! reviews' due dates and the papers' decision deadlines (as an editor), and
//! the reviews due from you (as a reviewer), from every journal read.
//!
//! Each journal's deadlines are kept (deadlines.json) when its list is read,
//! so one file holds them all. Events keep the same identifier from one file
//! to the next, so a calendar that imports the file again updates them.

use crate::creds;
use crate::model::{Assignment, Paper, Review, parse_date};
use anyhow::Result;
use chrono::{NaiveDate, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::LazyLock;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Deadline {
    pub uid: String,
    pub date: NaiveDate,
    pub summary: String,
    pub description: String,
}

/// Deadlines by "site|journal|role", as last read.
#[derive(Default, Serialize, Deserialize)]
pub struct Deadlines {
    #[serde(default)]
    pub places: BTreeMap<String, Vec<Deadline>>,
}

pub const FILE_NAME: &str = "Docket deadlines.ics";

fn path() -> std::path::PathBuf {
    creds::config_dir().join("deadlines.json")
}

/// Where the calendar file is written.
pub fn file_path() -> std::path::PathBuf {
    // Tests and debug runs with their own settings folder keep it there.
    let own = cfg!(test) || (cfg!(debug_assertions) && std::env::var_os("DOCKET_CONFIG_DIR").is_some());
    let dir = if own { creds::files_dir() } else { creds::home().join("Downloads") };
    dir.join(FILE_NAME)
}

static SITE_DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Z][a-z]+ \d{1,2}, \d{4}").unwrap());

fn uid_part(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '-' }).collect()
}

/// An editor's deadlines: open reviews of the current versions and decisions.
pub fn editor(site: &str, journal: &str, papers: &[Paper], reviews: &[Review]) -> Vec<Deadline> {
    let mut out = Vec::new();
    for p in papers {
        let v = crate::alerts::paper_version(p);
        for r in reviews.iter().filter(|r| r.paper_id == p.id && r.is_open() && r.of_version(v)) {
            let Some(due) = r.due else { continue };
            out.push(Deadline {
                uid: format!("review-{}-{}@docket", uid_part(site), uid_part(&r.review_id)),
                date: due,
                summary: format!("{journal} {}: review due ({})", p.number, r.reviewer),
                description: format!("{}\nReview {} · {}", p.title, r.review_id, r.status_raw),
            });
        }
        if let Some(due) = SITE_DATE.find(&p.next_due).and_then(|m| parse_date(m.as_str())) {
            out.push(Deadline {
                uid: format!("decision-{}-{}-{v}@docket", uid_part(site), uid_part(&p.id)),
                date: due,
                summary: format!("{journal} {}: decision due", p.number),
                description: p.title.clone(),
            });
        }
    }
    out
}

/// A reviewer's deadlines: the reviews due from you.
pub fn reviewer(site: &str, list: &[Assignment], journal: &str) -> Vec<Deadline> {
    list.iter()
        .filter(|a| crate::model::state_is_open(&a.state))
        .filter_map(|a| {
            Some(Deadline {
                uid: format!("myreview-{}-{}@docket", uid_part(site), uid_part(&a.review_id)),
                date: a.due?,
                summary: format!("{journal} {}: your review due", a.number),
                description: format!("{}\nRequested by {}", a.title, a.requested_by),
            })
        })
        .collect()
}

impl Deadlines {
    pub fn load() -> Deadlines {
        std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(creds::config_dir())?;
        std::fs::write(path(), serde_json::to_vec(self)?)?;
        Ok(())
    }

    /// Everything kept, in date order.
    pub fn all(&self) -> Vec<&Deadline> {
        let mut v: Vec<&Deadline> = self.places.values().flatten().collect();
        v.sort_by(|a, b| a.date.cmp(&b.date).then(a.summary.cmp(&b.summary)));
        v
    }

    /// Write the calendar file; returns its path.
    pub fn write(&self) -> Result<std::path::PathBuf> {
        let p = file_path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&p, render(&self.all(), &Utc::now().format("%Y%m%dT%H%M%SZ").to_string()))?;
        Ok(p)
    }
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace(';', "\\;").replace(',', "\\,").replace("\r\n", "\\n").replace('\n', "\\n")
}

/// Lines of at most 75 bytes, continued with a space (RFC 5545).
fn fold(line: &str) -> String {
    let mut out = String::new();
    let mut n = 0;
    for c in line.chars() {
        if n + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            n = 1;
        }
        out.push(c);
        n += c.len_utf8();
    }
    out + "\r\n"
}

pub fn render(list: &[&Deadline], stamp: &str) -> String {
    let mut s = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Docket//Deadlines//EN\r\nCALSCALE:GREGORIAN\r\nX-WR-CALNAME:Docket deadlines\r\n");
    for d in list {
        s += "BEGIN:VEVENT\r\n";
        s += &fold(&format!("UID:{}", d.uid));
        s += &format!("DTSTAMP:{stamp}\r\n");
        s += &format!("DTSTART;VALUE=DATE:{}\r\n", d.date.format("%Y%m%d"));
        s += &format!("DTEND;VALUE=DATE:{}\r\n", (d.date + chrono::Days::new(1)).format("%Y%m%d"));
        s += &fold(&format!("SUMMARY:{}", escape(&d.summary)));
        s += &fold(&format!("DESCRIPTION:{}", escape(&d.description)));
        s += "TRANSP:TRANSPARENT\r\nEND:VEVENT\r\n";
    }
    s + "END:VCALENDAR\r\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_text() {
        let d = Deadline {
            uid: "review-s-1@docket".into(),
            date: NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
            summary: "J 26-1.1: review due (Doe, Jane)".into(),
            description: format!("A title; with commas, and a very long line {}\nsecond line", "é".repeat(40)),
        };
        let t = render(&[&d], "20261201T000000Z");
        assert!(t.starts_with("BEGIN:VCALENDAR\r\n") && t.ends_with("END:VCALENDAR\r\n"));
        assert!(t.contains("DTSTART;VALUE=DATE:20261231\r\nDTEND;VALUE=DATE:20270101\r\n"));
        assert!(t.contains("SUMMARY:J 26-1.1: review due (Doe\\, Jane)\r\n"));
        assert!(t.contains("A title\\; with commas\\,"));
        assert!(t.split("\r\n").all(|l| l.len() <= 75), "folded");
        let unfolded = t.replace("\r\n ", "");
        assert!(unfolded.contains(&format!("{}\\nsecond line", "é".repeat(40))));
    }
}
