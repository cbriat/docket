//! Navigation and actions on the PaperPlaza journal workspace, as observed on
//! the IEEE-TAC Associate Editor pages (workspace.pl, reviews.pl,
//! contactreviewer.pl, reviews_aja.pl) and Reviewer pages (reviewerspace.pl).

use crate::http::{Download, Fetched, Http};
use crate::model::*;
use crate::page::{Page, cells, commands_in, element_text, find_table, norm, sel, visible_text};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use anyhow::{Context, Result, anyhow, bail};
use chrono::NaiveDate;
use regex::Regex;
use scraper::ElementRef;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

static PREVIOUS_SUBMISSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Reviews for .*Previous Submission (\S+)").unwrap());

/// Sites running the same PaperCept system: host and name.
pub const SITES: [(&str, &str); 3] = [("css.paperplaza.net", "IEEE CSS PaperPlaza"), ("ifac-sms.org", "IFAC"), ("controls.papercept.net", "PaperCept (controls)")];

/// Links on the sites are sometimes http://; the sites are served over https.
fn https(u: &str) -> String {
    for (host, _) in SITES {
        if let Some(rest) = u.strip_prefix(&format!("http://{host}/")) {
            return format!("https://{host}/{rest}");
        }
    }
    u.to_string()
}

static JOURNAL_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/journals/([A-Za-z0-9_-]+)/scripts/login\.pl\?PIN=").unwrap());
static ROLE_CMD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Access_\d+_\d+$").unwrap());
static PAGE_OF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Page (\d+) of (\d+)").unwrap());
static NAME_PIN_VALUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(.*?)\s*\((\d+)\)[^\p{L}\p{N}()]*$").unwrap());
static DATE_IN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Z][a-z]+ \d{1,2}, \d{4}").unwrap());
static LOG_CONFIRM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Review confirmation request for review (\d+) sent to ").unwrap());
static LOG_MESSAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^Sent message with subject '(.*)' to reviewer .* of Review (\d+) at ").unwrap());
static LOG_REQUEST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^Review request (\d+) sent to .*\((\d+)\) at ").unwrap());
static LOG_ANSWER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\((\d+)\) (accepted|declined) to review the submission").unwrap());
static LOG_REMINDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Review reminder for review (\d+) sent to ").unwrap());
static LOG_RECEIVED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Review (\d+) submitted by .*\((\d+)\)").unwrap());
static LOG_CANCELED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Review item (\d+) canceled").unwrap());
static LOG_ASSIGNED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(Submission assigned|Assigned \d+ new handler)").unwrap());
static ID_IN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(ID ([^)]+)\)").unwrap());

/// The start of a site. Debug builds can be pointed at a local test server
/// with DOCKET_PORTAL. Tests never use the real sites.
fn portal_of(site: &str) -> String {
    if cfg!(debug_assertions) || cfg!(test) {
        if let Ok(p) = std::env::var("DOCKET_PORTAL") {
            return p;
        }
    }
    if cfg!(test) {
        return "http://127.0.0.1:9/conferences/scripts/".to_string();
    }
    format!("https://{site}/conferences/scripts/")
}

pub const EXTENSIONS: [u32; 7] = [1, 3, 7, 10, 14, 21, 28];

/// The fewest extensions the site offers that add up to `days`, largest
/// first (18 → 14 + 3 + 1). Empty for 0 or less.
pub fn extension_steps(days: i64) -> Vec<u32> {
    let n = days.max(0) as usize;
    // best[d] = (steps, first step) for d days.
    let mut best: Vec<(usize, u32)> = vec![(0, 0); n + 1];
    for d in 1..=n {
        best[d] = EXTENSIONS
            .iter()
            .rev()
            .filter(|&&e| e as usize <= d)
            .map(|&e| (best[d - e as usize].0 + 1, e))
            .min_by_key(|&(k, _)| k)
            .unwrap_or((usize::MAX, 0));
    }
    let (mut out, mut d) = (Vec::new(), n);
    while d > 0 {
        out.push(best[d].1);
        d -= best[d].1 as usize;
    }
    out.sort_unstable_by(|a, b| b.cmp(a));
    out
}

/// The server returned a login form: the 60-minute session timed out.
#[derive(Debug)]
pub struct SessionExpired;
impl std::fmt::Display for SessionExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the PaperPlaza session expired")
    }
}
impl std::error::Error for SessionExpired {}

#[derive(Clone, Default)]
pub struct ContactOptions {
    pub do_not_archive: bool,
    pub my_eyes_only: bool,
    pub do_not_copy_me: bool,
}

pub struct Session {
    http: Http,
    site: String,
    portal: String,
    page: Option<Page>,
    login_id: String,
    password: String,
    pub journals: Vec<Journal>,
    /// Conferences where you review (Access page, "Enter" next to "Reviewer of submission …").
    pub conferences: Vec<Conference>,
    /// The site's Access page as last shown after logging in (its "Enter" commands).
    access: Option<Page>,
    /// Where the editor workspace's tags are read and saved: (tags_aja.pl, token, PIN, user).
    tag_ctx: Option<(String, String, String, String)>,
    pub journal: Option<Journal>,
    pub roles: Vec<Role>,
    pub role: Option<Role>,
}

impl Session {
    /// `viewer`: viewer mode, in which only page-viewing requests are sent.
    pub fn new(trace_dir: Option<PathBuf>, viewer: bool) -> Result<Self> {
        Ok(Session {
            http: Http::new(trace_dir, viewer)?,
            site: SITES[0].0.to_string(),
            portal: portal_of(SITES[0].0),
            page: None,
            login_id: String::new(),
            password: String::new(),
            journals: Vec::new(),
            conferences: Vec::new(),
            access: None,
            tag_ctx: None,
            journal: None,
            roles: Vec::new(),
            role: None,
        })
    }

    /// Use another portal base URL (tests replay saved pages from a local server).
    #[cfg(test)]
    pub fn with_portal(mut self, portal: &str) -> Self {
        self.portal = portal.to_string();
        self
    }

    /// Work on another of the SITES (before logging in).
    pub fn for_site(mut self, site: &str) -> Result<Self> {
        if !SITES.iter().any(|(h, _)| *h == site) {
            bail!("unknown site '{site}'");
        }
        self.site = site.to_string();
        self.portal = portal_of(site);
        Ok(self)
    }

    pub fn site(&self) -> &str {
        &self.site
    }

    pub fn login_id(&self) -> &str {
        &self.login_id
    }

    pub fn viewer(&self) -> bool {
        self.http.viewer
    }

    /// Open the journal's editor workspace unless it is already the current one.
    pub fn ensure_editor(&mut self, journal: &str) -> Result<()> {
        let here = self.journal.as_ref().is_some_and(|j| j.code.eq_ignore_ascii_case(journal))
            && self.role.as_ref().is_some_and(|r| r.kind == RoleKind::Editor);
        if here {
            return Ok(());
        }
        self.enter_journal(journal)?;
        let role = self.roles.iter().find(|r| r.kind == RoleKind::Editor).cloned();
        let role = role.ok_or_else(|| anyhow!("you have no editor role in {journal}"))?;
        self.enter_role(&role.command)
    }

    /// Return to a journal and role saved before (e.g. after a scheduled run).
    pub fn restore(&mut self, journal: Option<Journal>, role: Option<Role>) -> Result<()> {
        let same = self.journal.as_ref().map(|j| &j.code) == journal.as_ref().map(|j| &j.code)
            && self.role.as_ref().map(|r| &r.command) == role.as_ref().map(|r| &r.command);
        if same {
            return Ok(());
        }
        if let Some(j) = journal {
            self.enter_journal(&j.code)?;
            if let Some(r) = role {
                self.enter_role(&r.command)?;
            }
        }
        Ok(())
    }

    /// The login and password of this session (for another login of the same account).
    pub fn credentials(&self) -> (String, String) {
        (self.login_id.clone(), self.password.clone())
    }

    /// Read the open workspace again (a plain reload of its list).
    fn reread(&mut self) -> Result<()> {
        match self.role.as_ref().map(|r| r.kind) {
            Some(RoleKind::Reviewer) => self.load_assignments(false).map(|_| ()),
            Some(RoleKind::Editor) => self.load_papers(false).map(|_| ()),
            None => bail!("no workspace is open"),
        }
    }

    /// Remember where the tags of the open workspace are read and saved.
    fn note_tag_ctx(&mut self) {
        if let Some(c) = self.page.as_ref().and_then(tag_context_in) {
            self.tag_ctx = Some(c);
        }
    }

    fn tag_ctx(&mut self) -> Result<(String, String, String, String)> {
        self.note_tag_ctx();
        if self.tag_ctx.is_none() && self.role.as_ref().is_some_and(|r| r.kind == RoleKind::Editor) {
            self.load_papers(false)?;
        }
        self.tag_ctx.clone().context("no tags on this workspace (open an editor workspace)")
    }

    /// A tag's box (label, memo, scope, …), as the site shows it; only read.
    pub fn tag_details(&mut self, tag_id: &str) -> Result<TagDetails> {
        if !tag_id.chars().all(|c| c.is_ascii_digit()) || tag_id.is_empty() {
            bail!("bad tag");
        }
        let (url, token, pin, uid) = self.tag_ctx()?;
        let referer = self.page.as_ref().map(|p| p.url.clone()).unwrap_or_default();
        let body = format!("Token={token}&PIN={pin}&UserID={uid}&ShowTag=ON&tagID={tag_id}");
        let text = self.http.post_ajax_read(&url, body, &referer)?;
        if text.trim_start().starts_with("Error") {
            bail!("{}", text.trim());
        }
        let d = parse_tag_box(&Page::parse(&url, text), tag_id);
        if d.lines.is_empty() {
            bail!("PaperPlaza did not show the tag");
        }
        Ok(d)
    }

    /// Create (no `tag_id`) or change a tag on a paper, seen by you only
    /// ("My eyes only"). `colour` is one of TAG_COLOURS' names.
    pub fn save_tag(&mut self, paper_id: &str, tag_id: Option<&str>, colour: &str, label: &str, memo: &str) -> Result<()> {
        if !TAG_COLOURS.iter().any(|(n, _)| *n == colour) {
            bail!("unknown tag colour {colour}");
        }
        let label = label.trim();
        if label.is_empty() {
            bail!("give the tag a label");
        }
        let (lbl, memo) = (tag_hex("label", label, 12)?, tag_hex("memo", memo.trim(), 250)?);
        if !paper_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || tag_id.is_some_and(|t| !t.chars().all(|c| c.is_ascii_digit())) {
            bail!("bad paper or tag");
        }
        let (url, token, pin, uid) = self.tag_ctx()?;
        let referer = self.page.as_ref().map(|p| p.url.clone()).unwrap_or_default();
        let body = format!(
            "Token={token}&PIN={pin}&SaveTag=ON&Submission_ID={paper_id}&UserID={uid}&TagID={}&Name={colour}&Label={lbl}&Memo={memo}&Scope=",
            tag_id.unwrap_or("")
        );
        let text = self.http.post_ajax(&url, body, "text/plain;charset=UTF-8", &referer)?;
        if text.trim_start().starts_with("Error") {
            bail!("{}", text.trim());
        }
        Ok(())
    }

    /// Delete one of your tags.
    pub fn delete_tag(&mut self, tag_id: &str) -> Result<()> {
        if !tag_id.chars().all(|c| c.is_ascii_digit()) || tag_id.is_empty() {
            bail!("bad tag");
        }
        let (url, token, pin, _) = self.tag_ctx()?;
        let referer = self.page.as_ref().map(|p| p.url.clone()).unwrap_or_default();
        let text = self.http.post_ajax(&url, format!("Token={token}&PIN={pin}&DeleteTag=ON&tagID={tag_id}"), "text/plain;charset=UTF-8", &referer)?;
        if text.trim_start().starts_with("Error") {
            bail!("{}", text.trim());
        }
        Ok(())
    }

    /// Forget the journal and role open (not on the server: the next
    /// enter_journal starts from the journal's own address).
    pub fn forget_place(&mut self) {
        self.journal = None;
        self.role = None;
        self.roles.clear();
    }

    /// Log out on the server so the session token stops working.
    pub fn logout(&mut self) {
        if self.page.as_ref().is_some_and(|p| p.has_command("Logout")) {
            let _ = self.cmd("Logout");
        }
        self.page = None;
        self.password.clear();
    }

    // -- login and role selection ------------------------------------------

    pub fn login(&mut self, login_id: &str, password: &str) -> Result<()> {
        let start = self.http.get(&format!("{}start.pl", self.portal), None)?;
        let form = start.form().context("the start page has no form")?.clone();
        let login_page = self.http.submit(&start, &form, Some("Login"))?;
        let mut form = login_page
            .forms
            .iter()
            .find(|f| f.get("LoginId").is_some())
            .context("the login page has no login form")?
            .clone();
        form.set("LoginId", login_id);
        form.set("Password", password);
        let access = self.http.submit(&login_page, &form, Some("Login"))?;
        if access.is_login_form() || !access.is_logged_in() {
            bail!("login failed{}", server_message(&access).map(|m| format!(": {m}")).unwrap_or_default());
        }
        self.login_id = login_id.to_string();
        self.password = password.to_string();
        self.journals = parse_journals(&access);
        self.conferences = parse_conferences(&access);
        self.access = Some(access.clone());
        self.page = Some(access);
        Ok(())
    }

    pub fn enter_journal(&mut self, code: &str) -> Result<()> {
        // A conference: its only role is its Reviewer's workspace, entered when read.
        if let Some(c) = self.conferences.iter().find(|c| conf_code(c).eq_ignore_ascii_case(code)).cloned() {
            self.roles = vec![Role { label: "Reviewer".to_string(), command: c.command.clone(), kind: RoleKind::Reviewer }];
            self.journal = Some(conf_journal(&c));
            self.role = None;
            return Ok(());
        }
        let j = self
            .journals
            .iter()
            .find(|j| j.code.eq_ignore_ascii_case(code))
            .cloned()
            .ok_or_else(|| anyhow!("journal '{code}' is not on your Access page"))?;
        let referer = self.page.as_ref().map(|p| p.url.clone());
        let p = self.http.get(&j.url, referer.as_deref())?;
        if p.is_login_form() {
            return Err(SessionExpired.into());
        }
        let mut roles: Vec<Role> = Vec::new();
        for (label, command) in p.commands() {
            let kind = if ROLE_CMD.is_match(&command) {
                RoleKind::Editor
            } else if command == "AccessReviewerspace" {
                RoleKind::Reviewer
            } else {
                continue;
            };
            if !roles.iter().any(|r| r.command == command) {
                roles.push(Role { label, command, kind });
            }
        }
        self.roles = roles;
        self.journal = Some(j);
        self.role = None;
        self.page = Some(p);
        Ok(())
    }

    pub fn enter_role(&mut self, command: &str) -> Result<()> {
        let role = self
            .roles
            .iter()
            .find(|r| r.command == command)
            .cloned()
            .ok_or_else(|| anyhow!("role {command} is not offered on the journal Access page"))?;
        if self.in_conference() {
            self.role = Some(role);
            return Ok(());
        }
        if !self.page.as_ref().is_some_and(|p| p.has_command(command)) {
            let j = self.journal.clone().context("no journal is open")?;
            self.enter_journal(&j.code)?;
        }
        self.cmd(command)?;
        let expected = match role.kind {
            RoleKind::Editor => "/workspace.pl",
            RoleKind::Reviewer => "/reviewerspace.pl",
        };
        if !self.current()?.form().is_some_and(|f| f.action.ends_with(expected)) {
            bail!("entering '{}' did not open a workspace (got '{}')", role.label, self.current()?.title);
        }
        self.role = Some(role);
        Ok(())
    }

    /// Log in again after a timeout and return to the same journal and role.
    pub fn relogin(&mut self) -> Result<()> {
        let (id, pw) = (self.login_id.clone(), self.password.clone());
        let journal = self.journal.clone();
        let role = self.role.clone();
        self.login(&id, &pw)?;
        if let Some(j) = journal {
            self.enter_journal(&j.code)?;
            if let Some(r) = role {
                self.enter_role(&r.command)?;
            }
        }
        Ok(())
    }

    /// Run `op`; if the session expired, log in again and retry once.
    pub fn with_relogin<T>(&mut self, mut op: impl FnMut(&mut Session) -> Result<T>) -> Result<T> {
        match op(self) {
            Err(e) if e.downcast_ref::<SessionExpired>().is_some() && !self.password.is_empty() => {
                self.relogin()?;
                op(self)
            }
            r => r,
        }
    }

    // -- navigation --------------------------------------------------------

