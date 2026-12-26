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
use tray::TrayAction;

const WINDOW_TITLE: &str = "Blade Control — Razer Blade 15";

#[derive(Clone)]
struct LightingSnapshot {
    version: u64,
    effect: LightingEffect,
    profile: ChromaProfile,
    rgb_color1: [u8; 3],
    rgb_color2: [u8; 3],
    effect_speed: u8,
    brightness: u8,
    logo_mode_ac: LogoMode,
    logo_mode_dc: LogoMode,
    two_mode_logo: bool,
    off_on_display_off: bool,
}

impl LightingSnapshot {
    fn active_logo(&self, on_battery: bool) -> LogoMode {
        if self.two_mode_logo && on_battery {
            self.logo_mode_dc
        } else {
            self.logo_mode_ac
        }
    }
}

#[derive(Clone)]
struct SharedCore {
    device: Arc<Mutex<Option<BladeDevice>>>,
    lighting_snapshot: Arc<Mutex<LightingSnapshot>>,
    shared_config: Arc<Mutex<(AppConfig, bool)>>,
    live_rpms: Arc<Mutex<(Option<u16>, Option<u16>)>>,
    init_status: Arc<Mutex<(Option<(u8, u8)>, Option<u8>, String, bool)>>,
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
    last_telemetry_poll: Instant,
    razer_conflict_detected: bool,
    needs_bottom_right_snap: bool,
    focus_on_first_frame: bool,
    osd_ready: bool,
}

