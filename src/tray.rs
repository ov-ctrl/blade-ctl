use eframe::egui;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

const SHOW_EVENT_NAME: &str = "Local\\BladeControlShowWindowEvent";

static WINDOW_OPEN: AtomicBool = AtomicBool::new(false);
static WINDOW_VISIBLE: AtomicBool = AtomicBool::new(false);
static SHOW_EVENT_HANDLE: AtomicIsize = AtomicIsize::new(0);
static TRAY_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static ACTIVE_EGUI_CTX: OnceLock<Mutex<Option<egui::Context>>> = OnceLock::new();

fn ctx_slot() -> &'static Mutex<Option<egui::Context>> {
    ACTIVE_EGUI_CTX.get_or_init(|| Mutex::new(None))
}

pub fn set_active_egui_ctx(ctx: Option<egui::Context>) {
    if let Ok(mut slot) = ctx_slot().lock() {
        *slot = ctx;
    }
}

pub fn request_ui_repaint_if_visible() {
    if !is_window_open() || !is_window_visible() {
        return;
    }
    if let Ok(slot) = ctx_slot().lock() {
        if let Some(ref ctx) = *slot {
            ctx.request_repaint();
        }
    }
}

pub fn is_window_open() -> bool {
    WINDOW_OPEN.load(Ordering::Acquire)
}

pub fn set_window_open(open: bool) {
    WINDOW_OPEN.store(open, Ordering::Release);
}

pub fn is_window_visible() -> bool {
    WINDOW_VISIBLE.load(Ordering::Acquire)
}

pub fn set_window_visible(visible: bool) {
    WINDOW_VISIBLE.store(visible, Ordering::Release);
}

/// Creates the named Win32 auto-reset event used to park the main UI thread at 0.000% CPU while in the system tray.
pub fn create_show_window_event(initial_open: bool) -> isize {
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateEventW(
            lp_event_attributes: *const core::ffi::c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> isize;
    }

    let wide: Vec<u16> = SHOW_EVENT_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateEventW(
            std::ptr::null(),
            0, // auto-reset
            if initial_open { 1 } else { 0 },
            wide.as_ptr(),
        )
    };
    SHOW_EVENT_HANDLE.store(handle, Ordering::Release);
    handle
}

/// Signals the primary instance's main thread to create/open the UI window (works cross-process and in-process).
pub fn signal_show_window_event() {
    const EVENT_MODIFY_STATE: u32 = 0x0002;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetEvent(h_event: isize) -> i32;
        fn OpenEventW(dw_desired_access: u32, b_inherit_handle: i32, lp_name: *const u16) -> isize;
        fn CloseHandle(h_object: isize) -> i32;
    }

    let local = SHOW_EVENT_HANDLE.load(Ordering::Acquire);
    if local != 0 {
        unsafe {
            SetEvent(local);
        }
        return;
    }

    let wide: Vec<u16> = SHOW_EVENT_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, 0, wide.as_ptr());
        if h != 0 {
            SetEvent(h);
            CloseHandle(h);
        }
    }
}

