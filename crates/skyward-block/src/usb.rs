//! USB drives plugged into the phone's port and the microSD card put in its
//! slot: found among the kernel's disks by the USB bus or the SD host they
//! hang from, and shown read only for the files on them to be read.

use crate::mount;
use anyhow::{bail, Context, Result};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path};

/// Where the kernel lists its disks, each a link to the device it is.
const SYS_BLOCK: &str = "/sys/block";

/// Where ueventd makes the nodes of disks and partitions.
const DEV_BLOCK: &str = "/dev/block";

/// The filesystems a USB drive may hold, in the order they are tried, with
/// what each is mounted with to give names as the drive keeps them: FAT
/// and exFAT keep long names in UTF-16, which the kernel otherwise turns
/// into a code page without Chinese. Samsung's kernels of the 4.19 era read
/// exFAT (and FAT) with their own sdfat driver, under its own name, and
/// NTFS only with the old read-only driver, `ntfs`, whose option for the
/// names is nls.
const FILESYSTEMS: [(&str, &str); 7] = [
    ("vfat", "utf8"),
    ("exfat", "iocharset=utf8"),
    ("sdfat", "iocharset=utf8"),
    ("ntfs3", "iocharset=utf8"),
    ("ntfs", "nls=utf8"),
    ("ext4", ""),
    ("f2fs", ""),
];

/// The names Android gives the two partitions of a card it made part of
/// internal storage ("adoptable storage"), as vold's GPT has them: a small
/// one for its keys and one holding the files, both encrypted with a key
/// kept on the data partition, so neither holds a filesystem to be read.
const ADOPTED_PARTS: [&str; 2] = ["android_meta", "android_expand"];

/// What a filesystem's own first sectors say it is, as blkid tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Fat,
    Exfat,
    Ntfs,
    Ext4,
    F2fs,
}

impl Kind {
    /// The drivers the kernel may read the filesystem with, each with what it is mounted with, in the order
    /// they are tried.
    fn drivers(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Kind::Fat => &[FILESYSTEMS[0], FILESYSTEMS[2]],
            Kind::Exfat => &[FILESYSTEMS[1], FILESYSTEMS[2]],
            Kind::Ntfs => &[FILESYSTEMS[3], FILESYSTEMS[4]],
            Kind::Ext4 => &[FILESYSTEMS[5]],
            Kind::F2fs => &[FILESYSTEMS[6]],
        }
    }
}

/// What the first sectors of a partition or disk, `head`, say it holds:
/// read as blkid reads them, by the marks each filesystem keeps there.
/// None for none known, such as a disk's partition table.
pub fn kind_of(head: &[u8]) -> Option<Kind> {
    let at = |offset: usize, mark: &[u8]| head.get(offset..offset + mark.len()) == Some(mark);
    let boot_sector = at(510, &[0x55, 0xAA]);
    if at(3, b"EXFAT   ") {
        return Some(Kind::Exfat);
    }
    if at(3, b"NTFS    ") {
        return Some(Kind::Ntfs);
    }
    // FAT12 and FAT16 name themselves at 54, FAT32 at 82; both after a
    // boot sector's jump, which an MBR does not begin with.
    let jump = head.first().is_some_and(|&b| b == 0xEB || b == 0xE9);
    if boot_sector && jump && (at(54, b"FAT") || at(82, b"FAT32   ")) {
        return Some(Kind::Fat);
    }
    let le32 = |offset: usize| head.get(offset..offset + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if le32(1024) == Some(0xF2F5_2010) {
        return Some(Kind::F2fs);
    }
    if at(1080, &[0x53, 0xEF]) {
        return Some(Kind::Ext4);
    }
    None
}

/// How much of a partition's start [`kind_of`] reads: the ext4 and f2fs
/// superblocks lie past the first KiB.
const HEAD: u64 = 4096;

/// What the partition or disk at `device` holds, by its first sectors.
fn probe(device: &Path) -> Option<Kind> {
    let mut head = Vec::with_capacity(HEAD as usize);
    fs::File::open(device).and_then(|f| f.take(HEAD).read_to_end(&mut head)).ok()?;
    kind_of(&head)
}

/// A USB drive or microSD card as the kernel lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    /// The disk's name, such as `sdg` or `mmcblk0`.
    pub disk: String,
    /// Its partitions by name, each with its size in bytes.
    pub parts: Vec<(String, u64)>,
    /// A microSD card in the phone's slot, where otherwise it is plugged
    /// into the USB port.
    pub card: bool,
    /// Android made it part of internal storage: its partitions are
    /// encrypted with a key on the data partition, and none can be read.
    pub adopted: bool,
}

