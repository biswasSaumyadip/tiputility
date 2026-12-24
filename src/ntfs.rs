//! Fast NTFS folder sizes from the master file table. Needs administrator rights.

use std::collections::HashMap;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, SetFilePointerEx, FILE_BEGIN, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER};

use crate::explorer::Sizes;
use crate::winutil::{drive_root, wide};

const FILE_RECORD_IN_USE: u16 = 0x0001;
const FILE_RECORD_DIR: u16 = 0x0002;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_END: u32 = 0xFFFF_FFFF;
const ROOT_FRN: u64 = 5;

struct Volume {
    handle: HANDLE,
}

impl Drop for Volume {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.handle) };
    }
}

struct Node {
    parent: u64,
    name: String,
    size: u64,
    dir: bool,
    namespace: u8,
}

/// Folder sizes for an NTFS drive, or None if the volume cannot be read.
pub fn scan(letter: char, progress: &(dyn Fn(u64) + Sync)) -> Option<Sizes> {
    let vol = open_volume(letter)?;
    let info = volume_data(vol.handle)?;
    let record_size = info.BytesPerFileRecordSegment as usize;
    if record_size < 512 || info.BytesPerSector == 0 || info.BytesPerCluster == 0 {
        return None;
    }
    let first = read_clusters(vol.handle, info.MftStartLcn, info.BytesPerCluster, record_size)?;
    let mut record0 = first;
    apply_fixup(&mut record0, info.BytesPerSector as usize)?;
    let runs = mft_runs(&record0)?;
    let mut nodes: HashMap<u64, Node> = HashMap::new();
    let mut seen = 0u64;
    for_each_record(vol.handle, &runs, info.BytesPerCluster, record_size, info.MftValidDataLength as u64, |frn, raw| {
        seen += record_size as u64;
        if seen % (record_size as u64 * 4096) == 0 {
            progress(seen);
        }
        let mut rec = raw.to_vec();
        if apply_fixup(&mut rec, info.BytesPerSector as usize).is_none() {
            return;
        }
        if let Some(node) = parse_record(&rec) {
            nodes.entry(frn).and_modify(|old| {
                if better_name(node.namespace, old.namespace) {
                    old.parent = node.parent;
                    old.name = node.name.clone();
                    old.namespace = node.namespace;
                }
                if node.size > old.size {
                    old.size = node.size;
                }
                old.dir |= node.dir;
            }).or_insert(node);
        }
    })?;
    Some(roll_up(letter, &nodes))
}

fn open_volume(letter: char) -> Option<Volume> {
    let path = wide(format!(r"\\.\{}:", letter.to_ascii_uppercase()));
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(Volume { handle })
}

fn volume_data(handle: HANDLE) -> Option<NTFS_VOLUME_DATA_BUFFER> {
    let mut info = unsafe { std::mem::zeroed::<NTFS_VOLUME_DATA_BUFFER>() };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_GET_NTFS_VOLUME_DATA,
            null(),
            0,
            &mut info as *mut _ as *mut _,
            std::mem::size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
            &mut returned,
            null_mut(),
        )
    };
    (ok != 0).then_some(info)
}

fn read_clusters(handle: HANDLE, lcn: i64, cluster: u32, bytes: usize) -> Option<Vec<u8>> {
    if lcn < 0 {
        return None;
    }
    read_at(handle, lcn as u64 * cluster as u64, bytes)
}

fn read_at(handle: HANDLE, offset: u64, bytes: usize) -> Option<Vec<u8>> {
    let mut new_pos = 0i64;
    let ok = unsafe { SetFilePointerEx(handle, offset as i64, &mut new_pos, FILE_BEGIN) };
    if ok == 0 {
        return None;
    }
    let mut buf = vec![0u8; bytes];
    let mut read = 0u32;
    let ok = unsafe { ReadFile(handle, buf.as_mut_ptr(), bytes as u32, &mut read, null_mut()) };
    (ok != 0 && read as usize == bytes).then_some(buf)
}

fn apply_fixup(record: &mut [u8], sector: usize) -> Option<()> {
    if record.len() < 8 || &record[0..4] != b"FILE" || sector < 2 {
        return None;
    }
    let usa_off = u16::from_le_bytes(record[4..6].try_into().ok()?) as usize;
    let usa_count = u16::from_le_bytes(record[6..8].try_into().ok()?) as usize;
    if usa_count < 2 || usa_off + usa_count * 2 > record.len() {
        return None;
    }
    let usn = [record[usa_off], record[usa_off + 1]];
    for i in 1..usa_count {
        let end = i * sector;
        if end < 2 || end > record.len() {
            return None;
        }
        if record[end - 2] != usn[0] || record[end - 1] != usn[1] {
            return None;
        }
        record[end - 2] = record[usa_off + i * 2];
        record[end - 1] = record[usa_off + i * 2 + 1];
    }
    Some(())
}

