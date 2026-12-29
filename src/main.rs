#![windows_subsystem = "windows"]

mod config;
mod desktop;
mod ffmpeg_player;
mod media_engine;
mod memory;
mod tray;
mod ui;
mod wallpaper;

use std::cell::RefCell;
use std::env;

use windows::core::{w, GUID};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    GetSystemPowerStatus, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
    SYSTEM_POWER_STATUS,
};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SetTimer, TranslateMessage, HWND_MESSAGE, MSG,
    REGISTER_NOTIFICATION_FLAGS, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_LBUTTONDBLCLK,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW,
};

use config::{is_autostart_enabled, set_autostart, Config, FitMode, GpuMode};
use media_engine::WM_APP_MEDIA_EVENT;
use memory::{is_supported_video, trim_working_set};
use tray::{
    TrayIcon, ID_TRAY_AUTOSTART, ID_TRAY_EXIT, ID_TRAY_FIT_FIT, ID_TRAY_FIT_FILL,
    ID_TRAY_FIT_STRETCH, ID_TRAY_FPS_30, ID_TRAY_FPS_60, ID_TRAY_GPU_DISCRETE,
    ID_TRAY_GPU_INTEGRATED, ID_TRAY_OPEN_UI, ID_TRAY_PICK_VIDEO, ID_TRAY_TOGGLE_EXIT_BATTERY,
    ID_TRAY_TOGGLE_MUTE, ID_TRAY_TOGGLE_PAUSE, WM_TRAY_ICON,
};
use ui::{
    pick_video_file, ControlPanel, ID_BTN_APPLY, ID_BTN_PAUSE, ID_BTN_PICK, ID_BTN_REMOVE,
    ID_BTN_STOP, ID_CHK_AUTOSTART, ID_CHK_EXIT_BATTERY, ID_CHK_MUTE, ID_COMBO_FIT, ID_COMBO_FPS,
    ID_COMBO_GPU, ID_COMBO_MONITOR, ID_COMBO_SPEED, ID_LIST_RECENT, ID_SLIDER_VOL,
    WM_APP_UI_ACTION, WM_APP_UI_CLOSED,
};
use wallpaper::WallpaperManager;

const APP_CLASS: windows::core::PCWSTR = w!("RustWallHiddenHost");
const TIMER_TICK_ID: usize = 1;
const TIMER_WATCH_ID: usize = 2;
const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMPOWERSTATUSCHANGE: usize = 0x000A;
const PBT_POWERSETTINGCHANGE: usize = 0x8013;
const GUID_ACDC_POWER_SOURCE: GUID = GUID::from_u128(0x5d3e9a59_e9d5_4b00_a6bd_ff34ff516548);

struct SingleInstanceGuard {
    handle: HANDLE,
    owned: bool,
}

impl SingleInstanceGuard {
    fn acquire() -> Option<Self> {
        unsafe {
            let Ok(handle) = CreateMutexW(None, true, w!("Local\\RustWallSingleInstance")) else {
                return None;
            };
            let already_exists = GetLastError() == ERROR_ALREADY_EXISTS;
            if already_exists {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self {
                handle,
                owned: true,
            })
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            if self.owned {
                let _ = ReleaseMutex(self.handle);
            }
            if !self.handle.is_invalid() {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

fn is_on_battery() -> bool {
    unsafe {
        let mut status = SYSTEM_POWER_STATUS::default();
        if GetSystemPowerStatus(&mut status).is_ok() {
            // 0 = Offline (unplugged / battery), 1 = Online (AC), 255 = Unknown.
            status.ACLineStatus == 0
        } else {
            false
        }
    }
}

struct AppState {
    hwnd: HWND,
    cfg: Config,
    manager: WallpaperManager,
    tray: TrayIcon,
    panel: Option<ControlPanel>,
    taskbar_created_msg: u32,
    tick_timer_running: bool,
    tick_timer_ms: u32,
    allow_battery: bool,
    exiting: bool,
}

thread_local! {
    // Eliminates `static mut` and prevents aliasing UB during nested modal message loops
    // (GetOpenFileNameW / TrackPopupMenu). Borrows are always released before modal calls.
    static APP_STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut AppState) -> R) -> Option<R> {
    APP_STATE.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        let state = guard.as_mut()?;
        Some(f(state))
    })
}

impl AppState {
    fn check_battery_exit(&mut self) -> bool {
        if self.exiting {
            return true;
        }
        if self.cfg.exit_on_battery && !self.allow_battery && is_on_battery() {
            memory::log_line("exiting: unplugged (running on battery)");
            self.exiting = true;
            self.manager.stop_and_clear();
            unsafe {
                PostQuitMessage(0);
            }
            return true;
        }
        false
    }

