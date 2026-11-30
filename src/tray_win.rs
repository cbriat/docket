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

/// A request to the page's own API, as the page makes it.
fn api(url: &str, name: &str, body: Value) -> Result<Value> {
    let (base, token) = url.split_once("/?t=").context("bad local address")?;
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(600)).build()?;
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

pub fn run(trace: Option<PathBuf>, background: bool) -> Result<()> {
    if let Some(url) = running_url() {
        if !background {
            open(&url);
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
                    open(&url);
                }
            }
            Event::UserEvent(UserEvent::Tray(_)) => {}
            Event::UserEvent(UserEvent::Refresh) => {
                status.set_text(status_line());
                pause.set_checked(creds::load_config().automation.paused);
            }
            Event::UserEvent(UserEvent::Menu(e)) => match e.id().as_ref() {
                "open" => open(&url),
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
