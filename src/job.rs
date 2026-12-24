use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::history::{self, Entry, Status};
use crate::model::{human, lock, Action, JobState, Level, LogLine, Section, Suggestion};
use crate::relocate::{relocate, Progress};
use crate::retarget::{can_redirect, redirect, redirect_cache, revert};
use crate::winutil::{
    age_cutoff, can_clean, can_modify, drive_of, drive_space, empty_recycle_bin, explorer_cache_dir,
    hibernate_off, is_link, now_string, recycle, remove_tree, with_prefix, Removed,
};

/// Keep this much free on the receiving drive.
const HEADROOM: u64 = 1024 * 1024 * 1024;

/// Proof that the Review dialog accepted the change. Interactive jobs require it.
pub struct Confirm(());

impl Confirm {
    pub fn from_review() -> Self {
        Self(())
    }
}

/// Proof that a scheduled run was started from the CLI, not from a guessed UI path.
pub struct ScheduledClean(());

impl ScheduledClean {
    pub fn from_cli() -> Self {
        Self(())
    }
}

#[derive(Clone)]
pub struct Options {
    pub dest: Option<PathBuf>,
    pub link: bool,
    pub redirect_caches: bool,
    pub dry_run: bool,
}

struct Reporter(Arc<Mutex<JobState>>);

impl Reporter {
    fn log(&self, level: Level, message: impl Into<String>) {
        lock(&self.0).log.push(LogLine { level, message: message.into() });
    }
    fn update(&self, f: impl FnOnce(&mut JobState)) {
        f(&mut lock(&self.0));
    }
}

impl Progress for Reporter {
    fn bytes(&self, n: u64) {
        lock(&self.0).done += n;
    }
    fn cancelled(&self) -> bool {
        lock(&self.0).cancel
    }
    fn warn(&self, message: String) {
        self.log(Level::Warn, message);
    }
}

fn begin(job: &Arc<Mutex<JobState>>, total: u64) -> Reporter {
    *lock(job) = JobState { running: true, total, ..Default::default() };
    Reporter(job.clone())
}

pub fn run_job(job: Arc<Mutex<JobState>>, items: Vec<Suggestion>, opts: Options, _confirm: Confirm) {
    run_items(job, items, opts, false, &[]);
}

pub fn run_scheduled(job: Arc<Mutex<JobState>>, items: Vec<Suggestion>, opts: Options, allowed_ids: &[String], _token: ScheduledClean) {
    run_items(job, items, opts, true, allowed_ids);
}

fn run_items(job: Arc<Mutex<JobState>>, mut items: Vec<Suggestion>, opts: Options, scheduled: bool, allowed_ids: &[String]) {
    let rep = begin(&job, items.iter().map(|i| i.size).sum());
    if opts.dry_run {
        rep.log(Level::Info, "Dry run: nothing will be changed.");
    }
    // Free space first, move last.
    items.sort_by_key(|i| i.action == Action::Move);
    let mut before = 0;
    for item in &items {
        if rep.cancelled() {
            rep.log(Level::Warn, "Cancelled. Remaining items were not touched.");
            break;
        }
        rep.update(|j| j.current = format!("{}: {}", item.action.label(), item.title));
        if let Err(e) = apply(&rep, item, &opts, scheduled, allowed_ids) {
            rep.log(Level::Error, format!("{}: {e}", item.title));
            rep.update(|j| j.totals.errors += 1);
        }
        before += item.size;
        rep.update(|j| j.done = before);
    }
    rep.update(|j| j.running = false);
}

fn entry(item: &Suggestion, size: u64) -> Entry {
    Entry {
        id: 0,
        when: now_string(),
        title: item.title.clone(),
        action: item.action,
        from: item.path.clone(),
        to: None,
        size,
        linked: false,
        changes: Vec::new(),
        status: Status::Done,
    }
}

fn record(rep: &Reporter, mut e: Entry) {
    if let Err(err) = history::put(&mut e) {
        rep.log(Level::Warn, err);
    }
}

