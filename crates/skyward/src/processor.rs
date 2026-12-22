//! The secure processor beside the secure world, on a phone that checks a
//! screen lock in it: started when one is answered, and let go of before
//! the phone leaves the recovery.
//!
//! The Galaxy S20 FE's keeps its records on persist and writes them at
//! every try. It opens only the ones it wrote last, so it is started over
//! the phone's own partition as Android starts it, never over a copy, and
//! only where nothing suggests the records are other than Android left
//! them: persist unmounted without an error and mounted nowhere, every
//! record there. All of that is made out read-only. Once it runs, nothing
//! takes its programs or its partition away until it is done writing, and
//! once they are gone it is not started again before the phone restarts:
//! the processor itself runs on, and holds what its programs held for it.

use crate::{ondemand, records, services};
use anyhow::{anyhow, bail, ensure, Context, Result};
use skyward_block::guard::{self, Let};
use skyward_block::{ext4, fstab, mount};
use skyward_config::{ramdisk, DeviceConfig, SecureProcessor};
use skyward_programs::secure::{Processor, Started};
use skyward_sys::Power;
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

/// The processor's driver, and what it is asked: whether something about
/// the processor has come about.
const DRIVER: &str = "/dev/spss_utils";
const IS_SIGNALED: u32 = 0xC008_5304;
const SIGNALED: u32 = 0xAAAA;

/// What comes about as the processor starts: its records are open, and the
/// loading of its apps is over, whether or not each was loaded.
const RECORDS_OPEN: u32 = 1;
const APPS_OVER: u32 = 2;

/// The property that says an app is loaded, before the app's name.
const LOADED: &str = "vendor.spcom.load.";

/// The account the processor's records belong to: Android's system.
const SYSTEM: u32 = 1000;

/// Where persist is mounted, read-only, to look at the records.
const LOOK: &str = "/skyward/records";

/// How long the processor may take to be up. Its programs give each part
/// of their start a minute, and Android's takes a few seconds.
const UP_TIMEOUT: Duration = Duration::from_secs(90);
const POLL: Duration = Duration::from_millis(50);

/// The records are done being written once nothing has changed in them for
/// so long: one try's writes are a few milliseconds each and follow one
/// another at once. Past the longest wait it is told and gone on from.
const QUIET: Duration = Duration::from_millis(1500);
const QUIET_TIMEOUT: Duration = Duration::from_secs(20);

/// How long after a wrong answer its write may show.
const TRY_SHOWS: Duration = Duration::from_secs(2);

/// Said where the configuration keeps the processor off.
const UNSUPPORTED: &str = "opening the files a screen lock guards is not supported on this phone";

/// Refuse to answer a screen lock where the configuration in the ramdisk
/// keeps the processor it is checked in off, or has it started by the
/// recovery service alone: for a command, which starts none.
pub fn command_answers() -> Result<()> {
    let config = Path::new("/").join(ramdisk::CONFIG);
    if config.exists() && let Some(spec) = DeviceConfig::load(&config)?.secure_processor {
        ensure!(spec.enabled, "{UNSUPPORTED}");
        bail!("this phone's screen lock is answered on the decrypt page only");
    }
    Ok(())
}

/// The processor as this program runs it.
struct Running {
    spec: SecureProcessor,
    programs: Processor,
    device: PathBuf,
    at: PathBuf,
    /// The partition is let be written for as long as this is kept.
    written: Let,
}

enum State {
    Off,
    Up(Box<Running>),
    /// It ran and its programs are gone.
    Over,
}

static STATE: Mutex<State> = Mutex::new(State::Off);

/// Whether `event` has come about.
fn signaled(event: u32) -> Result<bool> {
    let driver = File::open(DRIVER).with_context(|| format!("open {DRIVER}"))?;
    let mut asked = [event, 0];
    if unsafe { libc::ioctl(driver.as_raw_fd(), IS_SIGNALED as libc::c_int, asked.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("ask {DRIVER} about event {event}"));
    }
    Ok(asked[1] == SIGNALED)
}

