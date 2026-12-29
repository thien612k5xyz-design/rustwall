use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, HTTRANSPARENT,
    WM_ERASEBKGND, WM_NCHITTEST, WNDCLASSEXW,
};

use crate::config::{Config, GpuMode, MonitorTarget};
use crate::desktop::{
    attach_wallpaper_window, default_window_ex_style, default_window_style, ensure_z_order,
    enumerate_monitors, is_host_valid, prepare_desktop_host, refresh_desktop, virtual_screen_rect,
    DesktopHost, MonitorInfo,
};
use crate::ffmpeg_player::FfmpegPlayer;
use crate::media_engine::{D3DHost, MediaEnginePlayer};
use crate::memory::{find_ffmpeg, log_line, trim_working_set};

const WALLPAPER_CLASS: windows::core::PCWSTR = w!("RustWallSurface");

enum ActiveDecoder {
    MediaEngine(MediaEnginePlayer),
    Ffmpeg(FfmpegPlayer),
}

struct MonitorHost {
    hwnd: HWND,
    rect: RECT,
    d3d: D3DHost,
    decoder: Option<ActiveDecoder>,
    fallback_deadline: Option<Instant>,
    force_redraw: bool,
    frames_rendered: u64,
    last_render_at: Option<Instant>,
}

pub struct WallpaperManager {
    host: Option<DesktopHost>,
    hosts: Vec<MonitorHost>,
    notify_hwnd: HWND,
    class_registered: bool,
    ffmpeg_path: Option<PathBuf>,
    current_video: Option<String>,
    current_gpu_mode: GpuMode,
    user_paused: bool,
    pub active_gpu_name: String,
    pub last_status: String,
    pub backend_label: String,
    z_check_counter: u32,
    pending_post_init_trim: bool,
}

unsafe extern "system" fn surface_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

impl WallpaperManager {
    pub fn new(notify_hwnd: HWND, gpu_mode: GpuMode) -> Self {
        Self {
            host: None,
            hosts: Vec::new(),
            notify_hwnd,
            class_registered: false,
            ffmpeg_path: find_ffmpeg(),
            current_video: None,
            current_gpu_mode: gpu_mode,
            user_paused: false,
            active_gpu_name: "Chưa khởi tạo".to_string(),
            last_status: "Chưa chọn video hình nền".to_string(),
            backend_label: "-".to_string(),
            z_check_counter: 0,
            pending_post_init_trim: false,
        }
    }

    fn ensure_class(&mut self) {
        if self.class_registered {
            return;
        }
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(surface_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: WALLPAPER_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
            self.class_registered = true;
        }
    }

