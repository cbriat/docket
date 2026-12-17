//! Local browser interface: a small HTTP server on 127.0.0.1 with a JSON API.
//! Requests must carry the random token printed at startup, and the Host
//! header must be the loopback address (blocks other web pages and DNS rebinding).

use crate::creds;
use crate::http::Download;
use crate::model::{ArchiveItem, Assignment, Candidate, InviteOptions, Paper, PaperInfo, Review, ReviewDates, RoleKind};
use crate::papercept::{ContactOptions, EXTENSIONS, SITES, Session, extension_steps, same_id};
use crate::scheduler::{self, State, Store};
use crate::templates::{self, Templates};
use crate::notes::{Kind, Notes, Repeat, ThanksSettings};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response, Server};

const INDEX: &str = include_str!("../assets/index.html");
const MAX_ATTACHMENT: usize = 5 * 1024 * 1024;

/// Start the local server on a background thread; returns the page's address.
pub fn start(trace: Option<PathBuf>) -> Result<String> {
    let server = Server::http("127.0.0.1:0").map_err(|e| anyhow!("cannot start the local server: {e}"))?;
    let port = server.server_addr().to_ip().context("no local port")?.port();
    let token = random_token();
    let url = format!("http://127.0.0.1:{port}/?t={token}");
    std::thread::spawn(move || {
        let mut app = App::new(trace, token, port);
        loop {
            match server.recv_timeout(Duration::from_secs(20)) {
                Ok(Some(rq)) => app.handle(rq),
                Ok(None) => {}
                Err(e) => {
                    eprintln!("local server stopped: {e}");
                    std::process::exit(1);
                }
            }
            app.tick();
        }
    });
    Ok(url)
}

/// The app in a web browser instead of its own windows.
pub fn serve(trace: Option<PathBuf>, open_browser: bool) -> Result<()> {
    let url = start(trace)?;
    println!("Docket is running at\n  {url}\nKeep this window open while you work. Press Ctrl+C to quit.");
    if open_browser {
        let _ = open_with_system(std::path::Path::new(&url), "open");
    }
    loop {
        std::thread::park();
    }
}

fn random_token() -> String {
    let mut b = [0u8; 16];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        b = (t ^ (std::process::id() as u128) << 64).to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

enum Act {
    Contact { cc: String, opts: ContactOptions, attachment: Option<(String, Vec<u8>)> },
    Cancel,
    Extend { days: u32 },
    /// Several extensions in a row, up to this date.
    ExtendTo { until: chrono::NaiveDate },
}

struct PlanItem {
    review: Review,
    subject: String,
    message: String,
    skip: Option<String>,
    /// What will happen, shown in the preview ("October 6 → October 24, 2026: 14 + 3 + 1 days").
    note: String,
}

struct Plan {
    act: Act,
    items: Vec<PlanItem>,
}

struct App {
    trace: Option<PathBuf>,
    token: String,
    port: u16,
    session: Option<Session>,
    papers: Vec<Paper>,
    reviews: Vec<Review>,
    plans: HashMap<u64, Plan>,
    next_plan: u64,
    store: Store,
    last_check: Option<Instant>,
    /// Ranked reviewer candidates per paper id (the Reviewers list plus PIN
    /// database hits), kept so searches do not reload the 30 MB page.
    cands: HashMap<String, (PaperInfo, Vec<Candidate>)>,
    /// Reviewers looked up by PIN in the PIN database (right-click → Reviewer details).
    people: HashMap<String, Candidate>,
    /// Archives already read (paper id → items), for the history window.
    archives: HashMap<String, Vec<ArchiveItem>>,
    /// Review Details dates already read, for the date placeholders.
    dates: HashMap<String, ReviewDates>,
    /// The reviewer workspace rows last loaded.
    assignments: Vec<Assignment>,
    /// Files downloaded this session, served at /file/<index>.
    files: Vec<Stored>,
    /// Raised whenever reviews are re-read without the page asking (automatic
    /// invitations), so the page knows to fetch them again.
    reviews_rev: u64,
    /// PaperPlaza's letters as message templates, per "site|journal".
    site_letters: HashMap<String, Vec<crate::templates::Template>>,
    /// Thank-you notes the site's list offers in the open journal (for
    /// agreeing, for the review), for the menus; None when not known.
    unthanked: Option<[usize; 2]>,
    last_count: Option<Instant>,
    /// When the open workspace was entered and not yet loaded by the page:
    /// the background checks wait for that first load (at most two minutes).
    entered: Option<Instant>,
    /// The last list read from PaperPlaza, which a second tab shows without
    /// reading it again: (include_all, reviewer, when, warnings).
    loaded: Option<(bool, bool, chrono::DateTime<chrono::Local>, Vec<String>)>,
    /// When the open journal's reviews were last read again for the alerts.
    last_watch: Option<Instant>,
    /// The reviewer list last read covers every journal ("All journals").
    everywhere: bool,
    /// Logins on the other sites (IFAC, …), for the all-sites reviewer list.
    others: HashMap<String, Session>,
}

/// When an open Docket page last said it was there (it does so every minute).
static PAGE_SEEN: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// Whether a Docket page was open within `d` (Windows: the icon brings that
/// browser window forward instead of opening another tab).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn page_seen_within(d: Duration) -> bool {
    PAGE_SEEN.lock().map(|g| g.is_some_and(|t| t.elapsed() < d)).unwrap_or(false)
}

/// A downloaded file kept in creds::files_dir().
#[derive(Clone)]
struct Stored {
    name: String,
    mime: String,
    path: PathBuf,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct PlanRequest {
    action: String,
    review_ids: Vec<String>,
    subject: String,
    cc: String,
    message: String,
    days: u32,
    /// "YYYY-MM-DD": extend until this date instead of by `days`.
    until: String,
    do_not_archive: bool,
    my_eyes_only: bool,
    do_not_copy_me: bool,
    attachment_name: String,
    attachment_b64: String,
}

impl App {
    fn new(trace: Option<PathBuf>, token: String, port: u16) -> App {
        let _ = std::fs::remove_dir_all(creds::files_dir());
        App {
            trace,
            token,
            port,
            session: None,
            papers: Vec::new(),
            reviews: Vec::new(),
            plans: HashMap::new(),
            next_plan: 1,
            store: Store::load(),
            last_check: None,
            cands: HashMap::new(),
            people: HashMap::new(),
            archives: HashMap::new(),
            dates: HashMap::new(),
            assignments: Vec::new(),
            files: Vec::new(),
            reviews_rev: 0,
            site_letters: HashMap::new(),
            unthanked: None,
            last_count: None,
            entered: None,
            loaded: None,
            last_watch: None,
            everywhere: false,
            others: HashMap::new(),
        }
    }

    /// Check the schedules and site notes every few minutes (Settings →
    /// Automation), once a workspace is open, unless paused or outside the
    /// sending hours (then as soon as they allow it).
    fn tick(&mut self) {
        let Some(site) = self.session.as_ref().filter(|s| s.role.is_some()).map(|s| s.site().to_string()) else { return };
        if self.entered.is_some_and(|t| t.elapsed() < Duration::from_secs(120)) {
            return;
        }
        let cfg = creds::load_config();
        let auto = cfg.automation;
        // The thank-you notes to send, for the menus (only read, so at any hour).
        if self.last_count.is_some_and(|t| t.elapsed() >= auto.every()) {
            self.count_unthanked();
        }
        // The reviews read again for the notifications and the calendar file (only read, so at any hour).
        let n = &cfg.notify;
        let wanted = (cfg!(target_os = "macos") && (n.received || n.overdue || n.ready || n.mine)) || cfg.calendar_file;
        if wanted && self.last_watch.is_none_or(|t| t.elapsed() >= auto.every()) {
            self.last_watch = Some(Instant::now());
            let _ = self.watch();
        }
        let due = self.last_check.is_none_or(|t| t.elapsed() >= auto.every());
        if !due || auto.may_send(chrono::Local::now().naive_local()).is_err() {
            return;
        }
        let notes = Notes::load().is_on(&site);
        if self.store.has_active() || notes {
            self.last_check = Some(Instant::now());
        }
        if self.store.has_active() {
            let _ = self.run_schedules(None);
        }
        if notes {
            let _ = self.run_notes(None);
        }
    }

    /// Read the site's thank-you list of the open journal (Associate Editor
    /// role) for the menus' counts.
    fn count_unthanked(&mut self) {
        self.last_count = Some(Instant::now());
        self.unthanked = None;
        let Some(session) = self.session.as_mut().filter(|s| s.role.as_ref().is_some_and(|r| r.kind == RoleKind::Editor)) else { return };
        if let Ok(list) = session.with_relogin(|x| x.unthanked()) {
            self.unthanked = Some(crate::notes::thanks_counts(&list));
        }
    }

    /// Run the schedules, then return to the workspace the user was in and
    /// re-read the reviewers of the papers shown whose schedule did something.
    fn run_schedules(&mut self, only: Option<u64>) -> Result<Vec<String>> {
        let session = self.session.as_mut().context("not logged in")?;
        let (journal, role) = (session.journal.clone(), session.role.clone());
        self.store = Store::load();
        let before = self.store.schedules.iter().map(|s| (s.id, fingerprint(s))).collect::<HashMap<_, _>>();
        let report = scheduler::run(session, &mut self.store, only);
        session.restore(journal, role)?;
        let site = session.site().to_string();
        let here = session.journal.as_ref().map(|j| j.code.clone()).unwrap_or_default();
        let changed: Vec<String> = self
            .store
            .schedules
            .iter()
            .filter(|s| s.site == site && s.journal == here && before.get(&s.id) != Some(&fingerprint(s)))
            .map(|s| s.paper_id.clone())
            .collect();
        for pid in changed {
            if self.papers.iter().any(|p| same_id(&p.id, &pid)) {
                let _ = self.refresh_paper(&pid);
            }
        }
        Ok(report)
    }

    /// Read one paper's reviews again from PaperPlaza.
    fn refresh_paper(&mut self, id: &str) -> Result<()> {
        let paper = self.paper(id)?;
        let session = self.session.as_mut().context("not logged in")?;
        let fresh = session.with_relogin(|s| s.load_reviews_logged(&paper))?;
        self.reviews.retain(|r| r.paper_id != paper.id);
        self.reviews.extend(fresh);
        self.reviews_rev += 1;
        self.after_read();
        Ok(())
    }

    /// The login a reviewer row belongs to: this site's, or another site's.
    fn session_for(&mut self, site: &str) -> Result<&mut Session> {
        let main = self.session.as_ref().map(|s| s.site().to_string()).unwrap_or_default();
        if site.is_empty() || site == main {
            return self.session.as_mut().context("not logged in");
        }
        self.others.get_mut(site).with_context(|| format!("not logged in to {site}; reload the list"))
    }

    /// Your review requests: in the open journal, or (`everywhere`) in every
    /// journal and conference of this site and of the other sites where you
    /// logged in before and saved the password (each logged in by itself).
    fn read_mine(&mut self, include_all: bool, everywhere: bool, warnings: &mut Vec<String>) -> Result<Vec<Assignment>> {
        let session = self.session.as_mut().context("not logged in")?;
        let main = session.site().to_string();
        let viewer = session.viewer();
        let mut out = read_assignments(session, include_all, everywhere, warnings)?;
        for a in out.iter_mut() {
            a.site = main.clone();
        }
        if !everywhere {
            return Ok(out);
        }
        let logins = creds::load_config().logins;
        for (site, login) in logins.iter().filter(|(s, l)| **s != main && !l.is_empty() && SITES.iter().any(|(h, _)| h == *s)) {
            let name = SITES.iter().find(|(h, _)| h == site).map_or(site.as_str(), |(_, n)| n);
            if !self.others.contains_key(site) {
                let Some(pw) = saved_password(site, login) else {
                    warnings.push(format!("{name}: no password saved for {login}, so its reviews are not listed (log in there once with “Remember the password”)"));
                    continue;
                };
                let mut s = Session::new(self.trace.clone(), viewer)?.for_site(site)?;
                if let Err(e) = s.login(login, &pw) {
                    warnings.push(format!("{name}: could not log in ({e:#})"));
                    continue;
                }
                self.others.insert(site.clone(), s);
            }
            let s = self.others.get_mut(site).context("no login")?;
            match s.with_relogin(|x| x.load_assignments_everywhere(include_all)) {
                Ok((list, problems)) => {
                    let names: HashMap<String, String> = s.journals.iter().map(|j| (j.code.clone(), j.name.trim().to_string())).collect();
                    warnings.extend(problems.into_iter().map(|p| format!("{name}: {p}")));
                    out.extend(list.into_iter().map(|mut a| {
                        a.site = site.clone();
                        if a.venue.is_empty() {
                            a.venue = names.get(&a.journal).cloned().unwrap_or_else(|| a.journal.to_uppercase());
                        }
                        a
                    }));
                }
                Err(e) => warnings.push(format!("{name}: {e:#}")),
            }
        }
        Ok(out)
    }