/// Have the secure processor running, where the phone checks a screen lock
/// in it, with every program of the phone's keys that goes through it
/// started over it and agreeing with the secure world on how notes are
/// signed. The programs of the phone's keys are up by then.
pub fn up() -> Result<()> {
    let Some(spec) = ondemand::offered().and_then(|cfg| cfg.secure_processor.clone()) else { return Ok(()) };
    ensure!(spec.enabled, "{UNSUPPORTED}");
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    match *state {
        State::Up(_) => return Ok(()),
        State::Over => bail!("the phone's secure processor was stopped; restart the recovery to open the files"),
        State::Off => {}
    }
    let programs = ondemand::processor()?;
    let entry = fstab::partition(&spec.partition)?.with_context(|| format!("the phone's own table does not mount {}", spec.partition))?;
    let (device, at) = (PathBuf::from(fstab::device(&entry)?), PathBuf::from(&entry.mount_point));
    if signaled(RECORDS_OPEN)? {
        // An earlier run of the recovery service started it. Its programs
        // are gone on with only where they never stopped.
        let gone = programs.own.iter().find(|s| services::running(&s.service.path).is_none());
        if gone.is_some() || !mount::is_mount_point(&at)? {
            *state = State::Over;
            bail!("the phone's secure processor was stopped; restart the recovery to open the files");
        }
    } else {
        look(&spec, &device).with_context(|| format!("the phone's secure processor is not started, as its records on {} may not be whole", spec.partition))?;
        ensure!(programs.own.iter().all(|s| services::running(&s.service.path).is_none()), "a program of the secure processor runs with its records closed");
    }
    let written = Let::be_written(&device)?;
    // Nothing is held on to where it does not mount: letting go of
    // `written` marks the partition again.
    let mounted = fstab::mount(&spec.partition)?;
    ensure!(mounted == at, "{} is mounted on {}, not {}", spec.partition, mounted.display(), at.display());
    let running = Running { spec, programs, device, at, written };
    match start(&running) {
        Ok(()) => {
            *state = State::Up(Box::new(running));
            Ok(())
        }
        Err(e) => {
            *state = State::Over;
            Err(match running.stop() {
                Ok(()) => e,
                Err(r) => e.context(format!("and letting go of it failed: {r:#}")),
            })
        }
    }
}

