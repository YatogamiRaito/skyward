//! The programs a recovery starts to use the keys the phone keeps in its
//! secure world, found in what the phone's own partitions say: which
//! program serves each service the recovery asks, and how the phone's init
//! starts it.

use crate::description::{Described, Kind};
use crate::phone::{Happens, Phone};
use crate::script::{Program, Socket};
use anyhow::{bail, ensure, Context, Result};
use skyward_config::Service;
use std::path::Path;

/// The key service, and the packages whose services it serves besides: it
/// is one program behind them all.
const KEYS: &str = "android.hardware.security.keymint.IKeyMintDevice/default";
const KEY_PACKAGES: [&str; 3] = ["android.hardware.security.keymint", "android.hardware.security.secureclock", "android.hardware.security.sharedsecret"];

/// The key service of the older kind, Keymaster, by its package and its
/// interface, which phones that shipped before KeyMint serve; and the
/// instance of it in a secure processor beside the secure world, which
/// Samsung's own waits for as it starts.
const OLDER_KEYS: (&str, &str) = ("android.hardware.keymaster", "IKeymasterDevice");
const STRONGBOX: &str = "strongbox";

/// The credential service and the boot control, each by its package and
/// its interface; a phone has either as a service of the newer kind or of
/// the older.
const CREDENTIALS: (&str, &str) = ("android.hardware.gatekeeper", "IGatekeeper");
const BOOT: (&str, &str) = ("android.hardware.boot", "IBootControl");

/// The weaver, on phones that keep a part of each user's secret in a
/// secure element.
const WEAVER: &str = "android.hardware.weaver.IWeaver/default";

/// The service of one secure element, by its package and its interface,
/// and what the ones built into the phone are named after, as opposed to
/// the SIM cards'.
const ELEMENT: (&str, &str) = ("android.hardware.secure_element", "ISecureElement");
const EMBEDDED: &str = "eSE";

/// Android's secure element service, which in the system an app serves and
/// in a recovery the recovery does.
const ELEMENT_SERVICE: &str = skyward_omapi::SERVICE;

/// Which of a service the recovery asks: the one every phone has.
const INSTANCE: &str = "default";

/// What a weaver reaches its secure element through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Through {
    /// Android's secure element service.
    ElementService,
    /// A service of the secure element's maker's own, by its interface.
    Own(&'static str),
}

/// The driver of the chip a secure element is in: the kernel module it is,
/// which the phone loads as it boots and a recovery leaves out, and the
/// device node it makes, which the secure element's own service opens as
/// the account the phone's rules for its nodes give it to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Driver {
    pub module: &'static str,
    pub node: &'static str,
}

/// The driver of NXP's NFC controller, which NXP's secure element is in.
const NXP_CONTROLLER: Driver = Driver { module: "nxp-nci", node: "/dev/nq-nci" };

/// The makes of weaver, each by what the name of its program ends in, the
/// longer endings first, with the driver its secure element takes where a
/// recovery has to load one: Thales' and NXP's go through Android's secure
/// element service, and Goodix's, whose program is named after no maker,
/// through Goodix's own.
const WEAVERS: [(&str, Through, Option<Driver>); 3] = [
    (".thales", Through::ElementService, None),
    (".nxp-qti", Through::ElementService, Some(NXP_CONTROLLER)),
    ("weaver-service", Through::Own("vendor.goodix.hardware.secure_element_aidl.IGdxEse"), None),
];

/// Qualcomm's programs between Android and the secure world, by the names
/// of their files: the one that registers the listeners the secure world
/// calls back through, with the property it sets once they are registered,
/// and the ones the secure world's apps are opened through.
const LISTENERS: &str = "qseecomd";
const LISTENERS_READY: &str = "vendor.sys.listeners.registered";
const OPENERS: [&str; 2] = ["ssgtzd", "hlosminkdaemon"];

/// The directory for hardware services of the older kind, by the name init
/// knows it under, and the property it sets once it takes calls.
const HARDWARE_DIRECTORY: &str = "hwservicemanager";
const HARDWARE_DIRECTORY_READY: &str = "hwservicemanager.ready";

