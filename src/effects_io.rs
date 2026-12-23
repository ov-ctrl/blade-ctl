use crate::protocol::{MATRIX_COLS, MATRIX_ROWS};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::core::GUID;
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetDeviceCaps, ReleaseDC,
    SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    COLORONCOLOR, DIB_RGB_COLORS, HORZRES, SRCCOPY, VERTRES,
};

static START_EPOCH: OnceLock<Instant> = OnceLock::new();
static KEY_EFFECTS_ACTIVE: AtomicBool = AtomicBool::new(false);
static AUDIO_METER_ACTIVE: AtomicBool = AtomicBool::new(false);
static AUDIO_WAKE: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();

fn epoch() -> Instant {
    *START_EPOCH.get_or_init(Instant::now)
}

pub fn now_secs() -> f32 {
    epoch().elapsed().as_secs_f32()
}

fn now_ms_u64() -> u64 {
    epoch().elapsed().as_millis() as u64 + 1
}

/// Enables/disables instant engine wakeups on keystrokes (only needed when `Reactive` or `Ripple` is active).
pub fn set_key_effects_active(active: bool) {
    KEY_EFFECTS_ACTIVE.store(active, Ordering::Relaxed);
}

/// Enables/disables the background WASAPI audio meter worker so it sleeps at 0.00% CPU when not using `AudioMeter`.
pub fn set_audio_meter_active(active: bool) {
    let prev = AUDIO_METER_ACTIVE.swap(active, Ordering::Relaxed);
    if prev != active {
        let (mtx, cvar) = AUDIO_WAKE.get_or_init(|| (Mutex::new(false), Condvar::new()));
        if let Ok(mut g) = mtx.lock() {
            *g = active;
            if active {
                cvar.notify_all();
            }
        }
        if !active {
            AUDIO_PEAK_BITS.store(0.0_f32.to_bits(), Ordering::Relaxed);
            AUDIO_HOLD_BITS.store(0.0_f32.to_bits(), Ordering::Relaxed);
        }
    }
}

/// Per-key held state and last activity timestamp (in ms since `epoch()`, 0 = never pressed)
static KEY_HELD: [[AtomicBool; MATRIX_COLS]; MATRIX_ROWS] =
    [const { [const { AtomicBool::new(false) }; MATRIX_COLS] }; MATRIX_ROWS];
static KEY_LAST_MS: [[AtomicU64; MATRIX_COLS]; MATRIX_ROWS] =
    [const { [const { AtomicU64::new(0) }; MATRIX_COLS] }; MATRIX_ROWS];
static LAST_ANY_KEY_MS: AtomicU64 = AtomicU64::new(0);
static HELD_KEY_COUNT: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
pub struct RippleEvent {
    pub x_units: f32,
    pub y_units: f32,
    pub start_secs: f32,
    pub hue_seed: f32,
}

static RIPPLES: OnceLock<Mutex<Vec<RippleEvent>>> = OnceLock::new();
static RIPPLE_COUNTER: AtomicU32 = AtomicU32::new(0);

fn ripples_buf() -> &'static Mutex<Vec<RippleEvent>> {
    RIPPLES.get_or_init(|| Mutex::new(Vec::with_capacity(32)))
}

/// Fast O(1) check returning `true` while any key is currently held or within `window_ms` of release
/// (used so `Reactive` and `Ripple` stop streaming 25 FPS USB frames once all keys/waves have faded to black!).
pub fn has_recent_key_activity(window_ms: u64) -> bool {
    if HELD_KEY_COUNT.load(Ordering::Relaxed) > 0 {
        return true;
    }
    let last = LAST_ANY_KEY_MS.load(Ordering::Relaxed);
    if last == 0 {
        return false;
    }
    now_ms_u64().saturating_sub(last) <= window_ms
}

