//! Move a file or folder to another drive without ever risking the only copy.
//!
//! Copy, set the original aside, verify, link, redirect apps, and only then delete.
//! Any failure before the last step puts everything back.

use std::cell::Cell;
use std::ffi::c_void;
use std::fs;
use std::io;
use std::os::windows::fs::{symlink_file, MetadataExt};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::Duration;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{
    CopyFileExW, SetFileAttributesW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
};

use crate::winutil::{is_cloud_only, is_reparse, remove_tree, wide};

pub trait Progress {
    fn bytes(&self, n: u64);
    fn cancelled(&self) -> bool;
    fn warn(&self, message: String);
}

struct CopyCtx<'a> {
    progress: &'a dyn Progress,
    last: Cell<u64>,
}

unsafe extern "system" fn on_chunk(
    _total: i64,
    done: i64,
    _stream_size: i64,
    _stream_done: i64,
    _stream: u32,
    _reason: u32,
    _src: HANDLE,
    _dst: HANDLE,
    data: *const c_void,
) -> u32 {
    let ctx = &*(data as *const CopyCtx);
    let done = done.max(0) as u64;
    ctx.progress.bytes(done.saturating_sub(ctx.last.replace(done)));
    u32::from(ctx.progress.cancelled())
}

/// Prefix that lifts the 260-character path limit.
fn long(path: &Path) -> Vec<u16> {
    let s = path.to_string_lossy();
    if s.starts_with(r"\\") {
        wide(path)
    } else {
        wide(format!(r"\\?\{s}"))
    }
}

fn copy_file(src: &Path, dest: &Path, progress: &dyn Progress) -> Result<(), String> {
    let ctx = CopyCtx { progress, last: Cell::new(0) };
    let ok = unsafe {
        CopyFileExW(
            long(src).as_ptr(),
            long(dest).as_ptr(),
            Some(on_chunk),
            &ctx as *const CopyCtx as *const c_void,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if progress.cancelled() {
        return Err("Cancelled.".into());
    }
    Err(format!("Could not copy {}: {err}", src.display()))
}

fn copy_all(src: &Path, dest: &Path, progress: &dyn Progress) -> Result<(), String> {
    let show = |p: &Path, e: io::Error| format!("Could not read {}: {e}", p.display());
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| show(parent, e))?;
    }
    if !src.is_dir() {
        return copy_file(src, dest, progress);
    }
    let mut links = Vec::new();
    let mut stack = vec![(src.to_path_buf(), dest.to_path_buf())];
    while let Some((from, to)) = stack.pop() {
        fs::create_dir(&to).map_err(|e| format!("Could not create {}: {e}", to.display()))?;
        if let Ok(meta) = fs::metadata(&from) {
            let keep = meta.file_attributes()
                & (FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
            if keep != 0 {
                unsafe { SetFileAttributesW(long(&to).as_ptr(), keep) };
            }
        }
        for entry in fs::read_dir(&from).map_err(|e| show(&from, e))? {
            if progress.cancelled() {
                return Err("Cancelled.".into());
            }
            let entry = entry.map_err(|e| show(&from, e))?;
            let path = entry.path();
            let target = to.join(entry.file_name());
            let meta = entry.metadata().map_err(|e| show(&path, e))?;
            if meta.file_type().is_symlink() {
                links.push((path, target));
            } else if meta.is_dir() {
                stack.push((path, target));
            } else if is_reparse(&meta) || is_cloud_only(&meta) {
                return Err(format!(
                    "{} is an online-only or special file, so this can't be moved safely.",
                    path.display()
                ));
            } else {
                copy_file(&path, &target, progress)?;
            }
        }
    }
    // Links go last so everything they point at already exists.
    for (from, to) in links {
        copy_link(&from, &to, src, dest, progress)?;
    }
    Ok(())
}

/// Recreate a link. Links into the moved folder are pointed at its new home.
fn copy_link(
    from: &Path,
    to: &Path,
    old_root: &Path,
    new_root: &Path,
    progress: &dyn Progress,
) -> Result<(), String> {
    let fail = |e: io::Error| format!("Could not recreate link {}: {e}", from.display());
    let mut target = fs::read_link(from).map_err(fail)?;
    if target.is_relative() {
        target = from.parent().unwrap_or(old_root).join(target);
    }
    if !target.exists() {
        progress.warn(format!("Skipped a link that was already broken: {}", from.display()));
        return Ok(());
    }
    let target = rebase(&target, old_root, new_root);
    let meta = fs::symlink_metadata(from).map_err(fail)?;
    if meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
        junction::create(&target, to).map_err(fail)
    } else {
        // File links need Developer Mode or admin; a plain copy works the same for reading.
        symlink_file(&target, to).or_else(|_| fs::copy(from, to).map(|_| ())).map_err(fail)
    }
}

