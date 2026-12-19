//! Backing up and restoring on a thread of its own, telling the screen how
//! far it has come.

use anyhow::{anyhow, ensure, Context, Result};
use skyward_backup::archive::{self, Others, Skipped, Unread};
use skyward_backup::store::{self, Reader, Shelf, Shelved, Stored, Writer};
use skyward_backup::{Item, Manifest, Part, Whole, FOLDER, FORMAT, FORMAT_WITHOUT_STORAGE, WHOLE_DATA};
use skyward_block::{mount, BY_NAME};
use skyward_crypto::data::SHARED_STORAGE;
use skyward_files::{Cancelled, Ownership};
use skyward_backup::packed::{self, Packed, Packer};
use skyward_install::adb::Connection;
use skyward_install::computer::{self, Door, Line};
use skyward_install::served::Served;
use skyward_install::{adb, unfinished};
use skyward_sys::worker::Teller;
use skyward_vab::{Slot, SnapshotState};
use identity::Identity;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::ops::Range;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The most often how far the work has come is told.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// How much is read or written at a time between two checks of whether
/// the work is to stop.
const CHUNK: usize = 4 << 20;

/// The data partition, and the reference of the key its own folders are
/// encrypted with: one made afresh has another.
const DATA: &str = "/data";
const DATA_KEY: &str = "/data/unencrypted/ref";

/// What the data partition's archive takes for each entry beyond what a
/// file holds: its headers, and the end of its last block.
const ENTRY_BYTES: u64 = 2048;

/// The slot's partitions that start the phone and check what it starts, in
/// the order a backup takes them: those the phone has.
const BOOT: [&str; 8] = ["boot", "init_boot", "vendor_boot", "dtbo", "vbmeta", "vbmeta_system", "vbmeta_vendor", "recovery"];

/// The order a restore writes the parts in: what starts the phone and what
/// it starts, then the baseband's, then the files of the data partition
/// and of internal storage, which take longest. The data partition's go
/// first, the users' own folders in internal storage being among what
/// they are put back into.
const RESTORE_ORDER: [Part; 5] = [Part::Boot, Part::System, Part::Efs, Part::Data, Part::Media];

/// Internal storage, from the data partition.
const STORAGE: &str = "media";

/// The partition that holds the system's partitions, backed up whole with
/// the data partition whole on a phone without slots: an update made since
/// lays them out anew, at other sizes, and only super whole, with the
/// layout it had, brings them back as they were.
const SUPER: &str = "super";

/// The recovery, which a restore of the data partition whole leaves as it
/// is: it is not of the phone as it was, and the one restoring stays.
const RECOVERY: &str = "recovery";

/// What of internal storage is the apps', from the data partition, and
/// goes with the data partition's files: each user's Android folder, where
/// an app keeps files under its own name and as its own user, and the
/// folder the users share the apps' expansion files in.
const APPS_FOLDERS: [&str; 2] = ["media/*/Android", "media/obb"];

/// The same from internal storage, which a backup of the users' own files
/// there leaves out.
const APPS_FOLDERS_IN_STORAGE: [&str; 2] = ["*/Android", "obb"];

/// Each user's Android folder in internal storage, and the folders in it
/// the apps keep theirs in.
const APPS_FOLDER: &str = "Android";
const APPS_KINDS: [&str; 3] = ["data", "media", "obb"];

/// Where each user the phone has keeps a folder named by the user's
/// number, from the data partition: what the user's apps read before the
/// screen lock is entered.
const USERS: &str = "user_de";

/// What a backup of the data partition leaves out on every phone, and a
/// restore leaves as it is: the keys the partition opens with, and what
/// the lock screen and the key service bind to the secure world, which an
/// older copy would not open; what is kept only until the phone next
/// starts, under a key made anew each time and held nowhere; what the
/// system makes again, its caches, compiled code and the updates it
/// downloaded; and the second system, which lies where /metadata keeps it.
/// Internal storage is left out besides, but for the apps' folders in it.
const DATA_SKIPPED: [&str; 21] = [
    "lost+found",
    "per_boot",
    "extm",
    "unencrypted",
    "misc/vold",
    "misc/keystore",
    "misc/gatekeeper",
    "system/locksettings.db",
    "system/locksettings.db-wal",
    "system/locksettings.db-shm",
    "system/locksettings.db-journal",
    "system_de/*/spblob",
    "vendor_de/*/fpdata",
    "dalvik-cache",
    "resource-cache",
    "system/package_cache",
    "misc/apexdata/com.android.art/dalvik-cache",
    "cache",
    "ota",
    "ota_package",
    "skyward/systems",
];

/// What of the data partition a backup in the layout `format` leaves out
/// on this phone: what every phone's does, what the phone's own secure
/// world keeps in step, which `phone` lists, and internal storage; all of
/// it in the layout before, all but the apps' folders since.
fn data_skipped(phone: &[String], format: u32) -> Skipped {
    let paths: Vec<String> = DATA_SKIPPED.iter().map(|s| s.to_string()).chain([STORAGE.to_string()]).chain(phone.iter().cloned()).collect();
    let skipped = Skipped::new(&paths);
    match format {
        FORMAT_WITHOUT_STORAGE => skipped,
        _ => skipped.but(&APPS_FOLDERS.map(String::from)),
    }
}

/// What of internal storage a backup of the users' own files leaves out:
/// the apps' folders, which go with the data partition's files, and the
/// backups kept there, this one among them.
fn storage_skipped() -> Skipped {
    let paths: Vec<String> = APPS_FOLDERS_IN_STORAGE.iter().map(|s| s.to_string()).chain([format!("*/{FOLDER}")]).collect();
    Skipped::new(&paths)
}

/// What tells the phone and its bootloader apart, as its properties say: a
/// backup of the data partition whole is bound to both.
#[derive(Clone, Debug, Default)]
pub struct Phone {
    pub serial: Option<String>,
    pub bootloader: Option<String>,
}

impl Phone {
    pub fn read() -> Phone {
        let said = |names: &[&str]| names.iter().find_map(|name| skyward_sys::prop(name).filter(|value| !value.is_empty()));
        Phone { serial: said(&["ro.serialno", "ro.boot.serialno"]), bootloader: said(&["ro.boot.bootloader"]) }
    }
}

pub struct BackupTask {
    /// Which of [`Part::ALL`] to take.
    pub parts: [bool; 5],
    /// The folder of backups at the place chosen; this one goes into a
    /// folder of its own there, called `stamp`.
    pub into: PathBuf,
    pub stamp: String,
    /// What its user calls it, and what its user noted of it.
    pub name: Option<String>,
    pub note: Option<String>,
    pub ownership: Ownership,
    pub compress: bool,
    pub verify: bool,
    /// The mount the place is, when it is shown read-only and so is made
    /// writable for the backup, and read-only again after: a USB drive.
    pub remount: Option<PathBuf>,
    /// When the backup is made, in Unix seconds, the phone by its
    /// codename, and the system it runs, by its version and by the
    /// Android it is.
    pub made: i64,
    pub device: String,
    pub system: Option<String>,
    pub android: Option<String>,
    /// The phone's partitions of the baseband's settings and the sensors'
    /// calibration, and what of the data partition its own secure world
    /// keeps in step, which a backup leaves out.
    pub efs: Vec<String>,
    /// The first go back onto this phone, so the backup says which it is,
    /// and these, where the phone has them, go along and never back.
    pub efs_restore: bool,
    pub efs_kept: Vec<String>,
    pub skipped: Vec<String>,
    /// The phone's partitions outside super that go with its system.
    pub system_images: Vec<String>,
    /// The data partition is backed up whole, encrypted, with /metadata,
    /// and with it the boot and system partitions; the partitions the
    /// phone's secure world keeps its keys in are recorded as they read.
    pub data_whole: bool,
    pub data_whole_keys: Vec<String>,
    pub phone: Phone,
}

pub struct RestoreTask {
    pub folder: PathBuf,
    /// Which of [`Part::ALL`] to restore.
    pub parts: [bool; 5],
    pub device: String,
    /// The Android the phone's system is, as its release reads.
    pub android: Option<String>,
    /// What of the data partition the phone's own secure world keeps in
    /// step, which a restore leaves as it is.
    pub skipped: Vec<String>,
    /// The phone's partitions outside super that go with its system, each
    /// restored whole by its name.
    pub system_images: Vec<String>,
    /// The phone restores a data partition backed up whole.
    pub data_whole: bool,
    /// The phone's partitions of its identity, and whether they go back, as
    /// [`identity`] puts them, though the recovery holds them.
    pub efs: Vec<String>,
    pub efs_restore: bool,
    pub phone: Phone,
    /// What has to happen before the slot's partitions in super are written
    /// over, as before an update.
    pub detach: skyward_install::Detach,
}

/// What a computer is waited for on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The phone's USB port.
    Cable,
    /// The WLAN, the phone listening at this address of its own, and adb's
    /// port.
    Wlan(SocketAddr),
}

/// A computer a backup goes to, as one file it takes with `adb pull`, or
/// comes from, as it serves that file with `adb sideload`.
pub struct Computer {
    at: Reach,
    /// What the screen answers a computer asking to be let in.
    answers: Receiver<bool>,
    /// The parts the screen says to restore of the backup found.
    chosen: Receiver<[bool; 5]>,
    /// The phone's address on the WLAN now, as [`Worker::moved`] says; 0
    /// with none.
    wlan: Arc<AtomicU32>,
}

pub enum Task {
    Backup(BackupTask),
    Restore(RestoreTask),
    /// A backup made as the computer takes it: no folder of the task's is
    /// made, and nothing of it is kept on the phone.
    BackupToComputer(BackupTask, Computer),
    /// A backup restored as the computer serves it: the task's folder and
    /// parts are not looked at, the parts being chosen once the backup is
    /// found to hold them.
    RestoreFromComputer(RestoreTask, Computer),
}

/// Why backing up or restoring does not start.
#[derive(Debug)]
pub enum Refusal {
    /// Too little room where the backup goes: the bytes it takes, and the
    /// bytes free.
    Room { needed: u64, free: u64 },
    /// An update is in flight, and the slot's partitions in super are its
    /// to change.
    Update(SnapshotState),
    /// The backup was made on this other phone.
    OtherPhone(String),
    /// This partition in super is not the size it was backed up at.
    Resized(String),
    /// This partition is one the device's configuration has the recovery
    /// hold and never write, as the baseband's settings with the phone's
    /// identity are on the S20 FE.
    Held(String),
    /// The data partition's files are those of a newer Android than the
    /// phone's system is, which does not read them: the release the backup
    /// was made on, and the phone's.
    OlderAndroid { was: String, now: String },
    /// The battery holds too little charge to restore on, as an install is
    /// held to: a restore cut off leaves the phone part written.
    LowCharge(skyward_install::LowCharge),
    /// The data partition was backed up whole on this phone as it then was,
    /// and this, which its key needs as it was, has changed since: the
    /// bootloader, or a partition the secure world keeps its keys in.
    Changed(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Room { needed, free } => write!(f, "the backup takes {needed} bytes, and {free} are free"),
            Refusal::Update(state) => write!(f, "an update is in flight ({state:?})"),
            // The log goes without the serial number that may follow the name.
            Refusal::OtherPhone(device) => write!(f, "the backup was made on another phone, {}", device.split(' ').next().unwrap_or_default()),
            Refusal::Resized(name) => write!(f, "{name} is not the size it was backed up at"),
            Refusal::Held(name) => write!(f, "{name} is a partition this recovery holds and does not write"),
            Refusal::OlderAndroid { was, now } => write!(f, "the data partition was backed up on Android {was}, and the phone runs Android {now}"),
            Refusal::LowCharge(low) => write!(f, "the battery holds {}%, too little to restore on", low.level),
            Refusal::Changed(what) => write!(f, "{what} has changed since the data partition was backed up whole"),
        }
    }
}

