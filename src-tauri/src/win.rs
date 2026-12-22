//! Windows layer: UI Automation (what UIA.ahk does), one-pixel colour reads, Enter, the
//! Alt+S / Alt+Shift+S keys (only while Chrome is the active window, like #HotIf) and the
//! on/off note. On other systems everything here reports "not available".

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::OnceLock;
    use uiautomation::patterns::{UIInvokePattern, UILegacyIAccessiblePattern, UITogglePattern};
    use uiautomation::types::{ControlType, Handle, PropertyConditionFlags, TreeScope, UIProperty};
    use uiautomation::variants::Variant;
    use uiautomation::{UIAutomation, UIElement};
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_KEYBOARD, INPUT_MOUSE, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowRect,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
        SendMessageTimeoutW, SetCursorPos, SetWindowPos, SetWindowsHookExW, ShowWindow, WindowFromPoint, GA_ROOT, HWND_TOPMOST,
        KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_INJECTED, MSG, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE,
        WH_KEYBOARD_LL, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    pub type El = UIElement;
    const BUTTON: i32 = 50000; // UIA_ButtonControlTypeId
    const DOCUMENT: i32 = 50030; // UIA_DocumentControlTypeId
    const WM_GETOBJECT: u32 = 0x003D;

    // ------------------------------------------------------------ windows

    fn class_of(h: HWND) -> String {
        let mut buf = [0u16; 128];
        let n = unsafe { GetClassNameW(h, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    pub fn title(hwnd: isize) -> String {
        let h = hwnd as HWND;
        unsafe {
            let len = GetWindowTextLengthW(h);
            let mut buf = vec![0u16; (len.max(0) + 1) as usize];
            let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
            String::from_utf16_lossy(&buf[..n.max(0) as usize])
        }
    }

    pub fn exists(hwnd: isize) -> bool {
        hwnd != 0 && unsafe { IsWindow(hwnd as HWND) != 0 }
    }

    pub fn minimized(hwnd: isize) -> bool {
        unsafe { IsIconic(hwnd as HWND) != 0 }
    }

    pub fn foreground() -> isize {
        unsafe { GetForegroundWindow() as isize }
    }

    /// The program a window belongs to, e.g. "chrome.exe" (lower case).
    fn exe_of(hwnd: isize) -> String {
        if hwnd == 0 {
            return String::new();
        }
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd as HWND, &mut pid);
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return String::new();
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(h);
            if !ok {
                return String::new();
            }
            let full = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
            full.rsplit('\\').next().unwrap_or("").to_string()
        }
    }

    /// Is this window a Chrome window (ahk_exe chrome.exe)?
    pub fn is_chrome(hwnd: isize) -> bool {
        exe_of(hwnd) == "chrome.exe"
    }

    unsafe extern "system" fn collect_chrome(h: HWND, l: LPARAM) -> i32 {
        let out = &mut *(l as *mut Vec<isize>);
        if IsWindowVisible(h) != 0 && GetWindowTextLengthW(h) > 0 && is_chrome(h as isize) {
            out.push(h as isize);
        }
        1
    }

    /// The front-most visible Chrome window (used by the window's own On button).
    pub fn front_chrome() -> isize {
        let fg = foreground();
        if is_chrome(fg) {
            return fg;
        }
        let mut v: Vec<isize> = Vec::new();
        unsafe { EnumWindows(Some(collect_chrome), &mut v as *mut _ as LPARAM) };
        v.into_iter().find(|&h| !minimized(h)).unwrap_or(0)
    }

    unsafe extern "system" fn first_render(h: HWND, l: LPARAM) -> i32 {
        let out = &mut *(l as *mut isize);
        if class_of(h) == "Chrome_RenderWidgetHostHWND" {
            *out = h as isize;
            return 0; // stop: first one, like Chrome_RenderWidgetHostHWND1
        }
        1
    }

    fn render_widget(hwnd: isize) -> isize {
        let mut found: isize = 0;
        unsafe { EnumChildWindows(hwnd as HWND, Some(first_render), &mut found as *mut _ as LPARAM) };
        found
    }

    /// Ask Chrome to switch on its accessibility tree (what UIA reads).
    pub fn wake(hwnd: isize) {
        let r = render_widget(hwnd);
        if r != 0 {
            let mut res: usize = 0;
            unsafe { SendMessageTimeoutW(r as HWND, WM_GETOBJECT, 0, 1, SMTO_ABORTIFHUNG, 200, &mut res) };
        }
    }

    /// Is the point really showing this window (not covered by something else)?
    pub fn point_is(hwnd: isize, x: i32, y: i32) -> bool {
        unsafe {
            let h = WindowFromPoint(POINT { x, y });
            !h.is_null() && GetAncestor(h, GA_ROOT) as isize == hwnd
        }
    }

    pub fn window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        (unsafe { GetWindowRect(hwnd as HWND, &mut r) } != 0).then_some((r.left, r.top, r.right, r.bottom))
    }

    /// PixelGetColor (screen coordinates), as 0xRRGGBB.
    pub fn pixel(x: i32, y: i32) -> Option<u32> {
        unsafe {
            let dc = GetDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let c = GetPixel(dc, x, y);
            ReleaseDC(std::ptr::null_mut(), dc);
            (c != 0xFFFF_FFFF).then(|| ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF))
        }
    }

    fn key(vk: u16, up: bool) -> INPUT {
        let mut i = INPUT { r#type: INPUT_KEYBOARD, ..Default::default() };
        i.Anonymous.ki.wVk = vk;
        i.Anonymous.ki.dwFlags = if up { KEYEVENTF_KEYUP } else { 0 };
        i
    }

    /// Send("{Enter}")
    pub fn send_enter() {
        let v = [key(0x0D, false), key(0x0D, true)];
        unsafe { SendInput(2, v.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
    }

    /// ControlSend("{Enter}", "Chrome_RenderWidgetHostHWND1", chrome)
    pub fn post_enter(hwnd: isize) {
        let r = render_widget(hwnd);
        let h = (if r != 0 { r } else { hwnd }) as HWND;
        unsafe {
            PostMessageW(h, WM_KEYDOWN, 0x0D, 0x001C_0001);
            PostMessageW(h, WM_CHAR, 0x0D, 0x001C_0001);
            PostMessageW(h, WM_KEYUP, 0x0D, 0xC01C_0001u32 as isize);
        }
    }

    fn mouse_click(x: i32, y: i32) {
        unsafe {
            SetCursorPos(x, y);
            std::thread::sleep(std::time::Duration::from_millis(15));
            let mut d = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            d.Anonymous.mi.dwFlags = MOUSEEVENTF_LEFTDOWN;
            let mut u = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            u.Anonymous.mi.dwFlags = MOUSEEVENTF_LEFTUP;
            let v = [d, u];
            SendInput(2, v.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
    }

    /// DllCall("Winmm\timeBeginPeriod", "UInt", 1)
    pub fn fine_timer(on: bool) {
        unsafe {
            if on {
                windows_sys::Win32::Media::timeBeginPeriod(1);
            } else {
                windows_sys::Win32::Media::timeEndPeriod(1);
            }
        }
    }

    /// Show a window without taking focus from Chrome, on top, at x, y.
    pub fn show_no_activate(hwnd: isize, x: i32, y: i32) {
        unsafe {
            SetWindowPos(hwnd as HWND, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
            ShowWindow(hwnd as HWND, SW_SHOWNOACTIVATE);
        }
    }

    pub fn hide(hwnd: isize) {
        unsafe { ShowWindow(hwnd as HWND, SW_HIDE) };
    }

    // ------------------------------------------------------------ Alt+S / Alt+Shift+S

    #[derive(Debug, Clone, Copy)]
    pub enum Hot {
        Toggle(isize),
        Check(isize),
    }
    static HOT: OnceLock<Sender<Hot>> = OnceLock::new();
    static SWALLOWED: AtomicBool = AtomicBool::new(false);

    fn down(vk: i32) -> bool {
        unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
    }

    unsafe extern "system" fn hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        if code == 0 {
            let k = &*(l as *const KBDLLHOOKSTRUCT);
            if k.vkCode == 0x53 && k.flags & LLKHF_INJECTED == 0 {
                let msg = w as u32;
                if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                    if SWALLOWED.swap(false, Ordering::SeqCst) {
                        return 1;
                    }
                } else if (msg == WM_SYSKEYDOWN || msg == WM_KEYDOWN) && k.flags & LLKHF_ALTDOWN != 0 {
                    // already held: ignore key-repeat (KeyWait)
                    if SWALLOWED.load(Ordering::SeqCst) {
                        return 1;
                    }
                    let ctrl = down(0x11) || down(0x5B) || down(0x5C);
                    let fg = foreground();
                    if !ctrl && is_chrome(fg) {
                        SWALLOWED.store(true, Ordering::SeqCst);
                        // menu mask: stop Chrome opening its menu when Alt is let go
                        let v = [key(0xE8, false), key(0xE8, true)];
                        SendInput(2, v.as_ptr(), std::mem::size_of::<INPUT>() as i32);
                        if let Some(tx) = HOT.get() {
                            let _ = tx.send(if down(0x10) { Hot::Check(fg) } else { Hot::Toggle(fg) });
                        }
                        return 1;
                    }
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, w, l)
    }

    /// Alt+S and Alt+Shift+S while Chrome is the active window; other apps get the keys as normal.
    pub fn start_hotkeys(tx: Sender<Hot>) -> Result<(), String> {
        HOT.set(tx).map_err(|_| "already started".to_string())?;
        let (ok_tx, ok_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            let h = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), std::ptr::null_mut(), 0);
            let _ = ok_tx.send(!h.is_null());
            if h.is_null() {
                return;
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
        });
        match ok_rx.recv() {
            Ok(true) => Ok(()),
            _ => Err("Alt + S couldn't be set up. Use the On button instead.".into()),
        }
    }


    // ------------------------------------------------------------ RingCentral requests

    /// A RingCentral notification with a request in it, and where to click it.
    pub struct RcNote {
        pub text: String,
        pub at: (i32, i32),
        /// the other words on that same notification (who sent it, which chat)
        pub names: Vec<String>,
    }

    unsafe extern "system" fn collect_visible(h: HWND, l: LPARAM) -> i32 {
        let out = &mut *(l as *mut Vec<isize>);
        if IsWindowVisible(h) != 0 {
            out.push(h as isize);
        }
        1
    }

    fn visible_windows() -> Vec<isize> {
        let mut v: Vec<isize> = Vec::new();
        unsafe { EnumWindows(Some(collect_visible), &mut v as *mut _ as LPARAM) };
        v
    }

    /// Click the notification (opens that chat), then put the cursor back where it was.
    pub fn rc_open(n: &RcNote) {
        unsafe {
            let mut p = POINT { x: 0, y: 0 };
            let had = GetCursorPos(&mut p) != 0;
            mouse_click(n.at.0, n.at.1);
            std::thread::sleep(std::time::Duration::from_millis(12));
            if had {
                SetCursorPos(p.x, p.y);
            }
        }
    }

    fn type_plus_enter() {
        let mut d = INPUT { r#type: INPUT_KEYBOARD, ..Default::default() };
        d.Anonymous.ki.wScan = '+' as u16;
        d.Anonymous.ki.dwFlags = KEYEVENTF_UNICODE;
        let mut u = d;
        u.Anonymous.ki.dwFlags = KEYEVENTF_UNICODE | KEYEVENTF_KEYUP;
        // "+" and Enter in one burst: they arrive in order, with no gap
        let v = [d, u, key(0x0D, false), key(0x0D, true)];
        unsafe { SendInput(4, v.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
    }

    impl Uia {
        /// Windows notifications (and RingCentral's own pop-ups): the first one from RingCentral
        /// that has a request word in it.
        pub fn rc_note(&self, is_req: &dyn Fn(&str) -> bool, saw: &mut dyn FnMut(String)) -> Option<RcNote> {
            let all = self.a.create_true_condition().ok()?;
            // 1) windows that look like notifications
            let mut cands: Vec<(isize, bool)> = Vec::new(); // (window, is RingCentral's own pop-up)
            for h in visible_windows() {
                let exe = exe_of(h);
                let class = class_of(h as HWND);
                let t = title(h).to_lowercase();
                let toast = (class == "Windows.UI.Core.CoreWindow" && (exe == "shellexperiencehost.exe" || exe == "shellhost.exe" || t.contains("notification")))
                    || ((exe == "shellexperiencehost.exe" || exe == "shellhost.exe") && t.contains("notification"));
                let popup = exe == "ringcentral.exe"
                    && window_rect(h).map(|(l, t, r, b)| r - l > 0 && r - l <= 700 && b - t <= 500).unwrap_or(false);
                if toast || popup {
                    cands.push((h, popup));
                }
            }
            // 2) what Windows itself lists on the desktop as a notification (newer Windows versions)
            if let Ok(desk) = self.a.get_root_element() {
                if let Ok(kids) = desk.find_all(TreeScope::Children, &all) {
                    for k in kids {
                        if name(&k).to_lowercase().contains("notification") {
                            if let Ok(h) = k.get_native_window_handle() {
                                let h: isize = h.into();
                                if h != 0 && !cands.iter().any(|(c, _)| *c == h) {
                                    cands.push((h, false));
                                }
                            }
                        }
                    }
                }
            }
            for (h, popup) in cands {
                if popup {
                    wake(h);
                }
                let Ok(root) = self.a.element_from_handle(Handle::from(h)) else {
                    saw(format!("{} window {:?} couldn't be read", exe_of(h), title(h)));
                    continue;
                };
                let Ok(items) = root.find_all(TreeScope::Descendants, &all) else { continue };
                let named: Vec<(String, &UIElement)> = items.iter().map(|e| (name(e), e)).filter(|(n, _)| !n.is_empty()).collect();
                if named.is_empty() {
                    continue;
                }
                let mut texts: Vec<&str> = named.iter().map(|(n, _)| n.as_str()).collect();
                texts.dedup();
                saw(format!("{} {:?}: {}", exe_of(h), title(h), texts.iter().take(8).map(|t| t.replace('\n', " ")).collect::<Vec<_>>().join(" | ")));
                if !popup && !named.iter().any(|(n, _)| n.contains("RingCentral")) {
                    continue;
                }
                if let Some((n, el)) = named.iter().find(|(n, _)| is_req(n)) {
                    if let Some((l, t, r, b)) = rect(el) {
                        if r > l && b > t {
                            // the notification this text sits on: the first parent at least 60 px tall
                            let mut card = (l, t, r, b);
                            if let Ok(walker) = self.a.create_tree_walker() {
                                let mut cur = (*el).clone();
                                for _ in 0..6 {
                                    let Ok(p) = walker.get_parent(&cur) else { break };
                                    if let Some(rc) = rect(&p) {
                                        if rc.3 - rc.1 >= 60 {
                                            card = rc;
                                            break;
                                        }
                                    }
                                    cur = p;
                                }
                            }
                            let names = named
                                .iter()
                                .filter(|(x, e)| {
                                    x != n && rect(e).map(|(a, b2, c, d)| {
                                        let (cx, cy) = ((a + c) / 2, (b2 + d) / 2);
                                        cx >= card.0 && cx <= card.2 && cy >= card.1 && cy <= card.3
                                    }).unwrap_or(false)
                                })
                                .map(|(x, _)| x.clone())
                                .collect();
                            return Some(RcNote { text: n.clone(), at: ((l + r) / 2, (t + b) / 2), names });
                        }
                    }
                }
            }
            None
        }

        /// After the notification was clicked: type + and Enter only when RingCentral's title shows
        /// the chat that notification came from (its sender or chat name). Never on a timer, so a
        /// "+" can't land in whatever chat happened to be open.
        pub fn rc_prepare(&self) {}

        pub fn rc_reply(&self, names: &[String]) -> Result<String, String> {
            let start = std::time::Instant::now();
            let deadline = start + std::time::Duration::from_millis(2500);
            let wanted: Vec<String> = names
                .iter()
                .map(|n| n.trim().to_lowercase())
                .filter(|n| n.chars().count() >= 3 && !n.contains("ringcentral") && !matches!(n.as_str(), "close" | "dismiss" | "settings" | "reply" | "now"))
                .collect();
            if wanted.is_empty() {
                return Err("the notification has no sender name to check the chat against".into());
            }
            let mut front_at: Option<std::time::Duration> = None;
            let mut last_title = String::new();
            let mut matched: Option<std::time::Instant> = None;
            while std::time::Instant::now() < deadline {
                let fg = foreground();
                if exe_of(fg) == "ringcentral.exe" {
                    front_at.get_or_insert(start.elapsed());
                    last_title = title(fg);
                    let chat = chat_of(&last_title).to_lowercase();
                    if wanted.iter().any(|w| chat.contains(w.as_str())) {
                        // right chat: a moment for its message box, then type
                        if matched.get_or_insert_with(std::time::Instant::now).elapsed() >= std::time::Duration::from_millis(40) {
                            type_plus_enter();
                            return Ok(format!(
                                "in front {} ms, + at {} ms (chat: {})",
                                front_at.unwrap_or_default().as_millis(),
                                start.elapsed().as_millis(),
                                chat_of(&last_title)
                            ));
                        }
                    } else {
                        matched = None;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if front_at.is_none() {
                return Err("RingCentral didn't come to the front".into());
            }
            Err(format!("didn't type: RingCentral shows {:?}, not the chat from the notification ({})", last_title, names.join(" | ")))
        }
    }


    /// "(3) RingCentral - Sydney Gray" -> "RingCentral - Sydney Gray" (the open chat, without the unread count)
    fn chat_of(t: &str) -> String {
        let t = t.trim();
        match t.strip_prefix('(').and_then(|r| r.split_once(')')) {
            Some((n, rest)) if n.trim().chars().all(|c| c.is_ascii_digit()) => rest.trim().to_string(),
            _ => t.to_string(),
        }
    }

    /// RingCentral's main window as seen through UI Automation.
    pub struct RcScan {
        pub window: isize,
        pub unread: u32,
        pub items: Vec<(String, UIElement)>,
    }

    /// "(3) RingCentral - Sydney Gray" -> 3
    fn unread_in(title: &str) -> u32 {
        title.trim().strip_prefix('(').and_then(|r| r.split(')').next()).and_then(|n| n.trim().parse().ok()).unwrap_or(0)
    }

    /// Bring a window to the front even when TLS isn't the active app.
    fn bring_front(h: isize) {
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows_sys::Win32::UI::WindowsAndMessaging::{BringWindowToTop, SetForegroundWindow, SW_RESTORE};
        unsafe {
            if minimized(h) {
                ShowWindow(h as HWND, SW_RESTORE);
            }
            let fg = GetForegroundWindow();
            let theirs = GetWindowThreadProcessId(fg, std::ptr::null_mut());
            let mine = GetCurrentThreadId();
            let attached = theirs != 0 && theirs != mine && AttachThreadInput(mine, theirs, 1) != 0;
            SetForegroundWindow(h as HWND);
            BringWindowToTop(h as HWND);
            if attached {
                AttachThreadInput(mine, theirs, 0);
            }
        }
    }

    impl Uia {


        /// Everything RingCentral's main window shows (woken first, like Chrome), plus its unread count.
        pub fn rc_scan(&self) -> Option<RcScan> {
            let h = visible_windows().into_iter().find(|&h| exe_of(h) == "ringcentral.exe" && title(h).contains("RingCentral"))?;
            wake(h);
            let all = self.a.create_true_condition().ok()?;
            let root = self.a.element_from_handle(Handle::from(h)).ok()?;
            let items = root
                .find_all(TreeScope::Descendants, &all)
                .ok()?
                .into_iter()
                .filter_map(|e| {
                    let n = name(&e);
                    (!n.is_empty() && n.len() < 400).then_some((n, e))
                })
                .collect();
            Some(RcScan { window: h, unread: unread_in(&title(h)), items })
        }

        /// Open the chat an element belongs to, without the mouse if possible, with RingCentral in front.
        pub fn rc_open_item(&self, window: isize, el: &UIElement) -> Result<(), String> {
            bring_front(window);
            std::thread::sleep(std::time::Duration::from_millis(15));
            let walker = self.a.create_tree_walker().map_err(|e| e.to_string())?;
            let mut cur = el.clone();
            for _ in 0..6 {
                if let Ok(p) = cur.get_pattern::<uiautomation::patterns::UISelectionItemPattern>() {
                    if p.select().is_ok() {
                        return Ok(());
                    }
                }
                if let Ok(p) = cur.get_pattern::<UIInvokePattern>() {
                    if p.invoke().is_ok() {
                        return Ok(());
                    }
                }
                match walker.get_parent(&cur) {
                    Ok(p) => cur = p,
                    Err(_) => break,
                }
            }
            // nothing to press: click it and put the mouse back
            let (l, t, r, b) = rect(el).ok_or("the chat has no position")?;
            rc_open(&RcNote { text: String::new(), at: ((l + r) / 2, (t + b) / 2), names: Vec::new() });
            Ok(())
        }
    }

    // ------------------------------------------------------------ UI Automation

    pub struct Uia {
        a: UIAutomation,
    }

    pub fn rect(el: &UIElement) -> Option<(i32, i32, i32, i32)> {
        let r = el.get_bounding_rectangle().ok()?;
        Some((r.get_left(), r.get_top(), r.get_right(), r.get_bottom()))
    }

    pub fn name(el: &UIElement) -> String {
        el.get_name().unwrap_or_default()
    }

    pub fn usable(el: &UIElement) -> bool {
        el.is_enabled().unwrap_or(false) && !el.is_offscreen().unwrap_or(true)
    }

    pub fn enabled(el: &UIElement) -> bool {
        el.is_enabled().unwrap_or(false)
    }

    /// A real mouse click in the middle of the element; the cursor goes back where it was.
    pub fn real_click(el: &UIElement) -> Result<(), String> {
        let (l, t, r, b) = rect(el).ok_or("no position")?;
        unsafe {
            let mut p = POINT { x: 0, y: 0 };
            let had = GetCursorPos(&mut p) != 0;
            mouse_click((l + r) / 2, (t + b) / 2);
            std::thread::sleep(std::time::Duration::from_millis(10));
            if had {
                SetCursorPos(p.x, p.y);
            }
        }
        Ok(())
    }

    /// Element.Click() from UIA.ahk: Invoke, then Toggle, then the default action, then a real click.
    pub fn click(el: &UIElement) -> Result<(), String> {
        if let Ok(p) = el.get_pattern::<UIInvokePattern>() {
            if p.invoke().is_ok() {
                return Ok(());
            }
        }
        if let Ok(p) = el.get_pattern::<UITogglePattern>() {
            if p.toggle().is_ok() {
                return Ok(());
            }
        }
        if let Ok(p) = el.get_pattern::<UILegacyIAccessiblePattern>() {
            if p.do_default_action().is_ok() {
                return Ok(());
            }
        }
        let (l, t, r, b) = rect(el).ok_or("the button has no position")?;
        mouse_click((l + r) / 2, (t + b) / 2);
        Ok(())
    }

    impl Uia {
        pub fn new() -> Result<Uia, String> {
            UIAutomation::new()
                .or_else(|_| UIAutomation::new_direct())
                .map(|a| Uia { a })
                .map_err(|e| format!("Windows UI Automation isn't available: {e}"))
        }

        fn cond(&self, prop: UIProperty, v: Variant, flags: Option<PropertyConditionFlags>) -> Option<uiautomation::core::UICondition> {
            self.a.create_property_condition(prop, v, flags).ok()
        }

        /// root.ElementExist({Type: "Document"})
        pub fn doc(&self, hwnd: isize) -> Option<UIElement> {
            if !exists(hwnd) {
                return None;
            }
            let root = self.a.element_from_handle(Handle::from(hwnd)).ok()?;
            let c = self.cond(UIProperty::ControlType, Variant::from(DOCUMENT), None)?;
            root.find_first(TreeScope::Descendants, &c).ok()
        }

        /// The page address (doc.Value).
        pub fn url(&self, doc: &UIElement) -> String {
            doc.get_property_value(UIProperty::ValueValue).ok().and_then(|v| v.get_string().ok()).unwrap_or_default()
        }

        /// A button by name: `substring` = matchmode "Substring", otherwise the exact name.
        pub fn button(&self, doc: &UIElement, text: &str, substring: bool) -> Option<UIElement> {
            let flags = if substring { Some(PropertyConditionFlags::MatchSubstring) } else { None };
            let n = self.cond(UIProperty::Name, Variant::from(text), flags)?;
            let k = self.cond(UIProperty::ControlType, Variant::from(BUTTON), None)?;
            let c = self.a.create_and_condition(k, n).ok()?;
            doc.find_first(TreeScope::Descendants, &c).ok()
        }

        /// FindLast(doc, {Type: "Button", Name: text}): exact name, searched from the end of the page.
        pub fn button_near(&self, _doc: &UIElement, _text: &str) -> Option<UIElement> {
            None
        }

        /// Names of the buttons on the page (for the log, when Confirm can't be found).
        pub fn button_names(&self, doc: &UIElement) -> Vec<String> {
            let Ok(cond) = self.a.create_property_condition(UIProperty::ControlType, Variant::from(ControlType::Button as i32), None) else { return Vec::new() };
            let mut v: Vec<String> = doc.find_all(TreeScope::Descendants, &cond).map(|all| all.iter().map(name).filter(|n| !n.is_empty()).collect()).unwrap_or_default();
            v.dedup();
            v.into_iter().rev().take(40).collect()
        }

        pub fn button_last(&self, doc: &UIElement, text: &str) -> Option<UIElement> {
            let n = self.cond(UIProperty::Name, Variant::from(text), None)?;
            let k = self.cond(UIProperty::ControlType, Variant::from(BUTTON), None)?;
            let c = self.a.create_and_condition(k, n).ok()?;
            doc.find_all(TreeScope::Descendants, &c).ok()?.pop()
        }

        /// doc.FindElements({ClassName: "v-toast__text", matchmode: "Substring"}) -> names
        pub fn texts_by_class(&self, doc: &UIElement, class: &str) -> Vec<String> {
            let Some(c) = self.cond(UIProperty::ClassName, Variant::from(class), Some(PropertyConditionFlags::MatchSubstring)) else {
                return vec![];
            };
            doc.find_all(TreeScope::Descendants, &c).map(|v| v.iter().map(name).collect()).unwrap_or_default()
        }

        /// Elements whose name contains any of `parts` (any case) -> names
        pub fn texts_by_name(&self, doc: &UIElement, parts: &[&str]) -> Vec<String> {
            let mut c = None;
            for p in parts {
                let Some(n) = self.cond(UIProperty::Name, Variant::from(*p), Some(PropertyConditionFlags::All)) else { continue };
                c = Some(match c {
                    None => n,
                    Some(prev) => match self.a.create_or_condition(prev, n) {
                        Ok(x) => x,
                        Err(_) => return vec![],
                    },
                });
            }
            let Some(c) = c else { return vec![] };
            doc.find_all(TreeScope::Descendants, &c).map(|v| v.iter().map(name).collect()).unwrap_or_default()
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    //! macOS: the Accessibility API (AXUIElement) in place of UI Automation, a CGEvent tap for
    //! Option+S / Option+Shift+S (only while Chrome is in front), CGWindowListCreateImage for the
    //! one-pixel colour read. Window handles are process ids here.
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::OnceLock;
    type Ref = *const c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Size {
        w: f64,
        h: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        origin: Point,
        size: Size,
    }
    #[repr(C)]
    struct Range {
        loc: isize,
        len: isize,
    }
    #[repr(C)]
    struct ArrayCallBacks {
        _p: [usize; 5],
    }
    #[repr(C)]
    struct DictCallBacks {
        _p: [usize; 6],
    }
    type TapCallback = extern "C" fn(proxy: Ref, kind: u32, event: Ref, info: *mut c_void) -> Ref;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRetain(cf: Ref) -> Ref;
        fn CFRelease(cf: Ref);
        fn CFEqual(a: Ref, b: Ref) -> u8;
        fn CFGetTypeID(cf: Ref) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFURLGetTypeID() -> usize;
        fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, len: isize, enc: u32, ext: u8) -> Ref;
        fn CFStringGetLength(s: Ref) -> isize;
        fn CFStringGetBytes(s: Ref, r: Range, enc: u32, loss: u8, ext: u8, buf: *mut u8, max: isize, used: *mut isize) -> isize;
        fn CFArrayGetCount(a: Ref) -> isize;
        fn CFArrayGetValueAtIndex(a: Ref, i: isize) -> Ref;
        fn CFArrayCreate(alloc: Ref, values: *const Ref, n: isize, cb: *const ArrayCallBacks) -> Ref;
        fn CFBooleanGetValue(b: Ref) -> u8;
        fn CFNumberGetValue(n: Ref, kind: isize, out: *mut c_void) -> u8;
        fn CFDictionaryGetValue(d: Ref, key: Ref) -> Ref;
        fn CFURLGetString(u: Ref) -> Ref;
        fn CFDataGetBytePtr(d: Ref) -> *const u8;
        fn CFDataGetLength(d: Ref) -> isize;
        fn CFRunLoopGetCurrent() -> Ref;
        fn CFRunLoopAddSource(rl: Ref, source: Ref, mode: Ref);
        fn CFRunLoopRun();
        fn CFDictionaryCreate(alloc: Ref, keys: *const Ref, values: *const Ref, n: isize, kcb: *const DictCallBacks, vcb: *const DictCallBacks) -> Ref;
        static kCFTypeDictionaryKeyCallBacks: DictCallBacks;
        static kCFTypeDictionaryValueCallBacks: DictCallBacks;
        fn CFMachPortCreateRunLoopSource(alloc: Ref, port: Ref, order: isize) -> Ref;
        static kCFTypeArrayCallBacks: ArrayCallBacks;
        static kCFBooleanTrue: Ref;
        static kCFRunLoopCommonModes: Ref;
    }
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> u8;
        fn AXIsProcessTrustedWithOptions(options: Ref) -> u8;
        static kAXTrustedCheckOptionPrompt: Ref;
        fn AXUIElementCreateApplication(pid: i32) -> Ref;
        fn AXUIElementCreateSystemWide() -> Ref;
        fn AXUIElementCopyAttributeValue(el: Ref, attr: Ref, out: *mut Ref) -> i32;
        fn AXUIElementCopyMultipleAttributeValues(el: Ref, attrs: Ref, opts: u32, out: *mut Ref) -> i32;
        fn AXUIElementSetAttributeValue(el: Ref, attr: Ref, v: Ref) -> i32;
        fn AXUIElementPerformAction(el: Ref, action: Ref) -> i32;
        fn AXUIElementCopyElementAtPosition(app: Ref, x: f32, y: f32, out: *mut Ref) -> i32;
        fn AXUIElementGetPid(el: Ref, pid: *mut i32) -> i32;
        fn AXUIElementSetMessagingTimeout(el: Ref, secs: f32) -> i32;
        fn AXValueGetValue(v: Ref, kind: u32, out: *mut c_void) -> u8;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGWindowListCopyWindowInfo(opt: u32, rel: u32) -> Ref;
        fn CGWindowListCreateImage(rect: Rect, list: u32, window: u32, image: u32) -> Ref;
        fn CGImageGetDataProvider(img: Ref) -> Ref;
        fn CGDataProviderCopyData(p: Ref) -> Ref;
        fn CGImageGetBitsPerPixel(img: Ref) -> usize;
        fn CGImageGetBitmapInfo(img: Ref) -> u32;
        fn CGImageGetAlphaInfo(img: Ref) -> u32;
        fn CGEventCreateKeyboardEvent(src: Ref, key: u16, down: bool) -> Ref;
        fn CGEventCreateMouseEvent(src: Ref, kind: u32, at: Point, button: u32) -> Ref;
        fn CGEventCreate(src: Ref) -> Ref;
        fn CGEventGetLocation(ev: Ref) -> Point;
        fn CGWarpMouseCursorPosition(at: Point) -> i32;
        fn CGEventPost(tap: u32, ev: Ref);
        fn CGEventPostToPid(pid: i32, ev: Ref);
        fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, cb: TapCallback, info: *mut c_void) -> Ref;
        fn CGEventTapEnable(tap: Ref, on: bool);
        fn CGEventGetIntegerValueField(ev: Ref, field: u32) -> i64;
        fn CGEventGetFlags(ev: Ref) -> u64;
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGEventKeyboardSetUnicodeString(ev: Ref, len: usize, chars: *const u16);
        fn CGRequestScreenCaptureAccess() -> bool;
    }

    /// Forget TLS's old entries under Accessibility and Screen Recording. macOS ties them to one
    /// exact build, so after an update they show "on" but no longer work, and the − button may be
    /// greyed out. After this, macOS asks again and TLS can simply be switched on.
    pub fn reset_permissions() {
        for service in ["Accessibility", "ScreenCapture"] {
            let _ = std::process::Command::new("/usr/bin/tccutil").args(["reset", service, "space.hanyjr.tls"]).status();
        }
    }

    /// macOS asks the person to allow TLS, and adds TLS to the lists in System Settings.
    pub fn ask_permissions() {
        unsafe {
            if AXIsProcessTrusted() == 0 {
                let keys = [kAXTrustedCheckOptionPrompt];
                let vals = [kCFBooleanTrue];
                let opts = Cf(CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), vals.as_ptr(), 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks));
                AXIsProcessTrustedWithOptions(opts.0);
            }
            if !CGPreflightScreenCaptureAccess() {
                CGRequestScreenCaptureAccess();
            }
        }
    }

    #[link(name = "objc")]
    extern "C" {
        fn sel_registerName(name: *const std::ffi::c_char) -> Ref;
        fn objc_msgSend();
    }

    /// Show this window over every app, also over a full-screen Chrome, on every desktop.
    pub fn float_everywhere(ns_window: *mut c_void) {
        if ns_window.is_null() {
            return;
        }
        unsafe {
            let set_behavior: extern "C" fn(*mut c_void, Ref, usize) = std::mem::transmute(objc_msgSend as *const ());
            let set_level: extern "C" fn(*mut c_void, Ref, isize) = std::mem::transmute(objc_msgSend as *const ());
            // can join all spaces (1) + full-screen auxiliary (256) + stationary (16)
            set_behavior(ns_window, sel_registerName(c"setCollectionBehavior:".as_ptr()), 1 | 16 | 256);
            // status-bar level: above normal and floating windows
            set_level(ns_window, sel_registerName(c"setLevel:".as_ptr()), 25);
        }
    }

    pub fn trusted() -> bool {
        unsafe { AXIsProcessTrusted() != 0 }
    }

    pub fn can_see_screen() -> bool {
        unsafe { CGPreflightScreenCaptureAccess() }
    }

    const UTF8: u32 = 0x0800_0100;

    struct Cf(Ref);
    impl Drop for Cf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) }
            }
        }
    }
    fn cfs(s: &str) -> Cf {
        Cf(unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
    }
    fn string_of(r: Ref) -> Option<String> {
        unsafe {
            if r.is_null() || CFGetTypeID(r) != CFStringGetTypeID() {
                return None;
            }
            let n = CFStringGetLength(r);
            let mut need = 0isize;
            CFStringGetBytes(r, Range { loc: 0, len: n }, UTF8, b'?', 0, std::ptr::null_mut(), 0, &mut need);
            let mut buf = vec![0u8; need.max(0) as usize];
            let mut used = 0isize;
            CFStringGetBytes(r, Range { loc: 0, len: n }, UTF8, b'?', 0, buf.as_mut_ptr(), need, &mut used);
            buf.truncate(used.max(0) as usize);
            Some(String::from_utf8_lossy(&buf).into_owned())
        }
    }

    /// An element in another app (a button, the web page, a text).
    pub struct AxEl(Ref);
    unsafe impl Send for AxEl {}
    unsafe impl Sync for AxEl {}
    impl Clone for AxEl {
        fn clone(&self) -> Self {
            AxEl(unsafe { CFRetain(self.0) })
        }
    }
    impl Drop for AxEl {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0) }
        }
    }
    impl AxEl {
        fn own(r: Ref) -> Option<AxEl> {
            (!r.is_null()).then(|| AxEl(r))
        }
        fn borrow(r: Ref) -> Option<AxEl> {
            (!r.is_null()).then(|| AxEl(unsafe { CFRetain(r) }))
        }
        fn attr(&self, name: &str) -> Option<Cf> {
            let a = cfs(name);
            let mut out: Ref = std::ptr::null();
            let err = unsafe { AXUIElementCopyAttributeValue(self.0, a.0, &mut out) };
            (err == 0 && !out.is_null()).then(|| Cf(out))
        }
        fn text(&self, name: &str) -> Option<String> {
            self.attr(name).and_then(|v| string_of(v.0))
        }
        fn flag(&self, name: &str) -> Option<bool> {
            let v = self.attr(name)?;
            unsafe { (CFGetTypeID(v.0) == CFBooleanGetTypeID()).then(|| CFBooleanGetValue(v.0) != 0) }
        }
        fn el(&self, name: &str) -> Option<AxEl> {
            let v = self.attr(name)?;
            AxEl::borrow(v.0)
        }
        fn pid(&self) -> Option<i32> {
            let mut pid = 0;
            (unsafe { AXUIElementGetPid(self.0, &mut pid) } == 0).then_some(pid)
        }
    }
    pub type El = AxEl;

    fn app(pid: isize) -> Option<AxEl> {
        if pid <= 0 {
            return None;
        }
        let a = AxEl::own(unsafe { AXUIElementCreateApplication(pid as i32) })?;
        unsafe { AXUIElementSetMessagingTimeout(a.0, 0.5) };
        Some(a)
    }
    fn system() -> Option<AxEl> {
        AxEl::own(unsafe { AXUIElementCreateSystemWide() })
    }
    /// The window the user sees: the focused one, else the main one.
    fn front_window(pid: isize) -> Option<AxEl> {
        let a = app(pid)?;
        a.el("AXFocusedWindow").or_else(|| a.el("AXMainWindow"))
    }

    // ------------------------------------------------------------ windows (apps)

    pub fn title(pid: isize) -> String {
        front_window(pid).and_then(|w| w.text("AXTitle")).unwrap_or_default()
    }
    pub fn exists(pid: isize) -> bool {
        app(pid).and_then(|a| a.text("AXRole")).is_some()
    }
    pub fn minimized(pid: isize) -> bool {
        match front_window(pid) {
            Some(w) => w.flag("AXMinimized") == Some(true),
            None => true, // no window to look at
        }
    }
    /// Visible normal windows, front to back: (owner pid, owner app name). Needs no permission.
    fn window_owners() -> Vec<(isize, String)> {
        let mut out = Vec::new();
        unsafe {
            let list = Cf(CGWindowListCopyWindowInfo(1 | 16, 0));
            if list.0.is_null() {
                return out;
            }
            let (k_pid, k_layer, k_name) = (cfs("kCGWindowOwnerPID"), cfs("kCGWindowLayer"), cfs("kCGWindowOwnerName"));
            for i in 0..CFArrayGetCount(list.0) {
                let d = CFArrayGetValueAtIndex(list.0, i);
                let num = |k: &Cf| {
                    let v = CFDictionaryGetValue(d, k.0);
                    let mut n: i64 = 0;
                    (!v.is_null() && CFNumberGetValue(v, 4, &mut n as *mut i64 as *mut c_void) != 0).then_some(n)
                };
                if num(&k_layer) != Some(0) {
                    continue;
                }
                if let Some(pid) = num(&k_pid) {
                    let name = string_of(CFDictionaryGetValue(d, k_name.0)).unwrap_or_default();
                    out.push((pid as isize, name));
                }
            }
        }
        out
    }
    pub fn foreground() -> isize {
        // Accessibility knows the focused app; without it, the app owning the front-most window
        if let Some(p) = system().and_then(|s| s.el("AXFocusedApplication")).and_then(|a| a.pid()) {
            return p as isize;
        }
        let me = std::process::id() as isize;
        window_owners().into_iter().map(|(p, _)| p).find(|&p| p != me).unwrap_or(0)
    }
    /// Google Chrome (ahk_exe chrome.exe on Windows), by its app name.
    pub fn is_chrome(pid: isize) -> bool {
        if pid <= 0 {
            return false;
        }
        if let Some((_, name)) = window_owners().into_iter().find(|(p, _)| *p == pid) {
            return name.starts_with("Google Chrome");
        }
        app(pid).and_then(|a| a.text("AXTitle")).map(|t| t.starts_with("Google Chrome")).unwrap_or(false)
    }
    /// The front-most Chrome (used by the window's own ON button).
    pub fn front_chrome() -> isize {
        window_owners().into_iter().find(|(_, n)| n.starts_with("Google Chrome")).map(|(p, _)| p).unwrap_or(0)
    }
    /// Ask Chrome to build its accessibility tree (WM_GETOBJECT on Windows).
    pub fn wake(pid: isize) {
        if let Some(a) = app(pid) {
            let k = cfs("AXManualAccessibility");
            unsafe { AXUIElementSetAttributeValue(a.0, k.0, kCFBooleanTrue) };
        }
    }
    /// Is the point really showing Chrome (not covered by another window)?
    pub fn point_is(pid: isize, x: i32, y: i32) -> bool {
        let Some(sys) = system() else { return false };
        let mut out: Ref = std::ptr::null();
        if unsafe { AXUIElementCopyElementAtPosition(sys.0, x as f32, y as f32, &mut out) } != 0 {
            return false;
        }
        AxEl::own(out).and_then(|e| e.pid()) == Some(pid as i32)
    }
    pub fn window_rect(pid: isize) -> Option<(i32, i32, i32, i32)> {
        front_window(pid).and_then(|w| rect(&w))
    }

    /// PixelGetColor, as 0xRRGGBB (needs Screen Recording permission).
    pub fn pixel(x: i32, y: i32) -> Option<u32> {
        unsafe {
            let img = Cf(CGWindowListCreateImage(Rect { origin: Point { x: x as f64, y: y as f64 }, size: Size { w: 1.0, h: 1.0 } }, 1, 0, 0));
            if img.0.is_null() || CGImageGetBitsPerPixel(img.0) != 32 {
                return None;
            }
            let prov = CGImageGetDataProvider(img.0);
            if prov.is_null() {
                return None;
            }
            let data = Cf(CGDataProviderCopyData(prov));
            if data.0.is_null() || CFDataGetLength(data.0) < 4 {
                return None;
            }
            let p = std::slice::from_raw_parts(CFDataGetBytePtr(data.0), 4);
            let little = (CGImageGetBitmapInfo(img.0) & 0x7000) == 0x2000;
            let first = matches!(CGImageGetAlphaInfo(img.0), 2 | 4 | 6);
            let (r, g, b) = match (little, first) {
                (true, true) => (p[2], p[1], p[0]),
                (true, false) => (p[3], p[2], p[1]),
                (false, true) => (p[1], p[2], p[3]),
                (false, false) => (p[0], p[1], p[2]),
            };
            Some(((r as u32) << 16) | ((g as u32) << 8) | b as u32)
        }
    }

    fn key(down: bool) -> Cf {
        Cf(unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), 36, down) }) // 36 = Return
    }
    pub fn send_enter() {
        for d in [true, false] {
            let e = key(d);
            if !e.0.is_null() {
                unsafe { CGEventPost(0, e.0) };
            }
        }
    }
    pub fn post_enter(pid: isize) {
        for d in [true, false] {
            let e = key(d);
            if !e.0.is_null() {
                unsafe { CGEventPostToPid(pid as i32, e.0) };
            }
        }
    }
    fn mouse_click(x: f64, y: f64) {
        for kind in [1u32, 2] {
            let e = Cf(unsafe { CGEventCreateMouseEvent(std::ptr::null(), kind, Point { x, y }, 0) });
            if !e.0.is_null() {
                unsafe { CGEventPost(0, e.0) };
            }
        }
    }
    /// A real mouse click in the middle of the element; the cursor goes back where it was.
    pub fn real_click(el: &AxEl) -> Result<(), String> {
        let (l, t, r, b) = rect(el).ok_or("no position")?;
        unsafe {
            let here = Cf(CGEventCreate(std::ptr::null()));
            let back = if here.0.is_null() { None } else { Some(CGEventGetLocation(here.0)) };
            mouse_click((l + r) as f64 / 2.0, (t + b) as f64 / 2.0);
            std::thread::sleep(std::time::Duration::from_millis(10));
            if let Some(p) = back {
                CGWarpMouseCursorPosition(p);
            }
        }
        Ok(())
    }
    pub fn fine_timer(_on: bool) {}
    #[allow(dead_code)]
    pub fn show_no_activate(_h: isize, _x: i32, _y: i32) {}
    #[allow(dead_code)]
    pub fn hide(_h: isize) {}


    // ------------------------------------------------------------ RingCentral requests

    pub struct RcNote {
        pub text: String,
        pub at: (i32, i32),
        /// the other words on that same notification (who sent it, which chat)
        pub names: Vec<String>,
        /// the banner itself, to press it (a mouse click on a banner doesn't always open it)
        pub el: Option<AxEl>,
    }

    /// Every window owner (all layers): notifications sit above normal windows.
    fn all_owner_pids(name_starts: &[&str]) -> Vec<isize> {
        let mut out = Vec::new();
        unsafe {
            let list = Cf(CGWindowListCopyWindowInfo(1, 0));
            if list.0.is_null() {
                return out;
            }
            let (k_pid, k_name) = (cfs("kCGWindowOwnerPID"), cfs("kCGWindowOwnerName"));
            for i in 0..CFArrayGetCount(list.0) {
                let d = CFArrayGetValueAtIndex(list.0, i);
                let name = string_of(CFDictionaryGetValue(d, k_name.0)).unwrap_or_default();
                if !name_starts.iter().any(|n| name.starts_with(n)) {
                    continue;
                }
                let v = CFDictionaryGetValue(d, k_pid.0);
                let mut n: i64 = 0;
                if !v.is_null() && CFNumberGetValue(v, 4, &mut n as *mut i64 as *mut c_void) != 0 && !out.contains(&(n as isize)) {
                    out.push(n as isize);
                }
            }
        }
        out
    }

    /// Button text as Chrome gives it on a Mac: may have spaces around it, or be in another case.
    fn same(w: &str, text: &str) -> bool {
        w.trim().eq_ignore_ascii_case(text.trim())
    }

    fn rc_pid_any() -> Option<isize> {
        window_owners().into_iter().find(|(_, n)| n.starts_with("RingCentral")).map(|(p, _)| p)
    }

    fn rc_front() -> Option<isize> {
        let fg = foreground();
        window_owners().into_iter().find(|(p, n)| *p == fg && n.starts_with("RingCentral")).map(|(p, _)| p)
    }

    pub fn rc_open(n: &RcNote) {
        // press the banner (or the part of it that takes a press), like clicking it but reliable
        let press = cfs("AXPress");
        let mut cur = n.el.clone();
        for _ in 0..4 {
            let Some(c) = cur else { break };
            if unsafe { AXUIElementPerformAction(c.0, press.0) } == 0 {
                return;
            }
            cur = c.el("AXParent");
        }
        mouse_click(n.at.0 as f64, n.at.1 as f64);
    }

    fn type_plus_enter() {
        unsafe {
            let plus: [u16; 1] = ['+' as u16];
            for down in [true, false] {
                let e = Cf(CGEventCreateKeyboardEvent(std::ptr::null(), 0, down));
                if !e.0.is_null() {
                    CGEventKeyboardSetUnicodeString(e.0, 1, plus.as_ptr());
                    CGEventPost(0, e.0);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        send_enter();
    }

    impl Uia {
        /// macOS notification banners: the first one from RingCentral with a request word in it.
        pub fn rc_note(&self, is_req: &dyn Fn(&str) -> bool, saw: &mut dyn FnMut(String)) -> Option<RcNote> {
            for pid in all_owner_pids(&["Notification Center", "NotificationCenter"]) {
                let Some(a) = app(pid) else { continue };
                let Some(wins) = a.attr("AXWindows") else { continue };
                let roots: Vec<AxEl> = unsafe {
                    if CFGetTypeID(wins.0) != CFArrayGetTypeID() {
                        continue;
                    }
                    (0..CFArrayGetCount(wins.0)).filter_map(|i| AxEl::borrow(CFArrayGetValueAtIndex(wins.0, i))).collect()
                };
                for w in roots {
                    let mut from_rc = false;
                    let mut hit: Option<(String, AxEl)> = None;
                    let mut all_words: Vec<String> = Vec::new();
                    self.walk(&w, false, |el, n| {
                        all_words.extend(n.words.iter().cloned());
                        for t in &n.words {
                            if t.contains("RingCentral") {
                                from_rc = true;
                            }
                            if hit.is_none() && is_req(t) {
                                hit = Some((t.clone(), el.clone()));
                            }
                        }
                        Step::Go
                    });
                    if !all_words.is_empty() {
                        all_words.dedup();
                        saw(format!("Notification Center: {}", all_words.iter().take(8).cloned().collect::<Vec<_>>().join(" | ")));
                    }
                    if let (true, Some((text, el))) = (from_rc, hit) {
                        if let Some((l, t, r, b)) = rect(&el) {
                            if r > l && b > t {
                                // the banner this text sits on: the first parent at least 50 pt tall
                                let mut card = (l, t, r, b);
                                let mut cur = el.el("AXParent");
                                for _ in 0..6 {
                                    let Some(p) = cur else { break };
                                    if let Some(rc) = rect(&p) {
                                        if rc.3 - rc.1 >= 50 {
                                            card = rc;
                                            break;
                                        }
                                    }
                                    cur = p.el("AXParent");
                                }
                                let mut names = Vec::new();
                                self.walk(&w, false, |e, n| {
                                    if let Some((a, b2, c, d)) = rect(e) {
                                        let (cx, cy) = ((a + c) / 2, (b2 + d) / 2);
                                        if cx >= card.0 && cx <= card.2 && cy >= card.1 && cy <= card.3 {
                                            for x in &n.words {
                                                if *x != text && !names.contains(x) {
                                                    names.push(x.clone());
                                                }
                                            }
                                        }
                                    }
                                    Step::Go
                                });
                                return Some(RcNote { text, at: ((l + r) / 2, (t + b) / 2), names, el: Some(el) });
                            }
                        }
                    }
                }
            }
            None
        }

        /// After the banner was clicked: type + and Enter only once RingCentral shows a NEW chat
        /// (a different message box got focus, or its title names the sender). Never on a timer,
        /// so a "+" can't land in whatever chat happened to be open.
        pub fn rc_reply(&self, names: &[String]) -> Result<String, String> {
            let editable = |role: &str| matches!(role, "AXTextArea" | "AXTextField");
            let start = std::time::Instant::now();
            let deadline = start + std::time::Duration::from_millis(3000);
            let wanted: Vec<String> = names.iter().map(|n| n.trim().to_lowercase()).filter(|n| n.chars().count() >= 3 && !n.contains("ringcentral")).collect();
            // the box that had focus before (the old chat's)
            let old_box = rc_pid_any().and_then(app).and_then(|a| a.el("AXFocusedUIElement"));
            let mut front_at: Option<std::time::Duration> = None;
            let mut ready: Option<std::time::Instant> = None;
            while std::time::Instant::now() < deadline {
                if let Some(p) = rc_front() {
                    front_at.get_or_insert(start.elapsed());
                    let a = app(p);
                    let mut why = "";
                    if let Some(f) = a.as_ref().and_then(|a| a.el("AXFocusedUIElement")) {
                        let new_box = old_box.as_ref().map(|o| unsafe { CFEqual(o.0, f.0) } == 0).unwrap_or(true);
                        if new_box && f.text("AXRole").map(|r| editable(&r)).unwrap_or(false) {
                            why = "new chat's message box";
                        }
                    }
                    if why.is_empty() && !wanted.is_empty() {
                        let t = a.as_ref().and_then(|a| a.el("AXMainWindow")).and_then(|w| w.text("AXTitle")).unwrap_or_default().to_lowercase();
                        if wanted.iter().any(|w| t.contains(w.as_str())) {
                            why = "title shows the chat";
                        }
                    }
                    if !why.is_empty() {
                        if ready.get_or_insert_with(std::time::Instant::now).elapsed() >= std::time::Duration::from_millis(40) {
                            type_plus_enter();
                            return Ok(format!("in front {} ms, + at {} ms ({why})", front_at.unwrap_or_default().as_millis(), start.elapsed().as_millis()));
                        }
                    } else {
                        ready = None;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if front_at.is_none() {
                return Err("RingCentral didn't come to the front".into());
            }
            Err("didn't type: couldn't confirm the chat from the banner opened".into())
        }
    }


    /// "(3) RingCentral - Sydney Gray" -> "RingCentral - Sydney Gray" (the open chat, without the unread count)
    fn chat_of(t: &str) -> String {
        let t = t.trim();
        match t.strip_prefix('(').and_then(|r| r.split_once(')')) {
            Some((n, rest)) if n.trim().chars().all(|c| c.is_ascii_digit()) => rest.trim().to_string(),
            _ => t.to_string(),
        }
    }

    pub struct RcScan {
        pub window: isize,
        pub unread: u32,
        pub items: Vec<(String, AxEl)>,
    }

    fn unread_in(title: &str) -> u32 {
        title.trim().strip_prefix('(').and_then(|r| r.split(')').next()).and_then(|n| n.trim().parse().ok()).unwrap_or(0)
    }

    fn bring_front(pid: isize) {
        if let Some(a) = app(pid) {
            let k = cfs("AXFrontmost");
            unsafe { AXUIElementSetAttributeValue(a.0, k.0, kCFBooleanTrue) };
            if let Some(w) = a.el("AXMainWindow").or_else(|| a.el("AXFocusedWindow")) {
                let raise = cfs("AXRaise");
                unsafe { AXUIElementPerformAction(w.0, raise.0) };
            }
        }
    }

    impl Uia {
        /// Before the click: switch on RingCentral's accessibility so its message box can be seen.
        pub fn rc_prepare(&self) {
            if let Some(p) = rc_pid_any() {
                wake(p);
            }
        }

        /// Everything RingCentral's window shows (woken first), plus the unread count in its title.
        pub fn rc_scan(&self) -> Option<RcScan> {
            let pid = window_owners().into_iter().find(|(_, n)| n.starts_with("RingCentral")).map(|(p, _)| p)?;
            wake(pid);
            let w = app(pid).and_then(|a| a.el("AXMainWindow").or_else(|| a.el("AXFocusedWindow")))?;
            // unread count: the window title if it has one, else RingCentral's red badge in the Dock
            let unread = unread_in(&w.text("AXTitle").unwrap_or_default()).max(self.dock_badge());
            let mut items = Vec::new();
            self.walk(&w, false, |el, n| {
                for t in &n.words {
                    if t.len() < 400 {
                        items.push((t.clone(), el.clone()));
                    }
                }
                Step::Go
            });
            Some(RcScan { window: pid, unread, items })
        }

        fn dock_badge(&self) -> u32 {
            let Some(d) = window_owners().into_iter().find(|(_, n)| n == "Dock").and_then(|(p, _)| app(p)) else { return 0 };
            let mut badge = 0;
            self.walk(&d, false, |el, n| {
                if n.role == "AXDockItem" && n.words.iter().any(|w| w.starts_with("RingCentral")) {
                    badge = el.text("AXStatusLabel").and_then(|s| s.trim().trim_end_matches('+').parse().ok()).unwrap_or(0);
                    return Step::Stop;
                }
                Step::Go
            });
            badge
        }

        /// Open the chat an element belongs to (press it or a parent), with RingCentral in front.
        pub fn rc_open_item(&self, window: isize, el: &AxEl) -> Result<(), String> {
            bring_front(window);
            std::thread::sleep(std::time::Duration::from_millis(30));
            let press = cfs("AXPress");
            let mut cur = Some(el.clone());
            for _ in 0..6 {
                let Some(c) = cur else { break };
                if unsafe { AXUIElementPerformAction(c.0, press.0) } == 0 {
                    return Ok(());
                }
                cur = c.el("AXParent");
            }
            let (l, t, r, b) = rect(el).ok_or("the chat has no position")?;
            mouse_click((l + r) as f64 / 2.0, (t + b) as f64 / 2.0);
            Ok(())
        }

        /// Fast search for a pop-up's button (e.g. "Confirm"): starts from what has focus and from
        /// what sits in the middle of the page, and only looks inside the box around it, instead of
        /// reading the whole page (which on a Mac takes up to a second or two).
        pub fn button_near(&self, doc: &AxEl, text: &str) -> Option<AxEl> {
            let pid = doc.pid()?;
            let mut starts: Vec<AxEl> = Vec::new();
            if let Some(f) = app(pid as isize).and_then(|a| a.el("AXFocusedUIElement")) {
                starts.push(f);
            }
            if let (Some(sys), Some((l, t, r, b))) = (system(), rect(doc)) {
                for fy in [0.5f32, 0.4, 0.6, 0.3, 0.7] {
                    let (x, y) = ((l + r) as f32 / 2.0, t as f32 + (b - t) as f32 * fy);
                    let mut out: Ref = std::ptr::null();
                    if unsafe { AXUIElementCopyElementAtPosition(sys.0, x, y, &mut out) } == 0 {
                        if let Some(e) = AxEl::own(out) {
                            if e.pid() == Some(pid) {
                                starts.push(e);
                            }
                        }
                    }
                }
            }
            for st in starts {
                let mut cur = Some(st);
                for depth in 0..9 {
                    let Some(c) = cur else { break };
                    if depth == 0 || depth == 3 || depth == 5 || depth == 8 {
                        if let Some(b) = self.button_in(&c, text, 500) {
                            return Some(b);
                        }
                    }
                    if unsafe { CFEqual(c.0, doc.0) } != 0 {
                        break;
                    }
                    cur = c.el("AXParent");
                }
            }
            None
        }

        /// Names of the buttons on the page (for the log, when Confirm can't be found).
        pub fn button_names(&self, doc: &AxEl) -> Vec<String> {
            let mut v: Vec<String> = Vec::new();
            self.walk(doc, true, |_, n| {
                if n.role == "AXButton" {
                    let label = n.words.iter().find(|w| !w.trim().is_empty()).cloned().unwrap_or_else(|| "(no name)".into());
                    if !v.contains(&label) {
                        v.push(label);
                    }
                    if v.len() >= 40 {
                        return Step::Stop;
                    }
                }
                Step::Go
            });
            v
        }

        fn button_in(&self, root: &AxEl, text: &str, limit: usize) -> Option<AxEl> {
            let mut stack = vec![root.clone()];
            let mut seen = 0;
            while let Some(e) = stack.pop() {
                seen += 1;
                if seen > limit {
                    return None;
                }
                let Some(n) = self.node(&e) else { continue };
                if n.role == "AXButton" && n.words.iter().any(|w| same(w, text)) {
                    return Some(e);
                }
                stack.extend(n.kids);
            }
            None
        }
    }

    // ------------------------------------------------------------ Option+S / Option+Shift+S

    #[derive(Debug, Clone, Copy)]
    pub enum Hot {
        Toggle(isize),
        Check(isize),
    }
    static HOT: OnceLock<Sender<Hot>> = OnceLock::new();
    static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static SWALLOWED: AtomicBool = AtomicBool::new(false);
    const KEY_S: i64 = 1;
    const ALT: u64 = 0x0008_0000;
    const SHIFT: u64 = 0x0002_0000;
    const CTRL: u64 = 0x0004_0000;
    const CMD: u64 = 0x0010_0000;

    extern "C" fn tap_cb(_proxy: Ref, kind: u32, event: Ref, _info: *mut c_void) -> Ref {
        unsafe {
            // the system switches a slow tap off: switch it back on
            if kind == 0xFFFF_FFFE || kind == 0xFFFF_FFFF {
                let t = TAP.load(Ordering::SeqCst);
                if !t.is_null() {
                    CGEventTapEnable(t, true);
                }
                return event;
            }
            if CGEventGetIntegerValueField(event, 9) != KEY_S {
                return event;
            }
            if kind == 11 {
                // key up of a swallowed S
                return if SWALLOWED.swap(false, Ordering::SeqCst) { std::ptr::null() } else { event };
            }
            if kind != 10 {
                return event;
            }
            let flags = CGEventGetFlags(event);
            if flags & ALT == 0 || flags & (CTRL | CMD) != 0 {
                return event;
            }
            if CGEventGetIntegerValueField(event, 8) != 0 || SWALLOWED.load(Ordering::SeqCst) {
                return if SWALLOWED.load(Ordering::SeqCst) { std::ptr::null() } else { event }; // key-repeat while held
            }
            let fg = foreground();
            if !is_chrome(fg) {
                return event; // other apps get Option+S as normal
            }
            SWALLOWED.store(true, Ordering::SeqCst);
            if let Some(tx) = HOT.get() {
                let _ = tx.send(if flags & SHIFT != 0 { Hot::Check(fg) } else { Hot::Toggle(fg) });
            }
            std::ptr::null()
        }
    }

    pub fn start_hotkeys(tx: Sender<Hot>) -> Result<(), String> {
        HOT.set(tx).map_err(|_| "already started".to_string())?;
        if !trusted() {
            // start Option+S as soon as TLS is allowed, no reopening needed
            std::thread::spawn(|| {
                while !trusted() {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                let _ = start_tap();
            });
            return Err("Allow TLS under Accessibility".into());
        }
        start_tap()
    }

    fn start_tap() -> Result<(), String> {
        let (ok_tx, ok_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            // session tap, head insert, active (can swallow), key down + key up
            let tap = CGEventTapCreate(1, 0, 0, (1 << 10) | (1 << 11), tap_cb, std::ptr::null_mut());
            let _ = ok_tx.send(!tap.is_null());
            if tap.is_null() {
                return;
            }
            TAP.store(tap as *mut c_void, Ordering::SeqCst);
            let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);
            CFRunLoopRun();
        });
        match ok_rx.recv() {
            Ok(true) => Ok(()),
            _ => Err("Option + S couldn't be set up. Allow TLS under Accessibility, or use the ON button.".into()),
        }
    }

    // ------------------------------------------------------------ the page

    pub fn rect(el: &AxEl) -> Option<(i32, i32, i32, i32)> {
        let mut p = Point::default();
        let mut s = Size::default();
        unsafe {
            let pv = el.attr("AXPosition")?;
            let sv = el.attr("AXSize")?;
            if AXValueGetValue(pv.0, 1, &mut p as *mut Point as *mut c_void) == 0 || AXValueGetValue(sv.0, 2, &mut s as *mut Size as *mut c_void) == 0 {
                return None;
            }
        }
        Some((p.x.round() as i32, p.y.round() as i32, (p.x + s.w).round() as i32, (p.y + s.h).round() as i32))
    }
    pub fn name(el: &AxEl) -> String {
        ["AXTitle", "AXDescription", "AXValue"].iter().filter_map(|a| el.text(a)).find(|t| !t.is_empty()).unwrap_or_default()
    }
    pub fn enabled(el: &AxEl) -> bool {
        el.flag("AXEnabled") != Some(false)
    }
    pub fn usable(el: &AxEl) -> bool {
        enabled(el) && rect(el).map(|r| r.2 > r.0 && r.3 > r.1).unwrap_or(false)
    }
    /// Element.Click(): the press action, else a real click in its middle.
    pub fn click(el: &AxEl) -> Result<(), String> {
        let a = cfs("AXPress");
        if unsafe { AXUIElementPerformAction(el.0, a.0) } == 0 {
            return Ok(());
        }
        let (l, t, r, b) = rect(el).ok_or("the button has no position")?;
        mouse_click((l + r) as f64 / 2.0, (t + b) as f64 / 2.0);
        Ok(())
    }

    const NODE_LIMIT: usize = 15_000;

    struct Node {
        role: String,
        words: Vec<String>,
        classes: Vec<String>,
        kids: Vec<AxEl>,
    }

    pub struct Uia {
        keys: Cf, // [AXRole, AXTitle, AXDescription, AXValue, AXChildren, AXDOMClassList]
    }

    impl Uia {
        pub fn new() -> Result<Uia, String> {
            if unsafe { AXIsProcessTrusted() } == 0 {
                return Err("Allow TLS in System Settings, Privacy & Security, Accessibility.".into());
            }
            let names = ["AXRole", "AXTitle", "AXDescription", "AXValue", "AXChildren", "AXDOMClassList"].map(cfs);
            let refs: Vec<Ref> = names.iter().map(|c| c.0).collect();
            let keys = Cf(unsafe { CFArrayCreate(std::ptr::null(), refs.as_ptr(), refs.len() as isize, &kCFTypeArrayCallBacks) });
            if keys.0.is_null() {
                return Err("macOS Accessibility isn't available".into());
            }
            Ok(Uia { keys })
        }

        fn node(&self, el: &AxEl) -> Option<Node> {
            let mut out: Ref = std::ptr::null();
            if unsafe { AXUIElementCopyMultipleAttributeValues(el.0, self.keys.0, 0, &mut out) } != 0 || out.is_null() {
                return None;
            }
            let vals = Cf(out);
            unsafe {
                let n = CFArrayGetCount(vals.0);
                let get = |i: isize| if i < n { CFArrayGetValueAtIndex(vals.0, i) } else { std::ptr::null() };
                let strings = |r: Ref| -> Vec<String> {
                    if r.is_null() || CFGetTypeID(r) != CFArrayGetTypeID() {
                        return vec![];
                    }
                    (0..CFArrayGetCount(r)).filter_map(|i| string_of(CFArrayGetValueAtIndex(r, i))).collect()
                };
                let mut kids = Vec::new();
                let ch = get(4);
                if !ch.is_null() && CFGetTypeID(ch) == CFArrayGetTypeID() {
                    for i in 0..CFArrayGetCount(ch) {
                        if let Some(k) = AxEl::borrow(CFArrayGetValueAtIndex(ch, i)) {
                            kids.push(k);
                        }
                    }
                }
                Some(Node {
                    role: string_of(get(0)).unwrap_or_default(),
                    words: (1..4).filter_map(|i| string_of(get(i))).filter(|s| !s.is_empty()).collect(),
                    classes: strings(get(5)),
                    kids,
                })
            }
        }

        /// Walk from `root`. `hit` returns Some(stop?) to collect: true stops the walk.
        fn walk(&self, root: &AxEl, last_first: bool, mut visit: impl FnMut(&AxEl, &Node) -> Step) {
            let mut stack = vec![root.clone()];
            let mut seen = 0usize;
            while let Some(el) = stack.pop() {
                seen += 1;
                if seen > NODE_LIMIT {
                    return;
                }
                let Some(node) = self.node(&el) else { continue };
                match visit(&el, &node) {
                    Step::Stop => return,
                    Step::Skip => continue,
                    Step::Go => {}
                }
                if last_first {
                    stack.extend(node.kids);
                } else {
                    stack.extend(node.kids.into_iter().rev());
                }
            }
        }

        /// The web page: root.ElementExist({Type: "Document"}) is the AXWebArea on a Mac.
        pub fn doc(&self, pid: isize) -> Option<AxEl> {
            let w = front_window(pid)?;
            let mut found = None;
            self.walk(&w, false, |el, n| {
                if n.role == "AXWebArea" {
                    found = Some(el.clone());
                    Step::Stop
                } else {
                    Step::Go
                }
            });
            found
        }

        pub fn url(&self, doc: &AxEl) -> String {
            let Some(v) = doc.attr("AXURL") else { return String::new() };
            unsafe {
                if CFGetTypeID(v.0) == CFURLGetTypeID() {
                    string_of(CFURLGetString(v.0)).unwrap_or_default()
                } else {
                    string_of(v.0).unwrap_or_default()
                }
            }
        }

        fn find_button(&self, doc: &AxEl, last_first: bool, matches: impl Fn(&str) -> bool) -> Option<AxEl> {
            let mut found = None;
            self.walk(doc, last_first, |el, n| {
                if n.role == "AXButton" && n.words.iter().any(|w| matches(w)) {
                    found = Some(el.clone());
                    Step::Stop
                } else {
                    Step::Go
                }
            });
            found
        }

        /// A button by name: `substring` = matchmode "Substring" (same case), otherwise the exact name.
        pub fn button(&self, doc: &AxEl, text: &str, substring: bool) -> Option<AxEl> {
            self.find_button(doc, false, |w| if substring { w.to_lowercase().contains(&text.to_lowercase()) } else { same(w, text) })
        }

        /// FindLast(doc, {Type: "Button", Name: text}): exact name, searched from the end of the page.
        pub fn button_last(&self, doc: &AxEl, text: &str) -> Option<AxEl> {
            self.find_button(doc, true, |w| same(w, text))
        }

        /// The text of every element whose class contains `class` (Chrome shows classes as AXDOMClassList).
        pub fn texts_by_class(&self, doc: &AxEl, class: &str) -> Vec<String> {
            let mut boxes = Vec::new();
            self.walk(doc, false, |el, n| {
                if n.classes.iter().any(|c| c.contains(class)) {
                    boxes.push(el.clone());
                    Step::Skip
                } else {
                    Step::Go
                }
            });
            boxes
                .iter()
                .map(|b| {
                    let mut parts: Vec<String> = Vec::new();
                    self.walk(b, false, |_, n| {
                        if n.role == "AXStaticText" || n.kids.is_empty() {
                            parts.extend(n.words.iter().cloned());
                        }
                        Step::Go
                    });
                    parts.dedup();
                    parts.join(" ")
                })
                .filter(|t| !t.is_empty())
                .collect()
        }

        /// Texts on the page that contain any of `parts` (any case).
        pub fn texts_by_name(&self, doc: &AxEl, parts: &[&str]) -> Vec<String> {
            let wants: Vec<String> = parts.iter().map(|p| p.to_lowercase()).collect();
            let mut out = Vec::new();
            self.walk(doc, false, |_, n| {
                for w in &n.words {
                    let low = w.to_lowercase();
                    if wants.iter().any(|p| low.contains(p.as_str())) && !out.contains(w) {
                        out.push(w.clone());
                    }
                }
                Step::Go
            });
            out
        }
    }

    enum Step {
        Go,
        Skip,
        Stop,
    }
}

#[cfg(not(target_os = "macos"))]
pub fn ask_permissions() {}
#[cfg(not(target_os = "macos"))]
pub fn reset_permissions() {}
#[cfg(not(target_os = "macos"))]
pub fn trusted() -> bool {
    true
}
#[cfg(not(target_os = "macos"))]
pub fn can_see_screen() -> bool {
    true
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod imp {
    //! Other systems: the sniper needs Windows UI Automation or macOS Accessibility.
    #![allow(dead_code)]
    use std::sync::mpsc::Sender;
    pub type El = ();
    pub const UNSUPPORTED: &str = "TLS works on Windows and Mac.";
    #[derive(Debug, Clone, Copy)]
    pub enum Hot {
        Toggle(isize),
        Check(isize),
    }
    pub struct Uia;
    impl Uia {
        pub fn new() -> Result<Uia, String> {
            Err(UNSUPPORTED.into())
        }
        pub fn doc(&self, _h: isize) -> Option<El> {
            None
        }
        pub fn url(&self, _d: &El) -> String {
            String::new()
        }
        pub fn button(&self, _d: &El, _t: &str, _s: bool) -> Option<El> {
            None
        }
        pub fn button_near(&self, _d: &El, _t: &str) -> Option<El> {
            None
        }
        pub fn button_names(&self, _d: &El) -> Vec<String> {
            Vec::new()
        }
        pub fn button_last(&self, _d: &El, _t: &str) -> Option<El> {
            None
        }
        pub fn texts_by_class(&self, _d: &El, _c: &str) -> Vec<String> {
            vec![]
        }
        pub fn texts_by_name(&self, _d: &El, _p: &[&str]) -> Vec<String> {
            vec![]
        }
    }
    pub fn rect(_e: &El) -> Option<(i32, i32, i32, i32)> {
        None
    }
    pub fn name(_e: &El) -> String {
        String::new()
    }
    pub fn real_click(_e: &El) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub fn usable(_e: &El) -> bool {
        false
    }
    pub fn enabled(_e: &El) -> bool {
        false
    }
    pub fn click(_e: &El) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub fn title(_h: isize) -> String {
        String::new()
    }
    pub fn exists(_h: isize) -> bool {
        false
    }
    pub fn minimized(_h: isize) -> bool {
        false
    }
    pub fn foreground() -> isize {
        0
    }
    pub fn front_chrome() -> isize {
        0
    }
    pub fn wake(_h: isize) {}
    pub fn point_is(_h: isize, _x: i32, _y: i32) -> bool {
        false
    }
    pub fn window_rect(_h: isize) -> Option<(i32, i32, i32, i32)> {
        None
    }
    pub fn pixel(_x: i32, _y: i32) -> Option<u32> {
        None
    }
    pub fn send_enter() {}
    pub fn post_enter(_h: isize) {}
    pub fn fine_timer(_on: bool) {}
    pub fn show_no_activate(_h: isize, _x: i32, _y: i32) {}
    pub fn hide(_h: isize) {}
    pub fn start_hotkeys(_tx: Sender<Hot>) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }
    pub struct RcNote {
        pub text: String,
        pub at: (i32, i32),
        /// the other words on that same notification (who sent it, which chat)
        pub names: Vec<String>,
    }
    pub fn rc_open(_n: &RcNote) {}
    pub struct RcScan {
        pub window: isize,
        pub unread: u32,
        pub items: Vec<(String, El)>,
    }
    impl Uia {
        pub fn rc_note(&self, _is_req: &dyn Fn(&str) -> bool, _saw: &mut dyn FnMut(String)) -> Option<RcNote> {
            None
        }
        pub fn rc_reply(&self, _names: &[String]) -> Result<String, String> {
            Err(UNSUPPORTED.into())
        }
        pub fn rc_prepare(&self) {}
        pub fn rc_scan(&self) -> Option<RcScan> {
            None
        }
        pub fn rc_open_item(&self, _window: isize, _el: &El) -> Result<(), String> {
            Err(UNSUPPORTED.into())
        }
    }
}

pub use imp::*;
