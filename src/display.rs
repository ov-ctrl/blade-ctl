use windows_sys::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplaySettingsW, CDS_UPDATEREGISTRY, DEVMODEW,
    DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, ENUM_CURRENT_SETTINGS,
};

#[derive(Debug, Clone)]
pub struct DisplayInfo {
    pub current_hz: u32,
    pub available_hz: Vec<u32>,
    pub width: u32,
    pub height: u32,
}

/// Resolves the Win32 GDI device name (e.g. `\\.\DISPLAY1`) of the **built-in internal laptop panel ONLY**.
/// External HDMI / DisplayPort / USB-C monitors are strictly ignored!
/// Returns `None` if the internal laptop screen is currently turned off (e.g. lid closed / "Second screen only").
fn find_internal_laptop_gdi_device() -> Option<[u16; 32]> {
    unsafe {
        let mut num_paths: u32 = 0;
        let mut num_modes: u32 = 0;
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes) != 0
            || num_paths == 0
        {
            return None;
        }

        let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> =
            vec![std::mem::zeroed(); num_paths as usize];
        let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> =
            vec![std::mem::zeroed(); num_modes as usize];

        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut num_paths,
            paths.as_mut_ptr(),
            &mut num_modes,
            modes.as_mut_ptr(),
            std::ptr::null_mut(),
        ) != 0
        {
            return None;
        }

        paths.truncate(num_paths as usize);

        for path in &paths {
            let tech = path.targetInfo.outputTechnology;
            let is_internal = tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
                || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
                || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
                || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED;

            if !is_internal {
                continue;
            }

            let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                viewGdiDeviceName: [0u16; 32],
            };

            if DisplayConfigGetDeviceInfo(&mut src_name.header) == 0
                && src_name.viewGdiDeviceName[0] != 0
            {
                return Some(src_name.viewGdiDeviceName);
            }
        }

        None
    }
}

pub fn get_display_info() -> Result<DisplayInfo, String> {
    let dev_name = find_internal_laptop_gdi_device()
        .ok_or_else(|| "Internal laptop display is currently inactive".to_string())?;

    unsafe {
        let mut current: DEVMODEW = std::mem::zeroed();
        current.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(dev_name.as_ptr(), ENUM_CURRENT_SETTINGS, &mut current) == 0 {
            return Err("EnumDisplaySettingsW failed for internal laptop display".to_string());
        }

        let width = current.dmPelsWidth;
        let height = current.dmPelsHeight;
        let current_hz = current.dmDisplayFrequency;

        let mut raw_rates = Vec::new();
        let mut mode_num = 0u32;
        loop {
            let mut mode: DEVMODEW = std::mem::zeroed();
            mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsW(dev_name.as_ptr(), mode_num, &mut mode) == 0 {
                break;
            }
            if mode.dmPelsWidth == width
                && mode.dmPelsHeight == height
                && mode.dmBitsPerPel == current.dmBitsPerPel
                && mode.dmDisplayFrequency >= 48
                && !raw_rates.contains(&mode.dmDisplayFrequency)
            {
                raw_rates.push(mode.dmDisplayFrequency);
            }
            mode_num += 1;
        }
        raw_rates.sort_unstable();

        // Filter out NTSC fractional duplicates (e.g. 59 when 60 exists, 239 when 240 exists) unless currently active
        let rates: Vec<u32> = raw_rates
            .iter()
            .copied()
            .filter(|&hz| hz == current_hz || !raw_rates.contains(&(hz + 1)))
            .collect();

        Ok(DisplayInfo {
            current_hz,
            available_hz: rates,
            width,
            height,
        })
    }
}

pub fn set_refresh_rate(hz: u32) -> Result<(), String> {
    let dev_name = find_internal_laptop_gdi_device()
        .ok_or_else(|| "Internal laptop display is currently inactive".to_string())?;

    unsafe {
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(dev_name.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) == 0 {
            return Err("Failed to query internal laptop display settings".to_string());
        }
        mode.dmDisplayFrequency = hz;
        mode.dmFields = DM_DISPLAYFREQUENCY;
        let res = ChangeDisplaySettingsExW(
            dev_name.as_ptr(),
            &mode,
            std::ptr::null_mut(),
            CDS_UPDATEREGISTRY,
            std::ptr::null(),
        );
        if res == DISP_CHANGE_SUCCESSFUL {
            Ok(())
        } else {
            Err(format!("ChangeDisplaySettingsExW returned error code {res}"))
        }
    }
}
