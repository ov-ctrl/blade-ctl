use eframe::egui;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    SetBalanced,
    SetSilent,
    SetCustom,
    Quit,
}

pub struct AppTray {
    _tray: TrayIcon,
    pending_actions: Arc<Mutex<Vec<TrayAction>>>,
    bg_mode_actions: Arc<Mutex<Vec<TrayAction>>>,
}

impl AppTray {
    pub fn new(ctx: egui::Context, window_title: &'static str) -> Result<Self, String> {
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

        menu.append(&show).map_err(|e| e.to_string())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|e| e.to_string())?;
        menu.append(&balanced).map_err(|e| e.to_string())?;
        menu.append(&silent).map_err(|e| e.to_string())?;
        menu.append(&custom).map_err(|e| e.to_string())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|e| e.to_string())?;
        menu.append(&quit).map_err(|e| e.to_string())?;

        let icon = create_blade_icon()?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("Blade Control (Razer Blade 15)")
            .with_icon(icon)
            .build()
            .map_err(|e| format!("Failed to create tray icon: {e}"))?;

        let pending_actions: Arc<Mutex<Vec<TrayAction>>> = Arc::new(Mutex::new(Vec::new()));
        let bg_mode_actions: Arc<Mutex<Vec<TrayAction>>> = Arc::new(Mutex::new(Vec::new()));
        let bg_actions = Arc::clone(&pending_actions);
        let bg_modes = Arc::clone(&bg_mode_actions);

        // Background tray event pump: MUST run outside eframe::App::update(), because when
        // the window is hidden (Visible(false) / SW_HIDE), Windows stops sending WM_PAINT
        // and eframe pauses update(). Directly unhiding the HWND wakes the UI immediately.
        std::thread::spawn(move || {
            let mut last_left_click_up: Option<Instant> = None;
            loop {
                let mut trigger_show = false;
                let mut trigger_wake = false;

                while let Ok(event) = MenuEvent::receiver().try_recv() {
                    if event.id == id_show {
                        trigger_show = true;
                        if let Ok(mut q) = bg_actions.lock() {
                            q.push(TrayAction::ShowWindow);
                        }
                    } else if event.id == id_balanced {
                        trigger_wake = true;
                        if let Ok(mut q) = bg_modes.lock() {
                            q.push(TrayAction::SetBalanced);
                        }
                    } else if event.id == id_silent {
                        trigger_wake = true;
                        if let Ok(mut q) = bg_modes.lock() {
                            q.push(TrayAction::SetSilent);
                        }
                    } else if event.id == id_custom {
                        trigger_wake = true;
                        if let Ok(mut q) = bg_modes.lock() {
                            q.push(TrayAction::SetCustom);
                        }
                    } else if event.id == id_quit {
                        trigger_show = true;
                        if let Ok(mut q) = bg_actions.lock() {
                            q.push(TrayAction::Quit);
                        }
                    }
                }

                while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                    match event {
                        TrayIconEvent::DoubleClick {
                            button: MouseButton::Left,
                            ..
                        } => {
                            last_left_click_up = None;
                            trigger_show = true;
                            if let Ok(mut q) = bg_actions.lock() {
                                q.push(TrayAction::ShowWindow);
                            }
                        }
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } => {
                            let now = Instant::now();
                            if let Some(prev) = last_left_click_up {
                                if now.duration_since(prev) <= Duration::from_millis(500) {
                                    last_left_click_up = None;
                                    trigger_show = true;
                                    if let Ok(mut q) = bg_actions.lock() {
                                        q.push(TrayAction::ShowWindow);
                                    }
                                    continue;
                                }
                            }
                            last_left_click_up = Some(now);
                        }
                        _ => {}
                    }
                }

                if trigger_show {
                    show_window_native(window_title);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    ctx.request_repaint();
                } else if trigger_wake {
                    ctx.request_repaint();
                }

                std::thread::sleep(Duration::from_millis(25));
            }
        });

        Ok(Self {
            _tray: tray,
            pending_actions,
            bg_mode_actions,
        })
    }

    pub fn clone_bg_mode_queue(&self) -> Arc<Mutex<Vec<TrayAction>>> {
        Arc::clone(&self.bg_mode_actions)
    }

    pub fn poll_action(&self) -> Option<TrayAction> {
        let mut q = self.pending_actions.lock().ok()?;
        if q.is_empty() {
            None
        } else {
            Some(q.remove(0))
        }
    }
}

pub fn show_window_native(title: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
    };

    let mut wide: Vec<u16> = title.encode_utf16().collect();
    wide.push(0);

    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), wide.as_ptr());
        if !hwnd.is_null() {
            ShowWindow(hwnd, SW_SHOW);
            ShowWindow(hwnd, SW_RESTORE);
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
                // Dark background circle
                let mut r = 18u8;
                let mut g = 20u8;
                let mut b = 22u8;
                let a = 255u8;

                // Green glowing ring
                if (11.5..=14.0).contains(&dist) {
                    r = 68;
                    g = 214;
                    b = 44;
                }

                // Stylized green 'B' emblem in center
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
