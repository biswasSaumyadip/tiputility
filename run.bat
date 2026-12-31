@echo off
cd /d "%~dp0"
set CARGO_HOME=E:\cargo-home
set CARGO_TARGET_DIR=%~dp0target
set PATH=C:\Users\saumy\scoop\apps\mingw-winlibs-ucrt\current\bin;%PATH%
powershell -NoProfile -Command "if (-not (Test-Path '%~dp0target\release\diskwise.exe') -or ((Get-ChildItem '%~dp0src','%~dp0assets','%~dp0Cargo.toml','%~dp0build.rs' -Recurse -File | Measure-Object LastWriteTime -Maximum).Maximum -gt (Get-Item '%~dp0target\release\diskwise.exe').LastWriteTime)) { exit 1 } else { exit 0 }"
if errorlevel 1 (
  cargo build --release
  if errorlevel 1 (
    echo Build failed. The old DiskWise.exe was not started.
    pause
    exit /b 1
  )
)
if exist "%~dp0target\release\diskwise.exe" (
  start "" "%~dp0target\release\diskwise.exe"
) else (
  echo Build failed.
  pause
)
