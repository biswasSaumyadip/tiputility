//! Sizes every folder on a drive once, so drilling down is instant.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FindClose, FindFirstFileExW, FindNextFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT, FIND_FIRST_EX_LARGE_FETCH,
    FindExInfoBasic, FindExSearchNameMatch, WIN32_FIND_DATAW,
};

use crate::model::lock;
use crate::winutil::{drive_of, wide};

pub type Sizes = HashMap<PathBuf, u64>;

#[derive(Default)]
pub struct IndexState {
    pub running: bool,
    pub generation: u64,
    pub bytes: u64,
    pub unreadable: u64,
    pub sizes: Option<Arc<Sizes>>,
    pub fast: bool,
}

#[derive(Default)]
struct Queue {
    pending: Vec<PathBuf>,
    /// Folders queued or being read. Zero means finished.
    open: usize,
}

pub fn run_index(state: Arc<Mutex<IndexState>>, root: PathBuf, generation: u64) {
    let letter = drive_of(&root);
    let fast = letter.and_then(|letter| {
        crate::ntfs::scan(letter, &|bytes| {
            let mut s = lock(&state);
            if s.generation == generation {
                s.bytes = bytes;
            }
        })
    });
    let (sizes, fast) = if let Some(sizes) = fast {
        (sizes, true)
    } else {
        (
            build(&root, &|bytes, unreadable| {
                let mut s = lock(&state);
                if s.generation == generation {
                    s.bytes += bytes;
                    s.unreadable += unreadable;
                }
            }),
            false,
        )
    };
    let mut s = lock(&state);
    if s.generation == generation {
        s.sizes = Some(Arc::new(sizes));
        s.fast = fast;
        s.running = false;
    }
}

fn build(root: &Path, progress: &(dyn Fn(u64, u64) + Sync)) -> Sizes {
    let queue = Mutex::new(Queue { pending: vec![root.to_path_buf()], open: 1 });
    let ready = Condvar::new();
    let workers = thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    let own: Vec<(PathBuf, u64)> = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let mut q = lock(&queue);
                        while q.pending.is_empty() && q.open > 0 {
                            q = ready.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                        let Some(dir) = q.pending.pop() else { break };
                        drop(q);

                        let mut bytes = 0;
                        let mut subdirs = Vec::new();
                        let mut unreadable = 0;
                        match list_dir(&dir) {
                            Ok(entries) => {
                                for (path, is_dir, size, cloud) in entries {
                                    if is_dir {
                                        subdirs.push(path);
                                    } else if !cloud {
                                        bytes += size;
                                    }
                                }
                            }
                            Err(_) => unreadable = 1,
                        }
                        progress(bytes, unreadable);
                        local.push((dir, bytes));

                        let mut q = lock(&queue);
                        q.open += subdirs.len();
                        q.open -= 1;
                        q.pending.append(&mut subdirs);
                        drop(q);
                        ready.notify_all();
                    }
                    local
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });

    let mut total: Sizes = HashMap::with_capacity(own.len());
    for (dir, bytes) in own {
        for a in dir.ancestors() {
            *total.entry(a.to_path_buf()).or_default() += bytes;
            if a == root {
                break;
            }
        }
    }
    total
}

#[derive(Clone)]
pub struct Row {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
}

pub fn list(dir: &Path, sizes: &Sizes) -> Vec<Row> {
    let mut rows: Vec<Row> = list_dir(dir)
        .into_iter()
        .flatten()
        .map(|(path, is_dir, size, cloud)| {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let size = if is_dir {
                sizes.get(&path).copied().unwrap_or(0)
            } else if cloud {
                0
            } else {
                size
            };
            Row { name, path, is_dir, size }
        })
        .collect();
    rows.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    rows
}

pub fn read_dir(dir: &Path) -> std::io::Result<Vec<(PathBuf, bool, u64, bool)>> {
    list_dir(dir)
}

fn list_dir(dir: &Path) -> std::io::Result<Vec<(PathBuf, bool, u64, bool)>> {
    let pattern = wide(dir.join("*"));
    let mut data = unsafe { std::mem::zeroed::<WIN32_FIND_DATAW>() };
    let handle = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let mut out = Vec::new();
    loop {
        if let Some(entry) = from_find(dir, &data) {
            out.push(entry);
        }
        let more = unsafe { FindNextFileW(handle, &mut data) };
        if more == 0 {
            break;
        }
    }
    unsafe { FindClose(handle) };
    Ok(out)
}

fn from_find(dir: &Path, data: &WIN32_FIND_DATAW) -> Option<(PathBuf, bool, u64, bool)> {
    let name = wchar_name(&data.cFileName);
    if name == "." || name == ".." {
        return None;
    }
    let attr = data.dwFileAttributes;
    if attr & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let is_dir = attr & FILE_ATTRIBUTE_DIRECTORY != 0;
    let size = ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64;
    let cloud = attr & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_OFFLINE) != 0;
    Some((dir.join(name), is_dir, size, cloud))
}

fn wchar_name(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn totals_roll_up() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"target\index-test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(r"a\b")).unwrap();
        fs::write(root.join("x"), [0; 10]).unwrap();
        fs::write(root.join(r"a\y"), [0; 20]).unwrap();
        fs::write(root.join(r"a\b\z"), [0; 30]).unwrap();
        let sizes = build(&root, &|_, _| {});
        assert_eq!((sizes[&root], sizes[&root.join("a")], sizes[&root.join(r"a\b")]), (60, 50, 30));
        let rows = list(&root, &sizes);
        assert_eq!((rows[0].name.as_str(), rows[0].size, rows[1].size), ("a", 50, 10));
        fs::remove_dir_all(&root).unwrap();
    }
}
