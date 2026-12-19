//! The mark an install script leaves on a phone without A/B slots while it
//! runs, in the cache partition: such a phone has one copy of each
//! partition, and a script cut off by a restart, an empty battery or the
//! cable coming out leaves them half written, a system that may not start.
//! The mark is made before the script writes anything and taken away only
//! once it ends well, so that the recovery, started again, can tell the
//! last install did not finish, and say to install the package again
//! before starting the system. A phone with slots installs to the other
//! slot and keeps the one that works.
//!
//! Restoring a backup leaves a mark of its own the same way: a system
//! installed after a restore was cut off does not finish it where it had
//! gone on to the data partition, so the install's going away does not
//! take the restore's with it.

use anyhow::{Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;

/// Where an install's mark lies under the cache partition's mount point.
pub const MARK: &str = "recovery/skyward-unfinished";

/// Where a restore's lies, beside it.
pub const RESTORE_MARK: &str = "recovery/skyward-restoring";

/// The line a restore's mark holds once it goes on to what no system
/// installed writes over, such as the data partition: only restoring
/// again, or a factory reset, makes that whole then.
const PAST_SYSTEM: &str = "past=system";

fn folder(path: &Path) -> &Path {
    path.parent().expect("a mark is in a folder")
}

/// Leave the mark at `mark` under `cache`: what was installed, or `restore`,
/// `size` bytes, and when, at `now` seconds since 1970. The mark and its
/// folder are synced, so a restart right after finds it.
pub fn begin(cache: &Path, mark: &str, what: &str, size: u64, now: u64) -> Result<()> {
    let path = cache.join(mark);
    let dir = folder(&path);
    fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
    let mut file = File::create(&path).with_context(|| format!("make {}", path.display()))?;
    writeln!(file, "what={what}\nsize={size}\nstarted={now}").with_context(|| format!("write {}", path.display()))?;
    file.sync_all().with_context(|| format!("sync {}", path.display()))?;
    File::open(dir).and_then(|d| d.sync_all()).with_context(|| format!("sync {}", dir.display()))
}

/// Have the mark at `mark` under `cache` say what it did, `said`, before work
/// that came to nothing took its place.
pub fn put_back(cache: &Path, mark: &str, said: &str) -> Result<()> {
    let path = cache.join(mark);
    let mut file = File::create(&path).with_context(|| format!("make {}", path.display()))?;
    file.write_all(said.as_bytes()).and_then(|()| file.sync_all()).with_context(|| format!("write {}", path.display()))
}

/// Note in the mark of the restore under way, under `cache`, that it goes
/// on to what no system installed writes over.
pub fn past_system(cache: &Path) -> Result<()> {
    let path = cache.join(RESTORE_MARK);
    let mut file = OpenOptions::new().append(true).open(&path).with_context(|| format!("open {}", path.display()))?;
    writeln!(file, "{PAST_SYSTEM}").with_context(|| format!("write {}", path.display()))?;
    file.sync_all().with_context(|| format!("sync {}", path.display()))
}

/// A system was installed whole: a restore cut off before it went on past
/// the system's partitions has nothing left half written, so its mark goes.
pub fn system_installed(cache: &Path) -> Result<()> {
    match found(cache, RESTORE_MARK) {
        Some(mark) if !mark.lines().any(|line| line == PAST_SYSTEM) => end(cache, RESTORE_MARK),
        _ => Ok(()),
    }
}

/// Take the mark at `mark` under `cache` away, the install or the restore
/// having ended well. None there is no error.
pub fn end(cache: &Path, mark: &str) -> Result<()> {
    let path = cache.join(mark);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("remove {}", path.display())),
    }
    let dir = folder(&path);
    File::open(dir).and_then(|d| d.sync_all()).with_context(|| format!("sync {}", dir.display()))
}

/// What the mark at `mark` under `cache` says, where an install or a
/// restore did not finish.
pub fn found(cache: &Path, mark: &str) -> Option<String> {
    fs::read_to_string(cache.join(mark)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_stays_until_the_install_ends_well() {
        let cache = tempfile::tempdir().unwrap();
        assert_eq!(found(cache.path(), MARK), None);
        end(cache.path(), MARK).unwrap();
        begin(cache.path(), MARK, "sideload", 6_600_000_000, 1_765_700_000).unwrap();
        assert_eq!(found(cache.path(), MARK).unwrap(), "what=sideload\nsize=6600000000\nstarted=1765700000\n");
        begin(cache.path(), MARK, "sideload", 45_000_000, 1_765_700_100).unwrap();
        assert!(found(cache.path(), MARK).unwrap().contains("size=45000000"), "a second install marks over the first");
        end(cache.path(), MARK).unwrap();
        assert_eq!(found(cache.path(), MARK), None);
    }

    #[test]
    fn a_restores_mark_outlasts_a_system_installed_once_it_came_to_the_data_partition() {
        let cache = tempfile::tempdir().unwrap();
        system_installed(cache.path()).unwrap();
        begin(cache.path(), RESTORE_MARK, "restore", 46_000_000_000, 1_766_000_000).unwrap();
        begin(cache.path(), MARK, "sideload", 6_600_000_000, 1_766_000_100).unwrap();
        end(cache.path(), MARK).unwrap();
        assert!(found(cache.path(), RESTORE_MARK).is_some(), "an install ending well takes its own away");
        system_installed(cache.path()).unwrap();
        assert_eq!(found(cache.path(), RESTORE_MARK), None, "cut off in the system, which is whole again");
        begin(cache.path(), RESTORE_MARK, "restore", 46_000_000_000, 1_766_000_200).unwrap();
        past_system(cache.path()).unwrap();
        system_installed(cache.path()).unwrap();
        let mark = found(cache.path(), RESTORE_MARK).unwrap();
        assert_eq!(mark, "what=restore\nsize=46000000000\nstarted=1766000200\npast=system\n", "the data partition is part written still");
        end(cache.path(), RESTORE_MARK).unwrap();
        assert_eq!(found(cache.path(), RESTORE_MARK), None);
    }

    #[test]
    fn a_mark_that_cannot_be_made_is_an_error() {
        let cache = tempfile::tempdir().unwrap();
        fs::write(cache.path().join("recovery"), "a file where the folder goes").unwrap();
        assert!(begin(cache.path(), MARK, "sideload", 1, 1).is_err());
        assert!(past_system(cache.path()).is_err(), "there is no restore under way to note it of");
    }
}
