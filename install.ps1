# Install or uninstall DiskWise for the current user.
# Default location: %LOCALAPPDATA%\Programs\DiskWise
# Does not need administrator rights.

[CmdletBinding()]
param(
    [switch]$Uninstall,
    [switch]$Build,
    [switch]$Launch,
    [switch]$NoDesktop,
    [switch]$RemoveData,
    [string]$InstallDir
)

$ErrorActionPreference = "Stop"
$AppName = "DiskWise"
$ExeName = "diskwise.exe"
$TaskName = "DiskWiseClean"
$UninstallKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\DiskWise"
$Here = $PSScriptRoot
$RepoRoot = $Here
$IsRepo = Test-Path (Join-Path $Here "Cargo.toml")

function Get-DefaultInstallDir {
    Join-Path $env:LOCALAPPDATA "Programs\DiskWise"
}

function Get-InstallDir {
    if ($InstallDir) {
        return [System.IO.Path]::GetFullPath($InstallDir)
    }
    if (-not $IsRepo -and (Test-Path (Join-Path $Here $ExeName))) {
        return $Here
    }
    return Get-DefaultInstallDir
}

function Get-AppVersion {
    $cargo = Join-Path $RepoRoot "Cargo.toml"
    if (Test-Path $cargo) {
        $text = Get-Content $cargo -Raw
        if ($text -match '(?m)^version\s*=\s*"([^"]+)"') {
            return $Matches[1]
        }
    }
    return "0.0.0"
}

function Get-StartMenuShortcut {
    Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\DiskWise.lnk"
}

function Get-DesktopShortcut {
    Join-Path ([Environment]::GetFolderPath("Desktop")) "DiskWise.lnk"
}

function Stop-InstalledDiskWise([string]$Dir) {
    $exe = Join-Path $Dir $ExeName
    Get-Process -Name "diskwise" -ErrorAction SilentlyContinue | ForEach-Object {
        try {
            if ($_.Path -and ([System.IO.Path]::GetFullPath($_.Path) -eq [System.IO.Path]::GetFullPath($exe))) {
                Write-Host "Closing DiskWise so the files can be replaced."
                Stop-Process -Id $_.Id -Force
                $_.WaitForExit(10000) | Out-Null
            }
        } catch {
        }
    }
}

function New-Shortcut([string]$Path, [string]$Target, [string]$WorkDir) {
    $folder = Split-Path $Path -Parent
    if (-not (Test-Path $folder)) {
        New-Item -ItemType Directory -Path $folder | Out-Null
    }
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut($Path)
    $link.TargetPath = $Target
    $link.WorkingDirectory = $WorkDir
    $link.IconLocation = "$Target,0"
    $link.Description = "DiskWise"
    $link.Save()
}

function Invoke-Schtasks([string[]]$SchtasksArgs) {
    $prev = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $output = & schtasks.exe @SchtasksArgs 2>&1
        return @{ Code = $LASTEXITCODE; Output = $output }
    } finally {
        $ErrorActionPreference = $prev
    }
}

function Test-ScheduledTask {
    $result = Invoke-Schtasks @("/Query", "/TN", $TaskName)
    return $result.Code -eq 0
}

