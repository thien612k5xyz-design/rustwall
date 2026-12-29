use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    SetForegroundWindow, TrackPopupMenu, HICON, ICONINFO, MF_CHECKED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
};

use crate::config::{to_wide_null, Config, FitMode, GpuMode};

pub const WM_TRAY_ICON: u32 = 0x8000 + 10;
const TRAY_ICON_ID: u32 = 1;

pub const ID_TRAY_OPEN_UI: usize = 2001;
pub const ID_TRAY_PICK_VIDEO: usize = 2002;
pub const ID_TRAY_TOGGLE_PAUSE: usize = 2003;
pub const ID_TRAY_TOGGLE_MUTE: usize = 2004;
pub const ID_TRAY_TOGGLE_EXIT_BATTERY: usize = 2005;
pub const ID_TRAY_FIT_FILL: usize = 2006;
pub const ID_TRAY_FIT_FIT: usize = 2007;
pub const ID_TRAY_FIT_STRETCH: usize = 2008;
pub const ID_TRAY_GPU_DISCRETE: usize = 2009;
pub const ID_TRAY_GPU_INTEGRATED: usize = 2010;
pub const ID_TRAY_FPS_30: usize = 2011;
pub const ID_TRAY_FPS_60: usize = 2012;
pub const ID_TRAY_AUTOSTART: usize = 2013;
pub const ID_TRAY_EXIT: usize = 2014;

pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    added: bool,
}

impl TrayIcon {
    pub fn new(hwnd: HWND) -> Self {
        let icon = create_procedural_icon();
        let mut tray = Self {
            hwnd,
            icon,
            added: false,
        };
        tray.add("RustWall - Hình nền động");
        tray
    }

