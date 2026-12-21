//! Windows layer: UI Automation (what UIA.ahk does), one-pixel colour reads, Enter, the
//! Alt+S / Alt+Shift+S keys (only while Chrome is the active window, like #HotIf) and the
//! on/off note. On other systems everything here reports "not available".

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::OnceLock;
    use uiautomation::patterns::{UIInvokePattern, UILegacyIAccessiblePattern, UITogglePattern};
    use uiautomation::types::{Handle, PropertyConditionFlags, TreeScope, UIProperty};
    use uiautomation::variants::Variant;
    use uiautomation::{UIAutomation, UIElement};
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_KEYBOARD, INPUT_MOUSE, KEYEVENTF_KEYUP, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowRect,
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

    /// Is this window a Chrome window (ahk_exe chrome.exe)?
    pub fn is_chrome(hwnd: isize) -> bool {
        if hwnd == 0 {
            return false;
        }
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd as HWND, &mut pid);
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(h);
            ok && String::from_utf16_lossy(&buf[..len as usize]).to_lowercase().ends_with("\\chrome.exe")
        }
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

#[cfg(not(target_os = "windows"))]
mod imp {
    //! Other systems: the sniper needs Windows UI Automation.
    #![allow(dead_code)]
    use std::sync::mpsc::Sender;
    pub type El = ();
    pub const UNSUPPORTED: &str = "Tapline Sniper works on Windows only.";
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
}

pub use imp::*;