impl Drive {
    /// Whether ueventd has made the nodes of the disk and its partitions,
    /// which come a moment after the kernel lists them.
    pub fn ready(&self) -> bool {
        std::iter::once(&self.disk).chain(self.parts.iter().map(|(name, _)| name)).all(|name| Path::new(DEV_BLOCK).join(name).exists())
    }

    /// What to show of the drive, in the order it is tried: its partitions,
    /// the largest first, then the whole disk, as TWRP tries a card's first
    /// partition and then the card itself: a drive formatted without a
    /// partition table, or one whose table the kernel read wrong, holds its
    /// filesystem from its first sector.
    fn candidates(&self) -> Vec<&str> {
        let mut parts: Vec<&(String, u64)> = self.parts.iter().collect();
        parts.sort_by_key(|&(_, size)| std::cmp::Reverse(*size));
        parts.into_iter().map(|(name, _)| name.as_str()).chain(std::iter::once(self.disk.as_str())).collect()
    }
}

/// The USB drives plugged in and the microSD card put in that hold
/// anything, by the names of their disks, the USB drives first. A drive
/// pulled out while it is looked at is left out.
pub fn drives() -> Result<Vec<Drive>> {
    drives_in(Path::new(SYS_BLOCK))
}

fn drives_in(listed: &Path) -> Result<Vec<Drive>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(listed).with_context(|| format!("read {}", listed.display()))? {
        let link = entry.with_context(|| format!("read {}", listed.display()))?.path();
        let Some(device) = present(fs::canonicalize(&link)).with_context(|| format!("follow {}", link.display()))? else { continue };
        let card = sd_card(&device);
        if !on_usb(&device) && !card {
            continue;
        }
        // A card reader with no card in it is a disk of no size.
        let Some(size) = sectors(&device)? else { continue };
        if size == 0 {
            continue;
        }
        let Some(inside) = present(fs::read_dir(&device)).with_context(|| format!("read {}", device.display()))? else { continue };
        let mut parts = Vec::new();
        let mut adopted = false;
        for entry in inside {
            let dir = entry.with_context(|| format!("read {}", device.display()))?.path();
            if !dir.join("partition").is_file() {
                continue;
            }
            let Some(size) = sectors(&dir)? else { continue };
            adopted |= part_name(&dir)?.is_some_and(|n| ADOPTED_PARTS.contains(&n.as_str()));
            parts.push((name(&dir)?, size * 512));
        }
        parts.sort();
        found.push(Drive { disk: name(&link)?, parts, card, adopted });
    }
    // A USB drive plugged in for the purpose comes before a card that may
    // have sat in the phone all along.
    found.sort_by(|a, b| (is_card(&a.disk), &a.disk).cmp(&(is_card(&b.disk), &b.disk)));
    Ok(found)
}

/// Whether a disk's name is the kernel's for a card on an MMC host.
fn is_card(disk: &str) -> bool {
    disk.starts_with("mmcblk")
}

/// Whether a disk's device is a microSD card: a disk on an MMC host whose
/// card says it is SD. The card's own folder holds the disk's `block`
/// folder; eMMC storage, which some phones keep their own data on, says
/// MMC there and is left out.
fn sd_card(device: &Path) -> bool {
    let Some(card) = device.parent().filter(|p| p.ends_with("block")).and_then(Path::parent) else { return false };
    let on_mmc = device.components().any(|c| c.as_os_str() == "mmc_host");
    on_mmc && fs::read_to_string(card.join("type")).is_ok_and(|t| t.trim() == "SD")
}

/// Whether a disk's device hangs from a USB bus, `usb1` and the like, as a
/// drive plugged into the port does; the phone's own storage hangs from
/// its UFS controller.
fn on_usb(device: &Path) -> bool {
    device.components().any(|part| match part {
        Component::Normal(name) => name
            .to_str()
            .and_then(|n| n.strip_prefix("usb"))
            .is_some_and(|bus| !bus.is_empty() && bus.bytes().all(|b| b.is_ascii_digit())),
        _ => false,
    })
}