fn mft_runs(record: &[u8]) -> Option<Vec<(i64, u64)>> {
    let attr = find_attr(record, ATTR_DATA, true)?;
    if record.get(attr + 8).copied()? == 0 {
        return None;
    }
    let run_off = u16::from_le_bytes(record.get(attr + 0x20..attr + 0x22)?.try_into().ok()?) as usize;
    decode_runs(record.get(attr + run_off..)?)
}

fn decode_runs(mut data: &[u8]) -> Option<Vec<(i64, u64)>> {
    let mut runs = Vec::new();
    let mut lcn = 0i64;
    while let Some((&header, rest)) = data.split_first() {
        if header == 0 {
            break;
        }
        let len_size = (header & 0x0F) as usize;
        let off_size = (header >> 4) as usize;
        if len_size == 0 || rest.len() < len_size + off_size {
            return None;
        }
        let mut len = 0u64;
        for i in 0..len_size {
            len |= (rest[i] as u64) << (8 * i);
        }
        let mut off = 0i64;
        if off_size > 0 {
            for i in 0..off_size {
                off |= (rest[len_size + i] as i64) << (8 * i);
            }
            let shift = 64 - off_size * 8;
            off = (off << shift) >> shift;
            lcn += off;
            runs.push((lcn, len));
        }
        data = &rest[len_size + off_size..];
    }
    (!runs.is_empty()).then_some(runs)
}

fn for_each_record(
    handle: HANDLE,
    runs: &[(i64, u64)],
    cluster: u32,
    record_size: usize,
    valid: u64,
    mut each: impl FnMut(u64, &[u8]),
) -> Option<()> {
    let mut frn = 0u64;
    let mut produced = 0u64;
    for &(lcn, clusters) in runs {
        if lcn < 0 || produced >= valid {
            continue;
        }
        let bytes = (clusters * cluster as u64).min(valid - produced) as usize;
        let chunk = 1024 * 1024 / record_size * record_size;
        let mut offset = 0usize;
        while offset < bytes {
            let take = (bytes - offset).min(chunk.max(record_size));
            let data = read_at(handle, lcn as u64 * cluster as u64 + offset as u64, take)?;
            for rec in data.chunks_exact(record_size) {
                each(frn, rec);
                frn += 1;
            }
            offset += take;
        }
        produced += bytes as u64;
    }
    Some(())
}

fn parse_record(record: &[u8]) -> Option<Node> {
    if record.len() < 0x18 || &record[0..4] != b"FILE" {
        return None;
    }
    let flags = u16::from_le_bytes(record[0x16..0x18].try_into().ok()?);
    if flags & FILE_RECORD_IN_USE == 0 {
        return None;
    }
    let base = u64::from_le_bytes(record[0x20..0x28].try_into().ok()?);
    if base != 0 {
        return None;
    }
    let mut name: Option<(u64, u8, String)> = None;
    let mut size = 0u64;
    let mut offset = u16::from_le_bytes(record[0x14..0x16].try_into().ok()?) as usize;
    while offset + 8 <= record.len() {
        let kind = u32::from_le_bytes(record[offset..offset + 4].try_into().ok()?);
        if kind == ATTR_END {
            break;
        }
        let len = u32::from_le_bytes(record[offset + 4..offset + 8].try_into().ok()?) as usize;
        if len < 16 || offset + len > record.len() {
            break;
        }
        let nonresident = record[offset + 8] != 0;
        let name_len = record[offset + 9];
        if kind == ATTR_FILE_NAME && !nonresident {
            if let Some(found) = parse_file_name(record, offset) {
                if name.as_ref().is_none_or(|(_, ns, _)| better_name(found.1, *ns)) {
                    name = Some(found);
                }
            }
        }
        if kind == ATTR_DATA && name_len == 0 {
            size = if nonresident {
                u64::from_le_bytes(record.get(offset + 0x30..offset + 0x38)?.try_into().ok()?)
            } else {
                u32::from_le_bytes(record.get(offset + 0x10..offset + 0x14)?.try_into().ok()?) as u64
            };
        }
        offset += len;
    }
    let (parent, namespace, file_name) = name?;
    Some(Node {
        parent,
        name: file_name,
        size: if flags & FILE_RECORD_DIR != 0 { 0 } else { size },
        dir: flags & FILE_RECORD_DIR != 0,
        namespace,
    })
}