    /// Read the open journal's list again (editor role), for the alerts: the
    /// workspace, then the reviews of the papers that are new, changed, or
    /// have an open review. The table updates within a minute.
    fn watch(&mut self) -> Result<()> {
        let session = self.session.as_mut().context("not logged in")?;
        if session.role.as_ref().is_some_and(|r| r.kind == RoleKind::Reviewer) {
            let include_all = self.loaded.as_ref().is_some_and(|l| l.0 && l.1);
            let mut warnings = Vec::new();
            self.assignments = self.read_mine(include_all, self.everywhere, &mut warnings)?;
            self.reviews_rev += 1;
            self.loaded = Some((include_all, true, chrono::Local::now(), warnings));
            self.after_read();
            return Ok(());
        }
        if !session.role.as_ref().is_some_and(|r| r.kind == RoleKind::Editor) {
            return Ok(());
        }
        let include_all = self.loaded.as_ref().is_some_and(|l| l.0 && !l.1);
        let papers = session.with_relogin(|s| s.load_papers(include_all))?;
        let mut reviews = Vec::new();
        for p in &papers {
            let old: Vec<Review> = self.reviews.iter().filter(|r| r.paper_id == p.id).cloned().collect();
            let same = self.papers.iter().any(|q| q.id == p.id && q.number == p.number && q.status == p.status && q.next_due == p.next_due && q.latest_decision == p.latest_decision);
            if same && !old.iter().any(Review::is_open) {
                reviews.extend(old);
                continue;
            }
            match session.with_relogin(|s| s.load_reviews_logged(p)) {
                Ok(rs) => reviews.extend(rs),
                Err(_) => reviews.extend(old),
            }
        }
        self.papers = papers;
        self.reviews = reviews;
        self.reviews_rev += 1;
        let warnings = self.loaded.take().map(|l| l.3).unwrap_or_default();
        self.loaded = Some((include_all, false, chrono::Local::now(), warnings));
        self.after_read();
        Ok(())
    }

    /// After a list is read: remember the reviews (track records), tell what
    /// changed (notifications), and keep the deadlines for the calendar file.
    fn after_read(&mut self) {
        let Some(s) = self.session.as_ref() else { return };
        let (Some(j), Some(role)) = (s.journal.as_ref(), s.role.as_ref()) else { return };
        let journal = if j.name.trim().is_empty() { j.code.clone() } else { j.name.trim().to_string() };
        let site = s.site().to_string();
        let today = chrono::Local::now().date_naive();
        let reviewer = role.kind == RoleKind::Reviewer;
        let deadlines = if reviewer {
            let mut names: HashMap<String, String> = s.journals.iter().map(|j| (j.code.clone(), j.name.trim().to_string())).collect();
            for a in self.assignments.iter().filter(|a| !a.venue.is_empty()) {
                names.insert(a.journal.clone(), a.venue.clone());
            }
            let mut a = crate::alerts::Alerts::load();
            for x in a.check_mine(&site, &self.assignments, &names, today) {
                scheduler::notify(scheduler::Notice::Mine, &x.subtitle, &x.text);
            }
            let _ = a.save();
            // Kept per site and journal, so the one-journal and all-journals lists agree.
            let mut d = crate::ics::Deadlines::load();
            let at = |a: &Assignment| if a.site.is_empty() { site.clone() } else { a.site.clone() };
            let mut places: Vec<(String, String)> = vec![(site.clone(), j.code.clone())];
            if self.everywhere {
                // Every journal of the sites read: those with no request of yours drop out.
                let mut read: Vec<String> = vec![site.clone()];
                for a in &self.assignments {
                    if !read.contains(&at(a)) {
                        read.push(at(a));
                    }
                }
                d.places.retain(|k, _| !(k.ends_with("|reviewer") && read.iter().any(|s| k.starts_with(&format!("{s}|")))));
                for a in &self.assignments {
                    let p = (at(a), a.journal.clone());
                    if !places.contains(&p) {
                        places.push(p);
                    }
                }
            }
            for (st, code) in places {
                let mine: Vec<Assignment> = self.assignments.iter().filter(|a| at(a) == st && a.journal.eq_ignore_ascii_case(&code)).cloned().collect();
                let name = mine.iter().find(|a| !a.venue.is_empty()).map(|a| a.venue.clone()).or_else(|| names.get(&code).cloned()).unwrap_or_else(|| code.clone());
                d.places.insert(format!("{st}|{code}|reviewer"), crate::ics::reviewer(&st, &mine, &name));
            }
            let _ = d.save();
            if creds::load_config().calendar_file {
                let _ = d.write();
            }
            return;
        } else {
            let mut h = crate::history::History::load();
            let arrived = h.observe(&site, &journal, &self.reviews, today);
            let _ = h.save();
            let mut a = crate::alerts::Alerts::load();
            for x in a.check(&site, &journal, &self.papers, &self.reviews, &arrived, today) {
                let kind = match x.kind {
                    crate::alerts::Kind::Received => scheduler::Notice::Received,
                    crate::alerts::Kind::Overdue => scheduler::Notice::Overdue,
                    crate::alerts::Kind::Ready => scheduler::Notice::Ready,
                };
                scheduler::notify(kind, &x.subtitle, &x.text);
            }
            let _ = a.save();
            crate::ics::editor(&site, &journal, &self.papers, &self.reviews)
        };
        let mut d = crate::ics::Deadlines::load();
        d.places.insert(format!("{site}|{journal}|{}", if reviewer { "reviewer" } else { "editor" }), deadlines);
        let _ = d.save();
        if creds::load_config().calendar_file {
            let _ = d.write();
        }
    }

    /// Check the site notes (sending those approved, with `approved`), then
    /// return to the workspace the user was in.
    fn run_notes(&mut self, approved: Option<&[String]>) -> Result<Vec<String>> {
        let session = self.session.as_mut().context("not logged in")?;
        let (journal, role) = (session.journal.clone(), session.role.clone());
        let mut n = Notes::load();
        let report = crate::notes::run(session, &mut n, approved);
        session.restore(journal, role)?;
        self.count_unthanked();
        Ok(report)
    }

    /// The site-note settings, for the settings window (with the current journal's choice).
    fn notes_state(&self, n: &Notes) -> Value {
        let site = self.session.as_ref().map(|s| s.site().to_string()).unwrap_or_default();
        let journal = self.session.as_ref().and_then(|s| s.journal.as_ref());
        let here = journal.and_then(|j| n.place(&site, &j.code)).is_some();
        json!({"thanks": n.thanks, "confirm": n.confirm, "remind": n.remind, "journals": n.journals, "here": here,
               "on_here": n.is_on(&site), "pending": n.pending, "no_journal": n.any_on() && n.journals.is_empty()})
    }

    /// Everything the settings window shows.
    fn settings(&self) -> Value {
        let cfg = creds::load_config();
        let exe = std::env::current_exe().unwrap_or_default();
        json!({
            "auto_login": cfg.auto_login, "viewer": cfg.viewer, "dock": cfg.dock,
            "automation": cfg.automation, "notify": cfg.notify, "invite_defaults": cfg.invite_defaults,
            "message_defaults": cfg.message_defaults, "table": cfg.table,
            "open_at_login": creds::open_at_login(), "can_open_at_login": cfg!(windows) || exe.to_string_lossy().contains(".app/Contents/MacOS/"),
            "folder": creds::config_dir(), "notes": self.notes_state(&Notes::load()),
        })
    }

    fn handle(&mut self, mut rq: Request) {
        let host_ok = rq.headers().iter().any(|h| {
            h.field.equiv("Host") && [format!("127.0.0.1:{}", self.port), format!("localhost:{}", self.port)].contains(&h.value.to_string())
        });
        if !host_ok {
            let _ = rq.respond(Response::from_string("Forbidden").with_status_code(403));
            return;
        }
        let url = rq.url().to_string();
        if *rq.method() == Method::Get && (url == "/" || url.starts_with("/?")) {
            let resp = if url.contains(&format!("t={}", self.token)) {
                html(INDEX.replace("__DOCKET_TOKEN__", &self.token))
            } else {
                Response::from_string("Open the link printed in the terminal window.").with_status_code(403)
            };
            let _ = rq.respond(resp);
            return;
        }
        if *rq.method() == Method::Get && url.starts_with("/file/") {
            let (path, query) = url.split_once('?').unwrap_or((&url, ""));
            let file = path[6..].parse::<usize>().ok().and_then(|i| self.files.get(i));
            let resp = match file {
                Some(f) if query.split('&').any(|kv| kv == format!("t={}", self.token)) => match std::fs::read(&f.path) {
                    Ok(bytes) => Response::from_data(bytes)
                        .with_header(Header::from_bytes("Content-Type", f.mime.as_bytes()).unwrap())
                        .with_header(Header::from_bytes("Content-Disposition", format!("inline; filename=\"{}\"", f.name.replace('"', "")).as_bytes()).unwrap())
                        .with_header("Cache-Control: no-store".parse::<Header>().unwrap()),
                    Err(_) => Response::from_string("The file is no longer there; open it again from Docket.").with_status_code(404),
                },
                _ => Response::from_string("Forbidden").with_status_code(403),
            };
            let _ = rq.respond(resp);
            return;
        }
        let authorized = rq.headers().iter().any(|h| h.field.equiv("X-Docket-Token") && h.value.as_str() == self.token);
        if !authorized || *rq.method() != Method::Post || !url.starts_with("/api/") {
            let _ = rq.respond(Response::from_string("Forbidden").with_status_code(403));
            return;
        }
        let mut body = String::new();
        let resp = match rq.as_reader().take(16 * 1024 * 1024).read_to_string(&mut body) {
            Err(e) => json!({"ok": false, "error": format!("bad request: {e}")}),
            Ok(_) => {
                let input: Value = serde_json::from_str(&body).unwrap_or(json!({}));
                match self.api(&url[5..], input) {
                    Ok(mut v) => {
                        v["ok"] = json!(true);
                        v
                    }
                    Err(e) => json!({"ok": false, "error": format!("{e:#}")}),
                }
            }
        };
        let _ = rq.respond(
            Response::from_string(resp.to_string())
                .with_header("Content-Type: application/json".parse::<Header>().unwrap())
                .with_header("Cache-Control: no-store".parse::<Header>().unwrap()),
        );
    }

    /// Names of an automatic-invitation list invited by hand (from the table or
    /// any invitation window): the list records them as invited today, so the
    /// schedule counts them as its own and never invites them again.
    fn mark_queued_invited(&mut self, paper: &Paper, results: &[crate::model::InviteResult]) {
        let Some(session) = self.session.as_ref() else { return };
        let (site, journal) = (session.site().to_string(), session.journal.as_ref().map(|j| j.code.clone()).unwrap_or_default());
        let today = chrono::Local::now().date_naive();
        let mut store = Store::load();
        let mut changed = false;
        for sch in store.schedules.iter_mut().filter(|x| x.site == site && x.journal == journal && same_id(&x.paper_id, &paper.id) && x.state != State::Done) {
            let mut names = Vec::new();
            for r in results.iter().filter(|r| r.ok) {
                if let Some(b) = sch.queue.iter_mut().find(|b| b.pin == r.pin && b.invited_on.is_none()) {
                    b.invited_on = Some(today);
                    b.skipped = None;
                    names.push(b.name.clone());
                }
            }
            if !names.is_empty() {
                sch.log.push(scheduler::LogLine { at: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(), text: format!("Invited by hand: {}", names.join(", ")) });
                changed = true;
            }
        }
        if changed {
            if let Err(e) = store.save() {
                crate::activity::add(&site, &journal, &paper.number, "problem", "", &format!("could not record the invitations in the automatic invitations: {e:#}"), false);
            }
            self.store = store;
        }
    }

    /// The list as the page shows it (answer to "load").
    fn listing(&self, reviewer: bool, warnings: &[String]) -> Value {
        if reviewer {
            return json!({"mode": "reviewer", "assignments": self.assignments, "warnings": warnings});
        }
        let folded = creds::load_config().folded.get(&self.fold_key()).cloned().unwrap_or_default();
        json!({"mode": "editor", "papers": self.papers, "reviews": self.reviews, "warnings": warnings, "folded": folded, "unthanked": self.unthanked})
    }

