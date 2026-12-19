//! Backing up and restoring over the phone scripts/loop-phone.sh makes of
//! files: its partitions are loop devices, which a backup and a restore go
//! through as they do through a phone's.

use super::*;

/// That phone. Nothing else passes for it: each partition has to be a loop
/// device, and the script has to say it is there.
struct LoopPhone;

/// What of it a backup of its data partition whole takes, with EFS.
const LOOP_WHOLE: [&str; 8] = ["boot", "dtbo", "vbmeta", "super", "prism", "userdata", "metadata", "recovery"];
const LOOP_KEYS: [&str; 3] = ["keydata", "keyrefuge", "keystore"];
const LOOP_EFS: [&str; 2] = ["efs", "sec_efs"];

/// Numbers that look drawn at random, the same for the same seed.
struct Drawn(u64);

impl Read for Drawn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        for eight in buf.chunks_mut(8) {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            eight.copy_from_slice(&self.0.to_le_bytes()[..eight.len()]);
        }
        Ok(buf.len())
    }
}

impl LoopPhone {
    fn open() -> LoopPhone {
        assert!(std::env::var_os("SKYWARD_LOOP_PHONE").is_some(), "scripts/loop-phone.sh runs this, on the phone it makes");
        for entry in fs::read_dir(BY_NAME).unwrap() {
            let device = fs::canonicalize(entry.unwrap().path()).unwrap();
            assert!(device.starts_with("/dev") && device.file_name().unwrap().to_str().unwrap().starts_with("loop"), "{}", device.display());
        }
        let phone = LoopPhone;
        for (n, name) in LOOP_WHOLE.iter().chain(&LOOP_KEYS).chain(&LOOP_EFS).filter(|n| **n != "metadata").enumerate() {
            phone.hold(name, n as u64 + 1);
        }
        phone
    }

    /// Have the partition `name` hold other bytes for each `seed`: the
    /// data partition, as a phone's, mostly nothing, with what it holds
    /// here and there, in a chunk of its own or in part of one, and at
    /// its very end.
    fn hold(&self, name: &str, seed: u64) {
        let device = partition(name);
        let size = skyward_block::size_bytes(&device).unwrap();
        let out = OpenOptions::new().write(true).open(&device).unwrap();
        let mut drawn = Drawn(0x9e37_79b9_7f4a_7c15 ^ (seed << 32) ^ name.len() as u64);
        let mut buf = vec![0u8; CHUNK];
        let mut at = 0u64;
        while at < size {
            let n = (size - at).min(CHUNK as u64) as usize;
            buf[..n].fill(0);
            let last = at + n as u64 == size;
            match (name, (at / CHUNK as u64 + seed) % 7) {
                ("userdata", 1..=4) if !last => {}
                ("userdata", 5) if !last => drawn.read_exact(&mut buf[4096..CHUNK / 2]).unwrap(),
                _ => drawn.read_exact(&mut buf[..n]).unwrap(),
            }
            out.write_all_at(&buf[..n], at).unwrap();
            at += n as u64;
        }
        out.sync_all().unwrap();
    }

    fn sum(&self, name: &str) -> String {
        let device = partition(name);
        let open = File::open(&device).unwrap();
        forget(&open).unwrap();
        store::digest(open, skyward_block::size_bytes(&device).unwrap(), &mut |_| {}).unwrap()
    }

    fn sums(&self) -> Vec<(String, String)> {
        LOOP_WHOLE.iter().chain(&LOOP_KEYS).chain(&LOOP_EFS).map(|n| (n.to_string(), self.sum(n))).collect()
    }

    /// Everything on it but its keys and its identity changes, as it
    /// does in use, over an update and a factory reset.
    fn changes(&self) {
        mount::umount(Path::new("/metadata")).unwrap();
        for name in LOOP_WHOLE {
            self.hold(name, 40);
        }
    }

    fn is(&self) -> Phone {
        Phone { serial: Some("R58LOOP0001".into()), bootloader: Some("G780GXXSHEYJ1".into()) }
    }