impl std::error::Error for Refusal {}

pub enum Event {
    /// The phone waits for the computer, on the WLAN at `address` and on the
    /// cable where there is none, to give it the backup as `file`, as `adb
    /// pull` names it, or to take the one the computer serves where there is
    /// none.
    Listening { address: Option<String>, file: Option<String> },
    /// The computer takes the backup, or serves one.
    AtWork,
    /// The computer went away while it served the backup, and is waited
    /// for, to serve it again.
    Away,
    /// The computer serves this backup: the screen says what of it to
    /// restore with [`Worker::choose`].
    Found(Box<Manifest>),
    /// A computer asks to be let in with a key the screen has not allowed:
    /// what tells the key apart, and who made it, as the computer says.
    Pair { fingerprint: String, name: String },
    /// The parts the work goes through, each by name with its bytes; told
    /// once they are known, as measuring the data partition's files takes
    /// a while.
    Plan(Vec<(String, u64)>),
    /// The part under way, the bytes of it done of how many in this pass
    /// over it, and whether this is the pass that checks a backup against
    /// what it recorded.
    At { item: usize, done: u64, of: u64, checking: bool },
    Ended(End),
}

pub enum End {
    /// A backup made, in this folder, and what of the phone's files did
    /// not read and so is not in it, each by where it is on the phone.
    Saved { folder: PathBuf, unread: Vec<Unread> },
    Restored(Restored),
    /// The partitions of the phone's identity were not written, as this
    /// says, and hold what they did before; nothing else was begun.
    PutBack(String),
    /// Stopped as asked, with nothing of the backup left, or nothing of
    /// the restore written.
    Stopped,
    Refused(Refusal),
    Failed(String),
}

/// A backup restored.
#[derive(Debug, Default)]
pub struct Restored {
    /// The folders a key of their own began in that are gone, which only the
    /// system makes, with what the backup held in them: those of users the
    /// phone has not got.
    pub unmade: Vec<PathBuf>,
    /// The file what the partitions of the phone's identity held before is
    /// kept in, where they were written.
    pub identity_kept: Option<PathBuf>,
}

pub struct Worker {
    cancel: Arc<AtomicBool>,
    /// Where the screen's answers to a computer asking to be let in go.
    pairs: Sender<bool>,
    /// Where the parts the screen says to restore go.
    chosen: Sender<[bool; 5]>,
    /// The phone's address on the WLAN, for a computer's to be listened for
    /// where it is.
    wlan: Arc<AtomicU32>,
    /// The screen lets it go once the work has ended.
    worker: skyward_sys::worker::Worker<Event>,
}

impl Worker {
    pub fn start(task: Task) -> Result<Worker> {
        Worker::start_with(|_, _, _| task)
    }

    /// Back up to a computer, waited for at `at`; the screen says whether one
    /// asking over the WLAN is let in with [`Worker::pair`].
    pub fn to_computer(t: BackupTask, at: Reach) -> Result<Worker> {
        Worker::start_with(|answers, chosen, wlan| Task::BackupToComputer(t, Computer { at, answers, chosen, wlan }))
    }

    /// Restore the backup a computer serves, as [`Worker::to_computer`] makes
    /// one, the screen choosing what of it with [`Worker::choose`].
    pub fn from_computer(t: RestoreTask, at: Reach) -> Result<Worker> {
        Worker::start_with(|answers, chosen, wlan| Task::RestoreFromComputer(t, Computer { at, answers, chosen, wlan }))
    }

    fn start_with(task: impl FnOnce(Receiver<bool>, Receiver<[bool; 5]>, Arc<AtomicU32>) -> Task) -> Result<Worker> {
        let (pairs, answers) = mpsc::channel();
        let (chosen, choices) = mpsc::channel();
        let wlan = Arc::new(AtomicU32::new(0));
        let task = task(answers, choices, wlan.clone());
        if let Task::BackupToComputer(_, c) | Task::RestoreFromComputer(_, c) = &task
            && let Reach::Wlan(SocketAddr::V4(at)) = c.at
        {
            wlan.store(u32::from(*at.ip()), Ordering::SeqCst);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let worker = skyward_sys::worker::Worker::start("backup", move |teller| {
            let tell = |event: Event| {
                teller.tell(event);
            };
            let ended = match task {
                Task::Backup(t) => backup(t, &tell, &stop).map(|(folder, unread)| End::Saved { folder, unread }),
                Task::Restore(t) => restore(t, &tell, &stop).map(End::Restored),
                Task::BackupToComputer(t, c) => backup_to_computer(t, c, &teller, &stop).map(|(folder, unread)| End::Saved { folder, unread }),
                Task::RestoreFromComputer(t, c) => restore_from_computer(t, c, &teller, &stop).map(End::Restored),
            };
            let end = match ended {
                Ok(end) => end,
                Err(e) if e.is::<Cancelled>() => End::Stopped,
                Err(e) if e.is::<identity::PutBack>() => End::PutBack(format!("{e:#}")),
                Err(e) => match e.downcast::<Refusal>() {
                    Ok(refusal) => End::Refused(refusal),
                    Err(e) => End::Failed(format!("{e:#}")),
                },
            };
            let said = match &end {
                End::Saved { folder, unread } if unread.is_empty() => format!("backup saved in {}", folder.display()),
                End::Saved { folder, unread } => {
                    let paths: Vec<&str> = unread.iter().map(|u| u.path.as_str()).collect();
                    format!("backup saved in {}, all but what did not read: {}", folder.display(), paths.join(", "))
                }
                End::Restored(Restored { unmade, identity_kept }) => format!("backup restored, all but {unmade:?}; the identity before is in {identity_kept:?}"),
                End::PutBack(why) => format!("backup not restored: {why}"),
                End::Stopped => "backup stopped".into(),
                End::Refused(why) => format!("backup refused: {why}"),
                End::Failed(why) => format!("backup failed: {why}"),
            };
            skyward_sys::kmsg(&said).expect("the kernel log takes a line");
            tell(Event::Ended(end));
        })?;
        Ok(Worker { cancel, pairs, chosen, wlan, worker })
    }

    /// Whether the computer [`Event::Pair`] asked about is let in.
    pub fn pair(&self, allow: bool) {
        let _ = self.pairs.send(allow);
    }

    /// Restore these parts of the backup [`Event::Found`] told of.
    pub fn choose(&self, parts: [bool; 5]) {
        let _ = self.chosen.send(parts);
    }

    /// The phone's address on the WLAN is now `address`, or it has none: a
    /// computer is listened for there, the screen told where.
    pub fn moved(&self, address: Option<Ipv4Addr>) {
        self.wlan.store(address.map_or(0, u32::from), Ordering::SeqCst);
    }

    /// Readable while events wait.
    pub fn fd(&self) -> RawFd {
        self.worker.fd()
    }

    /// The events since the last call.
    pub fn events(&self) -> Vec<Event> {
        self.worker.events()
    }

    /// Ask the work to stop; it does between two chunks, and a restore
    /// only while nothing is written yet.
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Where a part comes from for a backup.
enum Source {
    /// A partition of its own, at this device.
    Block(PathBuf),
    /// One of the slot's partitions in super, by its base name.
    Logical(String),
    /// The data partition's files.
    Data,
    /// The users' own files in internal storage.
    Media,
}

/// A partition by its name among the links the phone gives them.
fn partition(name: &str) -> PathBuf {
    Path::new(BY_NAME).join(name)
}

/// Tells how far a part has come in a pass over it, at most every
/// [`PROGRESS_EVERY`].
struct Telling<'a> {
    tell: &'a dyn Fn(Event),
    item: usize,
    of: u64,
    checking: bool,
    told: Instant,
}

impl Telling<'_> {
    fn new(tell: &dyn Fn(Event), item: usize, of: u64, checking: bool) -> Telling<'_> {
        tell(Event::At { item, done: 0, of, checking });
        Telling { tell, item, of, checking, told: Instant::now() }
    }

    fn done(&mut self, done: u64) {
        if self.told.elapsed() >= PROGRESS_EVERY {
            self.told = Instant::now();
            (self.tell)(Event::At { item: self.item, done, of: self.of, checking: self.checking });
        }
    }
}

/// Copy `len` bytes from `from` to `to`, telling how far, and stopping when
/// asked.
fn copy(from: &mut impl Read, to: &mut impl Write, len: u64, cancel: &AtomicBool, telling: &mut Telling) -> Result<()> {
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    while done < len {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let want = (len - done).min(CHUNK as u64) as usize;
        from.read_exact(&mut buf[..want]).context("read")?;
        to.write_all(&buf[..want]).context("write")?;
        done += want as u64;
        telling.done(done);
    }
    Ok(())
}

/// The reference of the key the data partition's own folders are encrypted
/// with, in hex.
fn data_key() -> Result<String> {
    let bytes = fs::read(DATA_KEY).with_context(|| format!("read {DATA_KEY}"))?;
    Ok(hex::encode(bytes))
}

/// The bytes free where `path` is, or would be made.
fn free_bytes(path: &Path) -> Result<u64> {
    let there = path.ancestors().find(|p| p.exists()).context("the root is always there")?;
    Ok(mount::space(there).with_context(|| format!("look at the room on {}", there.display()))?.available)
}

/// The slot's partitions in super are read or written whole only while no
/// update is changing them.
fn no_update() -> Result<()> {
    let state = skyward_vab::snapshot_state()?;
    if state != SnapshotState::None {
        return Err(Refusal::Update(state).into());
    }
    Ok(())
}

/// The partitions in super, by base name with the bytes each holds: the
/// slot's, or on a phone without A/B slots, each by its own name.
fn logical_sizes(slot: Option<Slot>) -> Result<Vec<(String, u64)>> {
    match slot {
        Some(slot) => skyward_vab::slot_sizes(slot),
        None => skyward_vab::single_sizes(),
    }
}

/// Map a partition in super whole by its base name, as `as_name` and the
/// slot's suffix.
fn map_logical(slot: Option<Slot>, base: &str, as_name: &str, readonly: bool) -> Result<skyward_vab::Whole> {
    match slot {
        Some(slot) => skyward_vab::map_whole(slot, base, &format!("{as_name}{}", slot.suffix()), readonly),
        None => skyward_vab::map_whole_single(base, as_name, readonly),
    }
}