    fn api(&mut self, name: &str, input: Value) -> Result<Value> {
        let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match name {
            "state" => Ok(self.state()),
            "ping" => {
                *PAGE_SEEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                Ok(json!({}))
            }
            "page_seen" => Ok(json!({"seen": page_seen_within(Duration::from_secs(180))})),
            "login" => {
                let (id, mut pw) = (s("login_id"), s("password"));
                let site = Some(s("site")).filter(|x| !x.is_empty()).unwrap_or_else(|| SITES[0].0.to_string());
                if id.is_empty() {
                    bail!("enter your PIN, login alias or e-mail");
                }
                let account = creds::account(&site, &id);
                let saved = pw.is_empty();
                if saved {
                    pw = creds::get_password(&account).context("enter your password (none is saved for this login)")?;
                }
                let viewer = input.get("viewer").and_then(Value::as_bool).unwrap_or(false);
                let mut session = Session::new(self.trace.clone(), viewer)?.for_site(&site)?;
                session.login(&id, &pw)?;
                let mut cfg = creds::load_config();
                cfg.set_login(&site, &id);
                cfg.viewer = viewer;
                creds::save_config(&cfg)?;
                // A password that cannot be saved (no keyring running on Linux, …)
                // does not undo the login: the page says so.
                let mut warning = None;
                if !saved && input.get("remember").and_then(Value::as_bool).unwrap_or(false) {
                    if let Err(e) = creds::set_password(&account, &pw) {
                        warning = Some(format!("Logged in, but the password could not be saved: {e:#}"));
                    }
                }
                self.session = Some(session);
                for (_, mut o) in self.others.drain() {
                    o.logout();
                }
                self.papers.clear();
                self.loaded = None;
                self.reviews.clear();
                self.last_check = None;
                self.unthanked = None;
                self.last_count = None;
                self.cands.clear();
                self.people.clear();
                self.archives.clear();
                self.dates.clear();
                let mut st = self.state();
                if let (Some(w), Some(o)) = (warning, st.as_object_mut()) {
                    o.insert("warning".into(), json!(w));
                }
                Ok(st)
            }
            "journal" => {
                let code = s("code");
                self.session_mut()?.enter_journal(&code)?;
                let mut cfg = creds::load_config();
                cfg.journal = Some(code);
                creds::save_config(&cfg)?;
                self.papers.clear();
                self.loaded = None;
                self.reviews.clear();
                self.unthanked = None;
                Ok(self.state())
            }
            "role" => {
                let cmd = s("command");
                let session = self.session_mut()?;
                session.enter_role(&cmd)?;
                let label = session.role.as_ref().map(|r| r.label.clone());
                let mut cfg = creds::load_config();
                cfg.role_label = label;
                creds::save_config(&cfg)?;
                self.papers.clear();
                self.loaded = None;
                self.reviews.clear();
                self.plans.clear();
                self.unthanked = None;
                self.entered = Some(Instant::now());
                Ok(self.state())
            }
            "load" => {
                let include_all = input.get("include_all").and_then(Value::as_bool).unwrap_or(false);
                let reviewer = self.session.as_ref().context("not logged in")?.role.as_ref().is_some_and(|r| r.kind == RoleKind::Reviewer);
                // A second tab: the list already read, without asking PaperPlaza again.
                if input.get("cached").and_then(Value::as_bool).unwrap_or(false) {
                    return Ok(match &self.loaded {
                        Some((all, rev, at, warnings)) if *all == include_all && *rev == reviewer
                            && (!reviewer || input.get("all_journals").and_then(Value::as_bool).unwrap_or(false) == self.everywhere) => {
                            let as_of = if at.date_naive() == chrono::Local::now().date_naive() { at.format("%H:%M") } else { at.format("%-d %b %H:%M") };
                            let mut v = self.listing(reviewer, warnings);
                            v["cached"] = json!(true);
                            v["as_of"] = json!(as_of.to_string());
                            v
                        }
                        _ => json!({"cached": false}),
                    });
                }
                self.dates.clear();
                let mut warnings = Vec::new();
                if reviewer {
                    let everywhere = input.get("all_journals").and_then(Value::as_bool).unwrap_or(false);
                    let assignments = self.read_mine(include_all, everywhere, &mut warnings)?;
                    self.everywhere = everywhere;
                    self.unthanked = None;
                    self.papers.clear();
                    self.reviews.clear();
                    self.assignments = assignments;
                } else {
                    let session = self.session.as_mut().context("not logged in")?;
                    let papers = session.with_relogin(|s| s.load_papers(include_all))?;
                    let mut reviews = Vec::new();
                    for p in &papers {
                        match session.with_relogin(|s| s.load_reviews_logged(p)) {
                            Ok(rs) => reviews.extend(rs),
                            Err(e) => warnings.push(format!("{}: could not read the reviews ({e:#})", p.number)),
                        }
                    }
                    self.papers = papers;
                    self.reviews = reviews;
                    self.assignments.clear();
                    self.count_unthanked();
                }
                self.entered = None;
                self.last_watch = Some(Instant::now());
                self.after_read();
                let v = self.listing(reviewer, &warnings);
                self.loaded = Some((include_all, reviewer, chrono::Local::now(), warnings));
                Ok(v)
            }
            "plan" => {
                if self.session.as_ref().is_some_and(Session::viewer) {
                    bail!("viewer mode: nothing can be sent or changed. Log out and log in without viewer mode to do this.");
                }
                self.plan(serde_json::from_value(input)?)
            }
            "review_text" => {
                let id = s("review_id");
                let r = self.reviews.iter().find(|r| r.review_id == id).cloned().with_context(|| format!("unknown review {id}; reload the list"))?;
                let session = self.session.as_mut().context("not logged in")?;
                Ok(json!({"review": session.with_relogin(|x| x.review_text(&r))?}))
            }
            "inspect" => {
                let id = s("review_id");
                let (journal, site) = find_assignment(&self.assignments, &id, &s("journal"), &s("site")).map(|a| (a.journal, a.site)).unwrap_or_default();
                let session = self.session_for(&site)?;
                Ok(json!({"inspection": in_reviewer_journal(session, &journal, |x| x.inspect_reviews(&id))?}))
            }
            "fill" => {
                let id = s("review_id");
                let r = self.reviews.iter().find(|r| r.review_id == id).cloned().with_context(|| format!("unknown review {id}; reload the list"))?;
                let (subject, message) = self.fill_for(&r, &s("subject"), &s("message"))?;
                Ok(json!({"subject": subject, "message": message}))
            }
            "refresh_paper" => {
                self.refresh_paper(&s("paper_id"))?;
                Ok(json!({"reviews": self.reviews, "reviews_rev": self.reviews_rev}))
            }
            "snapshot" => {
                // What the main window shows, for the other windows (nothing is read from the site).
                let reviewer = self.session.as_ref().and_then(|s| s.role.as_ref()).is_some_and(|r| r.kind == RoleKind::Reviewer);
                let folded = creds::load_config().folded.get(&self.fold_key()).cloned().unwrap_or_default();
                Ok(json!({"mode": if reviewer { "reviewer" } else { "editor" }, "papers": self.papers, "reviews": self.reviews,
                          "assignments": self.assignments, "folded": folded}))
            }
            "file" => {
                let (kind, cmd) = (s("kind"), s("command"));
                let session = self.session.as_mut().context("not logged in")?;
                let (d, fallback) = match kind.as_str() {
                    "manuscript" => {
                        let paper = self.papers.iter().find(|p| same_id(&p.id, &s("paper_id"))).cloned().context("this paper is not loaded; reload the list")?;
                        (session.with_relogin(|x| x.manuscript(&paper))?, paper.number.clone())
                    }
                    "review" => {
                        let id = s("review_id");
                        let r = self.reviews.iter().find(|r| r.review_id == id).cloned().with_context(|| format!("unknown review {id}; reload the list"))?;
                        (session.with_relogin(|x| x.review_attachment(&r, &cmd))?, format!("{} review {}", r.paper_id, r.review_id))
                    }
                    "submission" => {
                        let a = find_assignment(&self.assignments, &s("review_id"), &s("journal"), &s("site"))?;
                        let session = self.session_for(&a.site)?;
                        (in_reviewer_journal(session, &a.journal, |x| x.submission_file(&a.details_cmd, &cmd))?, format!("{} {}", a.number, s("label")))
                    }
                    "invitation" => {
                        let a = find_assignment(&self.assignments, &s("review_id"), &s("journal"), &s("site"))?;
                        let session = self.session_for(&a.site)?;
                        (in_reviewer_journal(session, &a.journal, |x| x.invitation_manuscript(&a.review_id))?, format!("{} manuscript", a.number))
                    }
                    "paper" => {
                        // A file of a submission's Files page (listed, or opened with "Go to").
                        let id = s("paper_id");
                        let listed = self.papers.iter().find(|p| same_id(&p.id, &id)).cloned();
                        (session.with_relogin(|x| x.paper_file(&id, listed.as_ref(), &cmd))?, format!("{id} {}", s("label")))
                    }
                    other => bail!("unknown kind of file '{other}'"),
                };
                let id = self.keep_file(d, &fallback, &cmd)?;
                let f = &self.files[id];
                Ok(json!({"id": id, "name": f.name, "path": f.path, "url": format!("/file/{id}?t={}", self.token)}))
            }
            // The files of every version of a submission (Submissions menu → Files).
            "paper_files" => {
                let id = s("paper_id");
                if id.is_empty() {
                    bail!("no paper given");
                }
                let listed = self.papers.iter().find(|p| same_id(&p.id, &id)).cloned();
                let session = self.session.as_mut().context("not logged in")?;
                Ok(json!({"files": session.with_relogin(|x| x.paper_files(&id, listed.as_ref()))?}))
            }
            "submission_files" => {
                let a = find_assignment(&self.assignments, &s("review_id"), &s("journal"), &s("site"))?;
                if a.details_cmd.is_empty() {
                    bail!("the workspace shows no link to the files of {}", a.number);
                }
                let session = self.session_for(&a.site)?;
                Ok(json!({"files": in_reviewer_journal(session, &a.journal, |x| x.submission_files(&a.details_cmd))?}))
            }
            // Reviewer: an invitation to accept or decline, and the answer.
            "invitation" => {
                let a = find_assignment(&self.assignments, &s("review_id"), &s("journal"), &s("site"))?;
                let session = self.session_for(&a.site)?;
                Ok(json!({"invitation": in_reviewer_journal(session, &a.journal, |x| x.invitation(&a.review_id))?}))
            }
            "invitation_answer" => {
                let a = find_assignment(&self.assignments, &s("review_id"), &s("journal"), &s("site"))?;
                let accept = input.get("accept").and_then(Value::as_bool).context("accept or decline?")?;
                let note = s("note");
                let session = self.session_for(&a.site)?;
                in_reviewer_journal(session, &a.journal, |x| x.answer_invitation(&a.review_id, accept, &note))?;
                Ok(json!({"ok": true}))
            }
            // Reviewer: the review form, and saving or submitting it.
            "review_form" => {
                let a = find_assignment(&self.assignments, &s("review_id"), &s("journal"), &s("site"))?;
                let session = self.session_for(&a.site)?;
                Ok(json!({"form": in_reviewer_journal(session, &a.journal, |x| x.review_form(&a.review_id))?}))
            }
            "review_save" => {
                let a = find_assignment(&self.assignments, &s("review_id"), &s("journal"), &s("site"))?;
                let values: std::collections::BTreeMap<String, String> = serde_json::from_value(input.get("values").cloned().unwrap_or(json!({})))?;
                let submit = input.get("submit").and_then(Value::as_bool).unwrap_or(false);
                let copy_me = input.get("copy_me").and_then(Value::as_bool).unwrap_or(false);
                let attachment = match (s("attachment_name"), s("attachment_b64")) {
                    (n, b) if !n.is_empty() && !b.is_empty() => {
                        let bytes = base64::engine::general_purpose::STANDARD.decode(b.as_bytes()).context("the attachment could not be read")?;
                        if bytes.len() > MAX_ATTACHMENT {
                            bail!("the attachment is larger than 5 MB");
                        }
                        Some((n, bytes))
                    }
                    _ => None,
                };
                let session = self.session.as_mut().context("not logged in")?;
                in_reviewer_journal(session, &a.journal, |x| x.save_review(&a.review_id, &values, attachment.as_ref().map(|(n, b)| (n.as_str(), b.as_slice())), copy_me, submit))?;
                Ok(json!({"ok": true}))
            }
            // A paper you review or reviewed: your requests for it (all its
            // versions) and what "Inspect the reviews" shows of the versions you reviewed.
            "my_history" => {
                let a = find_assignment(&self.assignments, &s("review_id"), &s("journal"), &s("site"))?;
                let session = self.session_for(&a.site)?;
                let (mine, inspection) = in_reviewer_journal(session, &a.journal, |x| {
                    let all = x.load_assignments(true)?;
                    let mut mine: Vec<Assignment> = all.into_iter().filter(|b| same_id(&b.submission_id, &a.submission_id) || b.review_id == a.review_id).collect();
                    mine.sort_by_key(|b| std::cmp::Reverse(b.version.parse::<u32>().unwrap_or(0)));
                    let inspection = match mine.iter().find(|b| b.can_inspect) {
                        Some(b) => Some(x.inspect_reviews(&b.review_id)?),
                        None => None,
                    };
                    Ok((mine, inspection))
                })?;
                Ok(json!({"mine": mine, "inspection": inspection}))
            }
            "reveal" => {
                let i = input.get("id").and_then(Value::as_u64).unwrap_or(u64::MAX) as usize;
                let f = self.files.get(i).cloned().context("that file is no longer known; open it again")?;
                reveal(&f.path, &s("how"))
            }
            "save_download" => {
                // CSV export: the app windows cannot save a page's download themselves.
                let path = unique_download(&s("name"))?;
                std::fs::write(&path, s("text"))?;
                reveal(&path, "finder")
            }
            "templates" => {
                let t = Templates::load();
                let placeholders: Vec<Value> = templates::PLACEHOLDERS.iter().map(|(p, d)| json!({"name": p, "about": d})).collect();
                Ok(json!({"signature": t.signature, "list": t.list, "defaults": Templates::defaults().list, "placeholders": placeholders}))
            }
            "templates_save" => {
                let t: Templates = serde_json::from_value(json!({"signature": input.get("signature").cloned().unwrap_or(json!("")), "list": input.get("list").cloned().unwrap_or(json!([]))}))?;
                t.save()?;
                Ok(json!({"signature": t.signature, "list": t.list}))
            }
            // Private memos on the reviews of the open journal.
            "memos" => Ok(json!({"memos": crate::memos::Memos::load().of(&self.memo_place()?)})),
            "memo_save" => {
                let place = self.memo_place()?;
                let mut m = crate::memos::Memos::load();
                m.set(&place, &s("paper_id"), &s("pin"), &s("text"), &chrono::Local::now().format("%Y-%m-%d").to_string())?;
                m.save()?;
                Ok(json!({"memos": m.of(&place)}))
            }
            "decision_templates" => {
                let placeholders: Vec<Value> = templates::DECISION_PLACEHOLDERS.iter().map(|(p, d)| json!({"name": p, "about": d})).collect();
                Ok(json!({"list": templates::DecisionTemplates::load().list, "defaults": templates::DecisionTemplates::defaults().list, "placeholders": placeholders,
                          "signature": Templates::load().signature}))
            }
            "decision_templates_save" => {
                let t: templates::DecisionTemplates = serde_json::from_value(json!({"list": input.get("list").cloned().unwrap_or(json!([]))}))?;
                t.save()?;
                Ok(json!({"list": t.list}))
            }
            // The paper's decision page; drafts only (executing stays on PaperPlaza).
            "decision" => {
                let paper = self.paper(&s("paper_id"))?;
                let session = self.session.as_mut().context("not logged in")?;
                let d = session.with_relogin(|x| x.load_decision(&paper))?;
                Ok(json!({"page": d}))
            }
            // The paper's history: its Archive (decisions, drafts with the
            // notes exchanged with the senior editor, e-mails, messages), and
            // that of the earlier submissions its reviews come from.
            "archive" => {
                let paper = self.paper(&s("paper_id"))?;
                let fresh = input.get("refresh").and_then(Value::as_bool).unwrap_or(false);
                // Earlier submissions: from the paper's details ("Previous
                // submission ID", followed back), and those its reviews come from.
                let mut ids = vec![paper.id.clone()];
                let add = |ids: &mut Vec<String>, id: &str| {
                    if !id.is_empty() && !ids.iter().any(|i| same_id(i, id)) {
                        ids.push(id.to_string());
                    }
                };
                let session = self.session.as_mut().context("not logged in")?;
                match session.with_relogin(|x| x.previous_submissions(&paper)) {
                    Ok(prev) => prev.iter().for_each(|id| add(&mut ids, id)),
                    Err(e) if e.downcast_ref::<crate::papercept::SessionExpired>().is_some() => return Err(e),
                    Err(_) => {}
                }
                for r in self.reviews.iter().filter(|r| same_id(&r.paper_id, &paper.id)) {
                    add(&mut ids, &r.from_submission);
                }
                let mut sections = Vec::new();
                for id in ids {
                    let listed = self.paper(&id).ok();
                    let key = listed.as_ref().map(|p| p.id.clone()).unwrap_or_else(|| id.clone());
                    if fresh || !self.archives.contains_key(&key) {
                        let session = self.session.as_mut().context("not logged in")?;
                        match session.with_relogin(|x| x.load_archive(&key, listed.as_ref())) {
                            Ok(items) => {
                                self.archives.insert(key.clone(), items);
                            }
                            Err(e) if !same_id(&id, &paper.id) => {
                                sections.push(json!({"paper_id": id, "items": [], "error": e.to_string()}));
                                continue;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    sections.push(json!({"paper_id": key, "number": listed.as_ref().map(|p| p.number.clone()).unwrap_or_else(|| key.clone()), "items": self.archives[&key]}));
                }
                Ok(json!({"sections": sections}))
            }
            "decision_letter" => {
                let paper = self.paper(&s("paper_id"))?;
                let letter = s("letter");
                let session = self.session.as_mut().context("not logged in")?;
                let cover = session.with_relogin(|x| x.load_form_letter(&paper, &letter))?;
                Ok(json!({"cover": cover}))
            }
            "decision_save" => {
                let paper = self.paper(&s("paper_id"))?;
                let draft: crate::model::DecisionDraft = serde_json::from_value(input.get("draft").cloned().context("no draft given")?)?;
                let confirmed = input.get("confirmed").and_then(Value::as_bool).unwrap_or(false);
                let session = self.session.as_mut().context("not logged in")?;
                match session.with_relogin(|x| x.save_decision(&paper, &draft, confirmed))? {
                    crate::papercept::DecisionSave::Confirm(q) => Ok(json!({"confirm": q})),
                    crate::papercept::DecisionSave::Saved(m, page) => Ok(json!({"saved": m, "page": page})),
                }
            }
            "fold" => {
                let ids: Vec<String> = input.get("ids").and_then(Value::as_array).map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect()).unwrap_or_default();
                let mut cfg = creds::load_config();
                cfg.folded.insert(self.fold_key(), ids);
                creds::save_config(&cfg)?;
                Ok(json!({}))
            }
            "paper_details" => {
                let paper = self.paper(&s("paper_id"))?;
                if let Some((info, _)) = self.cands.get(&paper.id).filter(|(i, _)| !i.abstract_text.is_empty()) {
                    return Ok(json!({"abstract": info.abstract_text, "keywords": info.keywords}));
                }
                let session = self.session.as_mut().context("not logged in")?;
                let (abstract_text, keywords) = session.with_relogin(|x| x.load_abstract(&paper))?;
                Ok(json!({"abstract": abstract_text, "keywords": keywords}))
            }
            "candidates" => {
                let paper = self.paper(&s("paper_id"))?;
                let refresh = input.get("refresh").and_then(Value::as_bool).unwrap_or(false);
                if refresh || !self.cands.contains_key(&paper.id) {
                    let session = self.session.as_mut().context("not logged in")?;
                    let loaded = session.with_relogin(|x| x.load_candidates(&paper))?;
                    self.cands.insert(paper.id.clone(), loaded);
                }
                let (info, all) = &self.cands[&paper.id];
                let q = s("q").to_lowercase();
                let words: Vec<&str> = q.split_whitespace().collect();
                // PINs are numbered in order of registration: a higher one is
                // usually a younger researcher.
                let min_pin = s("min_pin").trim().parse::<u64>().ok();
                // Kinds of title to keep (see model::title_group); none listed: any.
                let titles: Vec<String> = input.get("titles").and_then(Value::as_array).map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect()).unwrap_or_default();
                let hit = |c: &&Candidate| {
                    let hay = format!("{} {} {} {} {}", c.name, c.pin, c.affiliation, c.email, c.keywords).to_lowercase();
                    words.iter().all(|w| hay.contains(w))
                        && min_pin.is_none_or(|m| c.pin.parse::<u64>().is_ok_and(|p| p >= m))
                        && (titles.is_empty() || titles.iter().any(|t| t == crate::model::title_group(&c.title)))
                };
                let limit = input.get("limit").and_then(Value::as_u64).unwrap_or(150) as usize;
                let shown: Vec<&Candidate> = all.iter().filter(hit).take(limit).collect();
                let matching = if words.is_empty() && min_pin.is_none() && titles.is_empty() { all.len() } else { all.iter().filter(hit).count() };
                let site = self.session.as_ref().map(|s| s.site().to_string()).unwrap_or_default();
                let pins: Vec<&str> = shown.iter().map(|c| c.pin.as_str()).collect();
                let track: HashMap<String, String> = crate::history::History::load().records(&site, &pins).into_iter().map(|(k, r)| (k, r.summary)).collect();
                Ok(json!({"paper": info, "candidates": shown, "total": all.len(), "matching": matching,
                          "in_list": all.iter().filter(|c| c.in_list).count(), "track": track}))
            }
            // One reviewer's entry: from a Reviewers list already read for a
            // paper, else from a PIN search of the PIN database.
            "reviewer_info" => {
                let pin = s("pin");
                if pin.is_empty() || !pin.chars().all(|c| c.is_ascii_digit()) {
                    bail!("no PIN given");
                }
                let known = self.people.get(&pin).or_else(|| self.cands.values().flat_map(|(_, all)| all).find(|c| c.pin == pin)).cloned();
                let person = match known {
                    Some(c) => c,
                    None => {
                        let session = self.session.as_mut().context("not logged in")?;
                        let (found, _) = session.with_relogin(|x| x.search_pins("PIN", &pin, 1))?;
                        let c = found.into_iter().find(|c| c.pin == pin).with_context(|| format!("PIN {pin} was not found in the PIN database"))?;
                        self.people.insert(pin.clone(), c.clone());
                        c
                    }
                };
                let site = self.session.as_ref().map(|s| s.site().to_string()).unwrap_or_default();
                let track = crate::history::History::load().record(&site, &pin);
                Ok(json!({"person": person, "track": track}))
            }
            // What Docket has seen of a reviewer's requests (history.rs).
            "track" => {
                let site = self.session.as_ref().map(|s| s.site().to_string()).unwrap_or_default();
                Ok(json!({"track": crate::history::History::load().record(&site, &s("pin"))}))
            }
            "pin_search" => {
                let paper = self.paper(&s("paper_id"))?;
                let session = self.session.as_mut().context("not logged in")?;
                let (field, query) = (s("field"), s("query"));
                let (found, more) = session.with_relogin(|x| x.search_pins(if field.is_empty() { "Keywords" } else { &field }, &query, 5))?;
                let (info, all) = self.cands.get_mut(&paper.id).context("open the reviewer list of this paper first")?;
                let mut new = 0;
                for c in found.iter() {
                    if !all.iter().any(|x| x.pin == c.pin) {
                        all.push(c.clone());
                        new += 1;
                    }
                }
                crate::recommend::rank(info, all);
                Ok(json!({"found": found.len(), "new": new, "more_pages": more}))
            }
            "add_to_list" => {
                if self.session.as_ref().is_some_and(Session::viewer) {
                    bail!("viewer mode: your Reviewers list cannot be changed. Log in without viewer mode to do this.");
                }
                let paper_id = s("paper_id");
                let pins: Vec<String> = input.get("pins").and_then(Value::as_array).map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect()).unwrap_or_default();
                if pins.is_empty() {
                    bail!("no one to add");
                }
                let session = self.session.as_mut().context("not logged in")?;
                let mut results = Vec::new();
                for pin in &pins {
                    let r = session.with_relogin(|x| x.add_to_list(pin));
                    if r.is_ok() {
                        if let Some((_, all)) = self.cands.get_mut(&paper_id) {
                            if let Some(c) = all.iter_mut().find(|c| &c.pin == pin) {
                                c.in_list = true;
                            }
                        }
                    }
                    results.push(match r {
                        Ok(m) => json!({"pin": pin, "ok": true, "message": m}),
                        Err(e) => json!({"pin": pin, "ok": false, "message": format!("{e:#}")}),
                    });
                }
                Ok(json!({"results": results}))
            }
            "invite" => {
                if self.session.as_ref().is_some_and(Session::viewer) {
                    bail!("viewer mode: no invitation can be sent. Log in without viewer mode to do this.");
                }
                let paper = self.paper(&s("paper_id"))?;
                let pins: Vec<String> = input.get("pins").and_then(Value::as_array).map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect()).unwrap_or_default();
                let opts: InviteOptions = serde_json::from_value(input.get("options").cloned().unwrap_or(json!({})))?;
                let session = self.session.as_mut().context("not logged in")?;
                let results = session.with_relogin(|x| x.request_reviews(&paper, &pins, &opts))?;
                self.mark_queued_invited(&paper, &results);
                if let Some((_, all)) = self.cands.get_mut(&paper.id) {
                    for r in results.iter().filter(|r| r.ok) {
                        if let Some(c) = all.iter_mut().find(|c| c.pin == r.pin) {
                            c.available = false;
                            c.in_list = true;
                        }
                    }
                }
                // The invitations went out: a failure to re-read the list is only a warning.
                let warning = self.refresh_paper(&paper.id).err().map(|e| format!("The reviewers of {} could not be read again ({e:#}); use Refresh this paper.", paper.number));
                Ok(json!({"results": results, "reviews": self.reviews, "warning": warning}))
            }
            "schedules" => {
                self.store = Store::load();
                Ok(json!({"schedules": self.store.schedules}))
            }
            "queue_remove" => {
                let id = input.get("id").and_then(Value::as_u64).unwrap_or(0);
                let pin = s("pin");
                self.store = Store::load();
                let sch = self.store.schedules.iter_mut().find(|x| x.id == id).context("that schedule no longer exists")?;
                let i = sch.queue.iter().position(|b| b.pin == pin).context("that name is no longer in the list")?;
                if sch.queue.len() == 1 {
                    bail!("this is the last name in the list: delete the automatic invitations instead");
                }
                let b = sch.queue.remove(i);
                sch.log.push(scheduler::LogLine { at: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(), text: format!("Removed {} from the list", b.name) });
                self.store.save()?;
                Ok(json!({"schedules": self.store.schedules}))
            }
            "schedule_save" => {
                let paper = self.paper(&s("paper_id"))?;
                let journal = self.session.as_ref().and_then(|x| x.journal.as_ref()).map(|j| j.code.clone()).context("no journal is open")?;
                let n = |k: &str| input.get(k).and_then(Value::as_u64).unwrap_or(0) as u32;
                let days = n("no_answer_days");
                let queue: Vec<(String, String)> = input
                    .get("queue")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(|b| (b["pin"].as_str().unwrap_or("").to_string(), b["name"].as_str().unwrap_or("").to_string())).collect())
                    .unwrap_or_default();
                let id = input.get("id").and_then(Value::as_u64);
                self.store = Store::load();
                let id = self.store.upsert(id, &paper, &journal, n("needed"), n("at_once"), (days > 0).then_some(days), queue)?;
                let opts: InviteOptions = serde_json::from_value(input.get("options").cloned().unwrap_or(json!({})))?;
                let site = self.session.as_ref().map(|x| x.site().to_string()).unwrap_or_default();
                if let Some(sch) = self.store.schedules.iter_mut().find(|x| x.id == id) {
                    sch.invite = InviteOptions { deadline: None, ..opts };
                    sch.site = site;
                }
                self.store.save()?;
                let report = self.run_schedules(Some(id))?;
                Ok(json!({"schedules": self.store.schedules, "report": report, "id": id, "reviews": self.reviews}))
            }
            "schedule_run" => {
                let id = input.get("id").and_then(Value::as_u64);
                let report = self.run_schedules(id)?;
                Ok(json!({"schedules": self.store.schedules, "report": report, "reviews": self.reviews}))
            }
            "staff_contacts" => {
                let paper = self.paper(&s("paper_id"))?;
                let session = self.session_mut()?;
                if session.viewer() {
                    bail!("viewer mode: messages cannot be sent. Log in without viewer mode to do this.");
                }
                let (handlers, subject) = session.with_relogin(|x| x.staff_contacts(&paper))?;
                Ok(json!({"handlers": handlers, "subject": subject}))
            }
            "staff_send" => {
                let paper = self.paper(&s("paper_id"))?;
                let to: Vec<String> = input.get("to").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                let flag = |k: &str| input.get(k).and_then(Value::as_bool).unwrap_or(false);
                let opts = ContactOptions { do_not_archive: false, my_eyes_only: flag("my_eyes_only"), do_not_copy_me: flag("do_not_copy_me") };
                let attachment = match s("attachment_b64") {
                    b if b.is_empty() => None,
                    b => {
                        let bytes = base64::engine::general_purpose::STANDARD.decode(b.as_bytes())?;
                        if bytes.len() > MAX_ATTACHMENT {
                            bail!("the attachment is larger than the site's 5 MB limit");
                        }
                        Some((s("attachment_name"), bytes))
                    }
                };
                let (subject, cc, message) = (s("subject"), s("cc"), s("message"));
                let session = self.session_mut()?;
                let sent = session.with_relogin(|x| x.contact_staff(&paper, &to, &subject, &cc, &message, &opts, attachment.as_ref().map(|(n, b)| (n.as_str(), b.as_slice()))))?;
                Ok(json!({"message": sent}))
            }
            "settings" => Ok(self.settings()),
            // The deadlines as a calendar file in ~/Downloads: written now,
            // and (with "auto") again whenever a list is read.
            "calendar_file" => {
                let mut cfg = creds::load_config();
                if let Some(on) = input.get("auto").and_then(Value::as_bool) {
                    cfg.calendar_file = on;
                    creds::save_config(&cfg)?;
                }
                if input.get("reveal").and_then(Value::as_bool).unwrap_or(false) {
                    return reveal(&crate::ics::file_path(), "finder");
                }
                let d = crate::ics::Deadlines::load();
                let path = if input.get("write").and_then(Value::as_bool).unwrap_or(false) { Some(d.write()?) } else { None };
                Ok(json!({"auto": cfg.calendar_file, "count": d.all().len(), "places": d.places.len(),
                          "path": path.map(|p| p.display().to_string()), "name": crate::ics::FILE_NAME}))
            }
            "settings_save" => {
                // Only the keys given are changed.
                let mut cfg = creds::load_config();
                let get = |k: &str| input.get(k).cloned();
                if let Some(v) = get("auto_login") {
                    cfg.auto_login = serde_json::from_value(v)?;
                }
                if let Some(v) = get("viewer") {
                    cfg.viewer = serde_json::from_value(v)?;
                }
                if let Some(v) = get("dock") {
                    let d: String = serde_json::from_value(v)?;
                    if !["", "always", "never"].contains(&d.as_str()) {
                        bail!("unknown Dock choice '{d}'");
                    }
                    cfg.dock = d;
                }
                if let Some(v) = get("automation") {
                    let a: creds::Automation = serde_json::from_value(v)?;
                    if a.hours.is_some_and(|[f, t]| f > 23 || t > 24) {
                        bail!("sending hours are from 0 to 24");
                    }
                    cfg.automation = a;
                }
                if let Some(v) = get("notify") {
                    cfg.notify = serde_json::from_value(v)?;
                }
                if let Some(v) = get("invite_defaults") {
                    let d: creds::InviteDefaults = serde_json::from_value(v)?;
                    if d.needed == 0 || d.at_once < d.needed {
                        bail!("invited at once must be at least the number of reviewers needed (at least 1)");
                    }
                    cfg.invite_defaults = d;
                }
                if let Some(v) = get("message_defaults") {
                    cfg.message_defaults = serde_json::from_value(v)?;
                }
                if let Some(v) = get("table") {
                    cfg.table = serde_json::from_value(v)?;
                }
                if let Some(v) = get("open_at_login") {
                    let on: bool = serde_json::from_value(v)?;
                    creds::set_open_at_login(on, &std::env::current_exe()?)?;
                    if on {
                        // Opening at login is only useful if Docket can log in by itself.
                        cfg.auto_login = true;
                    }
                }
                creds::save_config(&cfg)?;
                Ok(self.settings())
            }
            "notes" => Ok(self.notes_state(&Notes::load())),
            "notes_save" => {
                let thanks: ThanksSettings = serde_json::from_value(input.get("thanks").cloned().unwrap_or(json!({})))?;
                let confirm: Repeat = serde_json::from_value(input.get("confirm").cloned().unwrap_or(json!({})))?;
                let remind: Repeat = serde_json::from_value(input.get("remind").cloned().unwrap_or(json!({})))?;
                let site = self.session.as_ref().map(|x| x.site().to_string()).unwrap_or_default();
                let journal = self.session.as_ref().and_then(|x| x.journal.clone());
                let here = input.get("here").and_then(Value::as_bool);
                // A template chosen instead of the site's letter must exist and suit the site's pages.
                let all = crate::templates::Templates::load();
                for (what, name) in [("thanks for agreeing to review", &thanks.accept_letter), ("thanks for the review", &thanks.review_letter),
                                     ("confirmation requests", &confirm.letter), ("reminders", &remind.letter)] {
                    if name.is_empty() {
                        continue;
                    }
                    let t = all.list.iter().find(|t| &t.name == name).with_context(|| format!("the template “{name}” does not exist"))?;
                    crate::letters::check(&t.body).with_context(|| format!("letter for the {what} (“{name}”)"))?;
                }
                let mut n = Notes::load();
                let place = match (&journal, here) {
                    (Some(j), Some(on)) => Some((site.as_str(), j.code.as_str(), j.name.as_str(), on)),
                    _ => None,
                };
                n.set(thanks, confirm, remind, place, chrono::Local::now().date_naive());
                n.save()?;
                Ok(self.notes_state(&n))
            }
            "notes_remove_place" => {
                let mut n = Notes::load();
                n.remove_place(&s("site"), &s("journal"));
                n.save()?;
                Ok(self.notes_state(&n))
            }
            "notes_run" => {
                let report = self.run_notes(None)?;
                let mut v = self.notes_state(&Notes::load());
                v["report"] = json!(report);
                Ok(v)
            }
            "notes_send" => {
                let keys: Vec<String> = serde_json::from_value(input.get("keys").cloned().unwrap_or(json!([])))?;
                if keys.is_empty() {
                    bail!("select at least one note");
                }
                let report = self.run_notes(Some(&keys))?;
                let mut v = self.notes_state(&Notes::load());
                v["report"] = json!(report);
                Ok(v)
            }
            "site_offer" => {
                // What PaperPlaza's own page offers for one kind of note, in the open journal.
                let kind: Kind = serde_json::from_value(input.get("kind").cloned().unwrap_or(json!("accept")))?;
                let session = self.session.as_mut().context("not logged in")?;
                if session.role.as_ref().is_none_or(|r| r.kind != RoleKind::Editor) {
                    bail!("open the Associate Editor role of a journal first");
                }
                let (rows, letter) = crate::notes::offered(session, kind)?;
                let n = Notes::load();
                let all = crate::templates::Templates::load();
                let usable: Vec<Value> = all.list.iter().map(|t| json!({"name": t.name, "body": t.body, "problem": crate::letters::check(&t.body).err().map(|e| format!("{e:#}"))})).collect();
                let (copy, attach) = match kind {
                    Kind::Accept | Kind::Review => (n.thanks.copy_me, false),
                    Kind::Confirm => (n.confirm.copy_me, n.confirm.attach),
                    Kind::Remind => (n.remind.copy_me, n.remind.attach),
                };
                let rows: Vec<Value> = rows.iter().map(|d| json!({"review_id": d.review_id, "paper": d.paper, "reviewer": d.reviewer, "why": d.why})).collect();
                Ok(json!({"kind": kind, "what": kind.what(), "rows": rows, "letter": letter, "templates": usable, "chosen": n.letter_name(kind),
                          "copy_me": copy, "attach": attach, "journal": session.journal.as_ref().map(|j| j.name.clone()), "viewer": session.viewer()}))
            }
            "site_send" => {
                let kind: Kind = serde_json::from_value(input.get("kind").cloned().unwrap_or(json!(null)))?;
                let ids: Vec<String> = serde_json::from_value(input.get("ids").cloned().unwrap_or(json!([])))?;
                if ids.is_empty() {
                    bail!("select at least one review");
                }
                let letter = input.get("letter").and_then(Value::as_str).map(String::from);
                let copy = input.get("copy_me").and_then(Value::as_bool).unwrap_or(false);
                let attach = input.get("attach").and_then(Value::as_bool).unwrap_or(false);
                let session = self.session.as_mut().context("not logged in")?;
                if session.role.as_ref().is_none_or(|r| r.kind != RoleKind::Editor) {
                    bail!("open the Associate Editor role of a journal first");
                }
                let report = crate::notes::send_by_hand(session, kind, &ids, letter, copy, attach)?;
                if matches!(kind, Kind::Accept | Kind::Review) {
                    self.count_unthanked();
                }
                // The reviews' reminders and thanks shown in the table.
                let mut papers: Vec<String> = self.reviews.iter().filter(|r| ids.contains(&r.review_id)).map(|r| r.paper_id.clone()).collect();
                papers.dedup();
                for p in papers {
                    let _ = self.refresh_paper(&p);
                }
                Ok(json!({"report": report, "reviews": self.reviews, "reviews_rev": self.reviews_rev, "unthanked": self.unthanked}))
            }
            "calendar" => {
                // The user's own events (Calendar app) for the calendar views.
                if input.get("ask").and_then(Value::as_bool).unwrap_or(false) {
                    crate::calendar::request();
                }
                let date = |k: &str| input.get(k).and_then(Value::as_str).and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
                let events = match (date("from"), date("to")) {
                    (Some(a), Some(b)) => crate::calendar::events(a, b)?,
                    _ => Vec::new(),
                };
                Ok(json!({"status": crate::calendar::status(), "events": events}))
            }
            "site_letters" => {
                // PaperPlaza's letters of the open journal, as message templates (read once).
                let session = self.session.as_mut().context("not logged in")?;
                if session.role.as_ref().is_none_or(|r| r.kind != RoleKind::Editor) {
                    return Ok(json!({"templates": []}));
                }
                let k = format!("{}|{}", session.site(), session.journal.as_ref().map(|j| j.code.as_str()).unwrap_or_default());
                if !self.site_letters.contains_key(&k) {
                    let (_, accept, review) = session.with_relogin(|x| x.thank_you_page())?;
                    let (_, remind) = session.with_relogin(|x| x.site_list_page(crate::papercept::SiteList::Reminders))?;
                    let (_, confirm) = session.with_relogin(|x| x.site_list_page(crate::papercept::SiteList::Confirmations))?;
                    let list = [("accept", accept), ("review", review), ("confirm", confirm), ("remind", remind)]
                        .into_iter()
                        .filter(|(_, l)| !l.trim().is_empty())
                        .map(|(kind, l)| crate::letters::from_site(kind, &l))
                        .collect();
                    self.site_letters.insert(k.clone(), list);
                }
                Ok(json!({"templates": self.site_letters[&k]}))
            }
            "automation_status" => {
                let cfg = creds::load_config();
                let site = self.session.as_ref().map(|x| x.site().to_string()).unwrap_or_default();
                let n = Notes::load();
                Ok(json!({"paused": cfg.automation.paused, "pending": n.pending.iter().filter(|p| p.site == site).count(), "notes_on": n.is_on(&site),
                          "notes_no_journal": n.any_on() && n.journals.is_empty(), "unthanked": self.unthanked,
                          "reviews_rev": self.reviews_rev}))
            }
            "activity" => {
                let mut all = crate::activity::load();
                all.reverse();
                Ok(json!({"entries": all}))
            }
            "reveal_settings" => {
                let dir = creds::config_dir();
                std::fs::create_dir_all(&dir)?;
                if !cfg!(test) {
                    open_with_system(&dir, "open")?;
                }
                Ok(json!({}))
            }
            "schedule_preview" => {
                let session = self.session.as_mut().context("not logged in")?;
                let (journal, role) = (session.journal.clone(), session.role.clone());
                self.store = Store::load();
                let (lines, any) = scheduler::preview(session, &self.store);
                session.restore(journal, role)?;
                Ok(json!({"lines": lines, "any": any}))
            }
            "schedule_set_all" => {
                // Pause every active schedule, or resume every paused one.
                let (from, to) = if s("state") == "paused" { (State::Active, State::Paused) } else { (State::Paused, State::Active) };
                self.store = Store::load();
                for sch in self.store.schedules.iter_mut().filter(|x| x.state == from) {
                    sch.state = to;
                }
                self.store.save()?;
                Ok(json!({"schedules": self.store.schedules}))
            }
            "settings_export" => {
                let doc = creds::export_settings()?;
                let path = unique_download(&format!("Docket settings {}.json", chrono::Local::now().format("%Y-%m-%d")))?;
                std::fs::write(&path, serde_json::to_vec_pretty(&doc)?)?;
                reveal(&path, "finder")?;
                Ok(json!({"path": path}))
            }
            "settings_import" => {
                let doc: Value = serde_json::from_str(&s("text")).context("this file is not a Docket settings export")?;
                let backup = creds::import_settings(&doc)?;
                // Start again from the imported settings: log out, reload the schedules.
                if let Some(mut x) = self.session.take() {
                    x.logout();
                }
                self.papers.clear();
                self.loaded = None;
                self.reviews.clear();
                self.plans.clear();
                self.cands.clear();
                self.people.clear();
                self.archives.clear();
                self.store = Store::load();
                let mut st = self.state();
                st["backup"] = json!(backup);
                Ok(st)
            }
            "schedule_set" => {
                let id = input.get("id").and_then(Value::as_u64).unwrap_or(0);
                self.store = Store::load();
                let sch = self.store.schedules.iter_mut().find(|x| x.id == id).context("that schedule no longer exists")?;
                match s("state").as_str() {
                    "paused" if sch.state == State::Active => sch.state = State::Paused,
                    "active" if sch.state == State::Paused => sch.state = State::Active,
                    other => bail!("cannot set a {:?} schedule to '{other}'", sch.state),
                }
                self.store.save()?;
                Ok(json!({"schedules": self.store.schedules}))
            }
            "schedule_delete" => {
                let id = input.get("id").and_then(Value::as_u64).unwrap_or(0);
                self.store = Store::load();
                self.store.schedules.retain(|x| x.id != id);
                self.store.save()?;
                Ok(json!({"schedules": self.store.schedules}))
            }
            "execute" => self.execute(input.get("plan_id").and_then(Value::as_u64).unwrap_or(0)),
            "forget" => {
                let site = Some(s("site")).filter(|x| !x.is_empty()).unwrap_or_else(|| SITES[0].0.to_string());
                if let Some(id) = creds::load_config().login_for(&site) {
                    creds::delete_password(&creds::account(&site, &id)).ok();
                }
                Ok(self.state())
            }
            "logout" => {
                if let Some(mut s) = self.session.take() {
                    s.logout();
                }
                for (_, mut o) in self.others.drain() {
                    o.logout();
                }
                self.papers.clear();
                self.loaded = None;
                self.reviews.clear();
                self.plans.clear();
                Ok(self.state())
            }
            _ => bail!("unknown request {name}"),
        }
    }

    /// Save a downloaded file in files_dir() and remember it.
    fn keep_file(&mut self, d: Download, fallback: &str, cmd: &str) -> Result<usize> {
        let ext = if d.mime.contains("pdf") || cmd.ends_with("pdf") { "pdf" } else { cmd.rsplit("__").next().filter(|e| e.len() <= 5 && *e != cmd).unwrap_or("bin") };
        let name = if d.name.is_empty() { format!("{fallback}.{ext}") } else { d.name.clone() };
        let name: String = name.chars().map(|c| if matches!(c, '/' | ':' | '\\') || c.is_control() { '-' } else { c }).collect();
        let dir = creds::files_dir().join(self.files.len().to_string());
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(&name);
        std::fs::write(&path, &d.bytes)?;
        let mime = if ext == "pdf" { "application/pdf".to_string() } else if d.mime.is_empty() { "application/octet-stream".into() } else { d.mime };
        self.files.push(Stored { name, mime, path });
        Ok(self.files.len() - 1)
    }

    fn paper(&self, id: &str) -> Result<Paper> {
        self.papers.iter().find(|p| same_id(&p.id, id)).cloned().with_context(|| format!("paper {id} is not loaded; reload the list"))
    }

    fn session_mut(&mut self) -> Result<&mut Session> {
        self.session.as_mut().context("not logged in")
    }

    /// The open journal, for the memos: "site|journal".
    fn memo_place(&self) -> Result<String> {
        let s = self.session.as_ref().context("not logged in")?;
        let j = s.journal.as_ref().context("no journal is open")?;
        Ok(format!("{}|{}", s.site(), j.code))
    }

    /// Where the collapsed papers of the open journal are remembered.
    fn fold_key(&self) -> String {
        let s = self.session.as_ref();
        format!("{} {}", s.map(|x| x.site()).unwrap_or(""), s.and_then(|x| x.journal.as_ref()).map(|j| j.code.as_str()).unwrap_or(""))
    }

    fn state(&self) -> Value {
        let cfg = creds::load_config();
        let sites: Vec<Value> = SITES
            .iter()
            .map(|(host, name)| {
                let id = cfg.login_for(host).unwrap_or_default();
                let saved = !id.is_empty() && creds::get_password(&creds::account(host, &id)).is_some();
                json!({"host": host, "name": name, "login_id": id, "has_saved_password": saved})
            })
            .collect();
        let site = self.session.as_ref().map(|s| s.site().to_string()).or(cfg.site.clone()).unwrap_or_else(|| SITES[0].0.to_string());
        let mine = sites.iter().find(|x| x["host"] == site.as_str()).cloned().unwrap_or(json!({}));
        let (saved_id, has_saved_password) = (mine["login_id"].as_str().unwrap_or("").to_string(), mine["has_saved_password"].as_bool().unwrap_or(false));
        let prefs = json!({"invite_defaults": cfg.invite_defaults, "message_defaults": cfg.message_defaults, "table": cfg.table});
        match &self.session {
            None => json!({"logged_in": false, "site": site, "sites": sites, "login_id": saved_id, "has_saved_password": has_saved_password,
                           "saved_journal": cfg.journal, "saved_role": cfg.role_label, "saved_viewer": cfg.viewer,
                           "auto_login": cfg.auto_login, "prefs": prefs}),
            Some(s) => json!({
                "logged_in": true, "site": site, "sites": sites, "login_id": s.login_id(), "has_saved_password": has_saved_password, "viewer": s.viewer(),
                "journals": s.journals, "journal": s.journal, "roles": s.roles, "role": s.role,
                "saved_journal": cfg.journal, "saved_role": cfg.role_label, "prefs": prefs,
            }),
        }
    }

    fn plan(&mut self, rq: PlanRequest) -> Result<Value> {
        if rq.review_ids.is_empty() {
            bail!("select at least one review");
        }
        let mut reviews = Vec::new();
        for id in &rq.review_ids {
            let r = self.reviews.iter().find(|r| &r.review_id == id).with_context(|| format!("unknown review {id}; reload the list"))?;
            reviews.push(r.clone());
        }
        let act = match rq.action.as_str() {
            "contact" => {
                if rq.message.trim().is_empty() {
                    bail!("write a message");
                }
                let attachment = if rq.attachment_b64.is_empty() {
                    None
                } else {
                    let bytes = base64::engine::general_purpose::STANDARD.decode(rq.attachment_b64.as_bytes())?;
                    if bytes.len() > MAX_ATTACHMENT {
                        bail!("the attachment is larger than the site's 5 MB limit");
                    }
                    Some((rq.attachment_name.clone(), bytes))
                };
                Act::Contact {
                    cc: rq.cc.clone(),
                    opts: ContactOptions { do_not_archive: rq.do_not_archive, my_eyes_only: rq.my_eyes_only, do_not_copy_me: rq.do_not_copy_me },
                    attachment,
                }
            }
            "cancel" => Act::Cancel,
            "extend" if !rq.until.is_empty() => {
                let until = chrono::NaiveDate::parse_from_str(&rq.until, "%Y-%m-%d").context("choose the new due date")?;
                Act::ExtendTo { until }
            }
            "extend" => {
                if !EXTENSIONS.contains(&rq.days) {
                    bail!("choose one of the extensions the site offers");
                }
                Act::Extend { days: rq.days }
            }
            other => bail!("unknown action {other}"),
        };
        let contact = matches!(act, Act::Contact { .. });
        if contact {
            templates::check(&rq.subject)?;
            templates::check(&rq.message)?;
        }
        let mut items: Vec<PlanItem> = Vec::new();
        for r in reviews {
            let mut skip = match act {
                Act::Contact { .. } => None,
                _ if !r.is_open() => Some(format!("skipped: {}", r.status_raw)),
                _ => None,
            };
            let (mut subject, mut message, mut note) = (String::new(), String::new(), String::new());
            if let (Act::ExtendTo { until }, None) = (&act, &skip) {
                let day = |d: chrono::NaiveDate| d.format("%B %-d, %Y").to_string();
                match r.due {
                    None => skip = Some("skipped: the current due date is not known".into()),
                    Some(due) if due >= *until => skip = Some(format!("skipped: already due {}", day(due))),
                    Some(due) if (*until - due).num_days() > 120 => skip = Some(format!("skipped: more than 120 days after the current due date ({})", day(due))),
                    Some(due) => {
                        let steps = extension_steps((*until - due).num_days());
                        let list = steps.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(" + ");
                        let n = steps.len();
                        note = format!("{} → {}: {list} days ({n} extension{})", day(due), day(*until), if n == 1 { "" } else { "s" });
                    }
                }
            }
            if contact {
                match self.fill_for(&r, &rq.subject, &rq.message) {
                    Ok((s, m)) => (subject, message) = (s, m),
                    Err(e) => skip = Some(format!("{e:#}")),
                }
            }
            items.push(PlanItem { review: r, subject, message, skip, note });
        }
        let id = self.next_plan;
        self.next_plan += 1;
        let preview: Vec<Value> = items
            .iter()
            .map(|i| {
                json!({"review_id": i.review.review_id, "paper_id": i.review.paper_id, "reviewer": i.review.reviewer,
                       "pin": i.review.pin, "status": i.review.status_raw, "subject": i.subject, "message": i.message, "skip": i.skip, "note": i.note})
            })
            .collect();
        self.plans.insert(id, Plan { act, items });
        Ok(json!({"plan_id": id, "items": preview}))
    }

    /// Subject and message with the placeholders filled in for review `r`.
    fn fill_for(&mut self, r: &Review, subject: &str, message: &str) -> Result<(String, String)> {
        templates::check(subject)?;
        templates::check(message)?;
        if templates::needs_details(&format!("{subject} {message}")) && !self.dates.contains_key(&r.review_id) {
            let session = self.session.as_mut().context("not logged in")?;
            let d = session.with_relogin(|x| x.review_dates(r)).context("could not read the review dates")?;
            if let Some(j) = session.journal.as_ref() {
                let mut h = crate::history::History::load();
                let journal = if j.name.trim().is_empty() { j.code.as_str() } else { j.name.trim() };
                if h.add_dates(session.site(), journal, &r.review_id, &d) {
                    let _ = h.save();
                }
            }
            self.dates.insert(r.review_id.clone(), d);
        }
        let journal = self.session.as_ref().and_then(|x| x.journal.as_ref()).map(|j| j.name.clone()).unwrap_or_default();
        let paper = self.papers.iter().find(|p| p.id == r.paper_id);
        let v = templates::values(r, paper, &journal, self.dates.get(&r.review_id), &Templates::load().signature, chrono::Local::now().date_naive());
        Ok((templates::fill(subject, &v), templates::fill(message, &v)))
    }

    fn execute(&mut self, plan_id: u64) -> Result<Value> {
        let plan = self.plans.remove(&plan_id).context("this preview has expired; preview again")?;
        let session = self.session.as_mut().context("not logged in")?;
        let mut results = Vec::new();
        let mut touched: Vec<String> = Vec::new();
        for item in &plan.items {
            let r = &item.review;
            let outcome = if let Some(why) = &item.skip {
                Err(anyhow!("{why}"))
            } else {
                match &plan.act {
                    Act::Contact { cc, opts, attachment } => session.with_relogin(|s| {
                        s.contact_reviewer(r, &item.subject, cc, &item.message, opts, attachment.as_ref().map(|(n, b)| (n.as_str(), b.as_slice())))
                    }),
                    Act::Cancel => session.with_relogin(|s| s.cancel_review(r)),
                    Act::Extend { days } => session.with_relogin(|s| s.extend_deadline(r, *days)),
                    // A new login is tried only before the first step: later errors are
                    // rewritten (with the steps made), so they are not seen as an expiry.
                    Act::ExtendTo { until } => session.with_relogin(|s| s.extend_until(r, *until)),
                }
            };
            if !touched.contains(&r.paper_id) {
                touched.push(r.paper_id.clone());
            }
            results.push(match outcome {
                Ok(m) => json!({"review_id": r.review_id, "reviewer": r.reviewer, "paper_id": r.paper_id, "ok": true, "message": m}),
                Err(e) => json!({"review_id": r.review_id, "reviewer": r.reviewer, "paper_id": r.paper_id, "ok": false, "message": format!("{e:#}")}),
            });
        }
        // Refresh the papers that were touched so the table shows the server's state.
        for pid in touched {
            if let Some(p) = self.papers.iter().find(|p| p.id == pid).cloned() {
                if let Ok(fresh) = session.with_relogin(|s| s.load_reviews_logged(&p)) {
                    self.reviews.retain(|r| r.paper_id != pid);
                    self.reviews.extend(fresh);
                }
            }
        }
        self.after_read();
        Ok(json!({"results": results, "reviews": self.reviews}))
    }
}


