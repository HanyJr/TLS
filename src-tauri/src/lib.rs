//! TLS (Tapline Sniper): LeadSniper.ahk (v2.1, fast mode) as an app.
//!
//! On / off: Alt + S while Chrome is the active window (or the On button). A small note shows
//!           bottom-left of Chrome for 1.5 s: "TLS on" / "TLS off".
//! Check:    Alt + Shift + S shows what the app can see (or the Check button).
//!
//! When the "New leads" button turns yellow: one click, a short 250–400 ms wait, then Confirm
//! (or Enter). Never more than once every 3 seconds. The button is found once, then only its
//! colour is watched (every ~20 ms). Every attempt is timed in LeadSniper.log.
//! "Please add at least one PQ" / "lead limit reached" turn the sniper off. When a lead is
//! assigned to you, "Take lead request" is pressed once. Pop-ups are left visible.

mod rules;
mod win;

use rules::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_opener::OpenerExt;

// ---------- settings (same numbers as LeadSniper.ahk) ----------
const GAP_MS: u64 = 3000; // at most one click + Confirm every 3 seconds
const ENTER_AFTER: (u32, u32) = (250, 400); // wait after the click before Confirm / Enter
// keep looking for the "Are you sure…?" box this long (a Mac reads pages more slowly)
const CONFIRM_WAIT: u64 = if cfg!(target_os = "macos") { 3000 } else { 2000 };
const CONFIRM_POLL: u64 = 20; // look for Confirm this often (ms)
const TAKE_REQUEST: (u32, u32) = (200, 600); // "Take lead request" this many ms after a win
const TAKE_RETRY: u64 = 5000; // keep trying "Take lead request" this long
const CHECK_MS: u64 = 20; // how often to look at the button colour
const REVALIDATE_MS: u64 = 1000; // how often to re-check the button position and page address
const TOAST_MS: u64 = 250; // how often to read pop-ups
const SHOW_MS: u64 = 1500; // how long the on/off note stays
const LOG_NAME: &str = "LeadSniper.log";

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    /// No 250–400 ms wait before Confirm: press it the moment it shows up.
    fastest: bool,
    /// Reply + to RingCentral notifications that say "Request" / "Req".
    rc: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Settings { fastest: false, rc: false }
    }
}
const LEAD_BUTTON: &str = "New leads";

enum Cmd {
    Hot(win::Hot),
    Toggle,
    Check,
}

struct Shared {
    dir: PathBuf,
    settings: Mutex<Settings>,
    active: AtomicBool,
    pill_gen: AtomicU64,
    tx: Mutex<Option<Sender<Cmd>>>,
    tray_item: Mutex<Option<MenuItem<tauri::Wry>>>,
}

fn now_stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

fn rand_between(a: u32, b: u32) -> u32 {
    // Random(a, b) — inclusive. Seeded from the precise clock.
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(7);
    let mut x = n ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    a + (x % (b - a + 1) as u64) as u32
}

fn ms(d: Duration) -> u128 {
    d.as_millis()
}

// ---------- log ----------