fn init_core_engine() -> SharedCore {
    let first_run_ever = !AppConfig::exists_on_disk();
    let config = AppConfig::load();
    let display_info = display::get_display_info().ok();
    power_monitor::start_display_power_monitor();
    let tray_bg_modes = tray::spawn_tray_thread(WINDOW_TITLE);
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
    let initial_snapshot = LightingSnapshot {
        version: 1,
        effect: config.lighting_effect,
        profile: config.chroma_profiles[p_idx].clone(),
        rgb_color1: config.rgb_color1,
        rgb_color2: config.rgb_color2,
        effect_speed: config.effect_speed,
        brightness: config.brightness,
        logo_mode_ac: config.logo_mode,
        logo_mode_dc: config.logo_mode_battery,
        two_mode_logo: config.two_mode_logo,
        off_on_display_off: config.off_on_display_off,
    };

    let device = Arc::new(Mutex::new(None));
    let lighting_snapshot = Arc::new(Mutex::new(initial_snapshot));
    let shared_config = Arc::new(Mutex::new((config.clone(), false)));
    let live_rpms = Arc::new(Mutex::new((None, None)));

    let mut boot_app = BladeApp {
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
        last_telemetry_poll: now,
        razer_conflict_detected: check_razer_processes_running(),
        needs_bottom_right_snap: false,
        focus_on_first_frame: false,
        osd_ready: false,
    };

    boot_app.connect_device(first_run_ever);

    if let Some(saved_hz) = boot_app.config.refresh_rate_hz {
        let needs_hz_apply = boot_app
            .display_info
            .as_ref()
            .map(|info| info.current_hz != saved_hz && info.available_hz.contains(&saved_hz))
            .unwrap_or(false);
        if needs_hz_apply {
            let _ = display::set_refresh_rate(saved_hz);
        }
    }

    boot_app.apply_power_and_fans();
    boot_app.apply_lighting();
    boot_app.apply_fn_primary_mode();
    boot_app.save_config();

    let _ = set_windows_startup(boot_app.config.apply_on_startup);
    if let Ok(mut sc) = shared_config.lock() {
        sc.0 = boot_app.config.clone();
        sc.1 = false;
    }
    if let Ok(mut rpms) = live_rpms.lock() {
        *rpms = (boot_app.fan1_live_rpm, boot_app.fan2_live_rpm);
    }
    let init_status = Arc::new(Mutex::new((
        boot_app.firmware,
        boot_app.device_mode,
        boot_app.status_msg.clone(),
        boot_app.status_is_err,
    )));

    osd::start();

    let bg_device = Arc::clone(&device);
    let bg_snap = Arc::clone(&lighting_snapshot);
    let bg_cfg = Arc::clone(&shared_config);
    let bg_rpms = Arc::clone(&live_rpms);
    let _ = effects_io::now_secs();
    let mut bg_fn_listener = fn_listener;
    std::thread::spawn(move || {
        let mut high_res_timer_on = false;
        let mut last_applied_snap_ver = bg_snap.lock().map(|s| s.version).unwrap_or(0);
        let mut last_hw_watch = Instant::now();
        let mut last_rpm_poll = Instant::now() - Duration::from_secs(5);
        let mut last_hw_brightness_poll = Instant::now() - Duration::from_secs(5);
        let mut prev_fn_held = false;
        let mut last_reconnect_try = Instant::now() - Duration::from_secs(5);
        let mut last_touchpad_enabled = osd::is_precision_touchpad_enabled();
        let mut last_on_battery = is_on_battery_power();
        let mut last_resume_epoch = power_monitor::resume_epoch();
        let mut last_power_epoch = power_monitor::power_status_epoch();
        let mut lighting_turned_off_for_display = false;
        let mut settled_resting_frame_sent = false;
        let mut recommit_deadlines: [Option<Instant>; 2] = [
            Some(Instant::now() + Duration::from_millis(850)),
            Some(Instant::now() + Duration::from_millis(2400)),
        ];

        loop {
            let seen_wake = power_monitor::engine_wake_gen();
            let tick_start = Instant::now();
            let mut force_hw_recommit = false;
            let mut force_power_recommit = false;
            let mut notify_ui = false;

            // 1) Handle Tray right-click actions 24/7
            let modes: Vec<TrayAction> = tray_bg_modes
                .lock()
                .map(|mut q| q.drain(..).collect())
                .unwrap_or_default();
            for act in modes {
                match act {
                    TrayAction::SetBalanced => {
                        apply_power_mode_bg(&bg_device, &bg_cfg, PerformanceMode::Balanced);
                        notify_ui = true;
                    }
                    TrayAction::SetSilent => {
                        apply_power_mode_bg(&bg_device, &bg_cfg, PerformanceMode::Silent);
                        notify_ui = true;
                    }
                    TrayAction::SetCustom => {
                        apply_power_mode_bg(&bg_device, &bg_cfg, PerformanceMode::Custom);
                        notify_ui = true;
                    }
                    TrayAction::Quit => {
                        if let Ok(sc) = bg_cfg.lock() {
                            let _ = sc.0.save();
                        }
                        set_high_res_timer(&mut high_res_timer_on, false);
                        tray::shutdown_tray();
                        std::process::exit(0);
                    }
                }
            }

                // 2) Handle native Fn hotkeys 24/7 (<1ms wakeup via Condvar)
                for act in bg_fn_listener.poll() {
                    match act {
                        FnAction::CyclePerformanceMode => {
                            let on_batt = is_on_battery_power();
                            let next = bg_cfg
                                .lock()
                                .map(|sc| sc.0.performance_mode.next_cycle(on_batt))
                                .unwrap_or(PerformanceMode::Balanced);
                            apply_power_mode_bg(&bg_device, &bg_cfg, next);
                            notify_ui = true;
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
                                        notify_ui = true;
                                    }
                                }
                            }
                        }
                        FnAction::ToggleTouchpad => {
                            fn_keys::trigger_touchpad_toggle();
                            std::thread::sleep(Duration::from_millis(90));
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
                                let mut prev_b = val;
                                if let Ok(mut sc) = bg_cfg.lock() {
                                    prev_b = sc.0.brightness;
                                    sc.0.brightness = val;
                                    sc.1 = true;
                                    let _ = sc.0.save();
                                }
                                if let Ok(mut s) = bg_snap.lock() {
                                    s.brightness = val;
                                    // Do NOT send 0x03 0x0A back to the keyboard while Fn is physically held!
                                    // The Razer firmware already applied `val` itself; only schedule a deferred
                                    // frame push if waking from 0% into a software/animated effect.
                                    if prev_b == 0 && val > 0 && is_animated_lighting_effect(s.effect) {
                                        s.version = s.version.wrapping_add(1);
                                    }
                                }
                                notify_ui = true;
                                let pct = ((val as f32 / 255.0) * 100.0).round() as u8;
                                osd::show("Keyboard Backlight", format!("{pct}%"));
                            }
                        }
                        FnAction::StepKeyboardBrightness(delta) => {
                            let next = if let Ok(mut sc) = bg_cfg.lock() {
                                let cur = sc.0.brightness as i16;
                                let next = (cur + delta).clamp(0, 255) as u8;
                                sc.0.brightness = next;
                                sc.1 = true;
                                let _ = sc.0.save();
                                Some(next)
                            } else {
                                None
                            };
                            if let Some(next) = next {
                                if let Ok(mut s) = bg_snap.lock() {
                                    s.brightness = next;
                                    s.version = s.version.wrapping_add(1);
                                }
                                force_hw_recommit = true;
                                notify_ui = true;
                                let pct = ((next as f32 / 255.0) * 100.0).round() as u8;
                                osd::show("Keyboard Backlight", format!("{pct}%"));
                            }
                        }
                        FnAction::StepScreenBrightness(delta) => {
                            step_windows_screen_brightness(delta);
                        }
                    }
                }

                // 3) System Resume from Sleep / Modern Standby / Hibernate / Windows 11 Fast Startup
                let cur_resume = power_monitor::resume_epoch();
                if cur_resume != last_resume_epoch {
                    last_resume_epoch = cur_resume;
                    // Force fresh USB HID handle after Sleep / Hibernate / Fast Startup
                    if let Ok(mut guard) = bg_device.lock() {
                        *guard = None;
                    }
                    last_reconnect_try = Instant::now() - Duration::from_secs(5);
                    force_power_recommit = true;
                    force_hw_recommit = true;
                    recommit_deadlines = [
                        Some(Instant::now() + Duration::from_millis(850)),
                        Some(Instant::now() + Duration::from_millis(2500)),
                    ];
                }

                // 4) Instant AC <-> Battery hot-plug detection (plus delayed EC override at +750ms & +1900ms!)
                let cur_power_ep = power_monitor::power_status_epoch();
                let cur_batt = is_on_battery_power();
                if cur_batt != last_on_battery || cur_power_ep != last_power_epoch {
                    let source_flipped = cur_batt != last_on_battery;
                    last_on_battery = cur_batt;
                    last_power_epoch = cur_power_ep;
                    force_power_recommit = true;
                    force_hw_recommit = true;
                    recommit_deadlines = [
                        Some(Instant::now() + Duration::from_millis(750)),
                        Some(Instant::now() + Duration::from_millis(1900)),
                    ];
                    if source_flipped {
                        if let Ok(mut sc) = bg_cfg.lock() {
                            sc.1 = true;
                        }
                        notify_ui = true;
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

                // 5) Check scheduled delayed hardware re-commits (overrides Razer EC's delayed AC/DC & boot resets)
                let now_check = Instant::now();
                for slot in &mut recommit_deadlines {
                    if let Some(dl) = *slot {
                        if now_check >= dl {
                            *slot = None;
                            force_power_recommit = true;
                            force_hw_recommit = true;
                        }
                    }
                }

                // 6) Lightweight touchpad status check (every 2.5s while display is on)
                if power_monitor::is_display_on()
                    && last_hw_watch.elapsed() >= Duration::from_millis(2500)
                {
                    last_hw_watch = Instant::now();
                    let cur_tp = osd::is_precision_touchpad_enabled();
                    if let (Some(prev), Some(now_tp)) = (last_touchpad_enabled, cur_tp) {
                        if prev != now_tp {
                            osd::show("Touchpad", if now_tp { "Enabled" } else { "Disabled" });
                        }
                    }
                    last_touchpad_enabled = cur_tp;
                }

                // 7) Auto-reconnect Razer USB HID control interface if disconnected or invalidated by sleep
                let needs_open = bg_device.lock().map(|g| g.is_none()).unwrap_or(false);
                if needs_open && last_reconnect_try.elapsed() >= Duration::from_secs(2) {
                    last_reconnect_try = Instant::now();
                    if reconnect_blade_device_bg(&bg_device) {
                        force_power_recommit = true;
                        force_hw_recommit = true;
                    }
                }

                if force_power_recommit {
                    reapply_power_silent_bg(&bg_device, &bg_cfg);
                }

                // 8) Smart Zero-Idle-CPU Lighting Engine
                let mut actively_streaming = false;
                let mut hid_io_failed = false;
                let snap = bg_snap.lock().ok().map(|s| s.clone());
                if let Some(s) = snap {
                    let display_on = power_monitor::is_display_on();
                    let blank_for_display = s.off_on_display_off && !display_on;
                    let visible_backlight = !blank_for_display
                        && s.effect != LightingEffect::Off
                        && s.brightness > 0;

                    let wants_keys = visible_backlight
                        && (matches!(s.effect, LightingEffect::Reactive | LightingEffect::Ripple)
                            || (s.effect == LightingEffect::ChromaStudio
                                && s.profile.uses_key_reactive_or_ripple()));
                    let wants_audio = visible_backlight && s.effect == LightingEffect::AudioMeter;
                    effects_io::set_key_effects_active(wants_keys);
                    effects_io::set_audio_meter_active(wants_audio);

                    if blank_for_display {
                        if !lighting_turned_off_for_display {
                            lighting_turned_off_for_display = true;
                            if let Ok(mut guard) = bg_device.lock() {
                                if let Some(dev) = guard.as_mut() {
                                    dev.reset_custom_frame_mode();
                                    let _ = dev.set_brightness(0);
                                    let _ = dev.set_hardware_matrix_effect(
                                        LightingEffect::Off,
                                        s.rgb_color1,
                                        s.rgb_color2,
                                        s.effect_speed,
                                    );
                                    let _ = dev.set_logo_mode(LogoMode::Off);
                                }
                            }
                        }
                    } else {
                        if lighting_turned_off_for_display {
                            lighting_turned_off_for_display = false;
                            force_hw_recommit = true;
                            reapply_power_silent_bg(&bg_device, &bg_cfg);
                            recommit_deadlines[0] =
                                Some(Instant::now() + Duration::from_millis(750));
                        }

                        let snap_changed = s.version != last_applied_snap_ver;
                        let need_apply = (snap_changed || force_hw_recommit) && !fn_keys::is_fn_held();
                        let active_logo = s.active_logo(cur_batt);

                        if s.effect == LightingEffect::Off {
                            // Explicitly selected `Effect: Off` -> hardware matrix Off (0x03 0x0A [0x00])
                            if need_apply {
                                if let Ok(mut guard) = bg_device.lock() {
                                    if let Some(dev) = guard.as_mut() {
                                        dev.reset_custom_frame_mode();
                                        if dev.set_brightness(0).is_err()
                                            || dev
                                                .set_hardware_matrix_effect(
                                                    LightingEffect::Off,
                                                    s.rgb_color1,
                                                    s.rgb_color2,
                                                    s.effect_speed,
                                                )
                                                .is_err()
                                            || dev.set_logo_mode(active_logo).is_err()
                                        {
                                            hid_io_failed = true;
                                        } else {
                                            last_applied_snap_ver = s.version;
                                        }
                                    }
                                }
                            }
                        } else if !is_animated_lighting_effect(s.effect) {
                            // Hardware Native Static (`0x03 0x0A [0x06, R, G, B]`):
                            // Always keep Static loaded in EC even when brightness == 0 so hardware Fn+F11
                            // immediately lights up the keyboard instead of staying stuck in Effect::Off!
                            if need_apply {
                                if let Ok(mut guard) = bg_device.lock() {
                                    if let Some(dev) = guard.as_mut() {
                                        dev.reset_custom_frame_mode();
                                        if dev
                                            .set_hardware_matrix_effect(
                                                LightingEffect::Static,
                                                s.rgb_color1,
                                                s.rgb_color2,
                                                s.effect_speed,
                                            )
                                            .is_err()
                                            || dev.set_brightness(s.brightness).is_err()
                                            || dev.set_logo_mode(active_logo).is_err()
                                        {
                                            hid_io_failed = true;
                                        } else {
                                            last_applied_snap_ver = s.version;
                                        }
                                    }
                                }
                            }
                        } else if s.brightness == 0 {
                            // Software / ChromaStudio effect at 0% brightness: set brightness=0 without
                            // clobbering the matrix with Effect::Off, and pause 25 FPS USB streaming!
                            if need_apply {
                                if let Ok(mut guard) = bg_device.lock() {
                                    if let Some(dev) = guard.as_mut() {
                                        if dev.set_brightness(0).is_err()
                                            || dev.set_logo_mode(active_logo).is_err()
                                        {
                                            hid_io_failed = true;
                                        } else {
                                            last_applied_snap_ver = s.version;
                                        }
                                    }
                                }
                            }
                        } else if s.effect == LightingEffect::ChromaStudio
                            && !s.profile.has_animated_layer()
                        {
                            // Static per-key Chroma Studio profile: push 80-key matrix ONCE when changed/woken (0 USB spam!)
                            if need_apply {
                                let frame = s.profile.render_matrix(effects_io::now_secs());
                                if let Ok(mut guard) = bg_device.lock() {
                                    if let Some(dev) = guard.as_mut() {
                                        dev.reset_custom_frame_mode();
                                        if dev.set_brightness(s.brightness).is_err()
                                            || dev.apply_chroma_matrix(&frame).is_err()
                                            || dev.set_logo_mode(active_logo).is_err()
                                        {
                                            hid_io_failed = true;
                                        } else {
                                            last_applied_snap_ver = s.version;
                                        }
                                    }
                                }
                            }
                        } else {
                            // Animated effects: check whether effect is demand-driven (Reactive / Ripple / AudioMeter)
                            let demand_driven = matches!(
                                s.effect,
                                LightingEffect::Reactive
                                    | LightingEffect::Ripple
                                    | LightingEffect::AudioMeter
                            ) || (s.effect == LightingEffect::ChromaStudio
                                && !s.profile.has_continuous_animation()
                                && s.profile.uses_key_reactive_or_ripple());

                            if need_apply {
                                settled_resting_frame_sent = false;
                                if let Ok(mut guard) = bg_device.lock() {
                                    if let Some(dev) = guard.as_mut() {
                                        dev.reset_custom_frame_mode();
                                        if dev.set_brightness(s.brightness).is_err()
                                            || dev.set_logo_mode(active_logo).is_err()
                                        {
                                            hid_io_failed = true;
                                        } else {
                                            last_applied_snap_ver = s.version;
                                        }
                                    }
                                }
                            }

                            let demand_active = if !demand_driven {
                                true
                            } else if s.effect == LightingEffect::AudioMeter {
                                let (lvl, hold) = effects_io::get_live_audio_levels();
                                lvl > 0.005 || hold > 0.01
                            } else {
                                effects_io::has_recent_key_activity(2400)
                            };

                            let should_push_frame = if demand_active {
                                actively_streaming = true;
                                settled_resting_frame_sent = false;
                                true
                            } else if !settled_resting_frame_sent {
                                actively_streaming = false;
                                true
                            } else {
                                actively_streaming = false;
                                false
                            };

                            if should_push_frame && !hid_io_failed {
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
                                        if dev.apply_chroma_matrix(&frame).is_err() {
                                            hid_io_failed = true;
                                        } else if !demand_active {
                                            settled_resting_frame_sent = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if hid_io_failed {
                    if let Ok(mut guard) = bg_device.lock() {
                        *guard = None;
                    }
                }

                // Enable 1ms Windows kernel timer ONLY while actively streaming 25 FPS lighting!
                set_high_res_timer(&mut high_res_timer_on, actively_streaming);

                // 9) Poll live fan RPM & hardware keyboard brightness
                let ui_awake = tray::is_window_visible()
                    && power_monitor::is_display_on()
                    && power_monitor::is_session_unlocked();
                let fn_held_now = fn_keys::is_fn_held();
                let fn_just_released = prev_fn_held && !fn_held_now;
                prev_fn_held = fn_held_now;

                let should_poll_rpm =
                    ui_awake && last_rpm_poll.elapsed() >= Duration::from_millis(2500);
                let should_poll_hw_brightness = !lighting_turned_off_for_display
                    && power_monitor::is_display_on()
                    && (fn_just_released
                        || (fn_held_now
                            && last_hw_brightness_poll.elapsed() >= Duration::from_millis(120))
                        || should_poll_rpm);

                if should_poll_rpm || should_poll_hw_brightness {
                    if should_poll_rpm {
                        last_rpm_poll = Instant::now();
                    }
                    if should_poll_hw_brightness {
                        last_hw_brightness_poll = Instant::now();
                    }
                    let mut synced_hw_b: Option<u8> = None;
                    if let Ok(mut guard) = bg_device.lock() {
                        if let Some(dev) = guard.as_mut() {
                            if should_poll_rpm {
                                let f1 = dev.get_live_fan_rpm(1).ok();
                                let f2 = dev.get_live_fan_rpm(2).ok();
                                if let Ok(mut rpms) = bg_rpms.lock() {
                                    if *rpms != (f1, f2) {
                                        *rpms = (f1, f2);
                                        notify_ui = true;
                                    }
                                }
                            }
                            if should_poll_hw_brightness {
                                if let Ok(hw_b) = dev.get_brightness() {
                                    synced_hw_b = Some(hw_b);
                                }
                            }
                        }
                    }

                    if let Some(hw_b) = synced_hw_b {
                        let mut changed_from: Option<u8> = None;
                        if let Ok(mut sc) = bg_cfg.lock() {
                            if sc.0.brightness != hw_b {
                                changed_from = Some(sc.0.brightness);
                                sc.0.brightness = hw_b;
                                sc.1 = true;
                                let _ = sc.0.save();
                            }
                        }
                        if let Some(prev_b) = changed_from {
                            if let Ok(mut s) = bg_snap.lock() {
                                s.brightness = hw_b;
                                if prev_b == 0
                                    && hw_b > 0
                                    && is_animated_lighting_effect(s.effect)
                                {
                                    s.version = s.version.wrapping_add(1);
                                }
                            }
                            notify_ui = true;
                            let pct = ((hw_b as f32 / 255.0) * 100.0).round() as u8;
                            osd::show("Keyboard Backlight", format!("{pct}%"));
                        }
                    }
                }

                if notify_ui && ui_awake {
                    tray::request_ui_repaint_if_visible();
                }

                // 10) Adaptive Condvar wait: 40ms (25 FPS) ONLY during active animation;
                // 120ms ONLY while Fn is physically held down; deep 5s sleep in tray!
                let mut wait_dur = if actively_streaming {
                    Duration::from_millis(40).saturating_sub(tick_start.elapsed())
                } else if fn_held_now {
                    Duration::from_millis(120)
                } else if !power_monitor::is_display_on() {
                    Duration::from_secs(10)
                } else if ui_awake {
                    Duration::from_millis(2500)
                } else {
                    Duration::from_secs(5)
                };

                let now_after = Instant::now();
                for dl in recommit_deadlines.iter().flatten() {
                    let rem = dl.saturating_duration_since(now_after);
                    if rem < wait_dur {
                        wait_dur = rem;
                    }
                }

                power_monitor::wait_engine_since(seen_wake, wait_dur);
            }
        });

    SharedCore {
        device,
        lighting_snapshot,
        shared_config,
        live_rpms,
        init_status,
    }
}

impl BladeApp {
    fn from_core(cc: &eframe::CreationContext<'_>, core: SharedCore) -> Self {
        apply_ghelper_theme(&cc.egui_ctx);
        tray::set_active_egui_ctx(Some(cc.egui_ctx.clone()));

        let config = core
            .shared_config
            .lock()
            .map(|sc| sc.0.clone())
            .unwrap_or_else(|_| AppConfig::load());
        let (fan1_live_rpm, fan2_live_rpm) =
            core.live_rpms.lock().map(|r| *r).unwrap_or((None, None));
        let (firmware, device_mode, status_msg, status_is_err) = core
            .init_status
            .lock()
            .map(|s| s.clone())
            .unwrap_or((None, None, "Ready".to_string(), false));

        let mut key_selection = [[false; MATRIX_COLS]; MATRIX_ROWS];
        for k in BLADE_15_KEYS {
            key_selection[k.dev_row][k.dev_col] = true;
        }

        Self {
            device: core.device,
            lighting_snapshot: core.lighting_snapshot,
            shared_config: core.shared_config,
            live_rpms: core.live_rpms,
            firmware,
            device_mode,
            on_battery: is_on_battery_power(),
            config,
            display_info: display::get_display_info().ok(),
            fan1_live_rpm,
            fan2_live_rpm,
            show_fans_power_drawer: false,
            show_chroma_studio_drawer: false,
            show_fn_hotkeys_drawer: false,
            studio_tool: StudioTool::Select,
            brush_color: [68, 214, 44],
            key_selection,
            selected_layer_idx: 0,
            status_msg,
            status_is_err,
            last_telemetry_poll: Instant::now(),
            razer_conflict_detected: check_razer_processes_running(),
            needs_bottom_right_snap: true,
            focus_on_first_frame: true,
            osd_ready: true,
        }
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
        if let Ok(mut snap) = self.lighting_snapshot.lock() {
            snap.version = snap.version.wrapping_add(1);
            snap.effect = self.config.lighting_effect;
            snap.profile = self.config.chroma_profiles[p_idx].clone();
            snap.rgb_color1 = self.config.rgb_color1;
            snap.rgb_color2 = self.config.rgb_color2;
            snap.effect_speed = self.config.effect_speed;
            snap.brightness = self.config.brightness;
            snap.logo_mode_ac = self.config.logo_mode;
            snap.logo_mode_dc = self.config.logo_mode_battery;
            snap.two_mode_logo = self.config.two_mode_logo;
            snap.off_on_display_off = self.config.off_on_display_off;
        }
        power_monitor::wake_engine();
    }

    fn current_logo_mode(&self) -> LogoMode {
        self.config.logo_for_power(self.on_battery)
    }

    fn save_config(&self) {
        let _ = self.config.save();
        if let Ok(mut sc) = self.shared_config.lock() {
            sc.0 = self.config.clone();
        }
    }

    fn quit_cleanly(&mut self) -> ! {
        self.save_config();
        tray::shutdown_tray();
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
                        self.config.brightness = b;
                    }
                    if let Ok(logo) = dev.get_logo_mode() {
                        if self.on_battery && self.config.two_mode_logo {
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
        let elapsed = effects_io::now_secs();
        let profile_idx = self
            .config
            .active_chroma_profile
            .min(self.config.chroma_profiles.len().saturating_sub(1));
        let brightness = self.config.brightness;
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

            dev.reset_custom_frame_mode();
            if effect == LightingEffect::Off {
                dev.set_brightness(0)?;
                dev.set_hardware_matrix_effect(LightingEffect::Off, c1, c2, spd)?;
            } else if effect == LightingEffect::Static {
                // Keep hardware Static loaded even at brightness == 0 so Fn + F11 works natively!
                dev.set_hardware_matrix_effect(LightingEffect::Static, c1, c2, spd)?;
                dev.set_brightness(brightness)?;
            } else if brightness == 0 {
                dev.set_brightness(0)?;
            } else if effect == LightingEffect::ChromaStudio {
                let studio_matrix =
                    self.config.chroma_profiles[profile_idx].render_matrix(elapsed);
                dev.set_brightness(brightness)?;
                dev.apply_chroma_matrix(&studio_matrix)?;
            } else {
                let matrix = render_quick_effect_matrix(effect, elapsed, spd, c1, c2);
                dev.set_brightness(brightness)?;
                dev.apply_chroma_matrix(&matrix)?;
            }

            dev.set_logo_mode(logo_mode)?;
            Ok(())
        })();

        self.sync_lighting_snapshot();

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
}

impl eframe::App for BladeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Early exit if minimized to taskbar (`—`): zero UI work, zero request_repaint!
        let is_min = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        tray::set_window_visible(!is_min);
        if is_min {
            return;
        }

        // Note: clicking `✕` is NOT canceled with `CancelClose`!
        // Instead, `eframe::run_native` (`run_and_return: true`) cleanly destroys the OpenGL window
        // and parks the main thread inside `WaitForSingleObject` at 0.000% CPU until reopened from tray!
        if ctx.input(|i| i.viewport().close_requested()) {
            tray::set_window_visible(false);
            return;
        }

        self.sync_from_background();

        if self.needs_bottom_right_snap && snap_window_to_bottom_right(ctx) {
            self.needs_bottom_right_snap = false;
        }
        if self.focus_on_first_frame && !self.needs_bottom_right_snap {
            self.focus_on_first_frame = false;
            tray::show_window_native(WINDOW_TITLE);
        }

        if let Ok(rpms) = self.live_rpms.lock() {
            self.fan1_live_rpm = rpms.0;
            self.fan2_live_rpm = rpms.1;
        }
        if self.last_telemetry_poll.elapsed() >= Duration::from_secs(2) {
            self.last_telemetry_poll = Instant::now();
            self.on_battery = is_on_battery_power();
            self.display_info = display::get_display_info().ok();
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

    /// CARD 2: G-Helper Internal Laptop Screen (`60Hz | 240Hz`, strictly built-in eDP panel only!)
    fn ui_ghelper_screen_card(
        &mut self,
        ui: &mut egui::Ui,
        green: egui::Color32,
        muted: egui::Color32,
    ) {
        let title = if let Some(ref info) = self.display_info {
            format!(
                "Laptop Screen: {}×{} @ {} Hz   [Fn + R]",
                info.width, info.height, info.current_hz
            )
        } else {
            "Laptop Screen (External Display Mode)".to_string()
        };

        ghelper_card(ui, &title, |ui| {
            if let Some(info) = self.display_info.clone() {
                let inner_w = ui.available_width().max(240.0);
                let gap = 6.0_f32;
                let n = info.available_hz.len();
                let count = n.max(1) as f32;
                let tile_w = (inner_w - gap * (count - 1.0)) / count;

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for hz in info.available_hz {
                        let active = info.current_hz == hz;
                        let lbl = if n <= 2 {
                            if hz <= 60 {
                                format!("{hz} Hz (Battery Saver)")
                            } else {
                                format!("{hz} Hz (Max Refresh)")
                            }
                        } else {
                            format!("{hz} Hz")
                        };
                        if ghelper_tile_button(
                            ui,
                            &lbl,
                            active,
                            true,
                            egui::vec2(tile_w, 30.0),
                            green,
                        )
                        .clicked()
                        {
                            match display::set_refresh_rate(hz) {
                                Ok(()) => {
                                    self.config.refresh_rate_hz = Some(hz);
                                    self.save_config();
                                    self.display_info = display::get_display_info().ok();
                                    self.set_ok(format!("Laptop Screen: {hz} Hz"));
                                    osd::show("Refresh Rate", format!("{hz} Hz"));
                                }
                                Err(e) => self.set_err(e),
                            }
                        }
                    }
                });
            } else {
                ui.label(
                    egui::RichText::new(
                        "Вбудований екран ноутбука вимкнено (зовнішній монітор не чіпаємо).",
                    )
                    .size(11.5)
                    .color(muted),
                );
            }
        });
    }

    /// CARD 3: G-Helper Laptop Backlight, Unified Brightness, Dual AC/Battery Lid Logo & Chroma Studio
    fn ui_ghelper_backlight_card(
        &mut self,
        ui: &mut egui::Ui,
        green: egui::Color32,
        blue: egui::Color32,
        muted: egui::Color32,
    ) {
        let b_val = self.config.brightness;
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

                // Unified Brightness row: 4 equal preset tiles [Off | 33% | 66% | 100%]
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
                            self.config.brightness = raw;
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
                        egui::Slider::new(&mut self.config.brightness, 0..=255).show_value(false),
                    );
                    if slider.drag_stopped() || slider.lost_focus() {
                        changed = true;
                    } else if slider.changed() {
                        let live_b = self.config.brightness;
                        self.sync_lighting_snapshot();
                        if let Ok(mut sc) = self.shared_config.lock() {
                            sc.0.brightness = live_b;
                        }
                        if let Ok(mut guard) = self.device.lock() {
                            if let Some(dev) = guard.as_mut() {
                                let _ = dev.set_brightness(live_b);
                            }
                        }
                    }
                });

                ui.add_space(6.0);

                // Dual-mode Lid Logo controls: separate AC & Battery (DC) rows
                self.config.two_mode_logo = true;
                let logo_lbl_w = 88.0_f32;
                let logo_tile_w = ((inner_w - logo_lbl_w - gap * 3.0) / 3.0).max(52.0);

                // Row 1: Lid Logo on AC Power
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    let ac_tag = if !self.on_battery {
                        "Logo (AC) ●"
                    } else {
                        "Logo (AC):"
                    };
                    ui.allocate_ui(egui::vec2(logo_lbl_w, 26.0), |ui| {
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(ac_tag)
                                    .size(11.5)
                                    .color(if !self.on_battery { green } else { muted }),
                            );
                        });
                    });
                    for (m, lbl) in [
                        (LogoMode::Off, "Off"),
                        (LogoMode::Static, "Static"),
                        (LogoMode::Breathing, "Breathing"),
                    ] {
                        if ghelper_tile_button(
                            ui,
                            lbl,
                            self.config.logo_mode == m,
                            true,
                            egui::vec2(logo_tile_w, 26.0),
                            green,
                        )
                        .clicked()
                        {
                            self.config.logo_mode = m;
                            changed = true;
                        }
                    }
                });

                ui.add_space(4.0);

                // Row 2: Lid Logo on Battery (DC)
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    let dc_tag = if self.on_battery {
                        "Logo (Batt) ●"
                    } else {
                        "Logo (Batt):"
                    };
                    ui.allocate_ui(egui::vec2(logo_lbl_w, 26.0), |ui| {
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(dc_tag)
                                    .size(11.5)
                                    .color(if self.on_battery { green } else { muted }),
                            );
                        });
                    });
                    for (m, lbl) in [
                        (LogoMode::Off, "Off"),
                        (LogoMode::Static, "Static"),
                        (LogoMode::Breathing, "Breathing"),
                    ] {
                        if ghelper_tile_button(
                            ui,
                            lbl,
                            self.config.logo_mode_battery == m,
                            true,
                            egui::vec2(logo_tile_w, 26.0),
                            green,
                        )
                        .clicked()
                        {
                            self.config.logo_mode_battery = m;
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
                if self.config.chroma_profiles[p_idx].has_animated_layer() {
                    ui.ctx().request_repaint_after(Duration::from_millis(40));
                }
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

/// Zero-subprocess native Win32 Toolhelp32 process check (<0.2 ms, never spawns `tasklist.exe`).
fn check_razer_processes_running() -> bool {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: isize = -1;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
        fn Process32FirstW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h_object: isize) -> i32;
    }

    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap == 0 {
            return false;
        }
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;

        let mut found = false;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry
                    .sz_exe_file
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.sz_exe_file.len());
                let name = String::from_utf16_lossy(&entry.sz_exe_file[..len]);
                if name.eq_ignore_ascii_case("RazerAppEngine.exe")
                    || name.eq_ignore_ascii_case("razerwdl.exe")
                {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        found
    }
}

