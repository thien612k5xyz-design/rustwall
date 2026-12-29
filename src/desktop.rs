use std::ptr;

use windows::core::{w, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MapWindowPoints, RedrawWindow, HDC, HMONITOR,
    MONITORINFO, MONITORINFOEXW, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GetWindowLongPtrW, IsWindow, SendMessageTimeoutW,
    SetParent, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, GWL_STYLE, SMTO_NORMAL,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_SHOWWINDOW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

const PROGMAN_SPAWN_WORKERW: u32 = 0x052C;
const MONITORINFOF_PRIMARY: u32 = 1;

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub index: usize,
    pub rect: RECT,
    pub is_primary: bool,
    #[allow(dead_code)]
    pub name: String,
}

impl MonitorInfo {
    pub fn width(&self) -> i32 {
        (self.rect.right - self.rect.left).max(1)
    }

    pub fn height(&self) -> i32 {
        (self.rect.bottom - self.rect.top).max(1)
    }

    pub fn label_vi(&self) -> String {
        let tag = if self.is_primary { " (chính)" } else { "" };
        format!(
            "Màn hình {} - {}×{}{}",
            self.index + 1,
            self.width(),
            self.height(),
            tag
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DesktopHost {
    pub parent: HWND,
    pub insert_after: Option<HWND>,
    pub raised_desktop: bool,
    pub progman: HWND,
    pub child_workerw: Option<HWND>,
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut monitors: Vec<MonitorInfo> = Vec::new();
    unsafe extern "system" fn callback(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<MonitorInfo>);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut info as *mut _ as *mut MONITORINFO).as_bool() {
            let end = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..end]);
            let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;
            list.push(MonitorInfo {
                index: list.len(),
                rect: info.monitorInfo.rcMonitor,
                is_primary,
                name,
            });
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut monitors as *mut _ as isize),
        );
    }

    // Keep deterministic order: primary first or left-to-right.
    monitors.sort_by_key(|m| (!m.is_primary, m.rect.left, m.rect.top));
    for (i, m) in monitors.iter_mut().enumerate() {
        m.index = i;
    }
    monitors
}

pub fn virtual_screen_rect(monitors: &[MonitorInfo]) -> RECT {
    if monitors.is_empty() {
        return RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
    }
    let mut r = monitors[0].rect;
    for m in &monitors[1..] {
        r.left = r.left.min(m.rect.left);
        r.top = r.top.min(m.rect.top);
        r.right = r.right.max(m.rect.right);
        r.bottom = r.bottom.max(m.rect.bottom);
    }
    r
}

fn find_legacy_workerw() -> Option<HWND> {
    struct SearchCtx {
        found: Option<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut SearchCtx);
        let shell_view = FindWindowExW(Some(hwnd), None, w!("SHELLDLL_DefView"), None);
        if shell_view.map(|h| !h.is_invalid()).unwrap_or(false) {
            if let Ok(worker) = FindWindowExW(None, Some(hwnd), w!("WorkerW"), None) {
                if !worker.is_invalid() {
                    ctx.found = Some(worker);
                    return BOOL(0);
                }
            }
        }
        BOOL(1)
    }

    let mut ctx = SearchCtx { found: None };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.found
}

fn has_noredirection_bitmap(hwnd: HWND) -> bool {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        (ex & WS_EX_NOREDIRECTIONBITMAP.0) != 0
    }
}

/// Discovers and prepares the desktop wallpaper host on both:
/// - Windows 11 24H2+ / 26300 Raised Desktop (Progman with WS_EX_NOREDIRECTIONBITMAP)
/// - Windows 10 / Windows 11 <=23H2 legacy WorkerW sibling
pub fn prepare_desktop_host() -> Option<DesktopHost> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).ok()?;
        if progman.is_invalid() {
            return None;
        }

        // Trigger Explorer to raise/split desktop wallpaper layers.
        let mut _result = 0usize;
        let _ = SendMessageTimeoutW(
            progman,
            PROGMAN_SPAWN_WORKERW,
            WPARAM(0x0D),
            LPARAM(0x01),
            SMTO_NORMAL,
            1000,
            Some(&mut _result),
        );

        let raised = has_noredirection_bitmap(progman);

        if raised {
            // In Windows 11 24H2+, SHELLDLL_DefView and WorkerW live as children of Progman.
            let mut shell_view = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
                .ok()
                .filter(|h| !h.is_invalid());
            let mut child_workerw = FindWindowExW(Some(progman), None, w!("WorkerW"), None)
                .ok()
                .filter(|h| !h.is_invalid());

            // Some 24H2 builds only spawn the child WorkerW after a second (0, 0) message.
            if child_workerw.is_none() {
                let _ = SendMessageTimeoutW(
                    progman,
                    PROGMAN_SPAWN_WORKERW,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_NORMAL,
                    1000,
                    Some(&mut _result),
                );
                shell_view = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
                    .ok()
                    .filter(|h| !h.is_invalid());
                child_workerw = FindWindowExW(Some(progman), None, w!("WorkerW"), None)
                    .ok()
                    .filter(|h| !h.is_invalid());
            }

            // Even if child_workerw hasn't appeared (e.g. solid-color wallpaper),
            // parenting directly under Progman right behind SHELLDLL_DefView works.
            return Some(DesktopHost {
                parent: progman,
                insert_after: shell_view,
                raised_desktop: true,
                progman,
                child_workerw,
            });
        }

        // Classic pre-24H2 WorkerW approach.
        if let Some(workerw) = find_legacy_workerw() {
            return Some(DesktopHost {
                parent: workerw,
                insert_after: None,
                raised_desktop: false,
                progman,
                child_workerw: None,
            });
        }

        // Fallback: retry with (0, 0).
        let _ = SendMessageTimeoutW(
            progman,
            PROGMAN_SPAWN_WORKERW,
            WPARAM(0),
            LPARAM(0),
            SMTO_NORMAL,
            1000,
            Some(&mut _result),
        );
        if let Some(workerw) = find_legacy_workerw() {
            return Some(DesktopHost {
                parent: workerw,
                insert_after: None,
                raised_desktop: false,
                progman,
                child_workerw: None,
            });
        }

        // Last-resort fallback: attach to Progman behind SHELLDLL_DefView.
        let shell_view = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
            .ok()
            .filter(|h| !h.is_invalid());
        Some(DesktopHost {
            parent: progman,
            insert_after: shell_view,
            raised_desktop: true,
            progman,
            child_workerw: None,
        })
    }
}

