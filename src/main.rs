#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod chroma;
mod config;
mod display;
mod effects_io;
mod fn_keys;
mod osd;
mod power_monitor;
mod protocol;
mod tray;

use chroma::{
    draw_keyboard_canvas, is_animated_lighting_effect, render_quick_effect_matrix, ChromaLayer,
    ChromaProfile, KeyGroup, LayerEffectType, StudioTool, BLADE_15_KEYS,
};
use config::AppConfig;
use display::DisplayInfo;
use eframe::egui;
use fn_keys::{
    set_multimedia_primary_hook_state, FnAction, FnEventListener, NATIVE_FN_COMBINATIONS,
};
use protocol::{
    is_on_battery_power, BladeDevice, BoostLevel, LightingEffect, LogoMode, PerformanceMode,
    MATRIX_COLS, MATRIX_ROWS,
};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tray::{AppTray, TrayAction};

const WINDOW_TITLE: &str = "Blade Control — Razer Blade 15";

#[derive(Clone)]
struct LightingSnapshot {
    effect: LightingEffect,
    profile: ChromaProfile,
    rgb_color1: [u8; 3],
    rgb_color2: [u8; 3],
    effect_speed: u8,
    brightness: u8,
    logo_mode: LogoMode,
    off_on_display_off: bool,
}

struct BladeApp {
    device: Arc<Mutex<Option<BladeDevice>>>,
    lighting_snapshot: Arc<Mutex<LightingSnapshot>>,
    shared_config: Arc<Mutex<(AppConfig, bool)>>,
    live_rpms: Arc<Mutex<(Option<u16>, Option<u16>)>>,
    firmware: Option<(u8, u8)>,
    device_mode: Option<u8>,
    on_battery: bool,
    config: AppConfig,
    display_info: Option<DisplayInfo>,
    fan1_live_rpm: Option<u16>,
    fan2_live_rpm: Option<u16>,
    // G-Helper expandable drawers
    show_fans_power_drawer: bool,
    show_chroma_studio_drawer: bool,
    show_fn_hotkeys_drawer: bool,
    // Chroma Studio state
    studio_tool: StudioTool,
    brush_color: [u8; 3],
    key_selection: [[bool; MATRIX_COLS]; MATRIX_ROWS],
    selected_layer_idx: usize,
    // App state
    status_msg: String,
    status_is_err: bool,
    tray: Option<AppTray>,
    quitting: bool,
    last_telemetry_poll: Instant,
    razer_conflict_detected: bool,
    needs_bottom_right_snap: bool,
    hide_on_first_frame: bool,
    osd_ready: bool,
}

