//! Docket on Windows: a background program with an icon near the clock (the
//! notification area). The interface is the browser page of `ui`; the icon
//! opens it, shows the automation status and quits. Starting docket.exe again
//! opens the browser on the copy already running.

use crate::{creds, scheduler, ui};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

enum UserEvent {
    Menu(MenuEvent),
    Tray(TrayIconEvent),
    /// Time to read the status again for the menu.
    Refresh,
}

/// Where the running copy writes its address, so a second start can find it.
fn lock_path() -> PathBuf {
    creds::config_dir().join("running.json")
}

/// The address of a copy of Docket already running, if it answers.
fn running_url() -> Option<String> {
    let v: Value = serde_json::from_slice(&std::fs::read(lock_path()).ok()?).ok()?;
    let url = v["url"].as_str()?.to_string();
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(3)).build().ok()?;
    let page = client.get(&url).send().ok()?.text().ok()?;
    page.contains("<title>Docket</title>").then_some(url)
}

/// Open the page in the default browser.
fn open(url: &str) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe").raw_arg(format!("\"{url}\"")).spawn();
}

/// Whether a window title is the Docket page's: "Docket - Google Chrome",
/// "Docket — Mozilla Firefox", "Docket and 2 more pages - Microsoft Edge"…
/// (a tab that stepped aside is titled "Moved — Docket").
fn docket_title(title: &str) -> bool {
    title.strip_prefix("Docket").is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

/// Whether a program is a web browser, from its file name.
fn browser_exe(path: &str) -> bool {
    const BROWSERS: [&str; 13] = [
        "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe", "chromium.exe",
        "arc.exe", "librewolf.exe", "waterfox.exe", "floorp.exe", "zen.exe", "thorium.exe",
    ];
    let name = path.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase();
    BROWSERS.contains(&name.as_str())
}

/// Bring forward the browser window showing Docket (its tab must be the one
/// shown in that window). False when there is none, or Windows refuses.
fn focus_browser_tab() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    use windows_sys::core::BOOL;

    unsafe fn exe_of(hwnd: HWND) -> String {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) };
        unsafe { CloseHandle(h) };
        if ok == 0 { String::new() } else { String::from_utf16_lossy(&buf[..len as usize]) }
    }
    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        if !docket_title(&String::from_utf16_lossy(&buf[..n.max(0) as usize])) || !browser_exe(&unsafe { exe_of(hwnd) }) {
            return 1;
        }
        unsafe { *(found as *mut HWND) = hwnd };
        0
    }

    let mut found: HWND = std::ptr::null_mut();
    unsafe {
        EnumWindows(Some(each), &mut found as *mut HWND as LPARAM);
        if found.is_null() {
            return false;
        }
        if IsIconic(found) != 0 {
            ShowWindow(found, SW_RESTORE);
        }
        SetForegroundWindow(found) != 0
    }
}

/// Show Docket: bring its open tab forward if a page is open, else open one.
fn show(url: &str, page_open: bool) {
    if !(page_open && focus_browser_tab()) {
        open(url);
    }
}

/// A request to the page's own API, as the page makes it.
fn api(url: &str, name: &str, body: Value) -> Result<Value> {
    api_within(url, name, body, Duration::from_secs(600))
}

fn api_within(url: &str, name: &str, body: Value, timeout: Duration) -> Result<Value> {
    let (base, token) = url.split_once("/?t=").context("bad local address")?;
    let client = reqwest::blocking::Client::builder().timeout(timeout).build()?;
    let text = client
        .post(format!("{base}/api/{name}"))
        .header("X-Docket-Token", token)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()?
        .text()?;
    let v: Value = serde_json::from_str(&text)?;
    if v["ok"] != json!(true) {
        anyhow::bail!("{}", v["error"].as_str().unwrap_or("request failed"));
    }
    Ok(v)
}

/// Settings → Accounts → automatic login: log in with the saved password and
/// open the last journal and role, as the page does when it opens, so the
/// automatic invitations and site notes run without a browser window.
fn auto_login(url: &str) -> Result<()> {
    let s = api(url, "state", json!({}))?;
    if s["logged_in"] == json!(true) || s["auto_login"] != json!(true) || s["has_saved_password"] != json!(true) {
        return Ok(());
    }
    let s = api(url, "login", json!({"site": s["site"], "login_id": s["login_id"], "password": "", "viewer": s["saved_viewer"]}))?;
    let Some(journal) = s["saved_journal"].as_str().filter(|j| !j.is_empty()) else { return Ok(()) };
    let s = api(url, "journal", json!({"code": journal}))?;
    let roles = s["roles"].as_array().cloned().unwrap_or_default();
    let saved = s["saved_role"].as_str().unwrap_or("");
    let pick = roles.iter().find(|r| r["label"] == saved).or(if roles.len() == 1 { roles.first() } else { None });
    if let Some(r) = pick {
        api(url, "role", json!({"command": r["command"]}))?;
    }
    Ok(())
}