    fn current(&self) -> Result<&Page> {
        self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))
    }

    /// Click `command(cmd)` on the current page.
    fn cmd(&mut self, cmd: &str) -> Result<()> {
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        if !page.has_command(cmd) {
            bail!("'{cmd}' is not available on the page '{}'", page.title);
        }
        let form = page.form().context("the page has no form")?.clone();
        let next = self.http.submit(page, &form, Some(cmd))?;
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        self.page = Some(next);
        Ok(())
    }

    fn goto_workspace(&mut self) -> Result<()> {
        let has_menu = self.page.as_ref().is_some_and(|p| p.has_command("Workspace"));
        if has_menu {
            self.cmd("Workspace")?;
        } else {
            // Unexpected page without the menu: re-enter through the journal Access page.
            let (journal, role) = (self.journal.clone(), self.role.clone());
            let (Some(j), Some(r)) = (journal, role) else { bail!("no journal workspace is open") };
            self.enter_journal(&j.code)?;
            self.enter_role(&r.command)?;
        }
        if !self.current()?.form().is_some_and(|f| f.action.ends_with("workspace.pl")) {
            bail!("could not open the workspace (got '{}')", self.current()?.title);
        }
        Ok(())
    }

    fn goto_reviews(&mut self, paper_id: &str, reviews_cmd: &str) -> Result<()> {
        let here = self.current()?;
        let on_paper = here.hidden("Submission_ID").is_some_and(|s| same_id(&s, paper_id));
        if on_paper && here.has_command("Reviews") {
            self.cmd("Reviews")?;
        } else {
            // The workspace may span several pages ("Papers with any status"):
            // the paper's row is looked for on each.
            self.find_in_workspace(reviews_cmd)?;
            self.cmd(reviews_cmd)?;
            // Through the paper's decision page (a paper awaiting your decision).
            if reviews_cmd.starts_with("Decision") {
                let p = self.current()?;
                if !(p.hidden("Submission_ID").is_some_and(|s| same_id(&s, paper_id)) && p.has_command("Reviews")) {
                    bail!("the decision page of {paper_id} has no link to its reviews (got '{}')", p.title);
                }
                self.cmd("Reviews")?;
            }
        }
        let p = self.current()?;
        if !p.hidden("Submission_ID").is_some_and(|s| same_id(&s, paper_id)) {
            bail!("opened '{}' but it is not the reviews page of {paper_id}", p.title);
        }
        Ok(())
    }

    fn goto_review_details(&mut self, r: &Review) -> Result<()> {
        self.goto_reviews(&r.paper_id, &r.reviews_cmd)?;
        self.cmd(&r.details_cmd)?;
        let p = self.current()?;
        if p.hidden("Review_ID").as_deref() != Some(r.review_id.as_str()) {
            bail!("opened '{}' but it is not review {}", p.title, r.review_id);
        }
        Ok(())
    }

    // -- reading -----------------------------------------------------------

    pub fn load_papers(&mut self, include_all: bool) -> Result<Vec<Paper>> {
        self.goto_workspace()?;
        // The site keeps the workspace's settings for the session or the user
        // ("Show all", "Show tagged submissions only", the search, the page
        // last shown), also when changed on the website or by an automatic
        // check, so they are set here before reading, or papers would be missing.
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = page.form().context("workspace has no form")?.clone();
        let on = |f: &crate::page::Form, n: &str| f.get(n).is_some_and(|c| c.checked);
        let wrong = (form.get("ShowAll").is_some() && on(&form, "ShowAll") != include_all)
            || on(&form, "ShowTaggedOnly")
            || form.value("SearchFor").is_some_and(|v| !v.trim().is_empty())
            || form.value("Page").is_some_and(|v| v.trim() != "1");
        if wrong {
            form.set_checked("ShowAll", include_all);
            form.set_checked("ShowTaggedOnly", false);
            form.set("SearchFor", "");
            form.set("Page", "1");
            if let Some(c) = form.controls.iter_mut().find(|c| c.name == "Order_by").filter(|_| include_all) {
                for (i, o) in c.options.iter_mut().enumerate() {
                    o.selected = i == 0;
                }
            }
            let next = self.http.submit(page, &form, None)?;
            if next.is_login_form() {
                return Err(SessionExpired.into());
            }
            self.page = Some(next);
        }
        if page_of(self.current()?).is_some_and(|(cur, _)| cur > 1) {
            self.cmd("First")?;
            if let Some((cur, _)) = page_of(self.current()?).filter(|(cur, _)| *cur > 1) {
                bail!("the workspace stays on page {cur} instead of the first one");
            }
        }
        self.note_tag_ctx();
        let mut papers = parse_workspace(self.current()?);
        let mut guard = 0;
        while let Some((cur, total)) = page_of(self.current()?) {
            if cur >= total || guard > 50 {
                break;
            }
            guard += 1;
            self.cmd("Next")?;
            if page_of(self.current()?).is_some_and(|(next, _)| next <= cur) {
                break;
            }
            papers.extend(parse_workspace(self.current()?));
        }
        // A paper listed twice (e.g. on two pages while the list changed) counts once.
        let mut seen = std::collections::HashSet::new();
        papers.retain(|p| seen.insert(p.id.clone()));
        Ok(papers)
    }

    /// The reviews requested from you, from the Reviewer's workspace.
    /// `include_all` ticks "Show all items" (past and canceled reviews too).
    pub fn load_assignments(&mut self, include_all: bool) -> Result<Vec<Assignment>> {
        let (Some(j), Some(r)) = (self.journal.clone(), self.role.clone()) else { bail!("no workspace is open") };
        if r.kind != RoleKind::Reviewer {
            bail!("'{}' is not a reviewer workspace", r.label);
        }
        if let Some(c) = self.conferences.iter().find(|c| conf_code(c) == j.code).cloned() {
            return self.load_conference(&c, include_all);
        }
        self.enter_journal(&j.code)?;
        self.enter_role(&r.command)?;
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = page.form().context("the reviewer workspace has no form")?.clone();
        let shows_all = form.get("ShowAll").is_some_and(|c| c.checked);
        if shows_all != include_all && form.set_checked("ShowAll", include_all) {
            let next = self.http.submit(page, &form, None)?;
            if next.is_login_form() {
                self.page = None;
                return Err(SessionExpired.into());
            }
            self.page = Some(next);
        }
        let mut out = parse_assignments(self.current()?, &j.code);
        let mut guard = 0;
        while let Some((cur, total)) = page_of(self.current()?) {
            if cur >= total || guard > 50 || !self.current()?.has_command("Next") {
                break;
            }
            guard += 1;
            self.cmd("Next")?;
            let before = out.len();
            for a in parse_assignments(self.current()?, &j.code) {
                if !out.iter().any(|x| x.review_id == a.review_id) {
                    out.push(a);
                }
            }
            // "All" rows per page still reports two pages; stop when nothing new comes.
            if out.len() == before {
                break;
            }
        }
        Ok(out)
    }

    /// Enter the Reviewer's workspace of journal `code` (unless already there).
    pub fn enter_reviewer(&mut self, code: &str) -> Result<()> {
        let here = self.journal.as_ref().is_some_and(|j| j.code.eq_ignore_ascii_case(code)) && self.role.as_ref().is_some_and(|r| r.kind == RoleKind::Reviewer);
        if here && self.page.as_ref().is_some_and(|p| p.form().is_some_and(|f| f.action.ends_with("/reviewerspace.pl"))) {
            return Ok(());
        }
        self.enter_journal(code)?;
        let r = self.roles.iter().find(|r| r.kind == RoleKind::Reviewer).cloned().ok_or_else(|| anyhow!("you have no reviewer workspace in {code}"))?;
        self.enter_role(&r.command)
    }

    /// Open a page of a review requested from you (`Review<id>`, `Confirm<id>`)
    /// from the Reviewer's workspace, and check it is that review's.
    fn open_my_review_page(&mut self, cmd: &str, review_id: &str, script: &str, id_field: &str) -> Result<()> {
        self.find_in_reviewer_workspace(cmd)?;
        self.cmd(cmd)?;
        let p = self.current()?;
        if !p.form().is_some_and(|f| f.action.ends_with(script)) || p.hidden(id_field).as_deref() != Some(review_id) {
            bail!("opened '{}' instead of the page of review {review_id}", p.title);
        }
        Ok(())
    }

    /// The review form of a review you agreed to write ("Review the submission").
    pub fn review_form(&mut self, review_id: &str) -> Result<ReviewForm> {
        if self.in_conference() {
            self.open_my_review_page(&format!("ReviewPaper{review_id}"), review_id, "/reviewform.pl", "Review_ID")?;
            return parse_conf_review_form(self.current()?).ok_or_else(|| anyhow!("the review form of review {review_id} could not be read"));
        }
        self.open_my_review_page(&format!("Review{review_id}"), review_id, "/reviewform.pl", "ReviewID")?;
        parse_review_form(self.current()?).ok_or_else(|| anyhow!("the review form of review {review_id} could not be read"))
    }

    /// A conference row of the open workspace (after `find_in_reviewer_workspace`).
    fn conf_row(&self, review_id: &str) -> Result<Assignment> {
        parse_conference_assignments(self.current()?, "", "").into_iter().find(|a| a.review_id == review_id).ok_or_else(|| anyhow!("review {review_id} is not in the conference workspace"))
    }

    /// Fill the review form with `values` (field name → value; a ticked box
    /// has its value, an unticked one ""), then Save it on PaperPlaza (a draft
    /// you can still change) or, with `submit`, Submit it (final). Checked
    /// afterwards: the saved form shows the same texts, or the submitted
    /// review is no longer open in the workspace.
    pub fn save_review(&mut self, review_id: &str, values: &BTreeMap<String, String>, attachment: Option<(&str, &[u8])>, copy_me: bool, submit: bool) -> Result<()> {
        let parsed = self.review_form(review_id)?;
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = page.form().context("the review form has no form")?.clone();
        let mut filled = parsed.fields.clone();
        for f in filled.iter_mut() {
            let Some(v) = values.get(&f.name) else { continue };
            let ok = match f.kind.as_str() {
                "radio" if v.is_empty() => {
                    form.clear_choice(&f.name);
                    true
                }
                "radio" => form.choose(&f.name, v),
                "checkbox" => form.set_checked(&f.name, !v.is_empty()),
                "textarea" | "text" => {
                    if let Some(max) = f.max_len.filter(|m| v.chars().count() > *m) {
                        bail!("“{}” has {} characters; PaperPlaza takes at most {max}", f.label, v.chars().count());
                    }
                    form.set(&f.name, v)
                }
                "select" => form.select(&f.name, v),
                _ => true,
            };
            if !ok {
                bail!("“{}” cannot be set to '{v}' on the review form", f.label);
            }
            f.value = v.clone();
        }
        if let Some((name, bytes)) = attachment {
            let field = parsed.fields.iter().find(|f| f.kind == "file").context("this review form takes no attachment")?;
            form.attach(&field.name, name, bytes.to_vec());
        }
        if parsed.copy_box.is_some() {
            form.set_checked("CopyToReviewer", copy_me);
        }
        let conference = self.in_conference();
        if form.get("FieldList").is_some() {
            let list = form.field_list();
            form.set_checkbox_value("FieldList", &list);
        }
        // What the conference form's script puts there when the page opens: the time.
        if form.get("Javascript_Now").is_some() {
            let now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
            form.set_checkbox_value("Javascript_Now", &format!("{now:.3}"));
        }
        let next = if submit {
            if !parsed.can_submit {
                bail!("the review form offers no Submit");
            }
            if let Some(f) = filled.iter().find(|f| f.required.is_some() && f.value.trim().is_empty()) {
                bail!("{}", f.required.clone().unwrap_or_default());
            }
            if conference {
                self.http.submit_clicking(page, &form, "Submit")?
            } else {
                self.http.submit(page, &form, Some("Submit"))?
            }
        } else {
            if !parsed.can_save {
                bail!("the review form offers no Save");
            }
            self.http.submit_clicking(page, &form, "Save")?
        };
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        // Submitted, a conference answers with the workspace; the form again means it was not taken.
        if conference && submit && next.form().is_some_and(|f| f.action.ends_with("/reviewform.pl")) {
            self.page = Some(next);
            bail!("PaperPlaza showed the review form again instead of taking the review: open it on PaperPlaza to see what it asks for");
        }
        self.page = Some(next);
        if submit {
            let list = self.load_assignments(true)?;
            match list.iter().find(|a| a.review_id == review_id) {
                Some(a) if state_is_open(&a.state) => bail!("PaperPlaza still shows review {review_id} as '{}': check it on PaperPlaza", a.status_raw),
                Some(_) => return Ok(()),
                None => bail!("review {review_id} is no longer listed in your Reviewer's workspace, so its submission could not be confirmed: check it on PaperPlaza"),
            }
        }
        // Saved: the form shows what was sent.
        let again = self.review_form(review_id)?;
        let norm = |s: &str| s.replace("\r\n", "\n").trim_end().to_string();
        for f in &filled {
            let Some(g) = again.fields.iter().find(|g| g.name == f.name) else { continue };
            if values.contains_key(&f.name) && f.kind != "file" && norm(&g.value) != norm(&f.value) {
                bail!("PaperPlaza did not keep “{}” as written: open the review on PaperPlaza to check", f.label);
            }
        }
        Ok(())
    }

    /// Tests: start from a saved page.
    #[cfg(test)]
    pub fn set_page_for_test(&mut self, p: Page) {
        self.page = Some(p);
    }

    /// A review invitation ("Accept or decline").
    pub fn invitation(&mut self, review_id: &str) -> Result<Invitation> {
        if self.in_conference() {
            // The page lists every request not yet answered: this one by its submission number.
            self.find_in_reviewer_workspace(&format!("Confirm{review_id}"))?;
            let row = self.conf_row(review_id)?;
            self.open_my_review_page(&format!("Confirm{review_id}"), review_id, "/confirm.pl", "Review_ID")?;
            let mut inv = parse_conf_invitation(self.current()?, &row.number).ok_or_else(|| anyhow!("the request for submission {} is not on the page that opened", row.number))?;
            inv.review_id = review_id.to_string();
            inv.manuscript_cmd = row.details_cmd;
            return Ok(inv);
        }
        self.open_my_review_page(&format!("Confirm{review_id}"), review_id, "/confirmreview.pl", "Review_ID")?;
        Ok(parse_invitation(self.current()?))
    }

    /// The manuscript offered on an invitation page.
    pub fn invitation_manuscript(&mut self, review_id: &str) -> Result<Download> {
        if self.in_conference() {
            // Through the row's file list (the invitation page's own link is temporary).
            self.find_in_reviewer_workspace(&format!("Confirm{review_id}"))?;
            let row = self.conf_row(review_id)?;
            if row.details_cmd.is_empty() {
                bail!("the conference workspace offers no files for this request");
            }
            let files = self.submission_files(&row.details_cmd)?;
            let f = files.iter().find(|f| f.command.contains("_MS_")).or(files.first()).context("the submission's file list is empty")?;
            return self.fetch_file(&f.command.clone());
        }
        let inv = self.invitation(review_id)?;
        if inv.manuscript_cmd.is_empty() {
            bail!("the invitation page lists no manuscript");
        }
        self.fetch_file(&inv.manuscript_cmd)
    }

    /// Accept or decline a review invitation, with an optional cover note;
    /// checked afterwards on the workspace.
    pub fn answer_invitation(&mut self, review_id: &str, accept: bool, note: &str, agreed: bool) -> Result<()> {
        let inv = self.invitation(review_id)?;
        let conference = self.in_conference();
        if conference && accept && !inv.agreement.is_empty() && !agreed {
            bail!("to accept, tick the confidentiality agreement");
        }
        // Conferences: one choice and one note per request listed, named by submission number
        // (the others stay on "I will decide later").
        let suffix = if conference { inv.number.clone() } else { String::new() };
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = page.form().context("the invitation page has no form")?.clone();
        if !form.choose(&format!("Decision{suffix}"), if accept { "Accept" } else { "Decline" }) {
            bail!("the invitation page offers no Accept and Decline");
        }
        if !note.trim().is_empty() && !form.set(&format!("Cover_note{suffix}"), note) {
            bail!("the invitation page has no cover note");
        }
        if conference && accept && !inv.agreement.is_empty() && !form.set_checked("Checkbox1", true) {
            bail!("the confidentiality agreement could not be ticked");
        }
        let next = if conference { self.http.submit_clicking(page, &form, "Submit")? } else { self.http.submit(page, &form, Some("Submit"))? };
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        self.page = Some(next);
        let list = self.load_assignments(true)?;
        let state = list.iter().find(|a| a.review_id == review_id).map(|a| a.state.to_lowercase()).unwrap_or_default();
        let done = if accept { state.starts_with("confirm") } else { state.is_empty() || state.starts_with("declin") };
        if !done {
            bail!("PaperPlaza shows review {review_id} as '{}' after answering: check it on PaperPlaza", if state.is_empty() { "not listed" } else { &state });
        }
        Ok(())
    }

    /// A conference review's delegate page (`Delegate<id>` on the workspace).
    fn open_delegate(&mut self, review_id: &str) -> Result<()> {
        if !self.in_conference() {
            bail!("only conferences offer delegate reviewers");
        }
        if self.page.as_ref().is_some_and(|p| p.form().is_some_and(|f| f.action.ends_with("/mngdelegate.pl")) && p.hidden("ReviewID").as_deref() == Some(review_id)) {
            return Ok(());
        }
        self.open_my_review_page(&format!("Delegate{review_id}"), review_id, "/mngdelegate.pl", "ReviewID")
    }

    /// The delegate page of a review: who is delegated, and what can be done.
    pub fn delegate_page(&mut self, review_id: &str) -> Result<DelegatePage> {
        self.open_delegate(review_id)?;
        parse_delegate_page(self.current()?).ok_or_else(|| anyhow!("the delegate page could not be read"))
    }

    /// A command of the delegate page, with some of its boxes filled.
    fn delegate_cmd(&mut self, review_id: &str, set: &[(&str, &str)], cmd: &str) -> Result<DelegatePage> {
        self.open_delegate(review_id)?;
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        if !page.has_command(cmd) {
            bail!("the delegate page does not offer this now: open it again");
        }
        let mut form = page.form().context("the delegate page has no form")?.clone();
        for (k, v) in set {
            if !form.set(k, v) {
                bail!("the delegate page has no box '{k}'");
            }
        }
        let next = self.http.submit(page, &form, Some(cmd))?;
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        let parsed = parse_delegate_page(&next);
        let (title, says) = (next.title.clone(), page_says(&next));
        self.page = Some(next);
        parsed.filter(|d| d.review_id == review_id).ok_or_else(|| anyhow!("opened '{title}' instead of the delegate page{says}"))
    }

    /// People whose surname contains `name` (the page's *Look up*).
    pub fn delegate_lookup(&mut self, review_id: &str, name: &str) -> Result<DelegatePage> {
        if name.trim().chars().count() < 2 {
            bail!("type at least two letters of the surname");
        }
        self.delegate_cmd(review_id, &[("LookupName", name.trim())], "Lookup")
    }

    /// Whom a PIN belongs to (the page's *Check*).
    pub fn delegate_check(&mut self, review_id: &str, pin: &str) -> Result<DelegatePage> {
        let pin = pin.trim();
        if pin.is_empty() || !pin.chars().all(|c| c.is_ascii_digit()) {
            bail!("a PIN is a number");
        }
        self.delegate_cmd(review_id, &[("dPIN", pin)], "CheckPIN")
    }

    /// Save `pin` as the review's delegate (nothing is sent to them: the
    /// invitation is sent from the page afterwards). Checked first, and
    /// checked afterwards on the page.
    pub fn delegate_save(&mut self, review_id: &str, pin: &str) -> Result<DelegatePage> {
        let pin = pin.trim().to_string();
        let checked = self.delegate_check(review_id, &pin)?;
        if checked.checked.is_empty() {
            bail!("PaperCept names no one for PIN {pin}");
        }
        if !checked.pin.is_empty() {
            bail!("a delegate is already saved on this review: remove it first");
        }
        let d = self.delegate_cmd(review_id, &[("dPIN", &pin)], "SaveDelegatePIN")?;
        if d.pin != pin {
            bail!("PaperCept does not show PIN {pin} as the delegate after saving{}", if d.message.is_empty() { String::new() } else { format!(" (it says: {})", d.message) });
        }
        Ok(d)
    }

    /// Remove the review's delegate (the page's *Delete*), checked afterwards.
    pub fn delegate_delete(&mut self, review_id: &str) -> Result<DelegatePage> {
        let now = self.delegate_page(review_id)?;
        if !now.can_delete {
            bail!("no delegate is saved on this review");
        }
        let d = self.delegate_cmd(review_id, &[], "DeleteDelegate")?;
        if !d.pin.is_empty() {
            bail!("PaperCept still shows PIN {} as the delegate", d.pin);
        }
        Ok(d)
    }

    /// Whether the open "journal" is a conference (see `conf_journal`).
    pub fn in_conference(&self) -> bool {
        self.journal.as_ref().is_some_and(|j| j.code.starts_with("conf:"))
    }

    /// The journal menu: the journals, then the conferences where you review.
    pub fn menu(&self) -> Vec<Journal> {
        self.journals.iter().cloned().chain(self.conferences.iter().map(conf_journal)).collect()
    }

    /// The reviews requested from you by a conference (its Reviewer's
    /// workspace, entered from the site's Access page). Read only: the rows
    /// carry no actions yet. The workspace has no "Show all items": past and
    /// canceled reviews are left out here unless `include_all`.
    /// A conference's Reviewer workspace (revspace.pl), entered from the Access page.
    fn open_conference(&mut self, c: &Conference) -> Result<Page> {
        let access = self.access.clone().ok_or_else(|| anyhow!("not logged in"))?;
        if !access.has_command(&c.command) {
            bail!("the Access page offers no workspace for {}", c.name);
        }
        let form = access.form().context("the Access page has no form")?.clone();
        let next = self.http.submit(&access, &form, Some(&c.command))?;
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        if !next.form().is_some_and(|f| f.action.ends_with("/revspace.pl")) {
            bail!("“Enter” for {} opened '{}' instead of a reviewer workspace{}", c.name, next.title, page_says(&next));
        }
        Ok(next)
    }

    pub fn load_conference(&mut self, c: &Conference, include_all: bool) -> Result<Vec<Assignment>> {
        let next = self.open_conference(c)?;
        let mut out = parse_conference_assignments(&next, &conf_code(c), &c.name);
        if !include_all {
            out.retain(|a| state_is_open(&a.state));
        }
        // Out of the journal's workspace: the next action (or restore) enters it again.
        if !self.in_conference() {
            self.role = None;
        }
        self.page = Some(next);
        Ok(out)
    }

    /// The reviews requested from you in every journal of your Access page
    /// that has a Reviewer's workspace for you, with the problems met (a
    /// journal that cannot be read is skipped). Leaves the session in the last
    /// journal read: restore it afterwards.
    pub fn load_assignments_everywhere(&mut self, include_all: bool) -> Result<(Vec<Assignment>, Vec<String>)> {
        let (mut out, mut problems) = (Vec::new(), Vec::new());
        for j in self.journals.clone() {
            let step = (|| -> Result<Option<Vec<Assignment>>> {
                self.enter_journal(&j.code)?;
                if !self.roles.iter().any(|r| r.kind == RoleKind::Reviewer) {
                    return Ok(None);
                }
                self.enter_reviewer(&j.code)?;
                self.load_assignments(include_all).map(Some)
            })();
            match step {
                Ok(Some(list)) => out.extend(list),
                Ok(None) => {}
                Err(e) if e.downcast_ref::<SessionExpired>().is_some() => return Err(e),
                Err(e) => problems.push(format!("{}: {e:#}", j.name)),
            }
        }
        for c in self.conferences.clone() {
            match self.load_conference(&c, include_all) {
                Ok(list) => out.extend(list),
                Err(e) if e.downcast_ref::<SessionExpired>().is_some() => return Err(e),
                Err(e) => problems.push(format!("{}: {e:#}", c.name)),
            }
        }
        Ok((out, problems))
    }

    pub fn load_reviews(&mut self, paper: &Paper) -> Result<Vec<Review>> {
        self.goto_reviews(&paper.id, &paper.reviews_cmd)?;
        Ok(parse_reviews(self.current()?, &paper.id, &paper.title, &paper.reviews_cmd))
    }

    /// The paper's reviews with what its log records as sent to each reviewer.
    /// The log is read only when a review is open; without it (not readable)
    /// the reviews are still returned.
    pub fn load_reviews_logged(&mut self, paper: &Paper) -> Result<Vec<Review>> {
        let mut rs = self.load_reviews(paper)?;
        if !rs.iter().any(|r| r.is_open()) {
            return Ok(rs);
        }
        match self.load_log(paper) {
            Ok(mut sent) => {
                for r in &mut rs {
                    r.sent = sent.remove(&r.review_id).unwrap_or_default();
                }
            }
            Err(e) if e.downcast_ref::<SessionExpired>().is_some() => return Err(e),
            Err(_) => {}
        }
        Ok(rs)
    }

    /// The paper's Log page (Submissions menu → Log), read from its reviews page.
    fn load_log(&mut self, paper: &Paper) -> Result<std::collections::HashMap<String, Vec<Sent>>> {
        self.cmd("Log")?;
        let p = self.current()?;
        if !p.form().is_some_and(|f| f.action.ends_with("/log.pl")) || !p.hidden("Submission_ID").is_some_and(|s| same_id(&s, &paper.id)) {
            bail!("opened '{}' instead of the log of {}", p.title, paper.id);
        }
        Ok(parse_log(p))
    }

    /// Every dated event of the paper's Log page (for its timeline).
    pub fn load_log_events(&mut self, paper: &Paper) -> Result<Vec<LogEvent>> {
        self.goto_reviews(&paper.id, &paper.reviews_cmd)?;
        self.cmd("Log")?;
        let p = self.current()?;
        if !p.form().is_some_and(|f| f.action.ends_with("/log.pl")) || !p.hidden("Submission_ID").is_some_and(|s| same_id(&s, &paper.id)) {
            bail!("opened '{}' instead of the log of {}", p.title, paper.id);
        }
        Ok(parse_log_events(p))
    }

    /// The paper's Publication Decision page (Submissions menu → Decision).
    fn open_decision(&mut self, paper: &Paper) -> Result<()> {
        self.goto_reviews(&paper.id, &paper.reviews_cmd)?;
        self.cmd("ManageDecision")?;
        let p = self.current()?;
        if !p.form().is_some_and(|f| f.action.ends_with("/decision.pl")) || !p.hidden("Submission_ID").is_some_and(|s| same_id(&s, &paper.id)) {
            bail!("opened '{}' instead of the decision page of {}", p.title, paper.id);
        }
        Ok(())
    }

    /// A submission's Archive page (Submissions menu → Archive): through
    /// the paper's reviews when it is in the list, else with "Go to".
    fn open_archive(&mut self, id: &str, paper: Option<&Paper>) -> Result<()> {
        match paper {
            Some(p) => self.goto_reviews(&p.id, &p.reviews_cmd)?,
            None => self.goto_submission(id)?,
        }
        self.cmd("Archive")?;
        let p = self.current()?;
        if !is_archive_of(p, id) {
            bail!("opened '{}' instead of the archive of {}", p.title, id);
        }
        Ok(())
    }

    /// Open the Files page of submission `id` (Submissions menu → Files).
    fn open_files(&mut self, id: &str, paper: Option<&Paper>) -> Result<()> {
        match paper {
            Some(p) => self.goto_reviews(&p.id, &p.reviews_cmd)?,
            None => self.goto_submission(id)?,
        }
        self.cmd("Files")?;
        let p = self.current()?;
        if !is_files_of(p, id) {
            bail!("opened '{}' instead of the files of {}", p.title, id);
        }
        Ok(())
    }

    /// The files of every version of submission `id`, newest first as listed.
    pub fn paper_files(&mut self, id: &str, paper: Option<&Paper>) -> Result<Vec<PaperFile>> {
        self.open_files(id, paper)?;
        Ok(parse_files(self.current()?))
    }

    /// One of the files of `paper_files` (only its Download links are followed).
    pub fn paper_file(&mut self, id: &str, paper: Option<&Paper>, cmd: &str) -> Result<Download> {
        if !FILE_DOWNLOAD.is_match(cmd) {
            bail!("'{cmd}' is not a file of the Files page");
        }
        let here = self.current()?;
        if !(is_files_of(here, id) && here.has_command(cmd)) {
            self.open_files(id, paper)?;
        }
        if !parse_files(self.current()?).iter().any(|f| f.command == cmd) {
            bail!("the Files page of {id} does not list that file");
        }
        self.fetch_file(cmd)
    }

    /// Open a submission's page ("Database Entry") by its number with the
    /// menu bar's "Go to" box, as for one that is not in your workspace list.
    fn goto_submission(&mut self, id: &str) -> Result<()> {
        self.goto_workspace()?;
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        if !page.has_command("GoTo") {
            bail!("the workspace has no “Go to” box");
        }
        let mut form = page.form().context("the workspace has no form")?.clone();
        if !form.set("GoToTarget", id) {
            bail!("the workspace has no “Go to” box");
        }
        let next = self.http.submit(page, &form, Some("GoTo"))?;
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        if !next.title.starts_with("Database Entry") || !next.hidden("Submission_ID").is_some_and(|s| same_id(&s, id)) {
            let title = next.title.clone();
            self.page = Some(next);
            bail!("“Go to {id}” opened '{title}' instead of the submission");
        }
        self.page = Some(next);
        Ok(())
    }

    /// The earlier submissions a paper was resubmitted from, newest first,
    /// from the "Previous submission ID" of each one's details.
    pub fn previous_submissions(&mut self, paper: &Paper) -> Result<Vec<String>> {
        self.goto_reviews(&paper.id, &paper.reviews_cmd)?;
        self.cmd("Details")?;
        let p = self.current()?;
        if !p.title.starts_with("Database Entry") || !p.hidden("Submission_ID").is_some_and(|s| same_id(&s, &paper.id)) {
            bail!("opened '{}' instead of the details of {}", p.title, paper.id);
        }
        let mut out: Vec<String> = Vec::new();
        let mut prev = previous_submission_id(p);
        while let Some(id) = prev.take() {
            if same_id(&id, &paper.id) || out.iter().any(|o| same_id(o, &id)) || out.len() >= 10 {
                break;
            }
            out.push(id.clone());
            self.goto_submission(&id)?;
            prev = previous_submission_id(self.current()?);
        }
        Ok(out)
    }

    /// Every item of the paper's Archive with its details. Only reads: each
    /// item is opened as its link does (never Update or Delete).
    pub fn load_archive(&mut self, id: &str, paper: Option<&Paper>) -> Result<Vec<ArchiveItem>> {
        self.open_archive(id, paper)?;
        let mut items = parse_archive_list(self.current()?);
        for it in items.iter_mut() {
            let got = self.cmd(&format!("Open{}", it.id)).and_then(|_| {
                let p = self.current()?;
                if !is_archive_of(p, id) {
                    bail!("opened '{}' instead of the archive of {}", p.title, id);
                }
                parse_archive_item(p, &it.id).with_context(|| format!("the details of archive item {} were not shown", it.id))
            });
            match got {
                Ok(fields) => it.fields = fields,
                Err(e) if e.downcast_ref::<SessionExpired>().is_some() => return Err(e),
                Err(e) => {
                    it.error = e.to_string();
                    // Back to the list for the next item.
                    if !self.current().is_ok_and(|p| is_archive_of(p, id)) {
                        self.open_archive(id, paper)?;
                    }
                }
            }
        }
        Ok(items)
    }

    pub fn load_decision(&mut self, paper: &Paper) -> Result<DecisionPage> {
        self.open_decision(paper)?;
        Ok(parse_decision(self.current()?))
    }

    /// The text of one of the site's form letters, as "load" puts it in the
    /// cover message.
    pub fn load_form_letter(&mut self, paper: &Paper, letter: &str) -> Result<String> {
        self.open_decision(paper)?;
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = page.form().context("the decision page has no form")?.clone();
        if !form.select("FormLetter", letter) {
            bail!("PaperPlaza offers no form letter '{letter}' for this paper");
        }
        let next = self.http.submit(page, &form, Some("LoadFormLetter"))?;
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        let cover = next.form().and_then(|f| f.value("Cover_message").map(str::to_string)).context("PaperPlaza did not answer with the decision page")?;
        self.page = Some(next);
        Ok(cover)
    }

    /// Save a draft decision on the paper's decision page, as its "Save as
    /// draft" links do (with `notify`: "Save … and send an e-mail notification"
    /// to the handlers ticked). Never executes the decision. Before a new
    /// draft the site's own version check runs; its question comes back as
    /// `Confirm` unless `confirmed`. The page is read again to check the draft.
    pub fn save_decision(&mut self, paper: &Paper, d: &DecisionDraft, confirmed: bool) -> Result<DecisionSave> {
        if self.viewer() {
            return Err(crate::http::ViewerMode("Save the decision draft".into()).into());
        }
        self.open_decision(paper)?;
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let before = parse_decision(page);
        let mut form = page.form().context("the decision page has no form")?.clone();
        if !form.select("Publication_decision", &d.decision) {
            bail!("PaperPlaza does not offer the decision '{}' for this paper", d.decision);
        }
        if let Some(r) = &d.report {
            if !form.set("DecisionReport", r) {
                bail!("this decision page has no formal report");
            }
        }
        form.set("Cover_message", &d.cover);
        form.set("Note", &d.note);
        for q in &before.questions {
            form.set_checked(&format!("FollowupValue{}", q.index), d.yes.contains(&q.index));
        }
        for h in &before.handlers {
            form.set_checked(&format!("MailTo{}", h.pin), d.mail_to.contains(&h.pin));
        }
        let (cmd, number) = if d.notify {
            if !before.handlers.iter().any(|h| d.mail_to.contains(&h.pin)) {
                bail!("choose at least one person to notify");
            }
            let n = before.notify_draft.context("the page offers no “Save … and send an e-mail notification”")?;
            (format!("SaveAndSendAs{n}"), n)
        } else if d.overwrite && before.current > 0 {
            (format!("SaveAsDraft{}", before.current), before.current)
        } else {
            let n = before.new_draft.context("the page offers no new draft")?;
            (format!("SaveAsDraft{n}"), n)
        };
        if !page.has_command(&cmd) {
            bail!("'{cmd}' is not on the decision page");
        }
        // The site asks PaperPlaza first when its link says so (confirmversion).
        if let Some((url, body)) = version_check(page, &cmd) {
            let referer = page.url.clone();
            let answer = self.http.post_ajax(&url, body, "text/plain;charset=UTF-8", &referer)?;
            let answer = answer.trim().to_string();
            if answer.starts_with("Error") {
                bail!("PaperPlaza: {answer}");
            }
            if answer != "None found" && !confirmed {
                return Ok(DecisionSave::Confirm(answer));
            }
        }
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let next = self.http.submit(page, &form, Some(&cmd))?;
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        self.page = Some(next);
        // Check on the page read again.
        self.open_decision(paper)?;
        let after = parse_decision(self.current()?);
        if after.current != number || after.decision != d.decision {
            bail!(
                "PaperPlaza did not confirm the draft: the page now says “{}” with the decision “{}”. Check the decision page on PaperPlaza.",
                after.status,
                after.decision
            );
        }
        let who: Vec<String> = before.handlers.iter().filter(|h| d.notify && d.mail_to.contains(&h.pin)).map(|h| h.label.clone()).collect();
        let done = if who.is_empty() { format!("Saved as draft {number}.") } else { format!("Saved as draft {number}; PaperPlaza e-mailed {}.", who.join("; ")) };
        Ok(DecisionSave::Saved(done, after))
    }

    fn fresh_review(&mut self, r: &Review) -> Result<Review> {
        self.goto_reviews(&r.paper_id, &r.reviews_cmd)?;
        parse_reviews(self.current()?, &r.paper_id, &r.paper_title, &r.reviews_cmd)
            .into_iter()
            .find(|x| x.review_id == r.review_id)
            .ok_or_else(|| anyhow!("review {} is no longer listed for {}", r.review_id, r.paper_id))
    }

    /// Your Reviewers list as shown on the paper's "Request a Review" page,
    /// with the paper's keywords that each reviewer lists.
    pub fn load_candidates(&mut self, paper: &Paper) -> Result<(PaperInfo, Vec<Candidate>)> {
        let (abstract_text, keywords) = self.load_abstract(paper).unwrap_or_default();
        self.open_request_review(paper)?;
        let doc = self.current()?.doc();
        let mut info = paper_info_in(&doc);
        info.past = past_reviewers_in(&doc);
        let mut cands = candidates_in(&doc);
        drop(doc);
        info.abstract_text = abstract_text;
        if !keywords.is_empty() {
            info.keywords = keywords;
        }
        crate::recommend::rank(&info, &mut cands);
        Ok((info, cands))
    }

    /// Open the paper's "Request a Review" page (your whole Reviewers list).
    fn open_request_review(&mut self, paper: &Paper) -> Result<()> {
        self.goto_reviews(&paper.id, &paper.reviews_cmd)?;
        self.cmd("RequestReview")?;
        let p = self.current()?;
        let for_paper = match p.hidden("Submission_ID") {
            Some(s) => same_id(&s, &paper.id),
            None => p.text().contains(&format!("Submission {}", paper.id)),
        };
        if !p.form().is_some_and(|f| f.action.ends_with("/requestreview.pl")) || !for_paper {
            bail!("opened '{}' instead of the Request a Review page of {}", p.title, paper.id);
        }
        Ok(())
    }

    /// Abstract and keywords from the paper's Details page ("Database Entry").
    pub fn load_abstract(&mut self, paper: &Paper) -> Result<(String, Vec<String>)> {
        self.goto_reviews(&paper.id, &paper.reviews_cmd)?;
        self.cmd("Details")?;
        let p = self.current()?;
        if !p.title.starts_with("Database Entry") || !p.hidden("Submission_ID").is_some_and(|s| same_id(&s, &paper.id)) {
            bail!("opened '{}' instead of the details of {}", p.title, paper.id);
        }
        Ok(parse_abstract(p))
    }

    /// Open "Add PINs to Your Reviewers List" (pins.pl with AddReviewers=ON)
    /// through the link on your Reviewers page.
    fn open_pin_search(&mut self) -> Result<()> {
        let here = self.page.as_ref().is_some_and(|p| p.form().is_some_and(|f| f.action.ends_with("/pins.pl")) && p.hidden("AddReviewers").as_deref() == Some("ON"));
        if here {
            return Ok(());
        }
        self.goto_workspace()?;
        self.cmd("Reviewers")?;
        let p = self.current()?;
        let url = add_pins_link(p).ok_or_else(|| {
            anyhow!("could not find the link to “Add PINs to Your Reviewers List” on the '{}' page (that page has not been captured yet)", p.title)
        })?;
        let referer = p.url.clone();
        let next = self.http.get(&url, Some(&referer))?;
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        if !next.form().is_some_and(|f| f.action.ends_with("/pins.pl")) || next.hidden("AddReviewers").as_deref() != Some("ON") {
            bail!("the Reviewers page link opened '{}', not the Add PINs search", next.title);
        }
        self.page = Some(next);
        Ok(())
    }

    /// Search the whole PIN database (as "Add PINs to Your Reviewers List"
    /// does). `field` is one of the "Search in" values, e.g. "Keywords",
    /// "Surname", "Email_address", "PIN". Reads at most `max_pages` pages of 200.
    pub fn search_pins(&mut self, field: &str, query: &str, max_pages: u32) -> Result<(Vec<Candidate>, Option<u32>)> {
        if query.trim().is_empty() {
            bail!("type something to search for");
        }
        self.open_pin_search()?;
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = page.form().context("the PIN search page has no form")?.clone();
        if !form.select("SearchIn", field) {
            bail!("'{field}' is not a search field on this page");
        }
        form.set("SearchFor", query);
        form.set_checked("IncludeKeywords", true);
        form.select("PageviewRows", "200");
        let next = self.http.submit(page, &form, Some("Search"))?;
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        self.page = Some(next);
        let mut out = parse_pin_results(self.current()?);
        let mut pages = page_of(self.current()?).map(|(_, t)| t);
        let mut read = 1;
        while let Some((cur, total)) = page_of(self.current()?) {
            if cur >= total || read >= max_pages {
                break;
            }
            read += 1;
            self.cmd("Next")?;
            let before = out.len();
            for c in parse_pin_results(self.current()?) {
                if !out.iter().any(|x| x.pin == c.pin) {
                    out.push(c);
                }
            }
            if out.len() == before {
                break;
            }
        }
        if pages.is_some_and(|t| t <= read) {
            pages = None;
        }
        Ok((out, pages))
    }

    /// Add people to your Reviewers list, one PIN search each, as ticking them
    /// in the results and clicking "Add to list" does.
    pub fn add_to_list(&mut self, pin: &str) -> Result<String> {
        if self.viewer() {
            return Err(crate::http::ViewerMode("Add to list".into()).into());
        }
        let (found, _) = self.search_pins("PIN", pin, 1)?;
        let Some(c) = found.iter().find(|c| c.pin == pin) else { bail!("PIN {pin} was not found, or is inactive") };
        if c.in_list {
            return Ok(format!("{} is already on your Reviewers list", c.name));
        }
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = page.form().context("the results page has no form")?.clone();
        let boxname = format!("AddToReviewers{pin}");
        if !form.set_checked(&boxname, true) {
            bail!("{} cannot be added from the results", c.name);
        }
        let next = self.http.submit_clicking(page, &form, "SubmitAddToReviewersList")?;
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        let ok = next.text().contains(&format!("({pin}) was successfully added"));
        let name = c.name.clone();
        self.page = Some(next);
        if ok {
            Ok(format!("{name} was added to your Reviewers list"))
        } else {
            bail!("the site did not confirm adding {name}{}", server_message(self.current()?).map(|m| format!(": {m}")).unwrap_or_default())
        }
    }

    /// Invite reviewers (PINs) to review `paper`, as Request a Review does:
    /// tick them, "Next", then "Send" with the site's cover message. People
    /// not on your Reviewers list are added to it first. Each invitation is
    /// confirmed by finding the reviewer on the paper's Manage Reviews page.
    pub fn request_reviews(&mut self, paper: &Paper, pins: &[String], opts: &InviteOptions) -> Result<Vec<InviteResult>> {
        if self.viewer() {
            return Err(crate::http::ViewerMode("Request a Review".into()).into());
        }
        let mut pins: Vec<String> = pins.iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
        pins.dedup();
        if pins.is_empty() {
            bail!("no reviewers to invite");
        }
        let mut out: Vec<InviteResult> = Vec::new();
        let fail = |out: &mut Vec<InviteResult>, pin: &str, name: &str, msg: String| {
            out.push(InviteResult { pin: pin.to_string(), name: name.to_string(), ok: false, message: msg })
        };

        // Who is missing from the Reviewers list: add them, then reopen the page.
        self.open_request_review(paper)?;
        let missing: Vec<String> = {
            let form = self.current()?.form().context("the Request a Review page has no form")?;
            pins.iter().filter(|p| form.get(&format!("Include{p}")).is_none()).cloned().collect()
        };
        if !missing.is_empty() {
            for pin in &missing {
                if let Err(e) = self.add_to_list(pin) {
                    fail(&mut out, pin, "", format!("not invited: could not add PIN {pin} to your Reviewers list: {e:#}"));
                }
            }
            self.open_request_review(paper)?;
        }

        // Tick the ones that can be requested.
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let form = page.form().context("the Request a Review page has no form")?;
        let mut ok_pins = Vec::new();
        let mut names = std::collections::HashMap::new();
        for pin in &pins {
            if out.iter().any(|r| &r.pin == pin) {
                continue;
            }
            match form.get(&format!("Include{pin}")) {
                None => fail(&mut out, pin, "", format!("not invited: PIN {pin} is still not on your Reviewers list")),
                Some(c) => {
                    let name = NAME_PIN_VALUE.captures(&c.value).map(|m| m[1].trim().to_string()).unwrap_or_else(|| c.value.trim().to_string());
                    if c.disabled {
                        fail(&mut out, pin, &name, format!("{name} was not invited: not available (already approached for this paper, an author, or inactive)"));
                    } else {
                        names.insert(pin.clone(), name);
                        ok_pins.push(pin.clone());
                    }
                }
            }
        }
        if ok_pins.is_empty() {
            return Ok(out);
        }
        let form = prepare_request_form(page, &ok_pins)?;
        let next = self.http.submit(page, &form, Some("Next"))?;
        if next.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        self.page = Some(next);

        // The page with the deadline and the cover message.
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = prepare_send_form(page, &paper.id, &ok_pins, opts)?;
        form.set_checked("SendCopy", opts.copy);
        let sent = self.http.submit(page, &form, Some("Send"))?;
        if sent.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        let reply = server_message(&sent);
        self.page = Some(sent);

        // Confirm on Manage Reviews.
        let reviews = self.load_reviews(paper)?;
        for pin in &ok_pins {
            let name = names.get(pin).cloned().unwrap_or_default();
            match reviews.iter().find(|r| &r.pin == pin && r.of_version(paper.version()) && r.is_open()) {
                Some(r) => out.push(InviteResult { pin: pin.clone(), name: name.clone(), ok: true, message: format!("{name} was invited ({})", r.status_raw) }),
                None => fail(&mut out, pin, &name, format!(
                    "{name} does not appear on the Manage Reviews page after sending{}",
                    reply.as_ref().map(|m| format!("; the site said: {m}")).unwrap_or_default()
                )),
            }
        }
        Ok(out)
    }

    /// The dates on a review's Review Details page.
    pub fn review_dates(&mut self, r: &Review) -> Result<ReviewDates> {
        self.goto_review_details(r)?;
        Ok(parse_review_dates(self.current()?))
    }

    /// The text of a submitted review, from its Review Details page.
    pub fn review_text(&mut self, r: &Review) -> Result<ReviewText> {
        self.goto_review_details(r)?;
        parse_review_text(self.current()?).ok_or_else(|| anyhow!("the details of review {} show no review text ({})", r.review_id, r.status_raw))
    }

    // -- files -------------------------------------------------------------

    /// Download the file that `command(cmd)` sends from the current page.
    fn fetch_file(&mut self, cmd: &str) -> Result<Download> {
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        if !page.has_command(cmd) {
            bail!("'{cmd}' is not available on the page '{}'", page.title);
        }
        let form = page.form().context("the page has no form")?.clone();
        match self.http.download(page, &form, cmd)? {
            Fetched::File(d) => Ok(d),
            Fetched::Page(p) if p.is_login_form() => {
                self.page = None;
                Err(SessionExpired.into())
            }
            Fetched::Page(p) => {
                let why = server_message(&p).unwrap_or_else(|| p.title.clone());
                self.page = Some(p);
                bail!("PaperPlaza showed the page '{why}' instead of the file")
            }
        }
    }

    /// The manuscript of the paper's current version (its title link on the workspace).
    pub fn manuscript(&mut self, paper: &Paper) -> Result<Download> {
        if paper.download_cmd.is_empty() {
            bail!("the workspace shows no manuscript link for {}", paper.number);
        }
        self.find_in_workspace(&paper.download_cmd)?;
        self.fetch_file(&paper.download_cmd)
    }

    /// A file attached to a review ("Attachment to the Comments to the Author").
    pub fn review_attachment(&mut self, r: &Review, cmd: &str) -> Result<Download> {
        let here = self.current()?;
        if !(here.hidden("Review_ID").as_deref() == Some(r.review_id.as_str()) && here.has_command(cmd)) {
            self.goto_review_details(r)?;
        }
        self.fetch_file(cmd)
    }

    /// The files listed in a submission's popup of the Reviewer's workspace.
    pub fn submission_files(&mut self, details_cmd: &str) -> Result<Vec<FileLink>> {
        self.find_in_reviewer_workspace(details_cmd)?;
        self.cmd(details_cmd)?;
        parse_submission_files(self.current()?).ok_or_else(|| anyhow!("the submission data and files did not open"))
    }

    /// One of the files of `submission_files`.
    pub fn submission_file(&mut self, details_cmd: &str, cmd: &str) -> Result<Download> {
        if !self.current()?.has_command(cmd) {
            self.submission_files(details_cmd)?;
        }
        self.fetch_file(cmd)
    }

    /// Open the editor workspace page that offers `cmd` (next pages, then "Show all").
    fn find_in_workspace(&mut self, cmd: &str) -> Result<()> {
        if self.page.as_ref().is_some_and(|p| p.has_command(cmd) && p.form().is_some_and(|f| f.action.ends_with("workspace.pl"))) {
            return Ok(());
        }
        self.goto_workspace()?;
        for show_all in [false, true] {
            if show_all {
                let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
                let mut form = page.form().context("workspace has no form")?.clone();
                if form.get("ShowAll").is_some_and(|c| c.checked) || !form.set_checked("ShowAll", true) {
                    break;
                }
                let next = self.http.submit(page, &form, None)?;
                if next.is_login_form() {
                    self.page = None;
                    return Err(SessionExpired.into());
                }
                self.page = Some(next);
            }
            // The site reopens the workspace on the page last shown: from the first one.
            let here = self.current()?;
            if !here.has_command(cmd) && here.has_command("First") && page_of(here).is_some_and(|(cur, _)| cur > 1) {
                self.cmd("First")?;
            }
            for _ in 0..50 {
                if self.current()?.has_command(cmd) {
                    return Ok(());
                }
                match page_of(self.current()?) {
                    Some((cur, total)) if cur < total && self.current()?.has_command("Next") => self.cmd("Next")?,
                    _ => break,
                }
            }
        }
        bail!("the paper is no longer listed in your workspace")
    }

    /// The reviews of a paper you reviewed, as "Inspect the reviews" shows
    /// them in the Reviewer's workspace.
    pub fn inspect_reviews(&mut self, review_id: &str) -> Result<Inspection> {
        if self.in_conference() {
            // A submitted review's "Review" link opens the conference's reviews overview.
            let cmd = format!("ReviewPaper{review_id}");
            self.find_in_reviewer_workspace(&cmd)?;
            self.cmd(&cmd)?;
            let p = self.current()?;
            if p.form().is_some_and(|f| f.action.ends_with("/reviewform.pl")) {
                bail!("your review is not submitted yet: the conference shows the reviews once it is");
            }
            return parse_conf_review_overview(p, review_id).ok_or_else(|| anyhow!("opened '{}' instead of the reviews of review {review_id}", p.title));
        }
        let cmd = format!("Inspect{review_id}");
        self.find_in_reviewer_workspace(&cmd)?;
        self.cmd(&cmd)?;
        let p = self.current()?;
        if !p.form().is_some_and(|f| f.action.ends_with("/inspectreviews.pl")) || p.hidden("Review_ID").as_deref() != Some(review_id) {
            bail!("opened '{}' instead of the reviews of review {review_id}", p.title);
        }
        Ok(parse_inspection(p))
    }

    /// Open the Reviewer's workspace page that offers `cmd` (with "Show all
    /// items" and the next pages if needed).
    fn find_in_reviewer_workspace(&mut self, cmd: &str) -> Result<()> {
        if self.page.as_ref().is_some_and(|p| p.has_command(cmd)) {
            return Ok(());
        }
        let (Some(j), Some(r)) = (self.journal.clone(), self.role.clone()) else { bail!("no workspace is open") };
        if r.kind != RoleKind::Reviewer {
            bail!("'{}' is not a reviewer workspace", r.label);
        }
        if self.in_conference() {
            let code = j.code.clone();
            let c = self.conferences.iter().find(|c| conf_code(c) == code).cloned().ok_or_else(|| anyhow!("{} is not on your Access page", j.name))?;
            let next = self.open_conference(&c)?;
            self.page = Some(next);
            if self.current()?.has_command(cmd) {
                return Ok(());
            }
            bail!("the {} workspace does not offer this (any more): reload the list", c.name);
        }
        self.enter_journal(&j.code)?;
        self.enter_role(&r.command)?;
        if self.current()?.has_command(cmd) {
            return Ok(());
        }
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = page.form().context("the reviewer workspace has no form")?.clone();
        if !form.get("ShowAll").is_some_and(|c| c.checked) && form.set_checked("ShowAll", true) {
            let next = self.http.submit(page, &form, None)?;
            if next.is_login_form() {
                self.page = None;
                return Err(SessionExpired.into());
            }
            self.page = Some(next);
        }
        for _ in 0..50 {
            if self.current()?.has_command(cmd) {
                return Ok(());
            }
            match page_of(self.current()?) {
                Some((cur, total)) if cur < total && self.current()?.has_command("Next") => self.cmd("Next")?,
                _ => break,
            }
        }
        bail!("this review is not listed in your Reviewer's workspace, or its reviews cannot be inspected")
    }

    // -- actions -----------------------------------------------------------

    /// Cancel a review request (no cancellation notice is sent).
    pub fn cancel_review(&mut self, r: &Review) -> Result<String> {
        let now = self.fresh_review(r)?;
        if !now.is_open() {
            bail!("not canceled: the review is '{}'", now.status_raw);
        }
        self.cmd(&r.details_cmd)?;
        if self.current()?.hidden("Review_ID").as_deref() != Some(r.review_id.as_str()) {
            bail!("opened the wrong review page; nothing was changed");
        }
        self.cmd("CancelReview")?;
        let after = self.fresh_review(r)?;
        if after.state.to_lowercase().starts_with("cancel") {
            Ok(format!("Canceled. Status: {}", after.status_raw))
        } else {
            bail!("the server did not cancel it; status is still '{}'", after.status_raw)
        }
    }

    /// Send a message to the reviewer through "Contact the reviewer".
    /// An empty `subject` keeps the site's default subject.
    pub fn contact_reviewer(
        &mut self,
        r: &Review,
        subject: &str,
        cc: &str,
        message: &str,
        opts: &ContactOptions,
        attachment: Option<(&str, &[u8])>,
    ) -> Result<String> {
        if message.trim().is_empty() {
            bail!("the message is empty");
        }
        self.goto_review_details(r)?;
        self.cmd("ContactReviewer")?;
        let page = self.current()?;
        let mut form = page.form().context("the contact page has no form")?.clone();
        if !form.action.ends_with("contactreviewer.pl") || form.value("Review_ID") != Some(r.review_id.as_str()) {
            bail!("opened '{}' instead of the contact form for review {}", page.title, r.review_id);
        }
        let to = contact_recipient(page).unwrap_or_default();
        if !subject.trim().is_empty() {
            form.set("Subject", subject);
        }
        form.set("Cc", cc);
        form.set("Cover_message", message);
        form.set_checked("DoNotArchive", opts.do_not_archive);
        form.set_checked("MyEyesOnly", opts.my_eyes_only && !opts.do_not_archive);
        form.set_checked("DoNotCopyMe", opts.do_not_copy_me);
        if let Some((name, bytes)) = attachment {
            form.attach("Attachment", name, bytes.to_vec());
        }
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let result = self.http.submit(page, &form, Some("SendMessage"))?;
        if result.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        let still_form = result.form().is_some_and(|f| f.action.ends_with("contactreviewer.pl") && f.get("Cover_message").is_some());
        let msg = server_message(&result);
        self.page = Some(result);
        if still_form {
            bail!("the site kept the message form open{}", msg.map(|m| format!(": {m}")).unwrap_or_default());
        }
        Ok(format!("Sent{}.", if to.is_empty() { String::new() } else { format!(" to {to}") }))
    }

    /// Open the site's "Send Thank You Notes" page (Reminders and thanks →
    /// "Send a thank you note for all or some reviews…") of the open journal.
    fn open_thank_you_notes(&mut self) -> Result<()> {
        self.goto_workspace()?;
        self.cmd("Reminders")?;
        self.cmd("SendThankYouNotesAll")?;
        let p = self.current()?;
        if !p.form().is_some_and(|f| f.action.ends_with("/sendthankyounotes.pl")) {
            bail!("opened '{}' instead of the Send Thank You Notes page", p.title);
        }
        Ok(())
    }

    /// The reviews the site has not yet thanked (its Send Thank You Notes list).
    pub fn unthanked(&mut self) -> Result<Vec<Unthanked>> {
        self.open_thank_you_notes()?;
        Ok(parse_unthanked(self.current()?))
    }

    /// The Send Thank You Notes list with the site's two letters (for
    /// agreeing to review, for the review).
    pub fn thank_you_page(&mut self) -> Result<(Vec<Unthanked>, String, String)> {
        self.open_thank_you_notes()?;
        let p = self.current()?;
        let f = p.form().context("the Send Thank You Notes page has no form")?;
        let letter = |n: &str| f.value(n).unwrap_or_default().to_string();
        Ok((parse_unthanked(p), letter("Cover_message_1"), letter("Cover_message_2")))
    }

    /// Send the site's own thank-you notes, with its own letters, to exactly
    /// the boxes named in `boxes` (see Unthanked). Errors before anything is
    /// sent are returned as Err; once the notes were submitted, the result says
    /// what the list shows afterwards, so the caller can tell what was sent.
    /// `letters`: replace the site's letter for agreeing to review, for the
    /// review (None: the site's own).
    pub fn send_thank_you_notes(&mut self, boxes: &[String], copy_me: bool, letters: [Option<&str>; 2]) -> Result<AfterSend<Unthanked>> {
        if boxes.is_empty() {
            bail!("no review to thank");
        }
        self.open_thank_you_notes()?;
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = page.form().context("the Send Thank You Notes page has no form")?.clone();
        let offered: Vec<String> = form.controls.iter().filter(|c| c.name.starts_with("ThankYouFor")).map(|c| c.name.clone()).collect();
        if let Some(gone) = boxes.iter().find(|b| !offered.contains(b)) {
            bail!("{gone} is no longer on the site's list");
        }
        for name in &offered {
            form.set_checked(name, boxes.contains(name));
        }
        form.set_checked("C1", false);
        form.set_checked("C2", false);
        form.set_checked("SendCopies", copy_me);
        for (name, text) in ["Cover_message_1", "Cover_message_2"].into_iter().zip(letters) {
            if let Some(t) = text {
                form.set(name, t);
            }
        }
        for (prefix, letter) in [("ThankYouForAccepting", "Cover_message_1"), ("ThankYouForSubmitting", "Cover_message_2")] {
            if boxes.iter().any(|b| b.starts_with(prefix)) && form.value(letter).is_none_or(|v| v.trim().is_empty()) {
                bail!("the site's thank-you letter ({letter}) is empty");
            }
        }
        let result = self.http.submit(page, &form, Some("SendThankYouNotes"));
        let after = match result {
            Err(e) => return Ok(AfterSend { problem: Some(format!("{e:#}")), remaining: None }),
            Ok(p) if p.is_login_form() => {
                self.page = None;
                return Ok(AfterSend { problem: Some("the session expired while sending".into()), remaining: None });
            }
            Ok(p) => p,
        };
        let msg = server_message(&after);
        self.page = Some(after);
        match self.unthanked() {
            Ok(remaining) => Ok(AfterSend { problem: None, remaining: Some(remaining) }),
            Err(e) => Ok(AfterSend { problem: Some(format!("sent, but the list could not be read again ({e:#}){}", msg.map(|m| format!("; the site said: {m}")).unwrap_or_default())), remaining: None }),
        }
    }

    /// Open one of the site's reminder lists (Reminders and thanks).
    fn open_site_list(&mut self, which: SiteList) -> Result<()> {
        self.goto_workspace()?;
        self.cmd("Reminders")?;
        self.cmd(which.command())?;
        let p = self.current()?;
        if !p.form().is_some_and(|f| f.action.ends_with(which.script())) {
            bail!("opened '{}' instead of the {} page", p.title, which.title());
        }
        Ok(())
    }

    /// The reviews on one of the site's reminder lists.
    pub fn site_list(&mut self, which: SiteList) -> Result<Vec<SiteItem>> {
        self.open_site_list(which)?;
        Ok(parse_site_list(self.current()?))
    }

    /// One of the site's reminder lists with its letter.
    pub fn site_list_page(&mut self, which: SiteList) -> Result<(Vec<SiteItem>, String)> {
        self.open_site_list(which)?;
        let p = self.current()?;
        let letter = p.form().and_then(|f| f.value("Cover_message")).unwrap_or_default().to_string();
        Ok((parse_site_list(p), letter))
    }

    /// Send the site's own reminders or confirmation requests, with its own
    /// letter, to exactly the reviews `review_ids`. As send_thank_you_notes:
    /// Err only when nothing was sent.
    /// `letter`: replace the site's letter (None: the site's own).
    pub fn send_site_list(&mut self, which: SiteList, review_ids: &[String], copy_me: bool, attach: bool, letter: Option<&str>) -> Result<AfterSend<SiteItem>> {
        if review_ids.is_empty() {
            bail!("no review selected");
        }
        self.open_site_list(which)?;
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let mut form = page.form().with_context(|| format!("the {} page has no form", which.title()))?.clone();
        let offered: Vec<(String, String)> = form.controls.iter().filter(|c| c.name.starts_with("Include")).map(|c| (c.name.clone(), c.value.clone())).collect();
        if let Some(gone) = review_ids.iter().find(|id| !offered.iter().any(|(_, v)| v == *id)) {
            bail!("review {gone} is no longer on the site's {} list", which.title());
        }
        for (name, value) in &offered {
            form.set_checked(name, review_ids.contains(value));
        }
        form.set_checked("CheckAll", false);
        form.set_checked("SendCopies", copy_me);
        form.set_checked("AttachSubmission", attach);
        if let Some(t) = letter {
            form.set("Cover_message", t);
        }
        if form.value("Cover_message").is_none_or(|v| v.trim().is_empty()) {
            bail!("the site's letter is empty");
        }
        let after = match self.http.submit(page, &form, Some("SendReminders")) {
            Err(e) => return Ok(AfterSend { problem: Some(format!("{e:#}")), remaining: None }),
            Ok(p) if p.is_login_form() => {
                self.page = None;
                return Ok(AfterSend { problem: Some("the session expired while sending".into()), remaining: None });
            }
            Ok(p) => p,
        };
        let msg = server_message(&after);
        self.page = Some(after);
        match self.site_list(which) {
            Ok(remaining) => Ok(AfterSend { problem: None, remaining: Some(remaining) }),
            Err(e) => Ok(AfterSend { problem: Some(format!("sent, but the list could not be read again ({e:#}){}", msg.map(|m| format!("; the site said: {m}")).unwrap_or_default())), remaining: None }),
        }
    }

    /// Open the paper's "Contact One or Several Editorial Staff Members" page
    /// (the Contact link of its submission menu, from Manage Reviews).
    fn open_staff_contact(&mut self, paper: &Paper) -> Result<()> {
        self.goto_reviews(&paper.id, &paper.reviews_cmd)?;
        self.cmd("Contact")?;
        let p = self.current()?;
        if !p.form().is_some_and(|f| f.action.ends_with("/contact.pl")) || !p.hidden("Submission_ID").is_some_and(|s| same_id(&s, &paper.id)) {
            bail!("opened '{}' instead of the Contact page of {}", p.title, paper.id);
        }
        Ok(())
    }

    /// The editors handling the paper (senior editor, you) and the default subject.
    pub fn staff_contacts(&mut self, paper: &Paper) -> Result<(Vec<Handler>, String)> {
        self.open_staff_contact(paper)?;
        let p = self.current()?;
        let subject = p.form().and_then(|f| f.value("Subject")).unwrap_or_default().to_string();
        Ok((parse_handlers(p), subject))
    }

    /// Send a message through the paper's Contact page to some of its handlers
    /// (`to`: their addresses as the page lists them). An empty `subject`
    /// keeps the site's default subject.
    #[allow(clippy::too_many_arguments)]
    pub fn contact_staff(
        &mut self,
        paper: &Paper,
        to: &[String],
        subject: &str,
        cc: &str,
        message: &str,
        opts: &ContactOptions,
        attachment: Option<(&str, &[u8])>,
    ) -> Result<String> {
        if message.trim().is_empty() {
            bail!("the message is empty");
        }
        if to.is_empty() {
            bail!("choose at least one recipient");
        }
        self.open_staff_contact(paper)?;
        let page = self.current()?;
        let handlers = parse_handlers(page);
        let mut names = Vec::new();
        for a in to {
            let h = handlers.iter().find(|h| &h.address == a).with_context(|| format!("{a} is not listed as a handler of {} any more; nothing was sent", paper.id))?;
            names.push(format!("{} ({})", h.name, h.role));
        }
        let mut form = page.form().context("the Contact page has no form")?.clone();
        // As a click on each name does (the browser sends the line breaks as CR LF).
        form.set("To", &to.join(",\r\n"));
        if !subject.trim().is_empty() {
            form.set("Subject", subject);
        }
        form.set("Cc", cc);
        form.set("Cover_message", message);
        form.set_checked("MyEyesOnly", opts.my_eyes_only);
        form.set_checked("DoNotCopyMe", opts.do_not_copy_me);
        if let Some((name, bytes)) = attachment {
            form.attach("Attachment", name, bytes.to_vec());
        }
        let page = self.page.as_ref().ok_or_else(|| anyhow!("not logged in"))?;
        let result = self.http.submit(page, &form, Some("SendMessage"))?;
        if result.is_login_form() {
            self.page = None;
            return Err(SessionExpired.into());
        }
        let still_form = result.form().is_some_and(|f| f.action.ends_with("/contact.pl") && f.get("Cover_message").is_some());
        let msg = server_message(&result);
        self.page = Some(result);
        if still_form {
            bail!("the site kept the message form open{}", msg.map(|m| format!(": {m}")).unwrap_or_default());
        }
        Ok(format!("Sent to {}.", names.join(", ")))
    }

    /// Extend the review deadline by `days`, as the "Extend the deadline" box does.
    pub fn extend_deadline(&mut self, r: &Review, days: u32) -> Result<String> {
        let due = self.extend_once(r, days)?;
        Ok(format!("New due date: {due}"))
    }

    /// One extension; returns the new due date as the site writes it.
    fn extend_once(&mut self, r: &Review, days: u32) -> Result<String> {
        if !EXTENSIONS.contains(&days) {
            bail!("the site only offers extensions of {EXTENSIONS:?} days");
        }
        if !r.is_open() {
            bail!("not extended: the review is '{}'", r.status_raw);
        }
        let page = self.current()?;
        let token = page.hidden("Token").context("no session token on the current page")?;
        let base = page.url.rsplit_once('/').map(|(b, _)| b.to_string()).context("bad page URL")?;
        let referer = page.url.clone();
        let body = format!("Token={token}&ExtendDeadline=ON&ReviewID={}&Extension={days}", r.review_id);
        let text = self.http.post_ajax(&format!("{base}/reviews_aja.pl"), body, "text/plain;charset=UTF-8", &referer)?;
        let text = text.trim();
        if text.starts_with("Error") || text.is_empty() {
            bail!("{}", if text.is_empty() { "empty answer from the server" } else { text });
        }
        let due = text.split('&').nth(1).unwrap_or(text);
        Ok(strip_tags(due).trim().to_string())
    }

    /// Move the deadline to `until` with several extensions in a row, as the
    /// site's box allows ("Click again for a further extension"). Each step
    /// is chosen from the date the site answered, so the result is checked.
    pub fn extend_until(&mut self, r: &Review, until: NaiveDate) -> Result<String> {
        let start = r.due.context("the current due date is not known; reload the list")?;
        let mut due = start;
        let mut done: Vec<u32> = Vec::new();
        while due < until {
            if done.len() >= 12 {
                bail!("stopped after 12 extensions; the deadline is now {}", long(due));
            }
            let step = extension_steps((until - due).num_days())[0];
            let answer = self.extend_once(r, step).map_err(|e| {
                if done.is_empty() { e } else { anyhow!("{e:#}; the deadline had already been moved to {} ({})", long(due), plus_list(&done)) }
            })?;
            let new = parse_date(&answer).with_context(|| format!("PaperPlaza answered '{answer}' after {} days; stopped there", plus_list(&[step])))?;
            if new <= due {
                let before = if done.is_empty() { String::new() } else { format!(" (it had moved from {} by {} days)", long(start), plus_list(&done)) };
                bail!("PaperPlaza kept the deadline at {} after an extension of {step} days; stopped there{before}", long(new));
            }
            done.push(step);
            due = new;
        }
        let how = if done.len() > 1 { format!(" ({} days)", plus_list(&done)) } else { String::new() };
        let off = if due != until { format!("; you asked for {}", long(until)) } else { String::new() };
        Ok(format!("New due date: {}{how}{off}", long(due)))
    }
}

