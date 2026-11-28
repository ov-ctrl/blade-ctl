use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Power::{
    RegisterPowerSettingNotification, POWERBROADCAST_SETTING,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
    TranslateMessage, DEVICE_NOTIFY_WINDOW_HANDLE, HWND_MESSAGE, MSG, PBT_POWERSETTINGCHANGE,
    WM_POWERBROADCAST, WNDCLASSW,
};

/// Official Windows GUID_CONSOLE_DISPLAY_STATE ({6FE69556-704A-47A0-8F24-C28D936FDA47})
const GUID_CONSOLE_DISPLAY_STATE: GUID = GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);

static DISPLAY_IS_ON: AtomicBool = AtomicBool::new(true);
static MONITOR_STARTED: OnceLock<()> = OnceLock::new();

/// Returns `true` when the laptop/system display is ON (or dimmed), and `false` when the monitor is powered OFF.
pub fn is_display_on() -> bool {
    DISPLAY_IS_ON.load(Ordering::Relaxed)
}

/// Starts a lightweight background Win32 message-only window (`HWND_MESSAGE`) that subscribes to
/// `GUID_CONSOLE_DISPLAY_STATE` via `RegisterPowerSettingNotification`.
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

            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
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

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, hwnd, 0, 0) > 0 {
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
    if msg == WM_POWERBROADCAST && w_param == PBT_POWERSETTINGCHANGE as usize && l_param != 0 {
        let pbs = &*(l_param as *const POWERBROADCAST_SETTING);
        if guids_equal(&pbs.PowerSetting, &GUID_CONSOLE_DISPLAY_STATE) && pbs.DataLength >= 4 {
            let data_ptr = pbs.Data.as_ptr() as *const u32;
            let state = std::ptr::read_unaligned(data_ptr);
            // 0 = Display Off, 1 = Display On, 2 = Display Dimmed
            DISPLAY_IS_ON.store(state != 0, Ordering::Relaxed);
        }
    }
    DefWindowProcW(hwnd, msg, w_param, l_param)
}
