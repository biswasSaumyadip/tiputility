# DiskWise

DiskWise is a native Windows app, written in Rust, for managing a small C: drive. It scans first and shows what it found. Nothing changes until you confirm in the Review dialog.

Version 0.6.0. The crate name and the executable are `diskwise`.

## Requirements

- Windows
- Rust with the GNU toolchain, for building from source
- Scoop MinGW on this machine, because `run.bat` puts `C:\Users\saumy\scoop\apps\mingw-winlibs-ucrt\current\bin` first on PATH

## Run

Double-click `run.bat`. It rebuilds `target\release\diskwise.exe` when `src`, `assets`, `build.rs`, or `Cargo.toml` is newer than the exe, then starts it. If the build fails, the old exe is not started.

## Install

Build the setup exe with `build-installer.bat`. That rebuilds the release exe if needed, then writes `dist\DiskWise-Setup-0.6.0.exe`. Building the setup exe needs Inno Setup 6.

Double-click `dist\DiskWise-Setup-0.6.0.exe`. It installs DiskWise for the current user in `%LOCALAPPDATA%\Programs\DiskWise` and does not need administrator rights. Setup copies `diskwise.exe` and the icon, adds a Start Menu shortcut, offers a Desktop shortcut, and registers DiskWise in Windows uninstall listings.

If the `DiskWiseClean` scheduled task already exists, Setup points it at the installed exe. Setup does not turn scheduled cleanup on.

Uninstall from Windows Settings. Uninstall removes the program files, shortcuts, uninstall listing, and the `DiskWiseClean` task. Settings and history stay in `%APPDATA%\DiskWise`.

`install.bat` and `install.ps1` can still install without Inno Setup. `uninstall.bat` removes that script install.

## Build from source

Build and start it yourself:

```powershell
$env:CARGO_HOME = "E:\cargo-home"
$env:CARGO_TARGET_DIR = "E:\Azure-learning\c-drive-cleaner\target"
$env:PATH = "C:\Users\saumy\scoop\apps\mingw-winlibs-ucrt\current\bin;" + $env:PATH
cargo build --release
.\target\release\diskwise.exe
```

## Command line

```powershell
.\target\release\diskwise.exe --page "Installed apps"
.\target\release\diskwise.exe --scheduled-clean
```

`--page` opens one page. The name must match the page title, and letter case does not matter: Overview, Clean up, Duplicates, Space explorer, Installed apps, Startup, Recover, Watch, Locks, Browser privacy, Traces, Permissions, Telemetry, Wi-Fi and USB, Optional features, Reliability, Services, Power and appearance, History, Settings.

`--scheduled-clean` clears only the caches chosen in Settings. It never deletes, moves, or empties the Recycle Bin, and it never clears browser cookies, history, or sessions.

## Test

```powershell
cargo test
```

Some tests write to the real DiskWise data folder and to test registry keys, then remove what they added. They do not change your saved networks or optional features.

## Pages

The sidebar groups the pages as Storage, Privacy, Performance, and System. Pick a drive from the drive icons at the bottom of the sidebar. Hover an icon to see the drive name. Only fixed drives are listed.

- **Overview** — free space on each drive, plus a read-only disk health line with the drive name, temperature, and wear when Windows reports them. A drive with less than 15 GB free is marked. **Manage this drive** switches the selected drive.
- **Clean up** — caches, browser leftovers, folders, large files, and Windows items. Each row can be cleaned, moved, recycled, or deleted, depending on the item.
- **Duplicates** — extra copies of the same personal file, at least 1 MB, in Downloads, Documents, Pictures, Videos, and Desktop. You can add one more folder on the same drive. The newest copy is kept until you pick another. Recycle extras after you choose which copy to keep.
- **Space explorer** — every folder on the selected drive, largest first, with a treemap of the current folder. Administrator rights use a fast NTFS scan. Search needs at least two letters and matches file and folder names. A folder result opens that folder. A file result opens Explorer with the file selected.
- **Installed apps** — sort by size, name, or date, see each app's own icon, and open its uninstaller. **Store apps** opens Windows Settings. After uninstall, **Scan leftovers** lists leftover folders for review. **Find orphaned folders** lists install folders no app claims. Broken uninstall listings are listed separately. Removing a broken listing keeps a backup and does not delete files.
- **Recover** — Windows leftovers, old installers, empty folders, videos, ISO files, archives, installers, WinSxS cleanup, and WSL or Docker compact. Close WSL and Docker before a compact.
- **Watch** — folders that grew by more than 8 MB since the last drive scan, leftover install folders of at least 20 MB, and interrupted moves. An interrupted move can be put back or finished.
- **Locks** — see which app has a file or folder open. A folder check looks at the first 300 files. Close that app only after you confirm. Windows, Explorer, and DiskWise stay protected.
- **Browser privacy** — cookies, history, and sessions for Chrome, Edge, Brave, and Firefox. Close the browser first. Passwords and bookmarks stay.
- **Traces** — recent files, jump lists, clipboard, and activity history. Passwords and bookmarks are never touched.
- **Permissions** — each app shows camera, microphone, location, and notifications together. Click an icon to cycle Enable, Ask, or Disable after you confirm. Blue is on, yellow asks first, grey is off. Notifications are Enable or Disable. History can undo a change.
- **Telemetry** — advertising ID, diagnostic data, tailored experiences, and inking and typing. Change a switch after you confirm. Diagnostic data needs administrator rights, and a Windows policy can lock it. History can undo a change.
- **Wi-Fi and USB** — saved Wi-Fi networks and USB devices this PC has seen. Passwords stay hidden. Forget a network after you confirm. History can put a forgotten network back. USB history can be removed only when the device is unplugged, and only with administrator rights. History cannot put a USB record back.
- **Optional features** — Windows features such as WSL, Hyper-V, Sandbox, and .NET. Turn one on or off after you confirm. Changing a feature needs administrator rights, and Windows may ask for a restart. History can undo a change.
- **Reliability** — last boot, unexpected shutdowns, recent crashes, hangs, blue screens, and disk errors. This page only lists them. Crash dumps stay on Recover. **Reliability Monitor** opens the Windows tool.
- **Startup** — logon items, scheduled tasks, and Explorer add-ons. Disable or enable after you confirm. History can undo a disable. Winlogon stays locked.
- **Services** — disable optional services. The service stays installed. Windows services stay protected. History can undo a disable.
- **Power and appearance** — power plans, and Best appearance or Best performance for UI effects, animations, and transparency.
- **History** — undo moves, cache redirects, startup disables, service disables, removed uninstall listings, permission changes, privacy switch changes, forgotten Wi-Fi networks, and optional feature changes. Recycled items are restored from the Recycle Bin, not from History.
- **Settings** — dry run, scheduled cache cleanup, tray warnings, installer age, and excluded folders.