/// Parks the main thread inside the Windows kernel (`MsgWaitForMultipleObjects(..., INFINITE, QS_ALLINPUT)`)
/// consuming 0.000% CPU while immediately dispatching winit's `Winit::DestroyMsg` (`DestroyWindow`) and any
/// system broadcasts so the window closes instantaneously and Windows never flags the thread unresponsive.
pub fn wait_for_show_window_event(handle: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, TranslateMessage, MSG,
        PM_REMOVE, QS_ALLINPUT,
    };
    const INFINITE: u32 = 0xFFFF_FFFF;
    const WAIT_OBJECT_0: u32 = 0;

    #[link(name = "kernel32")]
    extern "system" {
        fn WaitForSingleObject(h_handle: isize, dw_milliseconds: u32) -> u32;
    }

    if handle == 0 {
        std::thread::sleep(Duration::from_secs(1));
        return;
    }

    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        loop {
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let raw_handle = handle as *mut core::ffi::c_void;
            let res = MsgWaitForMultipleObjects(1, &raw_handle, 0, INFINITE, QS_ALLINPUT);
            if res == WAIT_OBJECT_0 {
                let _ = WaitForSingleObject(handle, 0);
                break;
            }
            if res == 0xFFFF_FFFF {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

/// Cleanly removes the tray icon from the Windows taskbar notification area before process exit.
pub fn shutdown_tray() {
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_QUIT;

    #[link(name = "user32")]
    extern "system" {
        fn PostThreadMessageW(id_thread: u32, msg: u32, w_param: usize, l_param: isize) -> i32;
    }

    let tid = TRAY_THREAD_ID.swap(0, Ordering::AcqRel);
    if tid != 0 {
        unsafe {
            PostThreadMessageW(tid, WM_QUIT, 0, 0);
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    SetBalanced,
    SetSilent,
    SetCustom,
    Quit,
}

fn open_or_focus_window(window_title: &'static str) {
    if is_window_open() {
        set_window_visible(true);
        show_window_native(window_title);
        if let Ok(slot) = ctx_slot().lock() {
            if let Some(ref ctx) = *slot {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint();
            }
        }
        crate::power_monitor::wake_engine();
    } else {
        signal_show_window_event();
    }
}

/// Spawns a dedicated Win32 tray thread blocked on `GetMessageW` (0.000% idle CPU, independent of `eframe`/`winit`).
pub fn spawn_tray_thread(window_title: &'static str) -> Arc<Mutex<Vec<TrayAction>>> {
    let bg_mode_actions: Arc<Mutex<Vec<TrayAction>>> = Arc::new(Mutex::new(Vec::new()));
    let queue_for_thread = Arc::clone(&bg_mode_actions);

    std::thread::spawn(move || {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, TranslateMessage, MSG,
        };
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentThreadId() -> u32;
        }

        let tid = unsafe { GetCurrentThreadId() };
        TRAY_THREAD_ID.store(tid, Ordering::Release);

        let menu = Menu::new();
        let show = MenuItem::new("Open Blade Control", true, None);
        let balanced = MenuItem::new("Mode: Balanced", true, None);
        let silent = MenuItem::new("Mode: Silent", true, None);
        let custom = MenuItem::new("Mode: Custom", true, None);
        let quit = MenuItem::new("Quit", true, None);

        let id_show = show.id().clone();
        let id_balanced = balanced.id().clone();
        let id_silent = silent.id().clone();
        let id_custom = custom.id().clone();
        let id_quit = quit.id().clone();

        let _ = menu.append(&show);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&balanced);
        let _ = menu.append(&silent);
        let _ = menu.append(&custom);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&quit);

        let Ok(icon) = create_blade_icon() else {
            return;
        };
        let Ok(_tray) = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("Blade Control (Razer Blade 15)")
            .with_icon(icon)
            .build()
        else {
            return;
        };

        {
            let menu_bg_actions = Arc::clone(&queue_for_thread);
            MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
                if event.id == id_show {
                    open_or_focus_window(window_title);
                } else if event.id == id_balanced {
                    if let Ok(mut q) = menu_bg_actions.lock() {
                        q.push(TrayAction::SetBalanced);
                    }
                    crate::power_monitor::wake_engine();
                } else if event.id == id_silent {
                    if let Ok(mut q) = menu_bg_actions.lock() {
                        q.push(TrayAction::SetSilent);
                    }
                    crate::power_monitor::wake_engine();
                } else if event.id == id_custom {
                    if let Ok(mut q) = menu_bg_actions.lock() {
                        q.push(TrayAction::SetCustom);
                    }
                    crate::power_monitor::wake_engine();
                } else if event.id == id_quit {
                    if let Ok(mut q) = menu_bg_actions.lock() {
                        q.push(TrayAction::Quit);
                    }
                    crate::power_monitor::wake_engine();
                }
            }));
        }

        {
            let last_left_up: Mutex<Option<Instant>> = Mutex::new(None);
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                let mut should_open = false;
                match event {
                    TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } => {
                        if let Ok(mut prev) = last_left_up.lock() {
                            *prev = None;
                        }
                        should_open = true;
                    }
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } => {
                        let now = Instant::now();
                        if let Ok(mut prev_opt) = last_left_up.lock() {
                            if let Some(prev) = *prev_opt {
                                if now.duration_since(prev) <= Duration::from_millis(500) {
                                    *prev_opt = None;
                                    should_open = true;
                                } else {
                                    *prev_opt = Some(now);
                                }
                            } else {
                                *prev_opt = Some(now);
                            }
                        }
                    }
                    _ => {}
                }

                if should_open {
                    open_or_focus_window(window_title);
                }
            }));
        }

        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // `_tray` drops here on WM_QUIT, cleanly removing the icon from Windows system tray.
    });

    bg_mode_actions
}