/// What of the files under `top` did not read, each by where it is on the
/// phone.
fn on_the_phone(top: &str, unread: &[Unread]) -> Vec<Unread> {
    unread.iter().map(|u| Unread { path: Path::new(top).join(&u.path).display().to_string(), ..u.clone() }).collect()
}

/// What of the phone's files the backup `manifest` records did not read as
/// it was made, and so is not in it, each by where it is on the phone.
pub fn unread(manifest: &Manifest) -> Vec<Unread> {
    let files = manifest.items.iter().filter_map(|item| match item.part {
        Part::Data => Some((DATA, item)),
        Part::Media => Some((SHARED_STORAGE, item)),
        Part::Boot | Part::System | Part::Efs => None,
    });
    files.flat_map(|(top, item)| on_the_phone(top, &item.unread)).collect()
}

/// A partition taken off wherever it was mounted while it is read whole,
/// and mounted there again, as it was, once this is let go.
struct Released {
    device: PathBuf,
    mounts: Vec<mount::Kept>,
}

impl Released {
    fn take(device: PathBuf) -> Result<Released> {
        let mounts = mount::release(&device)?;
        Ok(Released { device, mounts })
    }
}

impl Drop for Released {
    fn drop(&mut self) {
        if let Err(e) = mount::restore(&self.device, &self.mounts) {
            let _ = skyward_sys::kmsg(&format!("{} was not mounted again after it was backed up: {e:#}", self.device.display()));
        }
    }
}

/// What a backup goes through, found before anything of it is written.
struct Planned {
    slot: Option<Slot>,
    /// Each part, by what it is and its name, where it is read from, and
    /// the bytes it holds.
    plan: Vec<(Part, String, Source, u64)>,
    /// What the parts' files take uncompressed, and what all but the data
    /// partition whole take at the least.
    needed: u64,
    least: u64,
    compress: bool,
    /// Whether the data partition's files are backed up, and so the key
    /// they are encrypted with recorded.
    data_files: bool,
    /// The phone the data partition backed up whole is bound to.
    whole_of: Option<Whole>,
    /// The phone its identity backed up goes back onto.
    phone: Option<skyward_backup::Phone>,
    skipped: Skipped,
    storage_skipped: Skipped,
    /// /metadata and the partitions of the phone's identity, taken off while
    /// they are read whole, and mounted again as this is let go.
    _released: Vec<Released>,
}

/// Make the backup in a folder of its own on the phone or a USB drive:
/// gives its folder, and what of the phone's files did not read and so is
/// not in it.
fn backup(t: BackupTask, tell: &dyn Fn(Event), cancel: &AtomicBool) -> Result<(PathBuf, Vec<Unread>)> {
    let planned = plan(&t, cancel)?;
    let free = free_bytes(&t.into)?;
    let (compress, needed, least) = (planned.compress, planned.needed, planned.least);
    if (!compress && needed > free) || (planned.whole_of.is_some() && least > free) {
        return Err(Refusal::Room { needed: if compress { least } else { needed }, free }.into());
    }
    if let Some(at) = &t.remount {
        mount::remount_writable(at, true)?;
    }
    let folder = t.into.join(&t.stamp);
    let made = (|| -> Result<Vec<Unread>> {
        skyward_files::make_folders(&folder, t.ownership)?;
        let mut shelf = store::Folder::new(&folder, t.ownership);
        let (items, left_out) = make(&planned, &mut shelf, tell, cancel)?;
        if t.verify {
            for (k, item) in items.iter().enumerate() {
                let mut telling = Telling::new(tell, k, item.stored.size, true);
                check(&folder, &item.stored, cancel, &mut telling).with_context(|| format!("check {}", item.name))?;
            }
        }
        manifest_of(&t, &planned, items)?.write(&mut shelf)?;
        unsafe { libc::sync() };
        Ok(left_out)
    })();
    // A backup that did not finish is not left half made.
    let made = match made {
        Err(e) if folder.exists() => match fs::remove_dir_all(&folder) {
            Ok(()) => Err(e),
            Err(r) => Err(e.context(format!("taking away {} afterwards failed too: {r}", folder.display()))),
        },
        other => other,
    };
    drop(planned);
    let left_out = if let Some(at) = &t.remount {
        let read_only = mount::remount_writable(at, false);
        let left_out = made?;
        read_only?;
        left_out
    } else {
        made?
    };
    Ok((folder, left_out))
}

/// Wait for the computer at `at` on what `door` lets it in by: gives its
/// connection to `then`, the screen told what to run on it, `file` being
/// what it is to take.
fn wait_at<T>(
    door: Door,
    wlan: Arc<AtomicU32>,
    at: Reach,
    teller: &Teller<Event>,
    file: Option<String>,
    then: impl Waited<T>,
) -> Result<T> {
    let what = file.as_ref().map_or_else(|| "a backup served with adb sideload".into(), |file| format!("adb pull {file}"));
    match at {
        Reach::Wlan(at) => {
            let door = door.following(following(wlan, teller, file.clone()));
            let conn = door.listen(at).with_context(|| format!("listen at {at}"))?;
            teller.tell(Event::Listening { address: Some(at.to_string()), file });
            skyward_sys::kmsg(&format!("backup: listening at {at} for {what}"))?;
            then.on(door, conn)
        }
        Reach::Cable => {
            let conn = door.plug().context("offer adb on the USB port")?;
            teller.tell(Event::Listening { address: None, file });
            skyward_sys::kmsg(&format!("backup: waiting on the cable for {what}"))?;
            then.on(door, conn)
        }
    }
}

/// What is done once a computer is waited for, on whichever line.
trait Waited<T> {
    fn on<L: Line>(self, door: Door, conn: Connection<L>) -> Result<T>;
}

/// Make the backup as the computer at `c.at` takes it with `adb pull`, one
/// file packed as it is made, which holds the folder a USB drive would:
/// gives the file, by the path the computer asks for, and what of the
/// phone's files did not read and so is not in it. What waits to be sent
/// is all that is kept, in memory: nothing is checked against a copy on
/// the phone, and the backup holds what each part was read as, by its
/// SHA-256, which a restore checks before it writes anything.
fn backup_to_computer(t: BackupTask, c: Computer, teller: &Teller<Event>, cancel: &Arc<AtomicBool>) -> Result<(PathBuf, Vec<Unread>)> {
    let tell = |event: Event| {
        teller.tell(event);
    };
    // Serving ends with the work: stopped, or over before the computer had
    // all of it.
    let over = Arc::new(AtomicBool::new(false));
    let stopped = {
        let (cancel, over) = (cancel.clone(), over.clone());
        move || cancel.load(Ordering::Relaxed) || over.load(Ordering::Relaxed)
    };
    let file = format!("{}.{}", t.stamp, packed::EXTENSION);
    let path = format!("{}/{file}", computer::FOLDER);
    let door = door(c.answers, teller, stopped.clone());
    let giving = Giving { t: &t, file, path: path.clone(), tell: &tell, stopped: &stopped, over: &over, cancel };
    let left_out = wait_at(door, c.wlan, c.at, teller, Some(path.clone()), giving)?;
    Ok((PathBuf::from(path), left_out))
}

/// Giving the computer the backup `t` as `file`, which it asks for by
/// `path`: what of the phone's files did not read and so is not in it.
struct Giving<'a> {
    t: &'a BackupTask,
    file: String,
    path: String,
    tell: &'a dyn Fn(Event),
    stopped: &'a dyn Fn() -> bool,
    over: &'a AtomicBool,
    cancel: &'a AtomicBool,
}

impl Waited<Vec<Unread>> for Giving<'_> {
    fn on<L: Line>(self, _: Door, mut conn: Connection<L>) -> Result<Vec<Unread>> {
        let Giving { t, file, path, tell, stopped, over, cancel } = self;
        let (asked, asks) = computer::asking();
        let made = u32::try_from(t.made).unwrap_or(0);
        // The connection goes with the thread: the port is back as it was
        // once serving is over.
        let server = thread::Builder::new()
            .name("backup-computer".into())
            .spawn(move || computer::serve_backup(&mut conn, &file, made, asked))
            .context("start serving the computer")?;
        let sent = (|| -> Result<Vec<Unread>> {
            let Some(to) = computer::asked(&asks, stopped)? else { return Err(Cancelled.into()) };
            skyward_sys::kmsg(&format!("backup: the computer takes {path}"))?;
            tell(Event::AtWork);
            let planned = plan(t, cancel)?;
            let mut packer = Packer::new(to, &t.stamp, t.made);
            let (items, left_out) = make(&planned, &mut packer, tell, cancel)?;
            manifest_of(t, &planned, items)?.write(&mut packer)?;
            drop(planned);
            packer.finish().and_then(|to| to.end()).context("send the end of the backup")?;
            Ok(left_out)
        })();
        if sent.is_err() {
            over.store(true, Ordering::Relaxed);
        }
        let served = server.join().map_err(|_| anyhow!("serving the computer panicked"))?;
        match (sent, served) {
            (Ok(left_out), Ok(())) => Ok(left_out),
            (Err(e), _) if e.is::<Cancelled>() || e.is::<Refusal>() => Err(e),
            // Stopped while it waited for the computer.
            (Err(e), _) if cancel.load(Ordering::Relaxed) => Err(e.context(Cancelled)),
            // Where the computer went, what it did says why.
            (Err(e), Err(why)) => Err(why.context(format!("{e:#}"))),
            (Err(e), Ok(())) => Err(e),
            (Ok(_), Err(why)) => Err(why),
        }
    }
}

/// Lets in a computer the screen allows, until `stopped`.
fn door(answers: Receiver<bool>, teller: &Teller<Event>, stopped: impl Fn() -> bool + Send + Sync + 'static) -> Door {
    let asking = Mutex::new(teller.clone());
    let asked = move |fingerprint, name| {
        if let Ok(asking) = asking.lock() {
            asking.tell(Event::Pair { fingerprint, name });
        }
    };
    Door::new(skyward_install::banner(adb::RECOVERY), stopped, asked, answers)
}

/// Where the phone's address on the WLAN went, from `at`, where it
/// listens: the screen is told once, with the `file` to ask for there. With
/// no address, as while the WLAN is joined again, it listens where it was.
fn following(wlan: Arc<AtomicU32>, teller: &Teller<Event>, file: Option<String>) -> impl Fn(SocketAddr) -> Option<SocketAddr> + Send + Sync + 'static {
    let telling = Mutex::new((teller.clone(), None::<SocketAddr>));
    move |at| {
        let to = match wlan.load(Ordering::SeqCst) {
            0 => return None,
            address => SocketAddr::from((Ipv4Addr::from(address), at.port())),
        };
        if to != at
            && let Ok(mut telling) = telling.lock()
            && telling.1 != Some(to)
        {
            telling.1 = Some(to);
            let _ = skyward_sys::kmsg(&format!("backup: the phone's address moved from {at} to {to}: listening there"));
            telling.0.tell(Event::Listening { address: Some(to.to_string()), file: file.clone() });
        }
        Some(to)
    }
}

