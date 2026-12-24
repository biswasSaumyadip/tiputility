//! Compact WSL and Docker disks with each tool's own command.

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use crate::winutil::{folder_size, local_appdata};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Could not start {program}: {e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() {
        Ok(text)
    } else {
        Err(text.trim().to_string())
    }
}

pub fn wsl_size() -> u64 {
    let root = local_appdata().join(r"Packages");
    let mut total = 0;
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let vhdx = entry.path().join(r"LocalState\ext4.vhdx");
        if vhdx.is_file() {
            total += vhdx.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    total
}

pub fn docker_vhdx() -> Option<PathBuf> {
    let candidates = [
        local_appdata().join(r"Docker\wsl\disk\docker_data.vhdx"),
        local_appdata().join(r"Docker\wsl\data\ext4.vhdx"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

pub fn docker_size() -> u64 {
    docker_vhdx().and_then(|p| p.metadata().ok()).map(|m| m.len()).unwrap_or_else(|| {
        folder_size(&local_appdata().join("Docker"), None)
    })
}

pub fn compact_wsl() -> Result<String, String> {
    let _ = run("wsl", &["--shutdown"]);
    let list = run("wsl", &["--list", "--quiet"]).unwrap_or_default();
    let names: Vec<String> = list
        .lines()
        .map(|l| l.trim().trim_matches('\0').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if names.is_empty() {
        return Err("No WSL distributions were found.".into());
    }
    let mut notes = Vec::new();
    for name in names {
        match run("wsl", &["--manage", &name, "--compact"]) {
            Ok(_) => notes.push(format!("{name}: compacted")),
            Err(e) => notes.push(format!("{name}: {e}")),
        }
    }
    Ok(notes.join("; "))
}

pub fn compact_docker() -> Result<String, String> {
    let Some(vhdx) = docker_vhdx() else {
        return Err("Docker's disk image was not found. Compact it in Docker Desktop: Settings, Resources.".into());
    };
    let _ = run("wsl", &["--shutdown"]);
    match run("wsl", &["--manage", "docker-desktop", "--compact"]) {
        Ok(_) => Ok(format!("Compacted {}", vhdx.display())),
        Err(_) => {
            let script = format!(
                "Optimize-VHD -Path '{}' -Mode Full",
                vhdx.display().to_string().replace('\'', "''")
            );
            run("powershell", &["-NoProfile", "-Command", &script])
                .map(|_| format!("Compacted {}", vhdx.display()))
                .map_err(|e| format!("Docker compact needs Docker closed. {e}"))
        }
    }
}
