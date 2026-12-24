# DiskWise agent rules

Read the current sources before editing. Do not invent APIs, paths, or Windows behavior.

## Safety

- Interactive work must go through the Review dialog. Never skip confirmation.
- Call `remove_tree`, `recycle`, and `empty_recycle_bin` only from `job::apply`.
- Interactive jobs require `Confirm::from_review()`. Scheduled jobs require `ScheduledClean::from_cli()` and may only Clean allowlisted cache IDs.
- Never widen `can_clean` or `can_modify` without tests that still block Windows, Program Files, profile roots, path traversal, and forward-slash system paths.
- Never add a registry cleaner, auto-delete, or scheduled Delete, Move, Empty Bin, or Hibernate.
- Browser cleanup must never list passwords or bookmarks.
- Duplicate extras default to Recycle, not Delete.
- Startup actions are Disable/Enable with a backup. Do not delete startup entries.
- Service actions are Disable/Enable with a backup of the previous start type. Do not disable protected Windows services.
- Privacy cleanup must never list passwords or bookmarks. Activity history may touch only ActivitiesCache.db files.
- Closing a locking app needs a confirm dialog. Never close critical Windows processes, Explorer, or DiskWise itself.
- Broken uninstall listings may be removed only after Review, and only with a backup History can restore. Do not add a general registry cleaner.
- App permission changes are Enable/Ask/Disable with a backup. Notifications stay Enable/Disable. Touch only ConsentStore camera, microphone, and location keys, plus notification settings. Do not add a general registry cleaner.
- Telemetry changes are advertising ID, diagnostic data, tailored experiences, and inking/typing, with a backup. Touch only those known privacy values. Diagnostic data needs administrator rights. A Windows policy locks diagnostic data. Do not add a general registry cleaner.
- Wi-Fi and USB history lists saved networks and USB devices. Forget a Wi-Fi network only after Review, with a backup History can restore. Never show or export a Wi-Fi password in the clear. Remove a USB history entry only after Review, only when the device is unplugged, and only with administrator rights. Do not add a general registry cleaner.
- Optional features lists Windows features and turns one on or off only after Review, with a backup History can restore. Changing a feature needs administrator rights. Use only the listed feature name with DISM. Do not add a general registry cleaner.
- Reliability is a read-only list of last boot, unexpected shutdowns, recent crashes, and disk errors. Do not clear event logs or crash dumps from this page.

## Build

- Keep `CARGO_HOME` on `E:\cargo-home` and `CARGO_TARGET_DIR` on this crate's `target` folder.
- Put Scoop MinGW first on PATH, as `run.bat` does.
- Rebuild the release exe after safety or UI changes.
- Run `cargo test` before treating a change as done.