/// Restore the backup a computer serves with `adb sideload`, read where it
/// lies there: all of it is checked before anything is written, as any
/// backup's is, and read again as it is written. A computer that goes away
/// is waited for; once anything is written, for as long as it takes, the
/// phone being of no use half written.
fn restore_from_computer(t: RestoreTask, c: Computer, teller: &Teller<Event>, cancel: &Arc<AtomicBool>) -> Result<Restored> {
    // Once the phone is being written, nothing stops the work: one asked to
    // just before finds it under way.
    let writing = Arc::new(AtomicBool::new(false));
    let stopped = {
        let (cancel, writing) = (cancel.clone(), writing.clone());
        move || cancel.load(Ordering::SeqCst) && !writing.load(Ordering::SeqCst)
    };
    let tell = |event: Event| {
        if matches!(event, Event::At { checking: false, .. }) {
            writing.store(true, Ordering::SeqCst);
        }
        teller.tell(event);
    };
    let door = door(c.answers, teller, stopped.clone());
    let taking = Taking { t, chosen: c.chosen, tell: &tell, stopped: &stopped, writing: writing.clone(), teller: teller.clone(), cancel };
    match wait_at(door, c.wlan, c.at, teller, None, taking) {
        // Stopped while it waited for the computer.
        Err(e) if stopped() && !e.is::<Refusal>() => Err(e.context(Cancelled)),
        other => other,
    }
}

/// Restoring the backup the computer serves, once what of it is `chosen`.
struct Taking<'a> {
    t: RestoreTask,
    chosen: Receiver<[bool; 5]>,
    tell: &'a dyn Fn(Event),
    stopped: &'a dyn Fn() -> bool,
    writing: Arc<AtomicBool>,
    teller: Teller<Event>,
    cancel: &'a AtomicBool,
}

impl Waited<Restored> for Taking<'_> {
    fn on<L: Line>(self, door: Door, mut conn: Connection<L>) -> Result<Restored> {
        let Taking { mut t, chosen, tell, stopped, writing, teller, cancel } = self;
        let offer = door.offered(&mut conn).map_err(|e| anyhow!(e).context(format!("wait for adb sideload on {}", L::ON)))?;
        tell(Event::AtWork);
        let again = door.again(move || writing.load(Ordering::SeqCst), move |away| {
            teller.tell(if away { Event::Away } else { Event::AtWork });
        });
        let packed = Packed::read(Served::open(conn, offer, Some(again)).context("read what the computer serves")?)?;
        let manifest = packed.manifest().clone();
        tell(Event::Found(Box::new(manifest.clone())));
        t.parts = loop {
            if stopped() {
                return Err(Cancelled.into());
            }
            match chosen.recv_timeout(Duration::from_millis(200)) {
                Ok(parts) => break parts,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Cancelled.into()),
            }
        };
        let restored = restore_from(t, &packed, &manifest, tell, cancel);
        // The command on the computer ends, saying whether it went well.
        if let Some(mut conn) = packed.into_inner().into_connection() {
            let _ = conn.finish_with(if restored.is_ok() { adb::DONE } else { adb::FAILED });
        }
        restored
    }
}

/// Find what the backup `t` goes through, and make it ready to be read.
fn plan(t: &BackupTask, cancel: &AtomicBool) -> Result<Planned> {
    // A phone without A/B slots keeps its partitions by their names alone,
    // and has no update snapshots and no second system.
    let slot = skyward_vab::current_slot()?;
    let suffix = slot.map_or("", |s| s.suffix());
    let [boot, system, data, media, efs] = t.parts;
    // The data partition whole goes with the boot and system partitions it
    // was made with, whose keys its own are bound to; internal storage is
    // in it.
    let whole = data && t.data_whole;
    let (boot, system, media) = (boot || whole, system || whole, media && !whole);
    if system && slot.is_some() {
        no_update()?;
    }
    let skipped = data_skipped(&t.skipped, FORMAT);
    let storage_skipped = storage_skipped();
    let mut plan: Vec<(Part, String, Source, u64)> = Vec::new();
    // What the parts' files take uncompressed: the bytes each holds, and
    // the data partition's archive headers.
    let mut needed = 0;
    if boot {
        // The boot partitions are backed up as the installed system's,
        // whose boot set goes back into them first.
        if slot.is_some() {
            skyward_systems::install::ensure_installed()?;
        }
        for name in BOOT {
            let device = partition(&format!("{name}{suffix}"));
            if device.exists() {
                let size = skyward_block::size_bytes(&device)?;
                plan.push((Part::Boot, name.to_string(), Source::Block(device), size));
            }
        }
    }
    if system && whole && slot.is_none() {
        let device = partition(SUPER);
        let size = skyward_block::size_bytes(&device)?;
        plan.push((Part::System, SUPER.to_string(), Source::Block(device), size));
    } else if system {
        // A partition of the slot that holds nothing has nothing to keep.
        for (base, size) in logical_sizes(slot)?.into_iter().filter(|(_, size)| *size > 0) {
            plan.push((Part::System, base.clone(), Source::Logical(base), size));
        }
    }
    if system {
        // What of the system the phone keeps outside super, whole.
        for name in &t.system_images {
            let device = partition(name);
            ensure!(device.exists(), "the phone has no partition {name}");
            let size = skyward_block::size_bytes(&device)?;
            plan.push((Part::System, name.clone(), Source::Block(device), size));
        }
    }
    let mut whole_of = None;
    let mut released = Vec::new();
    if whole {
        whole_of = Some(phone_as_it_is(&t.phone, &t.data_whole_keys)?);
        // Read as the storage holds it: nothing mounted from it changes it
        // meanwhile. The recovery never mounts the data partition where it
        // cannot open it; /metadata comes off until the backup is over.
        for name in WHOLE_DATA {
            let device = partition(name);
            ensure!(device.exists(), "the phone has no partition {name}");
            if name == WHOLE_DATA[0] {
                let points = mount::points_of(skyward_block::devnum(&device)?)?;
                ensure!(points.is_empty(), "the data partition is mounted at {points:?}");
            } else {
                released.push(Released::take(device.clone()).with_context(|| format!("take {name} off to read it whole"))?);
            }
            let size = skyward_block::size_bytes(&device)?;
            plan.push((Part::Data, name.to_string(), Source::Block(device), size));
        }
    }
    if data && !whole {
        let (bytes, entries) = archive::measure(Path::new(DATA), &skipped, cancel).context("measure the data partition's files")?;
        plan.push((Part::Data, "data".into(), Source::Data, bytes));
        needed += entries * ENTRY_BYTES;
    }
    if media {
        let (bytes, entries) = archive::measure(Path::new(SHARED_STORAGE), &storage_skipped, cancel).context("measure internal storage's files")?;
        plan.push((Part::Media, "media".into(), Source::Media, bytes));
        needed += entries * ENTRY_BYTES;
    }
    let mut phone = None;
    if efs {
        let kept = t.efs_kept.iter().filter(|name| t.efs_restore && !t.efs.contains(name) && partition(name).exists());
        if t.efs_restore {
            let serial = t.phone.serial.clone().context("the phone does not say its serial number, which a backup of its identity is bound to")?;
            phone = Some(skyward_backup::Phone { serial, bootloader: t.phone.bootloader.clone() });
        }
        for name in t.efs.iter().chain(kept) {
            let device = partition(name);
            ensure!(device.exists(), "the phone has no partition {name}");
            if t.efs_restore {
                // Read as the storage holds it, whole, with nothing mounted
                // from it changing it meanwhile.
                released.push(Released::take(device.clone()).with_context(|| format!("take {name} off to read it whole"))?);
            }
            let size = skyward_block::size_bytes(&device)?;
            plan.push((Part::Efs, name.clone(), Source::Block(device), size));
        }
    }
    // Compressed, what the files take is not known until they are written.
    // The data partition whole is always compressed, most of it being
    // blocks never written; all the rest has to fit at the least.
    let compress = t.compress || whole;
    needed += plan.iter().map(|p| p.3).sum::<u64>();
    let least = plan.iter().filter(|p| !(p.0 == Part::Data && WHOLE_DATA.contains(&p.1.as_str()))).map(|p| p.3).sum::<u64>();
    Ok(Planned {
        slot,
        plan,
        needed,
        least,
        compress,
        data_files: data && !whole,
        whole_of,
        phone,
        skipped,
        storage_skipped,
        _released: released,
    })
}

/// Put each part planned on `shelf`, one after another: gives them, and
/// what of the phone's files did not read and so is not in them.
fn make(p: &Planned, shelf: &mut dyn Shelf, tell: &dyn Fn(Event), cancel: &AtomicBool) -> Result<(Vec<Item>, Vec<Unread>)> {
    tell(Event::Plan(p.plan.iter().map(|(_, name, _, size)| (name.clone(), *size)).collect()));
    let mut items: Vec<Item> = Vec::new();
    let mut left_out = Vec::new();
    for (k, (part, name, source, size)) in p.plan.iter().enumerate() {
        let file = match (source, p.compress) {
            (Source::Data | Source::Media, false) => format!("{name}.tar"),
            (Source::Data | Source::Media, true) => format!("{name}.tar.lz4"),
            (Source::Block(_) | Source::Logical(_), false) => format!("{name}.img"),
            (Source::Block(_) | Source::Logical(_), true) => format!("{name}.img.lz4"),
        };
        let mut writer = Writer::create(&mut *shelf, &file, p.compress);
        let mut telling = Telling::new(tell, k, *size, false);
        let unread = match source {
            Source::Block(device) => {
                let mut from = File::open(device).with_context(|| format!("open {}", device.display()))?;
                copy(&mut from, &mut writer, *size, cancel, &mut telling).with_context(|| format!("back up {name}"))?;
                Vec::new()
            }
            Source::Logical(base) => {
                let whole = map_logical(p.slot, base, &format!("skyward-backup-{base}"), true)?;
                let copied = File::open(&whole.device)
                    .with_context(|| format!("open {}", whole.device.display()))
                    .and_then(|mut from| copy(&mut from, &mut writer, whole.size, cancel, &mut telling));
                skyward_vab::unmap_whole(&whole)?;
                copied.with_context(|| format!("back up {name}"))?;
                Vec::new()
            }
            Source::Data => {
                let unread = archive::pack(Path::new(DATA), &p.skipped, &mut writer, cancel, &mut |done| telling.done(done))
                    .context("back up the data partition's files")?;
                left_out.extend(on_the_phone(DATA, &unread));
                unread
            }
            Source::Media => {
                let unread = archive::pack(Path::new(SHARED_STORAGE), &p.storage_skipped, &mut writer, cancel, &mut |done| telling.done(done))
                    .context("back up internal storage's files")?;
                left_out.extend(on_the_phone(SHARED_STORAGE, &unread));
                unread
            }
        };
        items.push(Item { part: *part, name: name.clone(), stored: writer.finish()?, unread });
    }
    Ok((items, left_out))
}

