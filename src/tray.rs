use crate::hid_battery::PollSnapshot;
use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HBITMAP,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
    REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, ShellExecuteW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    HICON, ICONINFO, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, PostMessageW,
    SetForegroundWindow, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
    TrackPopupMenu, WM_APP, WM_NULL,
};

pub const WM_TRAY_ICON: u32 = WM_APP + 1;
pub const WM_POLL_DONE: u32 = WM_APP + 2;

pub const MENU_REFRESH: usize = 1001;
pub const MENU_INT_1: usize = 1011;
pub const MENU_INT_5: usize = 1012;
pub const MENU_INT_10: usize = 1013;
pub const MENU_INT_15: usize = 1014;
pub const MENU_INT_30: usize = 1015;
pub const MENU_AUTOSTART: usize = 1020;
pub const MENU_THR_10: usize = 1031;
pub const MENU_THR_15: usize = 1032;
pub const MENU_THR_20: usize = 1033;
pub const MENU_THR_30: usize = 1034;
pub const MENU_EXIT: usize = 1099;

/// (минуты, id пункта меню) — единый источник для меню и обработчика команд.
pub const INTERVAL_OPTIONS: [(u32, usize); 5] = [
    (1, MENU_INT_1),
    (5, MENU_INT_5),
    (10, MENU_INT_10),
    (15, MENU_INT_15),
    (30, MENU_INT_30),
];

pub const DEFAULT_LOW_THRESHOLD: u8 = 20;

/// (порог заряда в %, id пункта меню) — единый источник для меню и обработчика команд.
pub const THRESHOLD_OPTIONS: [(u8, usize); 4] = [
    (10, MENU_THR_10),
    (15, MENU_THR_15),
    (20, MENU_THR_20),
    (30, MENU_THR_30),
];

/// Приводит сохранённое значение к допустимому порогу, иначе значение по умолчанию.
pub fn normalize_threshold(raw: Option<u32>) -> u8 {
    raw.and_then(|v| u8::try_from(v).ok())
        .filter(|v| THRESHOLD_OPTIONS.iter().any(|(pct, _)| pct == v))
        .unwrap_or(DEFAULT_LOW_THRESHOLD)
}

const TRAY_UID: u32 = 1;
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APP_VALUE_NAME: PCWSTR = w!("DeviceBatteryMonitor");
const SETTINGS_KEY: PCWSTR = w!("Software\\DeviceBatteryMonitor");
const INTERVAL_VALUE_NAME: PCWSTR = w!("PollIntervalMinutes");
const THRESHOLD_VALUE_NAME: PCWSTR = w!("LowBatteryThresholdPercent");

pub struct TrayIcon {
    hwnd: HWND,
    hicon: HICON,
    last_tip: String,
}

