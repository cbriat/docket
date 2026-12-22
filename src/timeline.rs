//! The papers' Log pages read for the timeline window. Kept in this
//! computer's settings folder so that a paper's Log is read again only when
//! the paper has changed (version or status) or is still open, at most once
//! a day. Nothing is sent anywhere.

use crate::creds;
use crate::model::{LogEvent, Paper};
use anyhow::Result;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A paper's Log as last read.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PaperLog {
    /// The paper's number (with version) and status when it was read.
    pub number: String,
    pub status: String,
    pub read: Option<NaiveDate>,
    pub events: Vec<LogEvent>,
}

/// Logs by "site|journal|submission ID".
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Logs {
    pub papers: BTreeMap<String, PaperLog>,
}

fn path() -> std::path::PathBuf {
    creds::config_dir().join("paper-logs.json")
}

pub fn key(site: &str, journal: &str, paper_id: &str) -> String {
    format!("{site}|{journal}|{paper_id}")
}

impl Logs {
    pub fn load() -> Logs {
        std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(creds::config_dir())?;
        std::fs::write(path(), serde_json::to_vec(self)?)?;
        Ok(())
    }

    pub fn get(&self, site: &str, journal: &str, paper_id: &str) -> Option<&PaperLog> {
        self.papers.get(&key(site, journal, paper_id))
    }

    /// Whether the paper's Log should be read (again): never read, the paper
    /// changed since, or (`open`: a review or decision still to come) last
    /// read before today.
    pub fn needs_reading(&self, site: &str, journal: &str, p: &Paper, open: bool, today: NaiveDate) -> bool {
        match self.get(site, journal, &p.id) {
            None => true,
            Some(l) => l.number != p.number || l.status != p.status || (open && l.read < Some(today)),
        }
    }

    pub fn put(&mut self, site: &str, journal: &str, p: &Paper, events: Vec<LogEvent>, today: NaiveDate) {
        let log = PaperLog { number: p.number.clone(), status: p.status.clone(), read: Some(today), events };
        self.papers.insert(key(site, journal, &p.id), log);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_again_only_when_needed() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 10).unwrap();
        let mut p = Paper { id: "26-1234".into(), number: "26-1234.1".into(), status: "Under review".into(), ..Default::default() };
        let mut l = Logs::default();
        assert!(l.needs_reading("s", "j", &p, false, today));
        l.put("s", "j", &p, Vec::new(), today);
        assert!(!l.needs_reading("s", "j", &p, true, today), "read today");
        let tomorrow = today.succ_opt().unwrap();
        assert!(l.needs_reading("s", "j", &p, true, tomorrow), "still open");
        assert!(!l.needs_reading("s", "j", &p, false, tomorrow), "finished: kept");
        p.number = "26-1234.2".into();
        assert!(l.needs_reading("s", "j", &p, false, tomorrow), "a new version");
    }
}
