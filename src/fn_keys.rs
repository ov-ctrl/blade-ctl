use crate::protocol::{BLADE_15_2023_PID, RAZER_VID};
use hidapi::{HidApi, HidDevice};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, keybd_event, KEYEVENTF_KEYUP, VK_CONTROL, VK_F1, VK_F10, VK_F11, VK_F2,
    VK_F24, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_LCONTROL, VK_LWIN,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MENU, VK_RWIN, VK_SHIFT,
    VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage, HC_ACTION,
    KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FnAction {
    CyclePerformanceMode,
    CycleRefreshRate,
    ToggleTouchpad,
    HardwareBrightnessChanged(u8),
    StepKeyboardBrightness(i16),
    StepScreenBrightness(i16),
}

pub struct NativeFnCombination {
    pub keys: &'static str,
    pub action_ua: &'static str,
    pub handler_note: &'static str,
}

/// Complete list of all 20 official native Fn combinations for Razer Blade 15 (RZ09-0485 / PID 670)
/// extracted 1:1 from Razer Synapse 4's DEFAULTMAPPINGS (`f_000023`).
pub const NATIVE_FN_COMBINATIONS: &[NativeFnCombination] = &[
    NativeFnCombination {
        keys: "Fn + F1",
        action_ua: "Mute (Вимкнути / увімкнути звук)",
        handler_note: "Апаратно (Firmware) / F1 у режимі Multimedia",
    },
    NativeFnCombination {
        keys: "Fn + F2",
        action_ua: "Volume Down (Зменшити гучність)",
        handler_note: "Апаратно (Firmware) / F2 у режимі Multimedia",
    },
    NativeFnCombination {
        keys: "Fn + F3",
        action_ua: "Volume Up (Збільшити гучність)",
        handler_note: "Апаратно (Firmware) / F3 у режимі Multimedia",
    },
    NativeFnCombination {
        keys: "Fn + F4",
        action_ua: "Cycle Screen Mode (Режим проєціювання екрана Win + P)",
        handler_note: "Апаратно (Firmware) / F4 у режимі Multimedia",
    },
    NativeFnCombination {
        keys: "Fn + F5",
        action_ua: "Previous Track (Попередній трек)",
        handler_note: "Апаратно (Firmware) / F5 у режимі Multimedia",
    },
    NativeFnCombination {
        keys: "Fn + F6",
        action_ua: "Play / Pause (Відтворення / Пауза)",
        handler_note: "Апаратно (Firmware) / F6 у режимі Multimedia",
    },
    NativeFnCombination {
        keys: "Fn + F7",
        action_ua: "Next Track (Наступний трек)",
        handler_note: "Апаратно (Firmware) / F7 у режимі Multimedia",
    },
    NativeFnCombination {
        keys: "Fn + F8",
        action_ua: "Dec Panel Brightness (Яскравість екрана -)",
        handler_note: "Апаратно (Firmware) / F8 у режимі Multimedia",
    },
    NativeFnCombination {
        keys: "Fn + F9",
        action_ua: "Inc Panel Brightness (Яскравість екрана +)",
        handler_note: "Апаратно (Firmware) / F9 у режимі Multimedia",
    },
    NativeFnCombination {
        keys: "Fn + F10",
        action_ua: "Keyboard Brightness Down (Яскравість підсвітки клавіатури -)",
        handler_note: "Апаратно (Firmware) + синхронізація з GUI",
    },
    NativeFnCombination {
        keys: "Fn + F11",
        action_ua: "Keyboard Brightness Up (Яскравість підсвітки клавіатури +)",
        handler_note: "Апаратно (Firmware) + синхронізація з GUI",
    },
    NativeFnCombination {
        keys: "Fn + F12",
        action_ua: "Print Screen (Знімок екрана)",
        handler_note: "Апаратно (Firmware)",
    },
    NativeFnCombination {
        keys: "Fn + P",
        action_ua: "Cycle Performance (Перемикання режиму: Balanced → Silent → Custom)",
        handler_note: "Обробляється Blade Control",
    },
    NativeFnCombination {
        keys: "Fn + R",
        action_ua: "Switch Refresh Rate (Перемикання частоти екрана: 60 Hz ↔ 240 Hz)",
        handler_note: "Обробляється Blade Control",
    },
    NativeFnCombination {
        keys: "Fn + T",
        action_ua: "Toggle Touchpad (Увімкнути / вимкнути трекпад)",
        handler_note: "Апаратно (Firmware) + OSD сповіщення",
    },
    NativeFnCombination {
        keys: "Fn + ↑ (Up)",
        action_ua: "Page Up",
        handler_note: "Апаратно (Firmware)",
    },
    NativeFnCombination {
        keys: "Fn + ↓ (Down)",
        action_ua: "Page Down",
        handler_note: "Апаратно (Firmware)",
    },
    NativeFnCombination {
        keys: "Fn + ← (Left)",
        action_ua: "Home",
        handler_note: "Апаратно (Firmware)",
    },
    NativeFnCombination {
        keys: "Fn + → (Right)",
        action_ua: "End",
        handler_note: "Апаратно (Firmware)",
    },
    NativeFnCombination {
        keys: "Fn + Delete",
        action_ua: "Insert",
        handler_note: "Апаратно (Firmware)",
    },
];