fn explorer_prefix_ok(item: &Suggestion) -> bool {
    let explorer = explorer_cache_dir().to_string_lossy().replace('/', "\\").to_lowercase();
    let path = item.path.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    if path != explorer && !path.starts_with(&format!(r"{explorer}\")) {
        return true;
    }
    item.prefix == Some("thumbcache_")
}

fn apply(rep: &Reporter, item: &Suggestion, opts: &Options, scheduled: bool, allowed_ids: &[String]) -> Result<(), String> {
    if !item.options.contains(&item.action) {
        return Err("That action isn't available for this item.".into());
    }
    if scheduled {
        if item.action != Action::Clean {
            return Err("Scheduled cleanup can only clear caches.".into());
        }
        if !allowed_ids.iter().any(|id| id == &item.id) {
            return Err("That cache is not on the scheduled list.".into());
        }
    }
    let allowed = match item.action {
        Action::Clean => can_clean(&item.path) && explorer_prefix_ok(item),
        Action::Move | Action::Recycle => can_modify(&item.path),
        Action::Delete => (can_modify(&item.path) || can_clean(&item.path)) && explorer_prefix_ok(item),
        Action::EmptyBin | Action::HibernateOff | Action::DismCleanup | Action::Compact
        | Action::ClearClipboard | Action::SetPowerPlan | Action::SetVisualFx => !scheduled,
        Action::StartupOff | Action::StartupOn | Action::ServiceOff | Action::ServiceOn | Action::RemoveListing
        | Action::PermissionAllow | Action::PermissionDeny | Action::PermissionAsk
        | Action::PrivacyOn | Action::PrivacyOff | Action::DeviceForget | Action::DeviceRemove
        | Action::FeatureOn | Action::FeatureOff => false,
    };
    if !allowed {
        return Err("This location is protected.".into());
    }
    if opts.dry_run {
        rep.log(Level::Info, format!("Would {}: {} ({})", item.action.label(), item.title, item.path.display()));
        return Ok(());
    }
    match item.action {
        Action::EmptyBin => {
            empty_recycle_bin(drive_of(&item.path).unwrap_or('C'))?;
            freed(rep, item, Removed { bytes: item.size, failed: 0 });
            record(rep, entry(item, item.size));
        }
        Action::HibernateOff => {
            hibernate_off()?;
            freed(rep, item, Removed { bytes: item.size, failed: 0 });
            record(rep, entry(item, item.size));
        }
        Action::DismCleanup => {
            if item.id != "winsxs" {
                return Err("DISM cleanup is only available for WinSxS.".into());
            }
            crate::winutil::dism_cleanup()?;
            freed(rep, item, Removed { bytes: item.size, failed: 0 });
            record(rep, entry(item, item.size));
        }
        Action::Compact => {
            let note = match item.id.as_str() {
                "wsl_compact" => crate::compact::compact_wsl()?,
                "docker_compact" => crate::compact::compact_docker()?,
                _ => return Err("That compact action is not available.".into()),
            };
            rep.log(Level::Ok, note);
            record(rep, entry(item, item.size));
        }
        Action::Clean => {
            let removed = match item.prefix {
                Some(prefix) => {
                    with_prefix(&item.path, prefix).iter().fold(Removed::default(), |mut acc, p| {
                        let r = remove_tree(p, None, false);
                        acc.bytes += r.bytes;
                        acc.failed += r.failed;
                        acc
                    })
                }
                None if item.path.is_file() => remove_tree(&item.path, age_cutoff(item.min_age_hours), false),
                None => remove_tree(&item.path, age_cutoff(item.min_age_hours), true),
            };
            let mut e = entry(item, removed.bytes);
            freed(rep, item, removed);
            if let (true, Some(dest)) = (opts.redirect_caches, &opts.dest) {
                match redirect_cache(&item.id, dest) {
                    Ok(changes) if !changes.is_empty() => {
                        rep.log(Level::Ok, format!("{}: new files will go to {}", item.title, drive(dest)));
                        e.changes = changes;
                    }
                    Ok(_) => {}
                    Err(err) => rep.log(Level::Warn, err),
                }
            }
            record(rep, e);
        }
        Action::ClearClipboard => {
            crate::perf::clear_clipboard()?;
            record(rep, entry(item, 0));
        }
        Action::SetPowerPlan => {
            let id = item.id.strip_prefix("power:").ok_or("That power plan is not available.")?;
            crate::perf::set_power_plan(id)?;
            record(rep, entry(item, 0));
        }
        Action::SetVisualFx => {
            let preset = crate::perf::parse_visual(&item.id).ok_or("That visual preset is not available.")?;
            crate::perf::apply_visual(preset)?;
            record(rep, entry(item, 0));
        }
        Action::Delete => {
            let removed = match item.prefix {
                Some(prefix) => {
                    with_prefix(&item.path, prefix).iter().fold(Removed::default(), |mut acc, p| {
                        let r = remove_tree(p, None, false);
                        acc.bytes += r.bytes;
                        acc.failed += r.failed;
                        acc
                    })
                }
                None if item.path.is_file() => {
                    let mut removed = remove_tree(&item.path, None, false);
                    if item.id.starts_with("activity:") {
                        if let Some(dir) = item.path.parent() {
                            for extra in ["ActivitiesCache.db-shm", "ActivitiesCache.db-wal"] {
                                let r = remove_tree(&dir.join(extra), None, false);
                                removed.bytes += r.bytes;
                                removed.failed += r.failed;
                            }
                        }
                    }
                    removed
                }
                None => remove_tree(&item.path, None, item.contents_only),
            };
            let bytes = removed.bytes;
            freed(rep, item, removed);
            record(rep, entry(item, bytes));
        }
        Action::Recycle => recycle_item(rep, item)?,
        Action::Move => move_item(rep, item, opts)?,
        Action::StartupOff | Action::StartupOn => {
            return Err("Startup changes use the Startup page.".into());
        }
        Action::ServiceOff | Action::ServiceOn => {
            return Err("Service changes use the Services page.".into());
        }
        Action::RemoveListing => {
            return Err("Broken uninstall listings are removed from Installed apps.".into());
        }
        Action::PermissionAllow | Action::PermissionDeny | Action::PermissionAsk => {
            return Err("Permission changes use the Permissions page.".into());
        }
        Action::PrivacyOn | Action::PrivacyOff => {
            return Err("Privacy switch changes use the Telemetry page.".into());
        }
        Action::DeviceForget | Action::DeviceRemove => {
            return Err("Wi-Fi and USB changes use the Wi-Fi and USB page.".into());
        }
        Action::FeatureOn | Action::FeatureOff => {
            return Err("Optional feature changes use the Optional features page.".into());
        }
    }
    Ok(())
}

fn drive(path: &Path) -> String {
    path.to_string_lossy().chars().take(2).collect()
}

fn freed(rep: &Reporter, item: &Suggestion, r: Removed) {
    rep.update(|j| {
        j.totals.freed += r.bytes;
        j.totals.skipped += r.failed;
    });
    let size = human(r.bytes);
    if r.failed == 0 {
        rep.log(Level::Ok, format!("{}: freed {size}", item.title));
    } else {
        remember_skip(rep, &item.path);
        rep.log(
            Level::Warn,
            format!("{}: freed {size}, {} in use or locked and left in place", item.title, r.failed),
        );
    }
}

fn remember_skip(rep: &Reporter, path: &Path) {
    rep.update(|j| {
        if j.skipped_paths.len() < 20 && !j.skipped_paths.iter().any(|p| p == path) {
            j.skipped_paths.push(path.to_path_buf());
        }
    });
}

fn recycle_item(rep: &Reporter, item: &Suggestion) -> Result<(), String> {
    let targets: Vec<PathBuf> = if item.contents_only {
        let rd = fs::read_dir(&item.path).map_err(|e| e.to_string())?;
        // desktop.ini gives the folder its Windows name and icon.
        rd.flatten().filter(|e| e.file_name() != "desktop.ini").map(|e| e.path()).collect()
    } else {
        vec![item.path.clone()]
    };
    let mut failed = 0;
    let mut last = String::new();
    for t in &targets {
        if rep.cancelled() {
            break;
        }
        if let Err(e) = recycle(t) {
            failed += 1;
            last = e;
        }
    }
    if failed == targets.len() && failed > 0 {
        return Err(last);
    }
    // For a partial result, only claim what is really gone.
    let left = if failed > 0 || rep.cancelled() {
        crate::winutil::folder_size(&item.path, None)
    } else {
        0
    };
    let size = item.size.saturating_sub(left);
    rep.update(|j| {
        j.totals.recycled += size;
        j.totals.skipped += failed as u64;
    });
    if failed > 0 {
        remember_skip(rep, &item.path);
    }
    let level = if failed == 0 { Level::Ok } else { Level::Warn };
    rep.log(level, format!("{}: {} sent to the Recycle Bin", item.title, human(size)));
    record(rep, entry(item, size));
    Ok(())
}

fn check_space(to: &Path, need: u64) -> Result<(), String> {
    let letter = to.to_string_lossy().chars().next().unwrap_or('?');
    let free = drive_space(letter).ok_or("The destination drive isn't available.")?.free;
    if free < need + HEADROOM {
        return Err(format!("Not enough room on {letter}: ({} free, {} needed).", human(free), human(need)));
    }
    Ok(())
}

fn destination(root: &Path, item: &Suggestion) -> PathBuf {
    let own = item.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let name = match item.id.as_str() {
        "m2" => "maven-repository".into(),
        "ollama" => "ollama-models".into(),
        "vscode_ext" => "vscode-extensions".into(),
        "nuget_packages" => "nuget-packages".into(),
        _ => own,
    };
    let base = if item.section == Section::File { root.join("Files") } else { root.to_path_buf() };
    let first = base.join(&name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let p = Path::new(&name);
    let is_file = item.path.is_file();
    (2..)
        .map(|n| match (is_file, p.file_stem(), p.extension()) {
            (true, Some(stem), Some(ext)) => {
                format!("{} ({n}).{}", stem.to_string_lossy(), ext.to_string_lossy())
            }
            _ => format!("{name} ({n})"),
        })
        .map(|n| base.join(n))
        .find(|c| fs::symlink_metadata(c).is_err())
        .expect("an unused name exists")
}

fn move_item(rep: &Reporter, item: &Suggestion, opts: &Options) -> Result<(), String> {
    let root = opts.dest.as_ref().ok_or("There is no other drive to move to.")?;
    if drive_of(root) == drive_of(&item.path) {
        return Err("Choose a different drive from the one you are cleaning.".into());
    }
    if is_link(&item.path) {
        return Err("This is already a link to somewhere else.".into());
    }
    check_space(root, item.size)?;
    let target = destination(root, item);
    let link = opts.link && item.link && item.path.is_dir();

    let mut e = entry(item, item.size);
    e.to = Some(target.clone());
    e.linked = link;
    e.status = Status::InProgress;
    history::put(&mut e)?;
    let id = e.id;

    let mut warnings = Vec::new();
    let result = relocate(&item.path, &target, link, rep, &mut || {
        e.changes = redirect(item, &target, link, &mut warnings)?;
        e.status = Status::Done;
        history::put(&mut e).inspect_err(|_| {
            revert(&e.changes);
        })
    });
    for w in warnings {
        rep.log(Level::Warn, w);
    }
    let left = match result {
        Ok(left) => left,
        Err(err) => {
            // Keep the record only if the original could not be put back.
            if item.path.exists() {
                let _ = history::remove(id);
            }
            return Err(err);
        }
    };
    rep.update(|j| {
        j.totals.freed += item.size;
        j.totals.skipped += left;
    });
    rep.log(Level::Ok, format!("{}: moved to {}", item.title, target.display()));
    if left > 0 {
        rep.log(Level::Warn, format!("{left} old files could not be removed (.diskwise-old)"));
    }
    if item.section != Section::File && !can_redirect(&item.id) && !link {
        rep.log(Level::Warn, format!("{}: apps that used it need the new path set by hand", item.title));
    }
    Ok(())
}

pub fn run_undo(job: Arc<Mutex<JobState>>, mut e: Entry) {
    let rep = begin(&job, e.size.max(1));
    rep.update(|j| j.current = format!("Undoing: {}", e.title));
    match undo(&rep, &mut e) {
        Ok(()) => rep.log(Level::Ok, format!("{}: put back", e.title)),
        Err(err) => {
            rep.log(Level::Error, format!("{}: {err}", e.title));
            rep.update(|j| j.totals.errors += 1);
        }
    }
    rep.update(|j| {
        j.done = j.total;
        j.running = false;
    });
}

fn undo(rep: &Reporter, e: &mut Entry) -> Result<(), String> {
    if let (Action::Move, Some(to)) = (e.action, e.to.clone()) {
        if !to.exists() {
            return Err(format!("{} no longer exists.", to.display()));
        }
        check_space(&e.from, crate::winutil::folder_size(&to, None))?;
        let had_link = is_link(&e.from);
        if had_link {
            let points_here = fs::read_link(&e.from).is_ok_and(|t| t == to);
            if !points_here {
                return Err(format!("{} now links somewhere else.", e.from.display()));
            }
            fs::remove_dir(&e.from).map_err(|x| x.to_string())?;
        } else if e.from.exists() {
            return Err(format!("{} has been recreated. Rename or remove it first.", e.from.display()));
        }
        let changes = e.changes.clone();
        let mut warnings = Vec::new();
        let result = relocate(&to, &e.from, false, rep, &mut || {
            warnings = revert(&changes);
            Ok(())
        });
        for w in warnings {
            rep.log(Level::Warn, w);
        }
        if let Err(err) = result {
            if had_link && !e.from.exists() {
                let _ = junction::create(&to, &e.from);
            }
            return Err(err);
        }
    } else {
        for w in revert(&e.changes) {
            rep.log(Level::Warn, w);
        }
    }
    e.status = Status::Undone;
    history::put(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Risk;

    fn item(path: PathBuf, action: Action) -> Suggestion {
        Suggestion {
            id: "test".into(),
            title: "test".into(),
            size: 5,
            path,
            detail: String::new(),
            risk: Risk::Low,
            section: Section::File,
            options: vec![Action::Move, Action::Recycle, Action::Delete],
            action,
            selected: true,
            contents_only: false,
            prefix: None,
            min_age_hours: 0,
            link: false,
        }
    }

    #[test]
    fn refuses_protected_paths() {
        let rep = begin(&Default::default(), 0);
        let opts = Options { dest: None, link: false, redirect_caches: false, dry_run: false };
        for action in [Action::Move, Action::Recycle, Action::Delete] {
            let r = apply(&rep, &item(r"C:\Windows\System32".into(), action), &opts, false, &[]);
            assert_eq!(r.unwrap_err(), "This location is protected.");
        }
        for path in [r"C:/Windows/System32", r"C:\Windows\Temp\..\System32"] {
            let r = apply(&rep, &item(path.into(), Action::Delete), &opts, false, &[]);
            assert_eq!(r.unwrap_err(), "This location is protected.");
        }
    }

    #[test]
    fn scheduled_clean_refuses_other_actions() {
        let rep = begin(&Default::default(), 0);
        let opts = Options { dest: None, link: false, redirect_caches: false, dry_run: true };
        let ids = vec!["test".into()];
        for action in [Action::Delete, Action::Move, Action::EmptyBin, Action::HibernateOff, Action::Recycle, Action::DismCleanup, Action::Compact, Action::ClearClipboard, Action::SetPowerPlan, Action::SetVisualFx, Action::RemoveListing, Action::PermissionAllow, Action::PermissionDeny, Action::PermissionAsk, Action::PrivacyOn, Action::PrivacyOff, Action::DeviceForget, Action::DeviceRemove, Action::FeatureOn, Action::FeatureOff] {
            let mut s = item(crate::winutil::local_appdata().join("Temp"), action);
            s.options = vec![action];
            let r = apply(&rep, &s, &opts, true, &ids);
            assert!(r.is_err(), "{action:?} should be refused for scheduled cleanup");
        }
    }

    #[test]
    fn dry_run_leaves_a_temp_file() {
        let dir = crate::winutil::local_appdata().join("Temp").join("spaceshift-dry-run-test");
        let _ = fs::create_dir_all(&dir);
        let file = dir.join("keep.txt");
        fs::write(&file, "keep").unwrap();
        let mut s = item(dir.clone(), Action::Clean);
        s.id = "user_temp".into();
        s.options = vec![Action::Clean, Action::Delete];
        s.section = Section::Cache;
        s.contents_only = true;
        let job = Arc::new(Mutex::new(JobState::default()));
        run_job(
            job,
            vec![s],
            Options { dest: None, link: false, redirect_caches: false, dry_run: true },
            Confirm::from_review(),
        );
        assert!(file.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Puts one tiny file in the real Recycle Bin, so it only runs on request.
    #[test]
    #[ignore]
    fn recycles_a_file() {
        let p = std::env::temp_dir().join("spaceshift-recycle-test.txt");
        fs::write(&p, "hello").unwrap();
        recycle(&p).unwrap();
        assert!(!p.exists());
    }
}
