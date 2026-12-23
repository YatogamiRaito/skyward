//! A newer build of Skyward, as its release zips it: the image in the zip,
//! checked to be Skyward for this phone, and the recovery partitions it
//! goes into, those of the slot that starts next and of any other slot
//! that holds Skyward, or the only one of a phone without slots.

use crate::image;
use anyhow::{ensure, Context, Result};
use skyward_config::ramdisk;
use skyward_vab::Slot;
use std::fs::File;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};

const PARTITION: &str = "recovery";

/// The image the zip at `path` holds, its only entry, read whole.
pub fn unzip(path: &Path) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).with_context(|| format!("read {} as a zip", path.display()))?;
    ensure!(zip.len() == 1, "{} holds {} entries, and a release's zip holds its image alone", path.display(), zip.len());
    let mut entry = zip.by_index(0).context("open the image in the zip")?;
    let name = entry.name().context("read the name of the image in the zip")?.to_string();
    ensure!(name.ends_with(".img"), "the zip holds {name}, which is not an image");
    let mut image = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut image).context("unzip the image")?;
    Ok(image)
}

/// The phone the Skyward in `image` is packed for, by its codename; none
/// where the image is no Skyward recovery.
pub fn made_for<R: Read + Seek>(image: &mut R) -> Result<Option<String>> {
    let Some(config) = image::device_config(image).context("look into the image")? else { return Ok(None) };
    let config = std::str::from_utf8(&config).context("the image's device configuration is not text")?;
    skyward_config::codename(config).context("read the image's device configuration").map(Some)
}

/// Check that `image` is Skyward, packed for the phone `codename` names.
pub fn check(image: &[u8], codename: &str) -> Result<()> {
    let named = made_for(&mut Cursor::new(image))?.context("the image is not Skyward")?;
    ensure!(named == codename, "the image is Skyward for {named}, not for {codename}");
    Ok(())
}

/// Check that `image` is the release named `date`, and writable: a zip
/// whose image is another build would be offered again after each update,
/// and one in read-only mode could never be updated again.
pub fn check_release(image: &[u8], date: &str) -> Result<()> {
    let carried = |path| image::carried(&mut Cursor::new(image), path).context("look into the image");
    let release = carried(ramdisk::RELEASE)?.context("the image does not say which release it is")?;
    let release = std::str::from_utf8(&release).context("the image's release is not text")?.trim();
    ensure!(release == date, "the image is the release {release}, not {date}");
    ensure!(carried(ramdisk::READ_ONLY)?.is_none(), "the image starts in read-only mode");
    Ok(())
}

/// The slots whose recovery partition, among the links in `dir`, the newer
/// build goes into, slot A first: `next`, the slot that starts next, and
/// any other whose partition holds Skyward now, any build of it.
pub fn slots(dir: &Path, next: Slot) -> Result<Vec<Slot>> {
    let mut slots = Vec::new();
    for slot in [Slot::A, Slot::B] {
        let path = image::device(dir, PARTITION, slot);
        let mut file = File::open(&path).with_context(|| format!("open {}", path.display()))?;
        image::drop_cache(&file).with_context(|| format!("drop the cached pages of {}", path.display()))?;
        if slot == next || image::is_skyward(&mut file).with_context(|| format!("look into {}", path.display()))? {
            slots.push(slot);
        }
    }
    Ok(slots)
}