/// Look, writing nothing, whether the partition at `device` holds the
/// processor's records as Android left them.
fn look(spec: &SecureProcessor, device: &Path) -> Result<()> {
    guard::writes_allowed("starting the secure processor")?;
    let mut head = vec![0; ext4::HEAD];
    File::open(device).with_context(|| format!("open {}", device.display()))?.read_exact(&mut head).with_context(|| format!("read {}", device.display()))?;
    ext4::left_whole(&head).with_context(|| format!("{}: start the system once and restart it to the recovery", spec.partition))?;
    let shown = mount::points_of(skyward_block::devnum(device)?)?;
    ensure!(shown.is_empty(), "{} is mounted already, on {}", spec.partition, shown.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "));
    let at = Path::new(LOOK);
    fs::create_dir_all(at).with_context(|| format!("make {LOOK}"))?;
    mount::mount_ro(device, at)?;
    let whole = records::check(&at.join(&spec.folder), &spec.records, SYSTEM);
    mount::umount(at)?;
    whole
}

/// Start the processor's programs, wait until it is up with the app that
/// checks a screen lock, and have the programs that go through it start
/// again over it.
fn start(running: &Running) -> Result<()> {
    let spec = &running.spec;
    for folder in &spec.made {
        fs::create_dir_all(folder).with_context(|| format!("make {folder}"))?;
        std::os::unix::fs::chown(folder, Some(SYSTEM), Some(SYSTEM)).with_context(|| format!("give {folder} to the system's account"))?;
    }
    skyward_sys::kmsg(&format!("{} is mounted on {} for the secure processor", spec.partition, running.at.display()))?;
    services::start(&running.programs.own, None)?;
    let until = Instant::now() + UP_TIMEOUT;
    while !signaled(APPS_OVER)? {
        ensure!(
            Instant::now() < until,
            "the phone's secure processor is not up after {} seconds; its records are {}",
            UP_TIMEOUT.as_secs(),
            if signaled(RECORDS_OPEN)? { "open" } else { "not open" }
        );
        thread::sleep(POLL);
    }
    let loaded = skyward_sys::prop(&format!("{LOADED}{}", spec.app)).and_then(|v| v.parse::<i64>().ok()).is_some_and(|v| v != 0);
    ensure!(loaded, "the phone's secure processor did not load {}", spec.app);
    skyward_sys::kmsg("the secure processor is up")?;
    end(&running.programs.through)?;
    services::start(&running.programs.through, None)?;
    let hardware = skyward_binder::driver::Binder::hardware()?;
    skyward_crypto::keymaster4::agree(&hardware)?;
    skyward_sys::kmsg("the secure processor and the secure world agreed on the key notes are signed with")
}

/// End `programs` for good, at the same time: each takes a while to be
/// known gone, and the phone may be waiting to leave.
fn end(programs: &[Started]) -> Result<()> {
    thread::scope(|scope| {
        let ending: Vec<_> = programs.iter().map(|s| scope.spawn(|| services::retire(std::slice::from_ref(&s.service)))).collect();
        ending.into_iter().try_for_each(|one| one.join().map_err(|_| anyhow!("ending a program of the secure processor broke off"))?)
    })
}

impl Running {
    fn read(&self) -> Result<Vec<Vec<u8>>> {
        records::read(&self.at.join(&self.spec.folder), &self.spec.records)
    }

    /// Let go of the processor: its askers first, then, once it is done
    /// writing, the programs that write for it, and its partition last.
    fn stop(self) -> Result<()> {
        end(&self.programs.through)?;
        if !records::settled(|| self.read(), QUIET, QUIET_TIMEOUT) {
            skyward_sys::kmsg(&format!("the secure processor still writes after {} seconds", QUIET_TIMEOUT.as_secs()))?;
        }
        end(&self.programs.own)?;
        unsafe { libc::sync() };
        mount::umount(&self.at)?;
        // An earlier run of the recovery service may have taken the mark
        // off, which `written` does not know of.
        drop(self.written);
        if guard::check(&self.device).is_err() {
            skyward_block::set_read_only(&self.device, true)?;
        }
        skyward_sys::kmsg(&format!("the secure processor is let go of, and {} unmounted", self.spec.partition))
    }
}

/// What the processor's records hold, where it runs.
pub fn records() -> Result<Option<Vec<Vec<u8>>>> {
    match &*STATE.lock().unwrap_or_else(|e| e.into_inner()) {
        State::Up(running) => running.read().map(Some),
        _ => Ok(None),
    }
}

/// Whether the processor took the try made since its records held
/// `before`: it writes them at every one it checks.
pub fn took_a_try(before: &[Vec<u8>]) -> bool {
    match &*STATE.lock().unwrap_or_else(|e| e.into_inner()) {
        State::Up(running) => records::changed(|| running.read(), before, TRY_SHOWS),
        _ => false,
    }
}

/// Let go of the processor where this program runs it.
pub fn let_go() -> Result<()> {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    match std::mem::replace(&mut *state, State::Off) {
        State::Up(running) => {
            *state = State::Over;
            running.stop()
        }
        was => {
            *state = was;
            Ok(())
        }
    }
}

/// Leave the recovery for `target`, letting go of the secure processor
/// first. What keeps it from being let go of does not keep the phone in
/// the recovery: Android itself waits for nothing here.
pub fn leave(target: Power) -> Result<()> {
    if let Err(e) = let_go().and_then(|()| wait_for_another()) {
        let _ = skyward_sys::kmsg(&format!("leaving with the secure processor not let go of: {e:#}"));
    }
    skyward_sys::power(target)
}

/// Wait until the processor another program runs, the recovery service
/// where a command leaves, is done writing.
fn wait_for_another() -> Result<()> {
    let config = Path::new("/").join(ramdisk::CONFIG);
    if !config.exists() {
        return Ok(());
    }
    let Some(spec) = DeviceConfig::load(&config)?.secure_processor else { return Ok(()) };
    let Some(entry) = fstab::partition(&spec.partition)? else { return Ok(()) };
    let at = PathBuf::from(&entry.mount_point);
    if !mount::is_mount_point(&at)? {
        return Ok(());
    }
    let folder = at.join(&spec.folder);
    ensure!(records::settled(|| records::read(&folder, &spec.records), QUIET, QUIET_TIMEOUT), "it still writes");
    unsafe { libc::sync() };
    Ok(())
}