    fn target_rects(&self, cfg: &Config) -> Vec<RECT> {
        let monitors: Vec<MonitorInfo> = enumerate_monitors();
        if monitors.is_empty() {
            return vec![RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }];
        }
        match cfg.monitor_target {
            MonitorTarget::All => {
                // Single spanning window when only 1 monitor exists; per-monitor otherwise
                // so aspect ratios stay razor sharp on heterogeneous multi-monitor setups.
                if monitors.len() == 1 {
                    vec![virtual_screen_rect(&monitors)]
                } else {
                    monitors.into_iter().map(|m| m.rect).collect()
                }
            }
            MonitorTarget::Primary => monitors
                .into_iter()
                .find(|m| m.is_primary)
                .map(|m| vec![m.rect])
                .unwrap_or_else(|| vec![RECT { left: 0, top: 0, right: 1920, bottom: 1080 }]),
            MonitorTarget::Index(idx) => monitors
                .get(idx)
                .map(|m| vec![m.rect])
                .unwrap_or_else(|| vec![monitors[0].rect]),
        }
    }

    pub fn is_active(&self) -> bool {
        !self.hosts.is_empty()
    }

    pub fn is_effectively_paused(&self) -> bool {
        self.user_paused
    }

    pub fn apply_video(&mut self, cfg: &Config, video_path: &str) -> Result<(), String> {
        if !std::path::Path::new(video_path).is_file() {
            let msg = format!("Không tìm thấy tệp video: {}", video_path);
            self.last_status = msg.clone();
            return Err(msg);
        }

        // Rebuild surfaces if GPU mode changed or desktop host vanished.
        let need_rebuild = self.hosts.is_empty()
            || self.current_gpu_mode != cfg.gpu_mode
            || self.host.as_ref().map(|h| !is_host_valid(h)).unwrap_or(true)
            || self.hosts.len() != self.target_rects(cfg).len();

        if need_rebuild {
            self.stop_and_clear();
            self.current_gpu_mode = cfg.gpu_mode;
            self.rebuild_hosts(cfg)?;
        } else {
            self.resize_hosts_to_monitors(cfg);
        }

        self.current_video = Some(video_path.to_string());
        self.user_paused = false;
        self.z_check_counter = 0;
        self.pending_post_init_trim = true;

        let mut using_ffmpeg = false;
        let mut loaded_any = false;

        for mh in &mut self.hosts {
            mh.decoder = None;
            mh.fallback_deadline = None;
            mh.force_redraw = true;

            match MediaEnginePlayer::new(&mh.d3d, self.notify_hwnd, video_path) {
                Ok(player) => {
                    log_line("MediaEngine initialized OK");
                    player.set_muted(cfg.muted);
                    player.set_volume(cfg.volume);
                    player.set_playback_rate(cfg.speed_percent);
                    player.play();
                    mh.decoder = Some(ActiveDecoder::MediaEngine(player));
                    mh.fallback_deadline = Some(Instant::now() + Duration::from_secs(4));
                    loaded_any = true;
                }
                Err(e) => {
                    log_line(&format!("MediaEngine init failed: {}", e));
                    if let Some(ref ff) = self.ffmpeg_path {
                        let ff_player = FfmpegPlayer::new(
                            ff.clone(),
                            video_path.to_string(),
                            mh.d3d.width,
                            mh.d3d.height,
                            cfg.target_fps,
                            cfg.fit_mode,
                            cfg.speed_percent,
                            mh.d3d.is_discrete_gpu,
                        );
                        mh.decoder = Some(ActiveDecoder::Ffmpeg(ff_player));
                        using_ffmpeg = true;
                        loaded_any = true;
                    }
                }
            }
        }

        if !loaded_any {
            self.last_status =
                "Không thể phát video (thiếu codec Media Foundation và ffmpeg.exe)".to_string();
            return Err(self.last_status.clone());
        }

        self.backend_label = if using_ffmpeg {
            "FFmpeg dự phòng".to_string()
        } else {
            "Media Foundation (tăng tốc phần cứng)".to_string()
        };
        self.last_status = "Đang phát hình nền động".to_string();
        if let Some(host) = self.host {
            for mh in &self.hosts {
                ensure_z_order(mh.hwnd, &host);
            }
        }
        Ok(())
    }

    fn rebuild_hosts(&mut self, cfg: &Config) -> Result<(), String> {
        self.ensure_class();
        let host = prepare_desktop_host()
            .ok_or_else(|| "Không tìm thấy cửa sổ desktop Progman/WorkerW".to_string())?;
        log_line(&format!(
            "desktop host: raised={} progman={:?} parent={:?} insert_after={:?} workerw={:?}",
            host.raised_desktop, host.progman, host.parent, host.insert_after, host.child_workerw
        ));
        let rects = self.target_rects(cfg);
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };

        let mut created = Vec::with_capacity(rects.len());
        for rect in rects {
            let w = (rect.right - rect.left).max(1) as u32;
            let h = (rect.bottom - rect.top).max(1) as u32;

            let hwnd = unsafe {
                CreateWindowExW(
                    default_window_ex_style(),
                    WALLPAPER_CLASS,
                    w!("RustWall Surface"),
                    default_window_style(),
                    0,
                    0,
                    w as i32,
                    h as i32,
                    Some(host.parent),
                    None,
                    Some(hinst.into()),
                    None,
                )
            }
            .map_err(|e| format!("Lỗi tạo cửa sổ hình nền: {}", e))?;

            attach_wallpaper_window(hwnd, host, rect);

            let mut d3d = D3DHost::new(hwnd, w, h, cfg.gpu_mode).map_err(|e| {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                format!("Lỗi khởi tạo Direct3D 11 / DirectComposition: {}", e)
            })?;
            d3d.clear_black();
            d3d.present();

            self.active_gpu_name = d3d.adapter_name.clone();
            log_line(&format!(
                "surface {}x{} GPU='{}' discrete={} hwnd={:?}",
                w, h, d3d.adapter_name, d3d.is_discrete_gpu, hwnd
            ));
            created.push(MonitorHost {
                hwnd,
                rect,
                d3d,
                decoder: None,
                fallback_deadline: None,
                force_redraw: true,
                frames_rendered: 0,
                last_render_at: None,
            });
        }

        self.host = Some(host);
        self.hosts = created;
        Ok(())
    }

    fn resize_hosts_to_monitors(&mut self, cfg: &Config) {
        let Some(host) = self.host else {
            return;
        };
        let rects = self.target_rects(cfg);
        for (mh, rect) in self.hosts.iter_mut().zip(rects.into_iter()) {
            mh.rect = rect;
            attach_wallpaper_window(mh.hwnd, host, rect);
            let w = (rect.right - rect.left).max(1) as u32;
            let h = (rect.bottom - rect.top).max(1) as u32;
            let _ = mh.d3d.resize(w, h);
            mh.force_redraw = true;
            if let Some(ActiveDecoder::Ffmpeg(ref mut ff)) = mh.decoder {
                ff.update_layout(w, h, cfg.fit_mode, cfg.speed_percent);
            }
        }
    }

    pub fn reattach_after_shell_change(&mut self, cfg: &Config) {
        if let Some(video) = self.current_video.clone() {
            self.stop_and_clear();
            let _ = self.apply_video(cfg, &video);
        }
    }

    pub fn stop_and_clear(&mut self) {
        let old_host = self.host.take();
        for mut mh in self.hosts.drain(..) {
            mh.decoder = None;
            unsafe {
                let _ = DestroyWindow(mh.hwnd);
            }
        }
        refresh_desktop(old_host);
        self.backend_label = "-".to_string();
        self.last_status = "Đã dừng hình nền động".to_string();
        trim_working_set();
    }

    pub fn on_media_event(&mut self, event: u32, cfg: &Config) {
        let mut need_fallback = Vec::new();
        for (idx, mh) in self.hosts.iter_mut().enumerate() {
            if let Some(ActiveDecoder::MediaEngine(ref mut player)) = mh.decoder {
                player.on_event(event);
                if player.ready {
                    mh.fallback_deadline = None;
                    mh.force_redraw = true;
                    self.pending_post_init_trim = true;
                }
                if player.has_error() {
                    need_fallback.push(idx);
                }
            }
        }
        for idx in need_fallback {
            self.switch_host_to_ffmpeg(idx, cfg);
        }
    }

    fn switch_host_to_ffmpeg(&mut self, idx: usize, cfg: &Config) {
        let Some(ref video_path) = self.current_video else {
            return;
        };
        let Some(ref ff_path) = self.ffmpeg_path else {
            self.last_status = "Codec không được Windows hỗ trợ và không tìm thấy ffmpeg.exe".to_string();
            return;
        };
        if let Some(mh) = self.hosts.get_mut(idx) {
            log_line(&format!("Switching host {} to FFmpeg fallback: {}", idx, ff_path.display()));
            mh.decoder = None;
            mh.fallback_deadline = None;
            let ff_player = FfmpegPlayer::new(
                ff_path.clone(),
                video_path.clone(),
                mh.d3d.width,
                mh.d3d.height,
                cfg.target_fps,
                cfg.fit_mode,
                cfg.speed_percent,
                mh.d3d.is_discrete_gpu,
            );
            mh.decoder = Some(ActiveDecoder::Ffmpeg(ff_player));
            self.backend_label = if mh.d3d.is_discrete_gpu {
                "FFmpeg dự phòng (CUDA)".to_string()
            } else {
                "FFmpeg dự phòng".to_string()
            };
            self.last_status = "Đang phát qua FFmpeg (codec mở rộng)".to_string();
        }
    }

    pub fn tick(&mut self, cfg: &Config) {
        if self.user_paused || self.hosts.is_empty() {
            return;
        }

        let mut fallbacks = Vec::new();
        for (idx, mh) in self.hosts.iter_mut().enumerate() {
            if let Some(deadline) = mh.fallback_deadline {
                if Instant::now() >= deadline {
                    if let Some(ActiveDecoder::MediaEngine(ref player)) = mh.decoder {
                        if !player.ready {
                            fallbacks.push(idx);
                            continue;
                        }
                    }
                    mh.fallback_deadline = None;
                }
            }

            let min_interval =
                Duration::from_secs_f64(0.90 / (cfg.target_fps.clamp(15, 60) as f64));
            let force = mh.force_redraw;
            if !force {
                if let Some(last) = mh.last_render_at {
                    if last.elapsed() < min_interval {
                        continue;
                    }
                }
            }
            match mh.decoder {
                Some(ActiveDecoder::MediaEngine(ref mut player)) => {
                    if player.tick_and_render(&mh.d3d, cfg.fit_mode, force) {
                        mh.force_redraw = false;
                        mh.frames_rendered += 1;
                        mh.last_render_at = Some(Instant::now());
                        if mh.frames_rendered == 1 {
                            let (vw, vh) = player.video_size();
                            log_line(&format!(
                                "first frame rendered: video={}x{} surface={}x{} target_fps={}",
                                vw, vh, mh.d3d.width, mh.d3d.height, cfg.target_fps
                            ));
                        }
                    }
                }
                Some(ActiveDecoder::Ffmpeg(ref mut ff)) => {
                    if ff.tick_and_render(&mh.d3d) {
                        mh.force_redraw = false;
                        mh.frames_rendered += 1;
                        mh.last_render_at = Some(Instant::now());
                    }
                }
                None => {}
            }
        }

        for idx in fallbacks {
            self.switch_host_to_ffmpeg(idx, cfg);
        }
    }

    pub fn maintain_zorder(&mut self, cfg: &Config) {
        if self.hosts.is_empty() {
            return;
        }

        // Trim cold init pages once after video playback has settled (major RAM reduction).
        self.z_check_counter = self.z_check_counter.wrapping_add(1);
        if self.pending_post_init_trim && self.z_check_counter >= 1 {
            self.pending_post_init_trim = false;
            trim_working_set();
            if let Some(mh) = self.hosts.first() {
                let t = match mh.decoder {
                    Some(ActiveDecoder::MediaEngine(ref p)) => p.current_time(),
                    _ => 0.0,
                };
                log_line(&format!(
                    "post-init trim complete: frames={} video_time={:.2}s",
                    mh.frames_rendered, t
                ));
            }
        }
        if let Some(host) = self.host {
            if !is_host_valid(&host) {
                self.reattach_after_shell_change(cfg);
                return;
            }
            for mh in &self.hosts {
                ensure_z_order(mh.hwnd, &host);
            }
        }
    }

    fn set_decoder_paused(decoder: &mut Option<ActiveDecoder>, paused: bool) {
        match decoder {
            Some(ActiveDecoder::MediaEngine(ref player)) => {
                if paused {
                    player.pause();
                } else {
                    player.play();
                }
            }
            Some(ActiveDecoder::Ffmpeg(ref mut ff)) => ff.set_paused(paused),
            None => {}
        }
    }

    pub fn set_user_paused(&mut self, paused: bool) {
        self.user_paused = paused;
        for mh in &mut self.hosts {
            Self::set_decoder_paused(&mut mh.decoder, paused);
            if !paused {
                mh.force_redraw = true;
            }
        }
        if paused {
            self.last_status = "Đang tạm dừng".to_string();
            trim_working_set();
        } else {
            self.last_status = "Đang phát hình nền động".to_string();
        }
    }

    pub fn update_audio(&mut self, cfg: &Config) {
        for mh in &self.hosts {
            if let Some(ActiveDecoder::MediaEngine(ref player)) = mh.decoder {
                player.set_muted(cfg.muted);
                player.set_volume(cfg.volume);
            }
        }
    }

    pub fn update_playback_settings(&mut self, cfg: &Config) {
        for mh in &mut self.hosts {
            mh.force_redraw = true;
            match mh.decoder {
                Some(ActiveDecoder::MediaEngine(ref player)) => {
                    player.set_playback_rate(cfg.speed_percent);
                }
                Some(ActiveDecoder::Ffmpeg(ref mut ff)) => {
                    ff.update_layout(mh.d3d.width, mh.d3d.height, cfg.fit_mode, cfg.speed_percent);
                }
                None => {}
            }
        }
    }

    pub fn switch_gpu_mode(&mut self, cfg: &Config) -> Result<(), String> {
        if let Some(video) = self.current_video.clone() {
            self.stop_and_clear();
            self.apply_video(cfg, &video)
        } else {
            self.current_gpu_mode = cfg.gpu_mode;
            Ok(())
        }
    }

    pub fn switch_monitor_target(&mut self, cfg: &Config) -> Result<(), String> {
        if let Some(video) = self.current_video.clone() {
            self.stop_and_clear();
            self.apply_video(cfg, &video)
        } else {
            Ok(())
        }
    }
}

impl Drop for WallpaperManager {
    fn drop(&mut self) {
        self.stop_and_clear();
    }
}