/// What the backup `t`, planned as `p`, records of itself and its parts.
fn manifest_of(t: &BackupTask, p: &Planned, items: Vec<Item>) -> Result<Manifest> {
    Ok(Manifest {
        format: Manifest::layout(&items),
        device: t.device.clone(),
        made: t.made,
        slot: p.slot.map_or("", |s| s.suffix()).into(),
        system: t.system.clone(),
        android: t.android.clone(),
        data_key: if p.data_files { Some(data_key()?) } else { None },
        name: t.name.as_deref().and_then(skyward_backup::label),
        note: t.note.as_deref().and_then(skyward_backup::label),
        whole: p.whole_of.clone(),
        phone: p.phone.clone(),
        items,
    })
}

/// Read a part back from its files whole and see that it is what was
/// stored.
fn check(from: &dyn Shelved, stored: &Stored, cancel: &AtomicBool, telling: &mut Telling) -> Result<()> {
    let mut reader = Reader::open(from, stored);
    copy(&mut reader, &mut io::sink(), stored.size, cancel, telling)?;
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).context("read")?;
    ensure!(rest.is_empty(), "the backup holds more than was stored");
    reader.check(stored)
}

/// The index of a part in [`Part::ALL`].
fn index(part: Part) -> usize {
    Part::ALL.iter().position(|&p| p == part).expect("every part is listed")
}

/// A reader that counts the bytes it gives, where the count can be read
/// while the reader is lent out.
struct Counted<'a, R> {
    inner: R,
    read: &'a Cell<u64>,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.set(self.read.get() + n as u64);
        Ok(n)
    }
}

/// Restore the backup in the folder `t` names.
fn restore(t: RestoreTask, tell: &dyn Fn(Event), cancel: &AtomicBool) -> Result<Restored> {
    skyward_block::guard::writes_allowed("restoring a backup")?;
    let manifest = Manifest::read(&t.folder)?;
    let folder = t.folder.clone();
    restore_from(t, &folder, &manifest, tell, cancel)
}

/// Restore the backup `manifest` records, its files read from `from`.
fn restore_from(t: RestoreTask, from: &dyn Shelved, manifest: &Manifest, tell: &dyn Fn(Event), cancel: &AtomicBool) -> Result<Restored> {
    skyward_block::guard::writes_allowed("restoring a backup")?;
    if manifest.device != t.device {
        return Err(Refusal::OtherPhone(manifest.device.clone()).into());
    }
    if let Some(low) = skyward_install::low_charge_now()? {
        return Err(Refusal::LowCharge(low).into());
    }
    let slot = skyward_vab::current_slot()?;
    let mut items: Vec<&Item> = manifest.items.iter().filter(|i| t.parts[index(i.part)]).collect();
    // With the data partition whole, the recovery restoring stays.
    if items.iter().any(|i| i.whole_data()) {
        items.retain(|i| !(i.part == Part::Boot && i.name == RECOVERY));
    }
    // What is the phone's identity goes back its own way, and before all
    // else: where it does not, nothing else is begun. What went along with
    // it, or was put among it by whoever made the backup, goes nowhere.
    let identity = |i: &Item| t.efs_restore && i.part == Part::Efs;
    items.retain(|i| !identity(i) || t.efs.contains(&i.name));
    ensure!(!items.is_empty(), "nothing chosen to restore is in the backup");
    items.sort_by_key(|i| if identity(i) { None } else { RESTORE_ORDER.iter().position(|&p| p == i.part) });
    let of_identity: Vec<(usize, &Item)> = items.iter().enumerate().filter(|(_, i)| identity(i)).map(|(k, i)| (k, *i)).collect();
    // All that can be seen before anything is written.
    let system = items.iter().any(|i| i.part == Part::System);
    if slot.is_some() && (system || items.iter().any(|i| i.part == Part::Boot)) {
        no_update()?;
    }
    // Super is written over whole with its own record of what it holds, and
    // need not say what it holds now: a restore cut off may have left it
    // half written.
    let super_whole = slot.is_none() && items.iter().any(|i| i.part == Part::System && i.name == SUPER);
    let sizes = if system && !super_whole { logical_sizes(slot)? } else { Vec::new() };
    if items.iter().any(|i| i.whole_data()) {
        same_phone(&t, manifest, &items)?;
    }
    if !of_identity.is_empty() {
        identity::may_go_back(&t, manifest, &of_identity.iter().map(|(_, i)| *i).collect::<Vec<_>>())?;
    }
    for item in &items {
        match item.part {
            Part::Boot | Part::Efs => {
                let device = target(item, slot);
                ensure!(device.exists(), "the phone has no partition {}", device.display());
                // A partition the guard holds, as the S20 FE's EFS ones, is
                // refused before anything is written, not halfway through.
                if !identity(item) && skyward_block::guard::check(&device).is_err() {
                    return Err(Refusal::Held(item.name.clone()).into());
                }
                let size = skyward_block::size_bytes(&device)?;
                ensure!(size == item.stored.size, "{} holds {size} bytes, and its backup {}", device.display(), item.stored.size);
            }
            Part::System if t.system_images.contains(&item.name) || (item.name == SUPER && slot.is_none()) => {
                let device = partition(&item.name);
                ensure!(device.exists(), "the phone has no partition {}", device.display());
                if skyward_block::guard::check(&device).is_err() {
                    return Err(Refusal::Held(item.name.clone()).into());
                }
                let size = skyward_block::size_bytes(&device)?;
                ensure!(size == item.stored.size, "{} holds {size} bytes, and its backup {}", device.display(), item.stored.size);
            }
            Part::System => {
                let size = sizes.iter().find(|(base, _)| *base == item.name).map(|(_, size)| *size);
                if size != Some(item.stored.size) {
                    return Err(Refusal::Resized(item.name.clone()).into());
                }
            }
            Part::Data if item.whole_data() => {
                let device = partition(&item.name);
                ensure!(device.exists(), "the phone has no partition {}", device.display());
                if skyward_block::guard::check(&device).is_err() {
                    return Err(Refusal::Held(item.name.clone()).into());
                }
                let size = skyward_block::size_bytes(&device)?;
                ensure!(size == item.stored.size, "{} holds {size} bytes, and its backup {}", device.display(), item.stored.size);
            }
            Part::Data => {
                if let (Some(was), Some(now)) = (&manifest.android, &t.android)
                    && let (Some(backed_up), Some(running)) = (release(was), release(now))
                    && running < backed_up
                {
                    return Err(Refusal::OlderAndroid { was: was.clone(), now: now.clone() }.into());
                }
            }
            Part::Media => {}
        }
    }
    // A data partition made afresh since the backup, as a factory reset
    // makes it, has another key: the backup's files go into it under the
    // keys it has now.
    let afresh = match items.iter().any(|i| i.part == Part::Data && !i.whole_data()) {
        true => manifest.data_key.as_deref() != Some(data_key()?.as_str()),
        false => false,
    };
    tell(Event::Plan(items.iter().map(|i| (i.name.clone(), i.stored.size)).collect()));
    // A damaged backup is not written anywhere.
    for (k, item) in items.iter().enumerate() {
        let mut telling = Telling::new(tell, k, item.stored.size, true);
        check(from, &item.stored, cancel, &mut telling).with_context(|| format!("check {}", item.name))?;
    }
    let whole = |i: &Item| {
        matches!(i.part, Part::Boot | Part::Efs) || (i.part == Part::System && (t.system_images.contains(&i.name) || (i.name == SUPER && slot.is_none()))) || i.whole_data()
    };
    for item in items.iter().filter(|i| whole(i)) {
        let device = target(item, slot);
        for point in mount::points_of(skyward_block::devnum(&device)?)? {
            mount::umount(&point).with_context(|| format!("{} is in use at {}", device.display(), point.display()))?;
        }
    }
    // A phone without A/B slots has one copy of each partition: a restore
    // cut off leaves them half written, which the recovery tells at its next
    // start by a mark in the cache partition, made ready while the phone's
    // table, which says where that is, still shows. A mark that cannot be
    // made does not stop the restore.
    let mark = slot.is_none().then_some(Path::new(skyward_install::CACHE_POINT));
    let marking = |made: Result<()>| {
        if let Err(e) = made {
            let _ = skyward_sys::kmsg(&format!("the mark of a restore under way is not as it should be: {e:#}"));
        }
    };
    if mark.is_some() {
        marking(skyward_install::cache_writable());
    }
    // All of the phone's identity is taken in, and what is there now kept,
    // before anything is taken off or written.
    let mut identity_kept = None;
    let identities = match of_identity.is_empty() {
        true => None,
        false => Some(Identity::read(from, &of_identity)?),
    };
    if let Some(identity) = identities.as_ref().filter(|identity| !identity.there_already()) {
        let cache = Path::new(skyward_install::CACHE_POINT);
        let kept = identity.keep(cache, &t).context("keep what the partitions of the phone's identity hold now, without which nothing is written")?;
        skyward_sys::kmsg(&format!("what the partitions of the phone's identity hold now is kept in {}", kept.display()))?;
        identity_kept = Some(kept);
    }
    match super_whole.then(|| logical_sizes(slot)) {
        // Nothing is mounted from a super that does not say what it holds.
        Some(Err(e)) => skyward_sys::kmsg(&format!("super does not say what it holds, and is written over: {e:#}"))?,
        _ if system => (t.detach)().context("take the slot's partitions off before writing over them")?,
        _ => {}
    }
    // The boot partitions are restored as the installed system's, whose
    // boot set goes back into them first, so that the second system's is
    // not left kept as being there.
    if slot.is_some() && items.iter().any(|i| i.part == Part::Boot) {
        skyward_systems::install::ensure_installed()?;
    }
    let begin = || {
        if let Some(cache) = mark {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            marking(unfinished::begin(cache, unfinished::RESTORE_MARK, "restore", manifest.size(), now));
        }
    };
    // One of a restore cut off before this one stays where this one comes to
    // nothing.
    let earlier = mark.and_then(|cache| unfinished::found(cache, unfinished::RESTORE_MARK));
    begin();
    if let Some(identity) = &identities {
        // No system installed makes these whole again.
        if let (Some(cache), Some(_)) = (mark, &identity_kept) {
            marking(unfinished::past_system(cache));
        }
        if let Err(e) = identity.write(identity_kept.as_deref().unwrap_or(Path::new("")), tell) {
            if let (Some(cache), true) = (mark, e.is::<identity::PutBack>()) {
                marking(match earlier {
                    Some(earlier) => unfinished::put_back(cache, unfinished::RESTORE_MARK, &earlier),
                    None => unfinished::end(cache, unfinished::RESTORE_MARK),
                });
            }
            return Err(e);
        }
        begin();
    }
    // Once anything is written, the restore goes on to its end.
    let go_on = AtomicBool::new(false);
    let mut unmade = Vec::new();
    let mut past_system = false;
    for (k, item) in items.iter().enumerate().filter(|(_, i)| !identity(i)) {
        if let (Some(cache), false) = (mark, past_system || matches!(item.part, Part::Boot | Part::System)) {
            marking(unfinished::past_system(cache));
            past_system = true;
        }
        match item.part {
            Part::Boot | Part::Efs => {
                let mut telling = Telling::new(tell, k, item.stored.size * 2, false);
                write_image(&target(item, slot), from, &item.stored, false, &mut telling)?;
            }
            Part::System if whole(item) => {
                let mut telling = Telling::new(tell, k, item.stored.size * 2, false);
                write_image(&partition(&item.name), from, &item.stored, false, &mut telling)?;
            }
            Part::Data if item.whole_data() => {
                let mut telling = Telling::new(tell, k, item.stored.size * 2, false);
                write_image(&partition(&item.name), from, &item.stored, true, &mut telling)?;
            }
            Part::System => {
                let mut telling = Telling::new(tell, k, item.stored.size * 2, false);
                let whole = map_logical(slot, &item.name, &format!("skyward-restore-{}", item.name), false)?;
                let written = write_image(&whole.device, from, &item.stored, false, &mut telling);
                skyward_vab::unmap_whole(&whole)?;
                written?;
            }
            Part::Data | Part::Media => {
                let mut telling = Telling::new(tell, k, item.stored.size, false);
                let read = Cell::new(0);
                let mut reader = Reader::open(from, &item.stored);
                let from = Counted { inner: &mut reader, read: &read };
                let mut progress = |_: u64| telling.done(read.get());
                let mut gone = match item.part {
                    Part::Data => {
                        let backed_up = DataBackup { phone_skipped: &t.skipped, format: manifest.format, unread: &item.unread };
                        restore_data(from, Path::new(DATA), &backed_up, afresh, &go_on, &mut progress).context("restore the data partition's files")?
                    }
                    _ => restore_storage(from, Path::new(SHARED_STORAGE), &item.unread, &go_on, &mut progress)
                        .context("restore internal storage's files")?,
                };
                io::copy(&mut reader, &mut io::sink()).context("read the rest of the backup")?;
                reader.check(&item.stored)?;
                unmade.append(&mut gone);
            }
        }
        skyward_sys::kmsg(&format!("restored {}", item.name))?;
    }
    unsafe { libc::sync() };
    if let Some(cache) = mark {
        marking(unfinished::end(cache, unfinished::RESTORE_MARK));
    }
    Ok(Restored { unmade, identity_kept })
}

