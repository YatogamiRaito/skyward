//! The programs that use the phone's keys, on a phone without A/B slots:
//! started only when its data partition is to be opened, and ended again
//! before an install lets go of the partitions they run from.
//!
//! Such a phone, the Galaxy S20 FE, starts its recovery with nothing
//! running from its partitions in super, so that an install can rewrite
//! super as it is. Its keys are Keymaster 4.0's, which the bootloader
//! hands the version of the image it starts: the recovery starts them
//! only where its own header says the version the system's does, so the
//! secure world sees what it sees as the system starts.

use crate::{keys, secure, services};
use anyhow::{ensure, Context, Result};
use skyward_config::{DeviceConfig, Service};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// The configuration of a phone whose keys are started on demand; none on
/// a phone that starts them as the recovery starts.
static OFFERED: OnceLock<DeviceConfig> = OnceLock::new();

/// The programs started, once they are.
static UP: Mutex<Option<Vec<Service>>> = Mutex::new(None);

/// Where the partitions are, and what of one holds its header.
const BY_NAME: &str = "/dev/block/by-name";

/// Where the keys of the data partition are kept, as a phone with A/B
/// slots has it mounted when its partitions are; one without has it
/// mounted by nothing.
const METADATA: &str = "/metadata";
const HEADER_BYTES: usize = 8192;

/// Have the phone's keys started on demand, as `cfg` says to start them.
pub fn offer(cfg: &DeviceConfig) {
    let _ = OFFERED.set(cfg.clone());
}

/// Start the programs that use the phone's keys where they are started on
/// demand and are not up: the versions of the recovery and the system
/// first, which must be one. A start that fails ends what it started.
pub fn keys_up() -> Result<()> {
    let Some(cfg) = OFFERED.get() else { return Ok(()) };
    let mut up = UP.lock().unwrap_or_else(|e| e.into_inner());
    if up.is_some() {
        return Ok(());
    }
    one_version()?;
    let metadata = Path::new(METADATA);
    if !skyward_block::mount::is_mount_point(metadata)? {
        let filesystem = skyward_block::mount::mount_ro(&Path::new(BY_NAME).join("metadata"), metadata)?;
        skyward_sys::kmsg(&format!("{METADATA} is mounted read-only ({filesystem}), for the keys it keeps"))?;
    }
    let props = skyward_info::installed_props_without_slots()?;
    let found = secure::libraries().and_then(|libraries| keys::found_without_slots(libraries.as_deref()));
    let mut programs: Vec<Service> = cfg.services.iter().filter(|s| s.runs_on(&props)).cloned().collect();
    if let Some(steps) = found.as_ref().ok().and_then(|found| found.steps.as_deref().ok()) {
        programs.extend(keys::programs(steps));
    }
    if let Err(e) = crate::bring_up_with(cfg, &props, found) {
        let ended = services::retire(&programs).and_then(|()| secure::close_bundles());
        return Err(match ended {
            Ok(()) => e,
            Err(r) => e.context(format!("and ending what was started failed: {r:#}")),
        });
    }
    *up = Some(programs);
    Ok(())
}

/// End the programs [`keys_up`] started, where it did, and close the
/// bundles of libraries opened for them, so that nothing holds the
/// partitions in super. They are started again when asked for.
pub fn retire() -> Result<()> {
    let mut up = UP.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(programs) = up.take() {
        services::retire(&programs)?;
        secure::close_bundles()?;
    }
    Ok(())
}

/// Refuse unless the recovery's header says the OS version and patch level
/// the boot partition's does: the bootloader hands the secure world those
/// of the image it starts, and a key service handed others than the
/// system's refuses the keys or asks to upgrade them.
fn one_version() -> Result<()> {
    let of = |name: &str| -> Result<skyward_bootimg::OsVersionPatch> {
        let path = Path::new(BY_NAME).join(name);
        let mut head = Vec::with_capacity(HEADER_BYTES);
        fs::File::open(&path).with_context(|| format!("open {}", path.display()))?.take(HEADER_BYTES as u64).read_to_end(&mut head).with_context(|| format!("read {}", path.display()))?;
        skyward_bootimg::os_version_patch_of(&head).with_context(|| format!("read the header of {}", path.display()))
    };
    let (recovery, boot) = (of("recovery")?, of("boot")?);
    ensure!(
        recovery == boot,
        "the recovery says it is {recovery:?} and the system {boot:?}; the keys are used only by a recovery that says what the system says, built with --os-version-of the phone's boot image"
    );
    skyward_sys::kmsg(&format!("the recovery and the system both say {boot:?}"))
}