/// The password saved for a login on another site (tests: the replay's).
fn saved_password(site: &str, login: &str) -> Option<String> {
    if cfg!(test) {
        return std::env::var("DOCKET_TEST_OTHER_PASSWORD").ok();
    }
    creds::get_password(&creds::account(site, login))
}

/// The reviewer list: the open journal's, or every journal's (then back to the open one).
fn read_assignments(session: &mut Session, include_all: bool, everywhere: bool, warnings: &mut Vec<String>) -> Result<Vec<Assignment>> {
    if !everywhere {
        return session.with_relogin(|s| s.load_assignments(include_all));
    }
    let (j, r) = (session.journal.clone(), session.role.clone());
    let got = session.with_relogin(|s| s.load_assignments_everywhere(include_all));
    session.with_relogin(|s| s.restore(j.clone(), r.clone()))?;
    let (list, problems) = got?;
    warnings.extend(problems);
    Ok(list)
}

/// A row of the reviewer list, by review ID and (when several journals are shown) journal code.
fn find_assignment(list: &[Assignment], id: &str, journal: &str, site: &str) -> Result<Assignment> {
    list.iter()
        .find(|a| a.review_id == id && (journal.is_empty() || a.journal.eq_ignore_ascii_case(journal)) && (site.is_empty() || a.site == site))
        .cloned()
        .with_context(|| format!("unknown review {id}; reload the list"))
}

