use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::D3D11_BOX;

use crate::config::FitMode;
use crate::media_engine::D3DHost;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Ultra-lightweight fallback player powered by `ffmpeg.exe` for formats unsupported by
/// Windows Media Foundation (e.g. `.webm`, `.mkv`, VP9/AV1 without OS extensions).
///
/// Optimizations:
/// - Only spawned if Media Foundation fails on a video file.
/// - Requests `-hwaccel cuda` when running on a discrete NVIDIA GPU (or `d3d11va` otherwise)
///   so 2.8K/4K decoding stays off the CPU and avoids saturating the iGPU.
/// - Decodes straight to monitor resolution into ONE reused buffer, then uploads directly
///   via `UpdateSubresource` (no duplicate staging texture in VRAM/RAM).
/// - Kills `ffmpeg.exe` and frees the buffer completely when paused.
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
    frame_buf: Vec<u8>,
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
            frame_buf: Vec::new(),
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
        self.kill_process();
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

        if let Ok(child) = cmd.spawn() {
            let needed = (self.width as usize)
                .saturating_mul(self.height as usize)
                .saturating_mul(4);
            if self.frame_buf.len() != needed {
                self.frame_buf = vec![0u8; needed];
            }
            self.child = Some(child);
            self.started_at = Instant::now();
            self.next_frame_due = Instant::now();
        }
    }

    fn kill_process(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        if paused {
            self.accumulated_secs += self.started_at.elapsed().as_secs_f64();
            self.kill_process();
            // Drop raw frame buffer immediately to release RAM while paused.
            self.frame_buf = Vec::new();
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

        let Some(ref mut child) = self.child else {
            return false;
        };
        let Some(stdout) = child.stdout.as_mut() else {
            return false;
        };

        if stdout.read_exact(&mut self.frame_buf).is_err() {
            // If CUDA hwaccel exited immediately before producing a frame, retry with auto hwaccel.
            let retry_cuda = if !self.rendered_any && self.used_hwaccel {
                false
            } else {
                self.prefer_cuda
            };
            self.kill_process();
            self.spawn_process(0.0, retry_cuda);
            return false;
        }

        let Ok(back_buffer) = d3d.back_buffer() else {
            return false;
        };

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
                self.frame_buf.as_ptr() as *const _,
                row_pitch,
                0,
            );
        }

        d3d.present();
        self.rendered_any = true;
        self.next_frame_due = now + self.frame_interval;
        true
    }
}

impl Drop for FfmpegPlayer {
    fn drop(&mut self) {
        self.kill_process();
    }
}
