use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HFONT, OUT_DEFAULT_PRECIS,
    COLOR_WINDOW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{TBM_SETPOS, TBM_SETRANGE, TRACKBAR_CLASSW};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetDlgItem, IsWindow, RegisterClassExW,
    SendMessageW, SetForegroundWindow, SetWindowTextW, ShowWindow, BM_GETCHECK, BM_SETCHECK,
    BS_AUTOCHECKBOX, BS_PUSHBUTTON, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL,
    CB_RESETCONTENT, CB_SETCURSEL, CBN_SELCHANGE, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT,
    ES_READONLY, HMENU, LBN_DBLCLK, LBS_NOTIFY, LBS_NOINTEGRALHEIGHT, LB_ADDSTRING,
    LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, SW_RESTORE, SW_SHOW, WM_CLOSE, WM_COMMAND,
    WM_DESTROY, WM_HSCROLL, WM_SETFONT, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::config::{
    display_name, is_autostart_enabled, to_wide_null, Config, FitMode, GpuMode, MonitorTarget,
};
use crate::desktop::enumerate_monitors;

const UI_CLASS: PCWSTR = w!("RustWallControlUI");
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;
const TBM_GETPOS: u32 = 0x0400;

pub const ID_BTN_PICK: usize = 1001;
pub const ID_BTN_APPLY: usize = 1002;
pub const ID_BTN_PAUSE: usize = 1003;
pub const ID_BTN_STOP: usize = 1004;
pub const ID_BTN_REMOVE: usize = 1005;
pub const ID_LIST_RECENT: usize = 1006;
pub const ID_COMBO_FIT: usize = 1007;
pub const ID_COMBO_GPU: usize = 1008;
pub const ID_COMBO_MONITOR: usize = 1009;
pub const ID_COMBO_SPEED: usize = 1010;
pub const ID_CHK_MUTE: usize = 1011;
pub const ID_SLIDER_VOL: usize = 1012;
pub const ID_CHK_EXIT_BATTERY: usize = 1013;
pub const ID_CHK_AUTOSTART: usize = 1014;
pub const ID_LBL_STATUS: usize = 1015;
pub const ID_LBL_VOL_VAL: usize = 1016;
pub const ID_EDIT_CURRENT: usize = 1017;
pub const ID_COMBO_FPS: usize = 1018;

pub const WM_APP_UI_ACTION: u32 = 0x8000 + 30;
pub const WM_APP_UI_CLOSED: u32 = 0x8000 + 31;

const SPEED_OPTIONS: &[(u32, &str)] = &[
    (50, "0.5x"),
    (75, "0.75x"),
    (100, "1.0x (Chuẩn)"),
    (125, "1.25x"),
    (150, "1.5x"),
    (200, "2.0x"),
];

pub struct ControlPanel {
    pub hwnd: HWND,
    app_hwnd: HWND,
    font: HFONT,
    font_bold: HFONT,
    updating: bool,
}

