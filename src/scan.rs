use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use walkdir::WalkDir;

use crate::model::{lock, Action, Risk, ScanState, Section, Suggestion};
use crate::retarget::known_folder;
use crate::winutil::{
    age_cutoff, can_clean, can_modify, drive_of, drive_root, folder_size, is_cloud_only, is_link,
    is_reparse, local_appdata, on_drive, prefix_size, roaming_appdata, user_profile, windows_dir,
};

const MB: u64 = 1024 * 1024;
const MIN_CACHE: u64 = 8 * MB;
const MIN_FOLDER: u64 = 200 * MB;
const MIN_FILE: u64 = 100 * MB;

fn cache(id: &str, title: &str, path: PathBuf, detail: &str) -> Suggestion {
    Suggestion {
        id: id.into(),
        title: title.into(),
        path,
        detail: detail.into(),
        size: 0,
        risk: Risk::Low,
        section: Section::Cache,
        options: vec![Action::Clean, Action::Delete],
        action: Action::Clean,
        selected: true,
        contents_only: true,
        prefix: None,
        min_age_hours: 0,
        link: false,
    }
}

fn folder(id: &str, title: &str, path: PathBuf, risk: Risk, link: bool, detail: &str) -> Suggestion {
    Suggestion {
        risk,
        link,
        section: Section::Folder,
        options: vec![Action::Move, Action::Recycle, Action::Delete],
        action: Action::Move,
        selected: false,
        contents_only: false,
        ..cache(id, title, path, detail)
    }
}

fn caches() -> Vec<Suggestion> {
    let local = local_appdata();
    let win = windows_dir();
    vec![
        Suggestion {
            min_age_hours: 24,
            ..cache("user_temp", "Temporary files", local.join("Temp"),
                "Left behind by apps. Files from the last 24 hours are kept.")
        },
        Suggestion {
            min_age_hours: 24,
            ..cache("win_temp", "Windows temporary files", win.join("Temp"),
                "Left behind by Windows. Some files need administrator rights.")
        },
        cache("pip_cache", "pip cache", local.join(r"pip\Cache"), "Downloaded again when needed."),
        cache("npm_cache", "npm cache", local.join("npm-cache"), "Downloaded again when needed."),
        cache("yarn_cache", "Yarn cache", local.join(r"Yarn\Cache"), "Downloaded again when needed."),
        cache("pnpm_cache", "pnpm cache", local.join("pnpm-cache"), "Downloaded again when needed."),
        cache("nuget_http", "NuGet download cache", local.join(r"NuGet\v3-cache"), "Downloaded again when needed."),
        cache("go_build", "Go build cache", local.join("go-build"), "Rebuilt on the next build."),
        cache("crash_dumps", "Crash dumps", local.join("CrashDumps"), "Reports from apps that crashed."),
        cache("d3d_cache", "DirectX shader cache", local.join("D3DSCache"), "Rebuilt by games and apps."),
        cache("cursor_compile", "Cursor compile cache", local.join("cursor-compile-cache"), "Rebuilt by the editor."),
        cache("inet_cache", "Windows web cache", local.join(r"Microsoft\Windows\INetCache"), "Downloaded again when needed."),
        Suggestion {
            prefix: Some("thumbcache_"),
            ..cache("thumbcache", "Thumbnail cache", local.join(r"Microsoft\Windows\Explorer"),
                "Rebuilt when you open folders.")
        },
        Suggestion {
            section: Section::Windows,
            risk: Risk::Medium,
            selected: false,
            ..cache("wu_download", "Windows Update downloads", win.join(r"SoftwareDistribution\Download"),
                "Needs administrator rights. Don't run this while Windows is updating.")
        },
    ]
}