/// Records a physical keyboard press/release from `WH_KEYBOARD_LL` for `Reactive` and `Ripple` effects.
pub fn record_key_event(vk: u16, scan_code: u16, flags: u32, is_down: bool) {
    if !KEY_EFFECTS_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let extended = (flags & 0x01) != 0; // LLKHF_EXTENDED
    let Some((row, col)) = map_vk_to_blade_matrix(vk, scan_code, extended) else {
        return;
    };

    let ms = now_ms_u64();
    LAST_ANY_KEY_MS.store(ms, Ordering::Relaxed);

    if is_down {
        let was_held = KEY_HELD[row][col].swap(true, Ordering::Relaxed);
        KEY_LAST_MS[row][col].store(ms, Ordering::Relaxed);

        // Spawn a new Ripple wave only on initial key-down (ignore key-repeat while held)
        if !was_held {
            HELD_KEY_COUNT.fetch_add(1, Ordering::Relaxed);
            let (x_units, y_units) = crate::chroma::physical_key_units(row, col);
            let t = now_secs();
            let seq = RIPPLE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let hue_seed = ((seq as f32) * 67.3) % 360.0;
            if let Ok(mut list) = ripples_buf().lock() {
                list.retain(|ev| (t - ev.start_secs) < 2.2);
                if list.len() >= 28 {
                    list.remove(0);
                }
                list.push(RippleEvent {
                    x_units,
                    y_units,
                    start_secs: t,
                    hue_seed,
                });
            }
            crate::power_monitor::wake_engine();
        }
    } else {
        let was_held = KEY_HELD[row][col].swap(false, Ordering::Relaxed);
        if was_held {
            loop {
                let cur = HELD_KEY_COUNT.load(Ordering::Relaxed);
                if cur == 0
                    || HELD_KEY_COUNT
                        .compare_exchange_weak(cur, cur - 1, Ordering::Relaxed, Ordering::Relaxed)
                        .is_ok()
                {
                    break;
                }
            }
        }
        KEY_LAST_MS[row][col].store(ms, Ordering::Relaxed);
    }
}

/// Returns `[0.0 ..= 1.0]` reactive intensity for key `(row, col)` given fade duration in seconds.
pub fn key_reactive_intensity(row: usize, col: usize, fade_secs: f32) -> f32 {
    if KEY_HELD[row][col].load(Ordering::Relaxed) {
        return 1.0;
    }
    let last = KEY_LAST_MS[row][col].load(Ordering::Relaxed);
    if last == 0 {
        return 0.0;
    }
    let cur = now_ms_u64();
    let age_secs = (cur.saturating_sub(last) as f32) / 1000.0;
    if age_secs >= fade_secs {
        0.0
    } else {
        let x = 1.0 - (age_secs / fade_secs);
        x * x
    }
}

pub fn active_ripples_snapshot() -> Vec<RippleEvent> {
    let t = now_secs();
    if let Ok(mut list) = ripples_buf().lock() {
        list.retain(|ev| (t - ev.start_secs) < 2.2);
        list.clone()
    } else {
        Vec::new()
    }
}

