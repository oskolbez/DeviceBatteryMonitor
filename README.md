# DeviceBatteryMonitor

A lightweight native Windows tray application that monitors battery levels
for wireless HID and Bluetooth peripherals, shows the weakest battery at a
glance in the system tray, and warns you once when a device drops to a
configurable low-battery threshold.

The application has no installer and no separate UI window. It runs as a
single `DeviceBatteryMonitor.exe` with a hidden host window, a tray icon, and
a context menu. It talks directly to Windows HID and Plug-and-Play APIs — no
network access and no database are involved.

> Note: tray tooltip, menu item, and status strings in the current build are
> in Russian (for example `Клавиатура`-style labels such as `Клава`, `Мышь`,
> `Наушники`, `Обновить сейчас`, `Автозапуск с Windows`, `Выход`). All other
> behaviour is described below in English.

## Features

- **Tray battery status** — hovering the tray icon shows the last poll time
  and the status of each monitored device. The menu shows the same status
  lines (greyed out) plus any additional Bluetooth devices.
- **Dynamic tray icon** — a 32×32 battery icon whose fill reflects the
  lowest known battery percentage across all devices, coloured:
  - green when above 50%,
  - yellow when 21–50%,
  - red when 20% or below,
  - blue-grey when no percentage is known.
- **Periodic polling** — devices are polled shortly after startup and then on
  a timer. Polling runs off the message thread so the tray UI stays
  responsive, and results are deferred (not lost) while the context menu is
  open.
- **Configurable poll interval** — 1, 5, 10, 15, or 30 minutes from the tray
  menu. Default: 10 minutes.
- **Low-battery notification** — a balloon/toast warning appears once when
  the lowest known percentage reaches the selected threshold
  (10%, 15%, 20% — default — or 30%). The notification names the device with
  the lowest charge. The "already notified" flag is reset when the battery
  rises above the threshold again (for example after charging), so a later
  drop notifies again. Missing readings do not reset the flag. Changing the
  threshold resets the flag and immediately re-polls.
- **Manual refresh** — `Refresh now` in the tray menu polls immediately.
- **Autostart with Windows** — optional menu checkbox. When enabled, the
  current executable path is written (quoted) to
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
- **Settings in the registry** — the poll interval and low-battery threshold
  are stored under `HKCU\Software\DeviceBatteryMonitor`
  (`PollIntervalMinutes`, `LowBatteryThresholdPercent`). Settings are only
  applied after a successful registry write, so the menu never shows a value
  that was not persisted.
- **Single instance** — launching the program a second time does not start a
  second copy; it signals the running instance to open its tray menu.
- **Explorer restart resilience** — the tray icon is re-added when Explorer
  broadcasts `TaskbarCreated` (for example after an Explorer crash/restart).
- **Bluetooth settings shortcut** — clicking a notification balloon opens
  Windows Bluetooth settings (`ms-settings:bluetooth`).

## Supported devices

### Keyboard — K98Pro (specific HID protocol)

- Vendor/product IDs: VID `0x3151`, PID `0x5026`.
- A vendor HID endpoint (`usage_page 0xFFFF`, `usage 2`) is queried with
  Feature Report `0xF7`; byte 2 of the response is the battery percentage
  (`0–100`), and byte 4 indicates sleep state.
- When a percentage is available it is shown as `<percent>%`, or
  `<percent>% (Сон)` ("sleep") when the keyboard reports it is asleep.
- If the endpoint is present but no valid charge can be read, the status
  falls back to online via 2.4 GHz without a percentage. If the endpoint is
  absent, the keyboard is reported as not connected.

### Mouse — M-Esport / Bloody (presence only)

- Vendor/product IDs: VID `0x1956`, PID `0x3001` (wireless) /
  `0x3002` (wired).
- The 2.4 GHz dongle does not expose a standard battery percentage through
  the queried HID interface, so no percentage is shown for this mouse:
  - wired (`PID 0x3002`): reported as connected by wire / charging,
  - wireless (`PID 0x3001`): reported as online via 2.4 GHz,
  - otherwise: reported as not connected.

### Headset — Graphite 2 (Bluetooth percentage when available)

- If a Bluetooth device whose friendly name contains `graphite`
  (case-insensitive, e.g. Graphite 2 Pro Max) exposes a battery percentage
  through Windows, that real percentage is shown.
- Otherwise, a HID endpoint with VID `0x4C4A`, PID `0x4155` is reported as
  online via a 2.4 GHz radio link, without a percentage.
- Otherwise the headset is reported as not connected.

### Generic Bluetooth devices

Any present Windows PnP device that exposes the Bluetooth battery device
property

