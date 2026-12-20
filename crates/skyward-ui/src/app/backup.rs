//! The backup and restore pages, and the page that follows either at work.

use super::*;

/// What a backup can take, in the order the backup page lists it.
pub const BACKUP_PARTS: [Text; 5] = [
    texts::backup::part::BOOT,
    texts::backup::part::SYSTEM,
    texts::backup::part::DATA,
    texts::backup::part::MEDIA,
    texts::backup::part::MODEM,
];

/// Where the data partition's files and the users' own in internal storage
/// are among [`BACKUP_PARTS`]: both are read and written only with every
/// user's files open.
pub const DATA_PART: usize = 2;
pub const MEDIA_PART: usize = 3;
/// Where the modem's and the phone's identity's partitions are among
/// [`BACKUP_PARTS`].
pub const MODEM_PART: usize = 4;

/// A backup found in a place's Skyward/backups folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupEntry {
    pub place: Place,
    /// Its folder's name: when it was begun.
    pub name: String,
    /// What it holds, as its manifest records it, or why that cannot be
    /// read: a backup that did not finish has none.
    pub held: Result<Held, String>,
}

/// What a backup holds, and where it was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    /// When it was made, in Unix seconds.
    pub made: i64,
    /// What its user calls it, and what its user noted of it.
    pub name: Option<String>,
    pub note: Option<String>,
    /// The bytes its files take.
    pub size: u64,
    /// Which of [`BACKUP_PARTS`] it holds.
    pub parts: [bool; 5],
    /// The phone it was made on, by its codename, the system it ran, as
    /// its version reads, and the slot it was made from.
    pub device: String,
    pub system: Option<String>,
    pub slot: Option<Slot>,
    /// What of the phone's files did not read as it was made, and so is
    /// not in it.
    pub left_out: Vec<LeftOut>,
}

/// The texts a backup's user gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupField {
    Name,
    Note,
}

/// A backup's name and note as they are typed on their page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Naming {
    /// The backup found that they are typed for, by its place and its
    /// folder's name; none for the backup about to be made.
    pub of: Option<(Place, String)>,
    pub name: Line,
    pub note: Line,
    /// What the keyboard types into.
    pub field: BackupField,
}

/// A backup's name or note as it is kept: what was typed, on one line with
/// its words a space apart and none around it; none if that leaves nothing.
pub fn label(typed: &str) -> Option<String> {
    let kept = typed.split_whitespace().collect::<Vec<_>>().join(" ");
    (!kept.is_empty()).then_some(kept)
}

/// Something of the phone's files that did not read as a backup was made,
/// and so is not in it: where it is on the phone, and why it did not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOut {
    pub path: String,
    pub why: LeftOutWhy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeftOutWhy {
    /// The key it is encrypted with is not in the kernel: the system
    /// encrypts it anew each time it starts.
    NoKey,
    /// It changed while the backup was made.
    Changed,
    /// The system could not read it: what it said.
    Failed(String),
}

/// The reasons files are left out of a backup, in the order the pages
/// tell of them.
pub const LEFT_OUT_KINDS: usize = 3;

impl LeftOutWhy {
    /// Its place among the reasons, in the order the pages tell of them.
    pub fn kind(&self) -> usize {
        match self {
            LeftOutWhy::NoKey => 0,
            LeftOutWhy::Changed => 1,
            LeftOutWhy::Failed(_) => 2,
        }
    }
}

/// Backing up or restoring, as its page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupJob {
    /// Restoring a backup, rather than making one.
    pub restore: bool,
    /// Where the backup goes, or comes from.
    pub place: Place,
    /// Each part is read back to check it: all once they are written, for a
    /// backup; all before any is written, for a restore.
    pub checks: bool,
    /// The parts it goes through, by name with their bytes; none while it
    /// still measures them.
    pub plan: Vec<(String, u64)>,
    pub at: Option<BackupAt>,
    pub outcome: Option<BackupEnd>,
    /// Stopping was asked for and is under way.
    pub stopping: bool,
    /// The computer the backup goes to, or comes from, instead of `place`.
    pub computer: Option<Computer>,
}

/// What a computer that takes a backup or serves one is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComputerOn {
    Cable,
    Wlan,
}

/// A computer that takes a backup or serves one, as the page shows it while
/// it waits for the computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Computer {
    pub line: ComputerOn,
    /// Where the phone listens on the WLAN, once it does, or nothing to say
    /// once it waits on the cable; and the file the computer takes, as `adb
    /// pull` names it; none where it serves one.
    pub listening: Option<String>,
    pub file: Option<String>,
    /// The computer takes the backup, or serves it: none is waited for.
    pub at_work: bool,
    /// It went away while it served the backup, and is waited for again.
    pub away: bool,
    /// A computer asking to be let in, by what tells its key apart and who
    /// made it, for the screen to answer.
    pub pairing: Option<(String, String)>,
}

/// The part under way, by its place in the plan, and how far it has come:
/// bytes done of how many in this pass over it, and whether this is the
/// pass that checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupAt {
    pub item: usize,
    pub done: u64,
    pub of: u64,
    pub checking: bool,
}

/// How backing up or restoring ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupEnd {
    /// A backup made, in the folder of this name, without what of the
    /// phone's files did not read.
    Saved { name: String, left_out: Vec<LeftOut> },
    /// A backup restored, but for what it held in the folders of users gone
    /// since, which only the system makes: where those were; and where what
    /// the modem's partitions held before is kept, where they were written.
    Restored { unmade: Vec<String>, modem_kept: Option<String> },
    /// The modem's partitions did not take the backup, as the system says
    /// it, and hold what they did before: nothing on the phone changed.
    PutBack(String),
    /// Stopped as asked: a backup stopped leaves nothing of itself, and a
    /// restore stops only while nothing is written.
    Stopped,
    Refused(BackupRefusal),
    /// What went wrong, as the system says it.
    Failed(String),
}

/// Why backing up or restoring did not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupRefusal {
    /// Too little room where the backup goes: the bytes it takes, and the
    /// bytes free.
    Room { needed: u64, free: u64 },
    /// An update is in flight, and the slot's partitions in super are its
    /// to change.
    Update(SnapshotState),
    /// The backup was made on another phone, by its codename.
    OtherPhone(String),
    /// This partition is not the size it was backed up at, as after an
    /// update.
    Resized(String),
    /// This partition is one the recovery holds and never writes, as the
    /// baseband's settings with the phone's identity.
    Held(String),
    /// The data partition was backed up on a newer Android than the phone
    /// runs, which does not read its files: the release the backup was
    /// made on, and the phone's.
    OlderAndroid { was: String, now: String },
    /// The battery is too low to write the phone's partitions on: its
    /// level, and whether it charges.
    LowCharge { level: u8, charging: bool },
    /// The data partition was backed up whole on this phone as it then
    /// was, and this, which its key needs as it was, has changed since.
    Changed(String),
}