impl BladeApp {
    fn new(cc: &eframe::CreationContext<'_>, start_minimized: bool) -> Self {
        apply_ghelper_theme(&cc.egui_ctx);

        let first_run_ever = !AppConfig::exists_on_disk();
        let config = AppConfig::load();
        let display_info = display::get_display_info().ok();
        let tray = AppTray::new(cc.egui_ctx.clone(), WINDOW_TITLE).ok();
        let fn_listener = FnEventListener::new(config.fn_multimedia_primary);
        let now = Instant::now();
        let on_battery = is_on_battery_power();

        let mut key_selection = [[false; MATRIX_COLS]; MATRIX_ROWS];
        for k in BLADE_15_KEYS {
            key_selection[k.dev_row][k.dev_col] = true;
        }

        let p_idx = config
            .active_chroma_profile
            .min(config.chroma_profiles.len().saturating_sub(1));
        let init_brightness = if config.two_mode_brightness && on_battery {
            config.brightness_battery
        } else {
            config.brightness
        };
        let init_logo = if config.two_mode_brightness && on_battery {
            config.logo_mode_battery
        } else {
            config.logo_mode
        };
        let initial_snapshot = LightingSnapshot {
            effect: config.lighting_effect,
            profile: config.chroma_profiles[p_idx].clone(),
            rgb_color1: config.rgb_color1,
            rgb_color2: config.rgb_color2,
            effect_speed: config.effect_speed,
            brightness: init_brightness,
            logo_mode: init_logo,
            off_on_display_off: config.off_on_display_off,
        };

        power_monitor::start_display_power_monitor();

        let device = Arc::new(Mutex::new(None));
        let lighting_snapshot = Arc::new(Mutex::new(initial_snapshot));
        let shared_config = Arc::new(Mutex::new((config.clone(), false)));
        let live_rpms = Arc::new(Mutex::new((None, None)));
        let tray_bg_modes = tray.as_ref().map(|t| t.clone_bg_mode_queue());

        let mut app = Self {
            device: Arc::clone(&device),
            lighting_snapshot: Arc::clone(&lighting_snapshot),
            shared_config: Arc::clone(&shared_config),
            live_rpms: Arc::clone(&live_rpms),
            firmware: None,
            device_mode: None,
            on_battery,
            config: config.clone(),
            display_info,
            fan1_live_rpm: None,
            fan2_live_rpm: None,
            show_fans_power_drawer: false,
            show_chroma_studio_drawer: false,
            show_fn_hotkeys_drawer: false,
            studio_tool: StudioTool::Select,
            brush_color: [68, 214, 44],
            key_selection,
            selected_layer_idx: 0,
            status_msg: "Ready".to_string(),
            status_is_err: false,
            tray,
            quitting: false,
            last_telemetry_poll: now,
            razer_conflict_detected: check_razer_processes_running(),
            needs_bottom_right_snap: !start_minimized,
            hide_on_first_frame: start_minimized,
            osd_ready: false,
        };

        // Connect to hardware ONLY seeding config on the very first run ever (when config.json didn't exist).
        // On every normal boot / app restart, keep the user's saved config.json intact and push it to EC!
        app.connect_device(first_run_ever);

        if let Some(saved_hz) = app.config.refresh_rate_hz {
            let needs_hz_apply = app
                .display_info
                .as_ref()
                .map(|info| info.current_hz != saved_hz && info.available_hz.contains(&saved_hz))
                .unwrap_or(false);
            if needs_hz_apply && display::set_refresh_rate(saved_hz).is_ok() {
                app.display_info = display::get_display_info().ok();
            }
        }

        app.apply_power_and_fans();
        app.apply_lighting();
        app.apply_fn_primary_mode();
        app.save_config();

        let _ = set_windows_startup(app.config.apply_on_startup);
        if let Ok(mut sc) = shared_config.lock() {
            sc.0 = app.config.clone();
            sc.1 = false;
        }
        if let Ok(mut rpms) = live_rpms.lock() {
            *rpms = (app.fan1_live_rpm, app.fan2_live_rpm);
        }
        osd::start();
        app.osd_ready = true;

        // Spawn 24/7 background engine thread (lighting keep-alive + Fn hotkeys + tray mode switches + Touchpad/AC OSD).
        // Runs continuously even when the GUI window is hidden in the system tray!
        let bg_device = Arc::clone(&device);
        let bg_snap = Arc::clone(&lighting_snapshot);
        let bg_cfg = Arc::clone(&shared_config);
        let bg_rpms = Arc::clone(&live_rpms);
        let bg_ctx = cc.egui_ctx.clone();
        let _ = effects_io::now_secs();
        let mut bg_fn_listener = fn_listener;
        std::thread::spawn(move || {
            enable_high_res_timer();
            let mut last_static_push = Instant::now() - Duration::from_secs(10);
            let mut last_ui_wake = Instant::now();
            let mut last_hw_watch = Instant::now();
            let mut last_rpm_poll = Instant::now();
            let mut last_touchpad_enabled = osd::is_precision_touchpad_enabled();
            let mut last_on_battery = is_on_battery_power();
            let mut lighting_turned_off_for_display = false;
            loop {
                let tick_start = Instant::now();
                // 1) Handle Tray right-click performance mode changes 24/7 (even while hidden in tray)
                if let Some(ref q_arc) = tray_bg_modes {
                    let modes: Vec<TrayAction> = q_arc
                        .lock()
                        .map(|mut q| q.drain(..).collect())
                        .unwrap_or_default();
                    for act in modes {
                        let requested = match act {
                            TrayAction::SetBalanced => Some(PerformanceMode::Balanced),
                            TrayAction::SetSilent => Some(PerformanceMode::Silent),
                            TrayAction::SetCustom => Some(PerformanceMode::Custom),
                            _ => None,
                        };
                        if let Some(req_mode) = requested {
                            apply_power_mode_bg(&bg_device, &bg_cfg, req_mode);
                        }
                    }
                }

                // 2) Handle native Fn hotkeys 24/7 (even while hidden in tray)
                for act in bg_fn_listener.poll() {
                    match act {
                        FnAction::CyclePerformanceMode => {
                            let on_batt = is_on_battery_power();
                            let next = bg_cfg
                                .lock()
                                .map(|sc| sc.0.performance_mode.next_cycle(on_batt))
                                .unwrap_or(PerformanceMode::Balanced);
                            apply_power_mode_bg(&bg_device, &bg_cfg, next);
                        }
                        FnAction::CycleRefreshRate => {
                            if let Ok(info) = display::get_display_info() {
                                if info.available_hz.len() >= 2 {
                                    let idx = info
                                        .available_hz
                                        .iter()
                                        .position(|&h| h == info.current_hz)
                                        .unwrap_or(0);
                                    let next_hz =
                                        info.available_hz[(idx + 1) % info.available_hz.len()];
                                    if display::set_refresh_rate(next_hz).is_ok() {
                                        osd::show("Refresh Rate", format!("{next_hz} Hz"));
                                        if let Ok(mut sc) = bg_cfg.lock() {
                                            sc.0.refresh_rate_hz = Some(next_hz);
                                            sc.1 = true;
                                            let _ = sc.0.save();
                                        }
                                    }
                                }
                            }
                        }
                        FnAction::ToggleTouchpad => {
                            fn_keys::trigger_touchpad_toggle();
                            std::thread::sleep(Duration::from_millis(120));
                            let now_tp = osd::is_precision_touchpad_enabled();
                            last_touchpad_enabled = now_tp;
                            let label = match now_tp {
                                Some(true) => "Enabled",
                                Some(false) => "Disabled",
                                None => "Toggled",
                            };
                            osd::show("Touchpad", label);
                        }
                        FnAction::HardwareBrightnessChanged(val) => {
                            if !lighting_turned_off_for_display && power_monitor::is_display_on() {
                                let on_batt = is_on_battery_power();
                                if let Ok(mut sc) = bg_cfg.lock() {
                                    if sc.0.two_mode_brightness && on_batt {
                                        sc.0.brightness_battery = val;
                                    } else {
                                        sc.0.brightness = val;
                                    }
                                    sc.1 = true;
                                    let _ = sc.0.save();
                                }
                                if let Ok(mut s) = bg_snap.lock() {
                                    s.brightness = val;
                                }
                                let pct = ((val as f32 / 255.0) * 100.0).round() as u8;
                                osd::show("Keyboard Backlight", format!("{pct}%"));
                            }
                        }
                        FnAction::StepKeyboardBrightness(delta) => {
                            let on_batt = is_on_battery_power();
                            let next = if let Ok(mut sc) = bg_cfg.lock() {
                                let cur = if sc.0.two_mode_brightness && on_batt {
                                    sc.0.brightness_battery
                                } else {
                                    sc.0.brightness
                                } as i16;
                                let next = (cur + delta).clamp(0, 255) as u8;
                                if sc.0.two_mode_brightness && on_batt {
                                    sc.0.brightness_battery = next;
                                } else {
                                    sc.0.brightness = next;
                                }
                                sc.1 = true;
                                let _ = sc.0.save();
                                Some(next)
                            } else {
                                None
                            };
                            if let Some(next) = next {
                                if let Ok(mut s) = bg_snap.lock() {
                                    s.brightness = next;
                                }
                                if let Ok(mut guard) = bg_device.lock() {
                                    if let Some(dev) = guard.as_mut() {
                                        let _ = dev.set_brightness(next);
                                    }
                                }
                                let pct = ((next as f32 / 255.0) * 100.0).round() as u8;
                                osd::show("Keyboard Backlight", format!("{pct}%"));
                            }
                        }
                        FnAction::StepScreenBrightness(delta) => {
                            step_windows_screen_brightness(delta);
                        }
                    }
                }

                // 3) Background OSD watcher for Touchpad toggle & AC/DC plug/unplug (works while hidden in tray)
                if last_hw_watch.elapsed() >= Duration::from_millis(350) {
                    last_hw_watch = Instant::now();
                    let cur_tp = osd::is_precision_touchpad_enabled();
                    if let (Some(prev), Some(now_tp)) = (last_touchpad_enabled, cur_tp) {
                        if prev != now_tp {
                            osd::show(
                                "Touchpad",
                                if now_tp { "Enabled" } else { "Disabled" },
                            );
                        }
                    }
                    last_touchpad_enabled = cur_tp;

                    let cur_batt = is_on_battery_power();
                    if cur_batt != last_on_battery {
                        last_on_battery = cur_batt;
                        reapply_power_silent_bg(&bg_device, &bg_cfg);
                        if let Ok(sc) = bg_cfg.lock() {
                            let new_b = if sc.0.two_mode_brightness && cur_batt {
                                sc.0.brightness_battery
                            } else {
                                sc.0.brightness
                            };
                            let new_logo = if sc.0.two_mode_brightness && cur_batt {
                                sc.0.logo_mode_battery
                            } else {
                                sc.0.logo_mode
                            };
                            if let Ok(mut s) = bg_snap.lock() {
                                s.brightness = new_b;
                                s.logo_mode = new_logo;
                            }
                            if !lighting_turned_off_for_display {
                                if let Ok(mut guard) = bg_device.lock() {
                                    if let Some(dev) = guard.as_mut() {
                                        let _ = dev.set_brightness(new_b);
                                        let _ = dev.set_logo_mode(new_logo);
                                    }
                                }
                            }
                        }
                        osd::show(
                            "Power Source",
                            if cur_batt {
                                "Battery (DC)"
                            } else {
                                "AC Adapter Plugged"
                            },
                        );
                    }
                }
                let mut is_anim_active = false;
                let snap = bg_snap.lock().ok().map(|s| s.clone());
                if let Some(s) = snap {
                    let display_on = power_monitor::is_display_on();

                    if s.off_on_display_off && !display_on {
                        // Display just turned OFF -> switch off keyboard backlight & lid logo
                        if !lighting_turned_off_for_display {
                            lighting_turned_off_for_display = true;
                            if let Ok(mut guard) = bg_device.lock() {
                                if let Some(dev) = guard.as_mut() {
                                    let _ = dev.set_brightness(0);
                                    let _ = dev.set_logo_mode(LogoMode::Off);
                                }
                            }
                        }
                    } else {
                        // Display is ON (or feature disabled)
                        if lighting_turned_off_for_display {
                            // Display / system just woke back ON -> restore EC power/boost/fan + brightness + logo + immediate frame
                            lighting_turned_off_for_display = false;
                            last_static_push = Instant::now() - Duration::from_secs(10);
                            reapply_power_silent_bg(&bg_device, &bg_cfg);
                            if let Ok(mut guard) = bg_device.lock() {
                                if let Some(dev) = guard.as_mut() {
                                    dev.reset_custom_frame_mode();
                                    let _ = dev.set_brightness(s.brightness);
                                    let _ = dev.set_logo_mode(s.logo_mode);
                                }
                            }
                        }

                        let is_anim = match s.effect {
                            LightingEffect::ChromaStudio => s.profile.has_animated_layer(),
                            other => is_animated_lighting_effect(other),
                        };
                        is_anim_active = is_anim && s.effect != LightingEffect::Off;

                        let should_push = if s.effect == LightingEffect::Off {
                            false
                        } else if is_anim {
                            true
                        } else {
                            // Static keep-alive refresh every 350ms so the keyboard controller never times out while display is ON
                            last_static_push.elapsed() >= Duration::from_millis(350)
                        };

                        if should_push {
                            last_static_push = Instant::now();
                            let t = effects_io::now_secs();
                            let frame = if s.effect == LightingEffect::ChromaStudio {
                                s.profile.render_matrix(t)
                            } else {
                                render_quick_effect_matrix(
                                    s.effect,
                                    t,
                                    s.effect_speed,
                                    s.rgb_color1,
                                    s.rgb_color2,
                                )
                            };
                            if let Ok(mut guard) = bg_device.lock() {
                                if let Some(dev) = guard.as_mut() {
                                    let _ = dev.apply_chroma_matrix(&frame);
                                }
                            }
                        }
                    }
                }

                // Poll live fan RPM cleanly in-between completed lighting frames (every 2.5s)
                if last_rpm_poll.elapsed() >= Duration::from_millis(2500) {
                    last_rpm_poll = Instant::now();
                    if let Ok(mut guard) = bg_device.lock() {
                        if let Some(dev) = guard.as_mut() {
                            let f1 = dev.get_live_fan_rpm(1).ok();
                            let f2 = dev.get_live_fan_rpm(2).ok();
                            if let Ok(mut rpms) = bg_rpms.lock() {
                                *rpms = (f1, f2);
                            }
                        }
                    }
                }

                // Periodically wake up the event loop so tray clicks and live RPM update
                if last_ui_wake.elapsed() >= Duration::from_millis(120) {
                    last_ui_wake = Instant::now();
                    bg_ctx.request_repaint();
                }

                // Exact 25 FPS (40ms total period, matching Synapse 4 `createLightingEngine(fps: 25)`)
                let target_period = if is_anim_active {
                    Duration::from_millis(40)
                } else {
                    Duration::from_millis(50)
                };
                let spent = tick_start.elapsed();
                if spent < target_period {
                    std::thread::sleep(target_period - spent);
                }
            }
        });

        app
    }

    fn set_ok(&mut self, msg: impl Into<String>) {
        self.status_msg = msg.into();
        self.status_is_err = false;
    }

    fn set_err(&mut self, msg: impl Into<String>) {
        self.status_msg = msg.into();
        self.status_is_err = true;
    }

    fn sync_lighting_snapshot(&self) {
        let p_idx = self
            .config
            .active_chroma_profile
            .min(self.config.chroma_profiles.len().saturating_sub(1));
        let brightness = self.current_brightness();
        let logo_mode = self.current_logo_mode();
        if let Ok(mut snap) = self.lighting_snapshot.lock() {
            snap.effect = self.config.lighting_effect;
            snap.profile = self.config.chroma_profiles[p_idx].clone();
            snap.rgb_color1 = self.config.rgb_color1;
            snap.rgb_color2 = self.config.rgb_color2;
            snap.effect_speed = self.config.effect_speed;
            snap.brightness = brightness;
            snap.logo_mode = logo_mode;
            snap.off_on_display_off = self.config.off_on_display_off;
        }
    }

    fn current_brightness_mut(&mut self) -> &mut u8 {
        if self.config.two_mode_brightness && self.on_battery {
            &mut self.config.brightness_battery
        } else {
            &mut self.config.brightness
        }
    }

    fn current_brightness(&self) -> u8 {
        if self.config.two_mode_brightness && self.on_battery {
            self.config.brightness_battery
        } else {
            self.config.brightness
        }
    }

    fn current_logo_mode_mut(&mut self) -> &mut LogoMode {
        if self.config.two_mode_brightness && self.on_battery {
            &mut self.config.logo_mode_battery
        } else {
            &mut self.config.logo_mode
        }
    }

