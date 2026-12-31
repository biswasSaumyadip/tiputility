@echo off
setlocal
cd /d "%~dp0"
set CARGO_HOME=E:\cargo-home
set CARGO_TARGET_DIR=%~dp0target
set PATH=C:\Users\saumy\scoop\apps\mingw-winlibs-ucrt\current\bin;%PATH%

set ISCC=%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe
if not exist "%ISCC%" set ISCC=%ProgramFiles(x86)%\Inno Setup 6\ISCC.exe
if not exist "%ISCC%" set ISCC=%ProgramFiles%\Inno Setup 6\ISCC.exe
if not exist "%ISCC%" (
  echo Inno Setup 6 was not found. Install it, then run this script again.
  echo winget install --id JRSoftware.InnoSetup -e
  exit /b 1
)

powershell -NoProfile -Command "if (-not (Test-Path '%~dp0target\release\diskwise.exe') -or ((Get-ChildItem '%~dp0src','%~dp0assets','%~dp0Cargo.toml','%~dp0build.rs' -Recurse -File | Measure-Object LastWriteTime -Maximum).Maximum -gt (Get-Item '%~dp0target\release\diskwise.exe').LastWriteTime)) { exit 1 } else { exit 0 }"
if errorlevel 1 (
  cargo build --release
  if errorlevel 1 (
    echo Release build failed. The installer was not created.
    exit /b 1
  )
)

if not exist "%~dp0target\release\diskwise.exe" (
  echo Release exe not found.
  exit /b 1
)
if not exist "%~dp0assets\diskwise.ico" (
  echo Icon not found.
  exit /b 1
)

for /f "tokens=3 delims= " %%V in ('findstr /b /c:"version" "%~dp0Cargo.toml"') do set APPVER=%%V
set APPVER=%APPVER:"=%
if "%APPVER%"=="" set APPVER=0.6.0

if not exist "%~dp0dist" mkdir "%~dp0dist"
"%ISCC%" /DMyAppVersion=%APPVER% "%~dp0installer\diskwise.iss"
if errorlevel 1 (
  echo Installer compile failed.
  exit /b 1
)

echo.
echo Created %~dp0dist\DiskWise-Setup-%APPVER%.exe