/// The phone as a backup of its data partition whole records it: by its
/// serial number, its bootloader, and what the partitions named `keys`, in
/// which its secure world keeps its own keys, hold.
fn phone_as_it_is(phone: &Phone, keys: &[String]) -> Result<Whole> {
    let serial = phone.serial.clone().context("the phone does not say its serial number, which a backup of the data partition whole is bound to")?;
    let mut sums = Vec::new();
    for name in keys {
        let device = partition(name);
        let size = skyward_block::size_bytes(&device).with_context(|| format!("the phone has no partition {name}"))?;
        let file = File::open(&device).with_context(|| format!("open {}", device.display()))?;
        sums.push((name.clone(), store::digest(file, size, &mut |_| {}).with_context(|| format!("read {}", device.display()))?));
    }
    Ok(Whole { serial, bootloader: phone.bootloader.clone(), keys: sums })
}

/// Before anything is written, see that a backup holding the data
/// partition whole goes back as it has to for its data to open: onto a
/// phone that restores one, the one it was made on, as that phone was;
/// the data partition with /metadata, which holds its key; and with the
/// boot and system partitions it was made with, but for the recovery.
fn same_phone(t: &RestoreTask, manifest: &Manifest, items: &[&Item]) -> Result<()> {
    ensure!(t.data_whole, "this phone's configuration does not restore a data partition backed up whole");
    for name in WHOLE_DATA {
        ensure!(items.iter().any(|i| i.whole_data() && i.name == name), "the data partition goes back whole only with {}", WHOLE_DATA.join(" and "));
    }
    let with = |i: &Item| (i.part == Part::Boot && i.name != RECOVERY) || i.part == Part::System;
    for needed in manifest.items.iter().filter(|i| with(i)) {
        ensure!(items.iter().any(|i| i.part == needed.part && i.name == needed.name), "the data partition goes back whole only with the boot and system partitions it was backed up with, {} among them", needed.name);
    }
    let was = manifest.whole.as_ref().context("the backup does not say which phone its data partition is of")?;
    let now = phone_as_it_is(&t.phone, &was.keys.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>())?;
    if now.serial != was.serial {
        return Err(Refusal::OtherPhone(format!("{} {}", manifest.device, was.serial)).into());
    }
    if let (Some(was), Some(now)) = (&was.bootloader, &now.bootloader)
        && was != now
    {
        return Err(Refusal::Changed(format!("bootloader {was} → {now}")).into());
    }
    for ((name, was), (_, now)) in was.keys.iter().zip(&now.keys) {
        if was != now {
            return Err(Refusal::Changed(name.clone()).into());
        }
    }
    Ok(())
}

/// The Android a release names, by its number: 17 for "17", 8 for "8.1.0".
fn release(text: &str) -> Option<u32> {
    text.split('.').next()?.trim().parse().ok()
}

/// The users the phone whose data partition is at `data` has: the system
/// makes each a folder named by the user's number, under a key of the
/// user's own.
fn users(data: &Path) -> Result<BTreeSet<u32>> {
    let folder = data.join(USERS);
    let mut users = BTreeSet::new();
    for entry in fs::read_dir(&folder).with_context(|| format!("read {}", folder.display()))? {
        let entry = entry.with_context(|| format!("read {}", folder.display()))?;
        let kind = entry.file_type().with_context(|| format!("look at {}", entry.path().display()))?;
        if let Some(user) = entry.file_name().to_str().and_then(|name| name.parse().ok())
            && kind.is_dir()
        {
            users.insert(user);
        }
    }
    Ok(users)
}

/// The user that `rel`, from the data partition, is kept for alone outside
/// the folders a key of that user's own begins in: the system's record of
/// the user, which is what has it count the user among the phone's, with
/// the copies it keeps of the record as it writes; the settings it keeps
/// for them; the certificates they trust; and their apps' profiles.
fn user_of(rel: &Path) -> Option<u32> {
    let names: Vec<&str> = rel.components().map(|c| c.as_os_str().to_str().unwrap_or_default()).collect();
    let name = match names.as_slice() {
        ["system", "users", name, ..] | ["misc", "user", name, ..] | ["misc", "profiles", "cur", name, ..] => name,
        _ => return None,
    };
    name.split('.').next()?.parse().ok()
}

/// How a backup's files of the data partition were taken: what of the
/// partition the phone's own secure world keeps in step, which backups
/// leave out; the layout the backup is in; and what did not read as it was
/// made.
struct DataBackup<'a> {
    phone_skipped: &'a [String],
    format: u32,
    unread: &'a [Unread],
}

/// Make the data partition at `data` hold the files the backup read from
/// `from` holds of it: all but what backups leave out and what did not
/// read as this one was made, which stay as the phone has them, as do the
/// phone's own keys, under which the backup's files are written. Nothing
/// kept for one user alone is put back for a user the phone has not got,
/// whose own folders only the system makes: the system counts as its users
/// those it has a record of. On a data partition made `afresh` since a
/// backup in the layout before, which holds nothing of the apps' folders in
/// internal storage, what is in those folders now goes: it is owned by the
/// apps as the system made afresh numbered them, and the backup's apps,
/// numbered as they were, could not open it. Gives the folders of users
/// gone, which are not made.
fn restore_data(
    from: impl Read,
    data: &Path,
    backed_up: &DataBackup,
    afresh: bool,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<Vec<PathBuf>> {
    let users = users(data)?;
    let unread = backed_up.unread.to_vec();
    let skipped = data_skipped(backed_up.phone_skipped, backed_up.format)
        .and(move |rel| archive::among(&unread, rel) || user_of(rel).is_some_and(|user| !users.contains(&user)));
    let unpacked = archive::unpack(from, data, &skipped, Others::Removed, cancel, progress)?;
    if afresh && backed_up.format == FORMAT_WITHOUT_STORAGE {
        empty_apps_folders(&data.join(STORAGE))?;
    }
    Ok(unpacked.unmade.iter().map(|u| data.join(u)).collect())
}

/// Put the users' own files the backup read from `from` holds back into
/// internal storage at `storage`: a file of the same name is the backup's
/// again, and what the backup does not hold stays, as does what was
/// `unread` as the backup was made. Gives the folders of users gone, which
/// are not made.
fn restore_storage(from: impl Read, storage: &Path, unread: &[Unread], cancel: &AtomicBool, progress: &mut dyn FnMut(u64)) -> Result<Vec<PathBuf>> {
    let unread = unread.to_vec();
    let skipped = storage_skipped().and(move |rel| archive::among(&unread, rel));
    let unpacked = archive::unpack(from, storage, &skipped, Others::Kept, cancel, progress)?;
    Ok(unpacked.unmade.iter().map(|u| storage.join(u)).collect())
}

/// Take away what the apps keep in each user's internal storage under
/// `storage`, the folders they keep it in staying.
fn empty_apps_folders(storage: &Path) -> Result<()> {
    for user in fs::read_dir(storage).with_context(|| format!("read {}", storage.display()))? {
        let user = user.with_context(|| format!("read {}", storage.display()))?.path();
        for kind in APPS_KINDS {
            let folder = user.join(APPS_FOLDER).join(kind);
            let entries = match fs::read_dir(&folder) {
                Ok(entries) => entries,
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => continue,
                Err(e) => return Err(e).with_context(|| format!("read {}", folder.display())),
            };
            for entry in entries {
                let entry = entry.with_context(|| format!("read {}", folder.display()))?;
                let kind = entry.file_type().with_context(|| format!("look at {}", entry.path().display()))?;
                match kind.is_dir() {
                    true => fs::remove_dir_all(entry.path()),
                    false => fs::remove_file(entry.path()),
                }
                .with_context(|| format!("take away {}", entry.path().display()))?;
            }
        }
    }
    Ok(())
}

/// The partition a part of a backup goes back to.
fn target(item: &Item, slot: Option<Slot>) -> PathBuf {
    match item.part {
        Part::Efs | Part::System => partition(&item.name),
        _ => partition(&format!("{}{}", item.name, slot.map_or("", |s| s.suffix()))),
    }
}

/// The most given back to the storage at once where a partition holds
/// nothing, so that how far the work has come goes on being told.
const EMPTY: u64 = 1 << 30;

/// Whether `bytes` are all zero.
fn empty(bytes: &[u8]) -> bool {
    let (head, body, tail) = unsafe { bytes.align_to::<u128>() };
    head.iter().chain(tail).all(|&b| b == 0) && body.iter().all(|&b| b == 0)
}

/// Copy `len` bytes from `from` to the partition `out` from its start, as
/// [`copy`] does, but for what holds nothing but zeros, a [`CHUNK`] or
/// more at a time: that is given back to the storage, which held nothing
/// there either as a filesystem that gives back what it frees was backed
/// up. Written, it would leave the storage as full as it can be, slower
/// and sooner worn out for it. Gives the stretches given back, in order,
/// for [`ReadBack`] to see that they read as zeros.
fn copy_thin(from: &mut impl Read, out: &File, len: u64, telling: &mut Telling) -> Result<Vec<Range<u64>>> {
    let mut emptied: Vec<Range<u64>> = Vec::new();
    let give_back = |stretch: Range<u64>, emptied: &mut Vec<Range<u64>>| -> Result<()> {
        if stretch.is_empty() {
            return Ok(());
        }
        if skyward_block::erase::discard_range(out, stretch.start, stretch.end - stretch.start).is_err() {
            // Storage that takes nothing back is written zeros.
            return zero(out, stretch);
        }
        match emptied.last_mut().filter(|last| last.end == stretch.start) {
            Some(last) => last.end = stretch.end,
            None => emptied.push(stretch),
        }
        Ok(())
    };
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    let mut holds_nothing = 0..0;
    while done < len {
        let want = (len - done).min(CHUNK as u64) as usize;
        from.read_exact(&mut buf[..want]).context("read")?;
        let here = done..done + want as u64;
        if empty(&buf[..want]) {
            if holds_nothing.is_empty() {
                holds_nothing = here.clone();
            }
            holds_nothing.end = here.end;
            if holds_nothing.end - holds_nothing.start >= EMPTY {
                give_back(std::mem::take(&mut holds_nothing), &mut emptied)?;
            }
        } else {
            give_back(std::mem::take(&mut holds_nothing), &mut emptied)?;
            out.write_all_at(&buf[..want], here.start).context("write")?;
        }
        done = here.end;
        telling.done(done);
    }
    give_back(holds_nothing, &mut emptied)?;
    Ok(emptied)
}

/// Write zeros over `stretch` of the partition `out`.
fn zero(out: &File, stretch: Range<u64>) -> Result<()> {
    let zeros = vec![0u8; CHUNK];
    let mut at = stretch.start;
    while at < stretch.end {
        let n = (stretch.end - at).min(CHUNK as u64);
        out.write_all_at(&zeros[..n as usize], at).context("write zeros")?;
        at += n;
    }
    Ok(())
}

/// Have the next reads of `open` come from the storage, not from the pages
/// the kernel keeps of it.
fn forget(open: &File) -> io::Result<()> {
    match unsafe { libc::posix_fadvise(open.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) } {
        0 => Ok(()),
        rc => Err(io::Error::from_raw_os_error(rc)),
    }
}

/// What the partition `back` holds, read from its start. What was given
/// back to the storage as holding nothing, `emptied`, reads as zeros on
/// most storage; where it does not, it is written zeros through `out` and
/// read again.
struct ReadBack<'a> {
    back: File,
    out: &'a File,
    emptied: &'a [Range<u64>],
    at: u64,
}