    fn sync_tick_timer(&mut self) {
        let should_run = !self.exiting && self.manager.is_active() && !self.manager.is_effectively_paused();
        // Use 16ms/10ms timer granularity (Windows timer quantizes to 15.6ms) while
        // wallpaper.rs enforces the exact target_fps frame cap.
        let desired_ms = if self.cfg.target_fps <= 30 { 16 } else { 10 };
        unsafe {
            if should_run && (!self.tick_timer_running || self.tick_timer_ms != desired_ms) {
                let _ = SetTimer(Some(self.hwnd), TIMER_TICK_ID, desired_ms, None);
                self.tick_timer_running = true;
                self.tick_timer_ms = desired_ms;
            } else if !should_run && self.tick_timer_running {
                let _ = KillTimer(Some(self.hwnd), TIMER_TICK_ID);
                self.tick_timer_running = false;
                self.tick_timer_ms = 0;
            }
        }
    }

    fn refresh_ui(&mut self) {
        let paused = self.manager.is_effectively_paused();
        let gpu = self.manager.active_gpu_name.clone();
        let backend = self.manager.backend_label.clone();
        if let Some(ref mut panel) = self.panel {
            panel.sync_from_config(&self.cfg, paused, &gpu, &backend);
        }
        let tip = match self.cfg.current_video.as_deref() {
            Some(v) if self.manager.is_active() => {
                let st = if paused { "Tạm dừng" } else { "Đang phát" };
                format!("RustWall ({}) - {}", st, config::display_name(v))
            }
            _ => "RustWall - Hình nền động".to_string(),
        };
        self.tray.update_tip(&tip);
        self.sync_tick_timer();
    }

    fn apply_video_path(&mut self, path: &str) {
        if self.exiting || !is_supported_video(path) {
            return;
        }
        self.cfg.current_video = Some(path.to_string());
        self.cfg.add_recent(path);
        self.cfg.save();
        let _ = self.manager.apply_video(&self.cfg, path);
        self.refresh_ui();
    }