impl TrayIcon {
    pub fn new(hwnd: HWND) -> Result<Self, String> {
        let hicon = create_battery_icon(None)?;
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: hicon,
            ..Default::default()
        };
        let initial_tip = "DeviceBatteryMonitor — опрос...".to_string();
        write_wide_buf(&mut nid.szTip, &initial_tip);
        unsafe {
            if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                let _ = DestroyIcon(hicon);
                return Err("Shell_NotifyIconW(NIM_ADD) failed".into());
            }
        }
        Ok(Self {
            hwnd,
            hicon,
            last_tip: initial_tip,
        })
    }

    pub fn update_snapshot(&mut self, snap: &PollSnapshot) {
        let mut tip = format!(
            "Заряд ({}):\nКлава: {}\nМышь: {}\nНаушники: {}",
            snap.updated_at, snap.keyboard.status, snap.mouse.status, snap.headset.status
        );
        for bt in snap.bluetooth_extras.iter().take(2) {
            tip.push_str(&format!("\n{}: {}", bt.label, bt.status));
        }

        let new_icon = create_battery_icon(snap.lowest_percent()).ok();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_TIP | if new_icon.is_some() { NIF_ICON } else { Default::default() },
            hIcon: new_icon.unwrap_or(self.hicon),
            ..Default::default()
        };
        self.last_tip = tip.clone();
        write_wide_buf(&mut nid.szTip, &tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            if let Some(ic) = new_icon {
                let _ = DestroyIcon(self.hicon);
                self.hicon = ic;
            }
        }
    }

    /// Повторно добавляет значок после перезапуска Explorer (сообщение TaskbarCreated):
    /// без этого после крэша/рестарта проводника значок пропадает до следующего запуска приложения.
    pub fn re_add(&mut self) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: self.hicon,
            ..Default::default()
        };
        write_wide_buf(&mut nid.szTip, &self.last_tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    pub fn notify_warning(&self, title: &str, message: &str) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_WARNING,
            ..Default::default()
        };
        write_wide_buf(&mut nid.szInfoTitle, title);
        write_wide_buf(&mut nid.szInfo, message);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn notify_low_battery(&self, message: &str) {
        self.notify_warning("Низкий заряд устройства", message);
    }

    /// Показывает меню и возвращает id выбранного пункта (TPM_RETURNCMD).
    /// Так команда обрабатывается уже после закрытия меню в обычном цикле сообщений,
    /// а не внутри модальной петли TrackPopupMenu (меньше вложенных обработчиков).
    pub fn show_context_menu_for(
        hwnd: HWND,
        snap: &PollSnapshot,
        interval_min: u32,
        low_threshold: u8,
    ) -> Option<usize> {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return None;
            };

            append_text(menu, MF_STRING | MF_GRAYED, 0, &format!("{}: {}", snap.keyboard.label, snap.keyboard.status));
            append_text(menu, MF_STRING | MF_GRAYED, 0, &format!("{}: {}", snap.mouse.label, snap.mouse.status));
            append_text(menu, MF_STRING | MF_GRAYED, 0, &format!("{}: {}", snap.headset.label, snap.headset.status));
            for bt in &snap.bluetooth_extras {
                append_text(menu, MF_STRING | MF_GRAYED, 0, &format!("{}: {}", bt.label, bt.status));
            }
            append_text(menu, MF_STRING | MF_GRAYED, 0, &format!("Обновлено: {}", snap.updated_at));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let _ = AppendMenuW(menu, MF_STRING, MENU_REFRESH, w!("Обновить сейчас"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            for (mins, id) in INTERVAL_OPTIONS {
                let flag = if interval_min == mins {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING | MF_UNCHECKED
                };
                append_text(menu, flag, id, &format!("Интервал: {mins} мин"));
            }

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            append_text(
                menu,
                MF_STRING | MF_GRAYED,
                0,
                &format!("Уведомлять при заряде ≤ {low_threshold}%"),
            );
            for (pct, id) in THRESHOLD_OPTIONS {
                let flag = if low_threshold == pct {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING | MF_UNCHECKED
                };
                append_text(menu, flag, id, &format!("Порог: {pct}%"));
            }

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let auto_flag = if is_autostart_enabled() {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING | MF_UNCHECKED
            };
            let _ = AppendMenuW(menu, auto_flag, MENU_AUTOSTART, w!("Автозапуск с Windows"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT, w!("Выход"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
                pt.x,
                pt.y,
                0,
                hwnd,
                None,
            );
            // Классический приём для трей-меню: иначе меню может не закрыться по клику вне его.
            let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            // С TPM_RETURNCMD TrackPopupMenu возвращает id пункта в том же BOOL.
            if cmd.0 != 0 { Some(cmd.0 as usize) } else { None }
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        unsafe {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_UID,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            if !self.hicon.is_invalid() {
                let _ = DestroyIcon(self.hicon);
            }
        }
    }
}

/// Открывает системные настройки Bluetooth / устройств Windows.
pub fn open_bluetooth_settings() {
    unsafe {
        ShellExecuteW(
            HWND::default(),
            w!("open"),
            w!("ms-settings:bluetooth"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

unsafe fn append_text(
    menu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
    id: usize,
    text: &str,
) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
}

fn write_wide_buf(buf: &mut [u16], text: &str) {
    buf.fill(0);
    let max_len = buf.len().saturating_sub(1);
    // Не режем суррогатную пару пополам на границе буфера.
    let mut written = 0usize;
    for src in text.encode_utf16() {
        if written >= max_len {
            break;
        }
        if (0xD800..=0xDBFF).contains(&src) && written + 1 >= max_len {
            break;
        }
        buf[written] = src;
        written += 1;
    }
}

fn battery_color(percent: Option<u8>) -> (u8, u8, u8) {
    match percent {
        None => (120, 165, 220),
        Some(p) if p > 50 => (46, 204, 113),  // green
        Some(p) if p > 20 => (241, 196, 15),  // yellow
        Some(_) => (231, 76, 60),             // red
    }
}

/// Draws a crisp 32x32 dynamic battery icon (color & fill match lowest battery %).
fn create_battery_icon(percent: Option<u8>) -> Result<HICON, String> {
    let size = 32usize;
    let mut bgra = vec![0u8; size * size * 4];

    let set_px = |buf: &mut [u8], x: usize, y: usize, r: u8, g: u8, b: u8, a: u8| {
        if x < size && y < size {
            let i = (y * size + x) * 4;
            buf[i] = b;
            buf[i + 1] = g;
            buf[i + 2] = r;
            buf[i + 3] = a;
        }
    };

    // Battery outline: x=2..26, y=8..24
    for x in 2..=26 {
        for dy in [8, 9, 23, 24] {
            set_px(&mut bgra, x, dy, 232, 236, 242, 255);
        }
    }
    for y in 8..=24 {
        for dx in [2, 3, 25, 26] {
            set_px(&mut bgra, dx, y, 232, 236, 242, 255);
        }
    }
    // Positive terminal cap: x=27..29, y=13..19
    for y in 13..=19 {
        for x in 27..=29 {
            set_px(&mut bgra, x, y, 232, 236, 242, 255);
        }
    }
    // Dark interior background
    for y in 10..=22 {
        for x in 4..=24 {
            set_px(&mut bgra, x, y, 24, 28, 34, 220);
        }
    }

    // Dynamic charge bar
    let pct = percent.unwrap_or(50).min(100);
    let (r, g, b) = battery_color(percent);
    let max_bar_w = 19usize; // x = 5..=23
    let bar_w = ((pct as usize * max_bar_w) / 100).max(if pct > 0 { 2 } else { 0 });
    for y in 11..=21 {
        for x in 5..(5 + bar_w).min(24) {
            set_px(&mut bgra, x, y, r, g, b, 255);
        }
    }

    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [Default::default()],
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbm_color: HBITMAP =
            CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| format!("CreateDIBSection failed: {e}"))?;
        if bits.is_null() || hbm_color.is_invalid() {
            let _ = DeleteObject(hbm_color);
            return Err("CreateDIBSection returned no bits".into());
        }
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());

        let mask_bytes = vec![0u8; (size * size) / 8];
        let hbm_mask = CreateBitmap(size as i32, size as i32, 1, 1, Some(mask_bytes.as_ptr() as _));
        if hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_color);
            return Err("CreateBitmap failed".into());
        }

        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&info).map_err(|e| format!("CreateIconIndirect failed: {e}"));
        let _ = DeleteObject(hbm_color);
        let _ = DeleteObject(hbm_mask);
        icon
    }
}