```text
DEVPKEY_BLUETOOTH_BATTERY  {104EA319-6EE2-4701-BD47-8DDBF425BBE5}, PID 2
```

with a numeric value (`BYTE` / `UINT16` / `UINT32`) of `0–100` is listed by
its friendly name with its percentage. Devices are de-duplicated by name.
The main three devices above are always shown first; other Bluetooth
devices follow. The tray tooltip lists up to two of these extra devices;
the context menu lists all of them.

## Tray behaviour

- **Hover** — tooltip with last-update time and per-device status.
- **Left-click or right-click on the tray icon** — opens the context menu:
  - status lines for keyboard, mouse, headset, and extra Bluetooth devices,
  - `Updated at` timestamp (last poll time),
  - `Refresh now`,
  - poll interval submenu items (1 / 5 / 10 / 15 / 30 min, check-marked),
  - low-battery threshold items (10 / 15 / 20 / 30%, check-marked),
  - `Start with Windows` checkbox,
  - `Exit`.
- **Clicking a low-battery balloon notification** opens Windows Bluetooth
  settings.
- **Second launch** opens the menu of the already-running instance instead
  of starting another copy.
- **Exit** is only via the tray menu. There is no main window, console, or
  taskbar button.

## Requirements

- Windows (built and tested as a 64-bit executable).
- To run a release build: just the `.exe` from the release ZIP. No separate
  runtime DLLs are required by this application (check the ZIP contents —
  it contains only files needed to run).
- To build from source: Rust with the `stable-x86_64-pc-windows-gnullvm`
  toolchain (`gnullvm` / LLVM MinGW target).

## Build

From the repository root:

```powershell
cargo +stable-x86_64-pc-windows-gnullvm build --release --offline
```

The release binary is produced at:

```text
target\release\DeviceBatteryMonitor.exe
```

Release builds use `opt-level = 3`, LTO, a single codegen unit, stripped
symbols, and `panic = "abort"` (see `Cargo.toml`).

### Tests

```powershell
cargo +stable-x86_64-pc-windows-gnullvm test --offline
```

The unit tests cover, among other things:

- low-battery notification decision logic (notify once at/below the
  threshold, reset after recharge, ignore missing readings, custom
  thresholds),
- lowest-percent / weakest-device selection across all device slots,
- tray tooltip buffer handling around UTF-16 surrogate pairs,
- tray icon colour thresholds,
- poll-interval and threshold option tables, and threshold normalisation.

## Usage

1. Extract the release ZIP (or build the project) and run
   `DeviceBatteryMonitor.exe`.
2. The battery icon appears in the system tray (it may be under the
   hidden-icons overflow chevron `^` in the taskbar — pin it there if you
   want it always visible).
3. Click the icon to open the menu: choose a poll interval, a low-battery
   threshold, and whether to start with Windows.
4. To move the app to another folder, copy the `.exe` to the new location,
   run it there, and re-enable `Start with Windows` from the menu so the
   autostart entry points at the new path. The autostart check compares the
   stored path with the currently running executable, so a stale entry left
   by an old copy is not treated as enabled.

## Privacy and data

- No network communication.
- No local database or log files are created.
- Settings and the optional autostart entry are stored only in the current
  user's registry hives described above.
- Battery state is read from Windows HID/PnP APIs at poll time and kept in
  memory only.

## Project structure

```text
Cargo.toml          package metadata, dependencies (windows, chrono), release profile
src/
  main.rs           single-instance check, hidden host window, message loop,
                    polling orchestration, low-battery notification logic
  hid_battery.rs    HID enumeration (SetupDi + HidD_*), K98Pro / mouse /
                    headset detection, generic Bluetooth battery enumeration
  tray.rs           tray icon (dynamic battery glyph), tooltip, context menu,
                    balloon notifications, registry settings & autostart
```

## Known limitations

- Windows-only, native Win32 tray application.
- The K98Pro keyboard protocol, the M-Esport mouse dongle, and the
  Graphite 2 headset detection use hard-coded VID/PID pairs (see
  *Supported devices*). Other HID devices are not queried for a percentage.
- The mouse battery percentage is not available through its 2.4 GHz dongle
  with the interfaces used here; only presence/charging state is reported.
- Bluetooth percentages depend on Windows exposing
  `DEVPKEY_BLUETOOTH_BATTERY` for the device (Bluetooth LE battery service
  or classic HFP battery reporting). If Windows does not expose it, the
  device may be listed only as present, or not listed at all.
- Tray UI strings are currently in Russian.

## License

MIT — see [LICENSE](LICENSE) (`Copyright (c) 2026 DeviceBatteryMonitor contributors`).