    fn backup(&self, stamp: &str) -> BackupTask {
        let named = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        BackupTask {
            parts: [false, false, true, false, true],
            into: "/backups".into(),
            stamp: stamp.into(),
            name: Some("before the update".into()),
            note: None,
            ownership: Ownership::Kept,
            compress: false,
            verify: true,
            remount: None,
            made: 1_766_000_000,
            device: "r8q".into(),
            system: Some("G780GXXSHEYJ1".into()),
            android: Some("17".into()),
            efs: named(&LOOP_EFS),
            efs_restore: true,
            efs_kept: named(&["keystore", "not on this phone"]),
            skipped: Vec::new(),
            system_images: named(&["prism"]),
            data_whole: true,
            data_whole_keys: named(&LOOP_KEYS),
            phone: self.is(),
        }
    }

    fn restore(&self, stamp: &str) -> RestoreTask {
        RestoreTask {
            folder: Path::new("/backups").join(stamp),
            parts: [true, true, true, false, false],
            device: "r8q".into(),
            android: Some("17".into()),
            skipped: Vec::new(),
            system_images: vec!["prism".into()],
            data_whole: true,
            efs: LOOP_EFS.map(String::from).to_vec(),
            efs_restore: true,
            phone: self.is(),
            detach: Box::new(|| Ok(())),
        }
    }

    /// What the mark of a restore cut off says, as the recovery reads it
    /// at its next start.
    fn cut_off(&self) -> Option<String> {
        unfinished::found(Path::new(skyward_install::CACHE_POINT), unfinished::RESTORE_MARK)
    }
}

fn unheard(_: Event) {}

static GO_ON: AtomicBool = AtomicBool::new(false);

/// The partitions of `sums` that a restore puts back are as they were,
/// and the recovery that restored them is not.
fn back_as_it_was(phone: &LoopPhone, sums: &[(String, String)]) {
    for (name, was) in sums {
        match name.as_str() {
            "recovery" => assert_ne!(&phone.sum(name), was, "the recovery restoring stays"),
            _ => assert_eq!(&phone.sum(name), was, "{name}"),
        }
    }
}

#[test]
#[ignore = "runs on the phone scripts/loop-phone.sh makes of files"]
fn on_loop_devices_a_phone_backed_up_whole_comes_back_bit_for_bit() {
    let phone = LoopPhone::open();
    let metadata = Path::new("/metadata");
    let key = fs::read(metadata.join("vold/metadata_encryption/key/encrypted_key")).unwrap();
    let before = phone.sums();
    let (folder, unread) = backup(phone.backup("whole"), &unheard, &GO_ON).unwrap();
    assert_eq!((folder.as_path(), unread.len()), (Path::new("/backups/whole"), 0));
    assert_eq!(phone.sums(), before, "backing it up changes nothing on it");
    assert!(mount::is_mount_point(metadata).unwrap(), "/metadata is mounted again");
    assert!(mount::visible(metadata).unwrap().is_some());
    let manifest = Manifest::read(&folder).unwrap();
    assert_eq!(manifest.format, skyward_backup::FORMAT_WITH_WHOLE_DATA);
    let names: Vec<&str> = manifest.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(names, ["boot", "dtbo", "vbmeta", "recovery", "super", "prism", "userdata", "metadata", "efs", "sec_efs", "keystore"]);
    let data = &manifest.items[6].stored;
    assert!(data.compressed && data.stored * 2 < data.size, "what the data partition does not hold takes next to nothing: {} of {}", data.stored, data.size);

    phone.changes();
    assert!(phone.sums().iter().zip(&before).all(|(now, was)| (now.1 != was.1) == LOOP_WHOLE.contains(&was.0.as_str())));
    let phases = std::cell::RefCell::new(Vec::new());
    let tell = |event: Event| {
        if let Event::At { item, checking, .. } = event
            && phases.borrow().last() != Some(&(item, checking))
        {
            if !checking {
                assert!(phone.cut_off().is_some(), "marked before anything is written");
            }
            phases.borrow_mut().push((item, checking));
        }
    };
    let gone = restore(phone.restore("whole"), &tell, &GO_ON).unwrap();
    assert!(gone.unmade.is_empty() && gone.identity_kept.is_none());
    back_as_it_was(&phone, &before);
    assert_eq!(phone.cut_off(), None, "and the mark is gone");
    let phases = phases.into_inner();
    let all: Vec<(usize, bool)> = (0..7).map(|k| (k, true)).chain((0..7).map(|k| (k, false))).collect();
    assert_eq!(phases, all, "every part is checked before any is written");
    mount::mount_ro(&partition("metadata"), metadata).unwrap();
    assert_eq!(fs::read(metadata.join("vold/metadata_encryption/key/encrypted_key")).unwrap(), key, "with the key its data opens with");
}

