//! A copy of what was last read from the sites, kept on this computer to show
//! things at once (Settings → Accounts & data → Stored site data).
//!
//! - The last list of each journal and role, kept as the page received it.
//!   The page shows it while the list is read again; nothing is sent from it.
//! - Reviewers lists of papers and reviewers looked up by PIN, reused for up
//!   to `FRESH_DAYS` days (Refresh reads them again).
//! - Abstracts and keywords, which rarely change.
//!
//! Review texts and files are never stored. Each part is its own file in
//! `site-cache/`, so saving one does not rewrite the others.

use crate::model::{Candidate, PaperInfo};
use anyhow::Result;
use chrono::{Local, NaiveDateTime};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Reviewers lists and PIN lookups older than this are read again.
pub const FRESH_DAYS: i64 = 7;
const KEEP_PEOPLE_DAYS: i64 = 30;
const KEEP_ABSTRACT_DAYS: i64 = 365;
const MAX_LISTS: usize = 60;
const STAMP: &str = "%Y-%m-%d %H:%M";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredList {
    pub at: String,
    pub listing: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredReviewers {
    pub at: String,
    pub info: PaperInfo,
    pub all: Vec<Candidate>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredPerson {
    pub at: String,
    pub person: Candidate,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredAbstract {
    pub at: String,
    pub text: String,
    pub keywords: Vec<String>,
}

/// The stored copy. With the option off it holds nothing and writes nothing.
#[derive(Default)]
pub struct SiteCache {
    dir: Option<PathBuf>,
    lists: BTreeMap<String, StoredList>,
    reviewers: BTreeMap<String, StoredReviewers>,
    people: BTreeMap<String, StoredPerson>,
    abstracts: BTreeMap<String, StoredAbstract>,
}

pub fn default_dir() -> PathBuf {
    crate::creds::config_dir().join("site-cache")
}

fn read<T: DeserializeOwned + Default>(dir: &Path, name: &str) -> T {
    std::fs::read(dir.join(name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write<T: Serialize>(dir: &Path, name: &str, value: &T) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec(value)?)?;
    std::fs::rename(&tmp, dir.join(name))?;
    Ok(())
}

fn now() -> String {
    Local::now().format(STAMP).to_string()
}

/// Days since a stamp (a large number if it cannot be read).
fn age_days(at: &str) -> i64 {
    NaiveDateTime::parse_from_str(at, STAMP).map(|t| (Local::now().naive_local() - t).num_days()).unwrap_or(i64::MAX)
}

/// "14:32" today, "12 Dec 14:32" before.
pub fn shown(at: &str) -> String {
    match NaiveDateTime::parse_from_str(at, STAMP) {
        Ok(t) if t.date() == Local::now().date_naive() => t.format("%H:%M").to_string(),
        Ok(t) => t.format("%-d %b %H:%M").to_string(),
        Err(_) => at.to_string(),
    }
}

impl SiteCache {
    /// The stored copy in `dir`, or an empty one that is never written (`None`: option off).
    pub fn open(dir: Option<PathBuf>) -> Self {
        let Some(d) = dir else { return Self::default() };
        SiteCache {
            lists: read(&d, "lists.json"),
            reviewers: read(&d, "reviewers.json"),
            people: read(&d, "people.json"),
            abstracts: read(&d, "abstracts.json"),
            dir: Some(d),
        }
    }

    pub fn on(&self) -> bool {
        self.dir.is_some()
    }

    /// Bytes on disk.
    pub fn size(&self) -> u64 {
        let Some(d) = &self.dir else { return 0 };
        std::fs::read_dir(d).map(|it| it.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0)
    }

    /// Deletes everything stored (and keeps the option as it is).
    pub fn forget(&mut self) -> Result<()> {
        let dir = self.dir.clone();
        *self = SiteCache { dir: dir.clone(), ..Default::default() };
        if let Some(d) = dir.filter(|d| d.exists()) {
            std::fs::remove_dir_all(d)?;
        }
        Ok(())
    }

    pub fn list(&self, key: &str) -> Option<&StoredList> {
        self.lists.get(key)
    }

    pub fn put_list(&mut self, key: &str, mut listing: Value) -> Result<()> {
        let Some(d) = self.dir.clone() else { return Ok(()) };
        // Problems of that reading are not those of the next.
        listing["warnings"] = Value::Array(vec![]);
        self.lists.insert(key.to_string(), StoredList { at: now(), listing });
        while self.lists.len() > MAX_LISTS {
            let oldest = self.lists.iter().min_by(|a, b| a.1.at.cmp(&b.1.at)).map(|(k, _)| k.clone()).unwrap_or_default();
            self.lists.remove(&oldest);
        }
        write(&d, "lists.json", &self.lists)
    }

    /// A Reviewers list read within `FRESH_DAYS` days.
    pub fn reviewers(&self, key: &str) -> Option<&StoredReviewers> {
        self.reviewers.get(key).filter(|r| age_days(&r.at) < FRESH_DAYS)
    }

    pub fn put_reviewers(&mut self, key: &str, info: &PaperInfo, all: &[Candidate]) -> Result<()> {
        let Some(d) = self.dir.clone() else { return Ok(()) };
        self.reviewers.retain(|_, r| age_days(&r.at) < FRESH_DAYS);
        self.reviewers.insert(key.to_string(), StoredReviewers { at: now(), info: info.clone(), all: all.to_vec() });
        write(&d, "reviewers.json", &self.reviewers)
    }

    /// A reviewer looked up by PIN within `FRESH_DAYS` days.
    pub fn person(&self, key: &str) -> Option<&Candidate> {
        self.people.get(key).filter(|p| age_days(&p.at) < FRESH_DAYS).map(|p| &p.person)
    }

    pub fn put_person(&mut self, key: &str, person: &Candidate) -> Result<()> {
        let Some(d) = self.dir.clone() else { return Ok(()) };
        self.people.retain(|_, p| age_days(&p.at) < KEEP_PEOPLE_DAYS);
        self.people.insert(key.to_string(), StoredPerson { at: now(), person: person.clone() });
        write(&d, "people.json", &self.people)
    }

    pub fn abstract_of(&self, key: &str) -> Option<&StoredAbstract> {
        self.abstracts.get(key).filter(|a| !a.text.is_empty())
    }

    pub fn put_abstract(&mut self, key: &str, text: &str, keywords: &[String]) -> Result<()> {
        let Some(d) = self.dir.clone() else { return Ok(()) };
        if text.is_empty() {
            return Ok(());
        }
        self.abstracts.retain(|_, a| age_days(&a.at) < KEEP_ABSTRACT_DAYS);
        self.abstracts.insert(key.to_string(), StoredAbstract { at: now(), text: text.to_string(), keywords: keywords.to_vec() });
        write(&d, "abstracts.json", &self.abstracts)
    }

    #[cfg(test)]
    fn age(&mut self, days: i64) {
        let old = (Local::now() - chrono::Duration::days(days)).format(STAMP).to_string();
        for r in self.reviewers.values_mut() {
            r.at = old.clone();
        }
        for p in self.people.values_mut() {
            p.at = old.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn person(pin: &str) -> Candidate {
        serde_json::from_value(json!({"pin": pin, "name": "A. Reviewer", "title": "", "affiliation": "", "email": "", "keywords": "",
            "matches": [], "available": true, "in_list": true, "score": 0, "reasons": [], "conflict": null})).unwrap()
    }

    #[test]
    fn kept_between_starts_and_forgotten() {
        let dir = std::env::temp_dir().join(format!("docket-sitecache-{}-a", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut c = SiteCache::open(Some(dir.clone()));
        c.put_list("site|j|AE|false", json!({"mode": "editor", "papers": [{"id": "1"}], "warnings": ["old problem"]})).unwrap();
        c.put_person("site|123", &person("123")).unwrap();
        c.put_reviewers("site|j|1", &PaperInfo::default(), &[person("123")]).unwrap();
        c.put_abstract("site|j|1", "An abstract.", &["control".into()]).unwrap();

        let c = SiteCache::open(Some(dir.clone()));
        let l = c.list("site|j|AE|false").unwrap();
        assert_eq!(l.listing["papers"][0]["id"], "1");
        assert_eq!(l.listing["warnings"], json!([]), "the problems of that reading are not kept");
        assert_eq!(c.person("site|123").unwrap().pin, "123");
        assert_eq!(c.reviewers("site|j|1").unwrap().all.len(), 1);
        assert_eq!(c.abstract_of("site|j|1").unwrap().keywords, ["control"]);
        assert!(c.size() > 0);

        let mut c = c;
        c.forget().unwrap();
        assert!(!dir.exists());
        assert!(c.list("site|j|AE|false").is_none());
        assert!(SiteCache::open(Some(dir.clone())).person("site|123").is_none());
    }

    #[test]
    fn reviewers_and_people_go_stale() {
        let dir = std::env::temp_dir().join(format!("docket-sitecache-{}-b", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut c = SiteCache::open(Some(dir.clone()));
        c.put_person("site|123", &person("123")).unwrap();
        c.put_reviewers("site|j|1", &PaperInfo::default(), &[]).unwrap();
        c.age(FRESH_DAYS);
        assert!(c.person("site|123").is_none());
        assert!(c.reviewers("site|j|1").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn off_stores_nothing() {
        let mut c = SiteCache::open(None);
        c.put_list("k", json!({})).unwrap();
        c.put_person("site|1", &person("1")).unwrap();
        assert!(!c.on() && c.list("k").is_none() && c.person("site|1").is_none() && c.size() == 0);
    }
}
