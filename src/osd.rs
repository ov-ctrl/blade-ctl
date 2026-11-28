use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteObject,
    DrawTextW, EndPaint, FillRect, GetDC, GetDeviceCaps, InvalidateRect, ReleaseDC, RoundRect,
    SelectObject, SetBkMode, SetWindowRgn, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_LEFT, DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_BOLD,
    FW_SEMIBOLD, LOGPIXELSX, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, PostMessageW,
    RegisterClassW, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, HWND_TOPMOST, LWA_ALPHA, MSG, SPI_GETWORKAREA,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, WM_APP, WM_DESTROY, WM_ERASEBKGND,
    WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const WM_OSD_UPDATE: u32 = WM_APP + 101;
const OSD_TIMER_ID: usize = 1;
const OSD_HOLD_MS: u128 = 1400;
const OSD_FADE_MS: u128 = 260;
const OSD_MAX_ALPHA: u8 = 238;

struct OsdState {
    title: String,
    value: String,
    shown_at: Instant,
    visible: bool,
}

static OSD_STATE: OnceLock<Mutex<OsdState>> = OnceLock::new();
static OSD_HWND: AtomicIsize = AtomicIsize::new(0);
static OSD_STARTED: OnceLock<()> = OnceLock::new();

fn state() -> &'static Mutex<OsdState> {
    OSD_STATE.get_or_init(|| {
        Mutex::new(OsdState {
            title: String::new(),
            value: String::new(),
            shown_at: Instant::now() - Duration::from_secs(10),
            visible: false,
        })
    })
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn dpi_scale() -> f32 {
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        if hdc.is_null() {
            return 1.0;
        }
        let dpi = GetDeviceCaps(hdc, LOGPIXELSX as i32);
        ReleaseDC(std::ptr::null_mut(), hdc);
        if dpi > 0 {
            (dpi as f32 / 96.0).clamp(1.0, 4.0)
        } else {
            1.0
        }
    }
}

/// Starts the background Win32 OSD overlay thread (non-activating, click-through, works while hidden in tray).
pub fn start() {
    OSD_STARTED.get_or_init(|| {
        let _ = state();
        std::thread::spawn(move || unsafe {
            let class_name = to_wide("BladeCtlOsdOverlayClass");
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(osd_wnd_proc),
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

            let ex_style = WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_TRANSPARENT
                | WS_EX_LAYERED;

            let hwnd = CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                0,
                0,
                280,
                64,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );

            if hwnd.is_null() {
                return;
            }

            OSD_HWND.store(hwnd as isize, Ordering::SeqCst);
            SetLayeredWindowAttributes(hwnd, 0, OSD_MAX_ALPHA, LWA_ALPHA);

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    });
}

/// Shows a sleek G-Helper-style OSD notification pill at the bottom-center of the screen.
/// Safe to call from any thread; never steals focus.
pub fn show(title: impl Into<String>, value: impl Into<String>) {
    start();
    if let Ok(mut st) = state().lock() {
        st.title = title.into();
        st.value = value.into();
        st.shown_at = Instant::now();
        st.visible = true;
    }
    let raw = OSD_HWND.load(Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            PostMessageW(raw as HWND, WM_OSD_UPDATE, 0, 0);
        }
    }
}

unsafe fn position_and_show(hwnd: HWND) {
    let scale = dpi_scale();
    let w = (280.0 * scale).round() as i32;
    let h = (64.0 * scale).round() as i32;
    let radius = (14.0 * scale).round() as i32;

    let mut work = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut _, 0);

    let x = work.left + ((work.right - work.left) - w) / 2;
    let y = work.bottom - h - (56.0 * scale).round() as i32;

    let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, radius, radius);
    if !rgn.is_null() {
        SetWindowRgn(hwnd, rgn, 1);
    }

    SetLayeredWindowAttributes(hwnd, 0, OSD_MAX_ALPHA, LWA_ALPHA);
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        x,
        y,
        w,
        h,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    InvalidateRect(hwnd, std::ptr::null(), 1);
    SetTimer(hwnd, OSD_TIMER_ID, 25, None);
}