/// The size the kernel gives a disk or partition at `dir`, in 512-byte
/// sectors; none once it is gone.
fn sectors(dir: &Path) -> Result<Option<u64>> {
    let path = dir.join("size");
    let Some(text) = present(fs::read_to_string(&path)).with_context(|| format!("read {}", path.display()))? else { return Ok(None) };
    let sectors = text.trim().parse().with_context(|| format!("{} holds {text:?}", path.display()))?;
    Ok(Some(sectors))
}

/// The name a GPT gives the partition at `dir`, as the kernel tells it in
/// the partition's uevent; none for a partition of an MBR, which names
/// none, or one gone.
fn part_name(dir: &Path) -> Result<Option<String>> {
    let path = dir.join("uevent");
    let Some(text) = present(fs::read_to_string(&path)).with_context(|| format!("read {}", path.display()))? else { return Ok(None) };
    Ok(text.lines().find_map(|line| line.strip_prefix("PARTNAME=")).map(str::to_string))
}

fn name(path: &Path) -> Result<String> {
    Ok(path.file_name().with_context(|| format!("{} has no name", path.display()))?.to_string_lossy().into_owned())
}

/// What `r` holds, or nothing for what was gone when it was looked at.
fn present<T>(r: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Show `drive` read only at `at`: the first of its partitions, or its
/// disk, that holds a filesystem the kernel reads. Each is mounted with the
/// drivers of what its first sectors say it holds, and with every driver
/// where they say nothing known; the whole disk of a drive with partitions
/// only where they name a filesystem, the disk otherwise holding no more
/// than its partition table. Gives the partition and the filesystem shown.
pub fn mount(drive: &Drive, at: &Path) -> Result<(String, &'static str)> {
    fs::create_dir_all(at).with_context(|| format!("create {}", at.display()))?;
    let mut tried = Vec::new();
    for name in drive.candidates() {
        let device = Path::new(DEV_BLOCK).join(name);
        let drivers: &[(&str, &str)] = match probe(&device) {
            Some(kind) => kind.drivers(),
            None if name == drive.disk && !drive.parts.is_empty() => continue,
            None => &FILESYSTEMS,
        };
        for &(filesystem, own) in drivers {
            let options: Vec<String> = ["ro", "nosuid", "nodev", "noexec", own].map(str::to_string).into();
            match mount::mount(&device, at, filesystem, &options) {
                Ok(()) => return Ok((name.to_string(), filesystem)),
                Err(e) => tried.push(format!("{name} as {filesystem}: {}", e.root_cause())),
            }
        }
    }
    bail!("{} holds no filesystem the kernel reads: {}", drive.disk, tried.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A disk at `path` under `root`'s devices, with `sectors` and these
    /// partitions, each with its sectors, listed in `root`'s block folder
    /// as the kernel lists its disks.
    fn disk(root: &Path, path: &str, sectors: u64, parts: &[(&str, u64)]) {
        let dir = root.join("devices").join(path);
        fs::create_dir_all(dir.join("queue")).unwrap();
        fs::write(dir.join("size"), format!("{sectors}\n")).unwrap();
        for (k, (part, sectors)) in parts.iter().enumerate() {
            fs::create_dir_all(dir.join(part)).unwrap();
            fs::write(dir.join(part).join("partition"), format!("{}\n", k + 1)).unwrap();
            fs::write(dir.join(part).join("size"), format!("{sectors}\n")).unwrap();
        }
        let name = dir.file_name().unwrap().to_owned();
        fs::create_dir_all(root.join("block")).unwrap();
        symlink(&dir, root.join("block").join(name)).unwrap();
    }

    #[test]
    fn only_disks_on_a_usb_bus_that_hold_something_are_drives() {
        let root = std::env::temp_dir().join(format!("skyward-usb-{}", std::process::id()));
        disk(&root, "platform/soc/1d84000.ufshc/host0/target0:0:0/0:0:0:0/block/sda", 61_440_000, &[("sda1", 8), ("sda2", 2_048)]);
        disk(&root, "virtual/block/loop0", 2_048, &[]);
        let usb = "platform/soc/a600000.ssusb/a600000.dwc3/xhci-hcd.0.auto/usb1";
        disk(&root, &format!("{usb}/1-1/1-1:1.0/host1/target1:0:0/1:0:0:0/block/sdg"), 60_437_492, &[("sdg2", 60_000_000), ("sdg1", 409_600)]);
        disk(&root, &format!("{usb}/1-2/1-2:1.0/host2/target2:0:0/2:0:0:0/block/sdh"), 0, &[]);
        let found = drives_in(&root.join("block")).unwrap();
        let parts = vec![("sdg1".into(), 409_600 * 512), ("sdg2".into(), 60_000_000 * 512)];
        let sdg = Drive { disk: "sdg".into(), parts, card: false, adopted: false };
        assert_eq!(found, [sdg], "the phone's storage, a loop device and an empty card reader are left out");
        fs::remove_dir_all(&root).unwrap();
    }

    /// The card the S20 FE's SD host (8804000.sdhci) lists, as its kernel
    /// lists one, under `root`.
    const SD: &str = "platform/soc/8804000.sdhci/mmc_host/mmc0/mmc0:aaaa";

    fn card(root: &Path, parts: &[(&str, u64)]) {
        disk(root, &format!("{SD}/block/mmcblk0"), 62_333_952, parts);
        fs::write(root.join("devices").join(SD).join("type"), "SD\n").unwrap();
    }

    #[test]
    fn a_microsd_card_is_a_drive_after_any_usb_drive_and_emmc_storage_is_not() {
        let root = std::env::temp_dir().join(format!("skyward-sd-{}", std::process::id()));
        card(&root, &[("mmcblk0p1", 62_325_760)]);
        let emmc = "platform/soc/7c4000.sdhci/mmc_host/mmc1/mmc1:0001";
        disk(&root, &format!("{emmc}/block/mmcblk1"), 122_142_720, &[("mmcblk1p1", 8_192)]);
        fs::write(root.join("devices").join(emmc).join("type"), "MMC\n").unwrap();
        let found = drives_in(&root.join("block")).unwrap();
        let card = Drive { disk: "mmcblk0".into(), parts: vec![("mmcblk0p1".into(), 62_325_760 * 512)], card: true, adopted: false };
        assert_eq!(found, std::slice::from_ref(&card), "the card, not the phone's own eMMC storage");
        let usb = "platform/soc/a600000.ssusb/a600000.dwc3/xhci-hcd.0.auto/usb1";
        disk(&root, &format!("{usb}/1-1/1-1:1.0/host1/target1:0:0/1:0:0:0/block/sdg"), 2_048, &[]);
        let found = drives_in(&root.join("block")).unwrap();
        assert_eq!(found.iter().map(|d| (d.disk.as_str(), d.card)).collect::<Vec<_>>(), [("sdg", false), ("mmcblk0", true)], "a USB drive first");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_card_android_made_part_of_internal_storage_is_told_by_its_partitions_names() {
        let root = std::env::temp_dir().join(format!("skyward-adopted-{}", std::process::id()));
        card(&root, &[("mmcblk0p1", 32_768), ("mmcblk0p2", 62_292_992)]);
        let dir = root.join("devices").join(SD).join("block/mmcblk0");
        fs::write(dir.join("mmcblk0p1/uevent"), "MAJOR=179\nMINOR=1\nDEVNAME=mmcblk0p1\nDEVTYPE=partition\nPARTN=1\nPARTNAME=android_meta\n").unwrap();
        fs::write(dir.join("mmcblk0p2/uevent"), "MAJOR=179\nMINOR=2\nDEVNAME=mmcblk0p2\nDEVTYPE=partition\nPARTN=2\nPARTNAME=android_expand\n").unwrap();
        let found = drives_in(&root.join("block")).unwrap();
        assert!(found[0].card && found[0].adopted, "{found:?}");
        // A card of Android's own portable storage: an MBR, which names no partition.
        fs::write(dir.join("mmcblk0p1/uevent"), "MAJOR=179\nMINOR=1\nDEVNAME=mmcblk0p1\nDEVTYPE=partition\nPARTN=1\n").unwrap();
        fs::write(dir.join("mmcblk0p2/uevent"), "MAJOR=179\nMINOR=2\nDEVNAME=mmcblk0p2\nDEVTYPE=partition\nPARTN=2\n").unwrap();
        assert!(!drives_in(&root.join("block")).unwrap()[0].adopted);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_largest_partition_is_tried_first_then_the_whole_disk() {
        let mac = Drive { disk: "sdg".into(), parts: vec![("sdg1".into(), 209_715_200), ("sdg2".into(), 63_000_000_000)], card: false, adopted: false };
        assert_eq!(mac.candidates(), ["sdg2", "sdg1", "sdg"], "the data before the EFI partition in front of it");
        let floppy = Drive { disk: "sdh".into(), parts: Vec::new(), card: false, adopted: false };
        assert_eq!(floppy.candidates(), ["sdh"]);
    }

    /// The first sectors of a filesystem: `marks` written at their offsets
    /// into zeros.
    fn head(marks: &[(usize, &[u8])]) -> Vec<u8> {
        let mut head = vec![0; HEAD as usize];
        for (at, mark) in marks {
            head[*at..at + mark.len()].copy_from_slice(mark);
        }
        head
    }

    #[test]
    fn a_filesystem_is_known_by_the_marks_blkid_reads() {
        let boot = (510, &[0x55u8, 0xAA][..]);
        let jump = (0, &[0xEBu8, 0x58, 0x90][..]);
        assert_eq!(kind_of(&head(&[jump, (3, b"MSDOS5.0"), (82, b"FAT32   "), boot])), Some(Kind::Fat), "FAT32 (mkfs.fat)");
        assert_eq!(kind_of(&head(&[(0, &[0xEB, 0x3C, 0x90]), (54, b"FAT16   "), boot])), Some(Kind::Fat), "FAT16");
        assert_eq!(kind_of(&head(&[(0, &[0xEB, 0x76, 0x90]), (3, b"EXFAT   "), boot])), Some(Kind::Exfat));
        assert_eq!(kind_of(&head(&[(0, &[0xEB, 0x52, 0x90]), (3, b"NTFS    "), boot])), Some(Kind::Ntfs));
        assert_eq!(kind_of(&head(&[(1080, &[0x53, 0xEF])])), Some(Kind::Ext4));
        assert_eq!(kind_of(&head(&[(1024, &0xF2F5_2010u32.to_le_bytes())])), Some(Kind::F2fs));
        // An MBR: a boot signature, a partition table, no filesystem.
        assert_eq!(kind_of(&head(&[(0, &[0xFA, 0x33, 0xC0]), (446, &[0x00, 0x20, 0x21, 0x00, 0x0C]), boot])), None, "a partition table");
        assert_eq!(kind_of(&[0; 16]), None, "too short to say");
        assert_eq!(kind_of(&head(&[])), None, "zeros");
    }

    #[test]
    fn each_filesystem_is_mounted_with_its_own_drivers_first() {
        assert_eq!(Kind::Exfat.drivers().iter().map(|d| d.0).collect::<Vec<_>>(), ["exfat", "sdfat"], "Samsung's 4.19 reads exFAT with sdfat");
        assert_eq!(Kind::Fat.drivers().iter().map(|d| d.0).collect::<Vec<_>>(), ["vfat", "sdfat"]);
        assert_eq!(Kind::Ntfs.drivers().iter().map(|d| d.0).collect::<Vec<_>>(), ["ntfs3", "ntfs"]);
        assert_eq!(Kind::Ext4.drivers(), [("ext4", "")]);
        assert_eq!(Kind::F2fs.drivers(), [("f2fs", "")]);
    }

    #[test]
    fn a_file_is_probed_by_its_first_sectors() {
        let path = std::env::temp_dir().join(format!("skyward-probe-{}", std::process::id()));
        fs::write(&path, head(&[(0, &[0xEB, 0x76, 0x90]), (3, b"EXFAT   "), (510, &[0x55, 0xAA])])).unwrap();
        assert_eq!(probe(&path), Some(Kind::Exfat));
        fs::write(&path, b"short").unwrap();
        assert_eq!(probe(&path), None);
        fs::remove_file(&path).unwrap();
        assert_eq!(probe(&path), None, "gone");
    }
}