impl Read for ReadBack<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = self.back.read_at(buf, self.at)?;
        let end = self.at + n as u64;
        let first = self.emptied.partition_point(|e| e.end <= self.at);
        let given = self.emptied[first..].iter().take_while(|e| e.start < end).map(|e| e.start.max(self.at)..e.end.min(end));
        let mut wrong = false;
        for e in given.filter(|e| !empty(&buf[(e.start - self.at) as usize..(e.end - self.at) as usize])).collect::<Vec<_>>() {
            zero(self.out, e).map_err(io::Error::other)?;
            wrong = true;
        }
        if wrong {
            self.out.sync_data()?;
            forget(&self.back)?;
            n = self.back.read_at(&mut buf[..n], self.at)?;
        }
        self.at += n as u64;
        Ok(n)
    }
}

/// Write a part's image to the partition at `device`, then read it back
/// from the storage and see that it holds what was stored: twice the
/// part's bytes, told as they go. Where `thin`, what of it holds nothing is
/// given back to the storage rather than written.
fn write_image(device: &Path, from: &dyn Shelved, stored: &Stored, thin: bool, telling: &mut Telling) -> Result<()> {
    skyward_block::guard::check(device)?;
    let mut reader = Reader::open(from, stored);
    let mut out = OpenOptions::new().write(true).open(device).with_context(|| format!("open {}", device.display()))?;
    let written = match thin {
        true => copy_thin(&mut reader, &out, stored.size, telling),
        false => copy(&mut reader, &mut out, stored.size, &AtomicBool::new(false), telling).map(|()| Vec::new()),
    };
    let emptied = written.with_context(|| format!("write {}", device.display()))?;
    reader.check(stored)?;
    out.sync_all().with_context(|| format!("write {}", device.display()))?;
    // What is read back comes from the storage, not the pages just written.
    forget(&out).with_context(|| format!("drop the cached pages of {}", device.display()))?;
    let back = File::open(device).with_context(|| format!("open {}", device.display()))?;
    let back = ReadBack { back, out: &out, emptied: &emptied, at: 0 };
    let read = store::digest(back, stored.size, &mut |n| telling.done(stored.size + n)).with_context(|| format!("read {} back", device.display()))?;
    ensure!(read == stored.sha256, "{} reads back different from the backup", device.display());
    Ok(())
}

mod identity;
pub use identity::FOLDER as IDENTITY_FOLDER;

#[cfg(test)]
mod loop_phone;

#[cfg(test)]
mod tests {
    use super::*;
    use skyward_crypto::fscrypt::{self, NAME_BYTES};