fn log(app: &AppHandle, text: &str) {
    let line = format!("{}  {}", now_stamp(), text);
    let sh = app.state::<Arc<Shared>>();
    let _ = std::fs::create_dir_all(&sh.dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(sh.dir.join(LOG_NAME)) {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
    let _ = app.emit("log", line);
}

// ---------- the sniper (one thread, like the AHK timers) ----------

struct Take {
    at: Instant,
    deadline: Option<Instant>,
}

struct Sniper {
    app: AppHandle,
    u: win::Uia,
    active: bool,
    last_shot: Option<Instant>,
    chrome: isize, // the Chrome window the sniper is locked to
    handled: HashSet<String>,
    seen_toasts: HashMap<String, Instant>,
    stale_stop: bool,
    class_works: bool,
    takes: Vec<Take>,
    // cached page / button (so each check is just one pixel read)
    c_doc: Option<win::El>,
    c_btn: Option<win::El>,
    c_rect: (i32, i32, i32, i32),
    c_x: i32,
    c_y: i32,
    c_title: String,
    c_allowed: bool,
    c_checked: Option<Instant>,
    last_toast: Instant,
    rx: Option<Receiver<Cmd>>,
    pending: Vec<Cmd>,
}

impl Sniper {
    fn button_name(&self) -> String {
        LEAD_BUTTON.into()
    }

    fn fastest(&self) -> bool {
        self.app.state::<Arc<Shared>>().settings.lock().unwrap().fastest
    }

    fn since_shot(&self) -> u64 {
        self.last_shot.map(|t| t.elapsed().as_millis() as u64).unwrap_or(u64::MAX)
    }

    // ----- on / off -----
    fn toggle(&mut self, hwnd: isize) {
        if !self.active {
            self.chrome = hwnd; // lock to this Chrome window
        }
        self.set_active(!self.active, "");
    }

    fn set_active(&mut self, on: bool, reason: &str) {
        if on == self.active {
            return;
        }
        if on && !win::exists(self.chrome) {
            let _ = self.app.emit("note", "Open the leads page in Chrome first, then press Alt + S there.");
            return;
        }
        self.active = on;
        if on {
            win::wake(self.chrome);
            self.reset_cache();
            if let Some(doc) = self.get_doc(0) {
                let texts = self.toast_texts(&doc);
                if !stop_visible(&texts) {
                    self.stale_stop = false;
                }
            } else {
                self.stale_stop = false;
            }
        }
        let sh = self.app.state::<Arc<Shared>>();
        sh.active.store(on, Ordering::SeqCst);
        tray_state(&self.app, on);
        log(&self.app, &format!("--- turned {}{}", if on { "ON" } else { "OFF" }, if reason.is_empty() { String::new() } else { format!(" ({reason})") }));
        notify(&self.app, on, self.chrome);
        let _ = self.app.emit("state", State { active: on, window: if on { win::title(self.chrome) } else { String::new() } });
    }

    // ----- reading the Chrome page -----
    fn get_doc(&self, hwnd: isize) -> Option<win::El> {
        let h = if hwnd != 0 { hwnd } else { self.chrome };
        if h == 0 || !win::exists(h) {
            return None;
        }
        self.u.doc(h)
    }

    fn on_allowed_page(&self, doc: &win::El) -> bool {
        allowed_url(&self.u.url(doc)) // if the URL can't be read, don't block
    }

    fn find_lead_button(&self, doc: &win::El) -> Option<win::El> {
        self.u.button(doc, &self.button_name(), true)
    }

    fn reset_cache(&mut self) {
        self.c_doc = None;
        self.c_btn = None;
        self.c_rect = (0, 0, 0, 0);
        self.c_checked = None;
    }

    /// false if the button's position couldn't be read (an error in the AHK version)
    fn set_button(&mut self, btn: win::El) -> bool {
        let Some(r) = win::rect(&btn) else {
            self.c_btn = None;
            return false;
        };
        if r.2 - r.0 < 10 {
            self.c_btn = None;
            return true;
        }
        self.c_rect = r;
        self.c_x = r.0 + 4; // just inside the left edge, off the text
        self.c_y = r.1 + (r.3 - r.1) / 2;
        self.c_btn = Some(btn);
        true
    }

    /// Slow path: find the page and the button again (only when needed)
    fn refresh(&mut self) {
        self.reset_cache();
        self.c_checked = Some(Instant::now());
        self.c_title = win::title(self.chrome);
        let Some(doc) = self.get_doc(0) else { return };
        self.c_allowed = self.on_allowed_page(&doc);
        if self.c_allowed {
            if let Some(btn) = self.find_lead_button(&doc) {
                self.set_button(btn);
            }
        }
        self.c_doc = Some(doc);
    }

    /// Cheap check once a second: page address + button position
    fn revalidate(&mut self) {
        self.c_checked = Some(Instant::now());
        if let (Some(btn), Some(doc)) = (self.c_btn.clone(), self.c_doc.as_ref()) {
            self.c_allowed = self.on_allowed_page(doc);
            if self.set_button(btn) && self.c_btn.is_some() {
                return;
            }
        }
        self.refresh();
    }

    // ----- main loop: every ~20 ms, just one pixel read -----
    fn lead_tick(&mut self) {
        if !self.active || self.since_shot() < GAP_MS {
            return;
        }
        if !win::exists(self.chrome) {
            // Chrome window closed
            self.set_active(false, "Chrome window closed");
            return;
        }
        if win::minimized(self.chrome) {
            return; // minimized: nothing to see
        }
        if win::title(self.chrome) != self.c_title {
            self.reset_cache(); // page or tab changed
        }
        if self.c_checked.map(|t| t.elapsed() > Duration::from_millis(REVALIDATE_MS)).unwrap_or(true) {
            self.revalidate();
        }
        let Some(btn) = self.c_btn.clone() else { return };
        if !self.c_allowed {
            return;
        }
        if !win::point_is(self.chrome, self.c_x, self.c_y) {
            return;
        }
        let seen = Instant::now();
        let Some(c) = win::pixel(self.c_x, self.c_y) else { return };
        if !is_yellow(c) {
            return;
        }
        // Looks ready. One quick check that the button hasn't moved, then fire.
        match win::rect(&btn) {
            None => {
                self.reset_cache();
                return;
            }
            Some(r) if r != self.c_rect => {
                self.set_button(btn); // moved: re-aim, try again next tick
                return;
            }
            _ => {}
        }
        let Some(doc) = self.c_doc.clone() else { return };
        self.shoot(&btn, &doc, seen, c);
    }

    // ----- taking a lead -----
    fn find_confirm(&self, doc: &win::El) -> Option<win::El> {
        self.u.button_last(doc, "Confirm").filter(win::usable) // fast exact-name search
    }

    /// While waiting for the box: the quick look around the middle of the page every time,
    /// the whole page only every 6th time (on a Mac reading the whole page is slow).
    fn find_confirm_quick(&self, doc: &win::El, round: u32) -> Option<win::El> {
        if let Some(b) = self.u.button_near(doc, "Confirm").filter(win::usable) {
            return Some(b);
        }
        if !cfg!(target_os = "macos") || round % 6 == 0 {
            return self.find_confirm(doc);
        }
        None
    }

    fn press_enter(&self) {
        // A real Enter key. Only sent straight to Chrome so it never lands in another app.
        if win::foreground() == self.chrome {
            win::send_enter();
        } else {
            win::post_enter(self.chrome);
        }
    }

    fn confirm_box(&mut self, doc: &win::El, btn: &win::El) -> String {
        let start = Instant::now();
        let deadline = start + Duration::from_millis(CONFIRM_WAIT);
        let mut round = 0u32;
        let mut real_clicked = false;
        while self.active && Instant::now() < deadline {
            round += 1;
            // Mac: no box after 0.8 s -> the click may have missed; try once more (background press)
            if cfg!(target_os = "macos") && !real_clicked && start.elapsed() >= Duration::from_millis(800) {
                real_clicked = true;
                let _ = win::click(btn);
            }
            if let Some(ok) = self.find_confirm_quick(doc, round) {
                let pressed = if cfg!(target_os = "macos") { win::real_click(&ok).or_else(|_| win::click(&ok)) } else { win::click(&ok) };
                if pressed.is_ok() {
                    return format!("Confirm pressed {} ms after the wait{}", ms(start.elapsed()), if real_clicked { " (after a second press)" } else { "" });
                }
            }
            self.poll_keys();
            thread::sleep(Duration::from_millis(if self.fastest() { 5 } else { CONFIRM_POLL }));
        }
        if self.active {
            self.press_enter();
            let names = self.u.button_names(doc);
            return format!(
                "Confirm not found in {} s, Enter sent{} | buttons on the page: {}",
                CONFIRM_WAIT / 1000,
                if real_clicked { " (pressed twice)" } else { "" },
                if names.is_empty() { "none readable".into() } else { names.join(" | ") }
            );
        }
        "stopped before Confirm".into()
    }

    fn shoot(&mut self, btn: &win::El, doc: &win::El, seen: Instant, color: u32) {
        if !self.active {
            return;
        }
        self.last_shot = Some(Instant::now());
        // Mac: Chrome (159+) says yes to a background press on a web page button but doesn't click it,
        // so a real click there (the cursor goes straight back). TLS already checked Chrome is on top.
        let clicked = if cfg!(target_os = "macos") { win::real_click(btn).or_else(|_| win::click(btn)) } else { win::click(btn) };
        let t1 = seen.elapsed();
        if let Err(e) = clicked {
            log(&self.app, &format!("click failed: {e}"));
            self.reset_cache();
            return;
        }
        // Fastest: Confirm right away. Otherwise the original 250–400 ms wait
        let wait = if self.fastest() { 0 } else { rand_between(ENTER_AFTER.0, ENTER_AFTER.1) };
        if wait > 0 {
            self.sleep_keys(wait as u64);
        }
        let how = self.confirm_box(doc, btn);
        let t2 = seen.elapsed();
        log(&self.app, &format!("SHOT  yellow seen -> clicked in {} ms | waited {} ms | {} | total {} ms (colour {:06X})", ms(t1), wait, how, ms(t2), color));
    }

    // ----- pop-ups (only while on; left visible) -----

    /// Reads the text of all pop-ups by their class name (fast). If Chrome doesn't show class
    /// names, falls back to a slower text search, but only in the few seconds after a click.
    fn toast_texts(&mut self, doc: &win::El) -> Vec<String> {
        let out = self.u.texts_by_class(doc, "v-toast__text");
        if !out.is_empty() {
            self.class_works = true;
            return out;
        }
        if !self.class_works && self.since_shot() < 5000 {
            return self.u.texts_by_name(doc, TOAST_PARTS).into_iter().filter(|t| lead_number(t).is_some() || is_stop(t)).collect();
        }
        out
    }

    fn toast_tick(&mut self) {
        if !self.active {
            return;
        }
        let doc = match self.c_doc.clone().or_else(|| self.get_doc(0)) {
            Some(d) => d,
            None => return,
        };
        let texts = self.toast_texts(&doc);
        for text in &texts {
            // "New lead #1234 was assigned to you" -> press "Take lead request" once per lead
            if let Some(n) = lead_number(text) {
                if self.handled.insert(n.clone()) {
                    log(&self.app, &format!("WON lead #{n}"));
                    self.takes.push(Take { at: Instant::now() + Duration::from_millis(rand_between(TAKE_REQUEST.0, TAKE_REQUEST.1) as u64), deadline: None });
                }
            } else if !self.seen_toasts.contains_key(text) {
                self.seen_toasts.insert(text.clone(), Instant::now());
                log(&self.app, &format!("message: {text}")); // e.g. "already taken" -> tells us why a try failed
            }
        }
        // forget old messages after a minute
        self.seen_toasts.retain(|_, t| t.elapsed() < Duration::from_secs(60));

        // No lead can be taken right now -> switch off
        if stop_visible(&texts) {
            if !self.stale_stop {
                self.stale_stop = true;
                self.set_active(false, "stop message");
            }
        } else {
            self.stale_stop = false;
        }
    }

    /// "Take lead request": runs on its own timer, even after the sniper turned off.
    fn take_tick(&mut self) {
        let now = Instant::now();
        let mut keep = Vec::new();
        for mut t in std::mem::take(&mut self.takes) {
            if t.at > now {
                keep.push(t);
                continue;
            }
            let deadline = *t.deadline.get_or_insert(now + Duration::from_millis(TAKE_RETRY));
            let pressed = self
                .get_doc(0)
                .and_then(|doc| self.u.button(&doc, "Take lead request", true))
                .filter(win::enabled)
                .map(|b| (if cfg!(target_os = "macos") { win::real_click(&b).or_else(|_| win::click(&b)) } else { win::click(&b) }).is_ok())
                .unwrap_or(false);
            if pressed {
                log(&self.app, "Take lead request pressed");
            } else if Instant::now() < deadline {
                t.at = Instant::now() + Duration::from_millis(100);
                keep.push(t);
            }
        }
        self.takes = keep;
    }

    // ----- check (Alt + Shift + S) -----
    fn diagnose(&mut self, hwnd: isize) {
        let hwnd = if hwnd != 0 { hwnd } else { win::front_chrome() };
        let log_path = self.app.state::<Arc<Shared>>().dir.join(LOG_NAME).display().to_string();
        let out = |lines: Vec<String>| {
            show_main(&self.app);
            let _ = self.app.emit("check", lines);
        };
        if hwnd == 0 {
            return out(vec!["Can't find a Chrome window. Open the leads page in Chrome.".into()]);
        }
        win::wake(hwnd);
        thread::sleep(Duration::from_millis(300));
        let Some(doc) = self.get_doc(hwnd) else {
            return out(vec!["Can't read this Chrome page yet. Wait a second and try again.".into()]);
        };
        let url = self.u.url(&doc);
        let name = self.button_name();
        let mut btn_info = "not found".to_string();
        if let Some(btn) = self.find_lead_button(&doc) {
            let r = win::rect(&btn).unwrap_or((0, 0, 0, 0));
            let c = if r.2 - r.0 >= 10 { win::pixel(r.0 + 4, r.1 + (r.3 - r.1) / 2) } else { None };
            let (px, py) = (r.0 + 4, r.1 + (r.3 - r.1) / 2);
            btn_info = format!(
                "found  |  name: {}  |  at {},{}  |  colour: {}  |  {}  |  Chrome on top there: {}  |  screen readable: {}",
                win::name(&btn),
                px,
                py,
                c.map(|c| format!("{c:06X}")).unwrap_or("?".into()),
                if c.map(is_yellow).unwrap_or(false) { "READY (yellow)" } else { "not ready (grey)" },
                if win::point_is(hwnd, px, py) { "yes" } else { "NO" },
                if win::can_see_screen() { "yes" } else { "NO" }
            );
        }
        let t0 = Instant::now();
        let conf = self.find_confirm(&doc).is_some();
        let took = ms(t0.elapsed());
        let take = self.u.button(&doc, "Take lead request", true).is_some();
        out(vec![
            format!("Page: {}", if url.is_empty() { "(couldn't read the address)".into() } else { url.clone() }),
            format!("Allowed page: {}", if allowed_url(&url) { "yes" } else { "no" }),
            format!("Sniper: {}", if self.active { "on" } else { "off" }),
            String::new(),
            format!("'{name}' button: {btn_info}"),
            format!("'Take lead request' button: {}", if take { "found" } else { "not found" }),
            format!("Confirm box: {}  (search took {took} ms)", if conf { "found" } else { "not on screen" }),
            String::new(),
            format!("Log file: {log_path}"),
        ]);
    }

    // ----- keys and buttons -----
    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Hot(win::Hot::Toggle(h)) => self.toggle(h),
            Cmd::Hot(win::Hot::Check(h)) => self.diagnose(h),
            Cmd::Toggle => {
                let h = if self.active { self.chrome } else { win::front_chrome() };
                self.toggle(h);
            }
            Cmd::Check => self.diagnose(0),
        }
    }

    /// Alt+S can switch the sniper off while it waits (like an AHK hotkey interrupting).
    fn poll_keys(&mut self) {
        let rx = self.rx_take();
        if let Some(rx) = rx.as_ref() {
            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    Cmd::Hot(win::Hot::Toggle(_)) | Cmd::Toggle if self.active => self.set_active(false, ""),
                    other => self.pending.push(other),
                }
            }
        }
        self.rx_put(rx);
    }

    fn sleep_keys(&mut self, total: u64) {
        let end = Instant::now() + Duration::from_millis(total);
        while Instant::now() < end {
            self.poll_keys();
            thread::sleep(end.saturating_duration_since(Instant::now()).min(Duration::from_millis(10)));
        }
    }
}