fn long(d: NaiveDate) -> String {
    d.format("%B %-d, %Y").to_string()
}

fn plus_list(steps: &[u32]) -> String {
    steps.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(" + ")
}

// ---------------------------------------------------------------------------
// Parsers (pure functions of a page, also used by `docket parse`)

pub fn parse_journals(page: &Page) -> Vec<Journal> {
    let doc = page.doc();
    let mut out: Vec<Journal> = Vec::new();
    for a in doc.select(&sel("a[href]")) {
        let href = a.value().attr("href").unwrap_or("");
        let Some(c) = JOURNAL_LINK.captures(href) else { continue };
        let code = c[1].to_lowercase();
        if out.iter().any(|j| j.code == code) {
            continue;
        }
        let row = a.ancestors().filter_map(ElementRef::wrap).find(|e| e.value().name() == "tr");
        let cs = row.map(|r| cells(&r)).unwrap_or_default();
        let name = cs.first().map(element_text).unwrap_or_else(|| code.to_uppercase());
        let description = cs.get(2).map(element_text).unwrap_or_default();
        let url = https(&href);
        out.push(Journal { code, name, description, url });
    }
    out
}

static FORM_CHECK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"check\('(\w+)','(options|text|select)','([^']*)'\)").unwrap());
static FORM_LEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"checkcommentslength\('(\w+)',\s*(\d+)").unwrap());

