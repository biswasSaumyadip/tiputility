//! Sizes every folder on a drive once, so drilling down is instant.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use crate::model::lock;
use crate::winutil::is_cloud_only;

pub type Sizes = HashMap<PathBuf, u64>;

#[derive(Default)]
pub struct IndexState {
    pub running: bool,
    pub generation: u64,
    pub bytes: u64,
    pub unreadable: u64,
    pub sizes: Option<Arc<Sizes>>,
}

#[derive(Default)]
struct Queue {
    pending: Vec<PathBuf>,
    /// Folders queued or being read. Zero means finished.
    open: usize,
}

pub fn run_index(state: Arc<Mutex<IndexState>>, root: PathBuf, generation: u64) {
    let sizes = build(&root, &|bytes, unreadable| {
        let mut s = lock(&state);
        if s.generation == generation {
            s.bytes += bytes;
            s.unreadable += unreadable;
        }
    });
    let mut s = lock(&state);
    if s.generation == generation {
        s.sizes = Some(Arc::new(sizes));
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
                        match fs::read_dir(&dir) {
                            Ok(rd) => {
                                for e in rd.flatten() {
                                    let Ok(meta) = e.metadata() else { continue };
                                    if meta.file_type().is_symlink() {
                                        continue;
                                    }
                                    if meta.is_dir() {
                                        subdirs.push(e.path());
                                    } else if !is_cloud_only(&meta) {
                                        bytes += meta.len();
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
    let mut rows: Vec<Row> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            if meta.file_type().is_symlink() {
                return None;
            }
            let path = e.path();
            let size = match meta.is_dir() {
                true => sizes.get(&path).copied().unwrap_or(0),
                false if is_cloud_only(&meta) => 0,
                false => meta.len(),
            };
            let name = e.file_name().to_string_lossy().into_owned();
            Some(Row { name, path, is_dir: meta.is_dir(), size })
        })
        .collect();
    rows.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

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