/// The parts chosen once `k` of them has been switched on or off, on a
/// phone that backs its data partition up whole (`data_whole`): the data
/// partition goes with the boot and system partitions, one switched on
/// with them and one of them switched off without it; `held`, the parts
/// there are to choose from.
pub fn chosen_with(mut parts: [bool; 5], k: usize, data_whole: bool, held: [bool; 5]) -> [bool; 5] {
    parts[k] = !parts[k];
    if data_whole {
        let with = [0, 1].into_iter().filter(|&p| held[p]);
        match (k, parts[k]) {
            (DATA_PART, true) => with.for_each(|p| parts[p] = true),
            (0 | 1, false) => parts[DATA_PART] = false,
            _ => {}
        }
        parts[MEDIA_PART] = false;
    }
    parts
}

impl App {
    /// What was found in the places looked in for backups: the newest
    /// first, by when each was made, and those that cannot be read after
    /// them, by their folder's name, which is when each was begun.
    pub fn set_backups(&mut self, mut backups: Vec<BackupEntry>) {
        let key = |e: &BackupEntry| (e.held.is_ok(), e.held.as_ref().map_or(0, |h| h.made), e.name.clone());
        backups.sort_by_key(|e| std::cmp::Reverse(key(e)));
        self.state.backups = backups;
        self.refresh();
    }

    /// Look for backups in the places that can be read now.
    pub(super) fn find_backups(&self) -> Effect {
        let open = |place| self.state.place_open(place);
        Effect::FindBackups { storage: open(Place::Storage), usb: open(Place::UsbDrive), card: open(Place::Card) }
    }

    /// Backing up, or restoring, has begun: its page shows how far it comes.
    /// `checks` when each part is read back to check it.
    pub fn backup_started(&mut self, restore: bool, place: Place, checks: bool) {
        self.state.backup_job = Some(BackupJob { restore, place, checks, plan: Vec::new(), at: None, outcome: None, stopping: false, computer: None });
        self.open(Screen::BackupJob);
    }

    /// Backing up to a computer on `line` has begun, or restoring from one:
    /// its page shows what to run on the computer, once the phone waits for
    /// it.
    pub fn backup_started_with_computer(&mut self, restore: bool, line: ComputerOn) {
        self.backup_started(restore, Place::Storage, restore);
        let computer = Computer { line, listening: None, file: None, at_work: false, away: false, pairing: None };
        self.state.backup_job.as_mut().expect("just begun").computer = Some(computer);
    }

    /// The computer of the work under way.
    fn computer(&mut self) -> Option<&mut Computer> {
        self.state.backup_job.as_mut().and_then(|job| job.computer.as_mut())
    }

    /// The phone waits for the computer, on the WLAN at `address`, which
    /// takes the backup as `file`, or serves one where there is none.
    pub fn backup_listening(&mut self, address: Option<String>, file: Option<String>) {
        if let Some(computer) = self.computer() {
            (computer.listening, computer.file) = (Some(address.unwrap_or_default()), file);
            self.refresh();
        }
    }

    /// The computer takes the backup, or serves it; or, `away`, it went
    /// while it served it, and is waited for, which the screen lights for.
    pub fn backup_computer(&mut self, away: bool, now: u64) {
        if let Some(computer) = self.computer() {
            (computer.at_work, computer.away, computer.pairing) = (!away, away, None);
            if away {
                self.wake(now);
            }
            self.refresh();
        }
    }

    /// The computer serves a backup that holds `held`: its page opens, for
    /// what of it to restore to be chosen.
    pub fn backup_found(&mut self, held: Held, now: u64) {
        if self.state.backup_job.as_ref().is_some_and(|job| job.outcome.is_none() && !job.stopping) {
            self.show_backup(BackupEntry { place: Place::Storage, name: String::new(), held: Ok(held) });
            self.wake(now);
        }
    }

    /// Open the page of the backup `entry`, to restore it: all it holds is
    /// ticked at first.
    pub(super) fn show_backup(&mut self, entry: BackupEntry) {
        let mut parts = entry.held.as_ref().map_or([false; 5], |h| h.parts);
        // On a phone whose data partition is backed up whole, the modem's
        // partitions are held, and are left to be chosen.
        if self.state.data_whole {
            parts[MODEM_PART] = false;
        }
        self.state.restore = Some((entry, parts));
        self.state.asking_delete = false;
        self.open(Screen::RestoreBackup);
    }

    /// What to restore of the backup the computer serves is chosen: its
    /// page goes, and the one of the work shows how far it comes.
    pub(super) fn chosen_from_computer(&mut self) {
        self.state.restore = None;
        self.leave(true);
        while self.screen() == Screen::RestoreBackup {
            self.stack.pop();
        }
        self.settle_page();
        self.refresh();
    }

    /// A computer asks to be let in with a key the screen has not allowed:
    /// what tells the key apart, and who made it, as the computer says.
    pub fn backup_pair(&mut self, fingerprint: String, name: String, now: u64) {
        if let Some(computer) = self.computer() {
            computer.pairing = Some((fingerprint, name));
            self.wake(now);
            self.refresh();
        }
    }

    /// The parts the work goes through, once they are measured.
    pub fn backup_plan(&mut self, plan: Vec<(String, u64)>) {
        self.state.backup_job.as_mut().expect("only work under way is measured").plan = plan;
        if self.screen() == Screen::BackupJob {
            self.refresh();
        }
    }

    /// How far the work has come.
    pub fn backup_at(&mut self, at: BackupAt) {
        self.state.backup_job.as_mut().expect("only work under way moves on").at = Some(at);
        if self.screen() == Screen::BackupJob {
            self.refresh();
        }
    }

    /// Backing up or restoring has ended: its page says how, lit for the
    /// user to read. A backup made has taken the name and note typed for
    /// it, and the next is named afresh.
    pub fn backup_ended(&mut self, end: BackupEnd, now: u64) {
        if matches!(end, BackupEnd::Saved { .. }) {
            self.state.backup_name = None;
            self.state.backup_note = None;
        }
        let job = self.state.backup_job.as_mut().expect("only work under way ends");
        job.stopping = false;
        job.outcome = Some(end);
        self.wake(now);
        self.refresh();
    }

