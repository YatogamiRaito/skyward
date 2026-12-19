//! What the kernel kept of the starts before this one, kept on the cache
//! partition: its log of them (`/proc/last_kmsg`, on a Samsung phone) and
//! the records of pstore. Both are in memory alone, so a phone that did
//! not start, and starts once it is reset and installed again, has lost
//! why by then. A factory reset keeps these with the recovery's other logs.
//!
//! Samsung's `/proc/reset_reason`, `reset_summary`, `reset_history` and
//! `auto_comment` are left alone: their drivers write to the phone's debug
//! partition as they are read, and the installed system then finds them
//! read already.

use anyhow::{Context, Result};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// The folder of the cache partition the recovery's logs are in.
const FOLDER: &str = "recovery";

/// The records, the newest first: one for each of the last times the
/// recovery started and found some. Named as the logs a reset keeps are.
const NAMES: [&str; 3] = ["last_start.gz", "last_start.1.gz", "last_start.2.gz"];

/// Where a record is written before it takes its name.
const NEW: &str = "new_start.gz";

/// The most a record takes on the partition: less than a reset keeps of a
/// log, which would cut a longer one short.
const MOST: usize = 500 << 10;

/// The most of a record that is read back, whatever the file says.
const MOST_READ: u64 = 64 << 20;

/// The records as one text, each under a line with its name; empty where
/// none holds anything. What names the phone or its owner is taken out, as
/// from logs exported.
pub fn text(records: &[(String, Vec<u8>)]) -> String {
    let mut text = String::new();
    for (name, held) in records.iter().filter(|(_, held)| !held.is_empty()) {
        text.push_str(&format!("===== {name} =====\n"));
        text.push_str(&crate::redact::redact(&String::from_utf8_lossy(held)));
        if !text.ends_with('\n') {
            text.push('\n');
        }
    }
    text
}

fn packed(text: &[u8]) -> Result<Vec<u8>> {
    let mut to = GzEncoder::new(Vec::new(), Compression::default());
    to.write_all(text)?;
    Ok(to.finish()?)
}

/// `text` packed into `most` bytes at most: its end where it does not fit
/// whole, as a log ends with what stopped the phone.
fn packed_within(text: &str, most: usize) -> Result<Vec<u8>> {
    let mut text = text.as_bytes();
    loop {
        let held = packed(text)?;
        if held.len() <= most {
            return Ok(held);
        }
        // A little under what the size says would fit, as the end may pack
        // less well than the whole.
        let keep = (text.len() as u64 * most as u64 / held.len() as u64 * 9 / 10) as usize;
        text = &text[text.len() - keep..];
    }
}

fn unpacked(path: &Path) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut held = Vec::new();
    GzDecoder::new(file).take(MOST_READ).read_to_end(&mut held).with_context(|| format!("read {}", path.display()))?;
    Ok(held)
}

/// Keep `text` under `cache` as the newest record, those before it each
/// moving on a place and the oldest going; whether it was, as the same one
/// is not kept again, and neither is an empty one.
pub fn keep(cache: &Path, text: &str) -> Result<bool> {
    keep_within(cache, text, MOST)
}

fn keep_within(cache: &Path, text: &str, most: usize) -> Result<bool> {
    if text.is_empty() {
        return Ok(false);
    }
    let dir = cache.join(FOLDER);
    let held = packed_within(text, most)?;
    if fs::read(dir.join(NAMES[0])).is_ok_and(|newest| newest == held) {
        return Ok(false);
    }
    fs::create_dir_all(&dir).with_context(|| format!("make {}", dir.display()))?;
    let new = dir.join(NEW);
    let written = File::create(&new).and_then(|mut file| {
        file.write_all(&held)?;
        file.sync_all()
    });
    if let Err(e) = written {
        // A partition with no room keeps the records it has.
        let _ = fs::remove_file(&new);
        return Err(e).with_context(|| format!("write {}", new.display()));
    }
    for (older, newer) in NAMES.iter().skip(1).zip(NAMES).rev() {
        move_on(&dir.join(newer), &dir.join(older))?;
    }
    move_on(&new, &dir.join(NAMES[0]))?;
    File::open(&dir).and_then(|d| d.sync_all()).with_context(|| format!("sync {}", dir.display()))?;
    Ok(true)
}