/// The folders a program's libraries are looked for in, by the partition
/// the program is on: the recovery's own come before the vendor
/// partition's, which carries its own copies of the lowest of them, and a
/// program loading those would not be understood by the recovery's service
/// directory; with the vendor partition's comes its folder of hardware
/// libraries, where Android has a program on either partition look too.
/// The directory for hardware services is the installed system's own
/// program and runs on its libraries alone.
const VENDOR_LIBRARIES: [&str; 3] = ["/system/lib64", "/vendor/lib64", "/vendor/lib64/hw"];
const ODM_LIBRARIES: [&str; 4] = ["/system/lib64", "/vendor/lib64", "/vendor/lib64/hw", "/odm/lib64"];
const SYSTEM_LIBRARIES: [&str; 3] = ["/mnt/system/system/lib64/bootstrap", "/mnt/system/system/lib64", "/mnt/system_ext/lib64"];

/// The installed system's folders, where a program on the vendor or the
/// odm partition finds the few libraries it asks for that none of its own
/// folders has: the ones Android lets such a program share with the
/// system, which a recovery may not carry.
const SHARED_LIBRARIES: [&str; 2] = ["/mnt/system/system/lib64", "/mnt/system/system/lib64/bootstrap"];

/// The folders the program a script names `path` finds its libraries in,
/// in the order they are looked in: those of its partition, then `bundle`,
/// where a recovery has opened the libraries the phone's partitions were
/// built against, then, for a program on the vendor or the odm partition,
/// the installed system's. The bundle comes before those: the installed
/// system carries libraries under the names of the bundle's, built for its
/// own programs.
pub(crate) fn libraries_of(path: &str, bundle: Option<&Path>) -> Vec<String> {
    let (own, shared): (&[&str], &[&str]) = match path.split('/').nth(1) {
        Some("vendor") => (&VENDOR_LIBRARIES, &SHARED_LIBRARIES),
        Some("odm") => (&ODM_LIBRARIES, &SHARED_LIBRARIES),
        _ => (&SYSTEM_LIBRARIES, &[]),
    };
    let bundle = bundle.map(|dir| dir.to_string_lossy().into_owned());
    own.iter().map(|l| l.to_string()).chain(bundle).chain(shared.iter().map(|l| l.to_string())).collect()
}

/// A program to start, with what init gives it that a recovery has to
/// give it too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub service: Service,
    pub sockets: Vec<Socket>,
    pub environment: Vec<(String, String)>,
    /// It holds on to a service the recovery serves itself, which goes
    /// when the recovery's own program ends: one an earlier run of the
    /// recovery left running is ended and started anew.
    pub anew: bool,
}

impl From<Service> for Started {
    /// A program init gives nothing besides what `service` says.
    fn from(service: Service) -> Started {
        Started { service, sockets: Vec::new(), environment: Vec::new(), anew: false }
    }
}

/// One thing to do, in the order they are done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Start a program of the phone's and wait until it is ready.
    Start(Box<Started>),
    /// Load the driver of the chip a secure element is in, and give the
    /// node it makes to whom the phone's own rules give it.
    Drive(Driver),
    /// Serve Android's secure element service, with a reader for each
    /// secure element whose own service has registered by then.
    ServeElements,
}

