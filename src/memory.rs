use std::env;
use std::path::PathBuf;
use std::process::Command;

use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::GetCurrentProcess;

/// Gently trims unused pages from the process working set (e.g. after closing the UI
/// window or entering pause). Do NOT call inside a per-frame render loop.
pub fn trim_working_set() {
    unsafe {
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Writes a lightweight diagnostic line to `%APPDATA%\RustWall\rustwall.log` (lifecycle events only).
pub fn log_line(msg: &str) {
    use std::io::Write;
    let base = env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("RustWall");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("rustwall.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{}", msg);
    }
}

pub fn reset_log() {
    let base = env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let path = base.join("RustWall").join("rustwall.log");
    let _ = std::fs::write(path, "");
}

/// Searches for ffmpeg.exe next to the executable, in PATH, or under WinGet Packages.
pub fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join("ffmpeg.exe");
            if local.is_file() {
                return Some(local);
            }
        }
    }

    // Check PATH manually without spawning a shell.
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let candidate = dir.join("ffmpeg.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // Check WinGet package directory (common on Windows 11).
    if let Some(local_appdata) = env::var_os("LOCALAPPDATA") {
        let packages_dir = PathBuf::from(local_appdata)
            .join("Microsoft")
            .join("WinGet")
            .join("Packages");
        if let Ok(entries) = std::fs::read_dir(packages_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if name.contains("ffmpeg") {
                    if let Some(found) = find_file_recursive(&entry.path(), "ffmpeg.exe", 4) {
                        return Some(found);
                    }
                }
            }
        }
    }

    // Fallback check via command presence.
    let _ = Command::new("ffmpeg");
    None
}

fn find_file_recursive(dir: &PathBuf, target_name: &str, max_depth: usize) -> Option<PathBuf> {
    if max_depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Some(name) = path.file_name() {
                if name.to_string_lossy().eq_ignore_ascii_case(target_name) {
                    return Some(path);
                }
            }
        } else if path.is_dir() {
            if let Some(found) = find_file_recursive(&path, target_name, max_depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

/// Checks whether a file extension is a supported video format.
pub fn is_supported_video(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".mp4")
        || lower.ends_with(".mov")
        || lower.ends_with(".mkv")
        || lower.ends_with(".webm")
        || lower.ends_with(".avi")
        || lower.ends_with(".wmv")
        || lower.ends_with(".m4v")
}