/// The question a form control answers: the first cell of the nearest row
/// where the control is not in that first cell (label, then the rest as help).
fn question_of(el: &ElementRef) -> (String, String) {
    for tr in el.ancestors().filter_map(ElementRef::wrap).filter(|e| e.value().name() == "tr") {
        let cs = cells(&tr);
        let Some(i) = cs.iter().position(|c| c.descendants().any(|d| d.id() == el.id())) else { continue };
        if i == 0 || cs.len() < 2 {
            continue;
        }
        let full = visible_text(&cs[0]);
        let label = cs[0].select(&sel("b")).next().map(|b| visible_text(&b)).filter(|b| !b.is_empty()).unwrap_or_else(|| full.clone());
        let help = norm(&full.replacen(&label, "", 1).replace("Check length", "").replace("Fit to size", ""));
        return (label.trim_end_matches('*').trim().to_string(), help);
    }
    (String::new(), String::new())
}

/// The text of a radio button or checkbox: the next cell when it sits alone
/// in a cell of its row, else the text after it up to a line break.
fn option_text(el: &ElementRef) -> String {
    if let Some(tr) = el.ancestors().filter_map(ElementRef::wrap).find(|e| e.value().name() == "tr") {
        let cs = cells(&tr);
        if cs.len() >= 2 && cs[0].descendants().any(|d| d.id() == el.id()) && visible_text(&cs[0]).is_empty() {
            return visible_text(&cs[1]);
        }
    }
    let mut s = String::new();
    for n in el.next_siblings() {
        match n.value() {
            scraper::Node::Text(t) => s.push_str(t),
            scraper::Node::Element(e) if matches!(e.name(), "br" | "input" | "textarea" | "select" | "table") => break,
            scraper::Node::Element(_) => s.push_str(&ElementRef::wrap(n).map(|e| visible_text(&e)).unwrap_or_default()),
            _ => {}
        }
        s.push(' ');
    }
    norm(&s)
}