    fn current_logo_mode(&self) -> LogoMode {
        if self.config.two_mode_brightness && self.on_battery {
            self.config.logo_mode_battery
        } else {
            self.config.logo_mode
        }
    }

    fn save_config(&self) {
        let _ = self.config.save();
        if let Ok(mut sc) = self.shared_config.lock() {
            sc.0 = self.config.clone();
        }
    }

    fn quit_cleanly(&mut self) -> ! {
        self.quitting = true;
        self.save_config();
        self.tray = None;
        std::process::exit(0);
    }

    fn connect_device(&mut self, seed_from_hw: bool) {
        self.on_battery = is_on_battery_power();
        self.razer_conflict_detected = check_razer_processes_running();
        match BladeDevice::open() {
            Ok(mut dev) => {
                self.firmware = dev.get_firmware_version().ok();
                if let Ok((m, _)) = dev.get_device_mode() {
                    self.device_mode = Some(m);
                    if m != 0x00 && !self.razer_conflict_detected {
                        if dev.set_device_mode(0x00, 0x00).is_ok() {
                            self.device_mode = Some(0x00);
                        }
                    }
                }
                if seed_from_hw {
                    if let Ok((mode, manual_fan)) = dev.get_power_mode() {
                        self.config.performance_mode = mode;
                        self.config.manual_fan = manual_fan;
                    }
                    if let Ok(cpu) = dev.get_boost(1) {
                        self.config.cpu_boost = cpu;
                    }
                    if let Ok(gpu) = dev.get_boost(2) {
                        self.config.gpu_boost = gpu;
                    }
                    if let Ok(max_fan) = dev.get_max_fan_speed_mode() {
                        self.config.max_fan_speed_mode = max_fan;
                    }
                    if let Ok(target_rpm) = dev.get_target_fan_rpm(1) {
                        if (3400..=5200).contains(&target_rpm) {
                            self.config.fan_rpm = target_rpm;
                        }
                    }
                    if let Ok(b) = dev.get_brightness() {
                        if self.on_battery && self.config.two_mode_brightness {
                            self.config.brightness_battery = b;
                        } else {
                            self.config.brightness = b;
                        }
                    }
                    if let Ok(logo) = dev.get_logo_mode() {
                        if self.on_battery && self.config.two_mode_brightness {
                            self.config.logo_mode_battery = logo;
                        } else {
                            self.config.logo_mode = logo;
                        }
                    }
                }
                self.fan1_live_rpm = dev.get_live_fan_rpm(1).ok();
                self.fan2_live_rpm = dev.get_live_fan_rpm(2).ok();
                set_multimedia_primary_hook_state(self.config.fn_multimedia_primary);
                let info = dev.interface_info.clone();
                if let Ok(mut guard) = self.device.lock() {
                    *guard = Some(dev);
                }
                self.sync_lighting_snapshot();
                self.set_ok(format!("Connected: Razer Blade 15 ({info})"));
            }
            Err(e) => {
                if let Ok(mut guard) = self.device.lock() {
                    *guard = None;
                }
                self.set_err(format!("Hardware not connected: {e}"));
            }
        }
    }

    fn stop_conflicting_razer_processes(&mut self) {
        for proc_name in [
            "RzEngineMon.exe",
            "RazerAppEngine.exe",
            "razerwdl.exe",
            "RzSmartlightingDeviceManager.exe",
            "RzWDLDeviceManager.exe",
        ] {
            let _ = Command::new("taskkill")
                .args(["/F", "/IM", proc_name])
                .output();
        }
        std::thread::sleep(Duration::from_millis(250));
        self.razer_conflict_detected = check_razer_processes_running();
        if let Ok(mut guard) = self.device.lock() {
            if let Some(dev) = guard.as_mut() {
                let _ = dev.set_device_mode(0x00, 0x00);
                self.device_mode = dev.get_device_mode().ok().map(|(m, _)| m);
            }
        }
        self.apply_all_hardware();
        self.set_ok("Razer Synapse зупинено • Normal Mode (0x00) активний");
    }

    fn apply_power_and_fans(&mut self) {
        self.on_battery = is_on_battery_power();
        let mode = if self.on_battery && self.config.performance_mode == PerformanceMode::Custom {
            PerformanceMode::Balanced
        } else {
            self.config.performance_mode
        };
        let manual_fan =
            !self.on_battery && mode != PerformanceMode::Custom && self.config.manual_fan;

        // Sync Windows 11 Power Mode overlay (Best Power Efficiency / Balanced / Best Performance)
        apply_windows_power_overlay(mode);

        let res: Result<(Option<u16>, Option<u16>), String> = (|| {
            let mut guard = self.device.lock().map_err(|_| "Lock error".to_string())?;
            let dev = guard
                .as_mut()
                .ok_or_else(|| "Device not connected".to_string())?;

            if mode != PerformanceMode::Custom {
                let _ = dev.set_max_fan_speed_mode(false);
            }

            dev.set_power_mode(mode, manual_fan)?;

            if !self.on_battery && mode == PerformanceMode::Custom {
                dev.set_boost(1, self.config.cpu_boost)?;
                dev.set_boost(2, self.config.gpu_boost)?;
                dev.set_max_fan_speed_mode(self.config.max_fan_speed_mode)?;
            } else if manual_fan {
                dev.set_fan_rpm(self.config.fan_rpm)?;
            }

            let f1 = dev.get_live_fan_rpm(1).ok();
            let f2 = dev.get_live_fan_rpm(2).ok();
            Ok((f1, f2))
        })();

        match res {
            Ok((f1, f2)) => {
                self.fan1_live_rpm = f1;
                self.fan2_live_rpm = f2;
                self.save_config();
                let pwr_tag = if self.on_battery { "Battery DC" } else { "AC" };
                self.set_ok(format!("Mode: {} ({pwr_tag})", mode.label()));
                if self.osd_ready {
                    osd::show("Performance Mode", format!("{} ({pwr_tag})", mode.label()));
                }
            }
            Err(e) => {
                self.save_config();
                self.set_err(e);
            }
        }
    }

    fn apply_lighting(&mut self) {
        self.on_battery = is_on_battery_power();
        self.sync_lighting_snapshot();
        let elapsed = effects_io::now_secs();
        let profile_idx = self
            .config
            .active_chroma_profile
            .min(self.config.chroma_profiles.len().saturating_sub(1));
        let studio_matrix = self.config.chroma_profiles[profile_idx].render_matrix(elapsed);
        let brightness = self.current_brightness();
        let logo_mode = self.current_logo_mode();
        let effect = self.config.lighting_effect;
        let c1 = self.config.rgb_color1;
        let c2 = self.config.rgb_color2;
        let spd = self.config.effect_speed;

        let res: Result<(), String> = (|| {
            let mut guard = self.device.lock().map_err(|_| "Lock error".to_string())?;
            let dev = guard
                .as_mut()
                .ok_or_else(|| "Device not connected".to_string())?;

            dev.set_brightness(brightness)?;

            if effect == LightingEffect::Off {
                dev.set_hardware_matrix_effect(LightingEffect::Off, c1, c2, spd)?;
            } else if effect == LightingEffect::ChromaStudio {
                dev.apply_chroma_matrix(&studio_matrix)?;
            } else {
                let matrix = render_quick_effect_matrix(effect, elapsed, spd, c1, c2);
                dev.apply_chroma_matrix(&matrix)?;
            }

            dev.set_logo_mode(logo_mode)?;
            Ok(())
        })();

        match res {
            Ok(()) => {
                self.save_config();
                self.set_ok(format!("Lighting: {}", effect.label()));
            }
            Err(e) => {
                self.save_config();
                self.set_err(e);
            }
        }
    }

    fn apply_fn_primary_mode(&mut self) {
        set_multimedia_primary_hook_state(self.config.fn_multimedia_primary);
        self.save_config();
        let label = if self.config.fn_multimedia_primary {
            "Multimedia Primary (No Fn)"
        } else {
            "Standard F1–F12 Primary"
        };
        self.set_ok(format!("Fn-Row: {label}"));
        if self.osd_ready {
            osd::show("Function Keys", label);
        }
    }

    fn apply_all_hardware(&mut self) {
        self.apply_power_and_fans();
        self.apply_lighting();
        self.apply_fn_primary_mode();
    }

    fn cycle_performance_mode(&mut self) {
        self.on_battery = is_on_battery_power();
        self.config.performance_mode = self.config.performance_mode.next_cycle(self.on_battery);
        self.apply_power_and_fans();
    }

    fn cycle_refresh_rate(&mut self) {
        if let Ok(info) = display::get_display_info() {
            if info.available_hz.len() >= 2 {
                let idx = info
                    .available_hz
                    .iter()
                    .position(|&h| h == info.current_hz)
                    .unwrap_or(0);
                let next_hz = info.available_hz[(idx + 1) % info.available_hz.len()];
                if display::set_refresh_rate(next_hz).is_ok() {
                    self.config.refresh_rate_hz = Some(next_hz);
                    self.save_config();
                    self.display_info = display::get_display_info().ok();
                    self.set_ok(format!("Fn + R → {next_hz} Hz"));
                    osd::show("Refresh Rate", format!("{next_hz} Hz"));
                }
            }
        }
    }

    fn sync_from_background(&mut self) {
        if let Ok(mut sc) = self.shared_config.lock() {
            if sc.1 {
                self.config = sc.0.clone();
                sc.1 = false;
                self.display_info = display::get_display_info().ok();
                self.on_battery = is_on_battery_power();
            }
        }
    }