/// Run a reviewer action in the Reviewer's workspace of journal `code` (a row
/// of "All journals"), then return to the journal and role open before.
fn in_reviewer_journal<T>(session: &mut Session, code: &str, mut op: impl FnMut(&mut Session) -> Result<T>) -> Result<T> {
    if code.is_empty() || session.journal.as_ref().is_some_and(|j| j.code.eq_ignore_ascii_case(code)) {
        return session.with_relogin(op);
    }
    let (j, r) = (session.journal.clone(), session.role.clone());
    let out = session.with_relogin(|s| {
        s.enter_reviewer(code)?;
        op(s)
    });
    let _ = session.with_relogin(|s| s.restore(j.clone(), r.clone()));
    out
}

/// Open a file in Preview, show it in the Finder, or copy it to ~/Downloads.
pub fn reveal(path: &std::path::Path, how: &str) -> Result<Value> {
    let path = if how == "downloads" {
        let to = unique_download(&path.file_name().context("no file name")?.to_string_lossy())?;
        std::fs::copy(path, &to)?;
        to
    } else {
        path.to_path_buf()
    };
    if !cfg!(test) {
        open_with_system(&path, how)?;
    }
    Ok(json!({"path": path}))
}

/// Open a web address, file or folder with the system: "open" (the default
/// program), "preview" (Preview on macOS), "finder"/"downloads" (show it in
/// the Finder or File Explorer).
fn open_with_system(path: &std::path::Path, how: &str) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let p = path.to_string_lossy().replace('"', "");
        let mut c = std::process::Command::new("explorer.exe");
        if matches!(how, "finder" | "downloads") {
            c.raw_arg(format!("/select,\"{p}\""));
        } else {
            c.raw_arg(format!("\"{p}\""));
        }
        c.spawn().context("cannot run File Explorer")?;
    }
    #[cfg(target_os = "macos")]
    {
        let mut c = std::process::Command::new("open");
        match how {
            "preview" => c.args(["-a", "Preview"]).arg(path),
            "finder" | "downloads" => c.arg("-R").arg(path),
            _ => c.arg(path),
        };
        c.spawn().context("cannot run 'open'")?;
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let target = if matches!(how, "finder" | "downloads") { path.parent().unwrap_or(path) } else { path };
        std::process::Command::new("xdg-open").arg(target).spawn().context("cannot run 'xdg-open'")?;
    }
    let _ = how;
    Ok(())
}

