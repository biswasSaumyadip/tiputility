//! App name and data folders. Old SpaceShift paths stay readable after the rename.

use std::fs;
use std::path::PathBuf;

use crate::winutil::roaming_appdata;

pub const NAME: &str = "DiskWise";
pub const EXE: &str = "diskwise.exe";
pub const TASK: &str = "DiskWiseClean";
pub const ASIDE_SUFFIX: &str = ".diskwise-old";
pub const LEGACY_ASIDE_SUFFIX: &str = ".spaceshift-old";

pub fn data_dir() -> PathBuf {
    roaming_appdata().join(NAME)
}

pub fn migrate_legacy_data() {
    let old = roaming_appdata().join("SpaceShift");
    let new = data_dir();
    if old.is_dir() && !new.exists() {
        let _ = fs::rename(&old, &new);
    }
}
