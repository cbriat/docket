//! Private memos on reviews: a line for yourself about a reviewer of a paper
//! ("said they will submit soon"). Kept only in this computer's settings
//! folder (and in a settings export); never sent to PaperPlaza.

use crate::creds;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_LEN: usize = 2000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Memo {
    pub text: String,
    /// When it was last written (yyyy-mm-dd).
    pub date: String,
}

/// Memos by "site|journal|paper|pin".
#[derive(Default, Serialize, Deserialize)]
pub struct Memos {
    #[serde(default)]
    pub list: BTreeMap<String, Memo>,
}

fn path() -> std::path::PathBuf {
    creds::config_dir().join("memos.json")
}

fn key(place: &str, paper: &str, pin: &str) -> String {
    format!("{place}|{paper}|{pin}")
}

impl Memos {
    pub fn load() -> Memos {
        std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        std::fs::create_dir_all(creds::config_dir())?;
        std::fs::write(path(), serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    /// The memos of one journal ("site|journal"), by "paper|pin".
    pub fn of(&self, place: &str) -> BTreeMap<String, Memo> {
        let prefix = format!("{place}|");
        self.list.iter().filter_map(|(k, m)| k.strip_prefix(&prefix).map(|rest| (rest.to_string(), m.clone()))).collect()
    }

    /// Write, change or (with an empty text) remove a memo.
    pub fn set(&mut self, place: &str, paper: &str, pin: &str, text: &str, today: &str) -> Result<()> {
        if paper.is_empty() || pin.is_empty() || place.split('|').any(str::is_empty) {
            bail!("no paper or reviewer given");
        }
        let text = text.trim();
        if text.chars().count() > MAX_LEN {
            bail!("a memo is at most {MAX_LEN} characters");
        }
        let k = key(place, paper, pin);
        if text.is_empty() {
            self.list.remove(&k);
        } else {
            self.list.insert(k, Memo { text: text.to_string(), date: today.to_string() });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_and_scope() {
        let mut m = Memos::default();
        m.set("site|J", "P1", "11", "  will submit soon ", "2026-12-10").unwrap();
        m.set("site|K", "P1", "11", "other journal", "2026-12-10").unwrap();
        let here = m.of("site|J");
        assert_eq!(here.len(), 1);
        assert_eq!(here["P1|11"].text, "will submit soon");
        m.set("site|J", "P1", "11", "   ", "2026-12-11").unwrap();
        assert!(m.of("site|J").is_empty());
        assert_eq!(m.of("site|K").len(), 1);
        assert!(m.set("site|", "P1", "11", "x", "d").is_err());
        assert!(m.set("site|J", "P1", "11", &"x".repeat(MAX_LEN + 1), "d").is_err());
    }
}