/// Сырое строковое значение автозапуска (REG_SZ/REG_EXPAND_SZ), если есть.
fn read_autostart_raw() -> Option<String> {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut dtype = 0u32;
        let mut dlen = (buf.len() * 2) as u32;
        let res = RegQueryValueExW(
            hkey,
            APP_VALUE_NAME,
            None,
            Some(&mut dtype as *mut u32 as *mut _),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut dlen),
        );
        let _ = RegCloseKey(hkey);
        if res.is_err() || !(dtype == REG_SZ.0 || dtype == REG_EXPAND_SZ.0) {
            return None;
        }
        let words = ((dlen as usize) / 2).min(buf.len());
        let end = buf[..words]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(words);
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

pub fn is_autostart_enabled() -> bool {
    let Some(raw) = read_autostart_raw() else {
        return false;
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return false;
    }
    // Значение могло остаться от старой копии exe (после переноса программы).
    // Автозапуском считаем только запись, указывающую на текущий exe.
    let Ok(exe) = std::env::current_exe() else {
        return true;
    };
    let stored = if let Some(rest) = raw.strip_prefix('"') {
        // «C:\path with spaces\DeviceBatteryMonitor.exe» — path up to the closing quote.
        match rest.find('"') {
            Some(end) => &rest[..end],
            None => rest,
        }
    } else {
        // Без кавычек путь не может содержать пробелов; дальше могут идти аргументы.
        raw.split_whitespace().next().unwrap_or(raw)
    };
    stored.eq_ignore_ascii_case(&exe.to_string_lossy())
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .map_err(|e| format!("RegCreateKeyExW failed: {e}"))?;
        // Без `?` внутри: ключ должен закрыться на всех путях (раньше current_exe
        // мог вернуть ошибку и handle ключа утекал).
        let res = if enabled {
            match std::env::current_exe() {
                Ok(exe) => {
                    let quoted = format!("\"{}\"", exe.to_string_lossy());
                    let wide: Vec<u16> =
                        quoted.encode_utf16().chain(std::iter::once(0)).collect();
                    let bytes =
                        std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                    RegSetValueExW(hkey, APP_VALUE_NAME, 0, REG_SZ, Some(bytes))
                        .ok()
                        .map_err(|e| format!("RegSetValueExW failed: {e}"))
                }
                Err(e) => Err(e.to_string()),
            }
        } else {
            RegDeleteValueW(hkey, APP_VALUE_NAME)
                .ok()
                .map_err(|e| format!("RegDeleteValueW failed: {e}"))
        };
        let _ = RegCloseKey(hkey);
        res
    }
}