function Update-ScheduledTask([string]$ExePath) {
    if (-not (Test-ScheduledTask)) {
        return
    }
    $tr = "`"$ExePath`" --scheduled-clean"
    $result = Invoke-Schtasks @("/Change", "/TN", $TaskName, "/TR", $tr)
    if ($result.Code -ne 0) {
        Write-Warning "DiskWise is installed, but the scheduled task could not be pointed at the new exe."
    } else {
        Write-Host "Updated the DiskWiseClean scheduled task to use the installed exe."
    }
}

function Remove-ScheduledTask {
    if (Test-ScheduledTask) {
        $null = Invoke-Schtasks @("/Delete", "/TN", $TaskName, "/F")
        Write-Host "Removed the DiskWiseClean scheduled task."
    }
}

function Build-Release {
    $cargoHome = "E:\cargo-home"
    $mingw = "C:\Users\saumy\scoop\apps\mingw-winlibs-ucrt\current\bin"
    $env:CARGO_HOME = $cargoHome
    $env:CARGO_TARGET_DIR = Join-Path $RepoRoot "target"
    if (Test-Path $mingw) {
        $env:PATH = "$mingw;$env:PATH"
    }
    Write-Host "Building the release exe."
    Push-Location $RepoRoot
    try {
        & cargo build --release
        if ($LASTEXITCODE -ne 0) {
            throw "Release build failed."
        }
    } finally {
        Pop-Location
    }
}

function Test-ReleaseStale([string]$ExePath) {
    if (-not (Test-Path $ExePath)) {
        return $true
    }
    $exeTime = (Get-Item $ExePath).LastWriteTime
    $inputs = @()
    foreach ($name in @("src", "assets", "Cargo.toml", "build.rs")) {
        $path = Join-Path $RepoRoot $name
        if (Test-Path $path) {
            $inputs += Get-Item $path
            if ((Get-Item $path).PSIsContainer) {
                $inputs += Get-ChildItem $path -Recurse -File
            }
        }
    }
    if ($inputs.Count -eq 0) {
        return $false
    }
    $newest = ($inputs | Measure-Object LastWriteTime -Maximum).Maximum
    return $newest -gt $exeTime
}

function Install-DiskWise {
    if (-not $IsRepo) {
        throw "Run install.ps1 from the DiskWise source folder."
    }

    $dest = Get-InstallDir
    $sourceExe = Join-Path $RepoRoot "target\release\diskwise.exe"
    $sourceIcon = Join-Path $RepoRoot "assets\diskwise.ico"

    if ($Build -or (Test-ReleaseStale $sourceExe)) {
        Build-Release
    }
    if (-not (Test-Path $sourceExe)) {
        throw "Release exe not found: $sourceExe"
    }
    if (-not (Test-Path $sourceIcon)) {
        throw "Icon not found: $sourceIcon"
    }

    Stop-InstalledDiskWise $dest
    New-Item -ItemType Directory -Path $dest -Force | Out-Null

    $destExe = Join-Path $dest $ExeName
    Copy-Item $sourceExe $destExe -Force
    Copy-Item $sourceIcon (Join-Path $dest "diskwise.ico") -Force
    Copy-Item (Join-Path $RepoRoot "install.ps1") (Join-Path $dest "uninstall.ps1") -Force

    $startMenu = Get-StartMenuShortcut
    New-Shortcut $startMenu $destExe $dest
    if (-not $NoDesktop) {
        New-Shortcut (Get-DesktopShortcut) $destExe $dest
    }

    $uninstall = Join-Path $dest "uninstall.ps1"
    $uninstallCmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$uninstall`" -Uninstall"
    $version = Get-AppVersion
    $sizeKb = [int][Math]::Ceiling(((Get-Item $destExe).Length + (Get-Item (Join-Path $dest "diskwise.ico")).Length) / 1KB)

    if (-not (Test-Path $UninstallKey)) {
        New-Item -Path $UninstallKey -Force | Out-Null
    }
    New-ItemProperty -Path $UninstallKey -Name "DisplayName" -Value $AppName -PropertyType String -Force | Out-Null
    New-ItemProperty -Path $UninstallKey -Name "DisplayVersion" -Value $version -PropertyType String -Force | Out-Null
    New-ItemProperty -Path $UninstallKey -Name "Publisher" -Value $AppName -PropertyType String -Force | Out-Null
    New-ItemProperty -Path $UninstallKey -Name "InstallLocation" -Value $dest -PropertyType String -Force | Out-Null
    New-ItemProperty -Path $UninstallKey -Name "DisplayIcon" -Value "$destExe,0" -PropertyType String -Force | Out-Null
    New-ItemProperty -Path $UninstallKey -Name "UninstallString" -Value $uninstallCmd -PropertyType String -Force | Out-Null
    New-ItemProperty -Path $UninstallKey -Name "QuietUninstallString" -Value $uninstallCmd -PropertyType String -Force | Out-Null
    New-ItemProperty -Path $UninstallKey -Name "InstallDate" -Value (Get-Date -Format "yyyyMMdd") -PropertyType String -Force | Out-Null
    New-ItemProperty -Path $UninstallKey -Name "EstimatedSize" -Value $sizeKb -PropertyType DWord -Force | Out-Null
    New-ItemProperty -Path $UninstallKey -Name "NoModify" -Value 1 -PropertyType DWord -Force | Out-Null
    New-ItemProperty -Path $UninstallKey -Name "NoRepair" -Value 1 -PropertyType DWord -Force | Out-Null

    Update-ScheduledTask $destExe

    Write-Host "Installed DiskWise $version to $dest"
    Write-Host "Start Menu shortcut: $startMenu"
    if ($Launch) {
        Start-Process $destExe
    }
}

function Uninstall-DiskWise {
    $dest = Get-InstallDir
    Stop-InstalledDiskWise $dest

    foreach ($shortcut in @((Get-StartMenuShortcut), (Get-DesktopShortcut))) {
        if (Test-Path $shortcut) {
            Remove-Item $shortcut -Force
        }
    }

    if (Test-Path $UninstallKey) {
        Remove-Item $UninstallKey -Recurse -Force
    }

    Remove-ScheduledTask

    if ($RemoveData) {
        foreach ($data in @(
            (Join-Path $env:APPDATA "DiskWise"),
            (Join-Path $env:APPDATA "SpaceShift")
        )) {
            if (Test-Path $data) {
                Remove-Item $data -Recurse -Force
                Write-Host "Removed $data"
            }
        }
    } else {
        Write-Host "Kept settings and history in $env:APPDATA\DiskWise"
    }

    if (Test-Path $dest) {
        $cleanup = "ping 127.0.0.1 -n 2 > nul & rmdir /s /q `"$dest`""
        Start-Process -FilePath "cmd.exe" -ArgumentList "/c $cleanup" -WindowStyle Hidden
    }

    Write-Host "Uninstalled DiskWise from $dest"
}

if ($Uninstall) {
    Uninstall-DiskWise
} else {
    Install-DiskWise
}