/// Maps Windows Virtual-Key + ScanCode + Extended flag to Razer Blade 15 (RZ09-0485) `(dev_row, dev_col)`.
fn map_vk_to_blade_matrix(vk: u16, scan_code: u16, extended: bool) -> Option<(usize, usize)> {
    match vk {
        // Row 0: Esc, F1..F12, Del
        0x1B => Some((0, 1)),         // Esc
        0x70 => Some((0, 2)),         // F1
        0x71 => Some((0, 3)),         // F2
        0x72 => Some((0, 4)),         // F3
        0x73 => Some((0, 5)),         // F4
        0x74 => Some((0, 6)),         // F5
        0x75 => Some((0, 7)),         // F6
        0x76 => Some((0, 8)),         // F7
        0x77 => Some((0, 9)),         // F8
        0x78 => Some((0, 10)),        // F9
        0x79 => Some((0, 11)),        // F10
        0x7A => Some((0, 12)),        // F11
        0x7B => Some((0, 13)),        // F12
        0x2E | 0x2D => Some((0, 14)), // Delete / Insert

        // Row 1: `, 1..0, -, =, Backspace
        0xC0 => Some((1, 1)),  // ` ~
        0x31 => Some((1, 2)),  // 1
        0x32 => Some((1, 3)),  // 2
        0x33 => Some((1, 4)),  // 3
        0x34 => Some((1, 5)),  // 4
        0x35 => Some((1, 6)),  // 5
        0x36 => Some((1, 7)),  // 6
        0x37 => Some((1, 8)),  // 7
        0x38 => Some((1, 9)),  // 8
        0x39 => Some((1, 10)), // 9
        0x30 => Some((1, 11)), // 0
        0xBD => Some((1, 12)), // -
        0xBB => Some((1, 13)), // =
        0x08 => Some((1, 15)), // Backspace

        // Row 2: Tab, Q..P, [, ], \
        0x09 => Some((2, 1)),  // Tab
        0x51 => Some((2, 2)),  // Q
        0x57 => Some((2, 3)),  // W
        0x45 => Some((2, 4)),  // E
        0x52 => Some((2, 5)),  // R
        0x54 => Some((2, 6)),  // T
        0x59 => Some((2, 7)),  // Y
        0x55 => Some((2, 8)),  // U
        0x49 => Some((2, 9)),  // I
        0x4F => Some((2, 10)), // O
        0x50 => Some((2, 11)), // P
        0xDB => Some((2, 12)), // [
        0xDD => Some((2, 13)), // ]
        0xDC => Some((2, 15)), // \

        // Row 3: Caps, A..L, ;, ', Enter
        0x14 => Some((3, 1)),  // CapsLock
        0x41 => Some((3, 2)),  // A
        0x53 => Some((3, 3)),  // S
        0x44 => Some((3, 4)),  // D
        0x46 => Some((3, 5)),  // F
        0x47 => Some((3, 6)),  // G
        0x48 => Some((3, 7)),  // H
        0x4A => Some((3, 8)),  // J
        0x4B => Some((3, 9)),  // K
        0x4C => Some((3, 10)), // L
        0xBA => Some((3, 11)), // ;
        0xDE => Some((3, 12)), // '
        0x0D => Some((3, 15)), // Enter

        // Row 4: LShift, Z..M, comma, period, /, RShift
        0xA0 => Some((4, 1)),  // LShift
        0xA1 => Some((4, 15)), // RShift
        0x10 => {
            if scan_code == 0x36 {
                Some((4, 15))
            } else {
                Some((4, 1))
            }
        }
        0x5A => Some((4, 3)),  // Z
        0x58 => Some((4, 4)),  // X
        0x43 => Some((4, 5)),  // C
        0x56 => Some((4, 6)),  // V
        0x42 => Some((4, 7)),  // B
        0x4E => Some((4, 8)),  // N
        0x4D => Some((4, 9)),  // M
        0xBC => Some((4, 10)), // ,
        0xBE => Some((4, 11)), // .
        0xBF => Some((4, 12)), // /

        // Row 5: LCtrl, Win, LAlt, Space, RAlt, RCtrl, Arrows
        0xA2 => Some((5, 1)),  // LCtrl
        0xA3 => Some((5, 11)), // RCtrl
        0x11 => {
            if extended {
                Some((5, 11))
            } else {
                Some((5, 1))
            }
        }
        0x5B | 0x5C => Some((5, 3)), // LWin / RWin
        0xA4 => Some((5, 5)),        // LAlt
        0xA5 => Some((5, 9)),        // RAlt
        0x12 => {
            if extended {
                Some((5, 9))
            } else {
                Some((5, 5))
            }
        }
        0x20 => Some((5, 6)),         // Space
        0x25 | 0x24 => Some((5, 12)), // Left / Home
        0x26 | 0x21 => Some((5, 13)), // Up / PgUp
        0x27 | 0x23 => Some((5, 14)), // Right / End
        0x28 | 0x22 => Some((5, 15)), // Down / PgDn
        _ => None,
    }
}

// ============================================================================
// AMBIENT AWARENESS — Cached GDI Screen Color Sampler (COLORONCOLOR + persistent DIB)
// ============================================================================

struct PersistentDib {
    mem_dc: isize,
    hbm: isize,
    old_obj: isize,
    bits_ptr: usize,
}

impl PersistentDib {
    unsafe fn new(screen_dc: *mut core::ffi::c_void, w: i32, h: i32) -> Option<Self> {
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [std::mem::zeroed()],
        };
        let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbm = CreateDIBSection(
            mem_dc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            std::ptr::null_mut(),
            0,
        );
        if hbm.is_null() || bits_ptr.is_null() {
            DeleteDC(mem_dc);
            return None;
        }
        let old_obj = SelectObject(mem_dc, hbm);
        // Fast hardware/GDI decimation instead of expensive CPU-heavy HALFTONE filter
        SetStretchBltMode(mem_dc, COLORONCOLOR as i32);
        Some(Self {
            mem_dc: mem_dc as isize,
            hbm: hbm as isize,
            old_obj: old_obj as isize,
            bits_ptr: bits_ptr as usize,
        })
    }
}

