use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::time::Duration;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInfo, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, SetupDiGetDevicePropertyW,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature,
    HidD_GetHidGuid, HidD_GetPreparsedData, HidD_SetFeature, HidP_GetCaps, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_FriendlyName, DEVPROPKEY, DEVPROP_MASK_TYPE, DEVPROP_TYPE_BYTE,
    DEVPROP_TYPE_UINT16, DEVPROP_TYPE_UINT32, DEVPROPTYPE,
};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

/// Windows PnP property key for Bluetooth battery level: {104EA319-6EE2-4701-BD47-8DDBF425BBE5}, 2
const DEVPKEY_BLUETOOTH_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5),
    pid: 2,
};

#[derive(Debug, Clone)]
pub struct DeviceBattery {
    pub label: String,
    pub status: String,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone)]
pub struct PollSnapshot {
    pub keyboard: DeviceBattery,
    pub mouse: DeviceBattery,
    pub headset: DeviceBattery,
    pub bluetooth_extras: Vec<DeviceBattery>,
    pub updated_at: String,
}

impl PollSnapshot {
    /// Устройство с минимальным известным зарядом (нужно для понятного уведомления).
    pub fn lowest_battery_device(&self) -> Option<&DeviceBattery> {
        std::iter::once(&self.keyboard)
            .chain(std::iter::once(&self.mouse))
            .chain(std::iter::once(&self.headset))
            .chain(self.bluetooth_extras.iter())
            .filter_map(|d| d.percent.map(|p| (p, d)))
            .min_by_key(|(p, _)| *p)
            .map(|(_, d)| d)
    }

    pub fn lowest_percent(&self) -> Option<u8> {
        self.lowest_battery_device().and_then(|d| d.percent)
    }
}

struct HidEndpoint {
    path_wide: Vec<u16>,
    vid: u16,
    pid: u16,
    usage_page: u16,
    usage: u16,
    feature_len: u16,
}

