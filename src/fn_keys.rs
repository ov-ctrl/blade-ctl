use crate::protocol::{BLADE_15_2023_PID, RAZER_VID};
use hidapi::{HidApi, HidDevice};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, keybd_event, KEYEVENTF_KEYUP, VK_CONTROL, VK_F1, VK_F10, VK_F11, VK_F2,
    VK_F24, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_LCONTROL, VK_LWIN,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MENU, VK_RWIN, VK_SHIFT,
    VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, HC_ACTION, KBDLLHOOKSTRUCT, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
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

fn hook_queue() -> &'static Mutex<Vec<FnAction>> {
    HOOK_ACTIONS.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn set_multimedia_primary_hook_state(enabled: bool) {
    MULTIMEDIA_PRIMARY_ENABLED.store(enabled, Ordering::Relaxed);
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
                // If Fn is held via Report ID 4, intercept ONLY bare Fn + P / R / T (no Win/Ctrl/Alt!).
            // Note: Hardware Fn + F4 on Blade 15 injects LWin + P (Display Projection), so checking
            // !modifiers_down prevents Fn + F4 from ever colliding with Fn + P!
            let modifiers_down = is_vk_down(VK_CONTROL as i32)
                || is_vk_down(VK_MENU as i32)
                || is_vk_down(VK_LWIN as i32)
                || is_vk_down(VK_RWIN as i32);

            if FN_HELD_GLOBAL.load(Ordering::Relaxed) && !modifiers_down {
                if vk == b'P' as u16 {
                    if let Ok(mut q) = hook_queue().lock() {
                        q.push(FnAction::CyclePerformanceMode);
                    }
                    return 1;
                } else if vk == b'R' as u16 {
                    if let Ok(mut q) = hook_queue().lock() {
                        q.push(FnAction::CycleRefreshRate);
                    }
                    return 1;
                } else if vk == b'T' as u16 {
                    if let Ok(mut q) = hook_queue().lock() {
                        q.push(FnAction::ToggleTouchpad);
                    }
                    return 1;
                }
            }

            // Multimedia-primary mode (F1-F11 without holding Fn) matching Blade 15 (2023) layout:
            // F1-F3 Volume, F4 Display (Win+P), F5-F7 Media, F8-F9 Screen Brightness, F10-F11 Keyboard Brightness.
            if MULTIMEDIA_PRIMARY_ENABLED.load(Ordering::Relaxed)
                && !FN_HELD_GLOBAL.load(Ordering::Relaxed)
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
                        VK_F8 => {
                            if let Ok(mut q) = hook_queue().lock() {
                                q.push(FnAction::StepScreenBrightness(-10));
                            }
                        }
                        VK_F9 => {
                            if let Ok(mut q) = hook_queue().lock() {
                                q.push(FnAction::StepScreenBrightness(10));
                            }
                        }
                        VK_F10 => {
                            if let Ok(mut q) = hook_queue().lock() {
                                q.push(FnAction::StepKeyboardBrightness(-16));
                            }
                        }
                        VK_F11 => {
                            if let Ok(mut q) = hook_queue().lock() {
                                q.push(FnAction::StepKeyboardBrightness(16));
                            }
                        }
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

/// Non-blocking listener on Razer Blade 15 HID event endpoints (Report ID 4 = razerKeyReportID, Report ID 5 = hardwareEventReportID)
/// plus low-level keyboard hook for F1-F12 Multimedia mode & Fn + P / R / T.
pub struct FnEventListener {
    listeners: Vec<HidDevice>,
    fn_held: bool,
    prev_p: bool,
    prev_r: bool,
    prev_t: bool,
}

impl FnEventListener {
    pub fn new(multimedia_primary: bool) -> Self {
        set_multimedia_primary_hook_state(multimedia_primary);
        unsafe {
            let _ = SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(low_level_kbd_proc),
                std::ptr::null_mut(),
                0,
            );
        }

        let mut listeners = Vec::new();
        if let Ok(api) = HidApi::new() {
            for info in api.device_list() {
                if info.vendor_id() == RAZER_VID && info.product_id() == BLADE_15_2023_PID {
                    let path_str = info.path().to_string_lossy().to_lowercase();
                    if path_str.contains("col04") || path_str.contains("col05") {
                        if let Ok(dev) = info.open_device(&api) {
                            let _ = dev.set_blocking_mode(false);
                            listeners.push(dev);
                        }
                    }
                }
            }
        }
        Self {
            listeners,
            fn_held: false,
            prev_p: false,
            prev_r: false,
            prev_t: false,
        }
    }

    pub fn poll(&mut self) -> Vec<FnAction> {
        let mut actions = Vec::new();
        if let Ok(mut q) = hook_queue().lock() {
            actions.append(&mut *q);
        }

        let mut buf = [0u8; 64];
        for dev in &self.listeners {
            while let Ok(n) = dev.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let report_id = buf[0];
                match report_id {
                    // Report ID 4: razerKeyReportID (Fn key / Hypershift state)
                    // Note: Fn+P / Fn+R / Fn+T / Fn+F4 are handled cleanly via WH_KEYBOARD_LL + VK polling
                    // so raw Razer key bytes (e.g. 0x50 from F4/special keys) never collide with ASCII 'P'/'R'/'T'.
                    0x04 => {
                        let slice = &buf[1..n];
                        let any_nonzero = slice.iter().any(|&b| b != 0);
                        self.fn_held = any_nonzero;
                        FN_HELD_GLOBAL.store(any_nonzero, Ordering::Relaxed);
                    }
                    // Report ID 5: hardwareEventReportID (rzHardwareEventsProtocol25Parser)
                    0x05 if n >= 3 => {
                        let event_id = buf[1];
                        let val = buf[2];
                        // BRIGHTNESS_CHANGE_EVENT (Fn + F8 / Fn + F9)
                        if event_id == 0x02 || event_id == 0x03 || event_id == 0x05 {
                            actions.push(FnAction::HardwareBrightnessChanged(val));
                        }
                    }
                    _ => {}
                }
            }
        }

        let any_mod = is_vk_down(VK_CONTROL as i32)
            || is_vk_down(VK_MENU as i32)
            || is_vk_down(VK_LWIN as i32)
            || is_vk_down(VK_RWIN as i32);

        if self.fn_held && !any_mod {
            let p_down = is_vk_down(b'P' as i32);
            let r_down = is_vk_down(b'R' as i32);
            let t_down = is_vk_down(b'T' as i32);

            if p_down && !self.prev_p && !actions.contains(&FnAction::CyclePerformanceMode) {
                actions.push(FnAction::CyclePerformanceMode);
            }
            if r_down && !self.prev_r && !actions.contains(&FnAction::CycleRefreshRate) {
                actions.push(FnAction::CycleRefreshRate);
            }
            if t_down && !self.prev_t && !actions.contains(&FnAction::ToggleTouchpad) {
                actions.push(FnAction::ToggleTouchpad);
            }

            self.prev_p = p_down;
            self.prev_r = r_down;
            self.prev_t = t_down;
        } else {
            self.prev_p = false;
            self.prev_r = false;
            self.prev_t = false;
        }

        actions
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