/// What a program is ready with.
enum Ready {
    Nothing,
    Property(&'static str),
    Service(String),
    HardwareService(String),
}

/// What to do, in order: start the listeners and the openers of the secure
/// world, the key service, the directory for hardware services where the
/// phone has services of the older kind, and the credential service; on a
/// phone with a weaver, load the driver its secure element takes, start
/// what the weaver reaches its secure element through, serving Android's
/// secure element service where that is what it goes through, and the
/// weaver; and start the boot control, where the phone has one.
///
/// A phone that describes no KeyMint and serves Keymaster has the
/// directory for hardware services started first, then Keymaster's
/// instance in the secure processor where it describes one, then the one
/// in the secure world, which is the key service.
pub fn steps(phone: &Phone) -> Result<Vec<Step>> {
    let mut out = Vec::new();
    let start = |out: &mut Vec<Step>, started: Started| out.push(Step::Start(Box::new(started)));
    let newer = described(phone, Kind::Aidl, KEYS).is_some();
    if let Some(listeners) = named(phone, LISTENERS)? {
        // The listeners of a phone whose keys Keymaster serves are of an
        // older build that sets no property once they are registered (the
        // Galaxy S20 FE's sets none, measured), and its init waits for
        // none: they are started and not waited for.
        let ready = match newer {
            true => Ready::Property(LISTENERS_READY),
            false => Ready::Nothing,
        };
        start(&mut out, started(phone, listeners, ready, Vec::new()));
    }
    for opener in OPENERS {
        if let Some(program) = named(phone, opener)? {
            start(&mut out, started(phone, program, Ready::Nothing, Vec::new()));
        }
    }

    let older = match newer {
        true => None,
        false => Some(offered(phone, OLDER_KEYS).filter(|(_, kind)| *kind == Kind::Hidl).with_context(|| format!("the phone describes neither {KEYS} nor a Keymaster"))?.0),
    };
    let (credentials, credentials_kind) = offered(phone, CREDENTIALS).context("the phone describes no credential service")?;
    let boot = offered(phone, BOOT);
    let alone = |_: &Described| false;

    if newer {
        let keys = behind(phone, "the key service", KEYS, |file| file.contains("keymint") && !file.contains("strongbox"))?;
        let with_keys = |d: &Described| d.instance == INSTANCE && KEY_PACKAGES.contains(&d.package.as_str());
        start(&mut out, started(phone, keys, Ready::Service(KEYS.into()), besides(phone, keys, KEYS, with_keys)));
    }
    if older.is_some() || credentials_kind == Kind::Hidl || boot.as_ref().is_some_and(|(_, kind)| *kind == Kind::Hidl) {
        let directory = phone
            .programs
            .iter()
            .find(|p| p.name == HARDWARE_DIRECTORY && phone.carries(p))
            .context("the phone has hardware services of the older kind, and no directory for them among the programs its scripts name")?;
        start(&mut out, started(phone, directory, Ready::Property(HARDWARE_DIRECTORY_READY), Vec::new()));
    }
    if let Some(keys) = older {
        let instance = keys.rsplit_once('/').map_or(keys.as_str(), |(interface, _)| interface);
        let strongbox = format!("{instance}/{STRONGBOX}");
        if phone.services.iter().any(|s| s.described.kind == Kind::Hidl && s.described.name() == strongbox) {
            let program = behind(phone, "the key service of the secure processor", &strongbox, |file| file.contains("keymaster") && file.contains(STRONGBOX))?;
            start(&mut out, started(phone, program, Ready::HardwareService(strongbox.clone()), Vec::new()));
        }
        let program = behind(phone, "the key service", &keys, |file| file.contains("keymaster") && !file.contains(STRONGBOX))?;
        let registers = besides(phone, program, &keys, alone);
        start(&mut out, started(phone, program, Ready::HardwareService(keys), registers));
    }
    let ready = |name: String, kind: Kind| match kind {
        Kind::Aidl => Ready::Service(name),
        Kind::Hidl => Ready::HardwareService(name),
    };
    let program = behind(phone, "the credential service", &credentials, |file| file.contains("gatekeeper"))?;
    let registers = besides(phone, program, &credentials, alone);
    start(&mut out, started(phone, program, ready(credentials, credentials_kind), registers));

    if described(phone, Kind::Aidl, WEAVER).is_some() {
        out.extend(weaver(phone)?);
    }

    // A phone without A/B slots has no boot control to start.
    if let Some((boot, boot_kind)) = boot {
        let program = behind(phone, "the boot control", &boot, |file| file.starts_with(BOOT.0))?;
        let registers = besides(phone, program, &boot, alone);
        start(&mut out, started(phone, program, ready(boot, boot_kind), registers));
    }
    Ok(out)
}

/// The description that tells of the service `name`, where it is the one
/// of `program` alone: a description named as the program's script is
/// tells of what that program registers and of nothing else. One named
/// otherwise may tell of what several programs register, as the one a
/// whole partition shares does, or one that tells of an NFC chip's service
/// and of the secure element's in the chip.
fn own_description<'a>(phone: &'a Phone, program: &Program, name: &str) -> Option<&'a str> {
    let told = described(phone, Kind::Aidl, name)?;
    (!program.script.is_empty() && stem(&program.script) == stem(&told.file)).then_some(told.file.as_str())
}