unsafe extern "system" fn osd_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_OSD_UPDATE => {
            position_and_show(hwnd);
            0
        }
        WM_TIMER => {
            if wparam == OSD_TIMER_ID {
                let elapsed = state()
                    .lock()
                    .map(|s| s.shown_at.elapsed().as_millis())
                    .unwrap_or(OSD_HOLD_MS + OSD_FADE_MS + 1);

                if elapsed <= OSD_HOLD_MS {
                    SetLayeredWindowAttributes(hwnd, 0, OSD_MAX_ALPHA, LWA_ALPHA);
                } else if elapsed <= OSD_HOLD_MS + OSD_FADE_MS {
                    let frac = 1.0 - ((elapsed - OSD_HOLD_MS) as f32 / OSD_FADE_MS as f32);
                    let alpha = (OSD_MAX_ALPHA as f32 * frac).clamp(0.0, 255.0) as u8;
                    SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
                } else {
                    KillTimer(hwnd, OSD_TIMER_ID);
                    ShowWindow(hwnd, SW_HIDE);
                    if let Ok(mut s) = state().lock() {
                        s.visible = false;
                    }
                }
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_null() {
                let scale = dpi_scale();
                let w = (280.0 * scale).round() as i32;
                let h = (64.0 * scale).round() as i32;
                let radius = (14.0 * scale).round() as i32;

                let bg_brush = CreateSolidBrush(rgb(18, 22, 28));
                let border_pen = CreatePen(PS_SOLID as i32, (2.0 * scale).round().max(1.0) as i32, rgb(68, 214, 44));
                let old_brush = SelectObject(hdc, bg_brush);
                let old_pen = SelectObject(hdc, border_pen);

                RoundRect(hdc, 1, 1, w - 1, h - 1, radius, radius);

                // Left Razer-green vertical accent bar
                let accent_brush = CreateSolidBrush(rgb(68, 214, 44));
                let bar_rect = RECT {
                    left: (14.0 * scale).round() as i32,
                    top: (14.0 * scale).round() as i32,
                    right: (18.0 * scale).round() as i32,
                    bottom: h - (14.0 * scale).round() as i32,
                };
                FillRect(hdc, &bar_rect, accent_brush);
                DeleteObject(accent_brush);

                SetBkMode(hdc, TRANSPARENT as i32);

                let (title, value) = state()
                    .lock()
                    .map(|s| (s.title.clone(), s.value.clone()))
                    .unwrap_or_default();

                let font_name = to_wide("Segoe UI");
                let title_font = CreateFontW(
                    -(12.5 * scale).round() as i32,
                    0,
                    0,
                    0,
                    FW_SEMIBOLD as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_DEFAULT_PRECIS as u32,
                    CLIP_DEFAULT_PRECIS as u32,
                    CLEARTYPE_QUALITY as u32,
                    (DEFAULT_PITCH | FF_SWISS) as u32,
                    font_name.as_ptr(),
                );
                let value_font = CreateFontW(
                    -(18.0 * scale).round() as i32,
                    0,
                    0,
                    0,
                    FW_BOLD as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_DEFAULT_PRECIS as u32,
                    CLIP_DEFAULT_PRECIS as u32,
                    CLEARTYPE_QUALITY as u32,
                    (DEFAULT_PITCH | FF_SWISS) as u32,
                    font_name.as_ptr(),
                );

                let text_left = (28.0 * scale).round() as i32;
                let text_right = w - (14.0 * scale).round() as i32;

                // Category title
                let old_font = SelectObject(hdc, title_font);
                SetTextColor(hdc, rgb(155, 165, 178));
                let mut r_title = RECT {
                    left: text_left,
                    top: (10.0 * scale).round() as i32,
                    right: text_right,
                    bottom: (28.0 * scale).round() as i32,
                };
                let mut title_w = to_wide(&title);
                DrawTextW(
                    hdc,
                    title_w.as_mut_ptr(),
                    (title_w.len().saturating_sub(1)) as i32,
                    &mut r_title,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );

                // Main value
                SelectObject(hdc, value_font);
                SetTextColor(hdc, rgb(244, 248, 252));
                let mut r_val = RECT {
                    left: text_left,
                    top: (28.0 * scale).round() as i32,
                    right: text_right,
                    bottom: h - (10.0 * scale).round() as i32,
                };
                let mut val_w = to_wide(&value);
                DrawTextW(
                    hdc,
                    val_w.as_mut_ptr(),
                    (val_w.len().saturating_sub(1)) as i32,
                    &mut r_val,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );

                SelectObject(hdc, old_font);
                SelectObject(hdc, old_brush);
                SelectObject(hdc, old_pen);
                DeleteObject(title_font);
                DeleteObject(value_font);
                DeleteObject(bg_brush);
                DeleteObject(border_pen);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_DESTROY => {
            KillTimer(hwnd, OSD_TIMER_ID);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Reads Windows 11 Precision Touchpad status from HKCU without spawning any subprocess.
pub fn is_precision_touchpad_enabled() -> Option<bool> {
    const HKEY_CURRENT_USER: isize = -2147483647; // 0x80000001
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: isize,
            lp_sub_key: *const u16,
            lp_value: *const u16,
            dw_flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut core::ffi::c_void,
            pcb_data: *mut u32,
        ) -> i32;
    }

    let subkey = to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\PrecisionTouchPad\\Status");
    let value = to_wide("Enabled");
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;

    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut core::ffi::c_void,
            &mut size,
        )
    };
    if status == 0 {
        Some(data != 0)
    } else {
        None
    }
}