static GLOBAL_APP_HWND: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn ui_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            let notify_ok = match id {
                ID_LIST_RECENT => code == LBN_DBLCLK,
                ID_COMBO_FIT | ID_COMBO_GPU | ID_COMBO_MONITOR | ID_COMBO_SPEED | ID_COMBO_FPS => {
                    code == CBN_SELCHANGE
                }
                _ => true,
            };
            let app = GLOBAL_APP_HWND.load(Ordering::Relaxed);
            if notify_ok && app != 0 {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(HWND(app as *mut _)),
                    WM_APP_UI_ACTION,
                    WPARAM(id),
                    lparam,
                );
            }
            LRESULT(0)
        }
        WM_HSCROLL => {
            let app = GLOBAL_APP_HWND.load(Ordering::Relaxed);
            if app != 0 {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(HWND(app as *mut _)),
                    WM_APP_UI_ACTION,
                    WPARAM(ID_SLIDER_VOL),
                    lparam,
                );
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let app = GLOBAL_APP_HWND.load(Ordering::Relaxed);
            if app != 0 {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(HWND(app as *mut _)),
                    WM_APP_UI_CLOSED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn pick_video_file(owner: HWND) -> Option<String> {
    // Double-null terminated filter string.
    let filter: Vec<u16> = "Tệp video (*.mp4;*.mov;*.mkv;*.webm;*.avi;*.wmv)\0*.mp4;*.mov;*.mkv;*.webm;*.avi;*.wmv;*.m4v\0Tất cả tệp (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title = to_wide_null("Chọn video làm hình nền động");
    let mut file_buf = vec![0u16; 4096];

    let mut ofn = OPENFILENAMEW::default();
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = PCWSTR(filter.as_ptr());
    ofn.lpstrFile = PWSTR(file_buf.as_mut_ptr());
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrTitle = PCWSTR(title.as_ptr());
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY;

    unsafe {
        if GetOpenFileNameW(&mut ofn).as_bool() {
            let end = file_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(file_buf.len());
            Some(String::from_utf16_lossy(&file_buf[..end]))
        } else {
            None
        }
    }
}

pub fn current_ram_mb() -> f64 {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS::default();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb).as_bool() {
            (pmc.WorkingSetSize as f64) / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

impl ControlPanel {
    pub fn open_or_focus(existing: &mut Option<Self>, app_hwnd: HWND, cfg: &Config) -> Option<HWND> {
        if let Some(panel) = existing.as_ref() {
            unsafe {
                if IsWindow(Some(panel.hwnd)).as_bool() {
                    let _ = ShowWindow(panel.hwnd, SW_RESTORE);
                    let _ = SetForegroundWindow(panel.hwnd);
                    return Some(panel.hwnd);
                }
            }
        }
        *existing = None;
        let panel = Self::create(app_hwnd, cfg)?;
        let hwnd = panel.hwnd;
        *existing = Some(panel);
        Some(hwnd)
    }

    fn create(app_hwnd: HWND, cfg: &Config) -> Option<Self> {
        unsafe {
            GLOBAL_APP_HWND.store(app_hwnd.0 as isize, Ordering::Relaxed);
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(ui_wnd_proc),
                hInstance: hinst.into(),
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut _),
                lpszClassName: UI_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let dpi = GetDpiForWindow(app_hwnd).max(96) as i32;
            let s = |v: i32| -> i32 { (v * dpi + 48) / 96 };

            let hwnd = CreateWindowExW(
                Default::default(),
                UI_CLASS,
                w!("RustWall - Hình nền động (Siêu nhẹ)"),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                s(540),
                s(530),
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .ok()?;

            let font_name = to_wide_null("Segoe UI");
            let font = CreateFontW(
                -s(13),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                PCWSTR(font_name.as_ptr()),
            );
            let font_bold = CreateFontW(
                -s(13),
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                PCWSTR(font_name.as_ptr()),
            );

            let make = |class: PCWSTR,
                        text: &str,
                        style: u32,
                        x: i32,
                        y: i32,
                        w_: i32,
                        h_: i32,
                        id: usize,
                        use_bold: bool| {
                let tw = to_wide_null(text);
                let ctrl = CreateWindowExW(
                    Default::default(),
                    class,
                    PCWSTR(tw.as_ptr()),
                    windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        WS_CHILD.0 | WS_VISIBLE.0 | style,
                    ),
                    s(x),
                    s(y),
                    s(w_),
                    s(h_),
                    Some(hwnd),
                    if id != 0 {
                        Some(HMENU(id as *mut _))
                    } else {
                        None
                    },
                    Some(hinst.into()),
                    None,
                );
                if let Ok(c) = ctrl {
                    let f = if use_bold { font_bold } else { font };
                    let _ = SendMessageW(c, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
                }
                ctrl.ok()
            };

            // Row 1: Current video
            make(w!("STATIC"), "Video đang chọn:", 0, 16, 14, 150, 20, 0, true);
            make(
                w!("EDIT"),
                cfg.current_video.as_deref().unwrap_or("(Chưa chọn)"),
                WS_BORDER.0 | ES_READONLY as u32,
                16,
                38,
                380,
                26,
                ID_EDIT_CURRENT,
                false,
            );
            make(
                w!("BUTTON"),
                "Chọn video...",
                BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
                404,
                37,
                104,
                28,
                ID_BTN_PICK,
                true,
            );

            // Row 2: Recent playlist
            make(
                w!("STATIC"),
                "Danh sách gần đây (nhấp đúp để phát):",
                0,
                16,
                76,
                300,
                20,
                0,
                true,
            );
            make(
                w!("LISTBOX"),
                "",
                WS_BORDER.0 | WS_VSCROLL.0 | WS_TABSTOP.0 | LBS_NOTIFY as u32 | LBS_NOINTEGRALHEIGHT as u32,
                16,
                98,
                380,
                118,
                ID_LIST_RECENT,
                false,
            );
            make(
                w!("BUTTON"),
                "Áp dụng",
                BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
                404,
                98,
                104,
                28,
                ID_BTN_APPLY,
                false,
            );
            make(
                w!("BUTTON"),
                "Tạm dừng",
                BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
                404,
                131,
                104,
                28,
                ID_BTN_PAUSE,
                false,
            );
            make(
                w!("BUTTON"),
                "Dừng hẳn",
                BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
                404,
                164,
                104,
                28,
                ID_BTN_STOP,
                false,
            );
            make(
                w!("BUTTON"),
                "Xóa mục",
                BS_PUSHBUTTON as u32 | WS_TABSTOP.0,
                404,
                197,
                104,
                26,
                ID_BTN_REMOVE,
                false,
            );

            // Row 3: Fit & GPU selectors
            make(w!("STATIC"), "Chế độ co giãn:", 0, 16, 232, 160, 20, 0, true);
            if let Some(cb) = make(
                w!("COMBOBOX"),
                "",
                CBS_DROPDOWNLIST as u32 | WS_TABSTOP.0,
                16,
                254,
                238,
                140,
                ID_COMBO_FIT,
                false,
            ) {
                for label in [
                    FitMode::Fill.label_vi(),
                    FitMode::Fit.label_vi(),
                    FitMode::Stretch.label_vi(),
                ] {
                    let wlabel = to_wide_null(label);
                    let _ = SendMessageW(cb, CB_ADDSTRING, None, Some(LPARAM(wlabel.as_ptr() as isize)));
                }
            }

            make(w!("STATIC"), "Bộ xử lý đồ họa (GPU):", 0, 270, 232, 220, 20, 0, true);
            if let Some(cb) = make(
                w!("COMBOBOX"),
                "",
                CBS_DROPDOWNLIST as u32 | WS_TABSTOP.0,
                270,
                254,
                238,
                140,
                ID_COMBO_GPU,
                false,
            ) {
                for label in [
                    GpuMode::Discrete.label_vi(),
                    GpuMode::Integrated.label_vi(),
                    GpuMode::Auto.label_vi(),
                ] {
                    let wlabel = to_wide_null(label);
                    let _ = SendMessageW(cb, CB_ADDSTRING, None, Some(LPARAM(wlabel.as_ptr() as isize)));
                }
            }

            // Row 4: Monitor & Speed selectors
            make(w!("STATIC"), "Màn hình áp dụng:", 0, 16, 290, 180, 20, 0, true);
            make(
                w!("COMBOBOX"),
                "",
                CBS_DROPDOWNLIST as u32 | WS_TABSTOP.0,
                16,
                312,
                238,
                160,
                ID_COMBO_MONITOR,
                false,
            );

            make(w!("STATIC"), "Tốc độ phát:", 0, 270, 290, 110, 20, 0, true);
            if let Some(cb) = make(
                w!("COMBOBOX"),
                "",
                CBS_DROPDOWNLIST as u32 | WS_TABSTOP.0,
                270,
                312,
                114,
                160,
                ID_COMBO_SPEED,
                false,
            ) {
                for &(_, label) in SPEED_OPTIONS {
                    let wlabel = to_wide_null(label);
                    let _ = SendMessageW(cb, CB_ADDSTRING, None, Some(LPARAM(wlabel.as_ptr() as isize)));
                }
            }
            make(w!("STATIC"), "Giới hạn FPS:", 0, 392, 290, 110, 20, 0, true);
            if let Some(cb) = make(
                w!("COMBOBOX"),
                "",
                CBS_DROPDOWNLIST as u32 | WS_TABSTOP.0,
                392,
                312,
                116,
                120,
                ID_COMBO_FPS,
                false,
            ) {
                for label in ["30 FPS (nhẹ)", "60 FPS (mượt)"] {
                    let wlabel = to_wide_null(label);
                    let _ = SendMessageW(cb, CB_ADDSTRING, None, Some(LPARAM(wlabel.as_ptr() as isize)));
                }
            }

            // Row 5: Audio controls
            make(
                w!("BUTTON"),
                "Tắt tiếng",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
                16,
                352,
                96,
                24,
                ID_CHK_MUTE,
                false,
            );
            make(w!("STATIC"), "Âm lượng:", 0, 122, 355, 72, 20, 0, false);
            if let Some(sl) = make(
                TRACKBAR_CLASSW,
                "",
                WS_TABSTOP.0,
                194,
                350,
                248,
                28,
                ID_SLIDER_VOL,
                false,
            ) {
                let range = (100isize) << 16;
                let _ = SendMessageW(sl, TBM_SETRANGE, Some(WPARAM(1)), Some(LPARAM(range)));
            }
            make(w!("STATIC"), "30%", 0, 448, 355, 58, 20, ID_LBL_VOL_VAL, false);

            // Row 6: Power & startup checkboxes
            make(
                w!("BUTTON"),
                "Tự thoát khi rút sạc (chạy bằng pin)",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
                16,
                386,
                492,
                24,
                ID_CHK_EXIT_BATTERY,
                false,
            );
            make(
                w!("BUTTON"),
                "Khởi động cùng Windows (chạy ẩn trong khay hệ thống)",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
                16,
                413,
                492,
                24,
                ID_CHK_AUTOSTART,
                false,
            );

            // Footer status
            make(
                w!("STATIC"),
                "Đóng cửa sổ này vẫn giữ hình nền chạy nền siêu nhẹ trong khay hệ thống.",
                0,
                16,
                448,
                492,
                38,
                ID_LBL_STATUS,
                false,
            );

            let mut panel = Self {
                hwnd,
                app_hwnd,
                font,
                font_bold,
                updating: false,
            };
            panel.sync_from_config(cfg, false, "Chưa khởi tạo", "-");
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            Some(panel)
        }
    }

    pub fn sync_from_config(
        &mut self,
        cfg: &Config,
        paused: bool,
        gpu_name: &str,
        backend: &str,
    ) {
        self.updating = true;
        unsafe {
            if let Ok(ed) = GetDlgItem(Some(self.hwnd), ID_EDIT_CURRENT as i32) {
                let text = to_wide_null(cfg.current_video.as_deref().unwrap_or("(Chưa chọn)"));
                let _ = SetWindowTextW(ed, PCWSTR(text.as_ptr()));
            }
            if let Ok(btn) = GetDlgItem(Some(self.hwnd), ID_BTN_PAUSE as i32) {
                let text = to_wide_null(if paused { "Tiếp tục" } else { "Tạm dừng" });
                let _ = SetWindowTextW(btn, PCWSTR(text.as_ptr()));
            }
            if let Ok(lb) = GetDlgItem(Some(self.hwnd), ID_LIST_RECENT as i32) {
                let _ = SendMessageW(lb, LB_RESETCONTENT, None, None);
                let mut select_idx: Option<usize> = None;
                for (i, p) in cfg.recent.iter().enumerate() {
                    let label = to_wide_null(&display_name(p));
                    let _ = SendMessageW(
                        lb,
                        LB_ADDSTRING,
                        None,
                        Some(LPARAM(label.as_ptr() as isize)),
                    );
                    if cfg
                        .current_video
                        .as_deref()
                        .map(|c| c.eq_ignore_ascii_case(p))
                        .unwrap_or(false)
                    {
                        select_idx = Some(i);
                    }
                }
                if let Some(i) = select_idx {
                    let _ = SendMessageW(lb, LB_SETCURSEL, Some(WPARAM(i)), None);
                }
            }
            if let Ok(cb) = GetDlgItem(Some(self.hwnd), ID_COMBO_FIT as i32) {
                let idx = match cfg.fit_mode {
                    FitMode::Fill => 0,
                    FitMode::Fit => 1,
                    FitMode::Stretch => 2,
                };
                let _ = SendMessageW(cb, CB_SETCURSEL, Some(WPARAM(idx)), None);
            }
            if let Ok(cb) = GetDlgItem(Some(self.hwnd), ID_COMBO_GPU as i32) {
                let idx = match cfg.gpu_mode {
                    GpuMode::Discrete => 0,
                    GpuMode::Integrated => 1,
                    GpuMode::Auto => 2,
                };
                let _ = SendMessageW(cb, CB_SETCURSEL, Some(WPARAM(idx)), None);
            }
            if let Ok(cb) = GetDlgItem(Some(self.hwnd), ID_COMBO_MONITOR as i32) {
                let _ = SendMessageW(cb, CB_RESETCONTENT, None, None);
                let monitors = enumerate_monitors();
                let all_w = to_wide_null("Tất cả màn hình");
                let pri_w = to_wide_null("Chỉ màn hình chính");
                let _ = SendMessageW(cb, CB_ADDSTRING, None, Some(LPARAM(all_w.as_ptr() as isize)));
                let _ = SendMessageW(cb, CB_ADDSTRING, None, Some(LPARAM(pri_w.as_ptr() as isize)));
                for m in &monitors {
                    let mw = to_wide_null(&m.label_vi());
                    let _ = SendMessageW(cb, CB_ADDSTRING, None, Some(LPARAM(mw.as_ptr() as isize)));
                }
                let sel = match cfg.monitor_target {
                    MonitorTarget::All => 0,
                    MonitorTarget::Primary => 1,
                    MonitorTarget::Index(i) => (2 + i).min(1 + monitors.len()),
                };
                let _ = SendMessageW(cb, CB_SETCURSEL, Some(WPARAM(sel)), None);
            }
            if let Ok(cb) = GetDlgItem(Some(self.hwnd), ID_COMBO_SPEED as i32) {
                let sel = SPEED_OPTIONS
                    .iter()
                    .position(|&(pct, _)| pct == cfg.speed_percent)
                    .unwrap_or(2);
                let _ = SendMessageW(cb, CB_SETCURSEL, Some(WPARAM(sel)), None);
            }
            if let Ok(cb) = GetDlgItem(Some(self.hwnd), ID_COMBO_FPS as i32) {
                let sel = if cfg.target_fps > 30 { 1 } else { 0 };
                let _ = SendMessageW(cb, CB_SETCURSEL, Some(WPARAM(sel)), None);
            }
            if let Ok(chk) = GetDlgItem(Some(self.hwnd), ID_CHK_MUTE as i32) {
                let _ = SendMessageW(
                    chk,
                    BM_SETCHECK,
                    Some(WPARAM(if cfg.muted { BST_CHECKED } else { BST_UNCHECKED })),
                    None,
                );
            }
            if let Ok(sl) = GetDlgItem(Some(self.hwnd), ID_SLIDER_VOL as i32) {
                let _ = SendMessageW(sl, TBM_SETPOS, Some(WPARAM(1)), Some(LPARAM(cfg.volume as isize)));
            }
            if let Ok(lbl) = GetDlgItem(Some(self.hwnd), ID_LBL_VOL_VAL as i32) {
                let t = to_wide_null(&format!("{}%", cfg.volume));
                let _ = SetWindowTextW(lbl, PCWSTR(t.as_ptr()));
            }
            if let Ok(chk) = GetDlgItem(Some(self.hwnd), ID_CHK_EXIT_BATTERY as i32) {
                let _ = SendMessageW(
                    chk,
                    BM_SETCHECK,
                    Some(WPARAM(if cfg.exit_on_battery {
                        BST_CHECKED
                    } else {
                        BST_UNCHECKED
                    })),
                    None,
                );
            }
            if let Ok(chk) = GetDlgItem(Some(self.hwnd), ID_CHK_AUTOSTART as i32) {
                let _ = SendMessageW(
                    chk,
                    BM_SETCHECK,
                    Some(WPARAM(if is_autostart_enabled() {
                        BST_CHECKED
                    } else {
                        BST_UNCHECKED
                    })),
                    None,
                );
            }
        }
        self.update_status(gpu_name, backend, if paused { "Đang tạm dừng" } else { "Sẵn sàng" });
        self.updating = false;
    }

    pub fn is_updating(&self) -> bool {
        self.updating
    }

    pub fn update_status(&self, gpu_name: &str, backend: &str, status: &str) {
        let ram = current_ram_mb();
        let text = format!(
            "Trạng thái: {} | RAM: {:.1} MB\r\nGPU: {} | Bộ phát: {}",
            status, ram, gpu_name, backend
        );
        let tw = to_wide_null(&text);
        unsafe {
            if let Ok(lbl) = GetDlgItem(Some(self.hwnd), ID_LBL_STATUS as i32) {
                let _ = SetWindowTextW(lbl, PCWSTR(tw.as_ptr()));
            }
        }
    }

    pub fn selected_recent_index(&self) -> Option<usize> {
        unsafe {
            let lb = GetDlgItem(Some(self.hwnd), ID_LIST_RECENT as i32).ok()?;
            let idx = SendMessageW(lb, LB_GETCURSEL, None, None).0 as isize;
            if idx >= 0 {
                Some(idx as usize)
            } else {
                None
            }
        }
    }

    pub fn selected_fit(&self) -> FitMode {
        unsafe {
            let Ok(cb) = GetDlgItem(Some(self.hwnd), ID_COMBO_FIT as i32) else {
                return FitMode::Fill;
            };
            match SendMessageW(cb, CB_GETCURSEL, None, None).0 {
                1 => FitMode::Fit,
                2 => FitMode::Stretch,
                _ => FitMode::Fill,
            }
        }
    }

    pub fn selected_gpu(&self) -> GpuMode {
        unsafe {
            let Ok(cb) = GetDlgItem(Some(self.hwnd), ID_COMBO_GPU as i32) else {
                return GpuMode::Discrete;
            };
            match SendMessageW(cb, CB_GETCURSEL, None, None).0 {
                1 => GpuMode::Integrated,
                2 => GpuMode::Auto,
                _ => GpuMode::Discrete,
            }
        }
    }

    pub fn selected_monitor(&self) -> MonitorTarget {
        unsafe {
            let Ok(cb) = GetDlgItem(Some(self.hwnd), ID_COMBO_MONITOR as i32) else {
                return MonitorTarget::All;
            };
            let sel = SendMessageW(cb, CB_GETCURSEL, None, None).0;
            match sel {
                1 => MonitorTarget::Primary,
                n if n >= 2 => MonitorTarget::Index((n - 2) as usize),
                _ => MonitorTarget::All,
            }
        }
    }

    pub fn selected_speed(&self) -> u32 {
        unsafe {
            let Ok(cb) = GetDlgItem(Some(self.hwnd), ID_COMBO_SPEED as i32) else {
                return 100;
            };
            let sel = SendMessageW(cb, CB_GETCURSEL, None, None).0 as usize;
            SPEED_OPTIONS.get(sel).map(|&(p, _)| p).unwrap_or(100)
        }
    }

    pub fn selected_fps(&self) -> u32 {
        unsafe {
            let Ok(cb) = GetDlgItem(Some(self.hwnd), ID_COMBO_FPS as i32) else {
                return 30;
            };
            if SendMessageW(cb, CB_GETCURSEL, None, None).0 == 1 {
                60
            } else {
                30
            }
        }
    }

    pub fn is_checked(&self, id: usize) -> bool {
        unsafe {
            let Ok(chk) = GetDlgItem(Some(self.hwnd), id as i32) else {
                return false;
            };
            SendMessageW(chk, BM_GETCHECK, None, None).0 as usize == BST_CHECKED
        }
    }

    pub fn volume_pos(&self) -> u32 {
        unsafe {
            let Ok(sl) = GetDlgItem(Some(self.hwnd), ID_SLIDER_VOL as i32) else {
                return 30;
            };
            (SendMessageW(sl, TBM_GETPOS, None, None).0 as i32).clamp(0, 100) as u32
        }
    }

    pub fn owner(&self) -> HWND {
        self.app_hwnd
    }
}

impl Drop for ControlPanel {
    fn drop(&mut self) {
        unsafe {
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font.into());
            }
            if !self.font_bold.is_invalid() {
                let _ = DeleteObject(self.font_bold.into());
            }
        }
    }
}
