use windows::core::{implement, Interface, Result, BSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, S_OK, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11RenderTargetView, ID3D11Texture2D, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIDevice1, IDXGIFactory2,
    IDXGISwapChain1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFMediaEngine, IMFMediaEngineClassFactory,
    IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, IMFMediaError, MFCreateAttributes,
    MFCreateDXGIDeviceManager, MFVideoNormalizedRect, MFARGB, MF_MEDIA_ENGINE_CALLBACK,
    MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT_CANPLAY, MF_MEDIA_ENGINE_EVENT_ENDED,
    MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY,
    MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::config::{FitMode, GpuMode};

pub const WM_APP_MEDIA_EVENT: u32 = 0x8000 + 20;

#[implement(IMFMediaEngineNotify)]
struct MediaNotify {
    target_hwnd: isize,
}

impl IMFMediaEngineNotify_Impl for MediaNotify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, _param2: u32) -> Result<()> {
        // Forward key lifecycle events to the UI/message thread so no locks are needed.
        if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32
            || event == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32
            || event == MF_MEDIA_ENGINE_EVENT_CANPLAY.0 as u32
            || event == MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY.0 as u32
            || event == MF_MEDIA_ENGINE_EVENT_ENDED.0 as u32
        {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.target_hwnd as *mut _)),
                    WM_APP_MEDIA_EVENT,
                    WPARAM(event as usize),
                    LPARAM(param1 as isize),
                );
            }
        }
        Ok(())
    }
}

/// Shared Direct3D 11 + DirectComposition renderer for a single monitor host window.
pub struct D3DHost {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub swap_chain: IDXGISwapChain1,
    pub rtv: Option<ID3D11RenderTargetView>,
    pub dcomp_device: IDCompositionDevice,
    #[allow(dead_code)]
    pub dcomp_target: IDCompositionTarget,
    #[allow(dead_code)]
    pub dcomp_visual: IDCompositionVisual,
    pub width: u32,
    pub height: u32,
    pub adapter_name: String,
    pub is_discrete_gpu: bool,
}