fn parse_file_name(record: &[u8], attr: usize) -> Option<(u64, u8, String)> {
    let value_off = u16::from_le_bytes(record.get(attr + 0x14..attr + 0x16)?.try_into().ok()?) as usize;
    let value = record.get(attr + value_off..)?;
    if value.len() < 0x42 {
        return None;
    }
    let parent = u64::from_le_bytes(value[0..8].try_into().ok()?) & 0x0000_FFFF_FFFF_FFFF;
    let name_len = value[0x40] as usize;
    let namespace = value[0x41];
    let bytes = value.get(0x42..0x42 + name_len * 2)?;
    let mut wide = Vec::with_capacity(name_len);
    for chunk in bytes.chunks_exact(2) {
        wide.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    Some((parent, namespace, String::from_utf16_lossy(&wide)))
}

fn find_attr(record: &[u8], want: u32, unnamed: bool) -> Option<usize> {
    let mut offset = u16::from_le_bytes(record.get(0x14..0x16)?.try_into().ok()?) as usize;
    while offset + 8 <= record.len() {
        let kind = u32::from_le_bytes(record[offset..offset + 4].try_into().ok()?);
        if kind == ATTR_END {
            return None;
        }
        let len = u32::from_le_bytes(record[offset + 4..offset + 8].try_into().ok()?) as usize;
        if len < 16 || offset + len > record.len() {
            return None;
        }
        if kind == want && (!unnamed || record[offset + 9] == 0) {
            return Some(offset);
        }
        offset += len;
    }
    None
}

fn better_name(new: u8, old: u8) -> bool {
    rank(new) < rank(old)
}

fn rank(namespace: u8) -> u8 {
    match namespace {
        1 | 3 => 0,
        0 => 1,
        _ => 2,
    }
}

fn roll_up(letter: char, nodes: &HashMap<u64, Node>) -> Sizes {
    let root = drive_root(letter);
    let mut paths: HashMap<u64, PathBuf> = HashMap::new();
    paths.insert(ROOT_FRN, root.clone());
    for &frn in nodes.keys() {
        path_of(frn, nodes, &mut paths, &root, 0);
    }
    let mut sizes = Sizes::new();
    sizes.insert(root.clone(), 0);
    for node in nodes.values() {
        if node.dir || node.size == 0 {
            continue;
        }
        let Some(parent) = paths.get(&node.parent) else { continue };
        let mut current = parent.clone();
        loop {
            *sizes.entry(current.clone()).or_default() += node.size;
            if current == root || !current.pop() {
                break;
            }
        }
    }
    for (frn, node) in nodes {
        if node.dir {
            if let Some(path) = paths.get(frn) {
                sizes.entry(path.clone()).or_insert(0);
            }
        }
    }
    sizes
}

fn path_of(frn: u64, nodes: &HashMap<u64, Node>, paths: &mut HashMap<u64, PathBuf>, root: &PathBuf, depth: u32) -> Option<PathBuf> {
    if let Some(path) = paths.get(&frn) {
        return Some(path.clone());
    }
    if depth > 512 {
        return None;
    }
    let node = nodes.get(&frn)?;
    if node.name == "." || node.name.is_empty() {
        paths.insert(frn, root.clone());
        return Some(root.clone());
    }
    let parent = if node.parent == frn { root.clone() } else { path_of(node.parent, nodes, paths, root, depth + 1)? };
    let path = parent.join(&node.name);
    paths.insert(frn, path.clone());
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_runs_reads_length_and_offset() {
        // header 0x21, length 0x18, offset 0x34 0x12
        let runs = decode_runs(&[0x21, 0x18, 0x34, 0x12, 0x00]).unwrap();
        assert_eq!(runs, vec![(0x1234, 0x18)]);
    }

    #[test]
    fn ntfs_scan_matches_a_folder_walk_when_available() {
        let Some(sizes) = scan('E', &|_| {}) else { return };
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let walked = crate::winutil::folder_size(&root, None);
        let scanned = sizes.get(&root).copied().unwrap_or(0);
        let delta = walked.abs_diff(scanned);
        assert!(delta < walked / 5 + 8 * 1024 * 1024, "walked {walked}, scanned {scanned}");
    }
}
