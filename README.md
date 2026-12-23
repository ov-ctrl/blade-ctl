# Blade Control (`blade-ctl`)

Lightweight, zero-telemetry, **0.00% idle CPU** native Rust replacement for **Razer Synapse 4** purpose-built for the **Razer Blade 15 (2023) — `RZ09-0485`** (`VID 0x1532`, `PID 0x029E` / `PID 670`), featuring a compact **G-Helper-style** UI, system tray integration, and native Win32 OSD notifications.

> **Why `blade-ctl`?** Razer Synapse 4 runs 11+ background Windows services and multiple Node/Electron processes consuming hundreds of megabytes of RAM. `blade-ctl` is a single portable native `.exe` (~4.3 MB) with **0.00% CPU usage and ~13 MB RAM while in the system tray** (the OpenGL window and GPU context are completely unloaded when closed to tray), zero telemetry, zero network access, and direct USB HID communication with the Razer Embedded Controller (EC).

---

## Highlights

### 1. Performance Modes, Boost & Fan Control
- **Performance Modes (`0x0D 0x02`):**
  - **AC Power:** `Silent`, `Balanced`, and `Custom`
  - **Battery (DC):** Both `Silent` and `Balanced` unlocked on battery
- **Custom Mode Controls (`0x0D 0x07` / `0x07 0x0F`):**
  - **CPU Boost:** `Low` / `Medium` / `High` / `Boost`
  - **GPU Boost:** `Low` / `Medium` / `High`
  - **Fan Profile:** `Auto Curve` or `Max Fan Speed`
- **Manual Fan Control (`0x0D 0x01`):** `Auto (EC)` or manual target speed (`3400–5200 RPM`) in `Balanced` and `Silent` modes on AC, with live CPU & GPU fan RPM telemetry (`0x0D 0x88`, polled only while the UI window is open).
- **Windows 11 Power Mode Sync:** Automatically syncs the Windows Power Overlay (`Best Power Efficiency` / `Balanced` / `Best Performance`) via `PowerSetActiveOverlayScheme`.
- **Sleep, Fast Startup & AC/DC Recovery:** Subscribes to `PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND` / `PBT_APMPOWERSTATUSCHANGE` to automatically reconnect USB HID and re-apply all saved hardware settings across Sleep, Modern Standby, Hibernate, Windows 11 Fast Startup, and AC/Battery hot-plug.

### 2. Chroma Studio & 12 Official Quick Effects (Zero-Idle-CPU Engine)
- **Hardware-Native `Static` & `Off`:** Uses native EC hardware commands (`0x03 0x0A`) for `Static` and `Off` (**0% CPU, 0 USB packets/sec**), and automatically sleeps demand-driven effects (`Ripple`, `Reactive`, `Audio Meter`) whenever keys/audio settle to black.
- **Exact `PID 670` Matrix Protocol (`rzDevice25LedMatrixSkipSetEffect`):** Streams the `6 × 16` LED matrix (`80` physical keys) at 25 FPS during active animations without matrix scan blanking, dynamically enabling high-resolution timer ticks only while actively animating.
- **All 12 Official Quick Effects:**
  - `Static`, `Breathing` (1-color / 2-color / Random), `Spectrum Cycling`, `Wave` (Left / Right), `Starlight` (1-color / 2-color / Random), `Fire`, `Wheel`, `Tidal`, `Off`
  - **`Reactive` & `Ripple`:** Driven by real physical keystrokes (`WH_KEYBOARD_LL` on a dedicated zero-lock Win32 message thread)
  - **`Audio Meter`:** Driven by real-time Windows WASAPI audio peak levels (`IAudioMeterInformation`, parked at 0% CPU when inactive)
  - **`Ambient Awareness`:** Driven by cached GDI desktop screen color sampling
- **Chroma Studio (Per-Key RGB & Multi-Layer Editor):**
  - Interactive 80-key visual keyboard canvas with `Select`, `Brush`, `Pipette`, `Eraser`, and quick groups (`All`, `WASD`, `Arrows`, `F1–F12`, `1–0`, `A–Z`, `Mods`)
  - Stackable layers (`Static`, `Horizontal / Vertical / Diagonal Gradient`, `Radial Glow`, `Spectrum Map`, `Animated Wave`, `Animated Breathing`, `Animated Wheel`, `Animated Fire`, `Animated Tidal`) + 5 built-in presets