/// A review form (reviewform.pl), read from the page: the fields between the
/// hidden `_start` and `_end` inputs, by section, with the required ones and
/// the length limits the page's own checks name.
pub fn parse_review_form(page: &Page) -> Option<ReviewForm> {
    let form = page.form().filter(|f| f.action.ends_with("/reviewform.pl"))?;
    let doc = page.doc();
    let scripts: String = doc.select(&sel("script")).map(|s| s.text().collect::<String>()).collect();
    let required: HashMap<String, String> = FORM_CHECK.captures_iter(&scripts).map(|c| (c[1].to_string(), c[3].to_string())).collect();
    let limits: HashMap<String, usize> = FORM_LEN.captures_iter(&scripts).filter_map(|c| Some((c[1].to_string(), c[2].parse().ok()?))).collect();
    let mut out = ReviewForm { review_id: page.hidden("ReviewID").unwrap_or_default(), ..Default::default() };
    let (mut inside, mut section) = (false, String::new());
    for el in doc.select(&sel("input, textarea, select")) {
        let name = el.value().attr("name").unwrap_or("").to_string();
        if name.is_empty() {
            continue;
        }
        let tag = el.value().name();
        let ty = if tag == "input" { el.value().attr("type").unwrap_or("text").to_lowercase() } else { tag.to_string() };
        if name == "_start" {
            inside = true;
            continue;
        }
        if name == "_end" {
            break;
        }
        if !inside {
            continue;
        }
        if ty == "hidden" {
            if let Some(s) = name.strip_prefix("_start") {
                section = s.replace('_', " ");
            }
            continue;
        }
        let kind = match ty.as_str() {
            "radio" | "checkbox" | "file" | "textarea" | "select" => ty.clone(),
            "submit" | "button" | "image" | "reset" => continue,
            _ => "text".to_string(),
        };
        let value = el.value().attr("value").unwrap_or("").to_string();
        let checked = el.value().attr("checked").is_some();
        if kind == "radio"
            && let Some(f) = out.fields.iter_mut().find(|f| f.name == name)
        {
            f.options.push(FormOption { value: value.clone(), label: option_text(&el) });
            if checked {
                f.value = value;
            }
            continue;
        }
        let (mut label, help) = question_of(&el);
        let mut options = Vec::new();
        let current = match kind.as_str() {
            "radio" => {
                options.push(FormOption { value: value.clone(), label: option_text(&el) });
                if checked { value.clone() } else { String::new() }
            }
            "checkbox" => {
                let text = option_text(&el);
                if label.is_empty() {
                    label = text.clone();
                } else if !text.is_empty() {
                    options.push(FormOption { value: value.clone(), label: text });
                }
                if checked { value.clone() } else { String::new() }
            }
            "textarea" => el.text().collect::<String>().trim_start_matches('\n').to_string(),
            "select" => {
                for o in el.select(&sel("option")) {
                    options.push(FormOption { value: o.value().attr("value").map(str::to_string).unwrap_or_else(|| element_text(&o)), label: element_text(&o) });
                }
                el.select(&sel("option[selected]")).next().map(|o| o.value().attr("value").map(str::to_string).unwrap_or_else(|| element_text(&o))).unwrap_or_default()
            }
            "file" => String::new(),
            _ => value.clone(),
        };
        let max_len = el.value().attr("id").and_then(|id| limits.get(id).copied());
        out.fields.push(FormField { name: name.clone(), kind, section: section.clone(), label, help, options, value: current, required: required.get(&name).cloned(), max_len });
    }
    for tr in doc.select(&sel("tr")) {
        let cs = cells(&tr);
        if cs.len() != 2 {
            continue;
        }
        match element_text(&cs[0]).as_str() {
            "Title" if out.title.is_empty() => out.title = element_text(&cs[1]),
            "Submission number and version" => out.number = element_text(&cs[1]),
            _ => {}
        }
    }
    out.can_save = form.controls.iter().any(|c| c.name == "Save" && c.kind == crate::page::Kind::Submit);
    out.can_submit = form.controls.iter().any(|c| c.name == "Submit") && form.get("Command").is_some();
    out.copy_box = doc
        .select(&sel("input[name=CopyToReviewer]"))
        .next()
        .map(|el| question_of(&el).0)
        .or_else(|| form.get("CopyToReviewer").map(|_| "Send me a copy".to_string()));
    Some(out)
}

static INVITE_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Submission number (\S+?),?\s+Version (\d+)").unwrap());

/// A conference's "Acceptance Decision and Reviews of Submission" page
/// (reviewersreviewinfo.pl), opened by a submitted review's "Review" link:
/// the decision (or that none was taken yet) and the reviews it shows (yours,
/// and the others once the decision is sent).
pub fn parse_conf_review_overview(page: &Page, review_id: &str) -> Option<Inspection> {
    page.form().filter(|f| f.action.ends_with("/reviewersreviewinfo.pl"))?;
    let doc = page.doc();
    let mut out = Inspection { number: page.hidden("Number").unwrap_or_default(), ..Default::default() };
    // The decision: the text after its heading, up to the reviews.
    let text = page.text().replace('\u{a0}', " ").split_whitespace().collect::<Vec<_>>().join(" ");
    let decision = text
        .split_once("Publication Decision")
        .map(|(_, rest)| {
            let lower = rest.to_ascii_lowercase();
            ["reviews of this submission", "details of my review"].iter().filter_map(|k| lower.find(k)).min().map_or(rest, |i| &rest[..i]).trim().to_string()
        })
        .unwrap_or_default();
    for tr in doc.select(&sel("tr")) {
        let cs = cells(&tr);
        if cs.len() == 2 && cs[0].id() != cs[1].id() {
            match element_text(&cs[0]).as_str() {
                "Title" if out.title.is_empty() => out.title = element_text(&cs[1]),
                "Authors" | "Authors or proposers" if out.authors.is_empty() => out.authors = element_text(&cs[1]),
                _ => {}
            }
        }
    }
    let mut reviews: Vec<SharedReview> = Vec::new();
    for table in doc.select(&sel("table")) {
        let rows = crate::page::direct_rows(&table);
        let Some(head) = rows.iter().position(|r| {
            let t: Vec<String> = cells(r).iter().map(|c| element_text(c)).collect();
            ["Reviewer number", "Review ID", "Overall assessment"].iter().all(|k| t.iter().any(|x| x == k))
        }) else { continue };
        let names: Vec<String> = cells(&rows[head]).iter().map(|c| element_text(c)).collect();
        let col = |k: &str| names.iter().position(|x| x == k);
        for r in &rows[head + 1..] {
            let cs = cells(r);
            let at = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(|c| element_text(c)).unwrap_or_default();
            let id = at(col("Review ID"));
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) || reviews.iter().any(|x| x.review_id == id) {
                continue;
            }
            let consider = at(col("Consider as"));
            let grade = at(col("Overall assessment"));
            let recommendation = if consider.is_empty() { grade } else { format!("{grade} · consider as {consider}") };
            let comments = col("Comments to the author").and_then(|i| cs.get(i)).map(cell_text).unwrap_or_default();
            reviews.push(SharedReview { mine: id == review_id, review_id: id, reviewer_no: at(col("Reviewer number")), recommendation, comments });
        }
    }
    if !reviews.iter().any(|r| r.mine) {
        return None;
    }
    out.versions = vec![VersionReviews { heading: "Reviews".to_string(), reviews, decisions: if decision.is_empty() { Vec::new() } else { vec![decision] } }];
    Some(out)
}

static DELEGATE_ENTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"javascript:enter\('(\d+)'").unwrap());
static DELEGATE_DONE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"The delegate[^.]{0,60}?successfully \w+").unwrap());

/// A conference's "Manage Review Delegate Assignment" page (mngdelegate.pl).
pub fn parse_delegate_page(page: &Page) -> Option<DelegatePage> {
    page.form().filter(|f| f.action.ends_with("/mngdelegate.pl"))?;
    let doc = page.doc();
    let mut d = DelegatePage { review_id: page.hidden("ReviewID")?, ..Default::default() };
    if let Some(t) = find_table(&doc, &["Submission number", "Title"]) {
        if let Some(row) = t.rows.first() {
            let cs = cells(row);
            let at = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(|c| element_text(c)).unwrap_or_default();
            d.number = at(t.col("Submission number"));
            d.title = at(t.col("Title"));
        }
    }
    let tidy = |s: &str, drop: &[&str]| {
        let mut s = s.replace('\u{a0}', " ");
        for x in drop {
            s = s.replace(x, "");
        }
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    for tr in doc.select(&sel("tr")) {
        let cs = cells(&tr);
        if cs.len() < 2 {
            continue;
        }
        match element_text(&cs[0]).as_str() {
            "Delegate reviewer's PIN" => {
                if let Some(input) = cs[1].select(&sel("input[name=dPIN]")).next() {
                    d.checked_pin = input.value().attr("value").unwrap_or("").to_string();
                    d.checked = tidy(&element_text(&cs[1]), &["Click on Check to check the PIN", "No PIN"]);
                } else {
                    let text = tidy(&element_text(&cs[1]), &[]);
                    let text = text.strip_suffix("Delete").unwrap_or(&text).trim().to_string();
                    let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
                    d.who = text[digits.len()..].trim().to_string();
                    d.pin = digits;
                }
            }
            "Delegated review history" => d.history = tidy(&element_text(&cs[1]), &[]),
            _ => {}
        }
    }
    d.message = DELEGATE_DONE.find_iter(&page.text().replace('\u{a0}', " ")).map(|m| format!("{}.", m.as_str())).collect::<Vec<_>>().join(" ");
    for a in doc.select(&sel("#output a[href]")) {
        let Some(c) = DELEGATE_ENTER.captures(a.value().attr("href").unwrap_or("")) else { continue };
        let Some(tr) = a.ancestors().filter_map(ElementRef::wrap).find(|e| e.value().name() == "tr") else { continue };
        let cs: Vec<String> = cells(&tr).iter().map(|c| tidy(&element_text(c), &[])).collect();
        let at = |i: usize| cs.get(i).cloned().unwrap_or_default();
        d.results.push(DelegateCandidate { pin: c[1].to_string(), name: format!("{} {}", at(2), at(1)).trim().to_string(), about: at(3) });
    }
    d.can_save = page.has_command("SaveDelegatePIN");
    d.can_delete = page.has_command("DeleteDelegate");
    d.can_invite = page.form().is_some_and(|f| f.get("SendInvitation").is_some());
    Some(d)
}

/// A conference's "Confirm or Decline a Review Request" page (confirm.pl): the
/// request for submission `number`, among those not yet answered.
pub fn parse_conf_invitation(page: &Page, number: &str) -> Option<Invitation> {
    let form = page.form().filter(|f| f.action.ends_with("/confirm.pl"))?;
    form.get(&format!("Decision{number}"))?;
    let doc = page.doc();
    let mut out = Invitation { review_id: page.hidden("Review_ID").unwrap_or_default(), ..Default::default() };
    let mut current = String::new();
    for tr in doc.select(&sel("tr")) {
        let cs = cells(&tr);
        if cs.len() != 2 || cs[0].id() == cs[1].id() {
            continue;
        }
        let label = element_text(&cs[0]);
        let v = || element_text(&cs[1]);
        if label == "Submission number" {
            current = v();
            continue;
        }
        if current != number {
            continue;
        }
        match label.as_str() {
            "Authors" => out.authors = v(),
            "Title" => out.title = v(),
            "Under review as" => out.kind = v(),
            "Date requested" => out.requested_on = v(),
            "Review deadline" => out.deadline = v(),
            "Review requested by" => out.requested_by = v(),
            "Keywords" => out.keywords = v(),
            "Abstract" => out.abstract_text = cell_text(&cs[1]),
            _ => {}
        }
    }
    out.number = number.to_string();
    // The agreement shown (and required by the page) when accepting.
    out.agreement = doc
        .select(&sel("input[name=Checkbox1]"))
        .next()
        .and_then(|el| el.ancestors().filter_map(ElementRef::wrap).find(|e| e.value().name() == "td"))
        .map(|td| element_text(&td))
        .unwrap_or_default();
    Some(out)
}

static NOT_MORE_THAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"not more than (\d+) characters").unwrap());

/// A conference review form (reviewform.pl with `Review_ID`): one framed
/// section per question, its title ending in "*" when an answer is required.
pub fn parse_conf_review_form(page: &Page) -> Option<ReviewForm> {
    let form = page.form().filter(|f| f.action.ends_with("/reviewform.pl"))?;
    let review_id = page.hidden("Review_ID")?;
    let doc = page.doc();
    let mut out = ReviewForm { review_id, ..Default::default() };
    const SKIP: [&str; 4] = ["Countdown", "Command", "AutoSave", "Javascript_Now"];
    // Fields per section, to know which starred sections hold a single question.
    let mut per_section: HashMap<String, BTreeSet<String>> = HashMap::new();
    for el in doc.select(&sel("input, textarea, select")) {
        let name = el.value().attr("name").unwrap_or("").to_string();
        let tag = el.value().name();
        let ty = if tag == "input" { el.value().attr("type").unwrap_or("text").to_lowercase() } else { tag.to_string() };
        if name.is_empty() || SKIP.contains(&name.as_str()) || matches!(ty.as_str(), "hidden" | "submit" | "button" | "image" | "reset") {
            continue;
        }
        let kind = match ty.as_str() {
            "radio" | "checkbox" | "file" | "textarea" | "select" => ty.clone(),
            _ => "text".to_string(),
        };
        let up = |name: &str| el.ancestors().filter_map(ElementRef::wrap).find(|e| e.value().name() == name);
        let legend = up("fieldset").and_then(|f| f.select(&sel("legend")).next()).map(|l| element_text(&l)).unwrap_or_default();
        let required = legend.trim_end().ends_with('*');
        let section = legend.trim_end().trim_end_matches('*').trim().to_string();
        let value = el.value().attr("value").unwrap_or("").to_string();
        let checked = el.value().attr("checked").is_some();
        let row = up("tr");
        let row_cells: Vec<ElementRef> = row.as_ref().map(cells).unwrap_or_default();
        let own_cell = up("td");
        let others: Vec<String> = row_cells.iter().filter(|c| Some(c.id()) != own_cell.as_ref().map(|o| o.id())).map(element_text).filter(|t| !t.is_empty()).collect();
        if kind == "radio" {
            let label = others.join(" · ");
            if let Some(f) = out.fields.iter_mut().find(|f| f.name == name) {
                f.options.push(FormOption { value: value.clone(), label });
                if checked {
                    f.value = value;
                }
                continue;
            }
            per_section.entry(section.clone()).or_default().insert(name.clone());
            out.fields.push(FormField {
                name,
                kind,
                label: section.clone(),
                help: String::new(),
                options: vec![FormOption { value: value.clone(), label }],
                value: if checked { value } else { String::new() },
                required: required.then(|| format!("“{section}” needs an answer")),
                max_len: None,
                section,
            });
            continue;
        }
        // The question: the cell before the field; a bold start is its name, the rest help.
        let first = row_cells.first().filter(|c| Some(c.id()) != own_cell.as_ref().map(|o| o.id()));
        let (mut label, mut help) = (String::new(), String::new());
        if let Some(c) = first {
            let text = element_text(c);
            let bold = c.select(&sel("b, strong")).next().map(|b| element_text(&b)).unwrap_or_default();
            if !bold.is_empty() && text.starts_with(&bold) {
                label = bold.clone();
                help = text[bold.len()..].trim().to_string();
            } else if text.chars().count() <= 60 {
                label = text;
            } else {
                help = text;
            }
        }
        if label.is_empty() {
            label = section.clone();
        }
        let max_len = NOT_MORE_THAN.captures(&help).and_then(|c| c[1].parse().ok());
        let current = match kind.as_str() {
            "textarea" => el.text().collect::<String>().trim_start_matches('\n').to_string(),
            "select" => el
                .select(&sel("option[selected]"))
                .next()
                .map(|o| o.value().attr("value").map(str::to_string).unwrap_or_else(|| element_text(&o)))
                .unwrap_or_default(),
            "checkbox" => if checked { value.clone() } else { String::new() },
            "file" => String::new(),
            _ => value.clone(),
        };
        let options = if kind == "select" {
            el.select(&sel("option")).map(|o| FormOption { value: o.value().attr("value").map(str::to_string).unwrap_or_else(|| element_text(&o)), label: element_text(&o) }).collect()
        } else {
            Vec::new()
        };
        if kind != "file" {
            per_section.entry(section.clone()).or_default().insert(name.clone());
        }
        let required = (required && kind != "file").then(String::new);
        out.fields.push(FormField { name, kind, section, label, help, options, value: current, required, max_len });
    }
    // A starred section with one question (an attachment aside): that answer is
    // required. With several (the contributions), the site decides what is enough.
    for f in out.fields.iter_mut() {
        if f.required.as_deref() == Some("") {
            f.required = (per_section.get(&f.section).map_or(0, |s| s.len()) == 1).then(|| format!("“{}” needs an answer", f.section));
        }
    }
    out.can_save = form.controls.iter().any(|c| c.name == "Save" && c.kind == crate::page::Kind::Submit);
    out.can_submit = form.controls.iter().any(|c| c.name == "Submit" && c.kind == crate::page::Kind::Submit);
    out.number = page.hidden("Number").unwrap_or_default();
    Some(out)
}