/// Write `image` into the recovery partitions of `slots`, among the links
/// in `dir`, and read each back; no slots, on a phone without them, is its
/// only recovery partition. `progress` hears the bytes so far, of all.
pub fn write(dir: &Path, image: &[u8], slots: &[Slot], progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
    let devices: Vec<PathBuf> = match slots {
        [] => vec![dir.join(PARTITION)],
        slots => slots.iter().map(|&slot| image::device(dir, PARTITION, slot)).collect(),
    };
    image::flash(&mut Cursor::new(image), image.len() as u64, &devices, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::samples::{recovery, skyward_for, skyward_with};
    use std::io::Write;

    /// A zip of `entries`, each a name and what it holds.
    fn zipped(entries: &[(&str, &[u8])]) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut zip = zip::ZipWriter::new(file.reopen().unwrap());
        for (name, data) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
        file
    }

    #[test]
    fn the_image_in_a_releases_zip_is_taken_whole() {
        let image = skyward_for("ishtar");
        let zip = zipped(&[("skyward-v0.1.4-ishtar-OS3.0.308.0.WMACNXM.img", &image)]);
        assert_eq!(unzip(zip.path()).unwrap(), image);
        let two = zipped(&[("a.img", &image), ("b.img", &image)]);
        assert!(unzip(two.path()).is_err(), "a zip with more than the image");
        let other = zipped(&[("notes.txt", b"not an image")]);
        assert!(unzip(other.path()).is_err());
        let unzipped = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(unzipped.path(), &image).unwrap();
        assert!(unzip(unzipped.path()).is_err(), "an image that is not zipped");
    }

    #[test]
    fn only_skyward_for_this_phone_goes_in() {
        assert!(check(&skyward_for("ishtar"), "ishtar").is_ok());
        let e = check(&skyward_for("nezha"), "ishtar").unwrap_err();
        assert_eq!(e.to_string(), "the image is Skyward for nezha, not for ishtar");
        assert_eq!(check(&recovery(false), "ishtar").unwrap_err().to_string(), "the image is not Skyward");
        assert!(check(&recovery(true), "ishtar").is_err(), "a device configuration that names no phone");
    }

    #[test]
    fn only_the_release_offered_goes_in_and_never_a_read_only_one() {
        let release = skyward_with("r8q", &[("skyward/release", b"2026.12.24\n")]);
        assert!(check(&release, "r8q").is_ok() && check_release(&release, "2026.12.24").is_ok());
        assert_eq!(check_release(&release, "2026.12.25").unwrap_err().to_string(), "the image is the release 2026.12.24, not 2026.12.25");
        assert_eq!(check_release(&skyward_for("r8q"), "2026.12.24").unwrap_err().to_string(), "the image does not say which release it is");
        let held = skyward_with("r8q", &[("skyward/release", b"2026.12.24\n"), ("skyward/read-only", b"held")]);
        assert_eq!(check_release(&held, "2026.12.24").unwrap_err().to_string(), "the image starts in read-only mode");
    }

    #[test]
    fn a_phone_without_slots_has_the_build_in_its_only_recovery_partition() {
        let (older, newer) = (recovery(true), skyward_for("r8q"));
        let size = older.len().max(newer.len()) + 4096;
        let dir = tempfile::tempdir().unwrap();
        for name in ["recovery", "boot"] {
            let mut bytes = older.clone();
            bytes.resize(size, 0);
            std::fs::write(dir.path().join(name), bytes).unwrap();
        }
        write(dir.path(), &newer, &[], &mut |_, _| {}).unwrap();
        assert_eq!(&std::fs::read(dir.path().join("recovery")).unwrap()[..newer.len()], &newer[..]);
        assert_eq!(&std::fs::read(dir.path().join("boot")).unwrap()[..older.len()], &older[..], "nothing else is written");
        let slotted = partitions(&older, &older, size);
        assert!(write(slotted.path(), &newer, &[], &mut |_, _| {}).is_err(), "a phone with slots has no such partition");
        assert!(!slotted.path().join("recovery").exists(), "and none is made");
        let small = tempfile::tempdir().unwrap();
        std::fs::write(small.path().join("recovery"), vec![1u8; newer.len() - 1]).unwrap();
        let mut told = false;
        assert!(write(small.path(), &newer, &[], &mut |_, _| told = true).is_err(), "an image larger than the partition");
        assert!(!told && std::fs::read(small.path().join("recovery")).unwrap().iter().all(|b| *b == 1), "is turned down before a byte is written");
    }

    /// Recovery partitions of `size` bytes holding `a` and `b`.
    fn partitions(a: &[u8], b: &[u8], size: usize) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, image) in [("recovery_a", a), ("recovery_b", b)] {
            let mut bytes = image.to_vec();
            bytes.resize(size, 0);
            std::fs::write(dir.path().join(name), bytes).unwrap();
        }
        dir
    }

    #[test]
    fn the_build_goes_where_the_phone_starts_next_and_where_skyward_is() {
        let (skyward, stock) = (skyward_for("ishtar"), recovery(false));
        let size = skyward.len().max(stock.len()) + 4096;
        assert_eq!(slots(partitions(&skyward, &stock, size).path(), Slot::A).unwrap(), [Slot::A]);
        assert_eq!(slots(partitions(&skyward, &skyward, size).path(), Slot::A).unwrap(), [Slot::A, Slot::B], "an older build in the other slot");
        assert_eq!(slots(partitions(&stock, &skyward, size).path(), Slot::A).unwrap(), [Slot::A, Slot::B], "Skyward started without being flashed");
        assert_eq!(slots(partitions(&stock, &stock, size).path(), Slot::B).unwrap(), [Slot::B]);
    }

    #[test]
    fn the_build_is_written_and_read_back() {
        let (older, newer, stock) = (recovery(true), skyward_for("ishtar"), recovery(false));
        let size = older.len().max(newer.len()) + 4096;
        let dir = partitions(&older, &stock, size);
        let mut told = Vec::new();
        write(dir.path(), &newer, &[Slot::A], &mut |done, total| told.push((done, total))).unwrap();
        let total = 2 * newer.len() as u64;
        assert_eq!(told.last(), Some(&(total, total)), "written and read back");
        assert_eq!(&std::fs::read(dir.path().join("recovery_a")).unwrap()[..newer.len()], &newer[..]);
        assert_eq!(&std::fs::read(dir.path().join("recovery_b")).unwrap()[..stock.len()], &stock[..], "the other slot left alone");
    }
}