/// What `program`, ready with the service `name`, registers besides it,
/// which the service directory takes only when it is told of them too:
/// every other service of the newer kind its own description tells of, and
/// whichever of all the phone describes `also` takes.
fn besides(phone: &Phone, program: &Program, name: &str, also: impl Fn(&Described) -> bool) -> Vec<String> {
    let own = own_description(phone, program, name);
    let mut out = Vec::new();
    for service in phone.services.iter().filter(|s| s.described.kind == Kind::Aidl) {
        let other = service.described.name();
        if (own == Some(service.file.as_str()) || also(&service.described)) && other != name && !out.contains(&other) {
            out.push(other);
        }
    }
    out
}

/// The programs among `steps`, in order.
pub fn programs(steps: &[Step]) -> Vec<&Started> {
    steps
        .iter()
        .filter_map(|step| match step {
            Step::Start(started) => Some(started.as_ref()),
            Step::Drive(_) | Step::ServeElements => None,
        })
        .collect()
}

/// Qualcomm's two programs of the secure processor, by the names of their
/// files: the one that starts it and loads its apps, and the one that
/// keeps its records for it, which the first waits for.
const PROCESSOR: [&str; 2] = ["spdaemon", "sec_nvm"];

/// What lets a program open the device nodes the secure processor's driver
/// makes while it runs. Android's ueventd gives each to the programs as it
/// makes it; a recovery's knows none of the phone's rules and leaves it
/// root's, and the programs ask for some the moment they have had it made.
const OPENS_ITS_NODES: &str = "DAC_OVERRIDE";

/// The programs of a phone's secure processor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Processor {
    /// The ones that run it, in the order the phone's init starts them.
    pub own: Vec<Started>,
    /// The ones among the steps for the phone's keys that go through it,
    /// which are started again once it is up: what they made out as they
    /// started without it is not to be counted on.
    pub through: Vec<Started>,
}

/// The programs of the phone's secure processor, where it is what checks a
/// screen lock: those that run it, and those of `steps` that reach it.
pub fn processor(phone: &Phone, steps: &[Step]) -> Result<Processor> {
    let mut own = Vec::new();
    for file in PROCESSOR {
        let program = named(phone, file)?.with_context(|| format!("no script of the phone's runs {file}, which its secure processor takes"))?;
        own.push(started(phone, program, Ready::Nothing, Vec::new()));
    }
    let reaches = |name: &str| name.ends_with(&format!("/{STRONGBOX}")) || name.starts_with(&format!("{}@", CREDENTIALS.0));
    let mut through: Vec<Started> =
        programs(steps).into_iter().filter(|s| s.service.ready_hardware_service.as_deref().is_some_and(reaches)).cloned().collect();
    ensure!(!through.is_empty(), "none of the programs for the phone's keys goes through its secure processor");
    for started in own.iter_mut().chain(&mut through) {
        started.service.capabilities.push(OPENS_ITS_NODES.into());
    }
    Ok(Processor { own, through })
}