## Defaults

- Your files and folders go to the **Recycle Bin**. Permanent delete, emptying the Recycle Bin, and WinSxS cleanup need an extra confirmation.
- Caches are cleared permanently, because apps rebuild them.
- Browser cookies, history, and sessions are listed but not selected. Passwords and bookmarks are never touched.
- Duplicate extras go to the Recycle Bin.
- You can manage any fixed drive, not only C:. Moves go to another drive, under `Offloaded-from-C`. Apps are pointed at the new path so they stop writing to the original drive.
- A link is left at the old folder unless you clear that option in the Review dialog. The link uses no real space on the original drive and keeps shortcuts working.
- Old installers in Downloads are listed when they are older than 30 days. Settings can change that from 1 to 365 days.

## Scheduled cleanup and the tray

Settings can register a Windows task named `DiskWiseClean`. The task runs `diskwise.exe --scheduled-clean`.

- **Once a day** runs the cache cleanup daily.
- **When the selected drive has less than 15 GB free** adds an hourly check when daily is off. If daily is also on, the daily run still happens.
- Only the caches you tick under **Caches allowed in a scheduled run** are cleared. Browser privacy items are never scheduled.
- The last run time and result are shown on Settings.

While DiskWise is open, it checks free space every 30 seconds. If tray warnings are on and a drive has less than 15 GB free, it shows one tray balloon until that drive has enough space again.

## Dry run

**Dry run: show what would happen, change nothing** applies to cleanup jobs, scheduled cleanup, permission changes, telemetry switches, Wi-Fi and USB history, and optional features.

Dry run does not cover startup changes, service changes, removing a broken uninstall listing, closing a locking app, or repairing an interrupted move. Those still change the PC after you confirm.

## Administrator rights

The sidebar shows **Restart as administrator** when DiskWise is not elevated. Administrator rights are needed for:

- Windows caches, update leftovers, crash dumps, hibernation, and WinSxS cleanup
- The fast NTFS scan in Space explorer
- Diagnostic data
- Removing USB history
- Changing optional features
- Some system uninstall listings, startup items, Explorer add-ons, and services
- Turning location back on when Windows has turned it off for the whole PC

## Data files

DiskWise keeps its data in `%APPDATA%\DiskWise`. On first start, an old `%APPDATA%\SpaceShift` folder is renamed to that location if the new folder does not exist yet.

| File or folder | What it holds |
| --- | --- |
| `history.json` | Changes History can show or undo |
| `settings.json` | Settings, including the scheduled cache list |
| `sizes.json` | Last scan sizes used by Watch |
| `drive-C.json` | Last folder sizes for one drive. The letter matches the drive |
| `uninstall-backups` | Backups of removed uninstall listings |
| `startup-backups` | Backups of disabled startup items |
| `startup-disabled` | Startup items DiskWise disabled |
| `service-backups` | Previous start type of a disabled service |
| `wifi-backups` | Saved Wi-Fi profiles History can restore |

## Safety

- Windows, Program Files, ProgramData, profile roots, and `Offloaded-from-C` cannot be moved or deleted from here.
- A move copies first, checks the copy, then removes the original. If anything fails, the original is put back. While a move is unfinished, the original sits beside the old path with a `.diskwise-old` ending.
- Locked files are skipped and listed.
- Online-only OneDrive files are left alone, so a scan does not download them.
- Excluded folders in Settings are skipped, including everything inside them.

## What DiskWise does not do

- It has no registry cleaner.
- It never deletes, moves, empties the Recycle Bin, or turns off hibernation on a schedule.
- It never lists or exports browser passwords, bookmarks, or Wi-Fi passwords.
- It does not clear event logs or crash dumps from the Reliability page.