    fn fill_nid(&self, tip: &str) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = self.hwnd;
        nid.uID = TRAY_ICON_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_ICON;
        nid.hIcon = self.icon;
        let tip_w: Vec<u16> = tip.encode_utf16().take(127).collect();
        for (i, ch) in tip_w.iter().enumerate() {
            nid.szTip[i] = *ch;
        }
        nid
    }

    pub fn add(&mut self, tip: &str) {
        let nid = self.fill_nid(tip);
        unsafe {
            if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                self.added = true;
            }
        }
    }

    pub fn update_tip(&self, tip: &str) {
        if !self.added {
            return;
        }
        let nid = self.fill_nid(tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// Shows the context menu and returns the chosen command ID directly via `TPM_RETURNCMD`
    /// so no `AppState` borrow needs to be held across the modal message loop.
    pub fn show_context_menu(
        hwnd: HWND,
        cfg: &Config,
        paused: bool,
        autostart: bool,
    ) -> Option<usize> {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return None;
            };

            let _ = AppendMenuW(
                menu,
                MF_STRING,
                ID_TRAY_OPEN_UI,
                w!("Mở bảng điều khiển"),
            );
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                ID_TRAY_PICK_VIDEO,
                w!("Chọn video hình nền..."),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let pause_label = if paused {
                w!("Tiếp tục phát")
            } else {
                w!("Tạm dừng")
            };
            let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_TOGGLE_PAUSE, pause_label);

            let mute_flags = MF_STRING | if cfg.muted { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, mute_flags, ID_TRAY_TOGGLE_MUTE, w!("Tắt tiếng"));

            let bat_flags = MF_STRING
                | if cfg.exit_on_battery {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            let _ = AppendMenuW(
                menu,
                bat_flags,
                ID_TRAY_TOGGLE_EXIT_BATTERY,
                w!("Tự thoát khi rút sạc"),
            );

            // Fit mode submenu
            if let Ok(fit_menu) = CreatePopupMenu() {
                let f1 = MF_STRING
                    | if cfg.fit_mode == FitMode::Fill {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    };
                let f2 = MF_STRING
                    | if cfg.fit_mode == FitMode::Fit {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    };
                let f3 = MF_STRING
                    | if cfg.fit_mode == FitMode::Stretch {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    };
                let _ = AppendMenuW(fit_menu, f1, ID_TRAY_FIT_FILL, w!("Phủ kín (cắt viền)"));
                let _ = AppendMenuW(fit_menu, f2, ID_TRAY_FIT_FIT, w!("Vừa khung (giữ tỉ lệ)"));
                let _ = AppendMenuW(fit_menu, f3, ID_TRAY_FIT_STRETCH, w!("Kéo giãn toàn màn hình"));
                let sub_label = to_wide_null("Chế độ co giãn");
                let _ = AppendMenuW(
                    menu,
                    MF_POPUP,
                    fit_menu.0 as usize,
                    PCWSTR(sub_label.as_ptr()),
                );
            }

            // GPU mode submenu
            if let Ok(gpu_menu) = CreatePopupMenu() {
                let g1 = MF_STRING
                    | if cfg.gpu_mode == GpuMode::Discrete {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    };
                let g2 = MF_STRING
                    | if cfg.gpu_mode == GpuMode::Integrated {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    };
                let _ = AppendMenuW(gpu_menu, g1, ID_TRAY_GPU_DISCRETE, w!("GPU rời (khuyên dùng 2.8K)"));
                let _ = AppendMenuW(gpu_menu, g2, ID_TRAY_GPU_INTEGRATED, w!("iGPU tích hợp"));
                let gpu_label = to_wide_null("Bộ xử lý đồ họa");
                let _ = AppendMenuW(
                    menu,
                    MF_POPUP,
                    gpu_menu.0 as usize,
                    PCWSTR(gpu_label.as_ptr()),
                );
            }

            // FPS cap submenu
            if let Ok(fps_menu) = CreatePopupMenu() {
                let p30 = MF_STRING
                    | if cfg.target_fps <= 30 {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    };
                let p60 = MF_STRING
                    | if cfg.target_fps > 30 {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    };
                let _ = AppendMenuW(fps_menu, p30, ID_TRAY_FPS_30, w!("30 FPS (nhẹ nhất)"));
                let _ = AppendMenuW(fps_menu, p60, ID_TRAY_FPS_60, w!("60 FPS (mượt nhất)"));
                let fps_label = to_wide_null("Giới hạn FPS");
                let _ = AppendMenuW(
                    menu,
                    MF_POPUP,
                    fps_menu.0 as usize,
                    PCWSTR(fps_label.as_ptr()),
                );
            }

            let auto_flags = MF_STRING | if autostart { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, auto_flags, ID_TRAY_AUTOSTART, w!("Khởi động cùng Windows"));

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_EXIT, w!("Thoát RustWall"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RETURNCMD,
                pt.x,
                pt.y,
                Some(0),
                hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            if cmd.0 > 0 {
                Some(cmd.0 as usize)
            } else {
                None
            }
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        unsafe {
            if self.added {
                let mut nid = NOTIFYICONDATAW::default();
                nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                nid.hWnd = self.hwnd;
                nid.uID = TRAY_ICON_ID;
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            if !self.icon.is_invalid() {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

/// Generates a crisp 16x16 gradient play-button icon in memory (zero .ico file or build.rs needed).
fn create_procedural_icon() -> HICON {
    const W: i32 = 16;
    const H: i32 = 16;
    let mut pixels = [0u32; (W * H) as usize];
    for y in 0..H {
        for x in 0..W {
            let dx = x as f32 - 7.5;
            let dy = y as f32 - 7.5;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= 7.2 {
                // Smooth cyan -> indigo circular badge
                let t = (x + y) as f32 / 30.0;
                let r = (30.0 + t * 90.0) as u32;
                let g = (190.0 - t * 95.0) as u32;
                let b = (245.0 - t * 15.0) as u32;
                let a = if dist > 6.4 {
                    (((7.2 - dist) / 0.8) * 255.0).clamp(0.0, 255.0) as u32
                } else {
                    255
                };
                // Crisp white play triangle in center
                let in_tri = x >= 6
                    && x <= 11
                    && (y as f32 - 7.5).abs() <= ((11 - x) as f32 * 0.72);
                if in_tri {
                    pixels[(y * W + x) as usize] = (255 << 24) | (248 << 16) | (250 << 8) | 255;
                } else {
                    pixels[(y * W + x) as usize] = (a << 24) | (r << 16) | (g << 8) | b;
                }
            }
        }
    }
    let mask = [0u8; (W * H / 8) as usize];
    unsafe {
        let color_bmp = CreateBitmap(W, H, 1, 32, Some(pixels.as_ptr() as *const _));
        let mask_bmp = CreateBitmap(W, H, 1, 1, Some(mask.as_ptr() as *const _));
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        if !color_bmp.is_invalid() {
            let _ = DeleteObject(color_bmp.into());
        }
        if !mask_bmp.is_invalid() {
            let _ = DeleteObject(mask_bmp.into());
        }
        icon
    }
}
