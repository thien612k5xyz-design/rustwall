use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};

const RUN_KEY_PATH: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE_NAME: PCWSTR = w!("RustWall");
const MAX_RECENT: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitMode {
    Fill,
    Fit,
    Stretch,
}

impl FitMode {
    pub fn as_str(self) -> &'static str {
        match self {
            FitMode::Fill => "fill",
            FitMode::Fit => "fit",
            FitMode::Stretch => "stretch",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "fit" => FitMode::Fit,
            "stretch" => FitMode::Stretch,
            _ => FitMode::Fill,
        }
    }

    pub fn label_vi(self) -> &'static str {
        match self {
            FitMode::Fill => "Phủ kín (cắt viền)",
            FitMode::Fit => "Vừa khung (giữ tỉ lệ)",
            FitMode::Stretch => "Kéo giãn toàn màn hình",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuMode {
    Discrete,
    Integrated,
    Auto,
}

impl GpuMode {
    pub fn as_str(self) -> &'static str {
        match self {
            GpuMode::Discrete => "discrete",
            GpuMode::Integrated => "integrated",
            GpuMode::Auto => "auto",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "integrated" => GpuMode::Integrated,
            "auto" => GpuMode::Auto,
            _ => GpuMode::Discrete,
        }
    }

    pub fn label_vi(self) -> &'static str {
        match self {
            GpuMode::Discrete => "GPU rời (mạnh, tối ưu 2.8K/4K)",
            GpuMode::Integrated => "iGPU tích hợp (tiết kiệm pin)",
            GpuMode::Auto => "Tự động (theo Windows)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorTarget {
    All,
    Primary,
    Index(usize),
}

impl MonitorTarget {
    pub fn to_key(self) -> String {
        match self {
            MonitorTarget::All => "all".to_string(),
            MonitorTarget::Primary => "primary".to_string(),
            MonitorTarget::Index(i) => format!("index:{}", i),
        }
    }

    pub fn from_key(s: &str) -> Self {
        let s = s.trim();
        if s.eq_ignore_ascii_case("primary") {
            MonitorTarget::Primary
        } else if let Some(rest) = s.strip_prefix("index:") {
            rest.parse::<usize>()
                .map(MonitorTarget::Index)
                .unwrap_or(MonitorTarget::All)
        } else {
            MonitorTarget::All
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub current_video: Option<String>,
    pub fit_mode: FitMode,
    pub gpu_mode: GpuMode,
    pub muted: bool,
    pub volume: u32,
    pub speed_percent: u32,
    pub exit_on_battery: bool,
    pub monitor_target: MonitorTarget,
    pub target_fps: u32,
    pub recent: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            current_video: None,
            fit_mode: FitMode::Fill,
            gpu_mode: GpuMode::Discrete,
            muted: true,
            volume: 30,
            speed_percent: 100,
            exit_on_battery: true,
            monitor_target: MonitorTarget::All,
            target_fps: 30,
            recent: Vec::new(),
        }
    }
}

impl Config {
    pub fn config_path() -> PathBuf {
        let base = env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("RustWall").join("config.ini")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let Ok(content) = fs::read_to_string(&path) else {
            return Self::default();
        };

        let mut cfg = Self::default();
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            match k {
                "current_video" if !v.is_empty() => cfg.current_video = Some(v.to_string()),
                "fit_mode" => cfg.fit_mode = FitMode::from_str(v),
                "gpu_mode" => cfg.gpu_mode = GpuMode::from_str(v),
                "muted" => cfg.muted = matches!(v, "1" | "true" | "yes"),
                "volume" => {
                    if let Ok(val) = v.parse::<u32>() {
                        cfg.volume = val.min(100);
                    }
                }
                "speed_percent" => {
                    if let Ok(val) = v.parse::<u32>() {
                        cfg.speed_percent = val.clamp(25, 250);
                    }
                }
                "exit_on_battery" => {
                    cfg.exit_on_battery = matches!(v, "1" | "true" | "yes")
                }
                "monitor_target" => cfg.monitor_target = MonitorTarget::from_key(v),
                "target_fps" | "low_power_ffmpeg_fps" => {
                    if let Ok(val) = v.parse::<u32>() {
                        cfg.target_fps = val.clamp(15, 60);
                    }
                }
                "recent" if !v.is_empty() => {
                    if cfg.recent.len() < MAX_RECENT
                        && !cfg.recent.iter().any(|item| item.eq_ignore_ascii_case(v))
                    {
                        cfg.recent.push(v.to_string());
                    }
                }
                _ => {}
            }
        }
        cfg
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut out = String::with_capacity(512);
        out.push_str("# Cau hinh RustWall\n");
        if let Some(ref video) = self.current_video {
            out.push_str("current_video=");
            out.push_str(&sanitize_line(video));
            out.push('\n');
        }
        out.push_str("fit_mode=");
        out.push_str(self.fit_mode.as_str());
        out.push('\n');
        out.push_str("gpu_mode=");
        out.push_str(self.gpu_mode.as_str());
        out.push('\n');
        out.push_str(if self.muted { "muted=1\n" } else { "muted=0\n" });
        out.push_str("volume=");
        out.push_str(&self.volume.to_string());
        out.push('\n');
        out.push_str("speed_percent=");
        out.push_str(&self.speed_percent.to_string());
        out.push('\n');
        out.push_str(if self.exit_on_battery {
            "exit_on_battery=1\n"
        } else {
            "exit_on_battery=0\n"
        });
        out.push_str("monitor_target=");
        out.push_str(&self.monitor_target.to_key());
        out.push('\n');
        out.push_str("target_fps=");
        out.push_str(&self.target_fps.to_string());
        out.push('\n');
        for item in &self.recent {
            out.push_str("recent=");
            out.push_str(&sanitize_line(item));
            out.push('\n');
        }
        let _ = fs::write(path, out);
    }

    pub fn add_recent(&mut self, video_path: &str) {
        self.recent
            .retain(|item| !item.eq_ignore_ascii_case(video_path));
        self.recent.insert(0, video_path.to_string());
        self.recent.truncate(MAX_RECENT);
    }

    pub fn remove_recent(&mut self, idx: usize) {
        if idx < self.recent.len() {
            self.recent.remove(idx);
        }
    }
}

fn sanitize_line(s: &str) -> String {
    s.chars().filter(|&c| c != '\r' && c != '\n').collect()
}

pub fn display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn is_autostart_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY_PATH, Some(0), KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let exists = RegQueryValueExW(hkey, RUN_VALUE_NAME, None, None, None, None).is_ok();
        let _ = RegCloseKey(hkey);
        exists
    }
}

pub fn set_autostart(enabled: bool) -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY_PATH, Some(0), KEY_WRITE, &mut hkey).is_err() {
            return false;
        }
        let ok = if enabled {
            if let Ok(exe) = env::current_exe() {
                let cmd = format!("\"{}\" --minimized", exe.to_string_lossy());
                let wide = to_wide_null(&cmd);
                let bytes = std::slice::from_raw_parts(
                    wide.as_ptr() as *const u8,
                    wide.len() * std::mem::size_of::<u16>(),
                );
                RegSetValueExW(hkey, RUN_VALUE_NAME, Some(0), REG_SZ, Some(bytes)).is_ok()
            } else {
                false
            }
        } else {
            RegDeleteValueW(hkey, RUN_VALUE_NAME).is_ok()
        };
        let _ = RegCloseKey(hkey);
        ok
    }
}