/// Selects a hardware GPU adapter according to `GpuMode`.
/// Defaults to `Discrete` (largest dedicated VRAM, e.g. RTX 3060) so 2.8K/4K playback
/// uses NVDEC/discrete GPU instead of saturating the iGPU.
fn select_adapter(factory: &IDXGIFactory2, mode: GpuMode) -> Option<(IDXGIAdapter1, String, bool)> {
    let mut adapters: Vec<(u64, IDXGIAdapter1, String)> = Vec::new();
    let mut idx = 0u32;
    loop {
        let adapter = match unsafe { factory.EnumAdapters1(idx) } {
            Ok(a) => a,
            Err(_) => break,
        };
        idx += 1;
        let desc = match unsafe { adapter.GetDesc1() } {
            Ok(d) => d,
            Err(_) => continue,
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        adapters.push((desc.DedicatedVideoMemory as u64, adapter, name));
    }

    if adapters.is_empty() {
        return None;
    }

    let max_vram = adapters.iter().map(|(v, _, _)| *v).max().unwrap_or(0);
    let min_vram = adapters.iter().map(|(v, _, _)| *v).min().unwrap_or(0);

    let chosen = match mode {
        GpuMode::Discrete => adapters.into_iter().max_by_key(|(v, _, _)| *v),
        GpuMode::Integrated => adapters.into_iter().min_by_key(|(v, _, _)| *v),
        GpuMode::Auto => adapters.into_iter().next(),
    };

    chosen.map(|(vram, adapter, name)| {
        let is_discrete = max_vram > min_vram && vram == max_vram;
        (adapter, name, is_discrete)
    })
}

impl D3DHost {
    pub fn new(hwnd: HWND, width: u32, height: u32, gpu_mode: GpuMode) -> Result<Self> {
        let width = width.max(1);
        let height = height.max(1);

        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory1()?;
            let chosen = select_adapter(&factory, gpu_mode);
            let (adapter, adapter_name, is_discrete_gpu) = match chosen {
                Some((a, n, d)) => (Some(a), n, d),
                None => (None, "Mặc định hệ thống".to_string(), false),
            };

            let feature_levels = [
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];

            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let mut fl = D3D_FEATURE_LEVEL::default();

            let base_flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
            let driver_type = if adapter.is_some() {
                D3D_DRIVER_TYPE_UNKNOWN
            } else {
                windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE
            };
            let adapter_ref = adapter
                .as_ref()
                .map(|a| a.cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>().unwrap());

            let hr = D3D11CreateDevice(
                adapter_ref.as_ref(),
                driver_type,
                windows::Win32::Foundation::HMODULE::default(),
                base_flags,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut fl),
                Some(&mut context),
            );

            // Fallback without VIDEO_SUPPORT if a driver rejects it.
            if hr.is_err() {
                D3D11CreateDevice(
                    adapter_ref.as_ref(),
                    driver_type,
                    windows::Win32::Foundation::HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    Some(&mut fl),
                    Some(&mut context),
                )?;
            }

            let device = device.unwrap();
            let context = context.unwrap();

            // Enable multithread protection for Media Foundation DXGI Device Manager.
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let dxgi_device: IDXGIDevice = device.cast()?;
            if let Ok(dxgi_device1) = dxgi_device.cast::<IDXGIDevice1>() {
                // Minimum frame latency = lowest RAM/VRAM frame queue.
                let _ = dxgi_device1.SetMaximumFrameLatency(1);
            }

            // Double-buffered flip-discard swapchain for lowest VRAM footprint.
            let swap_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };

            let swap_chain = factory.CreateSwapChainForComposition(&device, &swap_desc, None)?;

            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;
            let dcomp_target = dcomp_device.CreateTargetForHwnd(hwnd, true)?;
            let dcomp_visual = dcomp_device.CreateVisual()?;
            dcomp_visual.SetContent(&swap_chain)?;
            dcomp_target.SetRoot(&dcomp_visual)?;
            dcomp_device.Commit()?;

            let back_buffer: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            device.CreateRenderTargetView(&back_buffer, None, Some(&mut rtv))?;

            Ok(Self {
                device,
                context,
                swap_chain,
                dcomp_device,
                dcomp_target,
                dcomp_visual,
                rtv: Some(rtv.unwrap()),
                width,
                height,
                adapter_name,
                is_discrete_gpu,
            })
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        let width = width.max(1);
        let height = height.max(1);
        if width == self.width && height == self.height {
            return Ok(());
        }
        unsafe {
            // Release all back-buffer RTV references BEFORE calling ResizeBuffers.
            self.context.OMSetRenderTargets(None, None);
            self.rtv = None;
            self.context.Flush();
            self.swap_chain.ResizeBuffers(
                2,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Default::default(),
            )?;
            let back_buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            self.device
                .CreateRenderTargetView(&back_buffer, None, Some(&mut rtv))?;
            self.rtv = rtv;
            self.width = width;
            self.height = height;
            let _ = self.dcomp_device.Commit();
        }
        Ok(())
    }

    pub fn back_buffer(&self) -> Result<ID3D11Texture2D> {
        unsafe { self.swap_chain.GetBuffer(0) }
    }

    pub fn clear_black(&mut self) {
        if let Some(ref rtv) = self.rtv {
            unsafe {
                let color = [0.0f32, 0.0f32, 0.0f32, 1.0f32];
                self.context.ClearRenderTargetView(rtv, &color);
            }
        }
        // Release RTV right after clearing to minimize retained D3D11 views.
        self.rtv = None;
    }

    pub fn present(&self) {
        unsafe {
            let _ = self.swap_chain.Present(0, Default::default());
        }
    }
}

/// Hardware-accelerated video player powered by Windows Media Foundation `IMFMediaEngine`.
pub struct MediaEnginePlayer {
    engine: IMFMediaEngine,
    _notify: IMFMediaEngineNotify,
    _reset_token: u32,
    _dxgi_manager: windows::Win32::Media::MediaFoundation::IMFDXGIDeviceManager,
    video_w: u32,
    video_h: u32,
    pub failed: bool,
    pub ready: bool,
}