#[test]
#[ignore = "runs on the phone scripts/loop-phone.sh makes of files"]
fn on_loop_devices_what_a_data_partition_does_not_hold_is_given_back_to_the_storage() {
    let phone = LoopPhone::open();
    let device = partition("userdata");
    let held = fs::read(&device).unwrap();
    let mut nothing: Vec<Range<u64>> = Vec::new();
    for (k, chunk) in held.chunks(CHUNK).enumerate().filter(|(_, chunk)| empty(chunk)) {
        let here = (k * CHUNK) as u64..(k * CHUNK + chunk.len()) as u64;
        match nothing.last_mut().filter(|last| last.end == here.start) {
            Some(last) => last.end = here.end,
            None => nothing.push(here),
        }
    }
    assert!(nothing.len() > 5, "{nothing:?}");
    phone.hold("userdata", 40);
    let out = OpenOptions::new().write(true).open(&device).unwrap();
    let size = held.len() as u64;
    let emptied = copy_thin(&mut held.as_slice(), &out, size, &mut Telling::new(&unheard, 0, size, false)).unwrap();
    assert_eq!(emptied, nothing);
    out.sync_all().unwrap();
    forget(&out).unwrap();
    assert!(fs::read(&device).unwrap() == held, "and reads as it was");
}

#[test]
#[ignore = "runs on the phone scripts/loop-phone.sh makes of files"]
fn on_loop_devices_a_restore_cut_off_is_run_again_to_its_end() {
    let phone = LoopPhone::open();
    let before = phone.sums();
    backup(phone.backup("cut"), &unheard, &GO_ON).unwrap();
    phone.changes();
    for (cut_in, past) in [("super.img.lz4.000", false), ("userdata.img.lz4.000", true)] {
        let file = Path::new("/backups/cut").join(cut_in);
        let (whole, aside) = (fs::metadata(&file).unwrap().len(), file.with_extension("aside"));
        // The backup is taken away as the part begins to be written, as
        // a drive pulled out is.
        let part = if past { "userdata" } else { "super" };
        let names = std::cell::RefCell::new(Vec::new());
        let tell = |event: Event| match event {
            Event::Plan(plan) => *names.borrow_mut() = plan.into_iter().map(|(name, _)| name).collect(),
            Event::At { item, done: 0, checking: false, .. } if names.borrow()[item] == part => {
                fs::copy(&file, &aside).unwrap();
                File::options().write(true).open(&file).unwrap().set_len(whole / 2).unwrap();
            }
            _ => {}
        };
        let cut = restore(phone.restore("cut"), &tell, &GO_ON);
        assert!(cut.is_err(), "cut off in {part}");
        assert_ne!(phone.sum(part), before.iter().find(|(n, _)| n == part).unwrap().1);
        let mark = phone.cut_off().expect("the recovery finds the mark at its next start");
        assert!(mark.starts_with("what=restore\n") && mark.contains("past=system") == past, "{mark}");
        fs::rename(&aside, &file).unwrap();
    }
    restore(phone.restore("cut"), &unheard, &GO_ON).unwrap();
    back_as_it_was(&phone, &before);
    assert_eq!(phone.cut_off(), None);
    mount::mount_ro(&partition("metadata"), Path::new("/metadata")).unwrap();
}