static MULTIMEDIA_PRIMARY_ENABLED: AtomicBool = AtomicBool::new(false);
static FN_HELD_GLOBAL: AtomicBool = AtomicBool::new(false);
static HOOK_ACTIONS: OnceLock<Mutex<Vec<FnAction>>> = OnceLock::new();
static FN_STATE_SIGNAL: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
static START_TIME: OnceLock<Instant> = OnceLock::new();
static LAST_P_MS: AtomicU64 = AtomicU64::new(0);
static LAST_R_MS: AtomicU64 = AtomicU64::new(0);
static LAST_T_MS: AtomicU64 = AtomicU64::new(0);
static LISTENERS_STARTED: OnceLock<()> = OnceLock::new();

fn mono_ms() -> u64 {
    START_TIME.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1000
}

fn hook_queue() -> &'static Mutex<Vec<FnAction>> {
    HOOK_ACTIONS.get_or_init(|| Mutex::new(Vec::new()))
}

fn fn_signal() -> &'static (Mutex<bool>, Condvar) {
    FN_STATE_SIGNAL.get_or_init(|| (Mutex::new(false), Condvar::new()))
}

fn push_action(action: FnAction) {
    if let Ok(mut q) = hook_queue().lock() {
        q.push(action);
    }
    crate::power_monitor::wake_engine();
}

fn try_fire_fn_combo(slot: &AtomicU64, action: FnAction) -> bool {
    let now = mono_ms();
    let prev = slot.load(Ordering::Relaxed);
    if now.saturating_sub(prev) >= 200 {
        slot.store(now, Ordering::Relaxed);
        push_action(action);
        true
    } else {
        false
    }
}

