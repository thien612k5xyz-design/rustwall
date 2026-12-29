use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::D3D11_BOX;

use crate::config::FitMode;
use crate::media_engine::D3DHost;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct FrameSlot {
    ready: Option<Vec<u8>>,
    spare: Option<Vec<u8>>,
    stop: bool,
    eof_before_frame: bool,
    eof: bool,
}

/// Ultra-lightweight fallback player powered by `ffmpeg.exe` for formats unsupported by
/// Windows Media Foundation (e.g. `.webm`, `.mkv`, VP9/AV1 without OS extensions).
///
/// Optimizations:
/// - Only spawned if Media Foundation fails on a video file.
/// - Reads pipe I/O on a background thread so the UI/tray thread never blocks.
/// - Swaps two pre-allocated buffers in O(1) (zero per-frame cloning).
/// - Kills `ffmpeg.exe`, joins reader thread, and drops buffers completely when paused.
pub struct FfmpegPlayer {
    ffmpeg_path: PathBuf,
    video_path: String,
    width: u32,
    height: u32,
    fps: u32,
    fit: FitMode,
    speed_percent: u32,
    prefer_cuda: bool,
    child: Option<Child>,
    reader: Option<JoinHandle<()>>,
    shared: Option<Arc<(Mutex<FrameSlot>, Condvar)>>,
    next_frame_due: Instant,
    frame_interval: Duration,
    paused: bool,
    started_at: Instant,
    accumulated_secs: f64,
    used_hwaccel: bool,
    rendered_any: bool,
}

impl FfmpegPlayer {
    pub fn new(
        ffmpeg_path: PathBuf,
        video_path: String,
        width: u32,
        height: u32,
        fps: u32,
        fit: FitMode,
        speed_percent: u32,
        prefer_cuda: bool,
    ) -> Self {
        let width = width.max(2) & !1;
        let height = height.max(2) & !1;
        let fps = fps.clamp(15, 60);
        let speed_percent = speed_percent.clamp(25, 250);
        let effective_fps = (fps as f64) * (speed_percent as f64 / 100.0);
        let frame_interval =
            Duration::from_secs_f64((1.0 / effective_fps.max(5.0)).clamp(0.01, 0.2));

        let mut player = Self {
            ffmpeg_path,
            video_path,
            width,
            height,
            fps,
            fit,
            speed_percent,
            prefer_cuda,
            child: None,
            reader: None,
            shared: None,
            next_frame_due: Instant::now(),
            frame_interval,
            paused: false,
            started_at: Instant::now(),
            accumulated_secs: 0.0,
            used_hwaccel: prefer_cuda,
            rendered_any: false,
        };
        player.spawn_process(0.0, prefer_cuda);
        player
    }

    fn build_filter(&self) -> String {
        let speed = self.speed_percent as f64 / 100.0;
        let pts_filter = if (speed - 1.0).abs() > 0.01 {
            format!("setpts=PTS/{:.3},", speed)
        } else {
            String::new()
        };
        match self.fit {
            FitMode::Fill => format!(
                "{}fps={},scale={}:{}:force_original_aspect_ratio=increase:flags=fast_bilinear,crop={}:{}",
                pts_filter, self.fps, self.width, self.height, self.width, self.height
            ),
            FitMode::Fit => format!(
                "{}fps={},scale={}:{}:force_original_aspect_ratio=decrease:flags=fast_bilinear,pad={}:{}:(ow-iw)/2:(oh-ih)/2:black",
                pts_filter, self.fps, self.width, self.height, self.width, self.height
            ),
            FitMode::Stretch => format!(
                "{}fps={},scale={}:{}:flags=fast_bilinear",
                pts_filter, self.fps, self.width, self.height
            ),
        }
    }

    fn spawn_process(&mut self, start_secs: f64, try_cuda: bool) {
        self.stop_process();
        self.used_hwaccel = try_cuda;
        self.rendered_any = false;

        let vf = self.build_filter();
        let mut cmd = Command::new(&self.ffmpeg_path);
        cmd.creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error");

        if try_cuda {
            cmd.arg("-hwaccel").arg("cuda");
        } else {
            cmd.arg("-hwaccel").arg("auto");
        }

        cmd.arg("-threads")
            .arg("2")
            .arg("-stream_loop")
            .arg("-1");

        if start_secs > 0.1 {
            cmd.arg("-ss").arg(format!("{:.2}", start_secs));
        }

        cmd.arg("-i")
            .arg(&self.video_path)
            .arg("-an")
            .arg("-vf")
            .arg(vf)
            .arg("-f")
            .arg("rawvideo")
            .arg("-pix_fmt")
            .arg("bgra")
            .arg("pipe:1");

        let Ok(mut child) = cmd.spawn() else {
            return;
        };
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return;
        };

