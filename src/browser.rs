//! Browser cache and privacy leftovers. Passwords and bookmarks are never listed.

use std::fs;
use std::path::{Path, PathBuf};

use crate::model::{Action, Risk, Section, Suggestion};
use crate::winutil::{local_appdata, roaming_appdata};

fn cache_item(id: String, title: String, path: PathBuf, detail: &str) -> Suggestion {
    Suggestion {
        id,
        title,
        path,
        detail: detail.into(),
        size: 0,
        risk: Risk::Low,
        section: Section::Browser,
        options: vec![Action::Clean, Action::Delete],
        action: Action::Clean,
        selected: true,
        contents_only: true,
        prefix: None,
        min_age_hours: 0,
        link: false,
    }
}

fn privacy_item(id: String, title: String, path: PathBuf, detail: &str) -> Suggestion {
    Suggestion {
        risk: Risk::Medium,
        selected: false,
        contents_only: path.is_dir(),
        options: vec![Action::Clean, Action::Delete],
        action: Action::Clean,
        ..cache_item(id, title, path, detail)
    }
}

fn profiles(user_data: &Path) -> Vec<(String, PathBuf)> {
    fs::read_dir(user_data)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let lower = name.to_lowercase();
            (lower == "default" || lower.starts_with("profile ")).then_some((name, e.path()))
        })
        .collect()
}

fn chromium(browser: &str, user_data: PathBuf) -> Vec<Suggestion> {
    let mut out = Vec::new();
    for (profile, path) in profiles(&user_data) {
        let tag = format!("{browser}:{profile}");
        let close = format!("Close {browser} first. Bookmarks and logins stay.");
        for (folder, label) in [
            ("Cache", "cache"),
            ("Code Cache", "code cache"),
            ("GPUCache", "GPU cache"),
            ("ShaderCache", "shader cache"),
            (r"Service Worker\CacheStorage", "service worker cache"),
        ] {
            out.push(cache_item(
                format!("{tag}:{folder}"),
                format!("{browser} {profile} {label}"),
                path.join(folder),
                &close,
            ));
        }
        let privacy = format!("Close {browser} first. This clears saved site data, not passwords.");
        for (file, label, dir) in [
            ("Cookies", "cookies", false),
            (r"Network\Cookies", "cookies", false),
            ("History", "history", false),
            ("Sessions", "sessions", true),
            ("Session Storage", "session storage", true),
        ] {
            let p = path.join(file);
            if dir || p.exists() {
                out.push(privacy_item(
                    format!("{tag}:{file}"),
                    format!("{browser} {profile} {label}"),
                    p,
                    &privacy,
                ));
            }
        }
    }
    out
}

fn firefox() -> Vec<Suggestion> {
    let mut out = Vec::new();
    let local = local_appdata().join(r"Mozilla\Firefox\Profiles");
    let roaming = roaming_appdata().join(r"Mozilla\Firefox\Profiles");
    for root in [local, roaming] {
        for e in fs::read_dir(&root).into_iter().flatten().flatten() {
            if !e.path().is_dir() {
                continue;
            }
            let profile = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            out.push(cache_item(
                format!("firefox:{profile}:cache2"),
                format!("Firefox {profile} cache"),
                path.join("cache2"),
                "Close Firefox first. Bookmarks and logins stay.",
            ));
            for (file, label) in [
                ("cookies.sqlite", "cookies"),
                ("places.sqlite", "history"),
                ("sessionstore.jsonlz4", "session"),
                ("sessionstore-backups", "session backups"),
            ] {
                out.push(privacy_item(
                    format!("firefox:{profile}:{file}"),
                    format!("Firefox {profile} {label}"),
                    path.join(file),
                    "Close Firefox first. This clears saved site data, not passwords.",
                ));
            }
        }
    }
    out
}

pub fn suggestions() -> Vec<Suggestion> {
    let local = local_appdata();
    let mut out = Vec::new();
    out.extend(chromium("Chrome", local.join(r"Google\Chrome\User Data")));
    out.extend(chromium("Edge", local.join(r"Microsoft\Edge\User Data")));
    out.extend(chromium("Brave", local.join(r"BraveSoftware\Brave-Browser\User Data")));
    out.extend(firefox());
    out.retain(|s| s.path.exists());
    out
}

pub fn is_privacy_id(id: &str) -> bool {
    let lower = id.to_lowercase();
    ["cookies", "history", "session", "places.sqlite"].iter().any(|p| lower.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_ids_are_detected() {
        assert!(is_privacy_id("Chrome:Default:Cookies"));
        assert!(!is_privacy_id("Chrome:Default:Cache"));
        assert!(!is_privacy_id("user_temp"));
    }
}
