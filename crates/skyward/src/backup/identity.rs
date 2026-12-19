//! Putting back the partitions of the phone's identity: its IMEI, what the
//! modem and the sensors were calibrated to, its network settings. One half
//! written leaves a phone without a network, and nobody else has a copy, so
//! they go back unlike the rest of a backup:
//!
//! - Only onto the phone they were backed up on, by its serial number, and
//!   only all together: the modem finds one that is not of the others' time
//!   damaged, and starts from nothing.
//! - What the backup holds is in memory, checked, before anything is
//!   written: a drive pulled out or a computer gone away no longer matters.
//! - What the partitions hold now is kept on the cache partition first, as a
//!   backup of its own that goes back as any a computer keeps does, and is
//!   read back before anything is written. Without it nothing is.
//! - One that holds what the backup does is left alone.
//! - Each is written with the guard held off it alone, and read back from
//!   the storage. Where one fails, those written get back what they held.

use super::*;
use skyward_block::guard::Let;
use std::io::{Seek, SeekFrom};

/// The folder of the cache partition what they held is kept in. A careful
/// reset keeps it (`[wipe] careful_reset`).
pub const FOLDER: &str = "efs";

/// How many are kept: the first, which is the phone as it was before any of
/// this, and the last ones.
const KEPT: usize = 4;

/// The most they may come to, for all of it to be in memory twice: the
/// S20 FE's are 170 MB.
const MOST: u64 = 512 << 20;

/// They failed to be written, and hold what they did before again.
#[derive(Debug)]
pub struct PutBack;

impl std::fmt::Display for PutBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the partitions of the phone's identity hold what they did before")
    }
}

impl std::error::Error for PutBack {}

/// One of them.
struct One {
    /// Its place among the parts the restore goes through.
    item: usize,
    name: String,
    device: PathBuf,
    /// What the backup holds of it, and what it held as the restore began.
    new: Vec<u8>,
    was: Vec<u8>,
}

/// What they are to hold, ready to be written.
pub struct Identity {
    all: Vec<One>,
}

/// See that `items`, the identity's of the backup `manifest` records, may go
/// back onto this phone: it is the one they are of, and all it has are there.
pub fn may_go_back(t: &RestoreTask, manifest: &Manifest, items: &[&Item]) -> Result<()> {
    let was = manifest.phone.as_ref().map(|p| (&p.serial, &p.bootloader)).or(manifest.whole.as_ref().map(|w| (&w.serial, &w.bootloader)));
    let (serial, bootloader) = was.context("the backup does not say which phone's identity it holds, so it does not go onto any")?;
    let now = t.phone.serial.as_ref().context("the phone does not say its serial number, which a backup of its identity is bound to")?;
    if serial != now {
        return Err(Refusal::OtherPhone(format!("{} {serial}", manifest.device)).into());
    }
    if *bootloader != t.phone.bootloader {
        skyward_sys::kmsg(&format!("the phone's identity was backed up under bootloader {bootloader:?}, and goes back under {:?}", t.phone.bootloader))?;
    }
    for name in &t.efs {
        let held = items.iter().filter(|i| i.name == *name).count();
        ensure!(held == 1, "the phone's identity goes back whole or not at all, and the backup holds {held} of {name}");
    }
    let size: u64 = items.iter().map(|i| i.stored.size).sum();
    ensure!(size <= MOST, "the phone's identity takes {size} bytes in this backup");
    Ok(())
}

/// What the partition at `device` holds, from the storage.
fn held(device: &Path, size: usize) -> Result<Vec<u8>> {
    let mut open = File::open(device).with_context(|| format!("open {}", device.display()))?;
    forget(&open).with_context(|| format!("drop the cached pages of {}", device.display()))?;
    let mut held = vec![0u8; size];
    open.read_exact(&mut held).with_context(|| format!("read {}", device.display()))?;
    Ok(held)
}