/// The "Accept or Decline a Review Invitation" page (confirmreview.pl).
pub fn parse_invitation(page: &Page) -> Invitation {
    let doc = page.doc();
    let mut out = Invitation { review_id: page.hidden("Review_ID").unwrap_or_default(), ..Default::default() };
    // Keywords and Abstract: a full-width heading row, then a full-width row with the text.
    let mut heading = String::new();
    for tr in doc.select(&sel("tr")) {
        let cs = cells(&tr);
        if cs.len() != 2 {
            heading.clear();
            continue;
        }
        if cs[0].id() == cs[1].id() {
            match heading.as_str() {
                "Keywords" => out.keywords = element_text(&cs[0]),
                "Abstract" => out.abstract_text = cell_text(&cs[0]),
                _ => {}
            }
            heading = element_text(&cs[0]);
            continue;
        }
        heading.clear();
        let v = || element_text(&cs[1]);
        match element_text(&cs[0]).as_str() {
            "References" => {
                if let Some(c) = INVITE_REF.captures(&v()) {
                    out.number = format!("{}.{}", &c[1], &c[2]);
                }
            }
            "Title of the submission" => out.title = v(),
            "Authors" if out.authors.is_empty() => out.authors = v(),
            "Under review as" => out.kind = v(),
            "Review requested by" => out.requested_by = v(),
            "Review deadline" => out.deadline = v(),
            "Keywords" => out.keywords = v(),
            "Abstract" => out.abstract_text = cell_text(&cs[1]),
            _ => {}
        }
    }
    out.manuscript_cmd = page.commands().into_iter().map(|(_, c)| c).find(|c| c.starts_with("Download") && c.contains("_MS_")).unwrap_or_default();
    out
}

/// A conference's code in the journal menu and on its rows: "conf:<ConfID>"
/// (the number of its "Enter" command, LoginAs_Reviewer_<ConfID>).
pub fn conf_code(c: &Conference) -> String {
    format!("conf:{}", c.command.rsplit('_').next().unwrap_or_default())
}

/// A conference as an entry of the journal menu.
fn conf_journal(c: &Conference) -> Journal {
    Journal { code: conf_code(c), name: c.name.clone(), description: format!("conference, {}", c.about), url: String::new() }
}

static CONF_ENTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^LoginAs_Reviewer_\d+$").unwrap());

/// The conferences where you review, from the site's Access page: each
/// "Enter" (LoginAs_Reviewer_<ConfID>) under the conference's name.
pub fn parse_conferences(page: &Page) -> Vec<Conference> {
    let doc = page.doc();
    let mut out = Vec::new();
    let mut name = String::new();
    for tr in doc.select(&sel("tr")) {
        let cs = cells(&tr);
        if cs.len() < 3 {
            continue;
        }
        let first = element_text(&cs[0]);
        if !first.is_empty() {
            name = first;
        }
        let Some(command) = commands_in(&cs[1]).into_iter().find(|c| CONF_ENTER.is_match(c)) else { continue };
        if !out.iter().any(|c: &Conference| c.command == command) {
            out.push(Conference { name: name.clone(), command, about: element_text(&cs[2]) });
        }
    }
    out
}

/// A conference's Reviewer's workspace (revspace.pl): Submission number,
/// Type of submission, Requester, Authors or proposers, Title, Review ID,
/// Status of the review.
pub fn parse_conference_assignments(page: &Page, code: &str, venue: &str) -> Vec<Assignment> {
    let doc = page.doc();
    let Some(t) = find_table(&doc, &["Submission number", "Requester", "Title", "Review ID", "Status of the review"]) else { return Vec::new() };
    let today = chrono::Local::now().date_naive();
    let (num, kind, req, auth, title, rid, st) =
        (t.col("Submission number"), t.col("Type of submission"), t.col("Requester"), t.col("Authors"), t.col("Title"), t.col("Review ID"), t.col("Status of the review"));
    let mut out = Vec::new();
    for row in &t.rows {
        let cs = cells(row);
        let text = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(|c| element_text(c)).unwrap_or_default();
        let review_id = text(rid);
        if review_id.is_empty() || !review_id.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let status_raw = text(st);
        let mut s = parse_status(&status_raw);
        // Not answered yet, a request only says when the review is due.
        if s.state == "Due" {
            s.state = "Requested".to_string();
            s.date = None;
        }
        let open = state_is_open(&s.state);
        // Submitted, its "Review" link shows the reviews overview.
        let can_inspect = s.state == "Submitted" && commands_in(row).contains(&format!("ReviewPaper{review_id}"));
        out.push(Assignment {
            journal: code.to_string(),
            venue: venue.to_string(),
            site: String::new(),
            review_id,
            reviewer_no: String::new(),
            requested_by: text(req),
            requester_role: String::new(),
            requester_email: String::new(),
            authors: text(auth),
            title: text(title),
            submission_id: text(num),
            number: text(num),
            version: String::new(),
            kind: text(kind),
            overdue: open && s.due.is_some_and(|d| d < today),
            status_raw,
            state: s.state,
            state_date: s.date,
            due: s.due,
            reminders: s.reminders,
            recommendation: String::new(),
            can_inspect,
            // The submission's file list ("Download").
            details_cmd: commands_in(row).into_iter().find(|c| c.starts_with("Download")).unwrap_or_default(),
            other_actions: commands_in(row),
        });
    }
    out
}

/// The tag colours of the site's tag box: (name, CSS colour).
pub const TAG_COLOURS: [(&str, &str); 10] = [
    ("Red", "red"), ("White", "white"), ("Blue", "blue"), ("Orange", "orange"), ("Maroon", "maroon"),
    ("Aquamarine", "aqua"), ("Black", "black"), ("Yellow", "yellow"), ("Gray", "darkslategray"), ("Lime", "lime"),
];

fn style_of(style: &str, prop: &str) -> String {
    style.split(';').find_map(|d| d.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case(prop)).map(|(_, v)| v.trim().to_string())).unwrap_or_default()
}

/// A row's tags: the boxes `tgnr<id>` in its cell `tgcl<submission>`.
fn tags_in(row: &ElementRef) -> Vec<Tag> {
    let mut out = Vec::new();
    for cell in row.select(&sel("td[id^='tgcl']")) {
        for d in cell.select(&sel("div[id^='tgnr']")) {
            let id = d.value().attr("id").unwrap_or("").trim_start_matches("tgnr").to_string();
            let style = d.value().attr("style").unwrap_or("");
            let background = style_of(style, "background-color");
            let name = TAG_COLOURS.iter().find(|(_, c)| c.eq_ignore_ascii_case(&background)).map(|(n, _)| n.to_string()).unwrap_or_default();
            out.push(Tag { id, name, color: style_of(style, "color"), background, label: element_text(&d) });
        }
    }
    out
}

/// The box the site shows for a tag (tags_aja.pl ShowTag): its lines.
pub fn parse_tag_box(page: &Page, id: &str) -> TagDetails {
    let doc = page.doc();
    let mut out = TagDetails { id: id.to_string(), ..Default::default() };
    for tr in doc.select(&sel("tr")) {
        let cs: Vec<ElementRef> = tr.children().filter_map(ElementRef::wrap).filter(|c| c.value().name() == "td").collect();
        if cs.len() != 2 {
            continue;
        }
        let (k, v) = (element_text(&cs[0]), cell_text(&cs[1]).trim().to_string());
        if k.is_empty() || k == "Close" {
            continue;
        }
        match k.as_str() {
            "Label" => out.label = v.clone(),
            "Memo" => out.memo = v.clone(),
            "Scope" => out.scope = v.clone(),
            _ => {}
        }
        out.lines.push([k, v]);
    }
    out.private = out.scope.to_lowercase().contains("eyes only");
    out
}

/// Text for the site's tags: each character as two hex digits (the page's
/// encodeToHex), so only characters up to U+00FF.
fn tag_hex(what: &str, s: &str, max: usize) -> Result<String> {
    if s.chars().count() > max {
        bail!("the {what} is at most {max} characters on PaperPlaza");
    }
    let mut out = String::new();
    for c in s.chars() {
        let n = c as u32;
        if n > 0xFF || (n < 0x20 && c != '\n') {
            bail!("the {what} cannot contain “{c}” on PaperPlaza (letters with accents are fine, symbols and emoji are not)");
        }
        out.push_str(&format!("{n:02x}"));
    }
    Ok(out)
}

/// Where a workspace page reads and saves its tags: (tags_aja.pl, token, PIN, user).
pub fn tag_context_in(page: &Page) -> Option<(String, String, String, String)> {
    TAG_CTX.captures(&page.html).map(|c| (c[1].to_string(), c[2].to_string(), c[3].to_string(), c[4].to_string()))
}

static TAG_CTX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"updateTheTag\('([^']+tags_aja\.pl)','(\w+)','(\d+)',(\d+),'(\d+)'").unwrap());

static DECISION_CMD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Decision\d+$").unwrap());

pub fn parse_workspace(page: &Page) -> Vec<Paper> {
    let doc = page.doc();
    let Some(t) = find_table(&doc, &["Number.Version", "Status", "Title"]) else { return Vec::new() };
    let (num, kind, status) = (t.col("Number"), t.col("Type of submission"), t.col("Status"));
    let (rec, dec, due) = (t.col("Date first received"), t.col("Date of latest decision"), t.col("Next decision due"));
    let (sup, hand, auth, title) = (t.col("Supervised"), t.col("Handled"), t.col("Authors"), t.col("Title"));
    let mut out = Vec::new();
    for row in &t.rows {
        // A paper awaiting your decision has "Decision" instead of "Reviews":
        // its decision page leads to the reviews (see goto_reviews).
        let cmds = commands_in(row);
        let Some(reviews_cmd) = cmds.iter().find(|c| c.starts_with("Reviews")).or_else(|| cmds.iter().find(|c| DECISION_CMD.is_match(c))).cloned() else {
            continue;
        };
        let cs = cells(row);
        let text = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(element_text).unwrap_or_default();
        let number_cell = text(num);
        let number = number_cell.split_whitespace().next().unwrap_or("").to_string();
        let id = ID_IN
            .captures(&number_cell)
            .map(|c| c[1].to_string())
            .unwrap_or_else(|| number.rsplit_once('.').map(|(a, _)| a.to_string()).unwrap_or(number.clone()));
        // The `value` attribute holds the clean value (no superscript markers).
        let value = |i: Option<usize>| {
            i.and_then(|i| cs.get(i)).and_then(|c| c.value().attr("value").map(|v| v.trim().to_string())).unwrap_or_else(|| text(i))
        };
        out.push(Paper {
            id,
            number,
            reviews_cmd,
            kind: text(kind),
            status: value(status),
            received: text(rec),
            latest_decision: text(dec),
            next_due: text(due),
            editor: text(sup),
            handled_by: text(hand),
            authors: value(auth),
            title: text(title),
            download_cmd: commands_in(row).into_iter().find(|c| c.starts_with("Download")).unwrap_or_default(),
            tags: tags_in(row),
        });
    }
    out
}

pub fn parse_reviews(page: &Page, paper_id: &str, paper_title: &str, reviews_cmd: &str) -> Vec<Review> {
    let doc = page.doc();
    let Some(t) = find_table(&doc, &["Review ID", "Review status"]) else { return Vec::new() };
    let reviewer_col = t.headers.iter().position(|h| h.eq_ignore_ascii_case("Reviewer")).or(t.col("Reviewer ("));
    let (ver, no, rid, st, rec) =
        (t.col("version"), t.col("Reviewer number"), t.col("Review ID"), t.col("Review status"), t.col("recommendation"));
    let today = chrono::Local::now().date_naive();
    let mut out = Vec::new();
    // A row "Reviews for IEEE-TAC 26-1234 Previous Submission 25-5678 (Submission ID 25-5678)"
    // starts the reviews of the earlier submission; their versions count within it.
    let mut from_submission = String::new();
    for row in &t.rows {
        let heading = element_text(row);
        if let Some(c) = PREVIOUS_SUBMISSION.captures(&heading) {
            from_submission = c[1].to_string();
            continue;
        }
        // The paper's own reviews under their own heading: no longer an earlier submission's.
        if heading.starts_with("Reviews for ") && cells(row).len() < 3 {
            from_submission.clear();
            continue;
        }
        let Some(details_cmd) = commands_in(row).into_iter().find(|c| c.starts_with("Details")) else { continue };
        let cs = cells(row);
        let text = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(element_text).unwrap_or_default();
        let (reviewer, pin) = split_name_pin(&text(reviewer_col));
        let (first_name, last_name) = split_first_last(&reviewer);
        let status_raw = text(st);
        let s = parse_status(&status_raw);
        let mut r = Review {
            paper_id: paper_id.to_string(),
            paper_title: paper_title.to_string(),
            reviews_cmd: reviews_cmd.to_string(),
            version: text(ver),
            reviewer_no: text(no),
            reviewer,
            first_name,
            last_name,
            pin,
            review_id: text(rid),
            details_cmd,
            status_raw,
            state: s.state,
            state_date: s.date,
            due: s.due,
            reminders: s.reminders,
            thanked: s.thanked,
            overdue: false,
            recommendation: text(rec),
            from_submission: from_submission.clone(),
            sent: Vec::new(),
        };
        r.overdue = r.is_open() && r.due.is_some_and(|d| d < today);
        out.push(r);
    }
    out
}

/// Rows of the Reviewer's workspace table (reviewerspace.pl).
pub fn parse_assignments(page: &Page, journal: &str) -> Vec<Assignment> {
    let doc = page.doc();
    let Some(t) = find_table(&doc, &["Review ID", "Review requested by", "Review status"]) else { return Vec::new() };
    let (rid, no, req, auth, title) =
        (t.col("Review ID"), t.col("Reviewer number"), t.col("Review requested by"), t.col("Authors"), t.col("Title"));
    let (sid, num, ver, st) = (t.col("Submission ID"), t.col("Submission number"), t.col("Version"), t.col("Review status"));
    let (kind, rec) = (t.col("Under review for publication"), t.col("recommendation"));
    let today = chrono::Local::now().date_naive();
    let mut out = Vec::new();
    for row in &t.rows {
        let cs = cells(row);
        let text = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(element_text).unwrap_or_default();
        let review_id = text(rid);
        if review_id.is_empty() || !review_id.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let (mut requested_by, mut requester_email) = (String::new(), String::new());
        let full = text(req);
        if let Some(cell) = req.and_then(|i| cs.get(i)) {
            if let Some(a) = cell.select(&sel("a[href^='mailto:']")).next() {
                requested_by = element_text(&a);
                let href = a.value().attr("href").unwrap_or("");
                requester_email = href.trim_start_matches("mailto:").split('?').next().unwrap_or("").to_string();
            }
        }
        if requested_by.is_empty() {
            requested_by = full.split(" (").next().unwrap_or("").to_string();
        }
        let requester_role = full.rsplit_once('(').map(|(_, r)| r.trim_end_matches(')').trim().to_string()).unwrap_or_default();
        let status_raw = text(st);
        let s = parse_status(&status_raw);
        let open = state_is_open(&s.state);
        out.push(Assignment {
            journal: journal.to_string(),
            venue: String::new(),
            site: String::new(),
            review_id,
            reviewer_no: text(no),
            requested_by,
            requester_role,
            requester_email,
            authors: text(auth),
            title: text(title),
            submission_id: text(sid),
            number: text(num),
            version: text(ver),
            kind: text(kind),
            overdue: open && s.due.is_some_and(|d| d < today),
            status_raw,
            state: s.state,
            state_date: s.date,
            due: s.due,
            reminders: s.reminders,
            recommendation: text(rec),
            can_inspect: commands_in(row).iter().any(|c| c.starts_with("Inspect")),
            details_cmd: commands_in(row).into_iter().find(|c| c.starts_with("SubmissionDetails")).unwrap_or_default(),
            other_actions: commands_in(row)
                .into_iter()
                .filter(|c| !c.starts_with("SubmissionDetails") && !c.starts_with("Inspect"))
                .collect(),
        });
    }
    out
}

/// Title, keywords and authors from the header of requestreview.pl.
pub fn parse_paper_info(page: &Page) -> PaperInfo {
    paper_info_in(&page.doc())
}

fn paper_info_in(doc: &scraper::Html) -> PaperInfo {
    static AUTHOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*([^;\[]+?)\*?\s*\[(.*?)\s*\((\d+)\)\]").unwrap());
    let mut info = PaperInfo::default();
    for tr in doc.select(&sel("tr")) {
        let cs = cells(&tr);
        if cs.len() < 2 {
            continue;
        }
        match element_text(&cs[0]).as_str() {
            "Title" if info.title.is_empty() => info.title = element_text(&cs[1]),
            "Authors" if info.authors.is_empty() => {
                let t = element_text(&cs[1]);
                info.authors = AUTHOR
                    .captures_iter(&t)
                    .map(|c| Author { name: c[1].trim().to_string(), affiliation: c[2].trim().to_string(), pin: c[3].to_string() })
                    .collect();
            }
            _ => {}
        }
    }
    for td in doc.select(&sel("td")) {
        if !element_text(&td).starts_with("Submission keywords:") {
            continue;
        }
        if let Some(b) = td.select(&sel("b")).next() {
            info.keywords = element_text(&b).split(';').map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
            break;
        }
    }
    info
}

/// The "Select Names from your Reviewers List" table of requestreview.pl.
pub fn parse_candidates(page: &Page) -> Vec<Candidate> {
    candidates_in(&page.doc())
}

/// "Current and Past Reviewers" on Request a Review. A reviewer who can be
/// asked again has an `Include<PIN>` box there, like the Reviewers list below.
pub fn past_reviewers_in(doc: &scraper::Html) -> Vec<PastReviewer> {
    let Some(t) = find_table(doc, &["Reviewer number", "Review ID", "Review status"]) else { return Vec::new() };
    let reviewer_col = t.headers.iter().position(|h| h.eq_ignore_ascii_case("Reviewer"));
    let (ver, rid, st, rec) = (t.col("version"), t.col("Review ID"), t.col("Review status"), t.col("recommendation"));
    let mut out = Vec::new();
    let mut from_submission = String::new();
    for row in &t.rows {
        let heading = element_text(row);
        if let Some(c) = PREVIOUS_SUBMISSION.captures(&heading) {
            from_submission = c[1].to_string();
            continue;
        }
        // The paper's own reviews under their own heading: no longer an earlier submission's.
        if heading.starts_with("Reviews for ") && cells(row).len() < 3 {
            from_submission.clear();
            continue;
        }
        let cs = cells(row);
        let text = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(element_text).unwrap_or_default();
        let (name, pin) = split_name_pin(&text(reviewer_col));
        let review_id = text(rid);
        if pin.is_empty() || review_id.is_empty() {
            continue;
        }
        let include = format!("Include{pin}");
        let available = row.select(&sel("input[type=checkbox]")).any(|i| i.value().attr("name") == Some(include.as_str()) && i.value().attr("disabled").is_none());
        let status_raw = text(st);
        out.push(PastReviewer {
            pin,
            name,
            from_submission: from_submission.clone(),
            version: text(ver),
            review_id,
            state: parse_status(&status_raw).state,
            status_raw,
            recommendation: text(rec),
            available,
        });
    }
    out
}

fn candidates_in(doc: &scraper::Html) -> Vec<Candidate> {
    let Some(t) = find_table(doc, &["Name", "Affiliation", "E-mail address", "Keywords"]) else { return Vec::new() };
    // The name cell reads "Doe, Jane (Prof., 12345)", or "Doe, Jane (12345)" without a title.
    static TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(([^(),]+),\s*\d+\)\s*$").unwrap());
    let (name_c, aff, mail, kw) = (t.col("Name"), t.col("Affiliation"), t.col("E-mail address"), t.col("Keywords"));
    let mut out = Vec::new();
    for row in &t.rows {
        let Some(cb) = row.select(&sel("input[type=checkbox]")).find(|i| i.value().attr("name").is_some_and(|n| n.starts_with("Include")))
        else {
            continue;
        };
        let pin = cb.value().attr("name").unwrap_or("").trim_start_matches("Include").to_string();
        let (name, _) = split_name_pin(cb.value().attr("value").unwrap_or(""));
        let cs = cells(row);
        let text = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(element_text).unwrap_or_default();
        let matches = kw
            .and_then(|i| cs.get(i))
            .map(|c| c.select(&sel(".hl")).map(|e| element_text(&e)).collect())
            .unwrap_or_default();
        let gray = row.value().attr("style").is_some_and(|s| s.replace(' ', "").contains("#888888"));
        let title = TITLE.captures(&text(name_c)).map(|c| c[1].trim().to_string()).unwrap_or_default();
        out.push(Candidate {
            pin,
            name,
            title,
            affiliation: text(aff),
            email: text(mail),
            keywords: text(kw),
            matches,
            available: cb.value().attr("disabled").is_none() && !gray,
            in_list: true,
            score: 0,
            reasons: Vec::new(),
            conflict: None,
        });
    }
    out
}

/// Abstract and keywords rows of the Details ("Database Entry") page.
pub fn parse_abstract(page: &Page) -> (String, Vec<String>) {
    let doc = page.doc();
    let (mut abs, mut kws) = (String::new(), Vec::new());
    for tr in doc.select(&sel("tr")) {
        let cs = cells(&tr);
        if cs.len() < 2 {
            continue;
        }
        let last = cs.last().unwrap();
        match element_text(&cs[0]).as_str() {
            "Abstract" if abs.is_empty() => abs = last.text().collect::<String>().trim().to_string(),
            "Keywords" if kws.is_empty() => kws = element_text(last).split(';').map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect(),
            _ => {}
        }
    }
    (abs, kws)
}

/// Results of the PIN database search (pins.pl). A greyed-out "Add to
/// reviewers" box means the person is already on your list; inactive PINs
/// have no box.
pub fn parse_pin_results(page: &Page) -> Vec<Candidate> {
    let doc = page.doc();
    // "E-mail address" tells the results header apart from the "Search in" menu (which says "Email address").
    let Some(t) = find_table(&doc, &["PIN", "Surname", "Given name", "Affiliation", "E-mail address"]) else { return Vec::new() };
    let (pin_c, sur, given, title, aff, mail, kw) =
        (t.col("PIN"), t.col("Surname"), t.col("Given name"), t.col("Title"), t.col("Affiliation"), t.col("E-mail address"), t.col("Keywords"));
    let mut out = Vec::new();
    for row in &t.rows {
        let cs = cells(row);
        let text = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(element_text).unwrap_or_default();
        let pin_text = text(pin_c);
        let pin: String = pin_text.chars().take_while(char::is_ascii_digit).collect();
        if pin.is_empty() {
            continue;
        }
        let cb = row.select(&sel("input[type=checkbox]")).find(|i| i.value().attr("name") == Some(format!("AddToReviewers{pin}").as_str()));
        let (surname, given_name) = (text(sur), text(given));
        out.push(Candidate {
            name: if given_name.is_empty() { surname } else { format!("{surname}, {given_name}") },
            title: text(title),
            affiliation: text(aff),
            email: text(mail),
            keywords: text(kw),
            matches: Vec::new(),
            available: cb.is_some() && !pin_text.contains("Inactive"),
            in_list: cb.is_some_and(|c| c.value().attr("disabled").is_some()),
            score: 0,
            reasons: Vec::new(),
            conflict: None,
            pin,
        });
    }
    out
}

/// The URL of "Add PINs to Your Reviewers List" linked from a page.
fn add_pins_link(page: &Page) -> Option<String> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"((?:https?://[^'"\s]+/)?pins\.pl\?[^'"\s]*AddReviewers=ON[^'"\s]*)"#).unwrap());
    let doc = page.doc();
    for el in doc.select(&sel("[href], [onclick]")) {
        for attr in ["href", "onclick"] {
            if let Some(m) = el.value().attr(attr).and_then(|v| LINK.captures(v)) {
                let u = m[1].to_string();
                if u.starts_with("http") {
                    return Some(https(&u));
                }
                let base = page.url.rsplit_once('/').map(|(b, _)| b)?;
                return Some(format!("{base}/{u}"));
            }
        }
    }
    None
}