impl Drop for PersistentDib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(
                self.mem_dc as *mut core::ffi::c_void,
                self.old_obj as *mut core::ffi::c_void,
            );
            DeleteObject(self.hbm as *mut core::ffi::c_void);
            DeleteDC(self.mem_dc as *mut core::ffi::c_void);
        }
    }
}

struct AmbientCache {
    smoothed: [[[f32; 3]; MATRIX_COLS]; MATRIX_ROWS],
    last_capture: Instant,
    initialized: bool,
    dib: Option<PersistentDib>,
}

static AMBIENT_CACHE: OnceLock<Mutex<AmbientCache>> = OnceLock::new();

pub fn sample_ambient_matrix() -> [[[u8; 3]; MATRIX_COLS]; MATRIX_ROWS] {
    let cache_mtx = AMBIENT_CACHE.get_or_init(|| {
        Mutex::new(AmbientCache {
            smoothed: [[[0.0; 3]; MATRIX_COLS]; MATRIX_ROWS],
            last_capture: Instant::now() - Duration::from_secs(5),
            initialized: false,
            dib: None,
        })
    });

    let Ok(mut cache) = cache_mtx.lock() else {
        return [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];
    };

    if cache.last_capture.elapsed() >= Duration::from_millis(80) {
        cache.last_capture = Instant::now();
        if let Some(raw_grid) = capture_screen_16x6(&mut cache.dib) {
            let alpha = if cache.initialized { 0.35 } else { 1.0 };
            cache.initialized = true;
            for r in 0..MATRIX_ROWS {
                for c in 0..MATRIX_COLS {
                    let [nr, ng, nb] = boost_vividness(raw_grid[r][c]);
                    cache.smoothed[r][c][0] += (nr as f32 - cache.smoothed[r][c][0]) * alpha;
                    cache.smoothed[r][c][1] += (ng as f32 - cache.smoothed[r][c][1]) * alpha;
                    cache.smoothed[r][c][2] += (nb as f32 - cache.smoothed[r][c][2]) * alpha;
                }
            }
        }
    }

    let mut out = [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];
    for r in 0..MATRIX_ROWS {
        for c in 0..MATRIX_COLS {
            out[r][c] = [
                cache.smoothed[r][c][0].round().clamp(0.0, 255.0) as u8,
                cache.smoothed[r][c][1].round().clamp(0.0, 255.0) as u8,
                cache.smoothed[r][c][2].round().clamp(0.0, 255.0) as u8,
            ];
        }
    }
    out
}

fn capture_screen_16x6(
    dib_slot: &mut Option<PersistentDib>,
) -> Option<[[[u8; 3]; MATRIX_COLS]; MATRIX_ROWS]> {
    const W: i32 = 32;
    const H: i32 = 12;

    unsafe {
        let screen_dc = GetDC(std::ptr::null_mut());
        if screen_dc.is_null() {
            return None;
        }
        let sw = GetDeviceCaps(screen_dc, HORZRES as i32);
        let sh = GetDeviceCaps(screen_dc, VERTRES as i32);
        if sw <= 0 || sh <= 0 {
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return None;
        }

        if dib_slot.is_none() {
            *dib_slot = PersistentDib::new(screen_dc, W, H);
        }
        let Some(ref dib) = dib_slot else {
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            return None;
        };

        let ok = StretchBlt(
            dib.mem_dc as *mut core::ffi::c_void,
            0,
            0,
            W,
            H,
            screen_dc,
            0,
            0,
            sw,
            sh,
            SRCCOPY,
        );
        ReleaseDC(std::ptr::null_mut(), screen_dc);

        if ok == 0 {
            *dib_slot = None;
            return None;
        }

        let mut grid = [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];
        let pixels = std::slice::from_raw_parts(dib.bits_ptr as *const u8, (W * H * 4) as usize);
        for r in 0..MATRIX_ROWS {
            for c in 0..MATRIX_COLS {
                let (nx, ny) = crate::chroma::physical_key_norm(r, c);
                let px = ((nx * ((W - 1) as f32)).round() as usize).min((W - 1) as usize);
                let py = ((ny * ((H - 1) as f32)).round() as usize).min((H - 1) as usize);
                let mut sr = 0u32;
                let mut sg = 0u32;
                let mut sb = 0u32;
                let mut cnt = 0u32;
                for dy in 0..=1 {
                    for dx in 0..=1 {
                        let xx = (px + dx).min((W - 1) as usize);
                        let yy = (py + dy).min((H - 1) as usize);
                        let idx = (yy * (W as usize) + xx) * 4;
                        sb += pixels[idx] as u32;
                        sg += pixels[idx + 1] as u32;
                        sr += pixels[idx + 2] as u32;
                        cnt += 1;
                    }
                }
                grid[r][c] = [(sr / cnt) as u8, (sg / cnt) as u8, (sb / cnt) as u8];
            }
        }
        Some(grid)
    }
}