#[test]
#[ignore = "runs on the phone scripts/loop-phone.sh makes of files"]
fn on_loop_devices_a_backup_that_would_not_open_or_is_damaged_writes_nothing() {
    let phone = LoopPhone::open();
    backup(phone.backup("bound"), &unheard, &GO_ON).unwrap();
    phone.changes();
    let now = phone.sums();
    let refused = |task: RestoreTask| restore(task, &unheard, &GO_ON).unwrap_err();
    let mut other = phone.restore("bound");
    other.phone.serial = Some("R58LOOP0002".into());
    let why = refused(other);
    assert!(matches!(why.downcast_ref(), Some(Refusal::OtherPhone(of)) if of == "r8q R58LOOP0001"), "{why:#}");
    assert!(!format!("{why:#}").contains("R58LOOP0001"), "the log does not tell the serial number: {why:#}");
    let mut flashed = phone.restore("bound");
    flashed.phone.bootloader = Some("G780GXXSIEZA1".into());
    assert!(matches!(refused(flashed).downcast_ref(), Some(Refusal::Changed(what)) if what.contains("bootloader")));
    for alone in [[false, false, true, false, false], [true, false, true, false, false], [false, true, true, false, false]] {
        let mut task = phone.restore("bound");
        task.parts = alone;
        assert!(format!("{:#}", refused(task)).contains("goes back whole only with"), "{alone:?}");
    }
    // One bit of one of its last files.
    let file = Path::new("/backups/bound/metadata.img.lz4.000");
    let held = fs::read(file).unwrap();
    let mut damaged = held.clone();
    let middle = damaged.len() / 2;
    damaged[middle] ^= 1;
    fs::write(file, &damaged).unwrap();
    let why = refused(phone.restore("bound"));
    assert!(format!("{why:#}").contains("check metadata"), "{why:#}");
    fs::write(file, &held).unwrap();
    assert_eq!((phone.sums(), phone.cut_off()), (now.clone(), None), "nothing was written");
    // A key partition that changed keeps its data from opening.
    let keys = fs::read(partition("keyrefuge")).unwrap();
    phone.hold("keyrefuge", 41);
    assert!(matches!(refused(phone.restore("bound")).downcast_ref(), Some(Refusal::Changed(what)) if what == "keyrefuge"));
    fs::OpenOptions::new().write(true).open(partition("keyrefuge")).unwrap().write_all(&keys).unwrap();
    assert_eq!((phone.sums(), phone.cut_off()), (now, None), "and nothing was written then either");
    restore(phone.restore("bound"), &unheard, &GO_ON).unwrap();
    mount::mount_ro(&partition("metadata"), Path::new("/metadata")).unwrap();
}

/// The partitions of the phone's identity held as a phone's are, against
/// Skyward's writes and the kernel's, until this is let go.
struct HeldBack;

const HELD: [&str; 3] = ["efs", "sec_efs", "keystore"];

impl HeldBack {
    fn hold() -> HeldBack {
        use skyward_block::guard;
        let names = HELD.map(String::from);
        guard::put(guard::Guard::new(Path::new(BY_NAME), &names));
        assert_eq!(guard::mark(&guard::current()), [""; 0]);
        HeldBack
    }

    /// All are still held, each by both.
    fn holds(&self) {
        for name in HELD {
            let device = partition(name);
            assert!(skyward_block::read_only(&device).unwrap() && skyward_block::guard::check(&device).is_err(), "{name}");
            let written = OpenOptions::new().write(true).open(&device).and_then(|mut f| f.write_all(&[0; 4096]).and_then(|()| f.sync_all()));
            assert!(written.is_err(), "{name} takes a write from anything else");
        }
    }
}

impl Drop for HeldBack {
    fn drop(&mut self) {
        skyward_block::guard::put(skyward_block::guard::Guard::default());
        for name in HELD {
            skyward_block::set_read_only(partition(name), false).unwrap();
        }
    }
}