fn folders() -> Vec<Suggestion> {
    use Risk::{High, Low, Medium};
    let user = user_profile();
    let local = local_appdata();
    let root = |p: &str| PathBuf::from(p);
    let bazel = format!("_bazel_{}", std::env::var("USERNAME").unwrap_or_default());
    let mut list = vec![
        folder("scoop", "Scoop apps", user.join("scoop"), High, true,
            "This folder is every app installed with Scoop. A move also updates Scoop's root and cache paths. Close Scoop apps first. Deleting removes all of them."),
        folder("android_sdk", "Android SDK", local.join("Android"), High, true, "Close Android Studio first."),
        folder("android_home", "Android emulators and settings", user.join(".android"), Medium, true,
            "Close Android Studio and emulators first. Deleting removes your virtual devices."),
        folder("gradle_home", "Gradle cache", user.join(".gradle"), Medium, false,
            "Downloaded again if deleted. Check for a gradle.properties you need."),
        folder("m2", "Maven repository", user.join(r".m2\repository"), Low, false,
            "Downloaded again if deleted, except artifacts you installed locally."),
        folder("nuget_packages", "NuGet packages", user.join(r".nuget\packages"), Low, false,
            "Downloaded again if deleted."),
        folder("cargo", "Cargo", user.join(".cargo"), Medium, true, "Includes tools installed with cargo."),
        folder("rustup", "Rust toolchains", user.join(".rustup"), High, true, "Deleting removes the Rust compiler."),
        folder("conda", "Conda", user.join(".conda"), High, true, "May include your environments."),
        folder("bazel", "Bazel output", user.join(bazel), Low, true, "Rebuilt if deleted."),
        folder("ollama", "Ollama models", user.join(r".ollama\models"), Low, false,
            "Quit Ollama first. Models can be downloaded again."),
        folder("vscode_ext", "VS Code extensions", user.join(r".vscode\extensions"), Medium, true,
            "Close VS Code first."),
        folder("dot_cache", "Tool caches (.cache)", user.join(".cache"), Medium, true,
            "Shared by several command-line tools. Usually downloaded again."),
        folder("davinci", "DaVinci Resolve media", user.join("DaVinci Resolve Media"), Medium, true,
            "Your video project media."),
        folder("games_profile", "Games folder", user.join("Games"), Medium, true, "Games kept in your user folder."),
        folder("gradle_c", r"C:\Gradle", root(r"C:\Gradle"), Medium, true, "Standalone Gradle install."),
        folder("msys64", "MSYS2", root(r"C:\msys64"), High, true, "Close MSYS2 terminals first."),
        folder("mingw", "MinGW", root(r"C:\MinGW"), High, true, "C and C++ compiler."),
        folder("ruby", "Ruby 3.3", root(r"C:\Ruby33-x64"), High, true, "Ruby and its installed gems."),
    ];
    for (id, title, detail) in [
        ("downloads", "Downloads", "Windows will save new downloads to the new drive after a move."),
        ("videos", "Videos", "Windows will use the new drive for videos after a move."),
        ("documents", "Documents", "Windows will use the new drive for documents after a move."),
        ("pictures", "Pictures", "Windows will use the new drive for pictures after a move."),
        ("desktop", "Desktop", "Windows will use the new drive for the desktop after a move."),
    ] {
        if let Some(path) = known_folder(id) {
            // Deleting empties the folder; Windows still needs the folder itself.
            list.push(Suggestion { contents_only: true, ..folder(id, title, path, Low, false, detail) });
        }
    }
    // One item per IDE, so JetBrains Toolbox is never touched.
    let config = roaming_appdata().join("JetBrains");
    for e in fs::read_dir(local.join("JetBrains")).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name != "Toolbox" && config.join(&name).is_dir() {
            list.push(folder(&format!("jb:{name}"), &format!("{name} caches"), e.path(), Medium, false,
                "Close the IDE first. Deleting also clears its Local History."));
        }
    }
    let manual = [
        ("docker", "Docker data", local.join("Docker"),
            "Move it in Docker Desktop: Settings, Resources, Disk image location."),
        ("xbox", "Xbox games", root(r"C:\XboxGames"),
            "Move games in the Xbox app: right-click a game, Manage, Files."),
    ];
    list.extend(manual.map(|(id, title, path, detail)| Suggestion {
        options: Vec::new(),
        ..folder(id, title, path, Medium, false, detail)
    }));
    list
}

fn measure(s: &Suggestion) -> u64 {
    match s.prefix {
        Some(prefix) => prefix_size(&s.path, prefix),
        None if s.path.is_file() => s.path.metadata().map(|m| m.len()).unwrap_or(0),
        None => folder_size(&s.path, age_cutoff(s.min_age_hours)),
    }
}