    fn handle_tray_events(&mut self, ctx: &egui::Context) {
        let action = self.tray.as_ref().and_then(|t| t.poll_action());
        if let Some(act) = action {
            match act {
                TrayAction::ShowWindow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    self.needs_bottom_right_snap = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayAction::SetBalanced => {
                    self.config.performance_mode = PerformanceMode::Balanced;
                    self.apply_power_and_fans();
                }
                TrayAction::SetSilent => {
                    self.config.performance_mode = PerformanceMode::Silent;
                    self.apply_power_and_fans();
                }
                TrayAction::SetCustom => {
                    self.config.performance_mode = PerformanceMode::Custom;
                    self.apply_power_and_fans();
                }
                TrayAction::Quit => {
                    self.quit_cleanly();
                }
            }
        }
    }
}

impl eframe::App for BladeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.hide_on_first_frame {
            self.hide_on_first_frame = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            return;
        }
        self.sync_from_background();
        self.handle_tray_events(ctx);

        if self.needs_bottom_right_snap && snap_window_to_bottom_right(ctx) {
            self.needs_bottom_right_snap = false;
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }

        if self.last_telemetry_poll.elapsed() >= Duration::from_secs(2) {
            self.last_telemetry_poll = Instant::now();
            if let Ok(rpms) = self.live_rpms.lock() {
                self.fan1_live_rpm = rpms.0;
                self.fan2_live_rpm = rpms.1;
            }
            let now_battery = is_on_battery_power();
            if now_battery != self.on_battery {
                self.on_battery = now_battery;
                self.apply_power_and_fans();
                self.apply_lighting();
            }
        }

        let green = egui::Color32::from_rgb(68, 214, 44);
        let blue = egui::Color32::from_rgb(64, 138, 224);
        let muted = egui::Color32::from_rgb(152, 160, 172);
        let warn_col = egui::Color32::from_rgb(245, 175, 45);

        // === G-HELPER HEADER BAR ===
        egui::TopBottomPanel::top("ghelper_header")
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(19, 22, 27))
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        egui::Color32::from_rgb(34, 39, 48),
                    ))
                    .inner_margin(egui::Margin::symmetric(10.0, 6.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Blade 15")
                            .strong()
                            .size(13.5)
                            .color(egui::Color32::WHITE),
                    );
                    let f1 = self
                        .fan1_live_rpm
                        .map(|r| format!("{r}"))
                        .unwrap_or_else(|| "0".to_string());
                    let f2 = self
                        .fan2_live_rpm
                        .map(|r| format!("{r}"))
                        .unwrap_or_else(|| "0".to_string());
                    let pwr_badge = if self.on_battery { "DC" } else { "AC" };
                    ui.label(
                        egui::RichText::new(format!("• CPU {f1} | GPU {f2} RPM | {pwr_badge}"))
                            .size(11.0)
                            .strong()
                            .color(green),
                    );
                });

                if self.razer_conflict_detected {
                    ui.add_space(6.0);
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(55, 38, 12))
                        .stroke(egui::Stroke::new(1.0_f32, warn_col))
                        .rounding(6.0)
                        .inner_margin(6.0)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    egui::RichText::new("⚠ Фоновий Razer Synapse активний!")
                                        .size(11.5)
                                        .color(warn_col),
                                );
                                if ui.small_button("Зупинити процеси Razer").clicked() {
                                    self.stop_conflicting_razer_processes();
                                }
                            });
                        });
                }
            });

        // === G-HELPER FOOTER BAR ===
        egui::TopBottomPanel::bottom("ghelper_footer")
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(19, 22, 27))
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        egui::Color32::from_rgb(34, 39, 48),
                    ))
                    .inner_margin(egui::Margin::symmetric(10.0, 5.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut self.config.apply_on_startup, "Startup")
                        .changed()
                    {
                        self.save_config();
                        match set_windows_startup(self.config.apply_on_startup) {
                            Ok(()) => {
                                let state = if self.config.apply_on_startup {
                                    "Enabled"
                                } else {
                                    "Disabled"
                                };
                                self.set_ok(format!("Windows Startup: {state}"));
                            }
                            Err(e) => self.set_err(format!("Startup reg error: {e}")),
                        }
                    }
                    if ui.small_button("Sync").clicked() {
                        self.connect_device(false);
                        self.apply_all_hardware();
                    }
                    if ui.small_button("Quit").clicked() {
                        self.quit_cleanly();
                    }
                    let status_col = if self.status_is_err {
                        egui::Color32::from_rgb(240, 95, 95)
                    } else {
                        muted
                    };
                    ui.label(
                        egui::RichText::new(&self.status_msg)
                            .size(10.5)
                            .color(status_col),
                    );
                });
            });

        // === G-HELPER MAIN STACKED CARDS ===
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(14, 16, 20))
                    .inner_margin(egui::Margin::symmetric(8.0, 6.0)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.ui_ghelper_performance_card(ui, green, blue, muted);
                        ui.add_space(6.0);

                        self.ui_ghelper_screen_card(ui, green, muted);
                        ui.add_space(6.0);

                        self.ui_ghelper_backlight_card(ui, green, blue, muted);
                        ui.add_space(6.0);

                        self.ui_ghelper_fn_card(ui, green, blue, muted);
                    });
            });
    }
}