/// Rename `from` as `to`, over what is there; one not there is no error.
fn move_on(from: &Path, to: &Path) -> Result<()> {
    match fs::rename(from, to) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e).with_context(|| format!("rename {}", from.display())),
        _ => Ok(()),
    }
}

/// The records kept under `cache`, the newest first.
pub fn kept(cache: &Path) -> Vec<PathBuf> {
    NAMES.iter().map(|name| cache.join(FOLDER).join(name)).filter(|path| path.is_file()).collect()
}

/// The record at `path`, with the name it goes by once it is unpacked.
pub fn read(path: &Path) -> Result<(String, Vec<u8>)> {
    let name = path.file_stem().context("a record has a name")?.to_string_lossy().into_owned();
    Ok((format!("{name}.log"), unpacked(path)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, held: &str) -> (String, Vec<u8>) {
        (name.into(), held.as_bytes().to_vec())
    }

    /// A text that does not pack well, `n` lines long.
    fn noise(n: u64) -> String {
        (0..n).map(|i| format!("{:016x}\n", (i + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(i as u32 % 64))).collect()
    }

    #[test]
    fn the_records_are_one_text_without_what_names_the_phone() {
        let held = text(&[record("last_kmsg", "wlan 02:11:22:33:44:55 up"), record("empty", ""), record("pstore/dmesg-ramoops-0", "Kernel panic\n")]);
        assert!(held.starts_with("===== last_kmsg =====\nwlan "), "{held}");
        assert!(!held.contains("02:11:22:33:44:55"), "{held}");
        assert!(held.ends_with("up\n===== pstore/dmesg-ramoops-0 =====\nKernel panic\n"), "{held}");
        assert_eq!(text(&[record("last_kmsg", "")]), "", "a phone switched off in between kept nothing");
    }

    #[test]
    fn the_last_three_starts_are_kept_the_newest_first_and_the_same_one_once() {
        let cache = tempfile::tempdir().unwrap();
        assert!(!keep(cache.path(), "").unwrap());
        assert!(kept(cache.path()).is_empty() && !cache.path().join(FOLDER).exists(), "nothing found, nothing made");
        for start in ["first", "second", "third", "fourth"] {
            assert!(keep(cache.path(), start).unwrap());
            assert!(!keep(cache.path(), start).unwrap(), "{start}: the recovery's own restart finds the same");
        }
        let records: Vec<_> = kept(cache.path()).iter().map(|path| read(path).unwrap()).collect();
        let expected = [record("last_start.log", "fourth"), record("last_start.1.log", "third"), record("last_start.2.log", "second")];
        assert_eq!(records, expected);
        assert!(NAMES.iter().all(|name| name.starts_with("last_")), "a reset keeps the logs named so");
        assert!(!cache.path().join(FOLDER).join(NEW).exists());
    }

    #[test]
    fn a_text_too_long_keeps_its_end() {
        let cache = tempfile::tempdir().unwrap();
        let long = noise(20_000) + "Kernel panic - not syncing\n";
        assert!(keep_within(cache.path(), &long, 16 << 10).unwrap());
        let path = &kept(cache.path())[0];
        assert!(fs::metadata(path).unwrap().len() <= 16 << 10);
        let held = read(path).unwrap().1;
        assert!(held.len() > 10_000 && long.as_bytes().ends_with(&held), "{} bytes of its end", held.len());
        assert!(held.ends_with(b"Kernel panic - not syncing\n"));
    }

    #[test]
    fn a_record_that_cannot_be_kept_leaves_those_there() {
        let cache = tempfile::tempdir().unwrap();
        keep(cache.path(), "first").unwrap();
        fs::create_dir(cache.path().join(FOLDER).join(NEW)).unwrap();
        assert!(keep(cache.path(), "second").is_err());
        assert_eq!(read(&kept(cache.path())[0]).unwrap().1, b"first");
        fs::write(cache.path().join(FOLDER).join(NAMES[0]), "no archive").unwrap();
        assert!(read(&kept(cache.path())[0]).is_err(), "a damaged one is told, not shown as empty");
    }
}
