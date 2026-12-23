use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Power::{
    RegisterPowerSettingNotification, POWERBROADCAST_SETTING,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
    TranslateMessage, DEVICE_NOTIFY_WINDOW_HANDLE, MSG, PBT_POWERSETTINGCHANGE,
    WM_POWERBROADCAST, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

/// Official Windows GUID_CONSOLE_DISPLAY_STATE ({6FE69556-704A-47A0-8F24-C28D936FDA47})
const GUID_CONSOLE_DISPLAY_STATE: GUID = GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);

const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMPOWERSTATUSCHANGE: usize = 0x000A;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;

const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;
const NOTIFY_FOR_THIS_SESSION: u32 = 0;

#[link(name = "wtsapi32")]
extern "system" {
    fn WTSRegisterSessionNotification(hwnd: HWND, dw_flags: u32) -> i32;
}

static DISPLAY_IS_ON: AtomicBool = AtomicBool::new(true);
static SESSION_UNLOCKED: AtomicBool = AtomicBool::new(true);
static RESUME_EPOCH: AtomicU64 = AtomicU64::new(0);
static POWER_STATUS_EPOCH: AtomicU64 = AtomicU64::new(0);
static MONITOR_STARTED: OnceLock<()> = OnceLock::new();
static ENGINE_WAKE: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();

fn wake_pair() -> &'static (Mutex<u64>, Condvar) {
    ENGINE_WAKE.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

/// Immediately wakes the background hardware/lighting engine thread (<0.1ms latency).
pub fn wake_engine() {
    let (mtx, cvar) = wake_pair();
    if let Ok(mut gen) = mtx.lock() {
        *gen = gen.wrapping_add(1);
        cvar.notify_all();
    }
}

/// Returns current wakeup generation counter before running a tick.
pub fn engine_wake_gen() -> u64 {
    let (mtx, _) = wake_pair();
    mtx.lock().map(|g| *g).unwrap_or(0)
}

/// Sleeps up to `timeout` UNLESS `wake_engine()` was called since `seen_gen`.
pub fn wait_engine_since(seen_gen: u64, timeout: Duration) {
    if timeout.is_zero() {
        return;
    }
    let (mtx, cvar) = wake_pair();
    let Ok(guard) = mtx.lock() else {
        std::thread::sleep(timeout);
        return;
    };
    if *guard != seen_gen {
        return;
    }
    let _ = cvar.wait_timeout(guard, timeout);
}

/// Returns `true` when the laptop/system display is ON (or dimmed), and `false` when powered OFF.
pub fn is_display_on() -> bool {
    DISPLAY_IS_ON.load(Ordering::Relaxed)
}

/// Returns `true` when the interactive Windows desktop session is unlocked (not on `Win + L` lock screen).
pub fn is_session_unlocked() -> bool {
    SESSION_UNLOCKED.load(Ordering::Relaxed)
}

/// Monotonically increments whenever Windows resumes from Sleep, Modern Standby, Hibernate, or Fast Startup.
pub fn resume_epoch() -> u64 {
    RESUME_EPOCH.load(Ordering::Relaxed)
}

/// Monotonically increments whenever Windows reports an AC/DC power status broadcast (`PBT_APMPOWERSTATUSCHANGE`).
pub fn power_status_epoch() -> u64 {
    POWER_STATUS_EPOCH.load(Ordering::Relaxed)
}

/// Starts a zero-CPU event-driven hidden top-level Win32 window receiving:
/// - `GUID_CONSOLE_DISPLAY_STATE` (Monitor On/Off)
/// - `PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND` (Sleep, Hibernate & Windows 11 Fast Startup wake)
/// - `PBT_APMPOWERSTATUSCHANGE` (Instant AC/Battery plug/unplug notification)
/// - `WM_WTSSESSION_CHANGE` (`Win + L` lock / unlock)
pub fn start_display_power_monitor() {
    MONITOR_STARTED.get_or_init(|| {
        std::thread::spawn(|| unsafe {
            let class_name: Vec<u16> = "BladeCtlPowerMonitor\0".encode_utf16().collect();
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(power_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: std::ptr::null_mut(),
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);

            // Top-level hidden 0x0 popup (NOT HWND_MESSAGE, because HWND_MESSAGE does not receive
            // broadcast PBT_APMRESUMEAUTOMATIC / PBT_APMPOWERSTATUSCHANGE messages!).
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );

            if hwnd.is_null() {
                return;
            }

            let _handle = RegisterPowerSettingNotification(
                hwnd as _,
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            );
            let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    });
}

fn guids_equal(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

unsafe extern "system" fn power_wnd_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if msg == WM_POWERBROADCAST {
        match w_param {
            x if x == PBT_POWERSETTINGCHANGE as usize && l_param != 0 => {
                let pbs = &*(l_param as *const POWERBROADCAST_SETTING);
                if guids_equal(&pbs.PowerSetting, &GUID_CONSOLE_DISPLAY_STATE)
                    && pbs.DataLength >= 4
                {
                    let data_ptr = pbs.Data.as_ptr() as *const u32;
                    let state = std::ptr::read_unaligned(data_ptr);
                    // 0 = Display Off, 1 = Display On, 2 = Display Dimmed
                    let is_on = state != 0;
                    let prev = DISPLAY_IS_ON.swap(is_on, Ordering::Relaxed);
                    if prev != is_on {
                        wake_engine();
                    }
                }
            }
            PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                RESUME_EPOCH.fetch_add(1, Ordering::Relaxed);
                wake_engine();
            }
            PBT_APMPOWERSTATUSCHANGE => {
                POWER_STATUS_EPOCH.fetch_add(1, Ordering::Relaxed);
                wake_engine();
            }
            _ => {}
        }
    } else if msg == WM_WTSSESSION_CHANGE {
        if w_param == WTS_SESSION_LOCK {
            SESSION_UNLOCKED.store(false, Ordering::Relaxed);
        } else if w_param == WTS_SESSION_UNLOCK {
            SESSION_UNLOCKED.store(true, Ordering::Relaxed);
            RESUME_EPOCH.fetch_add(1, Ordering::Relaxed);
            wake_engine();
        }
    }
    DefWindowProcW(hwnd, msg, w_param, l_param)
}