pub fn rebase(path: &Path, old_root: &Path, new_root: &Path) -> PathBuf {
    let p: Vec<_> = path.components().collect();
    let r: Vec<_> = old_root.components().collect();
    let inside = p.len() >= r.len()
        && r.iter().zip(&p).all(|(a, b)| a.as_os_str().eq_ignore_ascii_case(b.as_os_str()));
    if inside {
        p[r.len()..].iter().fold(new_root.to_path_buf(), |acc, c| acc.join(c))
    } else {
        path.to_path_buf()
    }
}

/// Every file must exist in the copy with the same size.
fn verify(src: &Path, dest: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            verify(&entry.path(), &dest.join(entry.file_name()))?;
        }
        return Ok(());
    }
    match fs::metadata(dest) {
        Ok(copy) if copy.len() == meta.len() => Ok(()),
        _ => Err(format!("The copy of {} doesn't match the original.", src.display())),
    }
}

fn rename_retry(from: &Path, to: &Path) -> io::Result<()> {
    let mut last = fs::rename(from, to);
    for _ in 0..5 {
        if last.is_ok() {
            break;
        }
        sleep(Duration::from_millis(200));
        last = fs::rename(from, to);
    }
    last
}

fn aside_path(src: &Path) -> PathBuf {
    let mut name = src.file_name().unwrap_or_default().to_os_string();
    name.push(crate::brand::ASIDE_SUFFIX);
    src.with_file_name(name)
}

fn legacy_aside_path(src: &Path) -> PathBuf {
    let mut name = src.file_name().unwrap_or_default().to_os_string();
    name.push(crate::brand::LEGACY_ASIDE_SUFFIX);
    src.with_file_name(name)
}