/// Читает DWORD-значение из HKCU\Software\DeviceBatteryMonitor. `None`, если значения нет или оно битое.
fn load_dword(value_name: PCWSTR) -> Option<u32> {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, SETTINGS_KEY, 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut value = 0u32;
        let mut dtype = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let res = RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut dtype as *mut u32 as *mut _),
            Some(&mut value as *mut u32 as *mut u8),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if res.is_ok() && dtype == REG_DWORD.0 && size == std::mem::size_of::<u32>() as u32 {
            Some(value)
        } else {
            None
        }
    }
}

fn save_dword(value_name: PCWSTR, value: u32) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            SETTINGS_KEY,
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .map_err(|e| format!("RegCreateKeyExW failed: {e}"))?;
        let bytes = value.to_ne_bytes();
        let res = RegSetValueExW(hkey, value_name, 0, REG_DWORD, Some(&bytes))
            .ok()
            .map_err(|e| format!("RegSetValueExW failed: {e}"));
        let _ = RegCloseKey(hkey);
        res
    }
}

/// Читает сохранённый интервал опроса из HKCU. `None`, если значения нет или оно битое.
pub fn load_interval_minutes() -> Option<u32> {
    load_dword(INTERVAL_VALUE_NAME)
}

pub fn save_interval_minutes(minutes: u32) -> Result<(), String> {
    save_dword(INTERVAL_VALUE_NAME, minutes)
}

/// Читает сохранённый порог уведомления о низком заряде (%). `None`, если значения нет.
pub fn load_low_threshold() -> Option<u32> {
    load_dword(THRESHOLD_VALUE_NAME)
}

pub fn save_low_threshold(percent: u8) -> Result<(), String> {
    save_dword(THRESHOLD_VALUE_NAME, percent as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_wide_buf_never_splits_surrogate_pair() {
        // Буфер на 2 символа + NUL; астральный символ занимает 2 единицы UTF-16.
        let mut buf = [7u16; 3];
        write_wide_buf(&mut buf, "a\u{1F600}b");
        assert_eq!(buf, [u16::from(b'a'), 0, 0]);
        let mut buf = [7u16; 5];
        write_wide_buf(&mut buf, "a\u{1F600}b");
        assert_eq!(buf, [u16::from(b'a'), 0xD83D, 0xDE00, u16::from(b'b'), 0]);
    }

    #[test]
    fn battery_color_thresholds() {
        assert_eq!(battery_color(None), (120, 165, 220));
        assert_eq!(battery_color(Some(100)), (46, 204, 113));
        assert_eq!(battery_color(Some(51)), (46, 204, 113));
        assert_eq!(battery_color(Some(50)), (241, 196, 15));
        assert_eq!(battery_color(Some(21)), (241, 196, 15));
        assert_eq!(battery_color(Some(20)), (231, 76, 60));
        assert_eq!(battery_color(Some(0)), (231, 76, 60));
    }

    #[test]
    fn interval_options_are_unique() {
        for (i, (mins, id)) in INTERVAL_OPTIONS.iter().enumerate() {
            assert!(*mins > 0);
            assert!(
                !INTERVAL_OPTIONS[..i].iter().any(|(m, _)| m == mins),
                "duplicate minutes {mins}"
            );
            assert!(
                !INTERVAL_OPTIONS[..i].iter().any(|(_, x)| x == id),
                "duplicate menu id {id}"
            );
        }
    }

    #[test]
    fn threshold_normalization_accepts_only_menu_values() {
        assert_eq!(normalize_threshold(None), DEFAULT_LOW_THRESHOLD);
        for (pct, _) in THRESHOLD_OPTIONS {
            assert_eq!(normalize_threshold(Some(pct as u32)), pct);
        }
        assert_eq!(normalize_threshold(Some(17)), DEFAULT_LOW_THRESHOLD);
        assert_eq!(normalize_threshold(Some(0)), DEFAULT_LOW_THRESHOLD);
        assert_eq!(normalize_threshold(Some(300)), DEFAULT_LOW_THRESHOLD);
    }

    #[test]
    fn threshold_options_are_unique() {
        for (i, (pct, id)) in THRESHOLD_OPTIONS.iter().enumerate() {
            assert!(*pct > 0 && *pct <= 100);
            assert!(
                !THRESHOLD_OPTIONS[..i].iter().any(|(p, _)| p == pct),
                "duplicate percent {pct}"
            );
            assert!(
                !THRESHOLD_OPTIONS[..i].iter().any(|(_, x)| x == id),
                "duplicate menu id {id}"
            );
        }
    }
}
