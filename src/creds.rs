//! Login ID in a small config file; password in the macOS Keychain.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const SERVICE: &str = "Docket";
/// Keychain service and settings folder used before the tool was named Docket.
const OLD_SERVICE: &str = "PaperPlaza Assistant";

#[derive(Default, Serialize, Deserialize)]
pub struct Config {
    /// Last site used (host name, see papercept::SITES).
    #[serde(default)]
    pub site: Option<String>,
    /// Login on css.paperplaza.net (kept from before other sites were supported).
    pub login_id: Option<String>,
    /// Login per site: each site has its own accounts.
    #[serde(default)]
    pub logins: std::collections::BTreeMap<String, String>,
    /// Sites with a login that Connect leaves out (Settings → Accounts).
    #[serde(default)]
    pub unused_sites: Vec<String>,
    /// Papers shown collapsed, per "site journal".
    #[serde(default)]
    pub folded: std::collections::BTreeMap<String, Vec<String>>,
    pub journal: Option<String>,
    pub role_label: Option<String>,
    /// The journal and role last opened on each site (`journal` and
    /// `role_label` are those of the last site, kept from before).
    #[serde(default)]
    pub places: std::collections::BTreeMap<String, Place>,
    /// Viewer mode was ticked at the last login.
    #[serde(default)]
    pub viewer: bool,
    /// Window frames (x, y, width, height in points) per kind of window.
    #[serde(default)]
    pub windows: std::collections::BTreeMap<String, [f64; 4]>,
    /// When the app has a Dock icon: "always", "never", or "" while one of its
    /// windows is open.
    #[serde(default)]
    pub dock: String,
    /// Log in with the saved password when Docket starts (needed to open at login).
    #[serde(default)]
    pub auto_login: bool,
    /// Keep a copy of the sites' lists on this computer (sitecache.rs); None: on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_site_copy: Option<bool>,
    #[serde(default)]
    pub automation: Automation,
    #[serde(default)]
    pub notify: Notify,
    /// Starting values of a new automatic invitation schedule.
    #[serde(default)]
    pub invite_defaults: InviteDefaults,
    /// Starting values of a new message to reviewers.
    #[serde(default)]
    pub message_defaults: MessageDefaults,
    /// How the table opens.
    #[serde(default)]
    pub table: TableDefaults,
    /// Keep ~/Downloads/Docket deadlines.ics up to date whenever a list is read.
    #[serde(default)]
    pub calendar_file: bool,
}

/// A site's journal code and role label, as last opened there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    pub journal: Option<String>,
    pub role_label: Option<String>,
}

/// When the automatic invitations and the site notes run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Automation {
    /// Nothing automatic runs (invitations, cancellations, site notes).
    pub paused: bool,
    /// Minutes between checks: 15, 30 or 60.
    pub every_minutes: u32,
    /// Send only from `from` to `to` o'clock (to < from: overnight); None: any time.
    pub hours: Option<[u32; 2]>,
    /// Send only from Monday to Friday.
    pub weekdays_only: bool,
}

impl Default for Automation {
    fn default() -> Self {
        Automation { paused: false, every_minutes: 30, hours: None, weekdays_only: false }
    }
}

impl Automation {
    pub fn every(&self) -> std::time::Duration {
        let m = if [15, 30, 60].contains(&self.every_minutes) { self.every_minutes } else { 30 };
        std::time::Duration::from_secs(m as u64 * 60)
    }

    /// Whether something may be sent at `now` (local time), and if not, why.
    pub fn may_send(&self, now: chrono::NaiveDateTime) -> Result<(), String> {
        use chrono::{Datelike, Timelike, Weekday};
        if self.paused {
            return Err("all automation is paused (Settings → Automation)".into());
        }
        if self.weekdays_only && matches!(now.weekday(), Weekday::Sat | Weekday::Sun) {
            return Err("sending only on weekdays (Settings → Automation)".into());
        }
        if let Some([from, to]) = self.hours {
            let h = now.hour();
            let inside = if from < to { (from..to).contains(&h) } else if from > to { h >= from || h < to } else { true };
            if !inside {
                return Err(format!("sending only from {from}:00 to {to}:00 (Settings → Automation)"));
            }
        }
        Ok(())
    }
}