/// A free name in ~/Downloads ("name.pdf", "name 2.pdf", …).
fn unique_download(name: &str) -> Result<PathBuf> {
    let name: String = name.chars().map(|c| if matches!(c, '/' | ':' | '\\') || c.is_control() { '-' } else { c }).collect();
    if name.is_empty() {
        bail!("no file name");
    }
    let dir = if cfg!(test) { creds::files_dir() } else { creds::home().join("Downloads") };
    std::fs::create_dir_all(&dir)?;
    let (stem, ext) = match name.rsplit_once('.') {
        Some((a, b)) if !a.is_empty() => (a.to_string(), format!(".{b}")),
        _ => (name.clone(), String::new()),
    };
    (1..1000).map(|i| dir.join(if i == 1 { format!("{stem}{ext}") } else { format!("{stem} {i}{ext}") })).find(|p| !p.exists()).context("no free file name")
}

fn html(body: String) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(body)
        .with_header("Content-Type: text/html; charset=utf-8".parse::<Header>().unwrap())
        .with_header("Cache-Control: no-store".parse::<Header>().unwrap())
        .with_header("Content-Security-Policy: default-src 'self'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'".parse::<Header>().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Same API calls the page makes, against the replay server (see replay_test.rs).
    #[test]
    #[ignore]
    fn ui_replay() {
        use crate::replay_test::{x, xn};
        let Ok(dir) = std::env::var("DOCKET_CAPTURES") else { return };
        let _guard = creds::folder_lock();
        let (base, seen) = crate::replay_test::serve(dir);
        let cfg = std::env::temp_dir().join(format!("docket-test-{}", std::process::id()));
        unsafe {
            std::env::set_var("DOCKET_PORTAL", format!("{base}/conferences/scripts/"));
            std::env::set_var("DOCKET_CONFIG_DIR", &cfg);
        }
        let mut app = App::new(None, "t".into(), 0);
        let st = app.api("login", json!({"login_id": "someone@example.org", "password": "x"})).unwrap();
        assert_eq!(st["logged_in"], true);
        let st = app.api("journal", json!({"code": "tac"})).unwrap();
        assert_eq!(st["roles"][0]["label"], "Associate Editor");
        assert_eq!(st["roles"][1]["kind"], "reviewer");

        app.api("role", json!({"command": "AccessReviewerspace"})).unwrap();
        let mine = app.api("load", json!({"include_all": true})).unwrap();
        assert_eq!(mine["mode"], "reviewer");
        assert_eq!(mine["assignments"].as_array().unwrap().len(), xn("reviewer.items"));
        assert!(app.api("plan", json!({"action": "cancel", "review_ids": [x("reviewer.canceled.id")]})).is_err(), "no actions on own reviews");
        // Every journal of the Access page (the replay answers each with the same workspace), then back to this one.
        let every = app.api("load", json!({"include_all": true, "all_journals": true})).unwrap();
        let list = every["assignments"].as_array().unwrap();
        assert_eq!(list.len(), xn("reviewer.items") * 2 + xn("conferences.rows"), "TAC, L-CSS and a conference: {}", every["warnings"]);
        assert!(list.iter().any(|a| a["venue"] == x("conferences.first_name").as_str() && a["journal"] == format!("conf:{}", x("conferences.conf_id")).as_str()));
        // Journals without a reviewer workspace are skipped quietly; the second conference was not saved.
        let warnings = every["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(app.session.as_ref().unwrap().journal.as_ref().unwrap().code, "tac", "back in the journal open before");
        let other = every["assignments"].as_array().unwrap().iter().find(|a| a["journal"] != "tac").unwrap().clone();
        let inspectable = every["assignments"].as_array().unwrap().iter().find(|a| a["journal"] == other["journal"] && a["can_inspect"] == true).unwrap().clone();
        let h = app.api("my_history", json!({"review_id": inspectable["review_id"], "journal": inspectable["journal"]})).unwrap();
        assert!(!h["mine"].as_array().unwrap().is_empty() && h["inspection"].is_object(), "{h}");
        assert_eq!(app.session.as_ref().unwrap().journal.as_ref().unwrap().code, "tac", "back after an action in another journal");
        assert!(app.api("my_history", json!({"review_id": other["review_id"], "journal": "nosuch"})).is_err());
        // Another site where a login and password are saved (the replay answers it with the same pages).
        let mut conf = creds::load_config();
        conf.logins.insert("ifac-sms.org".into(), "someone@example.org".into());
        creds::save_config(&conf).unwrap();
        unsafe { std::env::set_var("DOCKET_TEST_OTHER_PASSWORD", "x") };
        let both = app.api("load", json!({"include_all": true, "all_journals": true})).unwrap();
        let rows = both["assignments"].as_array().unwrap();
        let ifac: Vec<&Value> = rows.iter().filter(|a| a["site"] == "ifac-sms.org").collect();
        assert_eq!(ifac.len() * 2, rows.len(), "the other site's rows are added: {}", both["warnings"]);
        assert!(ifac.iter().all(|a| !a["venue"].as_str().unwrap().is_empty()), "named after their journal");
        assert!(rows.iter().filter(|a| a["site"] != "ifac-sms.org").all(|a| a["site"] == app.session.as_ref().unwrap().site()));
        let theirs = ifac.iter().find(|a| a["can_inspect"] == true).unwrap();
        let h = app.api("my_history", json!({"review_id": theirs["review_id"], "journal": theirs["journal"], "site": "ifac-sms.org"})).unwrap();
        assert!(h["inspection"].is_object());
        assert!(app.others.contains_key("ifac-sms.org"));
        assert_eq!(app.session.as_ref().unwrap().journal.as_ref().unwrap().code, "tac", "this site's session is untouched");
        conf.logins.remove("ifac-sms.org");
        creds::save_config(&conf).unwrap();
        app.others.clear();

        // Switching back to the editor role from the reviewer workspace.
        app.api("role", json!({"command": "Access_597_4"})).unwrap();
        let loaded = app.api("load", json!({})).unwrap();
        assert_eq!(loaded["papers"].as_array().unwrap().len(), xn("papers"));
        // The replay only has the reviews pages of two papers; the others must be reported, not abort the load.
        assert_eq!(loaded["reviews"].as_array().unwrap().len(), xn("ui.reviews"));
        assert_eq!(loaded["warnings"].as_array().unwrap().len(), xn("ui.warnings"), "{}", loaded["warnings"]);
        // The thank-you notes on the site's list, counted for the menus.
        let counts = loaded["unthanked"].as_array().map(|a| a.iter().map(|n| n.as_u64().unwrap()).collect::<Vec<_>>()).unwrap();
        assert!(counts[0] >= 1, "{counts:?}");
        assert_eq!(app.api("automation_status", json!({})).unwrap()["unthanked"], loaded["unthanked"]);
        let offer = app.api("site_offer", json!({"kind": "review"})).unwrap();
        assert_eq!(offer["rows"].as_array().unwrap().len() as u64, counts[1]);

        // What was read is remembered for the track records and the calendar file.
        let site = app.session.as_ref().unwrap().site().to_string();
        let h = crate::history::History::load();
        assert_eq!(h.reviews.len(), xn("ui.reviews"));
        let first = &loaded["reviews"][0];
        let rec = h.record(&site, first["pin"].as_str().unwrap());
        assert!(rec.requests >= 1 && !rec.summary.is_empty(), "{rec:?}");
        let cal = app.api("calendar_file", json!({"write": true})).unwrap();
        assert_eq!(cal["places"], 7, "the reviewer lists of TAC, L-CSS and the conference on both sites, and the editor list: {cal}");
        let text = std::fs::read_to_string(cal["path"].as_str().unwrap()).unwrap();
        assert_eq!(text.matches("BEGIN:VEVENT").count() as u64, cal["count"].as_u64().unwrap());
        assert!(cal["count"].as_u64().unwrap() > 0 && text.contains("decision due"), "{cal}");
        // The background read for the alerts keeps the list as it was (nothing changed on the site).
        let rev = app.reviews_rev;
        app.watch().unwrap();
        assert_eq!((app.papers.len(), app.reviews.len(), app.reviews_rev), (xn("papers"), xn("ui.reviews"), rev + 1));
        assert!(crate::alerts::Alerts::load().started);

        // Refreshing one paper re-reads only its reviews and keeps the others.
        let of = |j: &Value, pid: &str| j["reviews"].as_array().unwrap().iter().filter(|r| r["paper_id"] == pid).count();
        let before = seen.lock().unwrap().len();
        let fresh = app.api("refresh_paper", json!({"paper_id": x("paper.id")})).unwrap();
        assert_eq!(fresh["reviews"].as_array().unwrap().len(), xn("ui.reviews"));
        assert_eq!(of(&fresh, &x("paper.id")), of(&loaded, &x("paper.id")));
        assert!(of(&fresh, &x("paper.id")) > 0);
        assert_eq!(fresh["reviews_rev"], 2, "after the background read above");
        assert_eq!(app.api("automation_status", json!({})).unwrap()["reviews_rev"], 2);
        assert!(seen.lock().unwrap().len() > before, "read from the site");
        assert!(app.api("refresh_paper", json!({"paper_id": "no-such-paper"})).is_err());

        // PaperPlaza's letters as message templates, with Docket's placeholders.
        let letters = app.api("site_letters", json!({})).unwrap();
        let names: Vec<&str> = letters["templates"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["PaperPlaza: thanks for agreeing to review", "PaperPlaza: thanks for the review", "PaperPlaza: confirmation request", "PaperPlaza: review reminder"]);
        for t in letters["templates"].as_array().unwrap() {
            let body = t["body"].as_str().unwrap();
            assert!(body.starts_with("Dear %reviewername,") && !body.contains("%YOUR_") && !body.contains('\r'), "{body}");
            crate::templates::check(body).unwrap();
        }
        // What the site's thank-you page offers, with its letter.
        let offer = app.api("site_offer", json!({"kind": "accept"})).unwrap();
        assert!(offer["rows"].as_array().unwrap().iter().any(|r| r["review_id"] == x("thanks.review_id")));
        assert!(offer["letter"].as_str().unwrap().starts_with("Dear %YOUR_TITLE%"));
        // A template chosen as a letter must exist.
        crate::templates::Templates::defaults().save().unwrap();
        app.api("notes_save", json!({"thanks": {"accept": {"on": true}, "accept_letter": "Thank you for your review"}})).unwrap();
        assert!(app.api("notes_save", json!({"thanks": {"accept": {"on": true}, "accept_letter": "No such template"}})).is_err());

        // "PIN from" keeps only higher (more recent) PINs.
        let (paper, min) = (x("paper.id"), x("ui.candidates_min_pin"));
        let floor: u64 = min.parse().unwrap();
        let all = app.api("candidates", json!({"paper_id": paper, "limit": 10000})).unwrap();
        let young = app.api("candidates", json!({"paper_id": paper, "min_pin": min, "limit": 10000})).unwrap();
        let pins = |j: &Value| j["candidates"].as_array().unwrap().iter().map(|c| c["pin"].as_str().unwrap().parse::<u64>().unwrap()).collect::<Vec<_>>();
        let expect = pins(&all).into_iter().filter(|&p| p >= floor).count();
        assert!(expect > 0 && expect < pins(&all).len());
        assert!(pins(&young).iter().all(|&p| p >= floor));
        assert_eq!((young["matching"].as_u64(), pins(&young).len()), (Some(expect as u64), expect));
        let both = app.api("candidates", json!({"paper_id": paper, "min_pin": min, "q": x("paper.authors.affiliation_word")})).unwrap();
        assert!(pins(&both).iter().all(|&p| p >= floor));
        // Title filter: only the chosen kinds, and all of them.
        let group = |c: &Value| crate::model::title_group(c["title"].as_str().unwrap());
        let seniors = app.api("candidates", json!({"paper_id": paper, "titles": ["prof", "dr"], "limit": 10000})).unwrap();
        let list = seniors["candidates"].as_array().unwrap();
        let expect = all["candidates"].as_array().unwrap().iter().filter(|c| ["prof", "dr"].contains(&group(c))).count();
        assert!(expect > 0 && list.len() == expect && list.iter().all(|c| ["prof", "dr"].contains(&group(c))));
        assert_eq!(seniors["matching"].as_u64(), Some(expect as u64));

        let (canceled, received, open) = (x("paper.canceled_review.id"), x("paper.received_review.id"), x("paper.open_review"));
        let plan = app
            .api("plan", json!({"action": "contact", "review_ids": [canceled], "subject": "IEEE-TAC {paper}: your review",
                                "message": "Dear {first},\nplease send your review of “{title}” by {due}.", "do_not_copy_me": true}))
            .unwrap();
        let item = &plan["items"][0];
        assert_eq!(item["subject"].as_str().unwrap(), format!("IEEE-TAC {paper}: your review"));
        let start = format!("Dear {},\nplease send your review of “{}", x("paper.canceled_review.first_name"), x("paper.title_start"));
        assert!(item["message"].as_str().unwrap().starts_with(&start), "{}", item["message"]);
        // Templates and placeholders: the live preview reads the review dates once.
        let t = app.api("templates", json!({})).unwrap();
        assert!(t["list"].as_array().unwrap().iter().any(|x| x["name"] == "Reminder: review overdue"));
        app.api("templates_save", json!({"signature": "Jane Doe", "list": t["list"]})).unwrap();
        let f = app
            .api("fill", json!({"review_id": received, "subject": "%journal %paper: thank you",
                                "message": "Dear %reviewerfirstname, received on %receiveddate (accepted %accepteddate, asked %requesteddate).\n%signature"}))
            .unwrap();
        assert_eq!(f["subject"].as_str().unwrap(), format!("IEEE-TAC {paper}.1: thank you"));
        assert_eq!(f["message"].as_str().unwrap(), format!("Dear {}, {}.\nJane Doe", x("paper.received_review.first_name"), x("paper.received_review.dates")));
        assert!(app.api("fill", json!({"review_id": received, "subject": "", "message": "Dear %reviwer"})).is_err(), "typos are refused");
        assert!(app.api("templates_save", json!({"signature": "", "list": [{"name": "x", "subject": "", "body": "%nope"}]})).is_err());

        let before = seen.lock().unwrap().len();
        let done = app.api("execute", json!({"plan_id": plan["plan_id"]})).unwrap();
        assert_eq!(done["results"][0]["ok"], true, "{}", done["results"][0]);
        assert!(seen.lock().unwrap()[before..].iter().any(|x| x.path.ends_with("contactreviewer.pl")));
        assert!(app.api("execute", json!({"plan_id": plan["plan_id"]})).is_err(), "a plan runs only once");

        let plan = app.api("plan", json!({"action": "cancel", "review_ids": [canceled, open]})).unwrap();
        assert!(plan["items"][0]["skip"].as_str().unwrap().contains("Canceled"));
        assert!(plan["items"][1]["skip"].is_null());
        let done = app.api("execute", json!({"plan_id": plan["plan_id"]})).unwrap();
        assert_eq!(done["results"][0]["ok"], false);
        assert_eq!(done["results"][1]["ok"], false, "replay serves the wrong details page, so the safety check must refuse");

        let plan = app.api("plan", json!({"action": "extend", "days": 14, "review_ids": [open]})).unwrap();
        let done = app.api("execute", json!({"plan_id": plan["plan_id"]})).unwrap();
        assert_eq!(done["results"][0]["message"], "New due date: October 13, 2026");
        assert!(app.api("plan", json!({"action": "extend", "days": 5, "review_ids": [open]})).is_err());
        // Until a date: the replay always answers the same date, so the steps must stop.
        let due = app.reviews.iter().find(|r| r.review_id == open).and_then(|r| r.due).unwrap();
        let until = (due + chrono::Duration::days(18)).format("%Y-%m-%d").to_string();
        let plan = app.api("plan", json!({"action": "extend", "until": until, "review_ids": [open]})).unwrap();
        assert!(plan["items"][0]["note"].as_str().unwrap().contains("14 + 3 + 1 days (3 extensions)"), "{}", plan["items"][0]);
        let done = app.api("execute", json!({"plan_id": plan["plan_id"]})).unwrap();
        let m = done["results"][0]["message"].as_str().unwrap();
        assert!(done["results"][0]["ok"] == true || m.contains("stopped"), "{m}");
        let past = (due - chrono::Duration::days(1)).format("%Y-%m-%d").to_string();
        let plan = app.api("plan", json!({"action": "extend", "until": past, "review_ids": [open]})).unwrap();
        assert!(plan["items"][0]["skip"].as_str().unwrap().contains("already due"));
        let _ = std::fs::remove_dir_all(cfg);
    }
}

/// What a schedule has done so far (its last check time left out).
fn fingerprint(s: &scheduler::Schedule) -> Value {
    let mut v = serde_json::to_value(s).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        o.remove("last_check");
    }
    v
}