impl MediaEnginePlayer {
    pub fn new(d3d: &D3DHost, notify_hwnd: HWND, video_path: &str) -> Result<Self> {
        unsafe {
            let mut reset_token = 0u32;
            let mut dxgi_manager = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager)?;
            let dxgi_manager = dxgi_manager.unwrap();
            dxgi_manager.ResetDevice(&d3d.device, reset_token)?;

            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 3)?;
            let attrs = attrs.unwrap();
            let notify: IMFMediaEngineNotify = MediaNotify {
                target_hwnd: notify_hwnd.0 as isize,
            }
            .into();

            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            attrs.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &dxgi_manager)?;
            attrs.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;

            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;

            // Use default frame-server mode (flags = 0) so we control exact aspect ratio
            // and never allocate hidden child playback windows.
            let engine = factory.CreateInstance(0, &attrs)?;
            let _ = engine.SetAutoPlay(true);
            let _ = engine.SetLoop(true);

            let uri = path_to_file_url(video_path);
            let bstr = BSTR::from(uri.as_str());
            engine.SetSource(&bstr)?;

            Ok(Self {
                engine,
                _notify: notify,
                _reset_token: reset_token,
                _dxgi_manager: dxgi_manager,
                video_w: 0,
                video_h: 0,
                failed: false,
                ready: false,
            })
        }
    }

    pub fn on_event(&mut self, event: u32) {
        if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
            self.failed = true;
        } else if event == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32
            || event == MF_MEDIA_ENGINE_EVENT_CANPLAY.0 as u32
            || event == MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY.0 as u32
        {
            self.ready = true;
            unsafe {
                let mut vw = 0u32;
                let mut vh = 0u32;
                if self.engine.GetNativeVideoSize(Some(&mut vw), Some(&mut vh)).is_ok()
                    && vw > 0
                    && vh > 0
                {
                    self.video_w = vw;
                    self.video_h = vh;
                }
            }
        }
    }

    pub fn set_muted(&self, muted: bool) {
        unsafe {
            let _ = self.engine.SetMuted(muted);
        }
    }

    pub fn set_volume(&self, volume_0_to_100: u32) {
        let v = (volume_0_to_100.min(100) as f64) / 100.0;
        unsafe {
            let _ = self.engine.SetVolume(v);
        }
    }

    pub fn set_playback_rate(&self, speed_percent: u32) {
        let r = (speed_percent.clamp(25, 250) as f64) / 100.0;
        unsafe {
            let _ = self.engine.SetPlaybackRate(r);
        }
    }

    pub fn play(&self) {
        unsafe {
            let _ = self.engine.Play();
        }
    }

    pub fn pause(&self) {
        unsafe {
            let _ = self.engine.Pause();
        }
    }

    #[allow(dead_code)]
    pub fn video_size(&self) -> (u32, u32) {
        (self.video_w, self.video_h)
    }

    pub fn current_time(&self) -> f64 {
        unsafe { self.engine.GetCurrentTime() }
    }

    pub fn has_error(&self) -> bool {
        if self.failed {
            return true;
        }
        // Call raw COM vtable directly because GetError returns S_OK with NULL pointer
        // when there is no error (and Err only on real COM failures).
        unsafe {
            let mut err_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let hr = (Interface::vtable(&self.engine).GetError)(self.engine.as_raw(), &mut err_ptr);
            if hr.is_err() {
                return true;
            }
            if !err_ptr.is_null() {
                // Take ownership solely to release the COM reference cleanly.
                drop(IMFMediaError::from_raw(err_ptr));
                return true;
            }
            false
        }
    }

    /// Transfers a new hardware-decoded frame straight into the D3D11 swap chain back buffer
    /// if a new frame is ready. Returns `true` if a frame was rendered.
    pub fn tick_and_render(&mut self, d3d: &D3DHost, fit: FitMode, force: bool) -> bool {
        unsafe {
            // Must inspect raw HRESULT because S_FALSE (1) means "no new frame yet"
            // and would be treated as Ok by the Result<()> projection.
            let mut pts = 0i64;
            let hr = (Interface::vtable(&self.engine).OnVideoStreamTick)(
                self.engine.as_raw(),
                &mut pts,
            );
            if hr.is_err() || (hr != S_OK && !force) {
                return false;
            }
            if !self.engine.HasVideo().as_bool() {
                return false;
            }

            if self.video_w == 0 || self.video_h == 0 {
                let mut vw = 0u32;
                let mut vh = 0u32;
                if self.engine.GetNativeVideoSize(Some(&mut vw), Some(&mut vh)).is_ok() {
                    self.video_w = vw;
                    self.video_h = vh;
                }
            }

            let Ok(back_buffer) = d3d.back_buffer() else {
                return false;
            };

            let (src_norm, dst_rect) =
                compute_video_layout(self.video_w, self.video_h, d3d.width, d3d.height, fit);

            let bg = MFARGB {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbAlpha: 255,
            };

            if self
                .engine
                .TransferVideoFrame(&back_buffer, Some(&src_norm), &dst_rect, Some(&bg))
                .is_ok()
            {
                d3d.present();
                true
            } else {
                false
            }
        }
    }

    pub fn shutdown(&self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

impl Drop for MediaEnginePlayer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn compute_video_layout(
    vw: u32,
    vh: u32,
    dw: u32,
    dh: u32,
    fit: FitMode,
) -> (MFVideoNormalizedRect, RECT) {
    let full_src = MFVideoNormalizedRect {
        left: 0.0,
        top: 0.0,
        right: 1.0,
        bottom: 1.0,
    };
    let full_dst = RECT {
        left: 0,
        top: 0,
        right: dw as i32,
        bottom: dh as i32,
    };
    if vw == 0 || vh == 0 || dw == 0 || dh == 0 {
        return (full_src, full_dst);
    }

    let va = vw as f32 / vh as f32;
    let da = dw as f32 / dh as f32;

    match fit {
        FitMode::Stretch => (full_src, full_dst),
        FitMode::Fill => {
            if va > da {
                // Video is wider than screen: crop left/right.
                let visible_w = da / va;
                let margin = (1.0 - visible_w) * 0.5;
                (
                    MFVideoNormalizedRect {
                        left: margin,
                        top: 0.0,
                        right: 1.0 - margin,
                        bottom: 1.0,
                    },
                    full_dst,
                )
            } else {
                // Video is taller than screen: crop top/bottom.
                let visible_h = va / da;
                let margin = (1.0 - visible_h) * 0.5;
                (
                    MFVideoNormalizedRect {
                        left: 0.0,
                        top: margin,
                        right: 1.0,
                        bottom: 1.0 - margin,
                    },
                    full_dst,
                )
            }
        }
        FitMode::Fit => {
            if va > da {
                let target_h = ((dw as f32) / va).round().max(1.0) as i32;
                let y = ((dh as i32) - target_h) / 2;
                (
                    full_src,
                    RECT {
                        left: 0,
                        top: y,
                        right: dw as i32,
                        bottom: y + target_h,
                    },
                )
            } else {
                let target_w = ((dh as f32) * va).round().max(1.0) as i32;
                let x = ((dw as i32) - target_w) / 2;
                (
                    full_src,
                    RECT {
                        left: x,
                        top: 0,
                        right: x + target_w,
                        bottom: dh as i32,
                    },
                )
            }
        }
    }
}

/// Converts a local Windows path into a file:/// URL understood by IMFMediaEngine.
fn path_to_file_url(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let mut out = String::with_capacity(normalized.len() + 16);
    out.push_str("file:///");
    for b in normalized.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                let hex = b"0123456789ABCDEF";
                out.push(hex[(b >> 4) as usize] as char);
                out.push(hex[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}