impl BladeApp {
    /// CARD 1: G-Helper Performance Mode (`Silent | Balanced | Custom`) + inline `Fans + Power`
    fn ui_ghelper_performance_card(
        &mut self,
        ui: &mut egui::Ui,
        green: egui::Color32,
        blue: egui::Color32,
        muted: egui::Color32,
    ) {
        let effective_mode =
            if self.on_battery && self.config.performance_mode == PerformanceMode::Custom {
                PerformanceMode::Balanced
            } else {
                self.config.performance_mode
            };
        let mode_label = if self.on_battery {
            format!("{} (Battery DC)", effective_mode.label())
        } else {
            effective_mode.label().to_string()
        };

        ghelper_card(
            ui,
            &format!("Performance Mode: {mode_label}   [Fn + P]"),
            |ui| {
                let mut changed = false;
                let inner_w = ui.available_width().max(240.0);
                let gap = 6.0_f32;
                let tile_w = (inner_w - gap * 3.0) / 4.0;
                let btn_h = 27.0_f32;

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;

                    for (mode, title) in [
                        (PerformanceMode::Silent, "Silent"),
                        (PerformanceMode::Balanced, "Balanced"),
                        (PerformanceMode::Custom, "Custom"),
                    ] {
                        let enabled = !self.on_battery || mode != PerformanceMode::Custom;
                        let active = effective_mode == mode;
                        if ghelper_tile_button(
                            ui,
                            title,
                            active,
                            enabled,
                            egui::vec2(tile_w, btn_h),
                            green,
                        )
                        .clicked()
                        {
                            self.config.performance_mode = mode;
                            if mode == PerformanceMode::Custom {
                                self.show_fans_power_drawer = true;
                            }
                            changed = true;
                        }
                    }

                    let drawer_lbl = if self.show_fans_power_drawer {
                        "Fans + Power [-]"
                    } else {
                        "Fans + Power [+]"
                    };
                    if ghelper_tile_button(
                        ui,
                        drawer_lbl,
                        self.show_fans_power_drawer,
                        true,
                        egui::vec2(tile_w, btn_h),
                        blue,
                    )
                    .clicked()
                    {
                        self.show_fans_power_drawer = !self.show_fans_power_drawer;
                    }
                });

                if self.show_fans_power_drawer {
                    ui.add_space(8.0);
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(17, 20, 25))
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            egui::Color32::from_rgb(36, 42, 52),
                        ))
                        .rounding(6.0)
                        .inner_margin(10.0)
                        .show(ui, |ui| {
                            let sub_w = ui.available_width();
                            let label_w = 88.0_f32;
                            let area_w = (sub_w - label_w - gap).max(160.0);

                            if self.on_battery {
                                ui.label(
                                    egui::RichText::new(
                                        "Від батареї (DC) доступні режими Silent та Balanced з автоматичними кулерами EC.",
                                    )
                                    .size(12.0)
                                    .color(muted),
                                );
                            } else if self.config.performance_mode == PerformanceMode::Custom {
                                // Row 1: CPU Boost (4 equal tiles)
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    ui.allocate_ui(egui::vec2(label_w, 28.0), |ui| {
                                        ui.centered_and_justified(|ui| {
                                            ui.label(
                                                egui::RichText::new("CPU Boost:")
                                                    .size(12.0)
                                                    .color(muted),
                                            );
                                        });
                                    });
                                    let w4 = (area_w - gap * 3.0) / 4.0;
                                    for lvl in [
                                        BoostLevel::Low,
                                        BoostLevel::Medium,
                                        BoostLevel::High,
                                        BoostLevel::Boost,
                                    ] {
                                        if ghelper_tile_button(
                                            ui,
                                            lvl.label(),
                                            self.config.cpu_boost == lvl,
                                            true,
                                            egui::vec2(w4, 28.0),
                                            green,
                                        )
                                        .clicked()
                                        {
                                            self.config.cpu_boost = lvl;
                                            changed = true;
                                        }
                                    }
                                });

                                ui.add_space(6.0);

                                // Row 2: GPU Boost (3 equal tiles)
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    ui.allocate_ui(egui::vec2(label_w, 28.0), |ui| {
                                        ui.centered_and_justified(|ui| {
                                            ui.label(
                                                egui::RichText::new("GPU Boost:")
                                                    .size(12.0)
                                                    .color(muted),
                                            );
                                        });
                                    });
                                    let w3 = (area_w - gap * 2.0) / 3.0;
                                    for lvl in [
                                        BoostLevel::Low,
                                        BoostLevel::Medium,
                                        BoostLevel::High,
                                    ] {
                                        if ghelper_tile_button(
                                            ui,
                                            lvl.label(),
                                            self.config.gpu_boost == lvl,
                                            true,
                                            egui::vec2(w3, 28.0),
                                            green,
                                        )
                                        .clicked()
                                        {
                                            self.config.gpu_boost = lvl;
                                            changed = true;
                                        }
                                    }
                                });

                                ui.add_space(6.0);

                                // Row 3: Fan Mode (2 equal tiles: Auto Curve | Max Fan Speed Mode)
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    ui.allocate_ui(egui::vec2(label_w, 28.0), |ui| {
                                        ui.centered_and_justified(|ui| {
                                            ui.label(
                                                egui::RichText::new("Fan Mode:")
                                                    .size(12.0)
                                                    .color(muted),
                                            );
                                        });
                                    });
                                    let w2 = (area_w - gap) / 2.0;
                                    if ghelper_tile_button(
                                        ui,
                                        "Auto Curve",
                                        !self.config.max_fan_speed_mode,
                                        true,
                                        egui::vec2(w2, 28.0),
                                        green,
                                    )
                                    .clicked()
                                    {
                                        self.config.max_fan_speed_mode = false;
                                        changed = true;
                                    }
                                    if ghelper_tile_button(
                                        ui,
                                        "Max Fan Speed",
                                        self.config.max_fan_speed_mode,
                                        true,
                                        egui::vec2(w2, 28.0),
                                        green,
                                    )
                                    .clicked()
                                    {
                                        self.config.max_fan_speed_mode = true;
                                        changed = true;
                                    }
                                });
                            } else {
                                // Balanced or Silent Mode: Auto vs Manual RPM
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    ui.allocate_ui(egui::vec2(label_w, 28.0), |ui| {
                                        ui.centered_and_justified(|ui| {
                                            ui.label(
                                                egui::RichText::new("Fan Speed:")
                                                    .size(12.0)
                                                    .color(muted),
                                            );
                                        });
                                    });
                                    let w2 = (area_w - gap) / 2.0;
                                    if ghelper_tile_button(
                                        ui,
                                        "Auto (EC)",
                                        !self.config.manual_fan,
                                        true,
                                        egui::vec2(w2, 28.0),
                                        green,
                                    )
                                    .clicked()
                                    {
                                        self.config.manual_fan = false;
                                        changed = true;
                                    }
                                    if ghelper_tile_button(
                                        ui,
                                        "Manual RPM",
                                        self.config.manual_fan,
                                        true,
                                        egui::vec2(w2, 28.0),
                                        green,
                                    )
                                    .clicked()
                                    {
                                        self.config.manual_fan = true;
                                        changed = true;
                                    }
                                });

                                if self.config.manual_fan {
                                    ui.add_space(6.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Target: {} RPM",
                                                self.config.fan_rpm
                                            ))
                                            .size(12.0)
                                            .strong()
                                            .color(green),
                                        );
                                        ui.spacing_mut().slider_width =
                                            (sub_w - 130.0).max(120.0);
                                        let slider = ui.add(
                                            egui::Slider::new(&mut self.config.fan_rpm, 3400..=5200)
                                                .step_by(100.0)
                                                .show_value(false),
                                        );
                                        if slider.drag_stopped() || slider.lost_focus() {
                                            changed = true;
                                        }
                                    });
                                }
                            }
                        });
                }

                if changed {
                    self.apply_power_and_fans();
                }
            },
        );
    }

    /// CARD 2: G-Helper Laptop Screen (`60Hz | 240Hz`)
    fn ui_ghelper_screen_card(
        &mut self,
        ui: &mut egui::Ui,
        green: egui::Color32,
        _muted: egui::Color32,
    ) {
        let title = if let Some(ref info) = self.display_info {
            format!(
                "Laptop Screen: {}×{} @ {} Hz   [Fn + R]",
                info.width, info.height, info.current_hz
            )
        } else {
            "Laptop Screen   [Fn + R]".to_string()
        };

        ghelper_card(ui, &title, |ui| {
            if let Some(info) = self.display_info.clone() {
                let inner_w = ui.available_width().max(240.0);
                let gap = 6.0_f32;
                let count = info.available_hz.len().max(1) as f32;
                let tile_w = (inner_w - gap * (count - 1.0)) / count;

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for hz in info.available_hz {
                        let active = info.current_hz == hz;
                        let lbl = if hz <= 60 {
                            format!("{hz} Hz (Battery Saver)")
                        } else {
                            format!("{hz} Hz (Max Refresh)")
                        };
                        if ghelper_tile_button(
                            ui,
                            &lbl,
                            active,
                            true,
                            egui::vec2(tile_w, 32.0),
                            green,
                        )
                        .clicked()
                        {
                            match display::set_refresh_rate(hz) {
                                Ok(()) => {
                                    self.config.refresh_rate_hz = Some(hz);
                                    self.save_config();
                                    self.display_info = display::get_display_info().ok();
                                    self.set_ok(format!("Screen Refresh Rate: {hz} Hz"));
                                    osd::show("Refresh Rate", format!("{hz} Hz"));
                                }
                                Err(e) => self.set_err(e),
                            }
                        }
                    }
                });
            }
        });
    }

    /// CARD 3: G-Helper Laptop Backlight, Brightness, Lid Logo & expandable Chroma Studio
    fn ui_ghelper_backlight_card(
        &mut self,
        ui: &mut egui::Ui,
        green: egui::Color32,
        blue: egui::Color32,
        muted: egui::Color32,
    ) {
        let b_val = self.current_brightness();
        let pct = ((b_val as f32 / 255.0) * 100.0).round() as u8;

        ghelper_card(
            ui,
            &format!("Laptop Backlight ({pct}%) & Lid Logo   [Fn + F10 / F11]"),
            |ui| {
                let mut changed = false;
                let inner_w = ui.available_width().max(240.0);
                let gap = 6.0_f32;

                let w3 = (inner_w - gap * 2.0) / 3.0;
                let is_studio = self.config.lighting_effect == LightingEffect::ChromaStudio;

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    if ghelper_tile_button(
                        ui,
                        "Chroma Studio Mode",
                        is_studio,
                        true,
                        egui::vec2(w3, 32.0),
                        green,
                    )
                    .clicked()
                    {
                        self.config.lighting_effect = LightingEffect::ChromaStudio;
                        changed = true;
                    }

                    if ghelper_tile_button(
                        ui,
                        "Quick Effects (12)",
                        !is_studio,
                        true,
                        egui::vec2(w3, 32.0),
                        green,
                    )
                    .clicked()
                    {
                        if is_studio {
                            self.config.lighting_effect = LightingEffect::Static;
                        }
                        changed = true;
                    }

                    let studio_lbl = if self.show_chroma_studio_drawer {
                        "Studio [-]"
                    } else {
                        "Studio [+]"
                    };
                    if ghelper_tile_button(
                        ui,
                        studio_lbl,
                        self.show_chroma_studio_drawer,
                        true,
                        egui::vec2(w3, 32.0),
                        blue,
                    )
                    .clicked()
                    {
                        self.show_chroma_studio_drawer = !self.show_chroma_studio_drawer;
                        if self.show_chroma_studio_drawer && !is_studio {
                            self.config.lighting_effect = LightingEffect::ChromaStudio;
                            changed = true;
                        }
                    }
                });

                if !is_studio {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Effect:").size(12.0).color(muted));
                        egui::ComboBox::from_id_salt("ghelper_effect_combo")
                            .selected_text(self.config.lighting_effect.label())
                            .width((inner_w - 170.0).max(180.0))
                            .show_ui(ui, |ui| {
                                for &eff in LightingEffect::QUICK_EFFECTS {
                                    if eff == LightingEffect::ChromaStudio {
                                        continue;
                                    }
                                    if ui
                                        .selectable_value(
                                            &mut self.config.lighting_effect,
                                            eff,
                                            eff.label(),
                                        )
                                        .clicked()
                                    {
                                        changed = true;
                                    }
                                }
                            });

                        let needs_c1 = matches!(
                            self.config.lighting_effect,
                            LightingEffect::Static
                                | LightingEffect::BreathingSingle
                                | LightingEffect::BreathingDual
                                | LightingEffect::Reactive
                                | LightingEffect::Ripple
                                | LightingEffect::StarlightSingle
                                | LightingEffect::StarlightDual
                                | LightingEffect::Tidal
                        );
                        let needs_c2 = matches!(
                            self.config.lighting_effect,
                            LightingEffect::BreathingDual
                                | LightingEffect::StarlightDual
                                | LightingEffect::Tidal
                        );

                        if needs_c1
                            && ui
                                .color_edit_button_srgb(&mut self.config.rgb_color1)
                                .changed()
                        {
                            changed = true;
                        }
                        if needs_c2
                            && ui
                                .color_edit_button_srgb(&mut self.config.rgb_color2)
                                .changed()
                        {
                            changed = true;
                        }
                    });

                    let needs_speed = matches!(
                        self.config.lighting_effect,
                        LightingEffect::BreathingSingle
                            | LightingEffect::BreathingDual
                            | LightingEffect::BreathingRandom
                            | LightingEffect::Spectrum
                            | LightingEffect::WaveLeft
                            | LightingEffect::WaveRight
                            | LightingEffect::Reactive
                            | LightingEffect::Ripple
                            | LightingEffect::StarlightSingle
                            | LightingEffect::StarlightDual
                            | LightingEffect::StarlightRandom
                            | LightingEffect::Fire
                            | LightingEffect::Wheel
                            | LightingEffect::Tidal
                    );
                    if needs_speed {
                        ui.add_space(6.0);
                        let w3_spd = (inner_w - gap * 2.0) / 3.0;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for (spd, lbl) in [
                                (1u8, "Speed: Slow"),
                                (2u8, "Speed: Medium"),
                                (4u8, "Speed: Fast"),
                            ] {
                                if ghelper_tile_button(
                                    ui,
                                    lbl,
                                    self.config.effect_speed == spd,
                                    true,
                                    egui::vec2(w3_spd, 26.0),
                                    green,
                                )
                                .clicked()
                                {
                                    self.config.effect_speed = spd;
                                    changed = true;
                                }
                            }
                        });
                    }
                }

                ui.add_space(8.0);

                // Brightness row: 4 equal preset tiles [Off | 33% | 66% | 100%]
                let w4 = (inner_w - gap * 3.0) / 4.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (raw, lbl) in [
                        (0u8, "Backlight: Off"),
                        (85u8, "Low (33%)"),
                        (170u8, "Med (66%)"),
                        (255u8, "Max (100%)"),
                    ] {
                        let active = (b_val as i16 - raw as i16).abs() <= 14;
                        if ghelper_tile_button(
                            ui,
                            lbl,
                            active,
                            true,
                            egui::vec2(w4, 28.0),
                            green,
                        )
                        .clicked()
                        {
                            *self.current_brightness_mut() = raw;
                            changed = true;
                        }
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Brightness ({pct}%):"))
                            .size(11.5)
                            .color(muted),
                    );
                    ui.spacing_mut().slider_width = (inner_w - 115.0).max(140.0);
                    let slider = ui.add(
                        egui::Slider::new(self.current_brightness_mut(), 0..=255)
                            .show_value(false),
                    );
                    if slider.drag_stopped() || slider.lost_focus() {
                        changed = true;
                    } else if slider.changed() {
                        let live_b = self.current_brightness();
                        self.sync_lighting_snapshot();
                        if let Ok(mut guard) = self.device.lock() {
                            if let Some(dev) = guard.as_mut() {
                                let _ = dev.set_brightness(live_b);
                            }
                        }
                    }
                });

                ui.add_space(6.0);

                let cur_logo = self.current_logo_mode();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (m, lbl) in [
                        (LogoMode::Off, "Lid Logo: Off"),
                        (LogoMode::Static, "Lid Logo: Static"),
                        (LogoMode::Breathing, "Lid Logo: Breathing"),
                    ] {
                        if ghelper_tile_button(
                            ui,
                            lbl,
                            cur_logo == m,
                            true,
                            egui::vec2(w3, 28.0),
                            green,
                        )
                        .clicked()
                        {
                            *self.current_logo_mode_mut() = m;
                            changed = true;
                        }
                    }
                });

                ui.add_space(6.0);
                if ui
                    .checkbox(
                        &mut self.config.off_on_display_off,
                        "Вимикати підсвітку тільки коли вимикається екран (Display Power Off)",
                    )
                    .changed()
                {
                    self.sync_lighting_snapshot();
                    self.save_config();
                }
                if ui
                    .checkbox(
                        &mut self.config.two_mode_brightness,
                        "Окрема яскравість і логотип при роботі від батареї (AC / DC)",
                    )
                    .changed()
                {
                    changed = true;
                }

                if changed {
                    self.apply_lighting();
                }

                if self.show_chroma_studio_drawer {
                    ui.add_space(8.0);
                    self.ui_chroma_studio_drawer(ui, green, muted);
                }
            },
        );
    }

    /// Expandable Chroma Studio 80-key per-key RGB & multi-layer editor
    fn ui_chroma_studio_drawer(
        &mut self,
        ui: &mut egui::Ui,
        green: egui::Color32,
        muted: egui::Color32,
    ) {
        let p_idx = self
            .config
            .active_chroma_profile
            .min(self.config.chroma_profiles.len().saturating_sub(1));
        self.config.active_chroma_profile = p_idx;

        let mut apply_needed = false;
        let mut save_needed = false;

        egui::Frame::none()
            .fill(egui::Color32::from_rgb(17, 20, 25))
            .stroke(egui::Stroke::new(
                1.0_f32,
                egui::Color32::from_rgb(38, 44, 54),
            ))
            .rounding(6.0)
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new("Profile:").size(12.0).color(muted));
                    let current_name = self.config.chroma_profiles[p_idx].name.clone();
                    egui::ComboBox::from_id_salt("chroma_profile_select")
                        .selected_text(current_name)
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            for i in 0..self.config.chroma_profiles.len() {
                                let pname = self.config.chroma_profiles[i].name.clone();
                                if ui
                                    .selectable_value(
                                        &mut self.config.active_chroma_profile,
                                        i,
                                        pname,
                                    )
                                    .clicked()
                                {
                                    self.selected_layer_idx = 0;
                                    apply_needed = true;
                                }
                            }
                        });

                    if ui.small_button("+ New").clicked() {
                        let n = self.config.chroma_profiles.len() + 1;
                        let mut p = ChromaProfile::preset_razer_gamer();
                        p.name = format!("Custom {n}");
                        self.config.chroma_profiles.push(p);
                        self.config.active_chroma_profile = self.config.chroma_profiles.len() - 1;
                        self.selected_layer_idx = 0;
                        apply_needed = true;
                    }

                    ui.separator();
                    for (tool, label) in [
                        (StudioTool::Select, "Select"),
                        (StudioTool::Brush, "Brush"),
                        (StudioTool::Eyedropper, "Pipette"),
                        (StudioTool::Eraser, "Eraser"),
                    ] {
                        if ui
                            .selectable_label(self.studio_tool == tool, label)
                            .clicked()
                        {
                            self.studio_tool = tool;
                        }
                    }

                    ui.color_edit_button_srgb(&mut self.brush_color);
                    if ui.small_button("Fill").clicked() {
                        let c = self.brush_color;
                        let prof = &mut self.config.chroma_profiles[p_idx];
                        for r in 0..MATRIX_ROWS {
                            for col in 0..MATRIX_COLS {
                                if self.key_selection[r][col] {
                                    prof.custom_keys[r][col] = Some(c);
                                }
                            }
                        }
                        apply_needed = true;
                    }
                    if ui.small_button("Clear Paint").clicked() {
                        self.config.chroma_profiles[p_idx].custom_keys =
                            [[None; MATRIX_COLS]; MATRIX_ROWS];
                        apply_needed = true;
                    }
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new("Quick Select:").size(11.5).color(muted));
                    if ui.small_button("All").clicked() {
                        self.key_selection = [[false; MATRIX_COLS]; MATRIX_ROWS];
                        for k in BLADE_15_KEYS {
                            self.key_selection[k.dev_row][k.dev_col] = true;
                        }
                    }
                    if ui.small_button("None").clicked() {
                        self.key_selection = [[false; MATRIX_COLS]; MATRIX_ROWS];
                    }
                    for (grp, lbl) in [
                        (KeyGroup::Wasd, "WASD"),
                        (KeyGroup::Arrow, "Arrows"),
                        (KeyGroup::Function, "F1–F12"),
                        (KeyGroup::Number, "1–0"),
                        (KeyGroup::Letter, "A–Z"),
                        (KeyGroup::Modifier, "Mods"),
                    ] {
                        if ui.small_button(lbl).clicked() {
                            self.key_selection = [[false; MATRIX_COLS]; MATRIX_ROWS];
                            for k in BLADE_15_KEYS {
                                if k.group == grp {
                                    self.key_selection[k.dev_row][k.dev_col] = true;
                                }
                            }
                        }
                    }
                });

                ui.add_space(6.0);
                let elapsed = effects_io::now_secs();
                let preview_matrix = self.config.chroma_profiles[p_idx].render_matrix(elapsed);
                let painted = draw_keyboard_canvas(
                    ui,
                    &preview_matrix,
                    &mut self.key_selection,
                    &mut self.config.chroma_profiles[p_idx],
                    self.studio_tool,
                    &mut self.brush_color,
                );
                if painted {
                    self.config.lighting_effect = LightingEffect::ChromaStudio;
                    apply_needed = true;
                }

                ui.add_space(6.0);
                let prof = &mut self.config.chroma_profiles[p_idx];
                if self.selected_layer_idx >= prof.layers.len() {
                    self.selected_layer_idx = prof.layers.len().saturating_sub(1);
                }

                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Chroma Layers:").strong().color(green));
                    if ui.small_button("+ Add Layer to Selected Keys").clicked() {
                        let n = prof.layers.len() + 1;
                        let mut mask = self.key_selection;
                        if !mask.iter().flatten().any(|&b| b) {
                            for k in BLADE_15_KEYS {
                                mask[k.dev_row][k.dev_col] = true;
                            }
                        }
                        prof.layers.push(ChromaLayer {
                            name: format!("Layer {n}"),
                            enabled: true,
                            effect: LayerEffectType::Static,
                            color1: self.brush_color,
                            color2: [0, 200, 255],
                            speed: 1.5,
                            mask,
                        });
                        self.selected_layer_idx = prof.layers.len() - 1;
                        apply_needed = true;
                    }
                });

                let mut delete_idx: Option<usize> = None;
                let mut swap_pair: Option<(usize, usize)> = None;
                let num_layers = prof.layers.len();

                for i in 0..num_layers {
                    let is_selected = self.selected_layer_idx == i;
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut prof.layers[i].enabled, "").changed() {
                            apply_needed = true;
                        }
                        let label_txt = format!(
                            "{}. {} [{}]",
                            i + 1,
                            prof.layers[i].name,
                            prof.layers[i].effect.label()
                        );
                        if ui.selectable_label(is_selected, label_txt).clicked() {
                            self.selected_layer_idx = i;
                        }
                        if i > 0 && ui.small_button("↑").clicked() {
                            swap_pair = Some((i, i - 1));
                        }
                        if i + 1 < num_layers && ui.small_button("↓").clicked() {
                            swap_pair = Some((i, i + 1));
                        }
                        if num_layers > 1 && ui.small_button("✕").clicked() {
                            delete_idx = Some(i);
                        }
                    });
                }

                if let Some((a, b)) = swap_pair {
                    prof.layers.swap(a, b);
                    self.selected_layer_idx = b;
                    apply_needed = true;
                }
                if let Some(del) = delete_idx {
                    prof.layers.remove(del);
                    if self.selected_layer_idx >= prof.layers.len() {
                        self.selected_layer_idx = prof.layers.len().saturating_sub(1);
                    }
                    apply_needed = true;
                }

                if let Some(layer) = prof.layers.get_mut(self.selected_layer_idx) {
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add(egui::TextEdit::singleline(&mut layer.name).desired_width(110.0))
                            .changed()
                        {
                            save_needed = true;
                        }
                        egui::ComboBox::from_id_salt("layer_effect_combo")
                            .selected_text(layer.effect.label())
                            .width(220.0)
                            .show_ui(ui, |ui| {
                                for &eff in LayerEffectType::ALL {
                                    if ui
                                        .selectable_value(&mut layer.effect, eff, eff.label())
                                        .clicked()
                                    {
                                        apply_needed = true;
                                    }
                                }
                            });

                        if !matches!(
                            layer.effect,
                            LayerEffectType::SpectrumMap
                                | LayerEffectType::AnimatedWave
                                | LayerEffectType::AnimatedWheel
                                | LayerEffectType::AnimatedFire
                        ) && ui.color_edit_button_srgb(&mut layer.color1).changed()
                        {
                            apply_needed = true;
                        }
                        if matches!(
                            layer.effect,
                            LayerEffectType::GradientHorizontal
                                | LayerEffectType::GradientVertical
                                | LayerEffectType::GradientDiagonal
                                | LayerEffectType::RadialGlow
                                | LayerEffectType::AnimatedBreathing
                                | LayerEffectType::AnimatedTidal
                        ) && ui.color_edit_button_srgb(&mut layer.color2).changed()
                        {
                            apply_needed = true;
                        }
                        if ui.small_button("Bind Selected Keys").clicked() {
                            layer.mask = self.key_selection;
                            apply_needed = true;
                        }
                    });
                }
            });

        if apply_needed {
            self.config.lighting_effect = LightingEffect::ChromaStudio;
            self.apply_lighting();
        } else if save_needed {
            self.sync_lighting_snapshot();
            self.save_config();
        }
    }

    /// CARD 4: G-Helper Fn-Row Primary Mode (`Standard F1–F12 | Multimedia`) + expandable 20 Native Fn Combinations
    fn ui_ghelper_fn_card(
        &mut self,
        ui: &mut egui::Ui,
        green: egui::Color32,
        blue: egui::Color32,
        _muted: egui::Color32,
    ) {
        let mode_str = if self.config.fn_multimedia_primary {
            "Multimedia Primary"
        } else {
            "F1–F12 Primary"
        };

        ghelper_card(
            ui,
            &format!("Function Keys & Native Hotkeys ({mode_str})"),
            |ui| {
                let inner_w = ui.available_width().max(240.0);
                let gap = 6.0_f32;
                let tile_w = (inner_w - gap * 2.0) / 3.0;

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;

                    if ghelper_tile_button(
                        ui,
                        "F1–F12 Primary",
                        !self.config.fn_multimedia_primary,
                        true,
                        egui::vec2(tile_w, 32.0),
                        green,
                    )
                    .clicked()
                    {
                        self.config.fn_multimedia_primary = false;
                        self.apply_fn_primary_mode();
                    }

                    if ghelper_tile_button(
                        ui,
                        "Multimedia (No Fn)",
                        self.config.fn_multimedia_primary,
                        true,
                        egui::vec2(tile_w, 32.0),
                        green,
                    )
                    .clicked()
                    {
                        self.config.fn_multimedia_primary = true;
                        self.apply_fn_primary_mode();
                    }

                    let fn_lbl = if self.show_fn_hotkeys_drawer {
                        "Fn Hotkeys [-]"
                    } else {
                        "Fn Hotkeys [+]"
                    };
                    if ghelper_tile_button(
                        ui,
                        fn_lbl,
                        self.show_fn_hotkeys_drawer,
                        true,
                        egui::vec2(tile_w, 32.0),
                        blue,
                    )
                    .clicked()
                    {
                        self.show_fn_hotkeys_drawer = !self.show_fn_hotkeys_drawer;
                    }
                });

                if self.show_fn_hotkeys_drawer {
                    ui.add_space(8.0);
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(17, 20, 25))
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            egui::Color32::from_rgb(38, 44, 54),
                        ))
                        .rounding(6.0)
                        .inner_margin(10.0)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if ui.small_button("Test Fn + P (Mode)").clicked() {
                                    self.cycle_performance_mode();
                                }
                                if ui.small_button("Test Fn + R (Hz)").clicked() {
                                    self.cycle_refresh_rate();
                                }
                            });
                            ui.add_space(6.0);
                            egui::Grid::new("ghelper_fn_grid")
                                .striped(true)
                                .min_col_width(95.0)
                                .spacing([12.0, 4.0])
                                .show(ui, |ui| {
                                    for item in NATIVE_FN_COMBINATIONS {
                                        ui.label(
                                            egui::RichText::new(item.keys)
                                                .strong()
                                                .size(11.5)
                                                .color(green),
                                        )
                                        .on_hover_text(item.handler_note);
                                        ui.label(egui::RichText::new(item.action_ua).size(11.5))
                                            .on_hover_text(item.handler_note);
                                        ui.end_row();
                                    }
                                });
                        });
                }
            },
        );
    }
}