    /// Returns `Some(owner_hwnd)` when caller should open the modal file picker AFTER
    /// releasing the `RefCell` borrow on `APP_STATE`.
    fn handle_ui_action(&mut self, id: usize) -> Option<HWND> {
        if let Some(ref panel) = self.panel {
            if panel.is_updating() {
                return None;
            }
        }

        match id {
            ID_BTN_PICK => {
                let owner = self.panel.as_ref().map(|p| p.owner()).unwrap_or(self.hwnd);
                return Some(owner);
            }
            ID_BTN_APPLY | ID_LIST_RECENT => {
                let path = self
                    .panel
                    .as_ref()
                    .and_then(|p| p.selected_recent_index())
                    .and_then(|i| self.cfg.recent.get(i).cloned());
                if let Some(p) = path {
                    self.apply_video_path(&p);
                }
            }
            ID_BTN_PAUSE => {
                let paused = self.manager.is_effectively_paused();
                self.manager.set_user_paused(!paused);
                self.refresh_ui();
            }
            ID_BTN_STOP => {
                self.manager.stop_and_clear();
                self.refresh_ui();
            }
            ID_BTN_REMOVE => {
                if let Some(idx) = self.panel.as_ref().and_then(|p| p.selected_recent_index()) {
                    self.cfg.remove_recent(idx);
                    self.cfg.save();
                    self.refresh_ui();
                }
            }
            ID_COMBO_FIT => {
                if let Some(ref panel) = self.panel {
                    self.cfg.fit_mode = panel.selected_fit();
                    self.cfg.save();
                    self.manager.update_playback_settings(&self.cfg);
                    self.refresh_ui();
                }
            }
            ID_COMBO_GPU => {
                if let Some(ref panel) = self.panel {
                    self.cfg.gpu_mode = panel.selected_gpu();
                    self.cfg.save();
                    let _ = self.manager.switch_gpu_mode(&self.cfg);
                    self.refresh_ui();
                }
            }
            ID_COMBO_MONITOR => {
                if let Some(ref panel) = self.panel {
                    self.cfg.monitor_target = panel.selected_monitor();
                    self.cfg.save();
                    let _ = self.manager.switch_monitor_target(&self.cfg);
                    self.refresh_ui();
                }
            }
            ID_COMBO_SPEED => {
                if let Some(ref panel) = self.panel {
                    self.cfg.speed_percent = panel.selected_speed();
                    self.cfg.save();
                    self.manager.update_playback_settings(&self.cfg);
                    self.refresh_ui();
                }
            }
            ID_COMBO_FPS => {
                if let Some(ref panel) = self.panel {
                    self.cfg.target_fps = panel.selected_fps();
                    self.cfg.save();
                    self.sync_tick_timer();
                    self.refresh_ui();
                }
            }
            ID_CHK_MUTE => {
                if let Some(ref panel) = self.panel {
                    self.cfg.muted = panel.is_checked(ID_CHK_MUTE);
                    self.cfg.save();
                    self.manager.update_audio(&self.cfg);
                    self.refresh_ui();
                }
            }
            ID_SLIDER_VOL => {
                if let Some(ref panel) = self.panel {
                    let vol = panel.volume_pos();
                    if vol != self.cfg.volume {
                        self.cfg.volume = vol;
                        self.cfg.save();
                        self.manager.update_audio(&self.cfg);
                        self.refresh_ui();
                    }
                }
            }
            ID_CHK_EXIT_BATTERY => {
                if let Some(ref panel) = self.panel {
                    self.cfg.exit_on_battery = panel.is_checked(ID_CHK_EXIT_BATTERY);
                    self.cfg.save();
                    let _ = self.check_battery_exit();
                }
            }
            ID_CHK_AUTOSTART => {
                if let Some(ref panel) = self.panel {
                    let checked = panel.is_checked(ID_CHK_AUTOSTART);
                    let _ = set_autostart(checked);
                }
            }
            _ => {}
        }
        None
    }

