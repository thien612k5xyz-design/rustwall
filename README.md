# RustWall

Phần mềm chạy **hình nền động (live wallpaper)** viết bằng **Rust** thuần cho **Windows 10 / Windows 11 (hỗ trợ đầy đủ kiến trúc Raised Desktop của Windows 11 24H2 / 25H2 / 26H2)**.

## Điểm nổi bật

- **Siêu nhẹ & tối ưu RAM tối đa:**
  - Không dùng Electron, WebView2, Chromium, egui hay async runtime nặng nề.
  - Cửa sổ điều khiển được **hủy hoàn toàn** khỏi bộ nhớ khi đóng (ứng dụng tiếp tục chạy ẩn ở khay hệ thống).
  - Bề mặt hình nền dùng `WS_EX_NOREDIRECTIONBITMAP` + `DirectComposition` (không cấp phát GDI bitmap dư ~16 MB ở độ phân giải 2.8K).
  - Swap chain `DXGI_SWAP_EFFECT_FLIP_DISCARD`, `BufferCount = 2`, `MaximumFrameLatency = 1`.
  - Giải mã phần cứng zero-copy qua `IMFMediaEngine` + `IMFDXGIDeviceManager` — **0 frame giải mã lưu trong RAM hệ thống**.
  - Tự động cắt working set khi đóng UI / tạm dừng, và dừng hẳn timer render khi tạm dừng (`~0% CPU/GPU`).
- **Mặc định dùng GPU rời (tối ưu cho màn 2.8K / 4K):**
  - Tự chọn adapter có VRAM rời lớn nhất để giải mã và render thay vì làm iGPU chạy 100%.
  - Có thể chuyển nhanh giữa **GPU rời / iGPU tích hợp / Tự động** trong bảng điều khiển hoặc khay hệ thống.
  - Nếu video dùng codec Windows chưa hỗ trợ sẵn (ví dụ một số file `.mkv` / `.webm`), ứng dụng tự fallback sang `ffmpeg.exe` với `-hwaccel cuda` (khi dùng GPU rời) và **tắt hẳn tiến trình `ffmpeg`** khi tạm dừng để trả về `0 MB`.
- **Hỗ trợ định dạng video:** `.mp4`, `.mov`, `.m4v`, `.wmv`, `.avi`, `.mkv`, `.webm`.
- **Tính năng đầy đủ:**
  - Phát lặp vô hạn, bật/tắt tiếng, chỉnh âm lượng, tốc độ phát (`0.5x` – `2.0x`).
  - 3 chế độ co giãn: Phủ kín (cắt viền), Vừa khung (giữ tỉ lệ), Kéo giãn.
  - Giới hạn FPS (**30 FPS nhẹ nhất** / **60 FPS mượt nhất**) giúp giảm mạnh tải NVDEC/3D ở 2.8K.
  - Đa màn hình (Tất cả / Màn hình chính / Từng màn hình riêng).
  - Tự động thoát gọn gàng ngay khi **rút sạc / dùng pin** (`exit_on_battery=1` mặc định, nhận sự kiện `RegisterPowerSettingNotification` `GUID_ACDC_POWER_SOURCE`, 0% CPU thêm). Dùng `--allow-battery` hoặc chỉnh `exit_on_battery=0` trong `config.ini` nếu muốn chạy khi dùng pin.
  - Không chạy vòng quét tiến trình / cửa sổ toàn màn hình ngầm để tối ưu nhẹ tối đa (bạn chủ động **Tạm dừng** / **Dừng hẳn** / **Thoát** từ khay hệ thống khi chơi game).
  - Khởi động cùng Windows (chạy ẩn trong khay hệ thống).
  - Tự gắn lại khi `explorer.exe` khởi động lại hoặc đổi độ phân giải màn hình.
  - Danh sách video gần đây, lưu cấu hình tại `%APPDATA%\RustWall\config.ini`.

## Cách biên dịch

Yêu cầu toolchain Rust GNU (`stable-x86_64-pc-windows-gnu`) hoặc MSVC:

```powershell
.\build.bat
```

(Hoặc `cargo build --release` nếu máy đã cấu hình sẵn trình liên kết GNU/MSVC).

Tệp thực thi sau khi biên dịch nằm ở `target\release\rustwall.exe` (~409 KB).

## Cách sử dụng

- Chạy trực tiếp `rustwall.exe` để mở bảng điều khiển.
- Các tham số dòng lệnh tùy chọn:
  - `--minimized` (hoặc `-m`): chạy ẩn ngay trong khay hệ thống.
  - `--allow-battery`: tạm thời bỏ qua chế độ tự thoát khi rút sạc cho phiên chạy đó.
  - `--video "C:\duong-dan\video.mp4"` (hoặc `-v`): phát ngay video chỉ định.
- Đóng cửa sổ bảng điều khiển (`X`) chỉ đóng UI để tiết kiệm RAM, hình nền vẫn chạy bình thường. Muốn thoát hẳn, chuột phải vào biểu tượng **RustWall** ở khay hệ thống -> **Thoát RustWall**.
- Log chẩn đoán nhẹ (chỉ ghi lúc khởi tạo/chuyển GPU/lỗi): `%APPDATA%\RustWall\rustwall.log`.