fn enumerate_hid_endpoints() -> Vec<HidEndpoint> {
    let mut result = Vec::new();
    unsafe {
        let hid_guid = HidD_GetHidGuid();
        let Ok(dev_info) = SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        ) else {
            return result;
        };

        let mut index = 0u32;
        loop {
            let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, index, &mut iface_data)
                .is_err()
            {
                break;
            }
            index += 1;

            let mut required_size = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                None,
                0,
                Some(&mut required_size),
                None,
            );
            let path_offset =
                std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
            // Защищаемся от битых/неожиданных размеров: путь интерфейса короткий,
            // а required_size ниже заголовка структуры недопустим.
            if required_size == 0
                || (required_size as usize) < path_offset + 2
                || required_size > 32 * 1024
            {
                continue;
            }

            // Буфер из u16: гарантируем выравнивание для DevicePath (Vec<u8> его не гарантирует).
            let word_len = (required_size as usize).div_ceil(2);
            let mut detail_buf = vec![0u16; word_len];
            let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

            if SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                Some(detail_ptr),
                (word_len * 2) as u32,
                None,
                None,
            )
            .is_err()
            {
                continue;
            }

            let path_slice = &detail_buf[path_offset / 2..(required_size as usize) / 2];
            let nul_pos = path_slice.iter().position(|&c| c == 0).unwrap_or(path_slice.len());
            let mut path_wide = path_slice[..nul_pos].to_vec();
            path_wide.push(0);

            // Open with 0 access (metadata query only) to read VID/PID and HID caps
            let Ok(h) = CreateFileW(
                PCWSTR(path_wide.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            ) else {
                continue;
            };
            if h == INVALID_HANDLE_VALUE {
                continue;
            }

            let mut attrs = HIDD_ATTRIBUTES {
                Size: size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            let ok_attr = HidD_GetAttributes(h, &mut attrs).as_bool();

            let mut usage_page = 0u16;
            let mut usage = 0u16;
            let mut feature_len = 0u16;
            let mut ppd: PHIDP_PREPARSED_DATA = zeroed();
            if HidD_GetPreparsedData(h, &mut ppd).as_bool() {
                let mut caps: HIDP_CAPS = zeroed();
                if HidP_GetCaps(ppd, &mut caps).0 >= 0 {
                    usage_page = caps.UsagePage;
                    usage = caps.Usage;
                    feature_len = caps.FeatureReportByteLength;
                }
                let _ = HidD_FreePreparsedData(ppd);
            }

            let _ = CloseHandle(h);

            if ok_attr {
                result.push(HidEndpoint {
                    path_wide,
                    vid: attrs.VendorID,
                    pid: attrs.ProductID,
                    usage_page,
                    usage,
                    feature_len,
                });
            }
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    result
}

fn open_hid_rw(path_wide: &[u16]) -> Option<HANDLE> {
    unsafe {
        // Try read+write first, fall back to read-only if needed
        let h = CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .or_else(|_| {
            CreateFileW(
                PCWSTR(path_wide.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        })
        .ok()?;
        if h == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(h)
        }
    }
}

/// K98Pro keyboard (VID 0x3151, PID 0x5026): vendor HID usage_page 0xFFFF, usage 2, Feature Report 0xF7.
fn poll_keyboard(endpoints: &[HidEndpoint]) -> DeviceBattery {
    let mut found = false;
    for ep in endpoints {
        if ep.vid == 0x3151 && ep.pid == 0x5026 && ep.usage_page == 0xFFFF && ep.usage == 2 {
            found = true;
            if let Some(h) = open_hid_rw(&ep.path_wide) {
                let feat_len = (ep.feature_len as usize).max(65);
                let mut send_buf = vec![0u8; feat_len];
                send_buf[0] = 0x00;
                send_buf[1] = 0xF7;

                let mut recv_buf = vec![0u8; feat_len];
                recv_buf[0] = 0x00;

                let ok = unsafe {
                    let s_ok =
                        HidD_SetFeature(h, send_buf.as_ptr() as *const c_void, send_buf.len() as u32)
                            .as_bool();
                    std::thread::sleep(Duration::from_millis(45));
                    let g_ok = s_ok
                        && HidD_GetFeature(
                            h,
                            recv_buf.as_mut_ptr() as *mut c_void,
                            recv_buf.len() as u32,
                        )
                        .as_bool();
                    let _ = CloseHandle(h);
                    g_ok
                };

                if ok && recv_buf.len() >= 8 && recv_buf[2] <= 100 {
                    let bat = recv_buf[2];
                    let is_online = recv_buf[4] == 0;
                    let status = if is_online {
                        format!("{bat}%")
                    } else {
                        format!("{bat}% (Сон)")
                    };
                    return DeviceBattery {
                        label: "Клава (K98Pro)".into(),
                        status,
                        percent: Some(bat),
                    };
                }
                // Не выходим сразу: может быть ещё один подходящий интерфейс этого же устройства.
            }
        }
    }
    DeviceBattery {
        label: "Клава (K98Pro)".into(),
        status: if found {
            "В сети (2.4G)"
        } else {
            "Не подключена"
        }
        .into(),
        percent: None,
    }
}

/// M-Esport / Bloody wireless mouse (VID 0x1956, PID 0x3001 wireless / 0x3002 wired).
/// Note: 2.4G dongle does not expose a standard battery report (Feature Report 3 returns raw telemetry).
fn poll_mouse(endpoints: &[HidEndpoint]) -> DeviceBattery {
    if endpoints.iter().any(|e| e.vid == 0x1956 && e.pid == 0x3002) {
        return DeviceBattery {
            label: "Мышь (M-Esport)".into(),
            status: "По проводу (Зарядка)".into(),
            percent: None,
        };
    }

    let found_wireless = endpoints.iter().any(|e| e.vid == 0x1956 && e.pid == 0x3001);
    DeviceBattery {
        label: "Мышь (M-Esport)".into(),
        status: if found_wireless {
            "В сети (2.4G)".into()
        } else {
            "Не подключена".into()
        },
        percent: None,
    }
}

/// Enumerates any present Windows PnP device exposing DEVPKEY_BLUETOOTH_BATTERY (Bluetooth LE / Classic HFP).
fn poll_bluetooth_batteries() -> Vec<DeviceBattery> {
    let mut out = Vec::new();
    unsafe {
        let Ok(dev_info) = SetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_PRESENT) else {
            return out;
        };

        let mut idx = 0u32;
        loop {
            let mut dev_data = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInfo(dev_info, idx, &mut dev_data).is_err() {
                break;
            }
            idx += 1;

            let mut prop_type = DEVPROPTYPE(0);
            let mut bat_byte = [0u8; 4];
            let mut req = 0u32;
            let ok = SetupDiGetDevicePropertyW(
                dev_info,
                &dev_data,
                &DEVPKEY_BLUETOOTH_BATTERY,
                &mut prop_type,
                Some(&mut bat_byte),
                Some(&mut req),
                0,
            )
            .is_ok();

            // Тип свойства должен быть числовым (BYTE/UINT16/UINT32, младший байт — процент);
            // строки и прочие типы не интерпретируем как заряд. Значение >100 — битые данные.
            let base_type = prop_type.0 & DEVPROP_MASK_TYPE;
            let prop_is_numeric = base_type == DEVPROP_TYPE_BYTE.0
                || base_type == DEVPROP_TYPE_UINT16.0
                || base_type == DEVPROP_TYPE_UINT32.0;
            if ok && req >= 1 && prop_is_numeric && bat_byte[0] <= 100 {
                let pct = bat_byte[0];
                // Read friendly name (буфер из u16 — с выравниванием, размер клампим по буферу)
                let mut name_buf = vec![0u16; 256];
                let mut name_type = DEVPROPTYPE(0);
                let mut name_req = 0u32;
                let name_bytes = std::slice::from_raw_parts_mut(
                    name_buf.as_mut_ptr() as *mut u8,
                    name_buf.len() * 2,
                );
                let name = if SetupDiGetDevicePropertyW(
                    dev_info,
                    &dev_data,
                    &DEVPKEY_Device_FriendlyName,
                    &mut name_type,
                    Some(name_bytes),
                    Some(&mut name_req),
                    0,
                )
                .is_ok()
                    && name_req >= 2
                {
                    let word_count =
                        ((name_req as usize) / 2).min(name_buf.len());
                    let u16s = &name_buf[..word_count];
                    let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
                    String::from_utf16_lossy(&u16s[..end]).trim().to_string()
                } else {
                    "Bluetooth-устройство".to_string()
                };

                if !out.iter().any(|d: &DeviceBattery| d.label == name) {
                    out.push(DeviceBattery {
                        label: name,
                        status: format!("{pct}% (BT)"),
                        percent: Some(pct),
                    });
                }
            }
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    out
}

pub fn poll_all_devices() -> PollSnapshot {
    let endpoints = enumerate_hid_endpoints();
    let keyboard = poll_keyboard(&endpoints);
    let mouse = poll_mouse(&endpoints);
    let mut bt_list = poll_bluetooth_batteries();

    // If Graphite 2 Pro Max is connected via Bluetooth, show its real BT battery percentage!
    let headset = if let Some(pos) = bt_list
        .iter()
        .position(|d| d.label.to_ascii_lowercase().contains("graphite"))
    {
        let mut h = bt_list.remove(pos);
        h.label = "Наушники (Graphite 2)".into();
        h
    } else if endpoints.iter().any(|e| e.vid == 0x4C4A && e.pid == 0x4155) {
        DeviceBattery {
            label: "Наушники (Graphite 2)".into(),
            status: "В сети (2.4G радио)".into(),
            percent: None,
        }
    } else {
        DeviceBattery {
            label: "Наушники (Graphite 2)".into(),
            status: "Не подключены".into(),
            percent: None,
        }
    };

    PollSnapshot {
        keyboard,
        mouse,
        headset,
        bluetooth_extras: bt_list,
        updated_at: chrono::Local::now().format("%H:%M:%S").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(percent: Option<u8>) -> DeviceBattery {
        DeviceBattery {
            label: "dev".into(),
            status: "test".into(),
            percent,
        }
    }

    fn snapshot(
        keyboard: Option<u8>,
        mouse: Option<u8>,
        headset: Option<u8>,
        extras: &[Option<u8>],
    ) -> PollSnapshot {
        PollSnapshot {
            keyboard: device(keyboard),
            mouse: device(mouse),
            headset: device(headset),
            bluetooth_extras: extras.iter().map(|p| device(*p)).collect(),
            updated_at: "00:00:00".into(),
        }
    }

    #[test]
    fn lowest_percent_is_none_without_readings() {
        assert_eq!(snapshot(None, None, None, &[]).lowest_percent(), None);
        assert_eq!(
            snapshot(None, None, None, &[None, None]).lowest_percent(),
            None
        );
    }

    #[test]
    fn lowest_percent_picks_minimum_across_all_devices() {
        assert_eq!(
            snapshot(Some(80), Some(45), Some(70), &[]).lowest_percent(),
            Some(45)
        );
        assert_eq!(
            snapshot(None, None, Some(90), &[Some(12), Some(55)]).lowest_percent(),
            Some(12)
        );
        assert_eq!(
            snapshot(Some(100), None, None, &[Some(99)]).lowest_percent(),
            Some(99)
        );
    }

    #[test]
    fn lowest_battery_device_names_the_weakest_device() {
        let snap = snapshot(Some(80), Some(45), Some(70), &[Some(90)]);
        assert_eq!(snap.lowest_battery_device().map(|d| d.percent), Some(Some(45)));
        assert!(snapshot(None, None, None, &[])
            .lowest_battery_device()
            .is_none());
    }

    #[test]
    fn lowest_percent_ignores_missing_readings() {
        assert_eq!(
            snapshot(Some(30), None, None, &[None]).lowest_percent(),
            Some(30)
        );
    }
}