/// G-Helper signature segmented tile button
fn ghelper_tile_button(
    ui: &mut egui::Ui,
    text: &str,
    active: bool,
    enabled: bool,
    size: egui::Vec2,
    active_accent: egui::Color32,
) -> egui::Response {
    let safe_size = egui::vec2(size.x.max(1.0), size.y.max(1.0));
    let (rect, resp) = ui.allocate_exact_size(
        safe_size,
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );

    let painter = ui.painter();
    let (bg, border, fg) = if !enabled {
        (
            egui::Color32::from_rgb(24, 26, 30),
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(36, 40, 46)),
            egui::Color32::from_rgb(85, 90, 98),
        )
    } else if active {
        (
            egui::Color32::from_rgb(
                (active_accent.r() as f32 * 0.30) as u8,
                (active_accent.g() as f32 * 0.36) as u8,
                (active_accent.b() as f32 * 0.32) as u8,
            ),
            egui::Stroke::new(1.5_f32, active_accent),
            egui::Color32::WHITE,
        )
    } else if resp.hovered() {
        (
            egui::Color32::from_rgb(38, 43, 52),
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(95, 105, 120)),
            egui::Color32::from_rgb(235, 240, 245),
        )
    } else {
        (
            egui::Color32::from_rgb(29, 33, 40),
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(46, 52, 62)),
            egui::Color32::from_rgb(205, 212, 222),
        )
    };

    painter.rect_filled(rect, 6.0, bg);
    painter.rect_stroke(rect, 6.0, border);
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(12.2),
        fg,
    );

    resp
}