    /// Open the page a backup's name and note are typed on, from those it
    /// has, the keyboard typing into `field`: for the backup the restore
    /// page shows, from that page, and for the one about to be made, from
    /// the backup page.
    pub(super) fn name_backup(&mut self, field: BackupField) {
        let (of, name, note) = match (self.screen(), &self.state.restore) {
            (Screen::RestoreBackup, Some((entry, _))) => {
                let held = entry.held.as_ref().expect("only a backup that reads is named");
                (Some((entry.place, entry.name.clone())), held.name.clone(), held.note.clone())
            }
            _ => (None, self.state.backup_name.clone(), self.state.backup_note.clone()),
        };
        self.state.naming = Some(Naming { of, name: name.unwrap_or_default().into(), note: note.unwrap_or_default().into(), field });
        self.state.layer = Layer::Letters;
        self.open(Screen::BackupName);
    }

    /// The name and note typed are done with. Those of the backup about to
    /// be made are kept for it, and the page goes. Those of a backup found
    /// are written into it, the page staying until it hears how that went;
    /// as the backup has them already, the page goes at once.
    pub(super) fn backup_name_typed(&mut self, now: u64) -> Vec<Effect> {
        let naming = self.state.naming.as_ref().expect("the page names a backup");
        let (name, note) = (label(&naming.name), label(&naming.note));
        let Some((place, folder)) = naming.of.clone() else {
            self.state.backup_name = name;
            self.state.backup_note = note;
            return self.back(now);
        };
        let held = self.state.restore.as_ref().and_then(|(entry, _)| entry.held.as_ref().ok()).expect("the backup named is the one the restore page shows");
        if held.name == name && held.note == note {
            return self.back(now);
        }
        vec![Effect::NameBackup { place, folder, name, note }]
    }

    /// How writing the name and note typed into the backup the restore
    /// page shows went: written, that page comes back showing them, as
    /// does the list it was opened from; not, why.
    pub fn backup_named(&mut self, outcome: Result<(), String>, now: u64) {
        if let Err(why) = outcome {
            return self.report(&texts::toast::save_failed(self.state.lang, why), now);
        }
        let naming = self.state.naming.take().expect("a backup is named from its page");
        let (place, folder) = naming.of.expect("only a backup found is written into");
        let (name, note) = (label(&naming.name), label(&naming.note));
        let shown = self.state.restore.as_mut().map(|(entry, _)| entry);
        for entry in self.state.backups.iter_mut().chain(shown).filter(|e| e.place == place && e.name == folder) {
            if let Ok(held) = &mut entry.held {
                held.name = name.clone();
                held.note = note.clone();
            }
        }
        self.leave(true);
        while self.screen() == Screen::BackupName {
            self.stack.pop();
        }
        self.settle_page();
        self.refresh();
        self.say(self.state.lang.pick(texts::toast::SAVED), now);
    }