#[test]
#[ignore = "runs on the phone scripts/loop-phone.sh makes of files"]
fn on_loop_devices_the_phones_identity_goes_back_whole_onto_its_phone_alone_or_not_at_all() {
    let phone = LoopPhone::open();
    let only = [false, false, false, false, true];
    let before = phone.sums();
    let task = BackupTask { parts: only, ..phone.backup("identity") };
    let (folder, _) = backup(task, &unheard, &GO_ON).unwrap();
    let manifest = Manifest::read(&folder).unwrap();
    assert_eq!(manifest.format, FORMAT, "a recovery before this reads it, and refuses what it holds");
    assert_eq!(manifest.phone.as_ref().map(|p| p.serial.as_str()), Some("R58LOOP0001"));
    assert_eq!(manifest.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["efs", "sec_efs", "keystore"]);

    // The phone as it lost its network, its boot partition another since.
    for name in ["efs", "sec_efs", "keystore", "boot"] {
        phone.hold(name, 60);
    }
    let lost = phone.sums();
    let held = HeldBack::hold();
    held.holds();
    let asks = || RestoreTask { parts: only, ..phone.restore("identity") };
    let refused = |t: RestoreTask| restore(t, &unheard, &GO_ON).unwrap_err();

    let mut other = asks();
    other.phone.serial = Some("R58LOOP0002".into());
    assert!(matches!(refused(other).downcast_ref(), Some(Refusal::OtherPhone(of)) if of == "r8q R58LOOP0001"));
    let mut nameless = asks();
    nameless.phone.serial = None;
    assert!(format!("{:#}", refused(nameless)).contains("serial number"));
    let plain = RestoreTask { efs_restore: false, ..asks() };
    assert!(matches!(refused(plain).downcast_ref(), Some(Refusal::Held(name)) if name == "efs"), "a phone that does not ask for it");
    let more = RestoreTask { efs: ["efs", "sec_efs", "keydata"].map(String::from).to_vec(), ..asks() };
    assert!(format!("{:#}", refused(more)).contains("whole or not at all"));
    let unsaid = Manifest { phone: None, ..manifest.clone() };
    let why = restore_from(asks(), &folder, &unsaid, &unheard, &GO_ON).unwrap_err();
    assert!(format!("{why:#}").contains("does not say which phone"), "{why:#}");
    // A backup that calls another partition the phone's identity.
    let mut made_up = manifest.clone();
    made_up.items[2].name = "boot".into();
    let nothing = [made_up.items[2].clone()].to_vec();
    let why = restore_from(asks(), &folder, &Manifest { items: nothing, ..made_up }, &unheard, &GO_ON).unwrap_err();
    assert!(format!("{why:#}").contains("nothing chosen"), "{why:#}");
    assert_eq!((phone.sums(), phone.cut_off()), (lost.clone(), None), "nothing was written");
    assert!(!Path::new("/cache/efs").exists());

    // The storage fails in the middle of the second.
    *identity::tests::FAILS.lock().unwrap() = Some(partition("sec_efs"));
    let why = refused(asks());
    assert!(why.is::<identity::PutBack>(), "{why:#}");
    assert_eq!((phone.sums(), phone.cut_off()), (lost.clone(), None), "both hold what they did, and no restore is left to finish");
    held.holds();

    let restored = restore(asks(), &|event| {
        if let Event::At { checking: false, .. } = event {
            assert!(phone.cut_off().is_some_and(|mark| mark.contains("past=system")), "no system installed makes these whole");
        }
    }, &GO_ON).unwrap();
    assert_eq!(restored.identity_kept.as_deref(), Some(Path::new("/cache/efs/efs-2.tar")), "beside the one of the time before");
    held.holds();
    let sum = |sums: &[(String, String)], name: &str| sums.iter().find(|(n, _)| n == name).unwrap().1.clone();
    let now = phone.sums();
    for (name, is) in &now {
        let from = if LOOP_EFS.contains(&name.as_str()) { &before } else { &lost };
        assert_eq!(*is, sum(from, name), "{name}");
    }
    assert_eq!(phone.cut_off(), None);

    let again = restore(asks(), &unheard, &GO_ON).unwrap();
    assert!(again.identity_kept.is_none(), "what is there already is neither kept nor written");
    assert!(!Path::new("/cache/efs/efs-3.tar").exists());

    // What they held before the restore goes back from the file kept, as it
    // does where a computer serves it.
    let kept = Packed::read(File::open("/cache/efs/efs-2.tar").unwrap()).unwrap();
    let manifest = kept.manifest().clone();
    restore_from(asks(), &kept, &manifest, &unheard, &GO_ON).unwrap();
    assert_eq!(phone.sums(), lost);
    // The first is never let go, nor are the last ones.
    for n in 0..3 {
        restore(asks(), &unheard, &GO_ON).unwrap();
        let back = Packed::read(File::open("/cache/efs/efs-1.tar").unwrap()).unwrap();
        let manifest = back.manifest().clone();
        restore_from(asks(), &back, &manifest, &unheard, &GO_ON).unwrap();
        assert_eq!(phone.sums(), lost, "{n}");
    }
    let mut names: Vec<String> = fs::read_dir("/cache/efs").unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["efs-1.tar", "efs-7.tar", "efs-8.tar", "efs-9.tar"]);

    // With the rest of a backup, it goes first: where it does not, nothing
    // else is begun.
    drop(held);
    let before = phone.sums();
    let all = [true, true, true, false, true];
    backup(phone.backup("whole again"), &unheard, &GO_ON).unwrap();
    phone.changes();
    LOOP_EFS.iter().for_each(|name| phone.hold(name, 61));
    let changed = phone.sums();
    let held = HeldBack::hold();
    *identity::tests::FAILS.lock().unwrap() = Some(partition("efs"));
    let why = refused(RestoreTask { parts: all, ..phone.restore("whole again") });
    assert!(why.is::<identity::PutBack>(), "{why:#}");
    assert_eq!((phone.sums(), phone.cut_off()), (changed.clone(), None));
    // The mark of a restore cut off before outlives one that came to nothing.
    unfinished::put_back(Path::new("/cache"), unfinished::RESTORE_MARK, "what=restore\npast=system\n").unwrap();
    *identity::tests::FAILS.lock().unwrap() = Some(partition("efs"));
    assert!(refused(RestoreTask { parts: all, ..phone.restore("whole again") }).is::<identity::PutBack>());
    assert_eq!((phone.sums(), phone.cut_off().as_deref()), (changed, Some("what=restore\npast=system\n")));
    restore(RestoreTask { parts: all, ..phone.restore("whole again") }, &unheard, &GO_ON).unwrap();
    back_as_it_was(&phone, &before);
    held.holds();
    assert_eq!(phone.cut_off(), None);
    mount::mount_ro(&partition("metadata"), Path::new("/metadata")).unwrap();
}

