//! The records a phone's secure processor keeps on one of its partitions:
//! whether they are all there as it wrote them, and when it is done
//! writing them.

use anyhow::{ensure, Context, Result};
use skyward_config::ProcessorRecord;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

/// How often the records are read again while they are waited on.
const AGAIN: Duration = Duration::from_millis(50);

/// Refuse unless `folder` holds each of `records` as the secure processor
/// left it: a file of its length, `owner`'s, with something in it. The
/// processor makes records anew where they are missing, and what it kept
/// in the old ones is gone then.
pub fn check(folder: &Path, records: &[ProcessorRecord], owner: u32) -> Result<()> {
    for record in records {
        let path = folder.join(&record.name);
        let meta = fs::symlink_metadata(&path).with_context(|| format!("look at {}", path.display()))?;
        ensure!(meta.is_file(), "{} is no file", path.display());
        ensure!(meta.len() == record.bytes, "{} is {} bytes long, not {}", path.display(), meta.len(), record.bytes);
        ensure!(meta.uid() == owner, "{} belongs to {}, not {owner}", path.display(), meta.uid());
        let held = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        ensure!(held.iter().any(|b| *b != 0), "{} holds nothing", path.display());
    }
    Ok(())
}

/// What `folder` holds of `records` now.
pub fn read(folder: &Path, records: &[ProcessorRecord]) -> Result<Vec<Vec<u8>>> {
    records
        .iter()
        .map(|record| {
            let path = folder.join(&record.name);
            fs::read(&path).with_context(|| format!("read {}", path.display()))
        })
        .collect()
}

/// Wait until what `read` gives has stayed the same for `quiet`, and say
/// whether it did within `most`. One that cannot be read counts as being
/// written.
pub fn settled(read: impl Fn() -> Result<Vec<Vec<u8>>>, quiet: Duration, most: Duration) -> bool {
    let started = Instant::now();
    let (mut last, mut since) = (read().ok(), Instant::now());
    loop {
        if last.is_some() && since.elapsed() >= quiet {
            return true;
        }
        if started.elapsed() >= most {
            return false;
        }
        thread::sleep(AGAIN);
        let now = read().ok();
        if now.is_none() || now != last {
            (last, since) = (now, Instant::now());
        }
    }
}

/// Whether what `read` gives comes to differ from `before` within `most`.
pub fn changed(read: impl Fn() -> Result<Vec<Vec<u8>>>, before: &[Vec<u8>], most: Duration) -> bool {
    let started = Instant::now();
    loop {
        if read().is_ok_and(|now| now != before) {
            return true;
        }
        if started.elapsed() >= most {
            return false;
        }
        thread::sleep(AGAIN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn records() -> Vec<ProcessorRecord> {
        ["1_0", "1_1"].map(|name| ProcessorRecord { name: name.into(), bytes: 4 }).to_vec()
    }

    #[test]
    fn records_are_taken_only_whole() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path();
        let owner = fs::metadata(at).unwrap().uid();
        fs::write(at.join("1_0"), [0, 0, 0, 1]).unwrap();
        assert!(check(at, &records(), owner).is_err(), "one copy is missing");
        fs::write(at.join("1_1"), [0, 0, 0, 2]).unwrap();
        check(at, &records(), owner).unwrap();
        assert_eq!(read(at, &records()).unwrap(), [[0, 0, 0, 1], [0, 0, 0, 2]], "each in its place");
        assert!(check(at, &records(), owner + 1).is_err(), "another account's");
        for (wrong, why) in [(&[1u8, 2, 3][..], "cut short"), (&[0; 4], "empty")] {
            fs::write(at.join("1_1"), wrong).unwrap();
            assert!(check(at, &records(), owner).is_err(), "{why}");
        }
        fs::remove_file(at.join("1_1")).unwrap();
        std::os::unix::fs::symlink(at.join("1_0"), at.join("1_1")).unwrap();
        assert!(check(at, &records(), owner).is_err(), "a link stands in for it");
    }

    #[test]
    fn writing_is_over_once_nothing_changes_for_a_while() {
        let (quiet, most) = (Duration::from_millis(200), Duration::from_secs(5));
        let reads = Cell::new(0u8);
        let writes_three = || {
            reads.set(reads.get().saturating_add(1));
            match reads.get() {
                2 => anyhow::bail!("being renamed"),
                n => Ok(vec![vec![n.min(4)]]),
            }
        };
        assert!(settled(writes_three, quiet, most));
        assert!(reads.get() > 4, "not before the last write");
        let goes_on = || {
            reads.set(reads.get().wrapping_add(1));
            Ok(vec![vec![reads.get()]])
        };
        assert!(!settled(goes_on, quiet, Duration::from_millis(400)), "it is told where it never is");
    }

    #[test]
    fn a_try_shows_as_a_change() {
        let before = vec![vec![1u8]];
        assert!(changed(|| Ok(vec![vec![2]]), &before, Duration::ZERO));
        assert!(!changed(|| Ok(vec![vec![1]]), &before, Duration::from_millis(60)));
    }
}