/// G-Helper card container without recursive width expansion or right-to-left clipping
fn ghelper_card(ui: &mut egui::Ui, title: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::none()
        .fill(egui::Color32::from_rgb(22, 25, 31))
        .stroke(egui::Stroke::new(
            1.0_f32,
            egui::Color32::from_rgb(38, 43, 52),
        ))
        .rounding(7.0)
        .inner_margin(8.0)
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(title)
                    .strong()
                    .size(12.0)
                    .color(egui::Color32::from_rgb(235, 240, 245)),
            );
            ui.add_space(5.0);
            add_contents(ui);
        });
}

fn check_razer_processes_running() -> bool {
    if let Ok(out) = Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq RazerAppEngine.exe", "/NH"])
        .output()
    {
        let s = String::from_utf8_lossy(&out.stdout);
        if s.contains("RazerAppEngine.exe") {
            return true;
        }
    }
    if let Ok(out) = Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq razerwdl.exe", "/NH"])
        .output()
    {
        let s = String::from_utf8_lossy(&out.stdout);
        if s.contains("razerwdl.exe") {
            return true;
        }
    }
    false
}

fn apply_power_mode_bg(
    device: &Arc<Mutex<Option<BladeDevice>>>,
    shared_config: &Arc<Mutex<(AppConfig, bool)>>,
    requested: PerformanceMode,
) {
    let on_battery = is_on_battery_power();
    let mode = if on_battery && requested == PerformanceMode::Custom {
        PerformanceMode::Balanced
    } else {
        requested
    };

    let (cpu_boost, gpu_boost, max_fan_speed_mode, manual_fan, fan_rpm) =
        if let Ok(mut sc) = shared_config.lock() {
            sc.0.performance_mode = mode;
            sc.1 = true;
            let _ = sc.0.save();
            (
                sc.0.cpu_boost,
                sc.0.gpu_boost,
                sc.0.max_fan_speed_mode,
                !on_battery && mode != PerformanceMode::Custom && sc.0.manual_fan,
                sc.0.fan_rpm,
            )
        } else {
            return;
        };

    apply_windows_power_overlay(mode);

    if let Ok(mut guard) = device.lock() {
        if let Some(dev) = guard.as_mut() {
            if mode != PerformanceMode::Custom {
                let _ = dev.set_max_fan_speed_mode(false);
            }
            let _ = dev.set_power_mode(mode, manual_fan);
            if !on_battery && mode == PerformanceMode::Custom {
                let _ = dev.set_boost(1, cpu_boost);
                let _ = dev.set_boost(2, gpu_boost);
                let _ = dev.set_max_fan_speed_mode(max_fan_speed_mode);
            } else if manual_fan {
                let _ = dev.set_fan_rpm(fan_rpm);
            }
        }
    }

    let pwr_tag = if on_battery { "Battery DC" } else { "AC" };
    osd::show("Performance Mode", format!("{} ({pwr_tag})", mode.label()));
}