/// The computer scripts/loop-phone.sh runs adb on: what it is to run is
/// left in its folder, and what came of it found there.
struct Adb {
    at: PathBuf,
    run: Cell<usize>,
}

impl Adb {
    /// Have it run adb with `args`, going on meanwhile.
    fn runs(&self, args: &[&str]) -> usize {
        let n = self.run.replace(self.run.get() + 1);
        fs::write(self.at.join(format!("{n}.new")), args.join("\n") + "\n").unwrap();
        fs::rename(self.at.join(format!("{n}.new")), self.at.join(format!("{n}.run"))).unwrap();
        n
    }

    /// What the `n`th run ended with and said, once it has ended.
    fn ended(&self, n: usize) -> (i32, String) {
        let ended = self.at.join(format!("{n}.ended"));
        let until = Instant::now() + Duration::from_secs(60);
        while !ended.exists() {
            if Instant::now() >= until {
                let asked = fs::read_to_string(self.at.join(format!("{n}.running"))).unwrap_or_default();
                let said = fs::read_to_string(self.at.join(format!("{n}.said"))).unwrap_or_default();
                eprintln!("adb {} goes on: {said}", asked.replace('\n', " "));
                // The work waits for the computer, and would hold the test.
                std::process::exit(1);
            }
            thread::sleep(Duration::from_millis(20));
        }
        (fs::read_to_string(&ended).unwrap().trim().parse().unwrap(), fs::read_to_string(self.at.join(format!("{n}.said"))).unwrap())
    }
}

/// What `event` tells, in a few words.
fn told(event: &Event) -> String {
    match event {
        Event::Listening { address, file } => format!("listening at {address:?} for {file:?}"),
        Event::Pair { fingerprint, .. } => format!("a computer asks with {fingerprint}"),
        Event::AtWork => "the computer is at work".into(),
        Event::Away => "the computer went away".into(),
        Event::Found(m) => format!("found {} parts", m.items.len()),
        Event::Plan(plan) => format!("plan of {}", plan.len()),
        Event::At { item, done, of, checking } => format!("{item} {done}/{of} {checking}"),
        Event::Ended(_) => "ended".into(),
    }
}