/// The first line of the menu: what automation is doing.
fn status_line() -> String {
    let cfg = creds::load_config();
    let active = scheduler::Store::load().schedules.iter().filter(|s| s.state == scheduler::State::Active).count();
    let inv = match active {
        0 => "no automatic invitations".to_string(),
        1 => "1 automatic invitation active".to_string(),
        n => format!("{n} automatic invitations active"),
    };
    if cfg.automation.paused { format!("Automation paused · {inv}") } else { format!("Docket · {inv}") }
}

/// A page that said it was there this recently is still open (pages say so
/// every minute; a browser slows that down in background tabs).
const PAGE_OPEN: Duration = Duration::from_secs(180);

pub fn run(trace: Option<PathBuf>, background: bool) -> Result<()> {
    if let Some(url) = running_url() {
        if !background {
            // Started again: this program was just started by the user, so
            // Windows lets it bring the browser forward. A busy copy (reading
            // PaperPlaza) answers late; its page is surely open then.
            let page_open = api_within(&url, "page_seen", json!({}), Duration::from_secs(5)).map(|v| v["seen"] == json!(true)).unwrap_or(true);
            show(&url, page_open);
        }
        return Ok(());
    }
    let url = ui::start(trace)?;
    std::fs::create_dir_all(creds::config_dir())?;
    std::fs::write(lock_path(), serde_json::to_vec(&json!({"url": url, "pid": std::process::id()}))?)?;
    {
        let url = url.clone();
        std::thread::spawn(move || {
            if let Err(e) = auto_login(&url) {
                crate::activity::add("", "", "", "problem", "", &format!("automatic login failed: {e:#}"), false);
            }
        });
    }
    if !background {
        open(&url);
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let p = proxy.clone();
    MenuEvent::set_event_handler(Some(move |e| {
        let _ = p.send_event(UserEvent::Menu(e));
    }));
    let p = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |e| {
        let _ = p.send_event(UserEvent::Tray(e));
    }));
    let p = proxy.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(30));
        if p.send_event(UserEvent::Refresh).is_err() {
            break;
        }
    });

    let status = MenuItem::with_id("status", status_line(), false, None);
    let open_item = MenuItem::with_id("open", "Open Docket", true, None);
    let pause = CheckMenuItem::with_id("pause", "Pause All Automation", true, creds::load_config().automation.paused, None);
    let quit = MenuItem::with_id("quit", "Quit Docket", true, None);
    let menu = Menu::new();
    menu.append_items(&[&status, &PredefinedMenuItem::separator(), &open_item, &pause, &PredefinedMenuItem::separator(), &quit])?;
    let icon = Icon::from_rgba(include_bytes!("../assets/icon/tray.rgba").to_vec(), 32, 32)?;
    let mut tray = None;
    let mut last_open: Option<Instant> = None;

    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        match event {
            // The icon can only be made once the event loop runs.
            Event::NewEvents(StartCause::Init) => {
                match TrayIconBuilder::new()
                    .with_icon(icon.clone())
                    .with_tooltip("Docket — click to open")
                    .with_menu(Box::new(menu.clone()))
                    .with_menu_on_left_click(false)
                    .build()
                {
                    Ok(t) => tray = Some(t),
                    Err(e) => crate::activity::add("", "", "", "problem", "", &format!("cannot show the icon near the clock: {e:#}"), false),
                }
            }
            // A left click opens Docket (once, even for a double click).
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. })) => {
                if last_open.is_none_or(|t| t.elapsed() > Duration::from_millis(1500)) {
                    last_open = Some(Instant::now());
                    show(&url, ui::page_seen_within(PAGE_OPEN));
                }
            }
            Event::UserEvent(UserEvent::Tray(_)) => {}
            Event::UserEvent(UserEvent::Refresh) => {
                status.set_text(status_line());
                pause.set_checked(creds::load_config().automation.paused);
            }
            Event::UserEvent(UserEvent::Menu(e)) => match e.id().as_ref() {
                "open" => show(&url, ui::page_seen_within(PAGE_OPEN)),
                "pause" => {
                    let mut cfg = creds::load_config();
                    cfg.automation.paused = !cfg.automation.paused;
                    let _ = creds::save_config(&cfg);
                    pause.set_checked(cfg.automation.paused);
                    status.set_text(status_line());
                }
                "quit" => {
                    let _ = std::fs::remove_file(lock_path());
                    drop(tray.take());
                    *flow = ControlFlow::Exit;
                }
                _ => {}
            },
            _ => {}
        }
    });
}