/// Boosts saturation slightly so washed-out desktop colors look vivid on physical RGB keycaps.
fn boost_vividness([r, g, b]: [u8; 3]) -> [u8; 3] {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    if max <= 0.02 {
        return [0, 0, 0];
    }
    let avg = (rf + gf + bf) / 3.0;
    let sat_boost = 1.45_f32;
    let nr = (avg + (rf - avg) * sat_boost).clamp(0.0, 1.0);
    let ng = (avg + (gf - avg) * sat_boost).clamp(0.0, 1.0);
    let nb = (avg + (bf - avg) * sat_boost).clamp(0.0, 1.0);
    let scale = (max.powf(0.82)) / max.max(0.001);
    [
        (nr * scale * 255.0).round().clamp(0.0, 255.0) as u8,
        (ng * scale * 255.0).round().clamp(0.0, 255.0) as u8,
        (nb * scale * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

// ============================================================================
// AUDIO METER — Live Windows WASAPI Default Output Peak Reader (Parks at 0% CPU when inactive!)
// ============================================================================

static AUDIO_PEAK_BITS: AtomicU32 = AtomicU32::new(0);
static AUDIO_HOLD_BITS: AtomicU32 = AtomicU32::new(0);
static AUDIO_THREAD_STARTED: OnceLock<()> = OnceLock::new();

/// Returns `(smoothed_level, peak_hold)` in `[0.0 ..= 1.0]` from Windows default audio output.
pub fn get_live_audio_levels() -> (f32, f32) {
    set_audio_meter_active(true);
    AUDIO_THREAD_STARTED.get_or_init(|| {
        std::thread::spawn(|| {
            audio_meter_worker();
        });
    });
    let lvl = f32::from_bits(AUDIO_PEAK_BITS.load(Ordering::Relaxed));
    let hold = f32::from_bits(AUDIO_HOLD_BITS.load(Ordering::Relaxed));
    (lvl, hold)
}

fn audio_meter_worker() {
    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *const core::ffi::c_void, dw_co_init: u32) -> i32;
        fn CoCreateInstance(
            rclsid: *const GUID,
            p_unk_outer: *const core::ffi::c_void,
            dw_cls_context: u32,
            riid: *const GUID,
            ppv: *mut *mut core::ffi::c_void,
        ) -> i32;
    }

    #[repr(C)]
    struct IMMDeviceEnumeratorVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut IMMDeviceEnumerator) -> u32,
        enum_audio_endpoints: usize,
        get_default_audio_endpoint: unsafe extern "system" fn(
            *mut IMMDeviceEnumerator,
            i32,
            i32,
            *mut *mut IMMDevice,
        ) -> i32,
    }
    #[repr(C)]
    struct IMMDeviceEnumerator {
        lp_vtbl: *const IMMDeviceEnumeratorVtbl,
    }

    #[repr(C)]
    struct IMMDeviceVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut IMMDevice) -> u32,
        activate: unsafe extern "system" fn(
            *mut IMMDevice,
            *const GUID,
            u32,
            *const core::ffi::c_void,
            *mut *mut core::ffi::c_void,
        ) -> i32,
    }
    #[repr(C)]
    struct IMMDevice {
        lp_vtbl: *const IMMDeviceVtbl,
    }

    #[repr(C)]
    struct IAudioMeterInformationVtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut IAudioMeterInformation) -> u32,
        get_peak_value: unsafe extern "system" fn(*mut IAudioMeterInformation, *mut f32) -> i32,
    }
    #[repr(C)]
    struct IAudioMeterInformation {
        lp_vtbl: *const IAudioMeterInformationVtbl,
    }

    const COINIT_MULTITHREADED: u32 = 0x0;
    const CLSCTX_ALL: u32 = 23;
    const CLSID_MMDEVICE_ENUMERATOR: GUID =
        GUID::from_u128(0xbcde0395_e52f_467c_8e3d_c4579291692e);
    const IID_IMMDEVICE_ENUMERATOR: GUID =
        GUID::from_u128(0xa95664d2_9614_4f35_a746_de8db63617e6);
    const IID_IAUDIO_METER_INFO: GUID =
        GUID::from_u128(0xc02216f6_8c67_4b5b_9d00_d008e73e0064);

    unsafe {
        let _ = CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED);

        let mut enumerator: *mut IMMDeviceEnumerator = std::ptr::null_mut();
        let hr = CoCreateInstance(
            &CLSID_MMDEVICE_ENUMERATOR,
            std::ptr::null(),
            CLSCTX_ALL,
            &IID_IMMDEVICE_ENUMERATOR,
            &mut enumerator as *mut *mut IMMDeviceEnumerator as *mut *mut core::ffi::c_void,
        );
        if hr < 0 || enumerator.is_null() {
            return;
        }

        let mut smoothed = 0.0_f32;
        let mut peak_hold = 0.0_f32;
        let mut meter: *mut IAudioMeterInformation = std::ptr::null_mut();
        let mut reacquire_ticks = 0u32;

        loop {
            // Park thread at 0.00% CPU whenever AudioMeter effect is not active!
            if !AUDIO_METER_ACTIVE.load(Ordering::Relaxed) {
                if !meter.is_null() {
                    ((*(*meter).lp_vtbl).release)(meter);
                    meter = std::ptr::null_mut();
                }
                smoothed = 0.0;
                peak_hold = 0.0;
                let (mtx, cvar) = AUDIO_WAKE.get_or_init(|| (Mutex::new(false), Condvar::new()));
                if let Ok(mut active) = mtx.lock() {
                    while !*active && !AUDIO_METER_ACTIVE.load(Ordering::Relaxed) {
                        active = match cvar.wait(active) {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                    }
                }
                reacquire_ticks = 100;
            }

            // Re-acquire default endpoint every ~3 seconds in case user switches speakers/headset
            if meter.is_null() || reacquire_ticks >= 100 {
                reacquire_ticks = 0;
                if !meter.is_null() {
                    ((*(*meter).lp_vtbl).release)(meter);
                    meter = std::ptr::null_mut();
                }
                let mut dev: *mut IMMDevice = std::ptr::null_mut();
                if ((*(*enumerator).lp_vtbl).get_default_audio_endpoint)(
                    enumerator,
                    0,
                    1,
                    &mut dev,
                ) >= 0
                    && !dev.is_null()
                {
                    let mut raw_meter: *mut core::ffi::c_void = std::ptr::null_mut();
                    if ((*(*dev).lp_vtbl).activate)(
                        dev,
                        &IID_IAUDIO_METER_INFO,
                        CLSCTX_ALL,
                        std::ptr::null(),
                        &mut raw_meter,
                    ) >= 0
                    {
                        meter = raw_meter as *mut IAudioMeterInformation;
                    }
                    ((*(*dev).lp_vtbl).release)(dev);
                }
            }
            reacquire_ticks += 1;

            let mut raw_peak = 0.0_f32;
            if !meter.is_null() {
                if ((*(*meter).lp_vtbl).get_peak_value)(meter, &mut raw_peak) < 0 {
                    ((*(*meter).lp_vtbl).release)(meter);
                    meter = std::ptr::null_mut();
                }
            }

            let boosted = raw_peak.clamp(0.0, 1.0).powf(0.62);
            if boosted > smoothed {
                smoothed += (boosted - smoothed) * 0.65;
            } else {
                smoothed += (boosted - smoothed) * 0.22;
            }

            if smoothed >= peak_hold {
                peak_hold = smoothed;
            } else {
                peak_hold = (peak_hold - 0.018).max(smoothed);
            }

            let was_silent = f32::from_bits(AUDIO_PEAK_BITS.load(Ordering::Relaxed)) <= 0.005
                && f32::from_bits(AUDIO_HOLD_BITS.load(Ordering::Relaxed)) <= 0.01;
            AUDIO_PEAK_BITS.store(smoothed.to_bits(), Ordering::Relaxed);
            AUDIO_HOLD_BITS.store(peak_hold.to_bits(), Ordering::Relaxed);
            if was_silent && smoothed > 0.01 {
                crate::power_monitor::wake_engine();
            }

            std::thread::sleep(Duration::from_millis(32));
        }
    }
}
