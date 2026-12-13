#![cfg_attr(not(test), windows_subsystem = "windows")]

mod hid_battery;
mod tray;

use crate::hid_battery::{DeviceBattery, PollSnapshot, poll_all_devices};
use crate::tray::{
    INTERVAL_OPTIONS, MENU_AUTOSTART, MENU_EXIT, MENU_REFRESH, THRESHOLD_OPTIONS, TrayIcon,
    WM_POLL_DONE, WM_TRAY_ICON, is_autostart_enabled, load_interval_minutes, load_low_threshold,
    normalize_threshold, open_bluetooth_settings, save_interval_minutes, save_low_threshold,
    set_autostart,
};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, CloseHandle, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::NIN_BALLOONUSERCLICK;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, KillTimer, MB_ICONERROR, MB_OK, MSG,
    MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetTimer,
    SetWindowLongPtrW, TranslateMessage, WM_CLOSE, WM_COMMAND, WM_LBUTTONUP, WM_NCCREATE,
    WM_NCDESTROY, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
};

const HOST_CLASS: PCWSTR = w!("DeviceBatteryMonitorRustHost");
const POLL_TIMER_ID: usize = 1;
const DEFAULT_INTERVAL_MIN: u32 = 10;

fn show_error_message(message: &str) {
    let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            HWND::default(),
            PCWSTR(text.as_ptr()),
            w!("Device Battery Monitor"),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn initial_interval_minutes() -> u32 {
    load_interval_minutes()
        .filter(|m| INTERVAL_OPTIONS.iter().any(|(mins, _)| mins == m))
        .unwrap_or(DEFAULT_INTERVAL_MIN)
}

fn initial_low_threshold() -> u8 {
    normalize_threshold(load_low_threshold())
}

/// Чистое решение по низкому заряду: (слать уведомление, новое значение low_notified).
/// Выше порога флаг сбрасывается, чтобы после подзарядки уведомление сработало снова.
fn low_battery_decision(lowest: Option<u8>, threshold: u8, low_notified: bool) -> (bool, bool) {
    match lowest {
        Some(low) if low <= threshold => (!low_notified, true),
        Some(_) => (false, false),
        None => (false, low_notified),
    }
}

static LATEST_SNAPSHOT: Mutex<Option<PollSnapshot>> = Mutex::new(None);
/// Сообщение проводника о (пере)создании панели задач — значок трея надо добавить заново.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

struct AppState {
    hwnd: HWND,
    tray: Option<TrayIcon>,
    snapshot: PollSnapshot,
    interval_min: u32,
    low_threshold: u8,
    low_notified: bool,
    polling: Arc<AtomicBool>,
    menu_open: bool,
    deferred_poll_done: bool,
    deferred_command: Option<usize>,
}

fn empty_snapshot() -> PollSnapshot {
    PollSnapshot {
        keyboard: DeviceBattery {
            label: "Клава (K98Pro)".into(),
            status: "Опрос...".into(),
            percent: None,
        },
        mouse: DeviceBattery {
            label: "Мышь (M-Esport)".into(),
            status: "Опрос...".into(),
            percent: None,
        },
        headset: DeviceBattery {
            label: "Наушники (Graphite 2)".into(),
            status: "Опрос...".into(),
            percent: None,
        },
        bluetooth_extras: Vec::new(),
        updated_at: "--:--:--".into(),
    }
}

/// Второй запуск: просим уже работающий экземпляр показать меню (иначе понять, что он есть, негде).
fn signal_existing_instance() {
    unsafe {
        let Ok(hwnd) = FindWindowW(HOST_CLASS, PCWSTR::null()) else {
            return;
        };
        if !hwnd.is_invalid() {
            let _ = PostMessageW(
                hwnd,
                WM_TRAY_ICON,
                WPARAM(0),
                LPARAM(WM_RBUTTONUP as isize),
            );
        }
    }
}

fn main() {
    unsafe {
        let mutex = match CreateMutexW(None, false, w!("Local\\DeviceBatteryMonitorRustMutex")) {
            Ok(h) => h,
            Err(_) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    signal_existing_instance();
                } else {
                    show_error_message("Не удалось создать mutex единственного экземпляра.");
                }
                return;
            }
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(mutex);
            signal_existing_instance();
            return;
        }
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::SeqCst,
        );

        let Ok(hinst_mod) = GetModuleHandleW(None) else {
            return;
        };
        let hinst: HINSTANCE = hinst_mod.into();

        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinst,
            lpszClassName: HOST_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let state = Box::new(AppState {
            hwnd: HWND::default(),
            tray: None,
            snapshot: empty_snapshot(),
            interval_min: initial_interval_minutes(),
            low_threshold: initial_low_threshold(),
            low_notified: false,
            polling: Arc::new(AtomicBool::new(false)),
            menu_open: false,
            deferred_poll_done: false,
            deferred_command: None,
        });
        let ptr = Box::into_raw(state);

        let Ok(hwnd) = CreateWindowExW(
            Default::default(),
            HOST_CLASS,
            w!("DeviceBatteryMonitor"),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            Some(ptr as *const _),
        ) else {
            drop(Box::from_raw(ptr));
            let _ = CloseHandle(mutex);
            return;
        };

        let app = &mut *ptr;
        app.tray = match TrayIcon::new(hwnd) {
            Ok(tray) => Some(tray),
            Err(err) => {
                show_error_message(&format!("Не удалось создать значок в трее:\n{err}"));
                let _ = DestroyWindow(hwnd);
                let _ = CloseHandle(mutex);
                return;
            }
        };
        app.reset_timer();
        app.trigger_poll();

        let mut msg = MSG::default();
        loop {
            // GetMessageW: >0 — сообщение, 0 — WM_QUIT, -1 — ошибка (не крутим вечный цикл).
            if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = CloseHandle(mutex);
    }
}