    /// How deleting the backup the restore page shows went: deleted, the
    /// page goes, and the backups left are looked for; not, why.
    pub fn backup_deleted(&mut self, outcome: Result<(), String>, now: u64) -> Vec<Effect> {
        match outcome {
            Ok(()) => {
                self.state.restore = None;
                self.state.asking_delete = false;
                if self.screen() == Screen::RestoreBackup {
                    self.leave(true);
                    self.stack.pop();
                    self.settle_page();
                }
                self.refresh();
                self.say(self.state.lang.pick(texts::toast::DELETED), now);
                vec![self.find_backups()]
            }
            Err(why) => {
                self.report(&texts::files::job::delete_failed(self.state.lang, why), now);
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;

    #[test]
    fn a_data_partition_backed_up_whole_goes_with_the_boot_and_system_partitions() {
        let all = [true; 5];
        assert_eq!(chosen_with([false, false, false, false, true], DATA_PART, true, all), [true, true, true, false, true], "ticked, it takes them with it");
        assert_eq!(chosen_with([true, true, true, false, true], 1, true, all), [true, false, false, false, true], "one of them unticked takes it off");
        assert_eq!(chosen_with([true, true, true, false, false], 4, true, all), [true, true, true, false, true], "the modem is its own");
        let held = [true, false, true, false, false];
        assert_eq!(chosen_with([false; 5], DATA_PART, true, held), [true, false, true, false, false], "only what the backup holds");
        assert_eq!(chosen_with([false; 5], DATA_PART, false, all), [false, false, true, false, false], "file by file, as before");
    }

    #[test]
    fn a_phone_that_backs_its_data_partition_up_whole_takes_it_locked() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Backup, &f, &i);
        app.state.data_whole = true;
        app.refresh();
        assert!(app.frame(&f, &i).hits.iter().all(|h| h.action != Action::BackupPart(MEDIA_PART)), "internal storage is in it");
        app.set_usb_drive(Some(UsbDrive::Shown));
        tap(&mut app, &f, &i, Action::BackupTo(Place::UsbDrive));
        tap(&mut app, &f, &i, Action::BackupPart(0));
        tap(&mut app, &f, &i, Action::BackupPart(DATA_PART));
        assert_eq!(app.state.backup, [true, true, true, false, true]);
        let whole = Effect::Backup { parts: [true, true, true, false, true], place: Place::UsbDrive, compress: false, verify: true, name: None, note: None };
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Backup), vec![whole], "the data partition is not opened to be backed up whole");
    }

    #[test]
    fn a_backup_goes_to_the_microsd_card_once_one_is_put_in() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Backup, &f, &i);
        assert!(app.frame(&f, &i).hits.iter().all(|h| h.action != Action::BackupTo(Place::Card)), "no slot, no card");
        app.state.card_slot = true;
        app.refresh();
        tap(&mut app, &f, &i, Action::BackupTo(Place::Card));
        assert_eq!(app.state.backup_to, Place::Card);
        assert!(swipe_at(&mut app, &f, &i, Confirm::Backup, 0).is_empty(), "no card in");
        assert_eq!(toast(&app), Some("请插入 microSD 卡"));
        app.set_drive(Place::Card, Some(UsbDrive::Adopted));
        assert!(swipe_at(&mut app, &f, &i, Confirm::Backup, 10_000).is_empty());
        assert_eq!(toast(&app), Some("Android 已将此卡用作内部存储"));
        app.set_drive(Place::Card, Some(UsbDrive::Unreadable("mmcblk0 holds no filesystem the kernel reads".into())));
        assert!(swipe_at(&mut app, &f, &i, Confirm::Backup, 20_000).is_empty());
        assert_eq!(toast(&app), Some("无法读取该 microSD 卡"));
        app.set_drive(Place::Card, Some(UsbDrive::Shown));
        let to_card = Effect::Backup { parts: [true, true, false, false, true], place: Place::Card, compress: false, verify: true, name: None, note: None };
        assert_eq!(swipe_at(&mut app, &f, &i, Confirm::Backup, 30_000), vec![to_card]);
        assert_eq!(app.find_backups(), Effect::FindBackups { storage: false, usb: false, card: true }, "and backups are looked for on it");
    }

    #[test]
    fn a_backup_takes_what_is_ticked_to_where_it_is_sent() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Backup, &f, &i);
        assert_eq!(app.state.backup, [true, true, false, false, true]);
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "internal storage waits for the data partition");
        assert_eq!(app.deadline(0), Some(TOAST_MS), "and says so");
        // The owner's files open first; another user's still wait.
        app.data_waiting(Some((10, Keys::Digits)));
        let first = Effect::Backup { parts: [true, true, false, false, true], place: Place::Storage, compress: false, verify: true, name: None, note: None };
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Backup), vec![first]);
        tap(&mut app, &f, &i, Action::BackupPart(MEDIA_PART));
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "the users' own files are backed up only with every user's files open");
        tap(&mut app, &f, &i, Action::BackupPart(MEDIA_PART));
        tap(&mut app, &f, &i, Action::BackupPart(DATA_PART));
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "and so is the data partition");
        app.data_waiting(None);
        tap(&mut app, &f, &i, Action::BackupPart(0));
        assert_eq!(app.state.backup, [false, true, true, false, true]);
        tap(&mut app, &f, &i, Action::BackupTo(Place::UsbDrive));
        tap(&mut app, &f, &i, Action::Toggle(Switch::Compress));
        tap(&mut app, &f, &i, Action::Toggle(Switch::Verify));
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "no drive is plugged in");
        app.set_usb_drive(Some(UsbDrive::Shown));
        tap(&mut app, &f, &i, Action::BackupPart(MEDIA_PART));
        let second = Effect::Backup { parts: [false, true, true, true, true], place: Place::UsbDrive, compress: true, verify: false, name: None, note: None };
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Backup), vec![second]);
        for k in 1..5 {
            tap(&mut app, &f, &i, Action::BackupPart(k));
        }
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "nothing ticked, nothing backed up");
    }

    /// A backup found in `place`, made at `made`, holding `parts`.
    fn found(place: Place, made: i64, parts: [bool; 5]) -> BackupEntry {
        let held = Held {
            made,
            name: None,
            note: None,
            size: 6_200_000_000,
            parts,
            device: "ishtar".into(),
            system: Some("OS3.0.305.0.WMACNXM".into()),
            slot: Some(Slot::B),
            left_out: Vec::new(),
        };
        BackupEntry { place, name: fmt::stamp(made, State::default().zone()), held: Ok(held) }
    }

    #[test]
    fn backups_found_are_listed_newest_first_and_those_unread_last() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Home, W, H, PPD);
        assert_eq!(tap(&mut app, &f, &i, Action::Open(Screen::Restore)), vec![Effect::FindBackups { storage: false, usb: false, card: false }]);
        let unread = BackupEntry { place: Place::Storage, name: "20261021-150000".into(), held: Err("read backup.toml: not found".into()) };
        let (old, new) = (found(Place::UsbDrive, 1_792_000_000, [true; 5]), found(Place::Storage, 1_792_348_260, [true; 5]));
        app.set_backups(vec![unread.clone(), old.clone(), new.clone()]);
        assert_eq!(app.state.backups, [new, old, unread]);
        let opens = app.frame(&f, &i).hits.iter().filter(|h| matches!(h.action, Action::OpenBackup(_))).count();
        assert_eq!(opens, 3, "each opens, one that cannot be read to be deleted");
    }

    #[test]
    fn a_backup_found_opens_to_choose_what_to_restore() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        assert!(app.frame(&f, &i).hits.is_empty(), "nothing found, nothing to open");
        app.set_backups(vec![found(Place::Storage, 1_792_348_260, [true, true, false, false, true])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert_eq!(app.screen(), Screen::RestoreBackup);
        let parts: Vec<Action> =
            app.frame(&f, &i).hits.iter().map(|h| h.action).filter(|a| matches!(a, Action::RestorePart(_))).collect();
        assert_eq!(parts, [Action::RestorePart(0), Action::RestorePart(1), Action::RestorePart(4)], "only what the backup holds");
        tap(&mut app, &f, &i, Action::RestorePart(1));
        assert_eq!(app.state.restore.as_ref().map(|r| r.1), Some([true, false, false, false, true]));
        let name = fmt::stamp(1_792_348_260, State::default().zone());
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Restore), vec![Effect::Restore {
            place: Place::Storage,
            name: name.clone(),
            parts: [true, false, false, false, true]
        }]);
        for k in [0, 4] {
            tap(&mut app, &f, &i, Action::RestorePart(k));
        }
        assert!(swipe(&mut app, &f, &i, Confirm::Restore).is_empty(), "nothing ticked, nothing restored");
        assert_eq!(app.key(Key::Back, 0), vec![Effect::FindBackups { storage: false, usb: false, card: false }], "back on the list, it is looked for again");
        assert_eq!((app.screen(), app.state.restore.clone()), (Screen::Restore, None));
    }

    #[test]
    fn a_data_partition_backed_up_whole_is_restored_locked_with_its_boot_and_system_and_without_the_modem() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.state.data_whole = true;
        app.set_usb_drive(Some(UsbDrive::Shown));
        app.set_backups(vec![found(Place::UsbDrive, 1_792_348_260, [true, true, true, false, true])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert_eq!(app.state.restore.as_ref().unwrap().1, [true, true, true, false, false], "the modem's partitions are held, and left to be chosen");
        let fx = swipe(&mut app, &f, &i, Confirm::Restore);
        assert!(matches!(&fx[..], [Effect::Restore { parts: [true, true, true, false, false], .. }]), "not opened first: {fx:?}");
        tap(&mut app, &f, &i, Action::RestorePart(1));
        assert_eq!(app.state.restore.as_ref().unwrap().1, [true, false, false, false, false], "not without its system");
    }

    #[test]
    fn a_data_backup_is_restored_only_with_every_users_files_open() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.set_backups(vec![found(Place::Storage, 1_792_348_260, [false, false, true, true, false])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert!(swipe(&mut app, &f, &i, Confirm::Restore).is_empty());
        assert_eq!(app.deadline(0), Some(TOAST_MS), "the page says to decrypt first");
        tap(&mut app, &f, &i, Action::RestorePart(DATA_PART));
        assert!(swipe(&mut app, &f, &i, Confirm::Restore).is_empty(), "the users' own files wait for it as the data partition does");
        assert_eq!(toast(&app), Some("恢复 data 分区或内部存储需先完成「解密」"));
        tap(&mut app, &f, &i, Action::RestorePart(DATA_PART));
        app.data_waiting(None);
        let fx = swipe(&mut app, &f, &i, Confirm::Restore);
        assert!(matches!(&fx[..], [Effect::Restore { parts: [false, false, true, true, false], .. }]), "{fx:?}");
    }

    #[test]
    fn a_data_partition_erased_is_restored_once_the_system_has_made_it_again() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.set_usb_drive(Some(UsbDrive::Shown));
        app.set_backups(vec![found(Place::UsbDrive, 1_792_348_260, [true, false, true, true, false])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        app.state.data = Data::Erased;
        assert!(swipe(&mut app, &f, &i, Confirm::Restore).is_empty(), "there is nothing yet to put the files into");
        assert_eq!(toast(&app), Some("data 分区已清除，需先启动一次系统，重新创建后再恢复"), "and the page says what makes it");
        for k in [DATA_PART, MEDIA_PART] {
            tap(&mut app, &f, &i, Action::RestorePart(k));
        }
        let fx = swipe(&mut app, &f, &i, Confirm::Restore);
        assert!(matches!(&fx[..], [Effect::Restore { parts: [true, false, false, false, false], .. }]), "the boot partitions wait for nothing: {fx:?}");
    }

    #[test]
    fn a_backup_made_on_another_phone_is_not_restored_here() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        let mut other = found(Place::Storage, 1_792_348_260, [true; 5]);
        other.held.as_mut().unwrap().device = "aurora".into();
        let unread = BackupEntry { place: Place::Storage, name: "20261021-150000".into(), held: Err("read backup.toml: not found".into()) };
        app.set_backups(vec![other, unread]);
        for k in 0..2 {
            tap(&mut app, &f, &i, Action::OpenBackup(k));
            let actions: Vec<Action> = app.frame(&f, &i).hits.iter().map(|h| h.action).collect();
            assert!(!actions.contains(&Action::Confirm(Confirm::Restore)) && actions.contains(&Action::AskDelete), "{k}: {actions:?}");
            app.key(Key::Back, 0);
        }
    }

    #[test]
    fn a_backup_is_deleted_once_a_swipe_confirms_it() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.data_waiting(None);
        let entry = found(Place::Storage, 1_792_348_260, [true; 5]);
        app.set_backups(vec![entry.clone()]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert!(app.frame(&f, &i).hits.iter().all(|h| h.action != Action::Confirm(Confirm::DeleteBackup)), "asked for first");
        tap(&mut app, &f, &i, Action::AskDelete);
        assert_eq!(swipe(&mut app, &f, &i, Confirm::DeleteBackup), vec![Effect::DeleteBackup { place: Place::Storage, name: entry.name }]);
        assert!(app.backup_deleted(Err("Permission denied".into()), 0).is_empty());
        assert_eq!(app.screen(), Screen::RestoreBackup, "not deleted, the page stays and says why");
        assert_eq!(app.backup_deleted(Ok(()), 0), vec![Effect::FindBackups { storage: true, usb: false, card: false }]);
        assert_eq!((app.screen(), app.state.restore.clone()), (Screen::Restore, None));
    }

    #[test]
    fn a_backup_on_a_drive_pulled_out_leaves_its_page() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Home, W, H, PPD);
        app.set_usb_drive(Some(UsbDrive::Shown));
        assert_eq!(tap(&mut app, &f, &i, Action::Open(Screen::Restore)), vec![Effect::FindBackups { storage: false, usb: true, card: false }]);
        app.set_backups(vec![found(Place::UsbDrive, 1_792_348_260, [true; 5])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert_eq!(app.set_usb_drive(None), vec![Effect::FindBackups { storage: false, usb: false, card: false }]);
        assert_eq!((app.screen(), app.state.restore.clone()), (Screen::Restore, None));
        assert_eq!(app.set_usb_drive(Some(UsbDrive::Shown)), vec![Effect::FindBackups { storage: false, usb: true, card: false }], "one plugged in is looked in");
    }

    #[test]
    fn a_backup_takes_the_name_and_note_typed_for_it_and_the_next_is_named_afresh() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Backup, &f, &i);
        app.data_waiting(None);
        tap(&mut app, &f, &i, Action::NameBackup(BackupField::Name));
        assert_eq!(app.screen(), Screen::BackupName);
        type_text(&mut app, &f, &i, "stock");
        tap(&mut app, &f, &i, Action::Type(Cap::Space));
        tap(&mut app, &f, &i, Action::TypeIntoBackup(BackupField::Note));
        type_text(&mut app, &f, &i, "rooted");
        assert!(tap(&mut app, &f, &i, Action::Type(Cap::Enter)).is_empty());
        assert_eq!((app.screen(), &app.state.naming), (Screen::Backup, &None));
        assert_eq!((app.state.backup_name.as_deref(), app.state.backup_note.as_deref()), (Some("stock"), Some("rooted")), "without the space after it");
        // The page opens again from what was typed, on the field touched,
        // and going back from it gives up what was typed since.
        tap(&mut app, &f, &i, Action::NameBackup(BackupField::Note));
        let typed = Naming { of: None, name: "stock".into(), note: "rooted".into(), field: BackupField::Note };
        assert_eq!(app.state.naming, Some(typed));
        tap(&mut app, &f, &i, Action::Type(Cap::Backspace));
        app.key(Key::Back, 0);
        assert_eq!((app.screen(), app.state.backup_note.as_deref()), (Screen::Backup, Some("rooted")));
        let named = |fx: &[Effect]| match fx {
            [Effect::Backup { name, note, .. }] => (name.clone(), note.clone()),
            other => panic!("no backup was asked for: {other:?}"),
        };
        assert_eq!(named(&swipe(&mut app, &f, &i, Confirm::Backup)), (Some("stock".into()), Some("rooted".into())));
        // A backup that was not made leaves them for the next try.
        app.backup_started(false, Place::Storage, true);
        app.backup_ended(BackupEnd::Stopped, 0);
        tap_at(&mut app, &f, &i, Action::Back, 1000);
        assert_eq!(named(&swipe_at(&mut app, &f, &i, Confirm::Backup, 2000)), (Some("stock".into()), Some("rooted".into())));
        app.backup_started(false, Place::Storage, true);
        app.backup_ended(BackupEnd::Saved { name: "20261021-200110".into(), left_out: Vec::new() }, 3000);
        tap_at(&mut app, &f, &i, Action::Back, 4000);
        assert_eq!(named(&swipe_at(&mut app, &f, &i, Confirm::Backup, 5000)), (None, None), "one made has taken them");
    }

    #[test]
    fn a_backup_found_is_called_anew_where_it_is() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.set_usb_drive(Some(UsbDrive::Shown));
        let entry = found(Place::Storage, 1_792_348_260, [true, true, false, false, true]);
        app.set_backups(vec![entry.clone(), found(Place::UsbDrive, 1_792_000_000, [true; 5])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        tap(&mut app, &f, &i, Action::NameBackup(BackupField::Name));
        let untyped = Naming { of: Some((Place::Storage, entry.name.clone())), name: Line::default(), note: Line::default(), field: BackupField::Name };
        assert_eq!(app.state.naming, Some(untyped));
        assert!(tap(&mut app, &f, &i, Action::Type(Cap::Enter)).is_empty(), "as the backup has them, nothing is written");
        assert_eq!(app.screen(), Screen::RestoreBackup);
        tap(&mut app, &f, &i, Action::NameBackup(BackupField::Name));
        type_text(&mut app, &f, &i, "daily");
        let call = Effect::NameBackup { place: Place::Storage, folder: entry.name.clone(), name: Some("daily".into()), note: None };
        assert_eq!(tap(&mut app, &f, &i, Action::Type(Cap::Enter)), vec![call.clone()]);
        assert_eq!(app.screen(), Screen::BackupName, "the page stays until it hears how that went");
        app.backup_named(Err("put .backup.toml.0.saving in place of backup.toml: Read-only file system (os error 30)".into()), 0);
        assert!(toast(&app).is_some_and(|t| t.starts_with("保存失败：put .backup.toml.0.saving")), "{:?}", app.toast);
        assert_eq!(app.screen(), Screen::BackupName, "not written, the name can be sent again");
        assert_eq!(tap(&mut app, &f, &i, Action::Type(Cap::Enter)), vec![call]);
        app.backup_named(Ok(()), 0);
        assert_eq!((app.screen(), toast(&app), &app.state.naming), (Screen::RestoreBackup, Some("已保存"), &None));
        let name = |e: &BackupEntry| e.held.as_ref().unwrap().name.clone();
        assert_eq!(app.state.restore.as_ref().map(|(e, _)| name(e)), Some(Some("daily".into())), "the page shows it");
        assert_eq!(app.state.backups.iter().map(name).collect::<Vec<_>>(), [Some("daily".into()), None], "and so does the list, for that backup alone");
        // Its folder is the one it was begun in, where a restore finds it.
        let restore = Effect::Restore { place: Place::Storage, name: entry.name.clone(), parts: [true, true, false, false, true] };
        assert_eq!(swipe(&mut app, &f, &i, Confirm::Restore), vec![restore]);
        // A name erased is taken away, and a note is typed in its own field.
        tap(&mut app, &f, &i, Action::NameBackup(BackupField::Name));
        for _ in 0..5 {
            tap(&mut app, &f, &i, Action::Type(Cap::Backspace));
        }
        tap(&mut app, &f, &i, Action::TypeIntoBackup(BackupField::Note));
        type_text(&mut app, &f, &i, "rooted");
        let call = Effect::NameBackup { place: Place::Storage, folder: entry.name, name: None, note: Some("rooted".into()) };
        assert_eq!(tap(&mut app, &f, &i, Action::Type(Cap::Enter)), vec![call]);
    }

    #[test]
    fn a_backup_that_cannot_be_read_takes_no_name() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        let unread = BackupEntry { place: Place::Storage, name: "20261021-150000".into(), held: Err("read backup.toml: not found".into()) };
        let mut other = found(Place::Storage, 1_792_348_260, [true; 5]);
        other.held.as_mut().unwrap().device = "aurora".into();
        app.set_backups(vec![other, unread]);
        let names = |app: &mut App| app.frame(&f, &i).hits.iter().any(|h| matches!(h.action, Action::NameBackup(_)));
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        assert!(names(&mut app), "one made on another phone reads, and is named as any other");
        app.key(Key::Back, 0);
        tap(&mut app, &f, &i, Action::OpenBackup(1));
        assert!(!names(&mut app), "one with no manifest has nowhere to keep a name");
    }

    #[test]
    fn a_backup_on_a_drive_pulled_out_while_it_is_named_leaves_both_pages() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Home, W, H, PPD);
        app.set_usb_drive(Some(UsbDrive::Shown));
        tap(&mut app, &f, &i, Action::Open(Screen::Restore));
        app.set_backups(vec![found(Place::UsbDrive, 1_792_348_260, [true; 5])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        tap(&mut app, &f, &i, Action::NameBackup(BackupField::Note));
        type_text(&mut app, &f, &i, "x");
        assert_eq!(app.set_usb_drive(None), vec![Effect::FindBackups { storage: false, usb: false, card: false }]);
        assert_eq!((app.screen(), app.state.restore.clone(), app.state.naming.clone()), (Screen::Restore, None, None));
    }

    #[test]
    fn backing_up_shows_how_far_it_has_come_and_stops_when_asked() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Backup, &f, &i);
        app.data_waiting(None);
        app.backup_started(false, Place::Storage, true);
        assert_eq!(app.screen(), Screen::BackupJob);
        app.key(Key::Back, 0);
        assert_eq!(app.screen(), Screen::BackupJob, "the page stays while the backup goes on");
        app.backup_plan(vec![("boot".into(), 200), ("system".into(), 800)]);
        app.backup_at(BackupAt { item: 1, done: 400, of: 800, checking: false });
        assert_eq!(tap(&mut app, &f, &i, Action::StopBackup), vec![Effect::StopBackup]);
        assert!(app.state.backup_job.as_ref().unwrap().stopping);
        assert!(app.frame(&f, &i).hits.iter().all(|h| h.action != Action::StopBackup), "only one stop is asked for");
        app.backup_ended(BackupEnd::Stopped, 0);
        tap_at(&mut app, &f, &i, Action::Back, 1000);
        assert_eq!((app.screen(), app.state.backup_job.clone()), (Screen::Backup, None));
    }

    #[test]
    fn a_restore_checks_its_backup_first_and_goes_on_to_its_end_once_writing() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        app.set_backups(vec![found(Place::Storage, 1_792_348_260, [true; 5])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        app.backup_started(true, Place::Storage, true);
        app.backup_plan(vec![("boot".into(), 200), ("data".into(), 800)]);
        app.backup_at(BackupAt { item: 0, done: 100, of: 200, checking: true });
        let stops = |app: &mut App| app.frame(&f, &i).hits.iter().any(|h| h.action == Action::StopBackup);
        assert!(stops(&mut app), "nothing is written while the backup is checked");
        app.backup_at(BackupAt { item: 0, done: 0, of: 400, checking: false });
        assert!(!stops(&mut app), "what has begun to be written is not stopped");
        app.key(Key::Back, 0);
        assert_eq!(app.screen(), Screen::BackupJob);
        app.backup_ended(BackupEnd::Restored { unmade: vec!["/data/user/10".into()], modem_kept: None }, 0);
        assert_eq!(tap_at(&mut app, &f, &i, Action::RebootTo(Target::System), 1000), vec![Effect::Reboot(Target::System)]);
    }

    /// The texts drawn on the page shown now.
    fn drawn(app: &mut App, f: &Fonts, i: &DeviceInfo) -> Vec<String> {
        crate::canvas::watch_texts();
        app.frame(f, i);
        let watched = crate::canvas::take_watched();
        assert!(!watched.cut.iter().any(|t| t.starts_with("adb ")), "a command cut short cannot be typed: {:?}", watched.cut);
        watched.drawn.into_iter().map(|d| d.text).collect()
    }

    /// Whether `text` is among what was drawn, however its lines broke.
    fn holds(drawn: &[String], text: &str) -> bool {
        let bare = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        bare(&drawn.concat()).contains(&bare(text))
    }

    #[test]
    fn a_device_that_does_not_offer_a_computer_shows_none_even_on_the_wlan() {
        let (f, i) = (fonts(), info());
        for screen in [Screen::Backup, Screen::Restore] {
            let mut app = App::new(screen, W, H, PPD);
            app.state.wlan = Some(connected("Ev"));
            app.refresh();
            let hits = app.frame(&f, &i).hits.clone();
            assert!(!hits.iter().any(|h| matches!(h.action, Action::BackupToComputer(_) | Action::RestoreFromComputer(_))), "{screen:?}");
            for computer in [texts::backup::COMPUTER, texts::backup::COMPUTER_CABLE] {
                let computer = app.state.lang.pick(computer);
                assert!(!holds(&drawn(&mut app, &f, &i), computer), "{screen:?}");
            }
            for line in [ComputerOn::Cable, ComputerOn::Wlan] {
                assert!(app.act(Action::RestoreFromComputer(line), 0).is_empty());
                app.act(Action::BackupToComputer(line), 0);
                assert_eq!(app.state.backup_computer, None);
            }
        }
    }

    #[test]
    fn the_modem_goes_to_a_computer_only_where_asked_and_stays_ticked_for_the_phone() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Backup, W, H, PPD);
        (app.state.computer_backup, app.state.wlan) = (true, Some(connected("Ev")));
        app.refresh();
        let unencrypted = app.state.lang.pick(texts::backup::MODEM_UNENCRYPTED);
        assert!(app.state.backup_parts()[MODEM_PART] && !holds(&drawn(&mut app, &f, &i), unencrypted), "on the phone, as ever");
        tap(&mut app, &f, &i, Action::BackupToComputer(ComputerOn::Wlan));
        assert_eq!(app.state.backup_parts(), [true, true, false, false, false]);
        assert!(holds(&drawn(&mut app, &f, &i), unencrypted), "the row says why");
        tap(&mut app, &f, &i, Action::BackupPart(MODEM_PART));
        tap(&mut app, &f, &i, Action::BackupToComputer(ComputerOn::Wlan));
        assert_eq!(app.state.backup_parts(), [true, true, false, false, true], "asked for, it goes");
        tap(&mut app, &f, &i, Action::BackupPart(MODEM_PART));
        assert!(app.state.backup[MODEM_PART], "what the settings keep is left alone");
        tap(&mut app, &f, &i, Action::BackupTo(Place::UsbDrive));
        assert_eq!(app.state.backup_parts(), [true, true, false, false, true], "and a USB drive's backup has it");
        tap(&mut app, &f, &i, Action::BackupToComputer(ComputerOn::Wlan));
        assert!(!app.state.backup_parts()[MODEM_PART], "asked for afresh");
    }

    #[test]
    fn a_computer_on_the_wlan_takes_a_backup_with_adb_pull_once_the_screen_lets_it_in() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Backup, W, H, PPD);
        app.state.computer_backup = true;
        assert!(!app.frame(&f, &i).hits.iter().any(|h| h.action == Action::BackupToComputer(ComputerOn::Wlan)), "no computer for a phone without a WLAN");
        app.state.wlan = Some(joined("Ev", Joining::Joining));
        app.refresh();
        tap(&mut app, &f, &i, Action::BackupToComputer(ComputerOn::Wlan));
        assert_eq!(app.state.backup_computer, Some(ComputerOn::Wlan));
        assert!(!app.frame(&f, &i).hits.iter().any(|h| h.action == Action::Toggle(Switch::Verify)), "nothing is kept on the phone to read back");
        assert!(swipe(&mut app, &f, &i, Confirm::Backup).is_empty(), "no address on the WLAN yet");
        app.state.wlan = Some(connected("Ev"));
        app.refresh();
        let fx = swipe(&mut app, &f, &i, Confirm::Backup);
        let address = std::net::Ipv4Addr::new(192, 168, 1, 23);
        assert_eq!(fx, vec![Effect::BackupToComputer { parts: [true, true, false, false, false], address: Some(address), compress: app.state.compress, name: None, note: None }]);

        app.backup_started_with_computer(false, ComputerOn::Wlan);
        app.backup_listening(Some("192.168.1.23:5555".into()), Some("skyward/2026-12-18_01-00-00.tar".into()));
        let shown = drawn(&mut app, &f, &i);
        assert!(shown.iter().any(|t| t == "adb connect 192.168.1.23:5555"), "{shown:?}");
        assert!(holds(&shown, "adb -s 192.168.1.23:5555 pull skyward/2026-12-18_01-00-00.tar"), "{shown:?}");
        assert!(holds(&shown, "ADB_BURST_MODE=1 adb start-server"), "the phone waits on each block otherwise: {shown:?}");
        app.backup_pair("70:9C:1C:DF".into(), "someone@computer".into(), 1000);
        assert!(drawn(&mut app, &f, &i).iter().any(|t| t.contains("70:9C:1C:DF")), "the key is shown to be told apart");
        assert_eq!(tap_at(&mut app, &f, &i, Action::Pair(true), 2000), vec![Effect::Pair(true)]);
        assert!(app.state.backup_job.as_ref().unwrap().computer.as_ref().unwrap().pairing.is_none());
        assert_eq!(app.back(3000), Vec::new(), "the page stays while the work goes on");
        app.backup_computer(false, 3000);
        app.backup_plan(vec![("boot".into(), 100)]);
        assert!(!drawn(&mut app, &f, &i).iter().any(|t| t.starts_with("adb ")), "taken: how far it comes shows instead");
        app.backup_ended(BackupEnd::Failed("the computer went away".into()), 4000);
        let shown = drawn(&mut app, &f, &i);
        let l = app.state.lang;
        let not_whole = l.pick(texts::backup::job::NOT_WHOLE_ON_COMPUTER);
        assert!(holds(&shown, not_whole), "what adb left behind is not a backup: {shown:?}");
        app.backup_ended(BackupEnd::Saved { name: "2026-12-18_01-00-00.tar".into(), left_out: Vec::new() }, 5000);
        let saved = texts::backup::job::saved_to_computer(l, "2026-12-18_01-00-00.tar");
        assert!(drawn(&mut app, &f, &i).contains(&saved));
    }

    #[test]
    fn a_computer_on_the_cable_takes_a_backup_and_serves_it_with_no_wlan_and_no_key() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Backup, W, H, PPD);
        app.state.computer_backup = true;
        app.refresh();
        tap(&mut app, &f, &i, Action::BackupToComputer(ComputerOn::Cable));
        let l = app.state.lang;
        assert!(!holds(&drawn(&mut app, &f, &i), l.pick(texts::backup::MODEM_UNENCRYPTED)), "nobody listens in on a cable");
        let fx = swipe(&mut app, &f, &i, Confirm::Backup);
        assert_eq!(fx, vec![Effect::BackupToComputer { parts: [true, true, false, false, true], address: None, compress: app.state.compress, name: None, note: None }], "the modem's too, as onto a USB drive");
        app.backup_started_with_computer(false, ComputerOn::Cable);
        app.backup_listening(None, Some("skyward/2026-12-18_01-00-00.tar".into()));
        let shown = drawn(&mut app, &f, &i);
        assert!(holds(&shown, "adb -d wait-for-recovery pull skyward/2026-12-18_01-00-00.tar"), "{shown:?}");
        assert!(!shown.iter().any(|t| t.starts_with("adb connect")) && !holds(&shown, l.pick(texts::backup::job::WLAN_UNENCRYPTED)), "{shown:?}");
        assert!(holds(&shown, l.pick(texts::backup::job::BACKUP_KEEP_CABLE)));

        let mut app = App::new(Screen::Restore, W, H, PPD);
        app.state.computer_backup = true;
        app.refresh();
        assert_eq!(tap(&mut app, &f, &i, Action::RestoreFromComputer(ComputerOn::Cable)), vec![Effect::RestoreFromComputer(None)]);
        app.backup_started_with_computer(true, ComputerOn::Cable);
        app.backup_listening(None, None);
        let shown = drawn(&mut app, &f, &i);
        assert!(holds(&shown, "adb -d wait-for-recovery sideload <file>.tar"), "{shown:?}");
        app.backup_computer(false, 1000);
        app.backup_found(found(Place::Storage, 1_792_348_260, [true, true, false, false, true]).held.unwrap(), 1000);
        assert!(holds(&drawn(&mut app, &f, &i), l.pick(texts::backup::COMPUTER_CABLE)), "where it is");
    }

    #[test]
    fn restoring_the_modem_says_what_becomes_of_the_phones_identity_and_where_what_it_held_is_kept() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Restore, &f, &i);
        (app.state.data_whole, app.state.modem_restored) = (true, true);
        app.set_backups(vec![found(Place::UsbDrive, 1_792_348_260, [true, true, false, false, true])]);
        tap(&mut app, &f, &i, Action::OpenBackup(0));
        let l = app.state.lang;
        let note = l.pick(texts::restore::EFS_NOTE);
        assert!(!holds(&drawn(&mut app, &f, &i), note), "left to be chosen");
        tap(&mut app, &f, &i, Action::RestorePart(MODEM_PART));
        assert!(holds(&drawn(&mut app, &f, &i), note));
        app.backup_started(true, Place::UsbDrive, true);
        app.backup_plan(vec![("efs".into(), 100)]);
        app.backup_at(BackupAt { item: 0, done: 50, of: 200, checking: false });
        app.backup_ended(BackupEnd::PutBack("write efs: I/O error".into()), 0);
        let shown = drawn(&mut app, &f, &i);
        assert!(holds(&shown, l.pick(texts::backup::job::PUT_BACK)) && !holds(&shown, l.pick(texts::backup::job::PARTLY_WRITTEN)), "{shown:?}");
        assert!(holds(&shown, "write efs: I/O error"));
        let kept = "/cache/efs/efs-1.tar";
        app.backup_ended(BackupEnd::Restored { unmade: Vec::new(), modem_kept: Some(kept.into()) }, 0);
        assert!(holds(&drawn(&mut app, &f, &i), kept));
    }

    #[test]
    fn a_backup_a_computer_serves_is_chosen_from_as_one_found_and_going_back_lets_it_go() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Restore, W, H, PPD);
        app.state.computer_backup = true;
        app.state.wlan = Some(connected("Ev"));
        app.refresh();
        assert_eq!(tap(&mut app, &f, &i, Action::RestoreFromComputer(ComputerOn::Wlan)), vec![Effect::RestoreFromComputer(Some(std::net::Ipv4Addr::new(192, 168, 1, 23)))]);
        app.backup_started_with_computer(true, ComputerOn::Wlan);
        app.backup_listening(Some("192.168.1.23:5555".into()), None);
        let shown = drawn(&mut app, &f, &i);
        assert!(holds(&shown, "adb -s 192.168.1.23:5555 sideload <file>.tar"), "{shown:?}");
        app.backup_computer(false, 1000);
        let held = found(Place::Storage, 1_792_348_260, [true, true, false, false, true]).held.unwrap();
        app.backup_found(held, 1000);
        assert_eq!(app.screen(), Screen::RestoreBackup);
        assert!(app.state.from_computer());
        let computer = app.state.lang.pick(texts::backup::COMPUTER);
        let shown = drawn(&mut app, &f, &i);
        assert!(holds(&shown, computer), "where it is: {shown:?}");
        let hits = app.frame(&f, &i).hits.clone();
        assert!(!hits.iter().any(|h| matches!(h.action, Action::AskDelete | Action::NameBackup(_))), "what the computer keeps is not changed here");
        assert_eq!(swipe_at(&mut app, &f, &i, Confirm::Restore, 2000), vec![Effect::RestoreChosen([true, true, false, false, true])]);
        assert_eq!(app.screen(), Screen::BackupJob, "the work shows how far it comes");
        assert!(app.state.restore.is_none());

        // Another, let go of from its page.
        let mut app = App::new(Screen::Restore, W, H, PPD);
        app.backup_started_with_computer(true, ComputerOn::Wlan);
        app.backup_found(found(Place::Storage, 1_792_348_260, [true; 5]).held.unwrap(), 1000);
        assert_eq!(app.back(2000), vec![Effect::StopBackup]);
        assert_eq!(app.screen(), Screen::BackupJob);
        assert!(app.state.backup_job.as_ref().unwrap().stopping);
        // The computer going away while it is written asks for it again.
        let mut app = App::new(Screen::Restore, W, H, PPD);
        app.backup_started_with_computer(true, ComputerOn::Wlan);
        app.backup_listening(Some("192.168.1.23:5555".into()), None);
        app.backup_computer(true, 3000);
        let away = app.state.lang.pick(texts::backup::job::COMPUTER_AWAY);
        assert!(holds(&drawn(&mut app, &f, &i), away));
    }
}