/// Have `worker` work to its end, `heard` hearing each event before it.
fn to_the_end(worker: &Worker, mut heard: impl FnMut(&Event)) -> End {
    let started = Instant::now();
    let until = started + Duration::from_secs(300);
    loop {
        for event in worker.events() {
            if !matches!(event, Event::At { .. }) {
                eprintln!("{:.1} s: {}", started.elapsed().as_secs_f64(), told(&event));
            }
            match event {
                Event::Ended(end) => return end,
                event => heard(&event),
            }
        }
        if Instant::now() >= until {
            eprintln!("the work goes on");
            std::process::exit(1);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "runs on the phone scripts/loop-phone.sh makes of files"]
fn on_loop_devices_a_computer_takes_a_backup_with_adb_and_gives_it_back() {
    let Some(at) = std::env::var_os("SKYWARD_LOOP_COMPUTER") else {
        return eprintln!("no computer: SKYWARD_LOOP_ADB names none");
    };
    let (phone, adb) = (LoopPhone::open(), Adb { at: at.into(), run: Cell::new(0) });
    let before = phone.sums();
    const AT: &str = "127.0.0.1:5599";
    let address = Reach::Wlan(AT.parse().unwrap());
    let file = "2026-12-18_01-00-00.tar";

    // Nothing goes into a folder on the phone.
    let task = BackupTask { into: "/nowhere".into(), ..phone.backup("2026-12-18_01-00-00") };
    let worker = Worker::to_computer(task, address).unwrap();
    let (mut pulls, mut asked) = (None, 0);
    let end = to_the_end(&worker, |event| match event {
        Event::Listening { address, file: Some(path) } => {
            assert_eq!((address.as_deref(), path.as_str()), (Some(AT), &*format!("skyward/{file}")));
            let (rc, said) = adb.ended(adb.runs(&["connect", AT]));
            assert_eq!(rc, 0, "{said}");
            pulls = Some(adb.runs(&["-s", AT, "wait-for-recovery", "pull", path]));
        }
        Event::Pair { .. } => {
            asked += 1;
            worker.pair(true);
        }
        _ => {}
    });
    let (rc, said) = adb.ended(pulls.unwrap());
    eprintln!("adb pull: {}", said.trim());
    match end {
        End::Saved { folder, unread } => assert_eq!((folder, unread.len()), (PathBuf::from(format!("skyward/{file}")), 0)),
        End::Failed(why) => panic!("{why}"),
        _ => panic!("not saved"),
    }
    assert_eq!((rc, asked), (0, 1), "{said}");
    assert!(!Path::new("/nowhere").exists());
    assert_eq!(phone.sums(), before, "backing it up changes nothing on it");
    assert!(mount::is_mount_point(Path::new("/metadata")).unwrap(), "/metadata is mounted again");
    drop(worker);

    phone.changes();
    // The computer goes away as the data partition is being written, and
    // comes back with the same file.
    let worker = Worker::from_computer(phone.restore("not looked at"), address).unwrap();
    let serves = || {
        let (rc, said) = adb.ended(adb.runs(&["connect", AT]));
        assert_eq!(rc, 0, "{said}");
        adb.runs(&["-s", AT, "wait-for-recovery", "sideload", file])
    };
    let (mut served, mut cut, mut away, mut names) = (None, false, 0, Vec::new());
    let end = to_the_end(&worker, |event| match event {
        Event::Listening { file: None, .. } => served = Some(serves()),
        Event::Pair { .. } => panic!("the computer was let in before"),
        Event::Found(manifest) => {
            assert_eq!(manifest.name.as_deref(), Some("before the update"));
            assert_eq!(manifest.items.len(), 11);
            worker.choose([true, true, true, false, false]);
        }
        Event::Plan(plan) => names = plan.iter().map(|(name, _)| name.clone()).collect(),
        Event::At { item, checking: false, .. } if names[*item] == "userdata" && !cut => {
            cut = true;
            worker.stop();
            adb.ended(adb.runs(&["kill-server"]));
        }
        Event::Away => {
            away += 1;
            served = Some(serves());
        }
        _ => {}
    });
    match end {
        End::Restored(restored) => assert!(restored.unmade.is_empty()),
        End::Failed(why) => panic!("{why}"),
        _ => panic!("not restored, though it was being written"),
    }
    let (rc, said) = adb.ended(served.unwrap());
    eprintln!("adb sideload: {}", said.split(['\r', '\n']).map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default());
    assert_eq!((rc, away), (0, 1), "{said}");
    back_as_it_was(&phone, &before);
    assert_eq!(phone.cut_off(), None);
    mount::mount_ro(&partition("metadata"), Path::new("/metadata")).unwrap();
}