/// Which macOS notifications Docket shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notify {
    pub invitations: bool,
    pub notes: bool,
    pub problems: bool,
    /// A review came in.
    pub received: bool,
    /// An open review passed its due date.
    pub overdue: bool,
    /// All the reviews of a paper's current version are in.
    pub ready: bool,
    /// Your own reviews: a new request, due within three days, overdue.
    pub mine: bool,
}

impl Default for Notify {
    fn default() -> Self {
        Notify { invitations: true, notes: true, problems: true, received: true, overdue: true, ready: true, mine: true }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InviteDefaults {
    pub needed: u32,
    pub at_once: u32,
    /// Invite the next name when an invitation is unanswered after this many days (0: never; the request is not canceled).
    pub no_answer_days: u32,
    pub attach: bool,
    pub copy: bool,
}

impl Default for InviteDefaults {
    fn default() -> Self {
        InviteDefaults { needed: 2, at_once: 3, no_answer_days: 7, attach: false, copy: false }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageDefaults {
    pub cc: String,
    pub copy_me: bool,
    pub do_not_archive: bool,
    pub my_eyes_only: bool,
    /// The calendar beside the text of a message.
    pub calendar: bool,
}

impl Default for MessageDefaults {
    fn default() -> Self {
        MessageDefaults { cc: String::new(), copy_me: true, do_not_archive: false, my_eyes_only: false, calendar: true }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TableDefaults {
    /// Status filter ("" for the first one).
    pub filter: String,
    pub include_all: bool,
    /// Hide PaperPlaza's tags on the papers.
    pub hide_tags: bool,
}

impl Config {
    /// Whether to keep a copy of the sites' lists (on unless turned off).
    pub fn keeps_site_copy(&self) -> bool {
        self.keep_site_copy.unwrap_or(true)
    }

    pub fn login_for(&self, site: &str) -> Option<String> {
        self.logins.get(site).cloned().or_else(|| if site == crate::papercept::SITES[0].0 { self.login_id.clone() } else { None })
    }

    /// The journal and role last opened on `site`.
    pub fn place_for(&self, site: &str) -> Place {
        if let Some(p) = self.places.get(site) {
            return p.clone();
        }
        let last = self.site.as_deref().unwrap_or(crate::papercept::SITES[0].0);
        if last == site { Place { journal: self.journal.clone(), role_label: self.role_label.clone() } } else { Place::default() }
    }

    /// Remember the journal (and role, if any) opened on `site`.
    pub fn set_place(&mut self, site: &str, journal: Option<String>, role_label: Option<String>) {
        let base = self.place_for(site);
        let p = self.places.entry(site.to_string()).or_insert(base);
        if journal.is_some() {
            p.journal = journal.clone();
        }
        p.role_label = role_label.clone();
        if journal.is_some() {
            self.journal = journal;
        }
        self.role_label = role_label;
    }

    /// The sites Connect logs in to, in the site menu's order, with their login.
    pub fn used_sites(&self) -> Vec<(String, String)> {
        crate::papercept::SITES
            .iter()
            .filter(|(h, _)| !self.unused_sites.iter().any(|u| u == h))
            .filter_map(|(h, _)| self.login_for(h).filter(|l| !l.is_empty()).map(|l| (h.to_string(), l)))
            .collect()
    }

    pub fn set_login(&mut self, site: &str, id: &str) {
        self.site = Some(site.to_string());
        self.logins.insert(site.to_string(), id.to_string());
        if site == crate::papercept::SITES[0].0 {
            self.login_id = Some(id.to_string());
        }
    }
}

/// Label of the login item that opens Docket at login (in the menu bar).
const LOGIN_ITEM: &str = "local.docket.Docket.login";

/// The user's home folder (USERPROFILE on Windows).
pub fn home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

/// A Windows folder from its variable (APPDATA, LOCALAPPDATA), else in the home folder.
fn windows_dir(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| home().join(fallback))
}

fn login_item_path() -> PathBuf {
    let dir = if cfg!(test) || std::env::var_os("DOCKET_CONFIG_DIR").is_some() {
        config_dir().join("LaunchAgents")
    } else {
        home().join("Library/LaunchAgents")
    };
    dir.join(format!("{LOGIN_ITEM}.plist"))
}

/// Windows: the user's startup list (HKCU\…\Run), value "Docket".
#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// reg.exe without a console window flashing.
#[cfg(windows)]
fn reg(args: &[&str]) -> Result<bool> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let st = std::process::Command::new("reg.exe").args(args).creation_flags(CREATE_NO_WINDOW).output()?;
    Ok(st.status.success())
}

/// Docket opens at login.
pub fn open_at_login() -> bool {
    #[cfg(windows)]
    if !cfg!(test) && std::env::var_os("DOCKET_CONFIG_DIR").is_none() {
        return reg(&["query", RUN_KEY, "/v", "Docket"]).unwrap_or(false);
    }
    login_item_path().exists()
}

/// Open Docket.app at login, in the menu bar only (`docket app --background`),
/// or not. `exe` is Docket's program inside the app.
pub fn set_open_at_login(on: bool, exe: &std::path::Path) -> Result<()> {
    #[cfg(windows)]
    if !cfg!(test) && std::env::var_os("DOCKET_CONFIG_DIR").is_none() {
        if on {
            let cmd = format!("\"{}\" --background", exe.display());
            anyhow::ensure!(reg(&["add", RUN_KEY, "/v", "Docket", "/t", "REG_SZ", "/d", &cmd, "/f"])?, "could not add Docket to the startup list");
        } else if open_at_login() {
            anyhow::ensure!(reg(&["delete", RUN_KEY, "/v", "Docket", "/f"])?, "could not remove Docket from the startup list");
        }
        return Ok(());
    }
    let path = login_item_path();
    if !on {
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        return Ok(());
    }
    if !cfg!(target_os = "macos") && !cfg!(test) {
        anyhow::bail!("opening at login is only available in the Mac app for now");
    }
    if !exe.to_string_lossy().contains(".app/Contents/MacOS/") && !cfg!(test) {
        anyhow::bail!("only Docket.app can open at login (not the program started from a terminal)");
    }
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LOGIN_ITEM}</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>app</string><string>--background</string></array>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
"#,
        esc(&exe.to_string_lossy())
    );
    std::fs::create_dir_all(path.parent().context("no folder for the login item")?)?;
    std::fs::write(&path, plist)?;
    Ok(())
}

/// Keychain account name of a login on a site.
pub fn account(site: &str, login_id: &str) -> String {
    if site == crate::papercept::SITES[0].0 { login_id.to_string() } else { format!("{login_id} @ {site}") }
}

/// Debug builds can use another folder with DOCKET_CONFIG_DIR. Tests never
/// use the real one.
pub fn config_dir() -> PathBuf {
    if cfg!(debug_assertions) || cfg!(test) {
        if let Some(d) = std::env::var_os("DOCKET_CONFIG_DIR") {
            return PathBuf::from(d);
        }
    }
    if cfg!(test) {
        return std::env::temp_dir().join(format!("docket-test-{}", std::process::id()));
    }
    dir_named("Docket", "docket")
}

/// Downloaded files (manuscripts, review attachments); emptied at each start.
pub fn files_dir() -> PathBuf {
    if cfg!(test) || std::env::var_os("DOCKET_CONFIG_DIR").is_some() {
        return config_dir().join("files");
    }
    if cfg!(windows) {
        windows_dir("LOCALAPPDATA", "AppData/Local").join("Docket").join("files")
    } else if cfg!(target_os = "macos") {
        home().join("Library/Caches/Docket/files")
    } else {
        home().join(".cache/docket/files")
    }
}

fn dir_named(mac: &str, other: &str) -> PathBuf {
    if cfg!(windows) {
        windows_dir("APPDATA", "AppData/Roaming").join(mac)
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support").join(mac)
    } else {
        home().join(".config").join(other)
    }
}

/// Move the settings and schedules saved under the old name, once.
pub fn migrate_old_settings() {
    let (old, new) = (dir_named(OLD_SERVICE, "paperplaza-assistant"), config_dir());
    if old.is_dir() && !new.exists() {
        let _ = std::fs::rename(&old, &new);
    }
}

pub fn load_config() -> Config {
    std::fs::read(config_dir().join("config.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_config(c: &Config) -> Result<()> {
    std::fs::create_dir_all(config_dir())?;
    std::fs::write(config_dir().join("config.json"), serde_json::to_vec_pretty(c)?)?;
    Ok(())
}

/// The files of the settings folder that move to another computer: logins,
/// PINs, choices and preferences, the message templates and signature, the
/// schedules, the site notes and what was already sent, the decision
/// templates and the private memos on reviews.
/// Passwords stay in the Keychain.
const SETTINGS_FILES: [&str; 7] = ["config.json", "templates.json", "schedules.json", "notes.json", "decision_templates.json", "memos.json", "history.json"];
const SETTINGS_FORMAT: &str = "Docket settings";

/// All settings in one JSON document.
pub fn export_settings() -> Result<serde_json::Value> {
    let mut files = serde_json::Map::new();
    for name in SETTINGS_FILES {
        if let Ok(b) = std::fs::read(config_dir().join(name)) {
            files.insert(name.into(), serde_json::from_slice(&b).with_context(|| format!("{name} is not valid JSON"))?);
        }
    }
    Ok(serde_json::json!({"format": SETTINGS_FORMAT, "version": 1, "exported": chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(), "files": files}))
}

/// Replace the settings with an exported document. The current files are
/// first copied to a "backup …" folder in the settings folder, which is returned.
pub fn import_settings(doc: &serde_json::Value) -> Result<PathBuf> {
    if doc.get("format").and_then(|f| f.as_str()) != Some(SETTINGS_FORMAT) {
        anyhow::bail!("this file is not a Docket settings export");
    }
    let files = doc.get("files").and_then(|f| f.as_object()).context("the export has no settings in it")?;
    if let Some(other) = files.keys().find(|k| !SETTINGS_FILES.contains(&k.as_str())) {
        anyhow::bail!("unexpected file '{other}' in the export");
    }
    if files.get("config.json").is_some_and(|c| serde_json::from_value::<Config>(c.clone()).is_err()) {
        anyhow::bail!("the settings in this export cannot be read");
    }
    let dir = config_dir();
    let backup = dir.join(format!("backup {}", chrono::Local::now().format("%Y-%m-%d %H-%M-%S")));
    std::fs::create_dir_all(&backup)?;
    for name in SETTINGS_FILES {
        let path = dir.join(name);
        if path.exists() {
            std::fs::copy(&path, backup.join(name))?;
        }
    }
    for (name, value) in files {
        std::fs::write(dir.join(name), serde_json::to_vec_pretty(value)?)?;
    }
    Ok(backup)
}

#[cfg(any(target_os = "macos", test))]
/// Where the passwords are kept: one secret per (service, account).
trait Store {
    /// `Err` when the system refused (the user denied Docket access).
    fn get(&self, service: &str, account: &str) -> std::result::Result<Option<Vec<u8>>, String>;
    fn set(&self, service: &str, account: &str, secret: &[u8]) -> Result<()>;
    fn delete(&self, service: &str, account: &str) -> bool;
}

#[cfg(any(target_os = "macos", test))]
/// Account name of the single Keychain entry holding every password.
const ALL: &str = "all sites";

#[cfg(any(target_os = "macos", test))]
/// Every saved password in one entry, so macOS asks once (not once per
/// site), and read once per run. Entries of before (one per login, or under
/// the old service name) are moved into it when first needed.
enum Vault {
    Unread,
    /// Access refused: not asked again in this run unless a password is saved.
    Refused,
    Loaded { all: std::collections::BTreeMap<String, String>, looked_up: std::collections::BTreeSet<String> },
}

#[cfg(any(target_os = "macos", test))]
impl Vault {
    fn load(&mut self, store: &dyn Store, again: bool) -> Result<()> {
        if matches!(self, Vault::Loaded { .. }) || (matches!(self, Vault::Refused) && !again) {
            return Ok(());
        }
        match store.get(SERVICE, ALL) {
            Ok(found) => {
                let all = match found {
                    Some(b) => serde_json::from_slice(&b).context("the Keychain entry “Docket / all sites” cannot be read")?,
                    None => Default::default(),
                };
                *self = Vault::Loaded { all, looked_up: Default::default() };
                Ok(())
            }
            Err(e) => {
                *self = Vault::Refused;
                anyhow::bail!("Docket may not read its passwords in the Keychain ({e})")
            }
        }
    }

    fn get(&mut self, store: &dyn Store, key: &str) -> Option<String> {
        self.load(store, false).ok()?;
        let Vault::Loaded { all, looked_up } = self else { return None };
        if let Some(p) = all.get(key) {
            return Some(p.clone());
        }
        // Saved before, in its own entry: moved into the single one.
        if !looked_up.insert(key.to_string()) {
            return None;
        }
        let old = [SERVICE, OLD_SERVICE].into_iter().find_map(|svc| store.get(svc, key).ok().flatten().and_then(|b| String::from_utf8(b).ok()).map(|p| (svc, p)));
        let (_, p) = old?;
        all.insert(key.to_string(), p.clone());
        if store.set(SERVICE, ALL, &serde_json::to_vec(all).ok()?).is_ok() {
            store.delete(SERVICE, key);
            store.delete(OLD_SERVICE, key);
        }
        Some(p)
    }

    fn set(&mut self, store: &dyn Store, key: &str, password: &str) -> Result<()> {
        self.load(store, true)?;
        let Vault::Loaded { all, .. } = self else { unreachable!() };
        all.insert(key.to_string(), password.to_string());
        store.set(SERVICE, ALL, &serde_json::to_vec(all)?)?;
        store.delete(SERVICE, key);
        store.delete(OLD_SERVICE, key);
        Ok(())
    }

    fn delete(&mut self, store: &dyn Store, key: &str) -> Result<()> {
        self.load(store, true)?;
        let Vault::Loaded { all, .. } = self else { unreachable!() };
        if all.remove(key).is_some() {
            store.set(SERVICE, ALL, &serde_json::to_vec(all)?)?;
        }
        store.delete(SERVICE, key);
        store.delete(OLD_SERVICE, key);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
struct Keychain;

#[cfg(target_os = "macos")]
impl Store for Keychain {
    fn get(&self, service: &str, account: &str) -> std::result::Result<Option<Vec<u8>>, String> {
        const NOT_FOUND: i32 = -25300;
        match security_framework::passwords::get_generic_password(service, account) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn set(&self, service: &str, account: &str, secret: &[u8]) -> Result<()> {
        security_framework::passwords::set_generic_password(service, account, secret)?;
        Ok(())
    }
    fn delete(&self, service: &str, account: &str) -> bool {
        security_framework::passwords::delete_generic_password(service, account).is_ok()
    }
}

#[cfg(target_os = "macos")]
static VAULT: std::sync::Mutex<Vault> = std::sync::Mutex::new(Vault::Unread);

#[cfg(target_os = "macos")]
fn vault() -> std::sync::MutexGuard<'static, Vault> {
    VAULT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tests, and a debug build run on a test settings folder (DOCKET_CONFIG_DIR),
/// never use the real password store: no password saved, none read.
fn no_vault() -> bool {
    cfg!(test) || (cfg!(debug_assertions) && std::env::var_os("DOCKET_CONFIG_DIR").is_some())
}

/// The saved password (macOS Keychain, entry “Docket / all sites”).
#[cfg(target_os = "macos")]
pub fn get_password(login_id: &str) -> Option<String> {
    if no_vault() {
        return None;
    }
    vault().get(&Keychain, login_id)
}

#[cfg(target_os = "macos")]
pub fn set_password(login_id: &str, password: &str) -> Result<()> {
    if no_vault() {
        return Ok(());
    }
    vault().set(&Keychain, login_id, password)
}

#[cfg(target_os = "macos")]
pub fn delete_password(login_id: &str) -> Result<()> {
    if no_vault() {
        return Ok(());
    }
    vault().delete(&Keychain, login_id)
}

/// On Windows: Windows Credential Manager ("Docket" entries); on Linux: the
/// system keyring (Secret Service: GNOME Keyring, KWallet).
#[cfg(any(windows, target_os = "linux"))]
pub fn get_password(login_id: &str) -> Option<String> {
    if no_vault() {
        return None;
    }
    keyring::Entry::new(SERVICE, login_id).ok()?.get_password().ok()
}

#[cfg(any(windows, target_os = "linux"))]
pub fn set_password(login_id: &str, password: &str) -> Result<()> {
    if no_vault() {
        return Ok(());
    }
    keyring::Entry::new(SERVICE, login_id)?.set_password(password)?;
    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
pub fn delete_password(login_id: &str) -> Result<()> {
    if no_vault() {
        return Ok(());
    }
    match keyring::Entry::new(SERVICE, login_id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
pub fn get_password(_login_id: &str) -> Option<String> {
    None
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
pub fn set_password(_login_id: &str, _password: &str) -> Result<()> {
    anyhow::bail!("saving the password is not supported on this system yet")
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
pub fn delete_password(_login_id: &str) -> Result<()> {
    Ok(())
}

#[cfg(test)]
static FOLDER: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Tests that change the settings folder (DOCKET_CONFIG_DIR) or depend on what
/// is in it take this, so they do not run at the same time.
#[cfg(test)]
pub(crate) fn folder_lock() -> std::sync::MutexGuard<'static, ()> {
    FOLDER.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store in memory; counts the reads (each may be a permission prompt on macOS).
    #[derive(Default)]
    struct Memory {
        items: std::cell::RefCell<std::collections::BTreeMap<(String, String), Vec<u8>>>,
        reads: std::cell::Cell<usize>,
        refuse: std::cell::Cell<bool>,
    }
    impl Store for Memory {
        fn get(&self, service: &str, account: &str) -> std::result::Result<Option<Vec<u8>>, String> {
            self.reads.set(self.reads.get() + 1);
            if self.refuse.get() {
                return Err("refused".into());
            }
            Ok(self.items.borrow().get(&(service.into(), account.into())).cloned())
        }
        fn set(&self, service: &str, account: &str, secret: &[u8]) -> Result<()> {
            if self.refuse.get() {
                anyhow::bail!("refused");
            }
            self.items.borrow_mut().insert((service.into(), account.into()), secret.to_vec());
            Ok(())
        }
        fn delete(&self, service: &str, account: &str) -> bool {
            self.items.borrow_mut().remove(&(service.into(), account.into())).is_some()
        }
    }

    #[test]
    fn one_entry_for_every_password() {
        let m = Memory::default();
        // Saved the old ways: one entry per login, one under the old name.
        m.set(SERVICE, "jane@example.org", b"pw1").unwrap();
        m.set(OLD_SERVICE, "jane@example.org @ ifac-sms.org", b"pw2").unwrap();
        let mut v = Vault::Unread;
        assert_eq!(v.get(&m, "jane@example.org").as_deref(), Some("pw1"));
        assert_eq!(v.get(&m, "jane@example.org @ ifac-sms.org").as_deref(), Some("pw2"));
        assert_eq!(m.items.borrow().len(), 1, "moved into the single entry");
        v.set(&m, "jane@example.org @ conf.papercept.net", "pw3").unwrap();
        let before = m.reads.get();
        for _ in 0..5 {
            assert!(v.get(&m, "jane@example.org").is_some() && v.get(&m, "nobody").is_none());
        }
        assert!(m.reads.get() <= before + 2, "read once per run (and old entries looked up once)");
        // The next run: everything from one read.
        let mut next = Vault::Unread;
        let r = m.reads.get();
        assert_eq!(next.get(&m, "jane@example.org @ conf.papercept.net").as_deref(), Some("pw3"));
        assert_eq!(next.get(&m, "jane@example.org @ ifac-sms.org").as_deref(), Some("pw2"));
        assert_eq!(m.reads.get(), r + 1);
        next.delete(&m, "jane@example.org").unwrap();
        assert!(Vault::Unread.get(&m, "jane@example.org").is_none());
        assert_eq!(Vault::Unread.get(&m, "jane@example.org @ ifac-sms.org").as_deref(), Some("pw2"));
    }

    #[test]
    fn refused_is_not_asked_again() {
        let m = Memory::default();
        m.set(SERVICE, ALL, br#"{"a":"x"}"#).unwrap();
        m.refuse.set(true);
        let mut v = Vault::Unread;
        assert!(v.get(&m, "a").is_none() && v.get(&m, "a").is_none());
        assert_eq!(m.reads.get(), 1, "one refusal, not one per request");
        // Saving asks again; refused, it fails and nothing is lost.
        assert!(v.set(&m, "b", "y").is_err());
        m.refuse.set(false);
        v.set(&m, "b", "y").unwrap();
        assert_eq!((v.get(&m, "a").as_deref(), v.get(&m, "b").as_deref()), (Some("x"), Some("y")));
    }

    #[test]
    fn login_item() {
        let _guard = folder_lock();
        let exe = std::path::Path::new("/Applications/Docket & Co.app/Contents/MacOS/docket");
        set_open_at_login(true, exe).unwrap();
        assert!(open_at_login());
        let text = std::fs::read_to_string(login_item_path()).unwrap();
        assert!(login_item_path().starts_with(config_dir()), "tests never touch ~/Library/LaunchAgents");
        assert!(text.contains("<string>/Applications/Docket &amp; Co.app/Contents/MacOS/docket</string><string>app</string><string>--background</string>"));
        set_open_at_login(false, exe).unwrap();
        assert!(!open_at_login());
    }

    #[test]
    fn sending_hours() {
        let at = |d: u32, h: u32| chrono::NaiveDate::from_ymd_opt(2026, 11, d).unwrap().and_hms_opt(h, 30, 0).unwrap();
        let mut a = Automation::default();
        assert!(a.may_send(at(28, 3)).is_ok(), "any time by default (Saturday 3:30)");
        a.hours = Some([8, 18]);
        assert!(a.may_send(at(27, 8)).is_ok() && a.may_send(at(27, 17)).is_ok());
        assert!(a.may_send(at(27, 18)).is_err() && a.may_send(at(27, 7)).is_err());
        a.hours = Some([22, 6]);
        assert!(a.may_send(at(27, 23)).is_ok() && a.may_send(at(27, 5)).is_ok() && a.may_send(at(27, 12)).is_err(), "overnight");
        a.hours = None;
        a.weekdays_only = true;
        assert!(a.may_send(at(27, 12)).is_ok() && a.may_send(at(28, 12)).is_err() && a.may_send(at(29, 12)).is_err());
        a.weekdays_only = false;
        a.paused = true;
        assert!(a.may_send(at(27, 12)).is_err());
        assert_eq!(Automation { every_minutes: 7, ..Default::default() }.every().as_secs(), 1800);
    }

    #[test]
    fn settings_move_to_another_computer() {
        let _guard = folder_lock();
        let dir = std::env::temp_dir().join(format!("docket-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        unsafe { std::env::set_var("DOCKET_CONFIG_DIR", &dir) };
        let cfg = Config { journal: Some("tac".into()), logins: [("css.paperplaza.net".to_string(), "12345".to_string())].into(), ..Default::default() };
        save_config(&cfg).unwrap();
        std::fs::write(dir.join("templates.json"), r#"{"signature":"C. B.","list":[]}"#).unwrap();
        let doc = export_settings().unwrap();
        assert_eq!(doc["files"].as_object().unwrap().keys().collect::<Vec<_>>(), ["config.json", "templates.json"]);
        assert!(!doc.to_string().to_lowercase().contains("password"));

        // The other computer has its own settings: they go to a backup folder.
        save_config(&Config { journal: Some("auto".into()), ..Default::default() }).unwrap();
        std::fs::remove_file(dir.join("templates.json")).unwrap();
        let backup = import_settings(&doc).unwrap();
        assert_eq!(load_config().journal.as_deref(), Some("tac"));
        assert_eq!(load_config().login_for("css.paperplaza.net").as_deref(), Some("12345"));
        assert!(std::fs::read_to_string(dir.join("templates.json")).unwrap().contains("C. B."));
        assert!(std::fs::read_to_string(backup.join("config.json")).unwrap().contains("auto"));

        assert!(import_settings(&serde_json::json!({"journal": "tac"})).is_err(), "not an export");
        // An older config.json (without the preferences) still reads, with the defaults.
        let old: Config = serde_json::from_str(r#"{"login_id":"1","journal":null,"role_label":null}"#).unwrap();
        assert_eq!((old.automation.every_minutes, old.notify.problems, old.invite_defaults.at_once, old.message_defaults.copy_me), (30, true, 3, true));
        let mut bad = doc.clone();
        bad["files"]["../evil.json"] = serde_json::json!({});
        assert!(import_settings(&bad).is_err(), "only the settings files");
        let _ = std::fs::remove_dir_all(dir);
    }
}