fn reconnect_blade_device_bg(device: &Arc<Mutex<Option<BladeDevice>>>) -> bool {
    let conflict = check_razer_processes_running();
    match BladeDevice::open() {
        Ok(mut dev) => {
            if !conflict {
                if let Ok((m, _)) = dev.get_device_mode() {
                    if m != 0x00 {
                        let _ = dev.set_device_mode(0x00, 0x00);
                    }
                }
            }
            if let Ok(mut guard) = device.lock() {
                *guard = Some(dev);
            }
            true
        }
        Err(_) => false,
    }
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

/// Dynamically toggles Windows 1ms kernel timer ONLY while 25 FPS animation is actively streaming.
fn set_high_res_timer(currently_on: &mut bool, want_on: bool) {
    #[link(name = "winmm")]
    extern "system" {
        fn timeBeginPeriod(u_period: u32) -> u32;
        fn timeEndPeriod(u_period: u32) -> u32;
    }
    if want_on && !*currently_on {
        unsafe {
            let _ = timeBeginPeriod(1);
        }
        *currently_on = true;
    } else if !want_on && *currently_on {
        unsafe {
            let _ = timeEndPeriod(1);
        }
        *currently_on = false;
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

/// Zero-subprocess native Win32 laptop panel brightness adjustment via `\\.\LCD` (`ntddvdeo.h` IOCTL, <0.3 ms!).
fn step_windows_screen_brightness(delta: i16) {
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const OPEN_EXISTING: u32 = 3;
    const INVALID_HANDLE_VALUE: isize = -1;

    const IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS: u32 = 0x0023_0494;
    const IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS: u32 = 0x0023_0498;
    const IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS: u32 = 0x0023_049C;

    #[repr(C)]
    struct DisplayBrightness {
        uc_display_policy: u8,
        uc_ac_brightness: u8,
        uc_dc_brightness: u8,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const core::ffi::c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: isize,
        ) -> isize;
        fn DeviceIoControl(
            h_device: isize,
            dw_io_control_code: u32,
            lp_in_buffer: *const core::ffi::c_void,
            n_in_buffer_size: u32,
            lp_out_buffer: *mut core::ffi::c_void,
            n_out_buffer_size: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut core::ffi::c_void,
        ) -> i32;
        fn CloseHandle(h_object: isize) -> i32;
    }

    let path: Vec<u16> = "\\\\.\\LCD\0".encode_utf16().collect();
    unsafe {
        let h = CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            0,
        );
        if h == INVALID_HANDLE_VALUE || h == 0 {
            return;
        }

        let mut cur = DisplayBrightness {
            uc_display_policy: 0,
            uc_ac_brightness: 50,
            uc_dc_brightness: 50,
        };
        let mut bytes: u32 = 0;
        let ok_q = DeviceIoControl(
            h,
            IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            std::ptr::null(),
            0,
            &mut cur as *mut DisplayBrightness as *mut core::ffi::c_void,
            std::mem::size_of::<DisplayBrightness>() as u32,
            &mut bytes,
            std::ptr::null_mut(),
        );

        if ok_q != 0 {
            let active_val = if is_on_battery_power() {
                cur.uc_dc_brightness
            } else {
                cur.uc_ac_brightness
            };
            let mut target = (active_val as i16 + delta).clamp(0, 100) as u8;

            // Snap to closest supported panel level if driver reports supported table
            let mut levels = [0u8; 256];
            let mut lvl_bytes: u32 = 0;
            if DeviceIoControl(
                h,
                IOCTL_VIDEO_QUERY_SUPPORTED_BRIGHTNESS,
                std::ptr::null(),
                0,
                levels.as_mut_ptr() as *mut core::ffi::c_void,
                levels.len() as u32,
                &mut lvl_bytes,
                std::ptr::null_mut(),
            ) != 0
                && lvl_bytes > 0
            {
                let valid = &levels[..(lvl_bytes as usize).min(levels.len())];
                if let Some(&best) = valid
                    .iter()
                    .min_by_key(|&&v| (v as i16 - target as i16).abs())
                {
                    target = best;
                }
            }

            let req = DisplayBrightness {
                uc_display_policy: 0x03, // DISPLAYPOLICY_BOTH
                uc_ac_brightness: target,
                uc_dc_brightness: target,
            };
            if DeviceIoControl(
                h,
                IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
                &req as *const DisplayBrightness as *const core::ffi::c_void,
                std::mem::size_of::<DisplayBrightness>() as u32,
                std::ptr::null_mut(),
                0,
                &mut bytes,
                std::ptr::null_mut(),
            ) != 0
            {
                osd::show("Screen Brightness", format!("{target}%"));
            }
        }

        CloseHandle(h);
    }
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
        // Primary instance is already running in the tray -> signal it to open its UI window and exit!
        tray::signal_show_window_event();
        tray::show_window_native(WINDOW_TITLE);
        return Ok(());
    };

    let start_minimized = std::env::args().any(|a| a == "--minimized");
    let show_event = tray::create_show_window_event(!start_minimized);
    let core = init_core_engine();

    loop {
        // Park main thread inside Win32 WaitForSingleObject(..., INFINITE) at 0.000% CPU (no OpenGL, no winit!)
        // until opened at launch, double-clicked in tray, or woken by launching blade-ctl.exe again.
        tray::wait_for_show_window_event(show_event);

        let (icon_rgba, icon_w, icon_h) = tray::generate_icon_rgba();
        let mut viewport = egui::ViewportBuilder::default()
            .with_inner_size([420.0, 445.0])
            .with_min_inner_size([380.0, 360.0])
            .with_title(WINDOW_TITLE)
            .with_icon(Arc::new(egui::IconData {
                rgba: icon_rgba,
                width: icon_w,
                height: icon_h,
            }));

        if let Some(pos) = initial_bottom_right_pos(420.0, 445.0) {
            viewport = viewport.with_position(pos);
        }

        let options = eframe::NativeOptions {
            viewport,
            persist_window: false,
            run_and_return: true,
            ..Default::default()
        };

        let core_for_ui = core.clone();
        tray::set_window_open(true);
        tray::set_window_visible(true);
        power_monitor::wake_engine();

        let _ = eframe::run_native(
            "Blade Control",
            options,
            Box::new(move |cc| Ok(Box::new(BladeApp::from_core(cc, core_for_ui)))),
        );

        // Window was closed with `✕` -> OpenGL surface & HWND are completely destroyed!
        tray::set_active_egui_ctx(None);
        tray::set_window_visible(false);
        tray::set_window_open(false);
    }
}