// The receiver lives next to the sniper so poll_keys can reach it while a shot is in progress.
impl Sniper {
    fn rx_take(&mut self) -> Option<Receiver<Cmd>> {
        self.rx.take()
    }
    fn rx_put(&mut self, rx: Option<Receiver<Cmd>>) {
        self.rx = rx;
    }
}

#[derive(Clone, Serialize)]
struct State {
    active: bool,
    window: String,
}

// ---------------------------------------------------------------- update from inside the app

/// Files TLS downloads itself don't get Windows' "came from another computer" block
/// (or the Mac quarantine), so updates install without Unblock / Open Anyway.
const UPDATE_WIN: &str = "https://github.com/HanyJr/TLS/releases/latest/download/TLS-Setup.exe";
const UPDATE_MAC: &str = "https://github.com/HanyJr/TLS/releases/latest/download/TLS-Mac.dmg";

static UPDATING: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Serialize)]
struct UpdStage {
    stage: &'static str, // "download" | "install" | "error"
    text: String,
}

fn upd(app: &AppHandle, stage: &'static str, text: impl Into<String>) {
    let _ = app.emit("update-stage", UpdStage { stage, text: text.into() });
}

#[cfg(target_os = "windows")]
fn download_to(url: &str, path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::System::Com::Urlmon::URLDownloadToFileW;
    let w = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let u = w(std::ffi::OsStr::new(url));
    let p = w(path.as_os_str());
    let _ = std::fs::remove_file(path);
    // Windows' own downloader: uses the computer's proxy settings, like the browser
    let hr = unsafe {
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        URLDownloadToFileW(std::ptr::null_mut(), u.as_ptr(), p.as_ptr(), 0, std::ptr::null_mut())
    };
    if hr != 0 {
        return Err(format!("Download failed (code {:#X})", hr as u32));
    }
    // make sure no "came from another computer" mark is left on it
    let _ = std::fs::remove_file(format!("{}:Zone.Identifier", path.display()));
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn download_to(url: &str, path: &std::path::Path) -> Result<(), String> {
    let out = std::process::Command::new("curl")
        .args(["-fsSL", "--retry", "2", "--connect-timeout", "20", "-o"])
        .arg(path)
        .arg(url)
        .output()
        .map_err(|e| format!("Download failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("Download failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

fn do_update(app: &AppHandle, version: &str) -> Result<(), String> {
    let dir = std::env::temp_dir().join("tls-update");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let label = if version.is_empty() { "the new version".to_string() } else { format!("TLS {version}") };
    upd(app, "download", format!("Downloading {label}..."));
    if cfg!(target_os = "windows") {
        let path = dir.join("TLS-Setup.exe");
        download_to(UPDATE_WIN, &path)?;
        let head = std::fs::read(&path).map_err(|e| e.to_string())?;
        if head.len() < 1_000_000 || !head.starts_with(b"MZ") {
            return Err("The download didn't finish properly. Try again.".into());
        }
        upd(app, "install", format!("Installing {label}. TLS closes and opens again by itself."));
        // /P: progress bar only, /UPDATE: keep everything, /R: open TLS again when done
        std::process::Command::new(&path).args(["/P", "/UPDATE", "/R"]).spawn().map_err(|e| format!("Couldn't start the installer: {e}"))?;
        thread::sleep(Duration::from_millis(700));
        app.exit(0);
        Ok(())
    } else if cfg!(target_os = "macos") {
        let dmg = dir.join("TLS-Mac.dmg");
        download_to(UPDATE_MAC, &dmg)?;
        // the running app bundle: .../TLS.app/Contents/MacOS/tls
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let bundle = exe.ancestors().nth(3).filter(|p| p.extension().map(|e| e == "app").unwrap_or(false)).ok_or("TLS isn't running from an app bundle")?.to_path_buf();
        let mnt = dir.join("mnt");
        let _ = std::process::Command::new("hdiutil").arg("detach").arg(&mnt).args(["-force", "-quiet"]).status();
        let ok = std::process::Command::new("hdiutil").arg("attach").arg(&dmg).args(["-nobrowse", "-quiet", "-noautoopen", "-mountpoint"]).arg(&mnt).status().map(|s| s.success()).unwrap_or(false);
        if !ok {
            return Err("Couldn't open the downloaded disk image".into());
        }
        let new_app = std::fs::read_dir(&mnt).map_err(|e| e.to_string())?.flatten().map(|e| e.path()).find(|p| p.extension().map(|e| e == "app").unwrap_or(false)).ok_or("No app found in the download")?;
        upd(app, "install", format!("Installing {label}. TLS closes and opens again by itself."));
        let q = |p: &std::path::Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
        let script = format!(
            "sleep 1; rm -rf {b}.old; mv {b} {b}.old && ditto {n} {b} && rm -rf {b}.old || mv {b}.old {b}; hdiutil detach {m} -quiet; xattr -dr com.apple.quarantine {b} 2>/dev/null; open {b}",
            b = q(&bundle),
            n = q(&new_app),
            m = q(&mnt)
        );
        std::process::Command::new("/bin/sh").args(["-c", &script]).spawn().map_err(|e| e.to_string())?;
        thread::sleep(Duration::from_millis(300));
        app.exit(0);
        Ok(())
    } else {
        Err("Updating from inside the app works on Windows and Mac".into())
    }
}

#[tauri::command]
async fn install_update(app: AppHandle, version: String) -> Result<(), String> {
    if UPDATING.swap(true, Ordering::SeqCst) {
        return Err("Already updating".into());
    }
    let app2 = app.clone();
    let r = tauri::async_runtime::spawn_blocking(move || do_update(&app2, &version)).await.map_err(|e| e.to_string()).and_then(|r| r);
    UPDATING.store(false, Ordering::SeqCst);
    if let Err(e) = &r {
        upd(&app, "error", e.clone());
    }
    r
}


const VERSION_URL: &str = "https://hanyjr.github.io/TLS/version.json";

fn newer(a: &str, b: &str) -> bool {
    let p = |s: &str| s.trim_start_matches('v').split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (x, y) = (p(a), p(b));
    for i in 0..3 {
        let (m, n) = (x.get(i).copied().unwrap_or(0), y.get(i).copied().unwrap_or(0));
        if m != n {
            return m > n;
        }
    }
    false
}

/// The newest version on the website, or None if it couldn't be read.
fn latest_version() -> Option<String> {
    let dir = std::env::temp_dir().join("tls-update");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("version.json");
    // a new address every time, so Windows never answers from its cache
    download_to(&format!("{VERSION_URL}?t={}", chrono::Local::now().timestamp_millis()), &path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
    v.get("version")?.as_str().map(|s| s.to_string())
}

#[derive(Clone, Serialize)]
struct UpdateInfo {
    available: bool,
    version: String,
    current: String,
}

fn check_now(app: &AppHandle) -> Option<UpdateInfo> {
    let current = app.package_info().version.to_string();
    let latest = latest_version()?;
    let info = UpdateInfo { available: newer(&latest, &current), version: latest, current };
    let _ = app.emit("update", info.clone());
    Some(info)
}

/// "Check for updates": asks the website right away.
#[tauri::command]
async fn check_update(app: AppHandle) -> Result<UpdateInfo, String> {
    tauri::async_runtime::spawn_blocking(move || check_now(&app)).await.map_err(|e| e.to_string())?.ok_or("Couldn't reach the website. Check the internet connection.".into())
}

/// A quiet check a few seconds after start and every 3 hours.
fn update_checks(app: AppHandle) {
    thread::sleep(Duration::from_secs(8));
    loop {
        let _ = check_now(&app);
        thread::sleep(Duration::from_secs(3 * 3600));
    }
}

// ---------- RingCentral: reply + to requests ----------

/// Watches RingCentral notifications. A request -> click it (opens that chat) -> + and Enter.
/// What the two RC watchers share, so a request is answered once, by whichever saw it first.
struct RcGate {
    busy: Mutex<()>,                // one reply at a time
    last: Mutex<Option<Instant>>,   // when the last + went out
    replies: AtomicU64,             // count of replies, so each watcher notices the other's
}

impl RcGate {
    fn gap_ok(&self) -> bool {
        self.last.lock().unwrap().map(|t| t.elapsed() > Duration::from_secs(2)).unwrap_or(true)
    }
    fn done(&self) {
        *self.last.lock().unwrap() = Some(Instant::now());
        self.replies.fetch_add(1, Ordering::SeqCst);
    }
}

fn uia_for_rc() -> win::Uia {
    loop {
        match win::Uia::new() {
            Ok(u) => return u,
            Err(_) => thread::sleep(Duration::from_secs(2)),
        }
    }
}

fn run_rc(app: AppHandle) {
    let gate = Arc::new(RcGate { busy: Mutex::new(()), last: Mutex::new(None), replies: AtomicU64::new(0) });
    // The RingCentral-window backup (run_rc_window) stays off: it can't confirm which chat a
    // "request" belongs to, and a "+" must never go to a client. Notifications only.
    run_rc_notes(app, gate);
}

/// Main way: the request notification. Checked about every 15 ms.
fn run_rc_notes(app: AppHandle, gate: Arc<RcGate>) {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    let u = uia_for_rc();
    // after a reply, wait until no request notification is showing, then take the next one
    // (same text or not: every request says "request")
    let mut armed = true;
    let mut last_note: Option<(String, (i32, i32))> = None; // the notification answered last
    let mut noticed: HashMap<String, Instant> = HashMap::new(); // notifications written to the log
    let mut seen_replies = 0u64;
    let mut was_on = false;
    loop {
        let on = sh.settings.lock().unwrap().rc;
        if on != was_on {
            was_on = on;
            armed = true;
            log(&app, if on { "--- RC replies ON" } else { "--- RC replies OFF" });
        }
        if !on {
            thread::sleep(Duration::from_millis(200));
            continue;
        }
        noticed.retain(|_, t| t.elapsed() < Duration::from_secs(120));
        let scan_start = Instant::now();
        // every notification TLS can see goes in the log once, so a missed request can be explained
        let mut saw_now: Vec<String> = Vec::new();
        let found = u.rc_note(&is_request, &mut |d: String| saw_now.push(d));
        let scan_ms = ms(scan_start.elapsed());
        for d in saw_now {
            if !noticed.contains_key(&d) {
                noticed.insert(d.clone(), Instant::now());
                log(&app, &format!("RC  sees: {}", d.chars().take(300).collect::<String>()));
            }
        }
        // the backup just answered: the notification of that same request is already handled
        let r = gate.replies.load(Ordering::SeqCst);
        if r != seen_replies {
            seen_replies = r;
            armed = false;
            last_note = found.as_ref().map(|n| (n.text.clone(), n.at));
        }
        let last_reply = *gate.last.lock().unwrap();
        match (&found, &last_note) {
            // the last request notification is gone: ready for the next one
            (None, _) => armed = true,
            // a different notification (other text, or another one stacked in another spot)
            (Some(n), Some((t, at))) if n.text != *t || n.at != *at => armed = true,
            // the same one still showing 3.5 s after the reply: Windows reused it for a new message
            (Some(_), _) if last_reply.map(|t| t.elapsed() > Duration::from_millis(3500)).unwrap_or(true) => armed = true,
            _ => {}
        }
        // only chat messages from company employees: never a text (SMS), never a client
        let found = found.and_then(|note| {
            let mut lines = note.names.clone();
            lines.push(note.text.clone());
            let short: String = lines.join(" | ").chars().take(160).collect();
            let skip = if rc_is_text(&lines) {
                Some("it's a text message")
            } else if rc_employee(&lines).is_none() {
                Some("the sender isn't on the employee list")
            } else {
                None
            };
            match skip {
                Some(why) => {
                    let key = format!("skip {short}");
                    if !noticed.contains_key(&key) {
                        noticed.insert(key, Instant::now());
                        log(&app, &format!("RC  request NOT answered: {why} ({short})"));
                    }
                    None
                }
                None => Some(note),
            }
        });
        if let Some(note) = found {
            // one reply per notification, and at most one reply every 2 seconds
            if armed && gate.gap_ok() {
                if let Ok(_busy) = gate.busy.try_lock() {
                    armed = false;
                    last_note = Some((note.text.clone(), note.at));
                    u.rc_prepare();
                    let t0 = Instant::now();
                    win::rc_open(&note);
                    let clicked = ms(t0.elapsed());
                    let short: String = note.text.chars().take(80).collect();
                    match u.rc_reply(&note.names) {
                        Ok(how) => log(&app, &format!("RC  request from {} (found in {scan_ms} ms) -> clicked {clicked} ms | RingCentral {how} | + sent ({short})", {
                            let mut l = note.names.clone();
                            l.push(note.text.clone());
                            rc_employee(&l).unwrap_or_default()
                        })),
                        Err(e) => log(&app, &format!("RC  request seen, + not sent: {e} ({short})")),
                    }
                    gate.done();
                    seen_replies = gate.replies.load(Ordering::SeqCst);
                }
            }
        }
        thread::sleep(Duration::from_millis(15));
    }
}

/// Backup: RingCentral's own chat list, 5 times a second. A request counts only when it is new
/// AND RingCentral's unread count just went up, so scrolling past an old "request" does nothing.
#[allow(dead_code)]
fn run_rc_window(app: AppHandle, gate: Arc<RcGate>) {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    let u = uia_for_rc();
    let mut ever: HashSet<String> = HashSet::new();
    let mut base_ready = false;
    let mut prev_unread = 0u32;
    let mut rise_at: Option<Instant> = None;
    let mut seen_replies = gate.replies.load(Ordering::SeqCst);
    let mut was_on = false;
    loop {
        let on = sh.settings.lock().unwrap().rc;
        if on != was_on {
            was_on = on;
            ever.clear();
            base_ready = false;
            rise_at = None;
        }
        if !on {
            thread::sleep(Duration::from_millis(200));
            continue;
        }
        let started = Instant::now();
        if let Some(sc) = u.rc_scan() {
            // the notification watcher just answered: only take in RingCentral's new state this time
            let r = gate.replies.load(Ordering::SeqCst);
            let absorb_only = r != seen_replies;
            seen_replies = r;
            if absorb_only {
                rise_at = None;
            } else if sc.unread > prev_unread {
                rise_at = Some(Instant::now());
            }
            prev_unread = sc.unread;
            let fresh_request = sc.items.iter().find(|(n, _)| !ever.contains(n) && is_request(n));
            let rising = rise_at.map(|t| t.elapsed() < Duration::from_secs(4)).unwrap_or(false);
            if let (true, false, true, Some((text, el))) = (base_ready, absorb_only, rising, fresh_request) {
                if gate.gap_ok() {
                    if let Ok(_busy) = gate.busy.try_lock() {
                        let short: String = text.chars().take(80).collect();
                        u.rc_prepare();
                        let t0 = Instant::now();
                        match u.rc_open_item(sc.window, el).and_then(|_| u.rc_reply(&[text.clone()])) {
                            Ok(how) => log(&app, &format!("RC  request in RingCentral (read in {} ms) -> RingCentral {how} | + sent | total {} ms ({short})", ms(t0 - started), ms(t0.elapsed()))),
                            Err(e) => log(&app, &format!("RC  request in RingCentral, + not sent: {e} ({short})")),
                        }
                        gate.done();
                        seen_replies = gate.replies.load(Ordering::SeqCst);
                        rise_at = None;
                    }
                }
            }
            if ever.len() > 50_000 {
                ever.clear();
            }
            for (n, _) in &sc.items {
                ever.insert(n.clone());
            }
            base_ready = true;
        }
        thread::sleep(Duration::from_millis(200u64.saturating_sub(started.elapsed().as_millis() as u64).max(20)));
    }
}

fn run_sniper(app: AppHandle, rx: Receiver<Cmd>) {
    // On a Mac this waits until TLS is allowed under Accessibility, then carries on by itself
    let mut told = false;
    let u = loop {
        match win::Uia::new() {
            Ok(u) => {
                if told {
                    let _ = app.emit("allowed", ());
                }
                break u;
            }
            Err(e) => {
                if !told {
                    let _ = app.emit("note", e.clone());
                    told = true;
                }
                match rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(_cmd) => {
                        let _ = app.emit("note", e);
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                if !cfg!(any(target_os = "windows", target_os = "macos")) {
                    // nothing to wait for on other systems
                    while rx.recv().is_ok() {}
                    return;
                }
            }
        }
    };
    win::fine_timer(true); // 1 ms timer precision
    let mut s = Sniper {
        app,
        u,
        active: false,
        last_shot: None,
        chrome: 0,
        handled: HashSet::new(),
        seen_toasts: HashMap::new(),
        stale_stop: false,
        class_works: false,
        takes: Vec::new(),
        c_doc: None,
        c_btn: None,
        c_rect: (0, 0, 0, 0),
        c_x: 0,
        c_y: 0,
        c_title: String::new(),
        c_allowed: false,
        c_checked: None,
        last_toast: Instant::now(),
        rx: Some(rx),
        pending: Vec::new(),
    };
    loop {
        for cmd in std::mem::take(&mut s.pending) {
            s.handle(cmd);
        }
        let wait = Duration::from_millis(if s.active || !s.takes.is_empty() { CHECK_MS } else { 100 });
        let got = s.rx.as_ref().map(|rx| rx.recv_timeout(wait));
        match got {
            Some(Ok(cmd)) => {
                s.handle(cmd);
                continue;
            }
            Some(Err(RecvTimeoutError::Disconnected)) | None => break,
            Some(Err(RecvTimeoutError::Timeout)) => {}
        }
        s.lead_tick();
        if s.last_toast.elapsed() >= Duration::from_millis(TOAST_MS) {
            s.last_toast = Instant::now();
            s.toast_tick();
        }
        s.take_tick();
    }
    win::fine_timer(false);
}

// ---------- note (shows for 1.5 s, then hides) ----------

fn notify(app: &AppHandle, on: bool, chrome: isize) {
    let Some(pill) = app.get_webview_window("pill") else { return };
    let _ = pill.emit("pill", on);
    #[cfg(target_os = "windows")]
    {
        // Windows: physical pixels, shown without taking focus from Chrome
        let scale = pill.scale_factor().unwrap_or(1.0);
        let (x, y) = match win::window_rect(chrome) {
            Some((l, _, _, b)) => (l + (16.0 * scale) as i32, b - ((58.0 + 30.0) * scale) as i32),
            None => ((16.0 * scale) as i32, 600),
        };
        if let Ok(h) = pill.hwnd() {
            win::show_no_activate(h.0 as isize, x, y);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        // Mac: Chrome's window is in points, like logical positions
        let (x, y) = match win::window_rect(chrome) {
            Some((l, _, _, b)) => (l as f64 + 16.0, b as f64 - 58.0 - 30.0),
            None => (16.0, 600.0),
        };
        let _ = pill.set_position(tauri::LogicalPosition::new(x, y));
        let _ = pill.show();
    }
    let sh = app.state::<Arc<Shared>>();
    let gen = sh.pill_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(SHOW_MS));
        if app2.state::<Arc<Shared>>().pill_gen.load(Ordering::SeqCst) != gen {
            return;
        }
        if let Some(p) = app2.get_webview_window("pill") {
            #[cfg(target_os = "windows")]
            if let Ok(h) = p.hwnd() {
                win::hide(h.0 as isize);
                return;
            }
            let _ = p.hide();
        }
    });
}

fn tray_state(app: &AppHandle, on: bool) {
    let sh = app.state::<Arc<Shared>>();
    if let Some(item) = sh.tray_item.lock().unwrap().as_ref() {
        let _ = item.set_text(if on { "Turn TLS off" } else { "Turn TLS on" });
    }
    if let Some(t) = app.tray_by_id("main") {
        let _ = t.set_tooltip(Some(format!("TLS ({})", if on { "on" } else { "off" })));
    }
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_skip_taskbar(false);
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Hidden: gone from the taskbar, only the tray icon is left.
fn hide_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_skip_taskbar(true);
        let _ = w.hide();
    }
}

fn toggle_main(app: &AppHandle) {
    let visible = app.get_webview_window("main").and_then(|w| w.is_visible().ok()).unwrap_or(false);
    if visible {
        hide_main(app)
    } else {
        show_main(app)
    }
}

const BAR_H: f64 = 52.0;
const PANEL_H: f64 = 330.0;

/// The small bar, or the bar with its panel open.
#[tauri::command]
fn panel(app: AppHandle, open: bool) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_size(tauri::LogicalSize::new(330.0, if open { PANEL_H } else { BAR_H }));
    }
}

#[tauri::command]
fn hide(app: AppHandle) {
    hide_main(&app);
}

#[tauri::command]
fn quit(app: AppHandle) {
    app.exit(0);
}

fn send(app: &AppHandle, cmd: Cmd) {
    if let Some(tx) = app.state::<Arc<Shared>>().tx.lock().unwrap().as_ref() {
        let _ = tx.send(cmd);
    }
}

// ---------- commands for the window ----------

#[derive(Serialize)]
struct AllOut {
    settings: Settings,
    active: bool,
    platform: &'static str,
    version: String,
    hotkeys: bool,
    log_path: String,
}

#[tauri::command]
fn get_all(app: AppHandle) -> AllOut {
    let sh = app.state::<Arc<Shared>>().inner().clone();
    let settings = sh.settings.lock().unwrap().clone();
    AllOut {
        settings,
        active: sh.active.load(Ordering::SeqCst),
        platform: if cfg!(target_os = "windows") { "win" } else if cfg!(target_os = "macos") { "mac" } else { "other" },
        version: app.package_info().version.to_string(),
        hotkeys: HOTKEYS_OK.load(Ordering::SeqCst),
        log_path: sh.dir.join(LOG_NAME).display().to_string(),
    }
}

#[tauri::command]
fn set_rc(app: AppHandle, on: bool) -> Settings {
    let sh = app.state::<Arc<Shared>>();
    let s = {
        let mut s = sh.settings.lock().unwrap();
        s.rc = on;
        s.clone()
    };
    let _ = std::fs::create_dir_all(&sh.dir);
    let _ = std::fs::write(sh.dir.join("settings.json"), serde_json::to_string_pretty(&s).unwrap_or_default());
    s
}

#[tauri::command]
fn set_fastest(app: AppHandle, on: bool) -> Settings {
    let sh = app.state::<Arc<Shared>>();
    let s = {
        let mut s = sh.settings.lock().unwrap();
        s.fastest = on;
        s.clone()
    };
    let _ = std::fs::create_dir_all(&sh.dir);
    let _ = std::fs::write(sh.dir.join("settings.json"), serde_json::to_string_pretty(&s).unwrap_or_default());
    s
}

#[derive(Serialize)]
struct Perms {
    accessibility: bool,
    screen: bool,
}

#[tauri::command]
fn permissions() -> Perms {
    Perms { accessibility: win::trusted(), screen: win::can_see_screen() }
}

/// Mac: clear TLS's old permission entries, let macOS ask again, open Accessibility.
#[tauri::command]
fn fix_permissions() {
    win::reset_permissions();
    win::ask_permissions();
    open_privacy("accessibility".into());
}

/// Mac: open the right page of System Settings.
#[tauri::command]
fn open_privacy(kind: String) {
    #[cfg(target_os = "macos")]
    {
        let pane = if kind == "screen" { "Privacy_ScreenCapture" } else { "Privacy_Accessibility" };
        let _ = std::process::Command::new("open").arg(format!("x-apple.systempreferences:com.apple.preference.security?{pane}")).spawn();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = kind;
}

#[tauri::command]
fn toggle(app: AppHandle) {
    send(&app, Cmd::Toggle);
}

#[tauri::command]
fn check(app: AppHandle) {
    send(&app, Cmd::Check);
}

#[tauri::command]
fn read_log(app: AppHandle) -> Vec<String> {
    let path = app.state::<Arc<Shared>>().dir.join(LOG_NAME);
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(300)..].iter().map(|s| s.to_string()).collect()
}

#[tauri::command]
fn show_log_file(app: AppHandle) -> Result<(), String> {
    let path = app.state::<Arc<Shared>>().dir.join(LOG_NAME);
    if !path.exists() {
        let _ = std::fs::write(&path, "");
    }
    app.opener().reveal_item_in_dir(path).map_err(|e| e.to_string())
}

#[tauri::command]
fn clear_log(app: AppHandle) {
    let _ = std::fs::write(app.state::<Arc<Shared>>().dir.join(LOG_NAME), "");
}

static HOTKEYS_OK: AtomicBool = AtomicBool::new(false);

// ---------- crash report: what went wrong, in a file and a message box ----------

fn report_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))).unwrap_or_else(std::env::temp_dir);
    base.join("space.hanyjr.tls")
}

