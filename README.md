# TLS (Tapline Sniper)

LeadSniper.ahk (v2.1, fast mode) as a small Windows app. No spot to pick: it finds the
**New leads** button by itself through Windows UI Automation and watches its colour.

- **Alt + S** in Chrome: on / off (locks to that Chrome window). A "Sniper on / off" note shows bottom-left of Chrome for 1.5 s.
- **Alt + Shift + S** in Chrome: check what the app can see.
- When New leads turns yellow: one click, a 250–400 ms wait, then Confirm (or Enter). Never more than once every 3 seconds.
- "New lead #… was assigned to you" -> presses "Take lead request" once.
- "Please add at least one PQ" / "lead limit reached" -> turns itself off.
- Only on bo.travelbusinessclass.com/leads|experts and *.tmgbo.com pages.
- Every shot is timed in LeadSniper.log (same format as the AHK log).
- **RC** switch: when a RingCentral notification says "Request" or "Req", TLS clicks it (opens that chat), types **+** and presses Enter. Only types once RingCentral is in front with its message box ready.

Updates: TLS checks for a new version on start and every 3 hours; a gold dot on ⋯ means one is ready, and **Update** installs it and reopens TLS.

The window is a small bar. Hide it (the - button or minimize) and it leaves the taskbar and
keeps running in the tray; click the tray icon to bring it back.

Build: `npm install`, then `npx tauri build` on Windows.
