# SpaceShift

Native Rust Windows app for managing a small C: drive. It scans first, shows suggestions, and only changes anything after you confirm.

## Run

Double-click `run.bat`, or:

```powershell
.\target\release\spaceshift.exe
```

## Pages

- **Overview** — free space on each drive. Pick a drive in the sidebar, or use **Manage this drive**.
- **Clean up** — caches, browser leftovers, folders, large files, and Windows items. Each row can be cleaned, moved, recycled, or deleted.
- **Duplicates** — extra copies of the same personal file. Recycle extras after you choose which copy to keep.
- **Space explorer** — every folder on the selected drive, largest first.
- **Installed apps** — sort by size and open each app's own uninstaller.
- **Startup** — disable or enable items that launch with Windows. History can undo a disable.
- **History** — undo moves, cache redirects, and startup disables.
- **Settings** — dry run, and scheduled cache cleanup that never deletes or moves.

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
- History is saved in `%APPDATA%\SpaceShift\history.json`.

Some Windows caches and hibernation need **Restart as administrator**.