/// The Request a Review form with these reviewers ticked and listed in the
/// Request List, as `next()` would submit it.
pub fn prepare_request_form(page: &Page, pins: &[String]) -> Result<crate::page::Form> {
    let mut form = page.form().context("the Request a Review page has no form")?.clone();
    if !form.action.ends_with("/requestreview.pl") || form.get("RequestList").is_none() {
        bail!("this is not a complete Request a Review page");
    }
    let mut list = String::new();
    for pin in pins {
        let name = format!("Include{pin}");
        let c = form.get(&name).with_context(|| format!("PIN {pin} is not on your Reviewers list"))?;
        if c.disabled {
            bail!("PIN {pin} cannot be requested (already approached, an author, or inactive)");
        }
        list.push_str(&c.value);
        list.push('\r');
        form.set_checked(&name, true);
    }
    form.set("RequestList", &list);
    Ok(form)
}

/// The page after "Next" on Request a Review, filled in for "Send": only
/// the reviewers asked for, the deadline and attachment as chosen, and the
/// site's cover message.
pub fn prepare_send_form(page: &Page, paper_id: &str, pins: &[String], opts: &InviteOptions) -> Result<crate::page::Form> {
    let mut form = page.form().context("the page after Next has no form")?.clone();
    let for_paper = page.hidden("Submission_ID").is_some_and(|s| same_id(&s, paper_id));
    if !form.action.ends_with("/requestreview.pl") || page.hidden("Next").as_deref() != Some("ON") || !for_paper || form.get("Cover_message").is_none() {
        bail!("“Next” opened '{}', not the page that sends the review requests of {paper_id}; nothing was sent", page.title);
    }
    let listed: Vec<String> = page.hidden("ReviewerPINs").unwrap_or_default().split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).map(String::from).collect();
    let mut want: Vec<&String> = pins.iter().collect();
    want.sort();
    let mut got: Vec<&String> = listed.iter().collect();
    got.sort();
    if want != got {
        bail!("the site listed PINs {} instead of {}; nothing was sent", listed.join(", "), pins.join(", "));
    }
    for pin in pins {
        if !form.get(&format!("Include{pin}")).is_some_and(|c| c.checked) {
            bail!("PIN {pin} is not ticked on the page after Next; nothing was sent");
        }
    }
    if let Some(d) = opts.deadline {
        use chrono::Datelike;
        let ok = form.select("MonthDue", &d.month().to_string()) && form.select("DayDue", &d.day().to_string()) && form.select("YearDue", &d.year().to_string());
        if !ok {
            bail!("the deadline {d} cannot be chosen on this page; nothing was sent");
        }
    }
    if !form.set_checked("AttachSubmission", opts.attach) && opts.attach {
        bail!("the page has no “Attach the files” box; nothing was sent");
    }
    if form.value("Cover_message").is_none_or(|m| m.trim().is_empty()) {
        bail!("the page has no cover message; nothing was sent");
    }
    Ok(form)
}

/// Confirmation requests and messages to reviewers on a paper's Log page, by
/// review, oldest first. The timestamp cell's `value` (yyyymmddhhmmss) is
/// read: the site leaves the shown text empty when a row repeats the time.
pub fn parse_log(page: &Page) -> std::collections::HashMap<String, Vec<Sent>> {
    let doc = page.doc();
    let rows: Vec<ElementRef> = doc.select(&sel("tr")).collect();
    let mut out: std::collections::HashMap<String, Vec<Sent>> = std::collections::HashMap::new();
    let Some(head) = rows.iter().map(tds).find(|cs| cs.iter().any(|c| element_text(c).trim() == "Timestamp")) else { return out };
    let names: Vec<String> = head.iter().map(|c| element_text(c).trim().to_string()).collect();
    let (Some(time), Some(action)) = (names.iter().position(|x| x == "Timestamp"), names.iter().position(|x| x == "Action")) else { return out };
    for tr in &rows {
        let cs = tds(tr);
        let (Some(t), Some(a)) = (cs.get(time), cs.get(action)) else { continue };
        let date = t
            .value()
            .attr("value")
            .and_then(|v| NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok())
            .or_else(|| DATE_IN.find(&element_text(t)).and_then(|m| parse_date(m.as_str())));
        let Some(date) = date else { continue };
        let text = cell_text(a);
        let (id, kind, subject) = if let Some(c) = LOG_CONFIRM.captures(&text) {
            (c[1].to_string(), "confirm", String::new())
        } else if let Some(c) = LOG_MESSAGE.captures(&text) {
            (c[2].to_string(), "message", c[1].to_string())
        } else {
            continue;
        };
        out.entry(id).or_default().push(Sent { date, kind, subject });
    }
    for v in out.values_mut() {
        v.sort_by_key(|s| s.date);
    }
    out
}

/// The dated events of a paper's Log page, oldest first. An answer
/// ("accepted"/"declined", which names only the reviewer's PIN) is given the
/// review ID of the latest request to that PIN before it.
pub fn parse_log_events(page: &Page) -> Vec<LogEvent> {
    let doc = page.doc();
    let rows: Vec<ElementRef> = doc.select(&sel("tr")).collect();
    let Some(head) = rows.iter().map(tds).find(|cs| cs.iter().any(|c| element_text(c).trim() == "Timestamp")) else { return Vec::new() };
    let names: Vec<String> = head.iter().map(|c| element_text(c).trim().to_string()).collect();
    let (Some(time), Some(action)) = (names.iter().position(|x| x == "Timestamp"), names.iter().position(|x| x == "Action")) else { return Vec::new() };
    let (field, new) = (names.iter().position(|x| x == "Field name"), names.iter().position(|x| x == "New value"));
    let mut raw: Vec<(String, LogEvent)> = Vec::new();
    for tr in &rows {
        let cs = tds(tr);
        let (Some(t), Some(a)) = (cs.get(time), cs.get(action)) else { continue };
        let stamp = t.value().attr("value").unwrap_or("").to_string();
        let date = stamp.get(..8).and_then(|v| NaiveDate::parse_from_str(v, "%Y%m%d").ok()).or_else(|| DATE_IN.find(&element_text(t)).and_then(|m| parse_date(m.as_str())));
        let Some(date) = date else { continue };
        let text = cell_text(a);
        let text = text.trim();
        let ev = |kind: &str, review_id: &str, pin: &str| LogEvent { date, kind: kind.to_string(), review_id: review_id.to_string(), pin: pin.to_string(), text: String::new() };
        // A field the action changed: the paper's status (a decision, if the
        // action is one) and its current version.
        let cell = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(|c| cell_text(c).trim().to_string()).unwrap_or_default();
        let (name, value) = (cell(field), cell(new));
        let changed = match name.as_str() {
            "Status" if !value.is_empty() => {
                let decision = text.starts_with("Publication decision") || text.starts_with("Ad hoc or interim decision");
                Some(LogEvent { text: value.clone(), ..ev(if decision { "decision" } else { "status" }, "", "") })
            }
            // The final manuscript also counts as a version: not a new round of review.
            "Current version" if !value.is_empty() => Some(LogEvent { text: value.clone(), ..ev(if text.starts_with("Final MS") { "final" } else { "version" }, "", "") }),
            _ => None,
        };
        if let Some(c) = changed {
            raw.push((stamp.clone(), c));
        }
        let e = if text.starts_with("New submission") {
            ev("submitted", "", "")
        } else if LOG_ASSIGNED.is_match(text) {
            ev("assigned", "", "")
        } else if let Some(c) = LOG_REQUEST.captures(text) {
            ev("requested", &c[1], &c[2])
        } else if let Some(c) = LOG_ANSWER.captures(text) {
            ev(&c[2], "", &c[1])
        } else if let Some(c) = LOG_CONFIRM.captures(text) {
            ev("confirm", &c[1], "")
        } else if let Some(c) = LOG_REMINDER.captures(text) {
            ev("reminder", &c[1], "")
        } else if let Some(c) = LOG_RECEIVED.captures(text) {
            ev("received", &c[1], &c[2])
        } else if let Some(c) = LOG_MESSAGE.captures(text) {
            ev("message", &c[2], "")
        } else if let Some(c) = LOG_CANCELED.captures(text) {
            ev("canceled", &c[1], "")
        } else {
            continue;
        };
        raw.push((stamp, e));
    }
    // Newest first on the page: oldest first here (same time: page order reversed).
    raw.reverse();
    raw.sort_by(|a, b| (a.0.as_str(), a.1.date).cmp(&(b.0.as_str(), b.1.date)));
    let mut out: Vec<LogEvent> = Vec::new();
    let mut asked: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for (_, mut e) in raw {
        if e.kind == "requested" {
            asked.insert(e.pin.clone(), e.review_id.clone());
        } else if (e.kind == "accepted" || e.kind == "declined") && e.review_id.is_empty() {
            e.review_id = asked.get(&e.pin).cloned().unwrap_or_default();
        }
        // One action may fill several rows (one per field changed).
        if !out.contains(&e) {
            out.push(e);
        }
    }
    out
}

static SUBMISSION_NO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d{2}-\d{3,6}\b").unwrap());

/// "Previous submission ID" on a submission's details page.
pub fn previous_submission_id(page: &Page) -> Option<String> {
    let doc = page.doc();
    doc.select(&sel("tr")).find_map(|tr| {
        let cs = tds(&tr);
        (cs.len() == 2 && element_text(&cs[0]).trim() == "Previous submission ID")
            .then(|| SUBMISSION_NO.find(&element_text(&cs[1])).map(|m| m.as_str().to_string()))
            .flatten()
    })
}

fn is_archive_of(p: &Page, id: &str) -> bool {
    p.form().is_some_and(|f| f.action.ends_with("/archive.pl")) && p.hidden("Submission_ID").is_some_and(|s| same_id(&s, id))
}

fn is_files_of(p: &Page, id: &str) -> bool {
    p.form().is_some_and(|f| f.action.ends_with("/files.pl")) && p.hidden("Submission_ID").is_some_and(|s| same_id(&s, id))
}

static FILE_DOWNLOAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Download\w+$").unwrap());

/// The table of a Files page: Version, Timestamp, Type, Extension, Size,
/// with a Download link in each row.
pub fn parse_files(page: &Page) -> Vec<PaperFile> {
    let doc = page.doc();
    let Some(t) = find_table(&doc, &["Version", "Timestamp", "Type", "Extension", "Size"]) else { return Vec::new() };
    let (Some(ver), Some(time), Some(kind), Some(ext), Some(size)) = (t.col("Version"), t.col("Timestamp"), t.col("Type"), t.col("Extension"), t.col("Size")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for tr in &t.rows {
        let cs = cells(tr);
        let Some(command) = commands_in(tr).into_iter().find(|c| FILE_DOWNLOAD.is_match(c)) else { continue };
        let at = |i: usize| cs.get(i).map(|c| cell_text(c).split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default();
        out.push(PaperFile { version: at(ver), when: at(time), kind: at(kind), extension: at(ext), size: at(size), command });
    }
    out
}

static ARCHIVE_OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Open(\d+)$").unwrap());

/// The items listed on an Archive page, newest first as shown.
pub fn parse_archive_list(page: &Page) -> Vec<ArchiveItem> {
    let doc = page.doc();
    let Some(t) = find_table(&doc, &["Archive ID", "Timestamp", "Version", "Description", "User"]) else { return Vec::new() };
    let (Some(id), Some(time), Some(ver), Some(desc), Some(user)) =
        (t.col("Archive ID"), t.col("Timestamp"), t.col("Version"), t.col("Description"), t.col("User"))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for tr in &t.rows {
        let cs = cells(tr);
        let Some(d) = cs.get(desc) else { continue };
        // The item's own link (Open<ID>), which must match its ID.
        let opens: Vec<String> = commands_in(d).into_iter().filter_map(|c| ARCHIVE_OPEN.captures(&c).map(|m| m[1].to_string())).collect();
        let n = cs.get(id).map(|c| cell_text(c)).unwrap_or_default();
        if n.is_empty() || !opens.contains(&n) {
            continue;
        }
        let when = cs.get(time).map(|c| cell_text(c)).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
        let stamp = chrono::NaiveDateTime::parse_from_str(&when, "%B %d, %Y %H:%M").map(|t| t.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
        let description = cell_text(d);
        out.push(ArchiveItem {
            id: n,
            stamp,
            when,
            version: cs.get(ver).map(|c| cell_text(c)).unwrap_or_default(),
            kind: archive_kind(&description),
            description,
            user: cs.get(user).map(|c| cell_text(c)).unwrap_or_default(),
            ..Default::default()
        });
    }
    out
}

fn archive_kind(description: &str) -> &'static str {
    if description.starts_with("Publication decision draft") {
        "draft"
    } else if description.starts_with("Publication decision") {
        "decision"
    } else if description.starts_with("Email with subject") {
        "email"
    } else if description.starts_with("Message with subject") {
        "message"
    } else {
        "other"
    }
}

/// The fields of the item shown in the page's details window ("Details of
/// Archive Item <ID>"), without those already in the list.
pub fn parse_archive_item(page: &Page, id: &str) -> Option<Vec<(String, String)>> {
    let doc = page.doc();
    let win = doc.select(&sel("div#details")).find(|d| element_text(d).contains(&format!("Details of Archive Item {id}")))?;
    const LISTED: [&str; 7] = ["Description", "Time stamp", "Last updated", "User", "Submission ID", "Submission number", "Version"];
    let mut out = Vec::new();
    for tr in win.select(&sel("tr")) {
        let cs = tds(&tr);
        if cs.len() != 2 || cs[0].select(&sel("table")).next().is_some() || cs[1].select(&sel("table")).next().is_some() {
            continue;
        }
        let label = element_text(&cs[0]).trim().to_string();
        if label.is_empty() || LISTED.contains(&label.as_str()) {
            continue;
        }
        out.push((label, cell_text(&cs[1])));
    }
    Some(out)
}

/// What saving a draft decision gave.
#[derive(Debug)]
pub enum DecisionSave {
    /// What was done, and the decision page read again.
    Saved(String, DecisionPage),
    /// PaperPlaza's question before a new draft (its version check).
    Confirm(String),
}

/// The site's version check for the link calling `cmd`, if it has one:
/// `confirmversion('N')` posts to decision_aja.pl (see the page's
/// confirmTheVersion) and goes on only on "None found".
fn version_check(page: &Page, cmd: &str) -> Option<(String, String)> {
    static CALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"confirmTheVersion\('([^']+)','([^']*)','([^']*)','[^']*','([^']*)',version\)").unwrap());
    static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"confirmversion\('([^']*)'\)").unwrap());
    let doc = page.doc();
    let onclick = doc
        .select(&sel("[onclick]"))
        .filter_map(|e| e.value().attr("onclick"))
        .find(|js| js.contains(&format!("command('{cmd}')")))?
        .to_string();
    let version = VERSION.captures(&onclick)?[1].to_string();
    let c = CALL.captures(&page.html)?;
    let body = format!("Token={}&ThePIN={}&Submission_ID={}&checkVersion={version}", &c[2], &c[3], &c[4]);
    Some((https(&c[1]), body))
}

#[cfg(test)]
pub fn version_check_pub(page: &Page, cmd: &str) -> Option<(String, String)> {
    version_check(page, cmd)
}

/// A paper's Publication Decision page.
pub fn parse_decision(page: &Page) -> DecisionPage {
    static STATUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"Publication Decision\s+\W?\s*(Draft (\d+)\. Saved by .*?Time|No draft decision found)").unwrap());
    static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(SaveAsDraft|SaveAndSendAs)(\d+)$").unwrap());
    static HANDLER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"name="MailTo(\d+)"[^>]*>\s*([^<]*?),?\s*<"#).unwrap());
    static DRAFT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Draft (\d+)$").unwrap());
    let mut d = DecisionPage::default();
    let text = page.text().split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(c) = STATUS.captures(&text) {
        d.status = c[1].to_string();
        d.current = c.get(2).and_then(|n| n.as_str().parse().ok()).unwrap_or(0);
    }
    static STARRED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([^\[\];*]+?)\*\s*\[").unwrap());
    if let Some(c) = text.find("Authors").and_then(|i| STARRED.captures(&text[i + 7..])) {
        d.corresponding = c[1].trim().to_string();
    }
    let Some(form) = page.form() else { return d };
    d.has_report = form.get("DecisionReport").is_some();
    d.report_required = form.get("ReportMandatory").is_some();
    d.report = form.value("DecisionReport").unwrap_or_default().to_string();
    let options = |name: &str| form.get(name).map(|c| c.options.iter().map(|o| o.value.clone()).filter(|v| !v.trim().is_empty()).collect::<Vec<_>>()).unwrap_or_default();
    d.decisions = options("Publication_decision");
    d.decision = form.get("Publication_decision").and_then(|c| c.options.iter().find(|o| o.selected)).map(|o| o.value.clone()).unwrap_or_default();
    d.letters = options("FormLetter");
    d.cover = form.value("Cover_message").unwrap_or_default().to_string();
    d.note = form.value("Note").unwrap_or_default().to_string();
    for i in 1..5 {
        let (Some(name), Some(c)) = (form.value(&format!("FollowupName{i}")), form.get(&format!("FollowupValue{i}"))) else { continue };
        if c.kind == crate::page::Kind::Checkbox {
            d.questions.push(DecisionQuestion { index: i, text: name.to_string(), checked: c.checked });
        }
    }
    for c in HANDLER.captures_iter(&page.html) {
        let pin = c[1].to_string();
        let checked = form.get(&format!("MailTo{pin}")).is_some_and(|x| x.checked);
        let label = scraper::Html::parse_fragment(&c[2]).root_element().text().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
        d.handlers.push(DecisionHandler { pin, label: label.trim_end_matches(',').to_string(), checked });
    }
    for (_, cmd) in page.commands() {
        if let Some(c) = NUM.captures(&cmd) {
            let n: u32 = c[2].parse().unwrap_or(0);
            if &c[1] == "SaveAndSendAs" {
                d.notify_draft = Some(n);
            } else if n != d.current {
                d.new_draft = Some(d.new_draft.map_or(n, |m: u32| m.max(n)));
            }
        }
    }
    let doc = page.doc();
    let rows: Vec<ElementRef> = doc.select(&sel("tr")).collect();
    for (i, tr) in rows.iter().enumerate() {
        let cs = tds(tr);
        if cs.len() != 4 {
            continue;
        }
        let Some(n) = DRAFT.captures(element_text(&cs[0]).trim()).and_then(|c| c[1].parse().ok()) else { continue };
        let note = rows.get(i + 1).and_then(|r| r.select(&sel("pre")).next()).map(|p| p.text().collect::<String>().replace('\u{a0}', " ").trim().to_string()).unwrap_or_default();
        d.drafts.push(DecisionDraftEntry { number: n, decision: cell_text(&cs[1]), by: cell_text(&cs[2]), when: cell_text(&cs[3]), note });
    }
    d
}