        let frame_bytes = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4);
        if frame_bytes == 0 {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }

        let shared = Arc::new((
            Mutex::new(FrameSlot {
                ready: None,
                spare: Some(vec![0u8; frame_bytes]),
                stop: false,
                eof_before_frame: false,
                eof: false,
            }),
            Condvar::new(),
        ));
        let thread_shared = Arc::clone(&shared);

        let reader = thread::spawn(move || {
            let mut work_buf = vec![0u8; frame_bytes];
            let mut got_any = false;
            loop {
                if stdout.read_exact(&mut work_buf).is_err() {
                    let (lock, cvar) = &*thread_shared;
                    if let Ok(mut slot) = lock.lock() {
                        slot.eof = true;
                        slot.eof_before_frame = !got_any;
                        cvar.notify_all();
                    }
                    break;
                }
                got_any = true;
                let (lock, cvar) = &*thread_shared;
                let Ok(mut slot) = lock.lock() else {
                    break;
                };
                if slot.stop {
                    break;
                }
                // Swap with unread ready buffer (drop oldest frame) or take spare.
                if let Some(old_ready) = slot.ready.replace(work_buf) {
                    work_buf = old_ready;
                } else if let Some(spare) = slot.spare.take() {
                    work_buf = spare;
                } else {
                    // Wait for UI to return spare buffer; at most 2 buffers ever exist.
                    let res = cvar.wait_while(slot, |s| !s.stop && s.spare.is_none());
                    let Ok(mut slot) = res else {
                        break;
                    };
                    if slot.stop {
                        break;
                    }
                    if let Some(spare) = slot.spare.take() {
                        work_buf = spare;
                    } else {
                        continue;
                    }
                }
            }
        });

        self.child = Some(child);
        self.reader = Some(reader);
        self.shared = Some(shared);
        self.started_at = Instant::now();
        self.next_frame_due = Instant::now();
    }

    fn stop_process(&mut self) {
        if let Some(ref shared) = self.shared {
            let (lock, cvar) = &**shared;
            if let Ok(mut slot) = lock.lock() {
                slot.stop = true;
                cvar.notify_all();
            }
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        // Frees both frame buffers immediately.
        self.shared = None;
    }

    pub fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        if paused {
            self.accumulated_secs += self.started_at.elapsed().as_secs_f64();
            self.stop_process();
        } else {
            self.spawn_process(self.accumulated_secs, self.prefer_cuda);
        }
    }

    pub fn update_layout(&mut self, width: u32, height: u32, fit: FitMode, speed_percent: u32) {
        let width = width.max(2) & !1;
        let height = height.max(2) & !1;
        let speed_percent = speed_percent.clamp(25, 250);
        if width == self.width
            && height == self.height
            && fit == self.fit
            && speed_percent == self.speed_percent
        {
            return;
        }
        self.width = width;
        self.height = height;
        self.fit = fit;
        self.speed_percent = speed_percent;
        let effective_fps = (self.fps as f64) * (speed_percent as f64 / 100.0);
        self.frame_interval =
            Duration::from_secs_f64((1.0 / effective_fps.max(5.0)).clamp(0.01, 0.2));
        if !self.paused {
            self.accumulated_secs += self.started_at.elapsed().as_secs_f64();
            self.spawn_process(self.accumulated_secs, self.prefer_cuda);
        }
    }

    pub fn tick_and_render(&mut self, d3d: &D3DHost) -> bool {
        if self.paused {
            return false;
        }
        let now = Instant::now();
        if now < self.next_frame_due {
            return false;
        }

        let (frame, restart_retry_cuda) = {
            let Some(ref shared) = self.shared else {
                return false;
            };
            let (lock, _) = &**shared;
            let Ok(mut slot) = lock.try_lock() else {
                return false;
            };
            let frame = slot.ready.take();
            let restart = if frame.is_none() && slot.eof {
                let retry_cuda = if slot.eof_before_frame && self.used_hwaccel {
                    false
                } else {
                    self.prefer_cuda
                };
                Some(retry_cuda)
            } else {
                None
            };
            (frame, restart)
        };

        if let Some(retry_cuda) = restart_retry_cuda {
            self.stop_process();
            self.spawn_process(0.0, retry_cuda);
            return false;
        }

        let Some(frame) = frame else {
            return false;
        };

        let mut presented = false;
        if let Ok(back_buffer) = d3d.back_buffer() {
            let copy_w = self.width.min(d3d.width);
            let copy_h = self.height.min(d3d.height);
            let row_pitch = self.width.saturating_mul(4);
            let dst_box = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: copy_w,
                bottom: copy_h,
                back: 1,
            };
            unsafe {
                d3d.context.UpdateSubresource(
                    &back_buffer,
                    0,
                    Some(&dst_box),
                    frame.as_ptr() as *const _,
                    row_pitch,
                    0,
                );
            }
            d3d.present();
            self.rendered_any = true;
            self.next_frame_due = now + self.frame_interval;
            presented = true;
        }

        // Return buffer to spare slot so reader thread reuses it with zero allocation.
        if let Some(ref shared) = self.shared {
            let (lock, cvar) = &**shared;
            if let Ok(mut slot) = lock.lock() {
                if slot.spare.is_none() {
                    slot.spare = Some(frame);
                }
                cvar.notify_all();
            }
        }

        presented
    }
}

impl Drop for FfmpegPlayer {
    fn drop(&mut self) {
        self.stop_process();
    }
}