/// What starting the weaver takes: the driver of the chip its secure
/// element is in, what it reaches the secure element through, and then the
/// weaver itself.
fn weaver(phone: &Phone) -> Result<Vec<Step>> {
    let mut out = Vec::new();
    let program = behind(phone, "the weaver", WEAVER, |file| file.contains("weaver-service"))?;
    let file = file_name(program);
    let (_, through, driver) = WEAVERS.iter().find(|(ending, ..)| file.ends_with(ending)).with_context(|| format!("{} is a weaver of a make the recovery does not know", program.path))?;
    out.extend(driver.map(Step::Drive));
    match through {
        Through::Own(interface) => {
            let own = phone
                .services
                .iter()
                .find(|s| s.described.kind == Kind::Aidl && format!("{}.{}", s.described.package, s.described.interface) == *interface)
                .with_context(|| format!("{} goes through {interface}, which the phone does not describe", program.path))?;
            out.push(Step::Start(Box::new(element(phone, &own.described.name())?)));
        }
        Through::ElementService => {
            ensure!(described(phone, Kind::Aidl, ELEMENT_SERVICE).is_some(), "{} goes through {ELEMENT_SERVICE}, which the phone does not describe", program.path);
            let embedded: Vec<String> = phone
                .services
                .iter()
                .map(|s| &s.described)
                .filter(|d| d.kind == Kind::Aidl && (d.package.as_str(), d.interface.as_str()) == ELEMENT && d.instance.starts_with(EMBEDDED))
                .map(Described::name)
                .collect();
            ensure!(!embedded.is_empty(), "{} goes through a secure element built into the phone, and the phone describes the service of none", program.path);
            for name in embedded {
                let started = element(phone, &name)?;
                if !out.iter().any(|step| matches!(step, Step::Start(s) if s.service.path == started.service.path)) {
                    out.push(Step::Start(Box::new(started)));
                }
            }
            out.push(Step::ServeElements);
        }
    }
    let mut weaver = started(phone, program, Ready::Service(WEAVER.into()), besides(phone, program, WEAVER, |_| false));
    weaver.anew = *through == Through::ElementService;
    out.push(Step::Start(Box::new(weaver)));
    Ok(out)
}

/// The program behind the service of a secure element registered as
/// `name`: it is ready with the secure element's own service, which is
/// `name` itself or the one the program's own description tells of beside
/// it.
fn element(phone: &Phone, name: &str) -> Result<Started> {
    let program = behind(phone, "a secure element's service", name, |file| file.contains("secure_element"))?;
    let told = described(phone, Kind::Aidl, name).expect("the service was found among those described");
    let of_an_element = |d: &Described| (d.package.as_str(), d.interface.as_str()) == ELEMENT;
    let own = match of_an_element(&told.described) {
        true => name.to_string(),
        false => {
            let beside = own_description(phone, program, name).and_then(|file| phone.services.iter().find(|s| s.file == file && s.described.kind == Kind::Aidl && of_an_element(&s.described)));
            beside.with_context(|| format!("{} registers {name}, and its description tells of the service of no secure element beside it", program.path))?.described.name()
        }
    };
    let registers = besides(phone, program, &own, |_| false);
    Ok(started(phone, program, Ready::Service(own), registers))
}

/// The description of the service `name` of `kind`, where the phone
/// describes it.
fn described<'a>(phone: &'a Phone, kind: Kind, name: &str) -> Option<&'a crate::phone::Service> {
    phone.services.iter().find(|s| s.described.kind == kind && s.described.name() == name)
}

/// The name the phone has the default service of `interface` under, and
/// its kind: the newer kind where it has it, else the older at the highest
/// version it describes.
fn offered(phone: &Phone, (package, interface): (&str, &str)) -> Option<(String, Kind)> {
    let of = |kind: Kind| phone.services.iter().map(|s| &s.described).filter(move |d| d.kind == kind && d.package == package && d.interface == interface && d.instance == INSTANCE);
    if let Some(newer) = of(Kind::Aidl).next() {
        return Some((newer.name(), Kind::Aidl));
    }
    let version = |d: &&Described| -> Vec<u32> { d.version.iter().flat_map(|v| v.split('.')).filter_map(|n| n.parse().ok()).collect() };
    of(Kind::Hidl).max_by_key(version).map(|older| (older.name(), Kind::Hidl))
}

/// The name of a program's file.
fn file_name(program: &Program) -> &str {
    program.path.rsplit('/').next().unwrap_or(&program.path)
}

/// The name of a file without what follows its last dot, which a script
/// and a description that belong to one program share.
fn stem(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.rsplit_once('.').map_or(file, |(stem, _)| stem)
}