    /// A folder for a test, in the folder the users' shared storage is in:
    /// on the data partition, and encrypted under no key of its own, as
    /// the data partition's own top is, so a folder in it takes a key the
    /// way the system's and each user's folders do.
    fn scratch(test: &str) -> PathBuf {
        let at = Path::new(SHARED_STORAGE).join(format!("skyward-backup-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&at);
        fs::create_dir_all(&at).unwrap();
        at
    }

    /// The `n`th key of a test, let into the filesystem `root` is on, as
    /// the kernel names it.
    fn key(root: &Path, n: u8) -> [u8; NAME_BYTES] {
        let raw: Vec<u8> = (0..64u8).map(|b| b.wrapping_mul(7) ^ n.wrapping_mul(31) ^ std::process::id() as u8).collect();
        fscrypt::add_key(root, &raw, false).unwrap()
    }

    /// Make `folder` and encrypt what it comes to hold under the key the
    /// kernel names `key`, as a phone encrypts its files: contents with
    /// AES-256-XTS, names with AES-256-CTS padded to 16 bytes.
    fn encrypted(folder: &Path, key: &[u8; NAME_BYTES]) {
        const SET_POLICY: u32 = 0x800c_6613;
        fs::create_dir_all(folder).unwrap();
        let mut policy = [0u8; 24];
        policy[..4].copy_from_slice(&[2, 1, 4, 2]);
        policy[8..].copy_from_slice(key);
        let dir = File::open(folder).unwrap();
        let set = unsafe { libc::ioctl(dir.as_raw_fd(), SET_POLICY as libc::Ioctl, policy.as_ptr()) };
        assert_eq!(set, 0, "encrypt {}: {}", folder.display(), io::Error::last_os_error());
    }

    /// Take the key the kernel names `key` out of the filesystem `folder`
    /// is on; nothing it was used on is open any more.
    fn remove_key(folder: &Path, key: &[u8; NAME_BYTES]) {
        const REMOVE_KEY: u32 = 0xc040_6618;
        const BY_IDENTIFIER: u32 = 2;
        let mut arg = [0u8; 64];
        arg[..4].copy_from_slice(&BY_IDENTIFIER.to_ne_bytes());
        arg[8..8 + NAME_BYTES].copy_from_slice(key);
        let dir = File::open(folder).unwrap();
        let removed = unsafe { libc::ioctl(dir.as_raw_fd(), REMOVE_KEY as libc::Ioctl, arg.as_mut_ptr()) };
        assert_eq!(removed, 0, "remove the key: {}", io::Error::last_os_error());
        assert_eq!(&arg[40..44], &[0; 4], "no file kept the key in use");
    }

    fn put(path: &Path, holds: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, holds).unwrap();
    }

    /// The folders of a data partition at `data` as the system makes them:
    /// its own under the key `system`, and for each of `users` those a key
    /// of the user's own begins in, in the folders that hold every user's.
    fn partition(data: &Path, system: &[u8; NAME_BYTES], users: &[(u32, [u8; NAME_BYTES])]) {
        for own in ["system", "misc"] {
            encrypted(&data.join(own), system);
        }
        fs::create_dir_all(data.join("unencrypted")).unwrap();
        for (user, key) in users {
            for of_every_user in [USERS, STORAGE] {
                encrypted(&data.join(of_every_user).join(user.to_string()), key);
            }
        }
    }

    fn quiet(_: u64) {}

    #[test]
    fn on_the_phone_a_backup_goes_back_under_the_keys_of_a_data_partition_made_afresh() {
        let root = scratch("afresh");
        let (was, now) = (root.join("was"), root.join("now"));
        let old_keys = [key(&root, 1), key(&root, 2), key(&root, 3)];
        let new_keys = [key(&root, 4), key(&root, 5)];
        // The phone as it was backed up: the owner, and a second user.
        partition(&was, &old_keys[0], &[(0, old_keys[1]), (10, old_keys[2])]);
        put(&was.join("unencrypted/ref"), b"the key it had");
        put(&was.join("system/users/userlist.xml"), b"the users then");
        put(&was.join("system/locksettings.db"), b"the screen lock then");
        put(&was.join("system/packages.list"), b"com.example 10123");
        put(&was.join("misc/vold/user_keys/de/0/encrypted_key"), b"wrapped then");
        for user in ["0", "10"] {
            put(&was.join("system/users").join(format!("{user}.xml")), b"a user then");
            put(&was.join("system/users").join(format!("{user}.xml.reservecopy")), b"a copy of it");
            put(&was.join("system/users").join(user).join("settings_secure.xml"), b"settings then");
            put(&was.join("misc/user").join(user).join("cacerts-added/1.0"), b"a certificate");
            put(&was.join("misc/profiles/cur").join(user).join("com.example/primary.prof"), b"a profile");
            put(&was.join(USERS).join(user).join("com.example/files/alarm"), b"7:00");
            put(&was.join(STORAGE).join(user).join("DCIM/Camera/IMG_0001.jpg"), b"a photo");
            put(&was.join(STORAGE).join(user).join("Android/data/com.example/files/export.txt"), b"exported");
            put(&was.join(STORAGE).join(user).join("Skyward/backups/20261021-200110/data.tar.000"), b"an older backup");
        }
        put(&was.join(STORAGE).join("obb/com.example/main.obb"), b"expansion");
        let never = AtomicBool::new(false);
        let (mut data, mut storage) = (Vec::new(), Vec::new());
        archive::pack(&was, &data_skipped(&[], FORMAT), &mut data, &never, &mut quiet).unwrap();
        archive::pack(&was.join(STORAGE), &storage_skipped(), &mut storage, &never, &mut quiet).unwrap();
        // The backup's keys are gone with the data partition it was made
        // on.
        fs::remove_dir_all(&was).unwrap();
        for old in &old_keys {
            remove_key(&root, old);
        }

        // The phone since a factory reset, started once: the owner alone.
        partition(&now, &new_keys[0], &[(0, new_keys[1])]);
        put(&now.join("unencrypted/ref"), b"the key it has now");
        put(&now.join("system/users/userlist.xml"), b"the users now");
        put(&now.join("system/users/0.xml"), b"a user now");
        put(&now.join("system/locksettings.db"), b"the screen lock now");
        put(&now.join("system/packages.list"), b"com.fresh 10087");
        put(&now.join("misc/vold/user_keys/de/0/encrypted_key"), b"wrapped now");
        put(&now.join(USERS).join("0/com.fresh/files/first"), b"made as it started");
        put(&now.join(STORAGE).join("0/DCIM/Camera/IMG_0002.jpg"), b"a photo since");
        put(&now.join(STORAGE).join("0/Android/data/com.fresh/files/first"), b"made as it started");
        assert_eq!(users(&now).unwrap(), BTreeSet::from([0]));

        let whole = DataBackup { phone_skipped: &[], format: FORMAT, unread: &[] };
        let unmade = restore_data(data.as_slice(), &now, &whole, true, &never, &mut quiet).unwrap();
        assert_eq!(unmade, [now.join(STORAGE).join("10"), now.join(USERS).join("10")], "the second user's own folders are not made");
        let read = |rel: &str| fs::read(now.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        assert_eq!(read("system/users/userlist.xml"), b"the users then");
        assert_eq!(read("system/users/0.xml"), b"a user then");
        assert_eq!(read("system/users/0/settings_secure.xml"), b"settings then");
        assert_eq!(read("system/packages.list"), b"com.example 10123");
        assert_eq!(read("misc/profiles/cur/0/com.example/primary.prof"), b"a profile");
        assert_eq!(read("user_de/0/com.example/files/alarm"), b"7:00");
        assert_eq!(read("media/0/Android/data/com.example/files/export.txt"), b"exported");
        assert_eq!(read("media/obb/com.example/main.obb"), b"expansion");
        for kept in [("unencrypted/ref", &b"the key it has now"[..]), ("system/locksettings.db", b"the screen lock now"), ("misc/vold/user_keys/de/0/encrypted_key", b"wrapped now")] {
            assert_eq!(read(kept.0), kept.1, "the phone's own keys and screen lock stay");
        }
        for gone in ["system/users/10.xml", "system/users/10.xml.reservecopy", "system/users/10", "misc/user/10", "misc/profiles/cur/10"] {
            assert!(!now.join(gone).exists(), "{gone}: the system finds no record of a user whose folders it cannot open");
        }
        for swept in ["user_de/0/com.fresh", "media/0/Android/data/com.fresh"] {
            assert!(!now.join(swept).exists(), "{swept}: an app the backup does not hold goes, with its folder in internal storage");
        }
        assert_eq!(read("media/0/DCIM/Camera/IMG_0002.jpg"), b"a photo since", "the user's own files stay");
        assert!(!now.join("media/0/DCIM/Camera/IMG_0001.jpg").exists(), "and are a part of their own");

        let unmade = restore_storage(storage.as_slice(), &now.join(STORAGE), &[], &never, &mut quiet).unwrap();
        assert_eq!(unmade, [now.join(STORAGE).join("10")]);
        assert_eq!(read("media/0/DCIM/Camera/IMG_0001.jpg"), b"a photo");
        assert_eq!(read("media/0/DCIM/Camera/IMG_0002.jpg"), b"a photo since", "what the backup does not hold stays");
        assert!(!now.join("media/0/Skyward/backups").exists(), "a backup holds none of the backups");
        assert_eq!(read("media/0/Android/data/com.example/files/export.txt"), b"exported");

        fs::remove_dir_all(&now).unwrap();
        for new in &new_keys {
            remove_key(&root, new);
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn on_the_phone_a_folder_whose_key_is_out_is_left_out_of_a_backup_and_stays_at_a_restore() {
        let root = scratch("closed");
        let (was, now) = (root.join("was"), root.join("now"));
        let (system, until_restart, since_restart) = (key(&root, 6), key(&root, 7), key(&root, 8));
        // A folder the system encrypts anew each time it starts: the key
        // of the start before is in no keyring.
        encrypted(&was.join("system"), &system);
        put(&was.join("system/packages.list"), b"com.example 10123");
        encrypted(&was.join("kept_until_restart"), &until_restart);
        put(&was.join("kept_until_restart/swap"), b"of the start before");
        remove_key(&root, &until_restart);
        let never = AtomicBool::new(false);
        assert_eq!(archive::measure(&was, &data_skipped(&[], FORMAT), &never).unwrap(), (17, 2), "it is not counted");
        let mut data = Vec::new();
        let unread = archive::pack(&was, &data_skipped(&[], FORMAT), &mut data, &never, &mut quiet).unwrap();
        assert_eq!(unread, [Unread { path: "kept_until_restart".into(), why: archive::Why::NoKey, said: None }]);

        encrypted(&now.join("system"), &system);
        put(&now.join("system/packages.list"), b"com.fresh 10087");
        encrypted(&now.join("kept_until_restart"), &since_restart);
        put(&now.join("kept_until_restart/swap"), b"of this start");
        fs::create_dir_all(now.join(USERS)).unwrap();
        let backed_up = DataBackup { phone_skipped: &[], format: skyward_backup::FORMAT_WITH_UNREAD, unread: &unread };
        assert!(restore_data(data.as_slice(), &now, &backed_up, false, &never, &mut quiet).unwrap().is_empty());
        assert_eq!(fs::read(now.join("system/packages.list")).unwrap(), b"com.example 10123");
        assert_eq!(fs::read(now.join("kept_until_restart/swap")).unwrap(), b"of this start", "what did not read stays as the phone has it");

        fs::remove_dir_all(&root).unwrap();
        for key in [&system, &since_restart] {
            remove_key(Path::new(SHARED_STORAGE), key);
        }
    }

    #[test]
    fn on_the_phone_a_backup_in_the_layout_before_holds_nothing_of_internal_storage() {
        let root = scratch("before");
        let (was, same, afresh) = (root.join("was"), root.join("same"), root.join("afresh"));
        for data in [&was, &same, &afresh] {
            put(&data.join("system/packages.list"), b"com.example 10123");
            put(&data.join(USERS).join("0/com.example/files/alarm"), b"7:00");
            put(&data.join(STORAGE).join("0/DCIM/Camera/IMG_0001.jpg"), b"a photo");
            for kind in APPS_KINDS {
                put(&data.join(STORAGE).join("0").join(APPS_FOLDER).join(kind).join("com.example/kept"), b"the app's own");
            }
            put(&data.join(STORAGE).join("0/Android/data/.nomedia"), b"");
        }
        let never = AtomicBool::new(false);
        let mut data = Vec::new();
        archive::pack(&was, &data_skipped(&[], FORMAT_WITHOUT_STORAGE), &mut data, &never, &mut quiet).unwrap();
        fs::write(same.join(USERS).join("0/com.example/files/alarm"), b"8:30").unwrap();

        // The data partition the backup was made on leaves internal
        // storage as it is.
        let before = DataBackup { phone_skipped: &[], format: FORMAT_WITHOUT_STORAGE, unread: &[] };
        assert!(restore_data(data.as_slice(), &same, &before, false, &never, &mut quiet).unwrap().is_empty());
        assert_eq!(fs::read(same.join(USERS).join("0/com.example/files/alarm")).unwrap(), b"7:00");
        for kind in APPS_KINDS {
            assert_eq!(fs::read(same.join(STORAGE).join("0/Android").join(kind).join("com.example/kept")).unwrap(), b"the app's own");
        }

        // One made afresh has the apps' folders emptied, the folders that
        // hold them and the user's own files staying.
        assert!(restore_data(data.as_slice(), &afresh, &before, true, &never, &mut quiet).unwrap().is_empty());
        for kind in APPS_KINDS {
            let folder = afresh.join(STORAGE).join("0/Android").join(kind);
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 0, "{}", folder.display());
        }
        assert_eq!(fs::read(afresh.join(STORAGE).join("0/DCIM/Camera/IMG_0001.jpg")).unwrap(), b"a photo");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn on_the_phone_what_is_kept_for_one_user_alone_is_told_by_where_it_is() {
        for (rel, user) in [
            ("system/users/10.xml", Some(10)),
            ("system/users/10.xml.reservecopy", Some(10)),
            ("system/users/999/settings_secure.xml", Some(999)),
            ("system/users/0", Some(0)),
            ("misc/user/10/cacerts-added/1.0", Some(10)),
            ("misc/profiles/cur/10/com.example/primary.prof", Some(10)),
            ("system/users/userlist.xml", None),
            ("system/users", None),
            ("misc/profiles/ref/com.example/primary.prof", None),
            ("user_de/10/com.example", None),
        ] {
            assert_eq!(user_of(Path::new(rel)), user, "{rel}");
        }
        assert_eq!((release("17"), release("8.1.0"), release("Baklava")), (Some(17), Some(8), None));
    }

    #[test]
    fn on_the_phone_what_was_given_back_as_empty_and_does_not_read_so_is_written_zeros() {
        let at = std::env::temp_dir().join(format!("skyward-read-back-{}", std::process::id()));
        let mut holds = vec![7u8; 3 * CHUNK + 4096];
        // Given back, the second chunk and the end read as they were: the
        // storage kept them. The third reads as zeros.
        holds[2 * CHUNK..3 * CHUNK].fill(0);
        fs::write(&at, &holds).unwrap();
        let emptied = [CHUNK as u64..3 * CHUNK as u64, 3 * CHUNK as u64 + 1024..3 * CHUNK as u64 + 4096];
        let out = OpenOptions::new().write(true).open(&at).unwrap();
        for buffer in [CHUNK, 1000, 3 * CHUNK] {
            fs::write(&at, &holds).unwrap();
            let mut back = ReadBack { back: File::open(&at).unwrap(), out: &out, emptied: &emptied, at: 0 };
            let (mut read, mut buf) = (Vec::new(), vec![0u8; buffer]);
            loop {
                match back.read(&mut buf).unwrap() {
                    0 => break,
                    n => read.extend_from_slice(&buf[..n]),
                }
            }
            let mut wanted = holds.clone();
            wanted[CHUNK..2 * CHUNK].fill(0);
            wanted[3 * CHUNK + 1024..].fill(0);
            assert!(read == wanted, "zeros where nothing was backed up, read {buffer} bytes at a time");
            assert!(fs::read(&at).unwrap() == wanted, "and on the storage");
        }
        fs::remove_file(&at).unwrap();
    }
}