/// Converts a virtual screen RECT into client coordinates relative to `parent`.
pub fn screen_rect_to_parent_client(parent: HWND, rect: RECT) -> (i32, i32, i32, i32) {
    let mut pts = [
        POINT {
            x: rect.left,
            y: rect.top,
        },
        POINT {
            x: rect.right,
            y: rect.bottom,
        },
    ];
    unsafe {
        let _ = MapWindowPoints(None, Some(parent), &mut pts);
    }
    let w = (pts[1].x - pts[0].x).max(1);
    let h = (pts[1].y - pts[0].y).max(1);
    (pts[0].x, pts[0].y, w, h)
}

/// Attaches `hwnd` into the desktop host behind desktop icons and sizes it to `screen_rect`.
pub fn attach_wallpaper_window(hwnd: HWND, host: DesktopHost, screen_rect: RECT) {
    unsafe {
        // Ensure child style and pass-through flags are set cleanly.
        let cur_style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let new_style = (cur_style & !WS_POPUP.0)
            | WS_CHILD.0
            | WS_VISIBLE.0
            | WS_CLIPSIBLINGS.0
            | WS_CLIPCHILDREN.0;
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, new_style as isize);

        let cur_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let mut new_ex = cur_ex | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0;
        if host.raised_desktop {
            // DirectComposition renders seamlessly inside a layered or redirection-less child
            // of Progman on Windows 11 24H2+. Keep WS_EX_NOREDIRECTIONBITMAP so no extra GDI
            // bitmap buffer is allocated in system RAM!
            new_ex = (new_ex & !WS_EX_LAYERED.0) | WS_EX_NOREDIRECTIONBITMAP.0;
        } else {
            new_ex = (new_ex & !WS_EX_LAYERED.0) | WS_EX_NOREDIRECTIONBITMAP.0;
        }
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex as isize);

        let _ = SetParent(hwnd, Some(host.parent));
        let (x, y, w, h) = screen_rect_to_parent_client(host.parent, screen_rect);
        let _ = SetWindowPos(
            hwnd,
            host.insert_after,
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
        );
    }
}

/// Ensures the wallpaper window stays strictly below `SHELLDLL_DefView` (useful after shell updates).
pub fn ensure_z_order(hwnd: HWND, host: &DesktopHost) {
    if !host.raised_desktop {
        return;
    }
    unsafe {
        if !IsWindow(Some(host.progman)).as_bool() {
            return;
        }
        let shell_view = FindWindowExW(Some(host.progman), None, w!("SHELLDLL_DefView"), None)
            .ok()
            .filter(|h| !h.is_invalid());
        if let Some(sv) = shell_view {
            let _ = SetWindowPos(
                hwnd,
                Some(sv),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE
                    | SWP_NOOWNERZORDER
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
            );
        }
    }
}

pub fn refresh_desktop(host: Option<DesktopHost>) {
    unsafe {
        let progman = host
            .map(|h| h.progman)
            .or_else(|| FindWindowW(w!("Progman"), None).ok())
            .filter(|h| !h.is_invalid());
        if let Some(pm) = progman {
            let _ = RedrawWindow(
                Some(pm),
                Some(ptr::null()),
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
            );
        }
    }
}

pub fn is_host_valid(host: &DesktopHost) -> bool {
    unsafe { IsWindow(Some(host.parent)).as_bool() && IsWindow(Some(host.progman)).as_bool() }
}

pub fn default_window_ex_style() -> WINDOW_EX_STYLE {
    WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT
}

pub fn default_window_style() -> WINDOW_STYLE {
    WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN
}