/// Silently re-commits saved power/boost/fan settings to the EC & Windows Power Overlay
/// (used on Sleep/Modern Standby wake and AC/DC hot-plug without showing a duplicate OSD).
fn reapply_power_silent_bg(
    device: &Arc<Mutex<Option<BladeDevice>>>,
    shared_config: &Arc<Mutex<(AppConfig, bool)>>,
) {
    let on_battery = is_on_battery_power();
    let (mode, cpu_boost, gpu_boost, max_fan_speed_mode, manual_fan, fan_rpm) =
        if let Ok(sc) = shared_config.lock() {
            let eff_mode = if on_battery && sc.0.performance_mode == PerformanceMode::Custom {
                PerformanceMode::Balanced
            } else {
                sc.0.performance_mode
            };
            (
                eff_mode,
                sc.0.cpu_boost,
                sc.0.gpu_boost,
                sc.0.max_fan_speed_mode,
                !on_battery && eff_mode != PerformanceMode::Custom && sc.0.manual_fan,
                sc.0.fan_rpm,
            )
        } else {
            return;
        };

    apply_windows_power_overlay(mode);

    if let Ok(mut guard) = device.lock() {
        if let Some(dev) = guard.as_mut() {
            if mode != PerformanceMode::Custom {
                let _ = dev.set_max_fan_speed_mode(false);
            }
            let _ = dev.set_power_mode(mode, manual_fan);
            if !on_battery && mode == PerformanceMode::Custom {
                let _ = dev.set_boost(1, cpu_boost);
                let _ = dev.set_boost(2, gpu_boost);
                let _ = dev.set_max_fan_speed_mode(max_fan_speed_mode);
            } else if manual_fan {
                let _ = dev.set_fan_rpm(fan_rpm);
            }
        }
    }
}

fn enable_high_res_timer() {
    #[link(name = "winmm")]
    extern "system" {
        fn timeBeginPeriod(u_period: u32) -> u32;
    }
    unsafe {
        let _ = timeBeginPeriod(1);
    }
}

fn apply_windows_power_overlay(mode: PerformanceMode) {
    use windows_sys::core::GUID;

    // Official Windows 10/11 Power Mode Overlay GUIDs (same as G-Helper)
    const OVERLAY_BETTER_BATTERY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
    const OVERLAY_BALANCED: GUID = GUID::from_u128(0x00000000_0000_0000_0000_000000000000);
    const OVERLAY_BEST_PERF: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);

    let guid = match mode {
        PerformanceMode::Silent => OVERLAY_BETTER_BATTERY,
        PerformanceMode::Balanced => OVERLAY_BALANCED,
        PerformanceMode::Custom => OVERLAY_BEST_PERF,
    };

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryA(lp_lib_file_name: *const u8) -> *mut core::ffi::c_void;
        fn GetProcAddress(
            h_module: *mut core::ffi::c_void,
            lp_proc_name: *const u8,
        ) -> *const core::ffi::c_void;
    }

    type PowerSetActiveOverlaySchemeFn = unsafe extern "system" fn(*const GUID) -> u32;

    unsafe {
        let h = LoadLibraryA(b"powrprof.dll\0".as_ptr());
        if !h.is_null() {
            let proc = GetProcAddress(h, b"PowerSetActiveOverlayScheme\0".as_ptr());
            if !proc.is_null() {
                let func: PowerSetActiveOverlaySchemeFn = std::mem::transmute(proc);
                let _ = func(&guid);
            }
        }
    }
}

fn step_windows_screen_brightness(delta: i16) {
    let script = format!(
        "$m = Get-CimInstance -Namespace root/WMI -ClassName WmiMonitorBrightness -ErrorAction SilentlyContinue; \
         if ($m) {{ $next = [Math]::Clamp([int]$m.CurrentBrightness + ({delta}), 0, 100); \
         Invoke-CimMethod -InputObject (Get-CimInstance -Namespace root/WMI -ClassName WmiMonitorBrightnessMethods) \
         -MethodName WmiSetBrightness -Arguments @{{Timeout=1; Brightness=[byte]$next}} | Out-Null }}"
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
        .spawn();
}

fn apply_ghelper_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = egui::Color32::from_rgb(14, 16, 20);
    visuals.panel_fill = egui::Color32::from_rgb(14, 16, 20);
    visuals.selection.bg_fill = egui::Color32::from_rgb(38, 125, 25);
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(68, 214, 44));
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(48, 155, 32);
    visuals.widgets.hovered.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(68, 214, 44));
    ctx.set_visuals(visuals);
}

fn get_primary_work_area() -> Option<(i32, i32, i32, i32)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWORKAREA};

    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            &mut rect as *mut RECT as *mut _,
            0,
        )
    };
    if ok != 0 && rect.right > rect.left && rect.bottom > rect.top {
        Some((rect.left, rect.top, rect.right, rect.bottom))
    } else {
        None
    }
}

fn get_system_dpi_scale() -> f32 {
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX};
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

fn initial_bottom_right_pos(inner_w: f32, inner_h: f32) -> Option<[f32; 2]> {
    let (left, top, right, bottom) = get_primary_work_area()?;
    let scale = get_system_dpi_scale();
    let work_left = left as f32 / scale;
    let work_top = top as f32 / scale;
    let work_right = right as f32 / scale;
    let work_bottom = bottom as f32 / scale;
    let margin = 10.0;
    // Approximate Windows border + titlebar before exact outer_rect is known on frame 1
    let est_outer_w = inner_w + 16.0;
    let est_outer_h = inner_h + 38.0;
    let x = (work_right - est_outer_w - margin).max(work_left);
    let y = (work_bottom - est_outer_h - margin).max(work_top);
    Some([x, y])
}

fn snap_window_to_bottom_right(ctx: &egui::Context) -> bool {
    let Some(outer_rect) = ctx.input(|i| i.viewport().outer_rect) else {
        return false;
    };
    let outer_size = outer_rect.size();
    if outer_size.x <= 1.0 || outer_size.y <= 1.0 {
        return false;
    }
    let Some((left, top, right, bottom)) = get_primary_work_area() else {
        return true;
    };
    let ppp = ctx.pixels_per_point().max(0.5);
    let work_left = left as f32 / ppp;
    let work_top = top as f32 / ppp;
    let work_right = right as f32 / ppp;
    let work_bottom = bottom as f32 / ppp;
    let margin = 10.0;
    let x = (work_right - outer_size.x - margin).max(work_left);
    let y = (work_bottom - outer_size.y - margin).max(work_top);
    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(x, y)));
    true
}

fn set_windows_startup(enabled: bool) -> Result<(), String> {
    const HKEY_CURRENT_USER: isize = -2147483647; // 0x80000001
    const REG_SZ: u32 = 1;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegSetKeyValueW(
            hkey: isize,
            lp_sub_key: *const u16,
            lp_value_name: *const u16,
            dw_type: u32,
            lp_data: *const core::ffi::c_void,
            cb_data: u32,
        ) -> i32;
        fn RegDeleteKeyValueW(
            hkey: isize,
            lp_sub_key: *const u16,
            lp_value_name: *const u16,
        ) -> i32;
    }

    let to_wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let subkey = to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = to_wide("BladeControl");

    if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let cmd = format!("\"{}\" --minimized", exe.display());
        let data = to_wide(&cmd);
        let status = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                value_name.as_ptr(),
                REG_SZ,
                data.as_ptr() as *const core::ffi::c_void,
                (data.len() * std::mem::size_of::<u16>()) as u32,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("RegSetKeyValueW failed: {status}"))
        }
    } else {
        let status = unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, subkey.as_ptr(), value_name.as_ptr())
        };
        // 0 = success, 2 = ERROR_FILE_NOT_FOUND (already removed)
        if status == 0 || status == 2 {
            Ok(())
        } else {
            Err(format!("RegDeleteKeyValueW failed: {status}"))
        }
    }
}

/// Ensures only ONE `blade-ctl.exe` instance can ever run at a time (prevents two instances
/// from fighting over the Razer HID interface and causing strobe/flicker on the keyboard).
/// Returns `Some(mutex_handle)` for the primary instance, or `None` if another instance is already running.
fn acquire_single_instance_mutex() -> Option<isize> {
    const ERROR_ALREADY_EXISTS: u32 = 183;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *const core::ffi::c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> *mut core::ffi::c_void;
        fn GetLastError() -> u32;
    }

    let name: Vec<u16> = "Local\\BladeControlSingleInstanceMutex"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        if handle.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
            None
        } else {
            Some(handle as isize)
        }
    }
}

fn main() -> eframe::Result<()> {
    let Some(_instance_guard) = acquire_single_instance_mutex() else {
        // Another instance is already running in the tray -> pop its window open and exit cleanly!
        tray::show_window_native(WINDOW_TITLE);
        return Ok(());
    };

    let start_minimized = std::env::args().any(|a| a == "--minimized");
    let (icon_rgba, icon_w, icon_h) = tray::generate_icon_rgba();
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([420.0, 445.0])
        .with_min_inner_size([380.0, 360.0])
        .with_title(WINDOW_TITLE)
        .with_visible(!start_minimized)
        .with_icon(std::sync::Arc::new(egui::IconData {
            rgba: icon_rgba,
            width: icon_w,
            height: icon_h,
        }));

    if start_minimized {
        viewport = viewport.with_position([-10000.0, -10000.0]);
    } else if let Some(pos) = initial_bottom_right_pos(420.0, 445.0) {
        viewport = viewport.with_position(pos);
    }

    let options = eframe::NativeOptions {
        viewport,
        persist_window: false,
        ..Default::default()
    };

    eframe::run_native(
        "Blade Control",
        options,
        Box::new(move |cc| Ok(Box::new(BladeApp::new(cc, start_minimized)))),
    )
}