- **Unified Keyboard Brightness + Dual AC/Battery Lid Logo:**
  - Single unified keyboard brightness across AC & Battery (turning backlight off stays off across power changes and reboots).
  - Independent **Lid Logo LED (`0x03 0x00` / `0x02`)** profiles for **AC Power (`Logo (AC)`)** and **Battery (`Logo (Batt)`)**: `Off`, `Static`, or `Breathing`.
- **Display Power Off Auto-Blackout:** Optional automatic keyboard & logo blackout **only when the display powers off** (`GUID_CONSOLE_DISPLAY_STATE`).

### 3. Internal Laptop Display Refresh Rate, Native `Fn` Hotkeys & OSD
- **Internal Laptop Screen Refresh Rate (`QueryDisplayConfig`):** Targets **strictly the built-in laptop panel (`eDP / INTERNAL`)** for one-click or `Fn + R` switching between `60 Hz` and `240 Hz` — external HDMI / DisplayPort / USB-C monitors are never touched.
- **Fn-Row Mode Switcher:** Toggle `F1–F12 Primary` vs. `Multimedia (No Fn)` mode (with instant native `\\.\LCD` IOCTL panel brightness control).
- **Instant Event-Driven Hotkeys with Non-Activating Win32 OSD Overlay (works 24/7 in Tray):**
  - `Fn + P` — Cycle Performance Mode (`Balanced` → `Silent` → `Custom` on AC; `Silent` ↔ `Balanced` on DC)
  - `Fn + R` — Toggle Internal Laptop Screen Refresh Rate (`60 Hz` ↔ `240 Hz`)
  - `Fn + T` — Toggle Windows Precision Touchpad (`Enabled` ↔ `Disabled`)
  - `Fn + F10 / F11` — Keyboard Backlight Brightness `-` / `+` (synced with config & OSD)
  - `Fn + F1..F9, F12, Arrows, Delete` — All native hardware media, volume, `Win + P` projection, screen brightness, `Print Screen`, `PgUp/PgDn/Home/End`, and `Insert` shortcuts preserved.

---

## Quick Start (Installation)

1. **Disable conflicting Razer Synapse background services** *(recommended so Synapse does not fight over USB HID)*:
   Open **PowerShell as Administrator** and run:
   ```powershell
   powershell -ExecutionPolicy Bypass -File .\disable-razer-services.ps1
   ```
2. **Launch `blade-ctl.exe`:**
   - Place `blade-ctl.exe` in any permanent folder (e.g. `C:\Tools\blade-ctl\blade-ctl.exe`) and run it.
   - Check **Startup** in the bottom bar to automatically launch `blade-ctl.exe --minimized` into the Windows system tray at sign-in (`0.00%` CPU, no OpenGL loaded until opened).
   - Closing the window (`✕`) unloads the OpenGL window into the system tray; double-click the green **B** tray icon (or right-click → **Open Blade Control**) to reopen it instantaneously.

### Configuration File
All settings and custom Chroma Studio profiles are saved atomically to:
```text
%APPDATA%\blade-ctl\blade-ctl\config\config.json
```

---

## Building from Source

### Prerequisites
- Windows 10 / 11 (x64)
- [Rust stable](https://rustup.rs/) (`x86_64-pc-windows-msvc` toolchain with Windows 10/11 SDK)

### Build & Test
```powershell
cargo test
cargo build --release
```
The optimized standalone binary will be output to `target\release\blade-ctl.exe`.

---

## Compatibility
- **Tested Hardware:** Razer Blade 15 (2023) — Model `RZ09-0485` (`VID 0x1532`, `PID 0x029E`).
- Other Razer Blade models use different USB Product IDs (`PID`) and LED matrix layouts; verify your device's `PID` before modifying `BLADE_15_2023_PID` in `src/protocol.rs`.

## License
This project is licensed under the **GNU General Public License v3.0** — see the [LICENSE](LICENSE) file for details.