/// One line per startup step, so a crash shows how far it got.
fn step(text: &str) {
    let dir = report_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("startup.log")) {
        use std::io::Write;
        let _ = writeln!(f, "{}  {}", now_stamp(), text);
    }
}

fn show_error(text: &str) {
    let dir = report_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
        use std::io::Write;
        let _ = writeln!(f, "{}  {}", now_stamp(), text);
    }
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let body = w(&format!("{text}\n\nThis is saved in:\n{}", dir.join("crash.log").display()));
        let title = w("TLS stopped");
        unsafe { MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
    }
}

pub fn run_app() {
    let _ = std::fs::remove_file(report_dir().join("startup.log"));
    step(&format!("TLS {} starting", env!("CARGO_PKG_VERSION")));
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        let what = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
        let thread = std::thread::current().name().unwrap_or("background").to_string();
        let text = format!("Error in {thread}: {what}{place}");
        step(&text);
        // the main thread going down closes the app: say why. Background errors only go in the log.
        if thread == "main" {
            show_error(&text);
        } else {
            let dir = report_dir();
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
                use std::io::Write;
                let _ = writeln!(f, "{}  {}", now_stamp(), text);
            }
        }
    }));
    // Settings are ready before any window opens: the window asks for them as soon as it loads,
    // and on some PCs that happens before setup runs (that was the "state() called before manage()" crash).
    let dir = report_dir();
    let settings: Settings = std::fs::read_to_string(dir.join("settings.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let (tx, rx) = channel::<Cmd>();
    let shared = Arc::new(Shared {
        dir,
        settings: Mutex::new(settings),
        active: AtomicBool::new(false),
        pill_gen: AtomicU64::new(0),
        tx: Mutex::new(Some(tx.clone())),
        tray_item: Mutex::new(None),
    });
    step("settings loaded");
    let result = tauri::Builder::default()
        .manage(shared.clone())
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            // Mac: no Dock icon, only the menu bar icon (stays hidden like on Windows)
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let handle = app.handle().clone();

            // Mac: after an update the old permission entries don't fit the new build any more.
            // Clear them once per new version (only if they aren't working), then macOS asks again
            // and adds TLS to the Settings lists, so it only has to be switched on.
            #[cfg(target_os = "macos")]
            {
                let mark = shared.dir.join("permissions-version.txt");
                let now = app.package_info().version.to_string();
                let before = std::fs::read_to_string(&mark).unwrap_or_default();
                if before.trim() != now && !(win::trusted() && win::can_see_screen()) {
                    win::reset_permissions();
                    step("permissions reset for the new version");
                }
                let _ = std::fs::write(&mark, &now);
            }
            win::ask_permissions();

            // Alt+S / Alt+Shift+S while Chrome is active -> the sniper thread
            let (htx, hrx) = channel::<win::Hot>();
            match win::start_hotkeys(htx) {
                Ok(()) => {
                    HOTKEYS_OK.store(true, Ordering::SeqCst);
                    step("hotkeys ready");
                }
                Err(e) => step(&format!("hotkeys not available: {e}")),
            }
            let tx2 = tx.clone();
            thread::spawn(move || {
                while let Ok(h) = hrx.recv() {
                    if tx2.send(Cmd::Hot(h)).is_err() {
                        break;
                    }
                }
            });

            let h2 = handle.clone();
            let _ = thread::Builder::new().name("sniper".into()).spawn(move || run_sniper(h2, rx));
            step("sniper thread started");
            let h3 = handle.clone();
            let _ = thread::Builder::new().name("rc".into()).spawn(move || run_rc(h3));
            let h4 = handle.clone();
            let _ = thread::Builder::new().name("updates".into()).spawn(move || update_checks(h4));

            // Tray: the sniper keeps running when the window is closed
            let show_i = MenuItem::with_id(app, "show", "Show TLS", true, None::<&str>)?;
            let on_i = MenuItem::with_id(app, "toggle", "Turn TLS on", true, None::<&str>)?;
            let check_i = MenuItem::with_id(app, "check", "Check the page", true, None::<&str>)?;
            let log_i = MenuItem::with_id(app, "log", "Show log file", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let quit_i = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_i, &on_i, &check_i, &log_i, &sep, &quit_i])?;
            *shared.tray_item.lock().unwrap() = Some(on_i.clone());
            let mut tray = TrayIconBuilder::with_id("main")
                .menu(&menu)
                .tooltip("TLS (off)")
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main(app),
                    "toggle" => send(app, Cmd::Toggle),
                    "check" => send(app, Cmd::Check),
                    "log" => {
                        let _ = show_log_file(app.clone());
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        toggle_main(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            step("tray ready");

            if let Some(p) = app.get_webview_window("pill") {
                let _ = p.set_ignore_cursor_events(true); // click-through
            }
            // Mac: the bar and the note float over a full-screen Chrome, on every desktop
            #[cfg(target_os = "macos")]
            for label in ["main", "pill"] {
                if let Some(w) = app.get_webview_window(label) {
                    if let Ok(ns) = w.ns_window() {
                        win::float_everywhere(ns);
                    }
                }
            }
            step("window ready");
            Ok(())
        })
        .on_window_event(|window, event| {
            // closing or minimizing keeps the sniper running, hidden in the tray only
            if window.label() == "main" {
                match event {
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        hide_main(window.app_handle());
                    }
                    WindowEvent::Resized(_) => {
                        if window.is_minimized().unwrap_or(false) {
                            let _ = window.unminimize();
                            hide_main(window.app_handle());
                        }
                    }
                    _ => {}
                }
            }
        })
        .invoke_handler(tauri::generate_handler![get_all, set_fastest, set_rc, check_update, install_update, permissions, fix_permissions, open_privacy, toggle, check, read_log, show_log_file, clear_log, panel, hide, quit])
        .run(tauri::generate_context!());
    if let Err(e) = result {
        step(&format!("couldn't start: {e}"));
        show_error(&format!("TLS couldn't start: {e}"));
    }
}