/// The one program the phone runs whose file is named `file`; none where
/// the phone has none.
fn named<'a>(phone: &'a Phone, file: &str) -> Result<Option<&'a Program>> {
    one(phone, file, phone.programs.iter().filter(|p| file_name(p) == file).collect())
}

/// Whether init starts `program` only when a service its section says it
/// registers is asked for. Nothing can count on such a program for any
/// other service, which would be there only while something else had
/// asked for one of those.
fn on_demand(program: &Program) -> bool {
    program.disabled && !program.interfaces.is_empty()
}

/// The one program the phone runs that serves `name`: one whose script
/// says it registers it; else one whose script is named as the description
/// that tells of the service is; else one whose file `matches`. A program
/// started only on demand is one of the first kind or none.
fn behind<'a>(phone: &'a Phone, what: &str, name: &str, matches: impl Fn(&str) -> bool) -> Result<&'a Program> {
    let saying: Vec<&Program> = phone.programs.iter().filter(|p| p.interfaces.iter().any(|i| i == name)).collect();
    let may: Vec<&Program> = phone.programs.iter().filter(|p| !on_demand(p)).collect();
    let described_with: Vec<&Program> = match phone.services.iter().find(|s| s.described.name() == name) {
        Some(service) => may.iter().copied().filter(|p| !p.script.is_empty() && stem(&p.script) == stem(&service.file)).collect(),
        None => Vec::new(),
    };
    // A program whose script names the instances of the interface it
    // registers is behind those and no other: Samsung's Gatekeeper on the
    // Galaxy S20 FE says it registers `mdfpp`, beside Qualcomm's, which
    // names none and registers `default`.
    let interface = name.rsplit_once('/').map_or(name, |(interface, _)| interface);
    let another_instance = |p: &Program| p.interfaces.iter().any(|i| i != name && i.rsplit_once('/').is_some_and(|(of, _)| of == interface));
    let matching: Vec<&Program> = may.iter().copied().filter(|p| matches(file_name(p)) && !another_instance(p)).collect();
    for candidates in [saying, described_with, matching] {
        if let Some(program) = one(phone, what, candidates)? {
            return Ok(program);
        }
    }
    bail!("no script of the phone's runs {what}, which would register {name}")
}

/// The one of `candidates` the phone's init runs: those it runs for
/// certain before those it may run. More than one is refused, as nothing
/// here tells which the phone means.
fn one<'a>(phone: &Phone, what: &str, candidates: Vec<&'a Program>) -> Result<Option<&'a Program>> {
    for wanted in [Happens::Yes, Happens::Maybe] {
        let running: Vec<&Program> = candidates.iter().copied().filter(|p| phone.runs(p) == wanted).collect();
        match running[..] {
            [] => continue,
            [program] => return Ok(Some(program)),
            _ => bail!("the phone runs more than one program for {what}: {}", running.iter().map(|p| p.path.as_str()).collect::<Vec<_>>().join(", ")),
        }
    }
    Ok(None)
}

/// `program` as it is started: from where its partition is mounted, as the
/// user, in the groups and with the capabilities its script gives it, with
/// the libraries of its partition. It is kept running whatever its script
/// says of starting it once: what a recovery starts it for is the service
/// it registers.
fn started(phone: &Phone, program: &Program, ready: Ready, registers: Vec<String>) -> Started {
    let (ready_property, ready_service, ready_hardware_service) = match ready {
        Ready::Nothing => (None, None, None),
        Ready::Property(name) => (Some(name.to_string()), None, None),
        Ready::Service(name) => (None, Some(name), None),
        Ready::HardwareService(name) => (None, None, Some(name)),
    };
    let service = Service {
        path: phone.started_from(&program.path),
        args: program.args.clone(),
        libraries: libraries_of(&program.path, phone.bundle.as_deref()),
        oneshot: false,
        ready_property,
        ready_service,
        registers,
        ready_hardware_service,
        when: None,
        user: program.user.clone(),
        groups: program.groups.clone(),
        capabilities: program.capabilities.clone().unwrap_or_default(),
    };
    Started { service, sockets: program.sockets.clone(), environment: program.environment.clone(), anew: false }
}