    /// Returns `Some(owner_hwnd)` when caller should open the modal file picker AFTER
    /// releasing the `RefCell` borrow on `APP_STATE`.
    fn handle_tray_command(&mut self, id: usize) -> Option<HWND> {
        match id {
            ID_TRAY_OPEN_UI => {
                let _ = ControlPanel::open_or_focus(&mut self.panel, self.hwnd, &self.cfg);
                self.refresh_ui();
            }
            ID_TRAY_PICK_VIDEO => {
                return Some(self.hwnd);
            }
            ID_TRAY_TOGGLE_PAUSE => {
                let paused = self.manager.is_effectively_paused();
                self.manager.set_user_paused(!paused);
                self.refresh_ui();
            }
            ID_TRAY_TOGGLE_MUTE => {
                self.cfg.muted = !self.cfg.muted;
                self.cfg.save();
                self.manager.update_audio(&self.cfg);
                self.refresh_ui();
            }
            ID_TRAY_TOGGLE_EXIT_BATTERY => {
                self.cfg.exit_on_battery = !self.cfg.exit_on_battery;
                self.cfg.save();
                let _ = self.check_battery_exit();
                self.refresh_ui();
            }
            ID_TRAY_FIT_FILL => {
                self.cfg.fit_mode = FitMode::Fill;
                self.cfg.save();
                self.manager.update_playback_settings(&self.cfg);
                self.refresh_ui();
            }
            ID_TRAY_FIT_FIT => {
                self.cfg.fit_mode = FitMode::Fit;
                self.cfg.save();
                self.manager.update_playback_settings(&self.cfg);
                self.refresh_ui();
            }
            ID_TRAY_FIT_STRETCH => {
                self.cfg.fit_mode = FitMode::Stretch;
                self.cfg.save();
                self.manager.update_playback_settings(&self.cfg);
                self.refresh_ui();
            }
            ID_TRAY_GPU_DISCRETE => {
                self.cfg.gpu_mode = GpuMode::Discrete;
                self.cfg.save();
                let _ = self.manager.switch_gpu_mode(&self.cfg);
                self.refresh_ui();
            }
            ID_TRAY_GPU_INTEGRATED => {
                self.cfg.gpu_mode = GpuMode::Integrated;
                self.cfg.save();
                let _ = self.manager.switch_gpu_mode(&self.cfg);
                self.refresh_ui();
            }
            ID_TRAY_FPS_30 => {
                self.cfg.target_fps = 30;
                self.cfg.save();
                self.sync_tick_timer();
                self.refresh_ui();
            }
            ID_TRAY_FPS_60 => {
                self.cfg.target_fps = 60;
                self.cfg.save();
                self.sync_tick_timer();
                self.refresh_ui();
            }
            ID_TRAY_AUTOSTART => {
                let enabled = is_autostart_enabled();
                let _ = set_autostart(!enabled);
            }
            ID_TRAY_EXIT => {
                self.exiting = true;
                self.manager.stop_and_clear();
                unsafe {
                    PostQuitMessage(0);
                }
            }
            _ => {}
        }
        None
    }
}

fn open_picker_outside_borrow(owner: HWND) {
    if let Some(path) = pick_video_file(owner) {
        let _ = with_app(|state| state.apply_video_path(&path));
    }
}

unsafe extern "system" fn app_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_match = with_app(|state| {
        if msg == state.taskbar_created_msg && state.taskbar_created_msg != 0 {
            state.tray.add("RustWall - Hình nền động");
            state.manager.reattach_after_shell_change(&state.cfg);
            state.refresh_ui();
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if taskbar_match {
        return LRESULT(0);
    }

    match msg {
        WM_POWERBROADCAST => {
            if wparam.0 == PBT_POWERSETTINGCHANGE || wparam.0 == PBT_APMPOWERSTATUSCHANGE {
                let _ = with_app(|state| state.check_battery_exit());
            }
            LRESULT(1)
        }
        WM_TIMER => {
            let _ = with_app(|state| {
                if wparam.0 == TIMER_TICK_ID {
                    state.manager.tick(&state.cfg);
                } else if wparam.0 == TIMER_WATCH_ID {
                    if state.check_battery_exit() {
                        return;
                    }
                    state.manager.maintain_zorder(&state.cfg);
                    if let Some(ref panel) = state.panel {
                        panel.update_status(
                            &state.manager.active_gpu_name,
                            &state.manager.backend_label,
                            &state.manager.last_status,
                        );
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_MEDIA_EVENT => {
            let _ = with_app(|state| {
                state.manager.on_media_event(wparam.0 as u32, &state.cfg);
                state.refresh_ui();
            });
            LRESULT(0)
        }
        WM_APP_UI_ACTION => {
            let pick_owner = with_app(|state| state.handle_ui_action(wparam.0)).flatten();
            if let Some(owner) = pick_owner {
                open_picker_outside_borrow(owner);
            }
            LRESULT(0)
        }
        WM_APP_UI_CLOSED => {
            let _ = with_app(|state| {
                // Free the entire control panel state & trim working set for minimum RAM.
                state.panel = None;
                trim_working_set();
            });
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            let mouse_msg = lparam.0 as u32;
            if mouse_msg == WM_LBUTTONDBLCLK {
                let _ = with_app(|state| {
                    let _ = ControlPanel::open_or_focus(&mut state.panel, hwnd, &state.cfg);
                    state.refresh_ui();
                });
            } else if mouse_msg == WM_RBUTTONUP {
                // Snapshot data and drop RefCell borrow BEFORE TrackPopupMenu modal loop.
                let snapshot = with_app(|state| {
                    (
                        state.cfg.clone(),
                        state.manager.is_effectively_paused(),
                    )
                });
                if let Some((cfg, paused)) = snapshot {
                    if let Some(cmd_id) =
                        TrayIcon::show_context_menu(hwnd, &cfg, paused, is_autostart_enabled())
                    {
                        let pick_owner =
                            with_app(|state| state.handle_tray_command(cmd_id)).flatten();
                        if let Some(owner) = pick_owner {
                            open_picker_outside_borrow(owner);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let pick_owner = with_app(|state| state.handle_tray_command(id)).flatten();
            if let Some(owner) = pick_owner {
                open_picker_outside_borrow(owner);
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            let _ = with_app(|state| {
                state.manager.reattach_after_shell_change(&state.cfg);
                state.refresh_ui();
            });
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn parse_cli() -> (bool, bool, Option<String>) {
    let mut minimized = false;
    let mut allow_battery = false;
    let mut video: Option<String> = None;
    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--minimized" | "-m" => minimized = true,
            "--allow-battery" => allow_battery = true,
            "--video" | "-v" => {
                if let Some(next) = args.get(i + 1) {
                    video = Some(next.clone());
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    (minimized, allow_battery, video)
}

fn main() {
    unsafe {
        // Ensure real physical pixels on 2.8K (2560x1600 / 2880x1800) high-DPI displays.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // Single-instance guard (RAII: only releases if owned, always closes handle).
        let Some(_instance_guard) = SingleInstanceGuard::acquire() else {
            return;
        };

        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let mf_ok = MFStartup(MF_VERSION, 0).is_ok();
        memory::reset_log();
        memory::log_line("RustWall starting...");

        if !mf_ok {
            memory::log_line("MFStartup failed");
        }

        let (start_minimized, allow_battery, cli_video) = parse_cli();
        let mut cfg = Config::load();
        if let Some(ref v) = cli_video {
            cfg.current_video = Some(v.clone());
            cfg.add_recent(v);
            cfg.save();
        }

        // Exit immediately if unplugged and exit_on_battery is enabled (unless --allow-battery).
        if cfg.exit_on_battery && !allow_battery && is_on_battery() {
            memory::log_line("exiting on startup: running on battery (exit_on_battery=1)");
            if mf_ok {
                let _ = MFShutdown();
            }
            if com_ok {
                CoUninitialize();
            }
            return;
        }

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(app_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: APP_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let hwnd = match CreateWindowExW(
            Default::default(),
            APP_CLASS,
            w!("RustWall"),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        ) {
            Ok(h) => h,
            Err(_) => {
                if mf_ok {
                    let _ = MFShutdown();
                }
                if com_ok {
                    CoUninitialize();
                }
                return;
            }
        };

        let power_notify = RegisterPowerSettingNotification(
            HANDLE(hwnd.0),
            &GUID_ACDC_POWER_SOURCE,
            REGISTER_NOTIFICATION_FLAGS(0),
        )
        .ok();

        let manager = WallpaperManager::new(hwnd, cfg.gpu_mode);
        let tray = TrayIcon::new(hwnd);
        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

        APP_STATE.with(|cell| {
            *cell.borrow_mut() = Some(AppState {
                hwnd,
                cfg,
                manager,
                tray,
                panel: None,
                taskbar_created_msg,
                tick_timer_running: false,
                tick_timer_ms: 0,
                allow_battery,
                exiting: false,
            });
        });

        let _ = with_app(|app| {
            if let Some(video) = app.cfg.current_video.clone() {
                let _ = app.manager.apply_video(&app.cfg, &video);
            }
            if !start_minimized {
                let _ = ControlPanel::open_or_focus(&mut app.panel, hwnd, &app.cfg);
            }
            app.refresh_ui();
        });

        // Light 5s timer solely for keeping desktop z-order healthy, checking battery fallback,
        // and updating UI status.
        let _ = SetTimer(Some(hwnd), TIMER_WATCH_ID, 5000, None);

        if start_minimized {
            trim_working_set();
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(Some(hwnd), TIMER_TICK_ID);
        let _ = KillTimer(Some(hwnd), TIMER_WATCH_ID);
        if let Some(pn) = power_notify {
            let _ = UnregisterPowerSettingNotification(pn);
        }

        // Clean shutdown: drops WallpaperManager (destroys surface & restores desktop) & TrayIcon
        // strictly before MFShutdown() and CoUninitialize().
        APP_STATE.with(|cell| {
            let _ = cell.borrow_mut().take();
        });

        if mf_ok {
            let _ = MFShutdown();
        }
        if com_ok {
            CoUninitialize();
        }
    }
}
