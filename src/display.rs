use windows_sys::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsW, EnumDisplaySettingsW, CDS_UPDATEREGISTRY, DEVMODEW,
    DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, ENUM_CURRENT_SETTINGS,
};

#[derive(Debug, Clone)]
pub struct DisplayInfo {
    pub current_hz: u32,
    pub available_hz: Vec<u32>,
    pub width: u32,
    pub height: u32,
}

pub fn get_display_info() -> Result<DisplayInfo, String> {
    unsafe {
        let mut current: DEVMODEW = std::mem::zeroed();
        current.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut current) == 0 {
            return Err("EnumDisplaySettingsW failed for current settings".to_string());
        }

        let width = current.dmPelsWidth;
        let height = current.dmPelsHeight;
        let current_hz = current.dmDisplayFrequency;

        let mut rates = Vec::new();
        let mut mode_num = 0u32;
        loop {
            let mut mode: DEVMODEW = std::mem::zeroed();
            mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
            if EnumDisplaySettingsW(std::ptr::null(), mode_num, &mut mode) == 0 {
                break;
            }
            if mode.dmPelsWidth == width
                && mode.dmPelsHeight == height
                && mode.dmBitsPerPel == current.dmBitsPerPel
                && !rates.contains(&mode.dmDisplayFrequency)
            {
                rates.push(mode.dmDisplayFrequency);
            }
            mode_num += 1;
        }
        rates.sort_unstable();

        Ok(DisplayInfo {
            current_hz,
            available_hz: rates,
            width,
            height,
        })
    }
}

pub fn set_refresh_rate(hz: u32) -> Result<(), String> {
    unsafe {
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode) == 0 {
            return Err("Failed to query current display settings".to_string());
        }
        mode.dmDisplayFrequency = hz;
        mode.dmFields = DM_DISPLAYFREQUENCY;
        let res = ChangeDisplaySettingsW(&mode, CDS_UPDATEREGISTRY);
        if res == DISP_CHANGE_SUCCESSFUL {
            Ok(())
        } else {
            Err(format!("ChangeDisplaySettingsW returned error code {res}"))
        }
    }
}