/// Have the partition at `device` hold `bytes`, and see that it does.
fn put(device: &Path, bytes: &[u8]) -> Result<()> {
    let lets = Let::be_written(device)?;
    skyward_block::guard::check(device)?;
    let mut out = OpenOptions::new().write(true).open(device).with_context(|| format!("open {}", device.display()))?;
    #[cfg(test)]
    tests::fail_once(device, bytes, &mut out)?;
    out.write_all(bytes).and_then(|()| out.sync_all()).with_context(|| format!("write {}", device.display()))?;
    drop(out);
    let back = held(device, bytes.len());
    drop(lets);
    ensure!(back? == bytes, "{} reads back different from what was written", device.display());
    Ok(())
}

impl Identity {
    /// Take in what the backup in `from` holds of `items`, each with its
    /// place among the restore's parts, and what their partitions hold now,
    /// nothing being mounted from them.
    pub fn read(from: &dyn Shelved, items: &[(usize, &Item)]) -> Result<Identity> {
        let mut all = Vec::new();
        for &(item, i) in items {
            let mut new = Vec::with_capacity(i.stored.size as usize);
            let mut reader = Reader::open(from, &i.stored);
            // No more than was stored is taken in, whatever the file says.
            (&mut reader).take(i.stored.size + 1).read_to_end(&mut new).with_context(|| format!("read {}", i.name))?;
            reader.check(&i.stored).with_context(|| format!("check {}", i.name))?;
            let device = partition(&i.name);
            let was = held(&device, new.len())?;
            all.push(One { item, name: i.name.clone(), device, new, was });
        }
        Ok(Identity { all })
    }

    /// Whether the phone holds all of it already.
    pub fn there_already(&self) -> bool {
        self.all.iter().all(|one| one.new == one.was)
    }

    /// Keep what the partitions hold in a file of its own under `cache`, and
    /// see that it reads: gives the file.
    pub fn keep(&self, cache: &Path, t: &RestoreTask) -> Result<PathBuf> {
        skyward_install::cache_writable()?;
        ensure!(mount::is_mount_point(cache)?, "the cache partition is not mounted on {}", cache.display());
        let folder = cache.join(FOLDER);
        fs::create_dir_all(&folder).with_context(|| format!("make {}", folder.display()))?;
        let number = |path: &Path| path.file_name()?.to_str()?.strip_prefix("efs-")?.strip_suffix(".tar")?.parse::<u32>().ok();
        let mut kept = BTreeSet::new();
        for entry in fs::read_dir(&folder).with_context(|| format!("read {}", folder.display()))? {
            kept.extend(number(&entry.with_context(|| format!("read {}", folder.display()))?.path()));
        }
        // Numbered, not dated: the recovery's clock may not be set.
        let next = kept.last().map_or(1, |n| n + 1);
        let (made, path) = (folder.join("new"), folder.join(format!("efs-{next}.tar")));
        let written = self.write_copy(&made, t, next).and_then(|()| fs::rename(&made, &path).with_context(|| format!("make {}", path.display())));
        if let Err(e) = written {
            let _ = fs::remove_file(&made);
            return Err(e);
        }
        File::open(&folder).and_then(|f| f.sync_all()).with_context(|| format!("sync {}", folder.display()))?;
        kept.insert(next);
        let gone: Vec<u32> = kept.iter().skip(1).take(kept.len().saturating_sub(KEPT)).copied().collect();
        for n in gone {
            let _ = fs::remove_file(folder.join(format!("efs-{n}.tar")));
        }
        Ok(path)
    }

