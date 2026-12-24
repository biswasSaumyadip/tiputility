# DiskWise

Native Rust Windows app for managing a small C: drive. It scans first, shows suggestions, and only changes anything after you confirm.

## Run

Double-click `run.bat`, or:

```powershell
.\target\release\diskwise.exe
```

## Pages

- **Overview** — free space on each drive, plus a read-only disk health check with the drive name, temperature, and wear when Windows reports them. Pick a drive from the sidebar icons, or use **Manage this drive**. Hover a drive icon to see its name.
- **Clean up** — caches, browser leftovers, folders, large files, and Windows items. Each row can be cleaned, moved, recycled, or deleted.
- **Duplicates** — extra copies of the same personal file. Recycle extras after you choose which copy to keep.
- **Space explorer** — every folder on the selected drive, largest first, with a treemap of the current folder. Administrator rights use a fast NTFS scan. Search finds files and folders by name.
- **Installed apps** — sort by size, see each app's own icon, and open its uninstaller. After uninstall, leftover folders are listed for review. Recycle Bin is the default. Protected folders are shown and left alone. Broken uninstall listings and orphaned install folders are listed separately. Removing a broken listing keeps a backup.
- **Recover** — Windows leftovers, old installers, empty folders, file types, WinSxS cleanup, and WSL/Docker compact.
- **Watch** — folders that grew since the last drive scan, leftover install folders, and interrupted moves.
- **Locks** — see which app has a file open. Close that app only after you confirm.
- **Browser privacy** — cookies, history, and sessions. Passwords and bookmarks stay.
- **Traces** — recent files, jump lists, clipboard, and activity history.
- **Permissions** — each app shows camera, microphone, location, and notifications together. Click an icon to cycle Enable, Ask, or Disable after you confirm. Blue is on, yellow asks first, grey is off. Notifications are Enable or Disable. History can undo a change.
- **Telemetry** — advertising ID, diagnostic data, tailored experiences, and inking and typing. Change a switch after you confirm. Diagnostic data needs administrator rights, and a Windows policy can lock it. History can undo a change.
- **Wi-Fi and USB** — saved Wi-Fi networks and USB devices this PC has seen. Passwords stay hidden. Forget a network after you confirm. History can put a forgotten network back. USB history can be removed only when the device is unplugged, and only with administrator rights.
- **Optional features** — Windows features such as WSL, Hyper-V, Sandbox, and .NET. Turn one on or off after you confirm. Changing a feature needs administrator rights, and Windows may ask for a restart. History can undo a change.
- **Reliability** — last boot, unexpected shutdowns, recent crashes, and disk errors. This page only lists them. Crash dumps stay on Recover. Reliability Monitor opens from the page.
- **Startup** — logon items, scheduled tasks, and Explorer add-ons. Disable or enable after you confirm. History can undo a disable. Winlogon stays locked.
- **Services** — disable optional services. Windows services stay protected. History can undo a disable.
- **Power and appearance** — power plans, UI effects, animations, and transparency.
- **History** — undo moves, cache redirects, startup disables, service disables, permission changes, privacy switch changes, forgotten Wi-Fi networks, and optional feature changes.
- **Settings** — dry run, scheduled cache cleanup, tray warnings, installer age, and excluded folders.

The sidebar groups these as Storage, Privacy, Performance, and System.

## Defaults

- Your files and folders go to the **Recycle Bin**. Permanent delete needs an extra confirmation.
- Caches are cleared permanently, because apps rebuild them.
- Browser cookies, history, and sessions are listed but not selected. Passwords and bookmarks are never touched.
- Duplicate extras go to the Recycle Bin.
- You can manage any fixed drive, not only C:. Moves go to another drive, under `Offloaded-from-C`. Apps are pointed at the new path so they stop writing to the original drive.
- A link can be left at the old folder. It uses no real space on C: and keeps shortcuts working.

## Safety

- Windows, Program Files, ProgramData, and profile roots cannot be moved or deleted from here.
- A move copies first, checks the copy, then removes the original. If anything fails, the original is put back.
- Locked files are skipped and listed.
- History is saved in `%APPDATA%\DiskWise\history.json`.

Some Windows caches and hibernation need **Restart as administrator**.