/// Shows and focuses an open main window natively via Win32.
pub fn show_window_native(title: &str) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetWindowRect, IsIconic, SetForegroundWindow, SetWindowPos, ShowWindow,
        SystemParametersInfoW, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
        SW_RESTORE, SW_SHOW,
    };

    let mut wide: Vec<u16> = title.encode_utf16().collect();
    wide.push(0);

    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), wide.as_ptr());
        if !hwnd.is_null() {
            let mut win_rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let mut work = RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            };
            let got_win = GetWindowRect(hwnd, &mut win_rect) != 0;
            let got_work = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                &mut work as *mut RECT as *mut _,
                0,
            ) != 0;

            if got_win && got_work {
                let w = (win_rect.right - win_rect.left).max(380);
                let h = (win_rect.bottom - win_rect.top).max(360);
                let offscreen = win_rect.right <= work.left + 40
                    || win_rect.left >= work.right - 40
                    || win_rect.bottom <= work.top + 40
                    || win_rect.top >= work.bottom - 40;

                if offscreen {
                    let hdc = GetDC(std::ptr::null_mut());
                    let scale = if !hdc.is_null() {
                        let dpi = GetDeviceCaps(hdc, LOGPIXELSX as i32);
                        ReleaseDC(std::ptr::null_mut(), hdc);
                        if dpi > 0 {
                            (dpi as f32 / 96.0).clamp(1.0, 4.0)
                        } else {
                            1.0
                        }
                    } else {
                        1.0
                    };
                    let margin = (10.0 * scale).round() as i32;
                    let x = (work.right - w - margin).max(work.left);
                    let y = (work.bottom - h - margin).max(work.top);
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        x,
                        y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }

            ShowWindow(hwnd, SW_SHOW);
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }
}

/// Generates the classic 32x32 RGBA dark-background emerald-green 'B' icon in memory.
pub fn generate_icon_rgba() -> (Vec<u8>, u32, u32) {
    const SIZE: u32 = 32;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = ((y * SIZE + x) * 4) as usize;
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let dist = (dx * dx + dy * dy).sqrt();

            if dist <= 14.5 {
                let mut r = 18u8;
                let mut g = 20u8;
                let mut b = 22u8;
                let a = 255u8;

                if (11.5..=14.0).contains(&dist) {
                    r = 68;
                    g = 214;
                    b = 44;
                }

                let bx = x as i32;
                let by = y as i32;
                let in_stem = (10..=12).contains(&bx) && (9..=22).contains(&by);
                let in_top_bar = (12..=19).contains(&bx) && (9..=11).contains(&by);
                let in_mid_bar = (12..=19).contains(&bx) && (15..=16).contains(&by);
                let in_bot_bar = (12..=20).contains(&bx) && (20..=22).contains(&by);
                let in_top_arc = (19..=21).contains(&bx) && (10..=15).contains(&by);
                let in_bot_arc = (20..=22).contains(&bx) && (16..=21).contains(&by);
                if in_stem
                    || in_top_bar
                    || in_mid_bar
                    || in_bot_bar
                    || in_top_arc
                    || in_bot_arc
                {
                    r = 68;
                    g = 214;
                    b = 44;
                }

                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = a;
            }
        }
    }

    (rgba, SIZE, SIZE)
}

fn create_blade_icon() -> Result<Icon, String> {
    let (rgba, w, h) = generate_icon_rgba();
    Icon::from_rgba(rgba, w, h).map_err(|e| format!("Icon build failed: {e}"))
}
