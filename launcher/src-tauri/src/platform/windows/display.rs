use crate::displays::Screen;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW,
    ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsW,
};
use windows::core::{HSTRING, PCWSTR};

/// The current mode of a display (its GDI name), or of the primary one.
fn physical_size(device: Option<&str>) -> Option<(u32, u32)> {
    let device = device.map(HSTRING::from);
    let name = device
        .as_ref()
        .map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr()));
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: the display writes its physical pixels to the sized structure.
    let ok = unsafe { EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut mode) };
    (ok.as_bool() && mode.dmPelsWidth > 0 && mode.dmPelsHeight > 0)
        .then_some((mode.dmPelsWidth, mode.dmPelsHeight))
}

pub(crate) fn primary_display() -> Option<(u32, u32)> {
    physical_size(None)
}

/// The connected displays by number, with the ids the runtime knows them by
/// (larp-gpu's windowplace.rs).
pub(crate) fn displays() -> Vec<Screen> {
    let monitors = monitors();
    let mut all: Vec<Screen> = (0..)
        .map_while(|index| {
            let mut found = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            // SAFETY: Windows fills the sized structure.
            unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut found, 0) }
                .as_bool()
                .then_some(found)
        })
        .filter(|found| found.StateFlags.0 & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP.0 != 0)
        .filter_map(|found| {
            let device = text(&found.DeviceName);
            let (width, height) = physical_size(Some(&device))?;
            let monitor = monitors
                .iter()
                .find(|m| m.device.eq_ignore_ascii_case(&device));
            let id = monitor
                .map(|m| m.path.clone())
                .filter(|path| !path.is_empty());
            let digits = device.trim_start_matches(|c: char| !c.is_ascii_digit());
            Some(Screen {
                id: id.unwrap_or_else(|| device.clone()),
                name: monitor.map(|m| m.name.clone()).unwrap_or_default(),
                width,
                height,
                primary: found.StateFlags.0 & DISPLAY_DEVICE_PRIMARY_DEVICE.0 != 0,
                number: digits.parse().unwrap_or_default(),
                device,
            })
        })
        .collect();
    all.sort_by_key(|screen| screen.number);
    all
}

struct Monitor {
    device: String,
    path: String,
    name: String,
}

/// The monitor each GDI display name shows on.
fn monitors() -> Vec<Monitor> {
    active_paths()
        .iter()
        .filter_map(|path| {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            // SAFETY: each header holds the size of its whole request.
            let known = unsafe {
                DisplayConfigGetDeviceInfo((&raw mut source).cast()) == 0
                    && DisplayConfigGetDeviceInfo((&raw mut target).cast()) == 0
            };
            known.then(|| Monitor {
                device: text(&source.viewGdiDeviceName),
                path: text(&target.monitorDevicePath),
                name: text(&target.monitorFriendlyDeviceName).trim().to_owned(),
            })
        })
        .collect()
}

fn active_paths() -> Vec<DISPLAYCONFIG_PATH_INFO> {
    // The displays can change between asking for the sizes and the list.
    for _ in 0..3 {
        let (mut paths_len, mut modes_len) = (0, 0);
        // SAFETY: both arrays have the lengths Windows gave for the same flags.
        let status = unsafe {
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths_len, &mut modes_len)
                .is_err()
            {
                break;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); paths_len as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); modes_len as usize];
            let status = QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut paths_len,
                paths.as_mut_ptr(),
                &mut modes_len,
                modes.as_mut_ptr(),
                None,
            );
            if status.is_ok() {
                paths.truncate(paths_len as usize);
                return paths;
            }
            status
        };
        if status != ERROR_INSUFFICIENT_BUFFER {
            break;
        }
    }
    Vec::new()
}

fn text(name: &[u16]) -> String {
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..end])
}