/// The cells of a row as written (a cell spanning columns counts once).
fn tds<'a>(tr: &ElementRef<'a>) -> Vec<ElementRef<'a>> {
    tr.children().filter_map(ElementRef::wrap).filter(|c| matches!(c.value().name(), "td" | "th")).collect()
}

/// Text of a cell, keeping the line breaks of <pre> blocks.
fn cell_text(el: &ElementRef) -> String {
    if let Some(pre) = el.select(&sel("pre")).next() {
        return pre.text().collect::<String>().replace("\r\n", "\n").trim().to_string();
    }
    element_text(el).trim_matches(|c: char| c.is_whitespace() || c == '\u{a0}').to_string()
}

/// Rows of the same table that follow `tr`.
fn rows_after<'a>(tr: &ElementRef<'a>) -> impl Iterator<Item = ElementRef<'a>> {
    tr.next_siblings().filter_map(ElementRef::wrap).filter(|e| e.value().name() == "tr")
}

/// The dates on a Review Details page ("Date requested", "Reminders sent", …).
pub fn parse_review_dates(page: &Page) -> ReviewDates {
    let doc = page.doc();
    let mut d = ReviewDates::default();
    for tr in doc.select(&sel("tr")) {
        let cs = tds(&tr);
        if cs.len() != 2 {
            continue;
        }
        let value = cell_text(&cs[1]);
        let dates: Vec<chrono::NaiveDate> = DATE_IN.find_iter(&value).filter_map(|m| parse_date(m.as_str())).collect();
        match element_text(&cs[0]).as_str() {
            "Date requested" => d.requested = dates.first().copied(),
            "Date confirmed" => d.confirmed = dates.first().copied(),
            "Date submitted" => d.submitted = dates.first().copied(),
            "Date canceled" => d.canceled = dates.first().copied(),
            "Reminders sent" => d.last_reminder = dates.iter().max().copied(),
            _ => {}
        }
    }
    d
}

/// The review on a Review Details page (None before it is submitted).
pub fn parse_review_text(page: &Page) -> Option<ReviewText> {
    let doc = page.doc();
    let rows: Vec<ElementRef> = doc.select(&sel("tr")).collect();
    let field = |name: &str| {
        rows.iter().find_map(|tr| {
            let cs = tds(tr);
            (cs.len() == 2 && element_text(&cs[0]) == name).then(|| cell_text(&cs[1]))
        })
    };
    let start = rows.iter().find(|tr| tds(tr).len() == 1 && element_text(tr) == "Review Contents")?;
    let (mut answers, mut attachments) = (Vec::new(), Vec::new());
    for tr in rows_after(start) {
        let cs = tds(&tr);
        if cs.len() < 2 {
            continue;
        }
        let last = cs.last().unwrap();
        // "Attachment to the Comments to the Author": a Download link and "Pdf file, 573 KB".
        if let Some(command) = commands_in(last).into_iter().find(|c| c.starts_with("Download")) {
            let about = element_text(last).trim_start_matches("Download").trim().to_string();
            attachments.push(FileLink { label: element_text(&cs[0]), about, command });
            continue;
        }
        let answer = cell_text(last);
        if !answer.is_empty() {
            answers.push(Answer { question: element_text(&cs[0]), answer });
        }
    }
    Some(ReviewText {
        review_id: page.hidden("Review_ID").unwrap_or_default(),
        reviewer: field("Reviewer").unwrap_or_default(),
        form: field("Review form").unwrap_or_default(),
        answers,
        attachments,
    })
}

/// The "Files of Submission … – Click on the Link to Download" table of the
/// submission popup in the Reviewer's workspace (after SubmissionDetails<id>).
/// Columns: Timestamp, Type, Version, Extension, Size. Every link in a row is
/// taken as the file's download command.
pub fn parse_submission_files(page: &Page) -> Option<Vec<FileLink>> {
    let doc = page.doc();
    let rows: Vec<ElementRef> = doc.select(&sel("tr")).collect();
    let head = rows.iter().find(|tr| tds(tr).len() == 1 && (element_text(tr).starts_with("Files of Submission") || element_text(tr).starts_with("Files for Submission")))?;
    // Conferences: Download, Type of submission, Date, File type, Size in bytes, File name.
    let conference = element_text(head).starts_with("Files for Submission");
    let mut out = Vec::new();
    for tr in rows_after(head) {
        let cs: Vec<String> = tds(&tr).iter().map(cell_text).collect();
        let Some(command) = commands_in(&tr).into_iter().next() else { continue };
        let at = |i: usize| cs.get(i).cloned().unwrap_or_default();
        if conference {
            let label = [at(1), at(3)].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(", ");
            let about = [at(2), if at(4).is_empty() { String::new() } else { format!("{} bytes", at(4)) }, at(5)].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" · ");
            out.push(FileLink { label, about, command });
            continue;
        }
        let label = [at(1), if at(2).is_empty() { String::new() } else { format!("version {}", at(2)) }].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(", ");
        let about = [at(3), at(4), at(0)].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" · ");
        out.push(FileLink { label: if label.is_empty() { cs.join(" ") } else { label }, about, command });
    }
    Some(out)
}

/// The "Inspect the Reviews" page of the Reviewer's workspace.
pub fn parse_inspection(page: &Page) -> Inspection {
    let doc = page.doc();
    let rows: Vec<ElementRef> = doc.select(&sel("tr")).collect();
    let mut out = Inspection::default();
    for tr in &rows {
        let cs = tds(tr);
        let first = cs.first().map(element_text).unwrap_or_default();
        if cs.len() == 1 {
            if let Some(n) = first.strip_prefix("Details of Submission Number ") {
                out.number = n.trim().to_string();
            }
        }
        if cs.len() == 2 {
            let v = cell_text(&cs[1]);
            match first.as_str() {
                "Title" => out.title = v,
                "Authors" => out.authors = v,
                "Current version" => out.current_version = v,
                "Current status" => out.current_status = v,
                "Current type of submission" => out.kind = v,
                _ => {}
            }
        }
    }
    for start in rows.iter().filter(|tr| tds(tr).len() == 1 && element_text(tr).starts_with("Reviews of Version")) {
        let mut v = VersionReviews { heading: element_text(start), reviews: Vec::new(), decisions: Vec::new() };
        let mut decision: Option<String> = None;
        for tr in rows_after(start) {
            let cs = tds(&tr);
            let first = cs.first().map(element_text).unwrap_or_default();
            if cs.len() == 1 {
                decision = Some(first);
            } else if cs.len() == 4 && !first.is_empty() && first.chars().all(|c| c.is_ascii_digit()) {
                v.reviews.push(SharedReview {
                    review_id: first,
                    reviewer_no: element_text(&cs[1]),
                    recommendation: cell_text(&cs[2]),
                    comments: cell_text(&cs[3]),
                    mine: cs[0].select(&sel("b, a")).next().is_some(),
                });
            } else if let Some(d) = decision.take() {
                let parts: Vec<String> = cs.iter().map(cell_text).filter(|t| !t.is_empty() && t != "More...").collect();
                v.decisions.push(format!("{d}: {}", parts.join(" · ")));
            }
        }
        out.versions.push(v);
    }
    out
}

/// "Handlers of the submission" on the Contact page: links reading "Jane Doe,
/// Senior Editor, 12345, jane.doe@example.org" whose click
/// (`addhandler('1')`) copies the hidden field Handler1 into To.
pub fn parse_handlers(page: &Page) -> Vec<Handler> {
    static ADD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"addhandler\('(\d+)'\)").unwrap());
    let doc = page.doc();
    let mut out = Vec::new();
    for a in doc.select(&sel("a[onclick]")) {
        let Some(n) = a.value().attr("onclick").and_then(|v| ADD.captures(v)).map(|c| c[1].to_string()) else { continue };
        let Some(address) = page.hidden(&format!("Handler{n}")) else { continue };
        let text = element_text(&a);
        let parts: Vec<&str> = text.rsplitn(4, ',').map(str::trim).collect();
        let [email, pin, role, name] = parts[..] else { continue };
        out.push(Handler { name: name.into(), role: role.into(), pin: pin.into(), email: email.into(), address });
    }
    out
}

/// What happened after notes were submitted on one of the site's
/// "Reminders and thanks" pages.
pub struct AfterSend<T> {
    pub problem: Option<String>,
    /// The site's list read again afterwards.
    pub remaining: Option<Vec<T>>,
}

/// The site's lists of reviews to remind (Reminders and thanks page).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteList {
    /// "Send review reminders for some or all unfulfilled review requests".
    Reminders,
    /// "Request confirmation of some or all unconfirmed review requests".
    Confirmations,
}

impl SiteList {
    fn command(self) -> &'static str {
        match self {
            SiteList::Reminders => "SendRemindersAll",
            SiteList::Confirmations => "RequestConfirmationsAll",
        }
    }
    fn script(self) -> &'static str {
        match self {
            SiteList::Reminders => "/sendreminders.pl",
            SiteList::Confirmations => "/requestconfirmations.pl",
        }
    }
    fn title(self) -> &'static str {
        match self {
            SiteList::Reminders => "Send Review Reminders",
            SiteList::Confirmations => "Request Review Confirmations",
        }
    }
}

/// The rows of a Send Review Reminders or Request Review Confirmations page,
/// read by column name.
pub fn parse_site_list(page: &Page) -> Vec<SiteItem> {
    let doc = page.doc();
    let rows: Vec<ElementRef> = doc.select(&sel("tr")).collect();
    let Some(head) = rows.iter().map(tds).find(|cs| cs.iter().any(|c| element_text(c).trim() == "Review ID")) else { return Vec::new() };
    let names: Vec<String> = head.iter().map(|c| element_text(c).trim().to_string()).collect();
    let col = |n: &str| names.iter().position(|x| x == n);
    let (id, rev, sub) = (col("Review ID"), col("Reviewer"), col("Submission number"));
    let status = col("Review status");
    let days = col("Days overdue").or(col("Days elapsed"));
    let prev = col("Previous reminders").or(col("Previous confirmation requests"));
    let mut out = Vec::new();
    for tr in &rows {
        let cs = tds(tr);
        let Some(cb) = tr.select(&sel("input[type=checkbox]")).find(|i| i.value().attr("name").is_some_and(|n| n.starts_with("Include"))) else { continue };
        let text = |i: Option<usize>| i.and_then(|i| cs.get(i)).map(cell_text).unwrap_or_default();
        let review_id = text(id);
        if review_id.is_empty() || cb.value().attr("value") != Some(review_id.as_str()) {
            continue;
        }
        let status_raw = text(status);
        let mut previous: Vec<chrono::NaiveDate> = DATE_IN.find_iter(&text(prev)).filter_map(|m| parse_date(m.as_str())).collect();
        previous.sort();
        out.push(SiteItem {
            review_id,
            checkbox: cb.value().attr("name").unwrap_or_default().to_string(),
            reviewer: text(rev),
            paper: text(sub),
            due: parse_status(&status_raw).due,
            status_raw,
            days: text(days).replace('\u{2212}', "-").trim().parse().ok(),
            previous,
        });
    }
    out
}


/// The rows of the Send Thank You Notes page.
pub fn parse_unthanked(page: &Page) -> Vec<Unthanked> {
    let doc = page.doc();
    let mut out = Vec::new();
    for tr in doc.select(&sel("tr")) {
        let cs = tds(&tr);
        if cs.len() < 9 {
            continue;
        }
        let review_id = cell_text(&cs[3]);
        if review_id.is_empty() || !review_id.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let boxed = |c: &ElementRef, prefix: &str| {
            c.select(&sel("input[type=checkbox]")).filter_map(|i| i.value().attr("name")).find(|n| n.starts_with(prefix)).map(String::from)
        };
        let status_raw = cell_text(&cs[4]);
        let s = parse_status(&status_raw);
        out.push(Unthanked {
            review_id,
            state: s.state,
            date: s.date,
            status_raw,
            reviewer: cell_text(&cs[5]),
            paper: cell_text(&cs[8]),
            accept_box: boxed(&cs[1], "ThankYouForAccepting"),
            review_box: boxed(&cs[2], "ThankYouForSubmitting"),
        });
    }
    out
}

/// The "To" address shown on the Contact the Reviewer page.
pub fn contact_recipient(page: &Page) -> Option<String> {
    let doc = page.doc();
    for tr in doc.select(&sel("tr")) {
        let cs = cells(&tr);
        if cs.len() >= 2 && element_text(&cs[0]).trim_end_matches('*') == "To" {
            return Some(element_text(&cs[1]));
        }
    }
    None
}

fn page_of(page: &Page) -> Option<(u32, u32)> {
    let t = page.text();
    PAGE_OF.captures(&t).and_then(|c| Some((c[1].parse().ok()?, c[2].parse().ok()?)))
}

pub(crate) fn same_id(a: &str, b: &str) -> bool {
    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    a == b || (!digits(a).is_empty() && digits(a) == digits(b))
}

fn strip_tags(s: &str) -> String {
    Regex::new(r"<[^>]*>").unwrap().replace_all(s, "").trim().to_string()
}

/// A short error or notice the server put on the page, if any.
/// What an unexpected page says, for an error message: ": <its message>"
/// (or the beginning of its text), or nothing.
fn page_says(page: &Page) -> String {
    let text = page.text().split_whitespace().collect::<Vec<_>>().join(" ");
    let said = server_message(page).unwrap_or_else(|| text.chars().take(300).collect());
    if said.is_empty() { String::new() } else { format!(": “{said}”") }
}

pub fn server_message(page: &Page) -> Option<String> {
    let t = page.text();
    let rx = Regex::new(r"(?i)[^.!?]*\b(incorrect|invalid|not recognized|wrong|error|failed|denied|not allowed|successfully|has been sent|was sent)\b[^.!?]*[.!?]?").unwrap();
    rx.find(&t).map(|m| m.as_str().trim().chars().take(300).collect())
}

#[cfg(test)]
mod extension_tests {
    use super::extension_steps;

    #[test]
    fn fewest_extensions() {
        assert_eq!(extension_steps(18), vec![14, 3, 1]);
        assert_eq!(extension_steps(17), vec![14, 3]);
        assert_eq!(extension_steps(28), vec![28]);
        assert_eq!(extension_steps(2), vec![1, 1]);
        assert_eq!(extension_steps(19).len(), 4);
        assert_eq!(extension_steps(0), Vec::<u32>::new());
        assert_eq!(extension_steps(-4), Vec::<u32>::new());
        for d in 1..=120 {
            let s = extension_steps(d);
            assert_eq!(s.iter().map(|&x| x as i64).sum::<i64>(), d);
            assert!(s.len() <= (d as usize).div_ceil(28) + 3, "{d}: {s:?}");
        }
    }
}

/// Whether two logins of the same account can work at once on a site:
/// two new logins in viewer mode (only pages are read), each opens a
/// journal's workspace at the same time and reads it again, and each must
/// still be logged in and in its own journal. Both log out at the end.
pub fn probe_parallel(site: &str, login: &str, password: &str, trace: Option<PathBuf>) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    let open = |n: &str| -> Result<Session> {
        let mut s = Session::new(trace.clone(), true)?.for_site(site)?;
        s.login(login, password).with_context(|| format!("login {n}"))?;
        Ok(s)
    };
    let mut a = open("A")?;
    let mut b = open("B")?;
    lines.push("Two logins of your account at once: both accepted.".to_string());
    // Journals where you have a role, for each login its own when there are two.
    let mut places = Vec::new();
    for j in a.journals.clone() {
        if a.enter_journal(&j.code).is_err() {
            continue;
        }
        if let Some(r) = a.roles.first().cloned() {
            places.push((j, r));
        }
        if places.len() == 2 {
            break;
        }
    }
    let Some(first) = places.first().cloned() else {
        a.logout();
        b.logout();
        lines.push("No journal with a role to try: nothing more to test.".to_string());
        return Ok(lines);
    };
    let second = places.get(1).cloned().unwrap_or_else(|| first.clone());
    // What a login sees once in its workspace: the page's address and title.
    let enter = |s: &mut Session, (j, r): &(Journal, Role)| -> Result<(Duration, String)> {
        let t = Instant::now();
        s.enter_journal(&j.code)?;
        s.enter_role(&r.command)?;
        s.reread()?;
        let seen = s.page.as_ref().map(|p| format!("{} {}", p.url, p.title)).unwrap_or_default();
        Ok((t.elapsed(), seen))
    };
    // One after the other (what each sees alone), then both at once.
    let alone = enter(&mut a, &first).and_then(|x| enter(&mut b, &second).map(|y| (x, y)));
    let one = alone.as_ref().map(|(x, y)| x.0 + y.0).map_err(|e| anyhow!("{e:#}"));
    let alone = alone.map(|(x, y)| [x.1, y.1]).unwrap_or_default();
    if let Err(e) = &one {
        a.logout();
        b.logout();
        lines.push(format!("Reading with the two logins one after the other already failed: {e}"));
        lines.push("Result: not known; try again later.".into());
        return Ok(lines);
    }
    let (ra, rb, both) = std::thread::scope(|sc| {
        let t = Instant::now();
        let ha = sc.spawn(|| enter(&mut a, &first));
        let hb = sc.spawn(|| enter(&mut b, &second));
        let (ra, rb) = (ha.join().expect("thread"), hb.join().expect("thread"));
        (ra, rb, t.elapsed())
    });
    let mut ok = true;
    for (i, (n, r, (j, _))) in [("A", &ra, &first), ("B", &rb, &second)].into_iter().enumerate() {
        match r {
            Err(e) if e.downcast_ref::<SessionExpired>().is_some() => {
                ok = false;
                lines.push(format!("Login {n} was logged out while the other worked: the site keeps one login at a time."));
            }
            Err(e) => {
                ok = false;
                lines.push(format!("Login {n} failed: {e:#}"));
            }
            Ok((_, seen)) => {
                if alone.get(i).is_none_or(|x| x != seen) {
                    ok = false;
                    lines.push(format!("Login {n} saw another page in {} than when working alone: the logins mix their pages.", j.name.trim()));
                }
            }
        }
    }
    if ok {
        let what = if first.0.code == second.0.code { format!("the same journal ({})", first.0.name.trim()) } else { format!("{} and {}", first.0.name.trim(), second.0.name.trim()) };
        lines.push(format!("Both logins read {what} at the same time and each stayed in its own workspace."));
        if let Ok(seq) = one {
            lines.push(format!("Time: {:.1} s one after the other, {:.1} s at the same time.", seq.as_secs_f64(), both.as_secs_f64()));
        }
    }
    a.logout();
    b.logout();
    lines.push(if ok { "Result: reading one site with several logins at once looks possible.".into() } else { "Result: Docket should keep to one login per site.".into() });
    Ok(lines)
}

#[cfg(test)]
mod tag_tests {
    use super::tag_hex;

    #[test]
    fn tag_text_as_the_page_sends_it() {
        assert_eq!(tag_hex("label", "1/3/Q", 12).unwrap(), "312f332f51");
        assert_eq!(tag_hex("memo", "é\nok", 250).unwrap(), "e90a6f6b");
        assert!(tag_hex("label", "thirteen char", 12).is_err());
        assert!(tag_hex("memo", "price €", 250).is_err(), "beyond U+00FF");
        assert!(tag_hex("memo", "tab\there", 250).is_err());
    }
}