/// Returns how many files could not be removed from the old location.
/// `commit` redirects apps; if it fails it must undo its own changes.
pub fn relocate(
    src: &Path,
    dest: &Path,
    link: bool,
    progress: &dyn Progress,
    commit: &mut dyn FnMut() -> Result<(), String>,
) -> Result<u64, String> {
    let aside = aside_path(src);
    if fs::symlink_metadata(&aside).is_ok() {
        return Err(format!("{} is left from an interrupted move. Check it first.", aside.display()));
    }
    let legacy = legacy_aside_path(src);
    if fs::symlink_metadata(&legacy).is_ok() {
        return Err(format!("{} is left from an interrupted move. Check it first.", legacy.display()));
    }
    if fs::symlink_metadata(dest).is_ok() {
        return Err(format!("{} already exists.", dest.display()));
    }
    // Windows refuses to rename a folder with open files, so this finds problems up front.
    let in_use = |e: io::Error| {
        format!("{} is in use or locked. Close programs using it and try again. ({e})", src.display())
    };
    fs::rename(src, &aside).map_err(in_use)?;
    rename_retry(&aside, src)
        .map_err(|e| format!("The original is safe but now at {}: {e}", aside.display()))?;

    let discard_copy = || {
        let r = remove_tree(dest, None, false);
        if r.failed > 0 {
            progress.warn(format!("Part of the unused copy remains at {}", dest.display()));
        }
    };
    if let Err(e) = copy_all(src, dest, progress) {
        discard_copy();
        return Err(e);
    }
    if let Err(e) = rename_retry(src, &aside) {
        discard_copy();
        return Err(in_use(e));
    }

    let finish = (|| {
        verify(&aside, dest)?;
        if link {
            junction::create(dest, src).map_err(|e| format!("Could not create the link: {e}"))?;
        }
        commit()
    })();
    if let Err(e) = finish {
        if fs::symlink_metadata(src).is_ok() {
            let _ = fs::remove_dir(src);
        }
        return match rename_retry(&aside, src) {
            Ok(()) => {
                discard_copy();
                Err(e)
            }
            Err(re) => Err(format!("{e} The original is safe at {} ({re}).", aside.display())),
        };
    }
    Ok(remove_tree(&aside, None, false).failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Quiet {
        copied: Cell<u64>,
        cancel: Cell<bool>,
        warnings: RefCell<Vec<String>>,
    }
    impl Progress for Quiet {
        fn bytes(&self, n: u64) {
            self.copied.set(self.copied.get() + n);
        }
        fn cancelled(&self) -> bool {
            self.cancel.get()
        }
        fn warn(&self, m: String) {
            self.warnings.borrow_mut().push(m);
        }
    }

    /// Source in %TEMP% (C:), destination beside the crate (E:), like a real move.
    fn setup(name: &str) -> (PathBuf, PathBuf) {
        let src = std::env::temp_dir().join(format!("spaceshift-test-{name}"));
        let dest = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("move-{name}"));
        for p in [&src, &dest, &aside_path(&src), &legacy_aside_path(&src)] {
            remove_tree(p, None, false);
        }
        fs::create_dir_all(src.join(r"apps\tool\1.0")).unwrap();
        fs::write(src.join(r"apps\tool\1.0\tool.txt"), "hello").unwrap();
        let ro = src.join("readonly.txt");
        fs::write(&ro, "ro").unwrap();
        let mut perm = fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&ro, perm).unwrap();
        // The layout Scoop uses: apps\tool\current -> apps\tool\1.0
        junction::create(src.join(r"apps\tool\1.0"), src.join(r"apps\tool\current")).unwrap();
        (src, dest)
    }

    #[test]
    fn moves_links_and_comes_back() {
        let (src, dest) = setup("roundtrip");
        let p = Quiet::default();
        assert_eq!(relocate(&src, &dest, true, &p, &mut || Ok(())).unwrap(), 0);
        assert_eq!(p.copied.get(), 7);
        // Inner link follows the move, and the old path still works.
        let inner = fs::read_link(dest.join(r"apps\tool\current")).unwrap();
        assert!(inner.starts_with(&dest), "{}", inner.display());
        assert_eq!(fs::read_to_string(src.join(r"apps\tool\current\tool.txt")).unwrap(), "hello");
        assert!(fs::symlink_metadata(aside_path(&src)).is_err());

        fs::remove_dir(&src).unwrap();
        relocate(&dest, &src, false, &p, &mut || Ok(())).unwrap();
        assert!(!dest.exists());
        let inner = fs::read_link(src.join(r"apps\tool\current")).unwrap();
        assert!(inner.starts_with(&src), "{}", inner.display());
        remove_tree(&src, None, false);
    }

    #[test]
    fn rolls_back_when_redirect_fails() {
        let (src, dest) = setup("rollback");
        let r = relocate(&src, &dest, true, &Quiet::default(), &mut || Err("nope".into()));
        assert_eq!(r.unwrap_err(), "nope");
        assert!(!is_linkish(&src));
        assert_eq!(fs::read_to_string(src.join(r"apps\tool\current\tool.txt")).unwrap(), "hello");
        assert!(!dest.exists());
        remove_tree(&src, None, false);
    }

    #[test]
    fn cancel_and_locked_files_change_nothing() {
        let (src, dest) = setup("cancel");
        let p = Quiet::default();
        p.cancel.set(true);
        assert!(relocate(&src, &dest, false, &p, &mut || Ok(())).is_err());
        assert!(src.join("readonly.txt").exists() && !dest.exists());

        let open = fs::File::open(src.join(r"apps\tool\1.0\tool.txt")).unwrap();
        let r = relocate(&src, &dest, false, &Quiet::default(), &mut || Ok(()));
        drop(open);
        assert!(r.unwrap_err().contains("in use"));
        assert!(src.join("readonly.txt").exists() && !dest.exists());
        remove_tree(&src, None, false);
    }

    #[test]
    fn delete_does_not_follow_links() {
        let (src, dest) = setup("links");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("keep.txt"), "keep").unwrap();
        junction::create(&dest, src.join("outside")).unwrap();
        let r = remove_tree(&src, None, false);
        assert_eq!((r.failed, r.bytes), (0, 7));
        assert!(!src.exists() && dest.join("keep.txt").exists());
        remove_tree(&dest, None, false);
    }

    fn is_linkish(p: &Path) -> bool {
        crate::winutil::is_link(p)
    }
}