    /// Write that file at `path`, and read it back from the storage.
    fn write_copy(&self, path: &Path, t: &RestoreTask, number: u32) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).mode(0o600).open(path);
        let file = file.with_context(|| format!("make {}", path.display()))?;
        let made = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let mut packer = Packer::new(io::BufWriter::with_capacity(1 << 20, file), &format!("efs-{number}"), made);
        let mut items = Vec::new();
        for one in &self.all {
            let mut writer = Writer::create(&mut packer, &format!("{}.img.lz4", one.name), true);
            writer.write_all(&one.was).with_context(|| format!("keep {}", one.name))?;
            items.push(Item { part: Part::Efs, name: one.name.clone(), stored: writer.finish()?, unread: Vec::new() });
        }
        let serial = t.phone.serial.clone().context("looked for before")?;
        let manifest = Manifest {
            format: Manifest::layout(&items),
            device: t.device.clone(),
            made,
            slot: String::new(),
            system: None,
            android: t.android.clone(),
            data_key: None,
            name: Some(format!("EFS {number}")),
            note: None,
            whole: None,
            phone: Some(skyward_backup::Phone { serial, bootloader: t.phone.bootloader.clone() }),
            items,
        };
        manifest.write(&mut packer)?;
        let mut file = packer.finish()?.into_inner().map_err(|e| e.into_error()).with_context(|| format!("write {}", path.display()))?;
        file.sync_all().and_then(|()| forget(&file)).with_context(|| format!("write {}", path.display()))?;
        file.seek(SeekFrom::Start(0)).with_context(|| format!("read {}", path.display()))?;
        let packed = Packed::read(file).with_context(|| format!("read {} back", path.display()))?;
        for (item, one) in packed.manifest().items.iter().zip(&self.all) {
            let mut back = Vec::with_capacity(one.was.len());
            Reader::open(&packed, &item.stored).read_to_end(&mut back).with_context(|| format!("read {} back", one.name))?;
            ensure!(back == one.was, "{} was not kept as it is", one.name);
        }
        Ok(())
    }

    /// Write those that hold something else than the backup does, telling
    /// each as it goes. Where one fails, those written hold what they did
    /// before again, and the error says so with [`PutBack`]; where that fails
    /// too, it says which do not, with `kept`, the file that has them.
    pub fn write(&self, kept: &Path, tell: &dyn Fn(Event)) -> Result<()> {
        for (k, one) in self.all.iter().enumerate() {
            let of = one.new.len() as u64;
            tell(Event::At { item: one.item, done: 0, of, checking: false });
            if one.new == one.was {
                skyward_sys::kmsg(&format!("{} holds what the backup does", one.name))?;
            } else if let Err(e) = put(&one.device, &one.new) {
                skyward_sys::kmsg(&format!("{} was not written, and what was there goes back: {e:#}", one.name))?;
                let back = self.all[..=k].iter().rev().filter(|one| one.new != one.was);
                // One that could not be written at all holds it still.
                let holds = |one: &One| held(&one.device, one.was.len()).is_ok_and(|now| now == one.was);
                let back = back.filter(|one| !holds(one));
                let not: Vec<String> = back.filter_map(|one| put(&one.device, &one.was).err().map(|e| format!("{}: {e:#}", one.name))).collect();
                return Err(match not.is_empty() {
                    true => e.context(PutBack),
                    false => e.context(format!("what was there before did not go back into {}; it is kept in {}", not.join(", "), kept.display())),
                });
            } else {
                skyward_sys::kmsg(&format!("restored {}", one.name))?;
            }
            tell(Event::At { item: one.item, done: of, of, checking: false });
        }
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The partition whose next write stops half way, as of storage that
    /// fails.
    pub static FAILS: Mutex<Option<PathBuf>> = Mutex::new(None);

    pub fn fail_once(device: &Path, bytes: &[u8], out: &mut File) -> Result<()> {
        let mut fails = FAILS.lock().unwrap();
        if fails.as_deref() != Some(device) {
            return Ok(());
        }
        *fails = None;
        out.write_all(&bytes[..bytes.len() / 2])?;
        out.sync_all()?;
        Err(io::Error::from_raw_os_error(libc::EIO)).with_context(|| format!("write {}", device.display()))
    }
}