pub fn run_scan(state: Arc<Mutex<ScanState>>, drive: char, generation: u64) {
    let mut jobs: Vec<Suggestion> = caches().into_iter().filter(|s| can_clean(&s.path)).collect();
    jobs.extend(crate::browser::suggestions().into_iter().filter(|s| can_clean(&s.path)));
    jobs.extend(folders().into_iter().filter(|s| s.options.is_empty() || can_modify(&s.path)));
    jobs.extend(drive_folders(drive, &jobs));
    // A link means the item already lives on another drive.
    jobs.retain(|s| {
        let present = s.path.is_dir() || (s.section == Section::Browser && s.path.is_file());
        present && !is_link(&s.path) && on_drive(&s.path, drive)
    });

    let mut bin = cache(
        "recycle_bin",
        "Recycle Bin",
        drive_root(drive).join("$Recycle.Bin"),
        "Items here can't be restored after emptying.",
    );
    bin.section = Section::Windows;
    bin.options = vec![Action::EmptyBin];
    bin.action = Action::EmptyBin;
    bin.risk = Risk::Medium;
    bin.selected = false;
    jobs.push(bin);

    let total = jobs.len() + 1;
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let sizes: Vec<AtomicUsize> = jobs.iter().map(|_| AtomicUsize::new(0)).collect();
    let mut files = Vec::new();
    thread::scope(|scope| {
        let large = scope.spawn(|| large_files(drive));
        for _ in 0..6 {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(s) = jobs.get(i) else { break };
                lock(&state).stage = format!("Checking {}", s.title);
                sizes[i].store(measure(s) as usize, Ordering::Relaxed);
                let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                lock(&state).fraction = n as f32 / total as f32;
            });
        }
        files = large.join().unwrap_or_default();
    });

    let mut found: Vec<Suggestion> = jobs
        .into_iter()
        .zip(sizes)
        .map(|(s, size)| Suggestion { size: size.into_inner() as u64, ..s })
        .filter(|s| {
            let min = match s.section {
                Section::Folder => MIN_FOLDER,
                Section::Browser if s.risk != Risk::Low => 1,
                Section::Browser => MB,
                _ => MIN_CACHE,
            };
            s.size >= min
        })
        .collect();
    let hib_path = drive_root(drive).join("hiberfil.sys");
    if drive_of(&windows_dir()) == Some(drive) {
        if let Ok(meta) = fs::metadata(&hib_path) {
            let mut hib = cache("hibernate", "Hibernation file", hib_path,
                "Turns off Hibernate and Fast Startup. Needs administrator rights.");
            hib.section = Section::Windows;
            hib.options = vec![Action::HibernateOff];
            hib.action = Action::HibernateOff;
            hib.risk = Risk::Medium;
            hib.selected = false;
            hib.size = meta.len();
            found.push(hib);
        }
    }
    found.extend(files);

    let mut s = lock(&state);
    if s.generation != generation {
        return;
    }
    s.running = false;
    s.result = Some(found);
}

fn drive_folders(drive: char, known: &[Suggestion]) -> Vec<Suggestion> {
    let known: Vec<String> = known.iter().map(|s| s.path.to_string_lossy().to_lowercase()).collect();
    fs::read_dir(drive_root(drive))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir() && !is_link(&e.path()) && can_modify(&e.path()))
        .filter(|e| !known.iter().any(|k| k == &e.path().to_string_lossy().to_lowercase()))
        .map(|e| {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            folder(
                &format!("root:{}", path.display()),
                &name,
                path,
                Risk::Medium,
                true,
                "Folder at the root of this drive. Check that no app needs it.",
            )
        })
        .collect()
}

/// Big personal files. Tool folders and AppData are covered elsewhere.
fn large_files(drive: char) -> Vec<Suggestion> {
    let user = user_profile();
    let root = if drive_of(&user) == Some(drive) { user.clone() } else { drive_root(drive) };
    let skip = |p: &Path| {
        let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        if ["$recycle.bin", "system volume information", "windows", "program files", "program files (x86)", "programdata"]
            .contains(&name.as_str())
        {
            return true;
        }
        p.parent() == Some(user.as_path()) && {
            name.starts_with('.') || ["appdata", "scoop", "go"].contains(&name.as_str())
        }
    };
    let mut out: Vec<Suggestion> = WalkDir::new(&root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| !skip(e.path()))
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let ok = meta.len() >= MIN_FILE && !is_reparse(&meta) && !is_cloud_only(&meta);
            (ok && can_modify(e.path()) && on_drive(e.path(), drive)).then(|| file_item(e.path(), meta.len()))
        })
        .collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.size));
    out.truncate(100);
    out
}

pub fn file_item(path: &Path, size: u64) -> Suggestion {
    let title = path.file_name().unwrap_or_default().to_string_lossy();
    let parent = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
    Suggestion {
        size,
        section: Section::File,
        ..folder(&format!("file:{}", path.display()), &title, path.into(), Risk::Low, false, &parent)
    }
}

/// A folder picked in the space explorer. We know nothing about it, so keep a link.
pub fn folder_item(path: &Path, size: u64) -> Suggestion {
    let title = path.file_name().unwrap_or_default().to_string_lossy();
    let detail = "Check that no installed app needs this folder.";
    Suggestion {
        size,
        ..folder(&format!("dir:{}", path.display()), &title, path.into(), Risk::High, true, detail)
    }
}