pub fn set_multimedia_primary_hook_state(enabled: bool) {
    MULTIMEDIA_PRIMARY_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn is_fn_held() -> bool {
    FN_HELD_GLOBAL.load(Ordering::SeqCst)
}

fn set_fn_held(held: bool) {
    let prev = FN_HELD_GLOBAL.swap(held, Ordering::SeqCst);
    let (mtx, cvar) = fn_signal();
    if let Ok(mut g) = mtx.lock() {
        *g = held;
        if held {
            cvar.notify_all();
        }
    }
    if prev != held {
        crate::power_monitor::wake_engine();
    }
}

unsafe extern "system" fn low_level_kbd_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code == HC_ACTION as i32 {
        let kb = &*(l_param as *const KBDLLHOOKSTRUCT);
        let vk = kb.vkCode as u16;
        let is_down = w_param == WM_KEYDOWN as usize || w_param == WM_SYSKEYDOWN as usize;
        let is_up = w_param == WM_KEYUP as usize || w_param == WM_SYSKEYUP as usize;

        // Ignore injected events (LLKHF_INJECTED = 0x10)
        if (kb.flags & 0x10) == 0 {
            if is_down || is_up {
                crate::effects_io::record_key_event(vk, kb.scanCode as u16, kb.flags, is_down);
            }

            if is_down {
                // Intercept ONLY bare Fn + P / R / T (no Win/Ctrl/Alt!).
                // Hardware Fn + F4 on Blade 15 injects LWin + P (Display Projection), so checking
                // !modifiers_down prevents Fn + F4 from ever colliding with Fn + P!
                let modifiers_down = is_vk_down(VK_CONTROL as i32)
                    || is_vk_down(VK_MENU as i32)
                    || is_vk_down(VK_LWIN as i32)
                    || is_vk_down(VK_RWIN as i32);

                if FN_HELD_GLOBAL.load(Ordering::SeqCst) && !modifiers_down {
                    if vk == b'P' as u16 {
                        let _ = try_fire_fn_combo(&LAST_P_MS, FnAction::CyclePerformanceMode);
                        return 1;
                    } else if vk == b'R' as u16 {
                        let _ = try_fire_fn_combo(&LAST_R_MS, FnAction::CycleRefreshRate);
                        return 1;
                    } else if vk == b'T' as u16 {
                        let _ = try_fire_fn_combo(&LAST_T_MS, FnAction::ToggleTouchpad);
                        return 1;
                    }
                }

                // Multimedia-primary mode (F1-F11 without holding Fn) matching Blade 15 (2023) layout:
                // F1-F3 Volume, F4 Display (Win+P), F5-F7 Media, F8-F9 Screen Brightness, F10-F11 Keyboard Brightness.
                if MULTIMEDIA_PRIMARY_ENABLED.load(Ordering::Relaxed)
                    && !FN_HELD_GLOBAL.load(Ordering::SeqCst)
                    && (VK_F1..=VK_F11).contains(&vk)
                {
                    let modifiers_down = is_vk_down(VK_CONTROL as i32)
                        || is_vk_down(VK_MENU as i32)
                        || is_vk_down(VK_SHIFT as i32)
                        || is_vk_down(VK_LWIN as i32)
                        || is_vk_down(VK_RWIN as i32);
                    if !modifiers_down {
                        match vk {
                            VK_F1 => tap_vk(VK_VOLUME_MUTE as u8),
                            VK_F2 => tap_vk(VK_VOLUME_DOWN as u8),
                            VK_F3 => tap_vk(VK_VOLUME_UP as u8),
                            VK_F4 => trigger_win_p(),
                            VK_F5 => tap_vk(VK_MEDIA_PREV_TRACK as u8),
                            VK_F6 => tap_vk(VK_MEDIA_PLAY_PAUSE as u8),
                            VK_F7 => tap_vk(VK_MEDIA_NEXT_TRACK as u8),
                            VK_F8 => push_action(FnAction::StepScreenBrightness(-10)),
                            VK_F9 => push_action(FnAction::StepScreenBrightness(10)),
                            VK_F10 => push_action(FnAction::StepKeyboardBrightness(-17)),
                            VK_F11 => push_action(FnAction::StepKeyboardBrightness(17)),
                            _ => {}
                        }
                        return 1;
                    }
                }
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), n_code, w_param, l_param)
}

/// Event-driven Razer Fn & Hotkey Listener:
/// 1) Dedicated Win32 `WH_KEYBOARD_LL` message-loop thread (never blocked by UI/OpenGL/HID locks -> Windows never drops the hook).
/// 2) Blocking HID reader threads on `col04`/`col05` (0.00% CPU when idle, <0.1ms instant `FN_HELD_GLOBAL` update, automatic USB reconnect after Sleep/Hibernate).
/// 3) Condvar-parked VK backup watcher that runs ONLY during the brief moment `Fn` is physically held down (0.00% CPU otherwise).
pub struct FnEventListener;

impl FnEventListener {
    pub fn new(multimedia_primary: bool) -> Self {
        set_multimedia_primary_hook_state(multimedia_primary);
        let _ = mono_ms();

        LISTENERS_STARTED.get_or_init(|| {
            // 1) Dedicated lightweight Win32 message-pump thread for WH_KEYBOARD_LL
            std::thread::spawn(|| unsafe {
                let _hook = SetWindowsHookExW(
                    WH_KEYBOARD_LL,
                    Some(low_level_kbd_proc),
                    std::ptr::null_mut(),
                    0,
                );
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            });

            // 2) Condvar-parked VK backup watcher (sleeps indefinitely at 0.00% CPU unless Fn is physically held!)
            std::thread::spawn(|| {
                let mut prev_p = false;
                let mut prev_r = false;
                let mut prev_t = false;
                loop {
                    if !FN_HELD_GLOBAL.load(Ordering::SeqCst) {
                        prev_p = false;
                        prev_r = false;
                        prev_t = false;
                        let (mtx, cvar) = fn_signal();
                        if let Ok(mut held) = mtx.lock() {
                            while !*held {
                                held = match cvar.wait(held) {
                                    Ok(g) => g,
                                    Err(e) => e.into_inner(),
                                };
                            }
                        }
                    }

                    let any_mod = is_vk_down(VK_CONTROL as i32)
                        || is_vk_down(VK_MENU as i32)
                        || is_vk_down(VK_LWIN as i32)
                        || is_vk_down(VK_RWIN as i32);

                    if FN_HELD_GLOBAL.load(Ordering::SeqCst) && !any_mod {
                        let p_down = is_vk_down(b'P' as i32);
                        let r_down = is_vk_down(b'R' as i32);
                        let t_down = is_vk_down(b'T' as i32);

                        if p_down && !prev_p {
                            let _ = try_fire_fn_combo(&LAST_P_MS, FnAction::CyclePerformanceMode);
                        }
                        if r_down && !prev_r {
                            let _ = try_fire_fn_combo(&LAST_R_MS, FnAction::CycleRefreshRate);
                        }
                        if t_down && !prev_t {
                            let _ = try_fire_fn_combo(&LAST_T_MS, FnAction::ToggleTouchpad);
                        }

                        prev_p = p_down;
                        prev_r = r_down;
                        prev_t = t_down;
                    } else {
                        prev_p = false;
                        prev_r = false;
                        prev_t = false;
                    }

                    std::thread::sleep(Duration::from_millis(10));
                }
            });

            // 3) Auto-reconnecting blocking HID supervisor for col04 (Report ID 4: Fn state) & col05 (Report ID 5: Brightness events)
            std::thread::spawn(|| {
                let mut last_resume = crate::power_monitor::resume_epoch();
                loop {
                    let devices = open_fn_hid_endpoints();
                    if devices.is_empty() {
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    }

                    // Spawn blocking kernel-wait reader threads for each endpoint and wait until any disconnects
                    // or system resumes from Sleep/Hibernate (where stale HID handles must be reopened).
                    let dead_flag = std::sync::Arc::new(AtomicBool::new(false));
                    let dead_pair =
                        std::sync::Arc::new((Mutex::new(false), Condvar::new()));
                    let mut handles = Vec::with_capacity(devices.len());

                    for dev in devices {
                        let flag = std::sync::Arc::clone(&dead_flag);
                        let pair = std::sync::Arc::clone(&dead_pair);
                        handles.push(std::thread::spawn(move || {
                            read_hid_endpoint_loop(dev, &flag);
                            flag.store(true, Ordering::SeqCst);
                            let (m, cv) = &*pair;
                            if let Ok(mut d) = m.lock() {
                                *d = true;
                                cv.notify_all();
                            }
                        }));
                    }

                    // Park supervisor until an endpoint errors OR Windows wakes from Sleep/Hibernate/Fast-Startup
                    loop {
                        if dead_flag.load(Ordering::SeqCst) {
                            break;
                        }
                        let cur_resume = crate::power_monitor::resume_epoch();
                        if cur_resume != last_resume {
                            last_resume = cur_resume;
                            dead_flag.store(true, Ordering::SeqCst);
                            break;
                        }
                        let (m, cv) = &*dead_pair;
                        if let Ok(guard) = m.lock() {
                            if *guard {
                                break;
                            }
                            let _ = cv.wait_timeout(guard, Duration::from_secs(3));
                        } else {
                            std::thread::sleep(Duration::from_secs(3));
                        }
                    }

                    set_fn_held(false);
                    for h in handles {
                        let _ = h.join();
                    }
                    // Brief settle delay after USB resume before reopening fresh handles
                    std::thread::sleep(Duration::from_millis(400));
                }
            });
        });

        Self
    }

    pub fn poll(&mut self) -> Vec<FnAction> {
        let mut actions = Vec::new();
        if let Ok(mut q) = hook_queue().lock() {
            actions.append(&mut *q);
        }
        actions
    }
}

fn open_fn_hid_endpoints() -> Vec<HidDevice> {
    let mut listeners = Vec::new();
    if let Ok(api) = HidApi::new() {
        for info in api.device_list() {
            if info.vendor_id() == RAZER_VID && info.product_id() == BLADE_15_2023_PID {
                let path_str = info.path().to_string_lossy().to_lowercase();
                if path_str.contains("col04") || path_str.contains("col05") {
                    if let Ok(dev) = info.open_device(&api) {
                        listeners.push(dev);
                    }
                }
            }
        }
    }
    listeners
}

fn read_hid_endpoint_loop(dev: HidDevice, stop: &AtomicBool) {
    let mut buf = [0u8; 64];
    let mut consecutive_errs = 0u32;
    while !stop.load(Ordering::Relaxed) {
        // Blocking kernel wait with 5000ms timeout: 0.00% CPU when idle, <0.1ms wakeup on keypress,
        // and clean exit if system resumes from Sleep/Hibernate!
        match dev.read_timeout(&mut buf, 5000) {
            Ok(0) => {
                consecutive_errs = 0;
            }
            Ok(n) => {
                consecutive_errs = 0;
                let report_id = buf[0];
                match report_id {
                    // Report ID 4: razerKeyReportID (Fn key / Hypershift state)
                    0x04 => {
                        let any_nonzero = buf[1..n].iter().any(|&b| b != 0);
                        set_fn_held(any_nonzero);
                    }
                    // Report ID 5: hardwareEventReportID (Fn + F10 / Fn + F11 keyboard brightness change)
                    0x05 if n >= 3 => {
                        let event_id = buf[1];
                        let val = buf[2];
                        if event_id == 0x02 || event_id == 0x03 || event_id == 0x05 {
                            push_action(FnAction::HardwareBrightnessChanged(val));
                        }
                    }
                    _ => {}
                }
            }
            Err(_) => {
                consecutive_errs += 1;
                if consecutive_errs >= 2 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

fn is_vk_down(vk: i32) -> bool {
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}

fn tap_vk(vk: u8) {
    unsafe {
        keybd_event(vk, 0, 0, 0);
        keybd_event(vk, 0, KEYEVENTF_KEYUP, 0);
    }
}

/// Sends Win + P (Windows Projection flyout)
pub fn trigger_win_p() {
    unsafe {
        keybd_event(VK_LWIN as u8, 0, 0, 0);
        keybd_event(b'P', 0, 0, 0);
        keybd_event(b'P', 0, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_LWIN as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

/// Sends Ctrl + Win + F24 (official Windows 11 Precision Touchpad toggle hotkey for Fn + T)
pub fn trigger_touchpad_toggle() {
    unsafe {
        keybd_event(VK_LCONTROL as u8, 0, 0, 0);
        keybd_event(VK_LWIN as u8, 0, 0, 0);
        keybd_event(VK_F24 as u8, 0, 0, 0);
        keybd_event(VK_F24 as u8, 0, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_LWIN as u8, 0, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_LCONTROL as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}