impl AppState {
    fn reset_timer(&self) {
        unsafe {
            let _ = KillTimer(self.hwnd, POLL_TIMER_ID);
            let ms = self.interval_min.saturating_mul(60_000).max(60_000);
            SetTimer(self.hwnd, POLL_TIMER_ID, ms, None);
        }
    }

    fn trigger_poll(&mut self) {
        if self.polling.swap(true, Ordering::SeqCst) {
            return;
        }
        let polling = self.polling.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let snap = poll_all_devices();
            if let Ok(mut slot) = LATEST_SNAPSHOT.lock() {
                *slot = Some(snap);
            }
            let posted = unsafe {
                PostMessageW(HWND(hwnd_raw as *mut _), WM_POLL_DONE, WPARAM(0), LPARAM(0))
            };
            // Окно уже недоступно/очередь недоступна: иначе polling остался бы навсегда true
            // и все последующие опросы молча пропускались бы.
            if posted.is_err() {
                polling.store(false, Ordering::SeqCst);
            }
        });
    }

    fn on_poll_done(&mut self) {
        self.polling.store(false, Ordering::SeqCst);
        let maybe = LATEST_SNAPSHOT.lock().ok().and_then(|mut g| g.take());
        let Some(snap) = maybe else {
            return;
        };
        if let Some(ref mut tray) = self.tray {
            tray.update_snapshot(&snap);
            let lowest = snap.lowest_percent();
            let (notify, new_flag) =
                low_battery_decision(lowest, self.low_threshold, self.low_notified);
            self.low_notified = new_flag;
            if notify {
                if let Some(dev) = snap.lowest_battery_device() {
                    // Называем именно разряжающееся устройство, а не только клаву/мышь.
                    tray.notify_low_battery(&format!(
                        "{}: {} (порог {}%)",
                        dev.label, dev.status, self.low_threshold
                    ));
                }
            }
        }
        self.snapshot = snap;
    }

    fn notify_settings_error(&self, err: &str) {
        if let Some(ref tray) = self.tray {
            tray.notify_warning(
                "Device Battery Monitor",
                &format!("Не удалось сохранить настройку: {err}"),
            );
        }
    }

    fn handle_menu(&mut self, id: usize) {
        match id {
            MENU_REFRESH => self.trigger_poll(),
            MENU_AUTOSTART => {
                if let Err(err) = set_autostart(!is_autostart_enabled()) {
                    self.notify_settings_error(&err);
                }
            }
            MENU_EXIT => unsafe {
                // Отложенное закрытие: не уничтожаем окно внутри обработчика меню.
                let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            _ => {
                // Все пункты интервала опроса: (id, минуты) из общей таблицы.
                // Применяем значение только после успешной записи в реестр,
                // иначе галочка в меню врала бы до следующего запуска.
                if let Some((mins, _)) = INTERVAL_OPTIONS.iter().find(|(_, mid)| *mid == id) {
                    let mins = *mins;
                    match save_interval_minutes(mins) {
                        Ok(()) => {
                            self.interval_min = mins;
                            self.reset_timer();
                        }
                        Err(err) => self.notify_settings_error(&err),
                    }
                } else if let Some((pct, _)) = THRESHOLD_OPTIONS.iter().find(|(_, mid)| *mid == id)
                {
                    let pct = *pct;
                    match save_low_threshold(pct) {
                        Ok(()) => {
                            self.low_threshold = pct;
                            self.low_notified = false;
                            // Сразу проверяем новый порог по свежему опросу, а не через интервал.
                            self.trigger_poll();
                        }
                        Err(err) => self.notify_settings_error(&err),
                    }
                }
            }
        }
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut AppState;
        if !ptr.is_null() {
            (*ptr).hwnd = hwnd;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *ptr;

    let taskbar_created = TASKBAR_CREATED.load(Ordering::SeqCst);
    if taskbar_created != 0 && msg == taskbar_created {
        if let Some(ref mut tray) = app.tray {
            tray.re_add();
        }
        return LRESULT(0);
    }

    match msg {
        WM_TIMER => {
            // Пока открыто меню, не запускаем опрос: модальная петля меню может
            // доставить вложенные сообщения и поломать заимствования состояния.
            if wparam.0 == POLL_TIMER_ID && !app.menu_open {
                app.trigger_poll();
            }
            LRESULT(0)
        }
        WM_POLL_DONE => {
            if app.menu_open {
                app.deferred_poll_done = true;
            } else {
                app.on_poll_done();
            }
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            if app.menu_open {
                return LRESULT(0);
            }
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == NIN_BALLOONUSERCLICK {
                open_bluetooth_settings();
            } else if ev == WM_RBUTTONUP || ev == WM_LBUTTONUP {
                // Снимок и параметры клонируем/копируем: меню не держит заимствование AppState.
                let snap = app.snapshot.clone();
                let interval_min = app.interval_min;
                let low_threshold = app.low_threshold;
                app.menu_open = true;
                let cmd = TrayIcon::show_context_menu_for(
                    hwnd,
                    &snap,
                    interval_min,
                    low_threshold,
                );
                app.menu_open = false;
                if app.deferred_poll_done {
                    app.deferred_poll_done = false;
                    app.on_poll_done();
                }
                let deferred_cmd = app.deferred_command.take();
                if let Some(id) = cmd.or(deferred_cmd) {
                    app.handle_menu(id);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            if app.menu_open {
                app.deferred_command = Some(id);
            } else {
                app.handle_menu(id);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, POLL_TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            PostQuitMessage(0);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_battery_notifies_once_below_threshold() {
        // 15% при пороге 20%: первое уведомление, повторное — нет.
        assert_eq!(low_battery_decision(Some(15), 20, false), (true, true));
        assert_eq!(low_battery_decision(Some(15), 20, true), (false, true));
        // Ровно на пороге уведомляем, чуть выше — нет.
        assert_eq!(low_battery_decision(Some(20), 20, false), (true, true));
        assert_eq!(low_battery_decision(Some(21), 20, false), (false, false));
    }

    #[test]
    fn low_battery_flag_resets_after_recharge() {
        assert_eq!(low_battery_decision(Some(50), 20, true), (false, false));
        // После сброса новое падение снова уведомляет.
        assert_eq!(low_battery_decision(Some(10), 20, false), (true, true));
    }

    #[test]
    fn low_battery_ignores_missing_readings() {
        assert_eq!(low_battery_decision(None, 20, false), (false, false));
        assert_eq!(low_battery_decision(None, 20, true), (false, true));
    }

    #[test]
    fn custom_threshold_changes_decision() {
        // 25%: при пороге 30% уведомляем, при пороге 20% ещё рано.
        assert_eq!(low_battery_decision(Some(25), 30, false), (true, true));
        assert_eq!(low_battery_decision(Some(25), 20, false), (false, false));
    }
}
