//! A backup a computer keeps, over the cable or the WLAN: the phone waits as
//! it does for `adb sideload`, lets in over the WLAN only a computer whose
//! key the screen allows, and gives the backup to `adb pull` as one file,
//! made as it is sent. The same file goes back with `adb sideload`, read
//! where it lies ([`crate::served`]).
//!
//! The backup is made on one thread and sent on another: what is made goes
//! between them a piece at a time, so that no more than [`AHEAD`] waits in
//! memory, and neither side ever takes the other's stopping for the end of
//! the backup.

use crate::adb::{self, Connection, Gate, Link, Offer, Service};
use crate::cable::Cable;
use crate::net::{self, Network};
use crate::pull::{self, Folder};
use crate::served::Again;
use anyhow::{anyhow, Context, Result};
use std::io::{self, ErrorKind, Read, Write};
use std::net::SocketAddr;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the phone listens for a computer, and then waits for a command
/// to be run on it, once the screen asked it to: as long as for a package.
pub const WAIT: Duration = Duration::from_secs(10 * 60);

/// The folder the phone gives the computer a backup in.
pub const FOLDER: &str = "skyward";

/// What goes between the threads at a time, and how many such wait at most:
/// 64 MiB.
const PIECE: usize = 4 << 20;
const PIECES: usize = 16;

/// The most of a backup that waits in memory to be sent.
pub const AHEAD: usize = PIECE * PIECES;

/// What a computer is waited for on, for it to take a backup or to serve
/// one: the WLAN, or the cable.
pub trait Line: Link + Send + 'static {
    /// How it is told of.
    const ON: &'static str;
    /// Whether a computer has to prove who it is, the screen allowing it:
    /// over the WLAN anyone may ask, and the cable is in the hands of who
    /// holds the phone.
    const GUARDED: bool;
    /// How many blocks of a file the computer serves are asked for ahead.
    const AHEAD: usize;
    /// Wait for a command to be run on the computer, for `wait` at most.
    fn wait_for_command(&mut self, wait: Duration);
    /// The command is under way.
    fn at_work(&mut self);
    /// Let the computer go, what comes next being a connection of its own.
    fn hang_up(&mut self);
}

impl Line for Network {
    const ON: &'static str = "the WLAN";
    const GUARDED: bool = true;
    const AHEAD: usize = adb::NETWORK_AHEAD;
    fn wait_for_command(&mut self, wait: Duration) {
        Network::wait_for_command(self, wait);
    }
    fn at_work(&mut self) {
        Network::at_work(self);
    }
    fn hang_up(&mut self) {
        Network::hang_up(self);
    }
}

impl Line for Cable {
    const ON: &'static str = "the cable";
    const GUARDED: bool = false;
    const AHEAD: usize = adb::AHEAD;
    fn wait_for_command(&mut self, wait: Duration) {
        Cable::wait_for_command(self, wait);
    }
    fn at_work(&mut self) {
        Cable::at_work(self);
    }
    fn hang_up(&mut self) {
        Cable::hang_up(self);
    }
}

/// Who is let in to take a backup or to serve one: over the WLAN, only a
/// computer whose key the screen allowed since the recovery started, or
/// allows now.
#[derive(Clone)]
pub struct Door {
    /// What the phone says it is.
    banner: Vec<u8>,
    /// Whether the waiting is to end.
    stopped: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Tells the screen a computer asks to be let in, by its key's
    /// fingerprint and name; `answers` is what the screen says.
    asked: Arc<dyn Fn(String, String) + Send + Sync>,
    answers: Arc<Mutex<Receiver<bool>>>,
    /// Where the phone's address went, from where it listens, if the
    /// network gave it another ([`Network::following`]).
    moves: Option<Arc<dyn Fn(SocketAddr) -> Option<SocketAddr> + Send + Sync>>,
}

impl Door {
    pub fn new(
        banner: Vec<u8>,
        stopped: impl Fn() -> bool + Send + Sync + 'static,
        asked: impl Fn(String, String) + Send + Sync + 'static,
        answers: Receiver<bool>,
    ) -> Door {
        Door { banner, stopped: Arc::new(stopped), asked: Arc::new(asked), answers: Arc::new(Mutex::new(answers)), moves: None }
    }

    /// Listen where `moves` says the phone's address went: the WLAN joined
    /// again, as after it dropped while a computer was waited for, may give
    /// the phone another.
    pub fn following(mut self, moves: impl Fn(SocketAddr) -> Option<SocketAddr> + Send + Sync + 'static) -> Door {
        self.moves = Some(Arc::new(moves));
        self
    }

    /// Listen at `at` for a computer, and for a command to be run on it.
    pub fn listen(&self, at: SocketAddr) -> io::Result<Connection<Network>> {
        let stopped = self.stopped.clone();
        let mut net = Network::listen(at, WAIT, move || stopped())?;
        if let Some(moves) = self.moves.clone() {
            net = net.following(Box::new(move |at| moves(at)));
        }
        net.wait_for_command(WAIT);
        Ok(self.connect(net))
    }

    /// Offer adb on the phone's USB port, for a command to be run on the
    /// computer at the other end of the cable.
    pub fn plug(&self) -> Result<Connection<Cable>> {
        let stopped = self.stopped.clone();
        Ok(self.connect(Cable::open(WAIT, move || stopped())?))
    }

    /// The connection of a computer that comes on `line`.
    pub fn connect<L: Line>(&self, line: L) -> Connection<L> {
        let conn = Connection::new(line, self.banner.clone());
        if L::GUARDED { conn.guarded(self.gate()) } else { conn }
    }

    fn gate(&self) -> Gate {
        let (door, started) = (self.clone(), Instant::now());
        Gate::new(net::allowed(), move |key| {
            let _ = skyward_sys::kmsg(&format!("backup: a computer asks to be let in with key {}", key.fingerprint()));
            let Ok(answers) = door.answers.lock() else { return false };
            // An answer to a computer that asked before is none to this one.
            while answers.try_recv().is_ok() {}
            (door.asked)(key.fingerprint(), key.name.clone());
            let allow = net::answer(&answers, &*door.stopped, started + WAIT);
            let _ = skyward_sys::kmsg(&format!("backup: key {} {}", key.fingerprint(), if allow { "allowed" } else { "refused" }));
            allow
        })
    }

    /// Wait for the computer to serve a file with `adb sideload`.
    pub fn offered<L: Line>(&self, conn: &mut Connection<L>) -> Result<Offer, adb::Error> {
        conn.try_asking(L::AHEAD, false);
        let offer = conn.accept();
        keep_allowed(conn);
        let offer = offer?;
        conn.link_mut().at_work();
        Ok(offer)
    }

    /// Has the computer serve a file again once it went away: waits for it
    /// for [`WAIT`], and where `go_on` says so, as it does once the phone
    /// is being written, for however long it takes. `away` is told as the
    /// computer is waited for, and as it is back.
    pub fn again<L: Line>(self, go_on: impl Fn() -> bool + Send + 'static, away: impl Fn(bool) + Send + 'static) -> Again<L> {
        Box::new(move |mut line| loop {
            away(true);
            // The computer comes back on a connection of its own.
            line.hang_up();
            line.wait_for_command(WAIT);
            let mut conn = self.connect(line);
            match self.offered(&mut conn) {
                Ok(offer) => {
                    away(false);
                    return Ok((conn, offer));
                }
                Err(adb::Error::Interrupted) => return Err(ErrorKind::Interrupted.into()),
                Err(e) if !go_on() => return Err(io::Error::new(ErrorKind::ConnectionAborted, format!("the computer went away, and did not come back: {e}"))),
                Err(e) => {
                    let _ = skyward_sys::kmsg(&format!("backup: still waiting for the computer: {e}"));
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            line = conn.into_link();
        })
    }
}

/// Keep the computers let in on `conn` as let in until the recovery ends.
fn keep_allowed<L: Line>(conn: &Connection<L>) {
    if let Some(gate) = conn.gate() {
        net::allow(&gate.allowed);
    }
}

/// Where a backup being made goes, a piece at a time, to the thread that
/// sends it: [`Sent::end`] says it is whole. Dropped without, it was not,
/// and the computer is told so.
pub struct Sent {
    to: SyncSender<Vec<u8>>,
}

impl Write for Sent {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for piece in buf.chunks(PIECE) {
            self.to.send(piece.to_vec()).map_err(|_| io::Error::new(ErrorKind::BrokenPipe, "the computer went away"))?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Sent {
    /// All of the backup is made.
    pub fn end(self) -> io::Result<()> {
        self.to.send(Vec::new()).map_err(|_| io::Error::new(ErrorKind::BrokenPipe, "the computer went away"))
    }
}

/// The backup as it comes from the thread that makes it.
struct Coming {
    from: Receiver<Vec<u8>>,
    piece: Vec<u8>,
    at: usize,
    ended: bool,
}

impl Read for Coming {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.at == self.piece.len() {
            if self.ended {
                return Ok(0);
            }
            match self.from.recv() {
                Ok(piece) if piece.is_empty() => self.ended = true,
                Ok(piece) => (self.piece, self.at) = (piece, 0),
                Err(_) => return Err(io::Error::other("the backup stopped before its end")),
            }
        }
        let n = buf.len().min(self.piece.len() - self.at);
        buf[..n].copy_from_slice(&self.piece[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// A pair of ends between the thread that makes a backup and the one that
/// sends it.
fn between() -> (Sent, Coming) {
    let (to, from) = mpsc::sync_channel(PIECES);
    (Sent { to }, Coming { from, piece: Vec::new(), at: 0, ended: false })
}

/// The folder the computer takes: one file, the backup, made once, as the
/// computer asks for it.
struct Taking {
    file: String,
    made: u32,
    /// Where the end that makes the backup goes once the computer asks for
    /// it: none once it has.
    asked: Option<SyncSender<Sent>>,
    taken: bool,
}

impl Folder for Taking {
    fn name(&self) -> String {
        FOLDER.into()
    }

    fn files(&self) -> Vec<String> {
        vec![self.file.clone()]
    }

    fn made(&self) -> u32 {
        self.made
    }

    fn open(&mut self, _: &str) -> io::Result<Box<dyn Read + '_>> {
        let asked = self.asked.take().ok_or_else(|| io::Error::other("the backup is made as it is sent, once: start it again on the phone"))?;
        let (sent, coming) = between();
        asked.send(sent).map_err(|_| io::Error::other("the backup is no longer being made"))?;
        Ok(Box::new(coming))
    }

    fn taken(&mut self, _: &str) {
        self.taken = true;
    }
}

/// Serve the computer on `conn` the backup, as the file `file` in
/// [`FOLDER`] made at `made` in Unix seconds, until it has taken all of it.
/// The end the backup is made into goes to `asked` once the computer asks
/// for it. An error is the computer going away, the backup not being made
/// to its end, or the waiting being stopped.
pub fn serve_backup<L: Line>(conn: &mut Connection<L>, file: &str, made: u32, asked: SyncSender<Sent>) -> Result<()> {
    let mut taking = Taking { file: file.into(), made, asked: Some(asked), taken: false };
    loop {
        let (service, opened) = conn.accept_service().map_err(|e| anyhow!(e).context(format!("wait for adb pull on {}", L::ON)))?;
        keep_allowed(conn);
        if service != Service::Sync {
            let _ = skyward_sys::kmsg(&format!("backup: refused {service:?}"));
            conn.refuse(opened)?;
            continue;
        }
        conn.take_talking(opened)?;
        conn.link_mut().at_work();
        let ended = pull::serve(conn, &mut taking);
        conn.link_mut().wait_for_command(WAIT);
        match ended {
            // One that went before it asked for the backup may come back.
            Err(e) if taking.asked.is_some() && !matches!(e, adb::Error::Interrupted) => {
                let _ = skyward_sys::kmsg(&format!("backup: the computer went before it asked for the backup: {e}"));
            }
            Err(e) => return Err(anyhow!(e).context("the computer went away before it took all of the backup")),
            Ok(Err(e)) => return Err(anyhow!(e).context("the backup was not sent whole")),
            Ok(Ok(())) if taking.taken => return Ok(()),
            // The computer only looked, or took nothing yet.
            Ok(Ok(())) => {}
        }
    }
}

/// Wait for the computer to ask for the backup: the end to make it into.
/// Gives none where waiting was stopped; an error where serving ended
/// first.
pub fn asked(asked: &Receiver<Sent>, stopped: &dyn Fn() -> bool) -> Result<Option<Sent>> {
    loop {
        if stopped() {
            return Ok(None);
        }
        match asked.recv_timeout(Duration::from_millis(200)) {
            Ok(sent) => return Ok(Some(sent)),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(anyhow!("the computer did not ask for the backup")).context("serve adb pull"),
        }
    }
}

/// The ends between the thread that asks and the one that serves.
pub fn asking() -> (SyncSender<Sent>, Receiver<Sent>) {
    mpsc::sync_channel(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adb::{Header, Packet, HEADER_LEN};
    use crate::cable::tests::Wire;
    use std::collections::VecDeque;
    use std::thread;

    fn bytes(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8 ^ (i / 4099) as u8).collect()
    }

    /// The computer's adb over the cable, as much of it as is tried here.
    struct Host {
        link: crate::cable::tests::Computer,
    }

    impl Host {
        const MINE: u32 = 7;

        fn say(&mut self, p: Packet) -> io::Result<()> {
            self.link.write_all(&p.header(adb::VERSION))?;
            self.link.write_all(&p.payload)
        }

        fn hear(&mut self) -> io::Result<(Header, Vec<u8>)> {
            let mut head = [0u8; HEADER_LEN];
            self.link.read_exact(&mut head)?;
            let head = Header::parse(&head).unwrap();
            let mut said = vec![0u8; head.len as usize];
            self.link.read_exact(&mut said)?;
            Ok((head, said))
        }

        /// Connect to the phone found on `wire` after its port's `turn`, and
        /// open `service` there: gives the phone's end of the stream.
        fn open(wire: &Arc<Wire>, turn: usize, service: &str) -> io::Result<(Host, u32)> {
            let mut host = Host { link: wire.connect(turn) };
            host.say(Packet::new(adb::CNXN, adb::VERSION, 1 << 20, b"host::".to_vec()))?;
            let (head, banner) = host.hear()?;
            assert_eq!(head.command, adb::CNXN, "no key is asked for on the cable");
            assert!(banner.starts_with(b"recovery::"), "{}", String::from_utf8_lossy(&banner));
            host.say(Packet::new(adb::OPEN, Host::MINE, 0, format!("{service}\0").into_bytes()))?;
            let (head, _) = host.hear()?;
            assert_eq!(head.command, adb::OKAY);
            Ok((host, head.arg0))
        }

        /// `adb pull` of `path`, until `most` bytes of it have come.
        fn pull(&mut self, phone: u32, path: &str, most: usize) -> io::Result<Vec<u8>> {
            let mut ask = b"RECV".to_vec();
            ask.extend((path.len() as u32).to_le_bytes());
            ask.extend(path.bytes());
            self.say(Packet::new(adb::WRTE, Host::MINE, phone, ask))?;
            let (mut said, mut file) = (Vec::new(), Vec::new());
            loop {
                let (head, data) = self.hear()?;
                if head.command != adb::WRTE {
                    continue;
                }
                self.say(Packet::new(adb::OKAY, Host::MINE, phone, []))?;
                said.extend(data);
                while said.len() >= 8 {
                    let len = u32::from_le_bytes(said[4..8].try_into().unwrap()) as usize;
                    match &said[..4] {
                        b"DONE" => {
                            self.say(Packet::new(adb::WRTE, Host::MINE, phone, b"QUIT\0\0\0\0".to_vec()))?;
                            return Ok(file);
                        }
                        b"DATA" if said.len() >= 8 + len => {
                            file.extend_from_slice(&said[8..8 + len]);
                            said.drain(..8 + len);
                        }
                        b"DATA" => break,
                        _ => return Err(io::Error::other(String::from_utf8_lossy(&said[8..]).into_owned())),
                    }
                }
                if file.len() >= most {
                    return Ok(file);
                }
            }
        }

        /// `adb sideload` of `file`, until the phone says it is done, which
        /// it gives as it was told, or `most` blocks have gone.
        fn serve(&mut self, phone: u32, file: &[u8], most: usize) -> io::Result<Vec<u8>> {
            let (mut asked, mut sending, mut sent) = (VecDeque::new(), false, 0);
            loop {
                if !sending && let Some(index) = asked.pop_front() {
                    if sent == most {
                        return Ok(Vec::new());
                    }
                    let from: usize = index * BLOCK;
                    self.say(Packet::new(adb::WRTE, Host::MINE, phone, file[from..(from + BLOCK).min(file.len())].to_vec()))?;
                    (sending, sent) = (true, sent + 1);
                }
                let (head, said) = self.hear()?;
                match head.command {
                    adb::OKAY => sending = false,
                    adb::WRTE => {
                        self.say(Packet::new(adb::OKAY, Host::MINE, phone, []))?;
                        if said == adb::DONE || said == adb::FAILED {
                            return Ok(said);
                        }
                        asked.extend(said.chunks(8).map(|n| std::str::from_utf8(n).unwrap().parse::<usize>().unwrap()));
                    }
                    _ => {}
                }
            }
        }
    }

    const BLOCK: usize = 65536;
    const LONG: Duration = Duration::from_secs(20);

    fn unguarded() -> Door {
        let (_, answers) = mpsc::channel();
        Door::new(b"recovery::ro.product.name=r8q;".to_vec(), || false, |_, _| panic!("no computer asks on the cable"), answers)
    }

    #[test]
    fn over_the_cable_a_computer_that_looked_and_went_takes_the_whole_backup_when_it_comes_back() {
        let wire = Wire::plugged();
        let mut conn = unguarded().connect(wire.cable(LONG, LONG, || false));
        let held = bytes(5 * PIECE + 12_345);
        let path = format!("{FOLDER}/a.tar");
        let computer = {
            let wire = wire.clone();
            thread::spawn(move || {
                // Connected, and its adb started over before it asked.
                drop(Host::open(&wire, 0, "sync:").unwrap());
                let (mut host, phone) = Host::open(&wire, 0, "sync:").unwrap();
                host.pull(phone, &path, usize::MAX).unwrap()
            })
        };
        let (asked, asks) = asking();
        let server = thread::spawn(move || serve_backup(&mut conn, "a.tar", 1, asked));
        let mut sent = super::asked(&asks, &|| false).unwrap().unwrap();
        sent.write_all(&held).unwrap();
        sent.end().unwrap();
        server.join().unwrap().unwrap();
        assert!(computer.join().unwrap() == held);
    }

    #[test]
    fn over_the_cable_a_computer_that_stops_in_the_middle_leaves_no_backup_taken_to_be_whole() {
        let wire = Wire::plugged();
        let mut conn = unguarded().connect(wire.cable(LONG, Duration::from_millis(300), || false));
        let path = format!("{FOLDER}/a.tar");
        let computer = {
            let wire = wire.clone();
            thread::spawn(move || {
                let (mut host, phone) = Host::open(&wire, 0, "sync:").unwrap();
                host.pull(phone, &path, 10 * BLOCK).unwrap();
                host
            })
        };
        let (asked, asks) = asking();
        let server = thread::spawn(move || serve_backup(&mut conn, "a.tar", 1, asked));
        let mut sent = super::asked(&asks, &|| false).unwrap().unwrap();
        let piece = bytes(PIECE);
        let why = (0..PIECES * 4).find_map(|_| sent.write_all(&piece).err()).expect("the computer takes no more");
        assert_eq!(why.kind(), ErrorKind::BrokenPipe);
        let why = server.join().unwrap().unwrap_err();
        assert!(format!("{why:#}").contains("before it took all of the backup"), "{why:#}");
        drop(computer.join().unwrap());
        assert!(!wire.offered(), "the port is handed back");
    }

    #[test]
    fn over_the_cable_a_backup_is_read_on_from_where_it_was_whatever_ended_the_command() {
        let wire = Wire::plugged();
        let held = Arc::new(bytes(900 * BLOCK + 5));
        let door = unguarded();
        let mut conn = door.connect(wire.cable(LONG, Duration::from_millis(400), || false));
        let service = format!("sideload-host:{}:{BLOCK}", held.len());
        let computer = {
            let (wire, held) = (wire.clone(), held.clone());
            thread::spawn(move || {
                // Its adb starts over on the same cable, saying so in the
                // middle of what the phone waits for; it stops without a
                // word; the cable is pulled out and put back; and then it
                // stays.
                let (mut host, phone) = Host::open(&wire, 0, &service).unwrap();
                host.serve(phone, &held, 100).unwrap();
                host.say(Packet::new(adb::CNXN, adb::VERSION, 1 << 20, b"host::".to_vec())).unwrap();
                let (mut host, phone) = Host::open(&wire, host.link.turn(), &service).unwrap();
                host.serve(phone, &held, 200).unwrap();
                let (mut host, phone) = Host::open(&wire, host.link.turn(), &service).unwrap();
                host.serve(phone, &held, 150).unwrap();
                wire.plug(false);
                let pulled = host.link.turn();
                thread::sleep(Duration::from_millis(300));
                wire.plug(true);
                let (mut host, phone) = Host::open(&wire, pulled, &service).unwrap();
                host.serve(phone, &held, usize::MAX).unwrap()
            })
        };
        let offer = door.offered(&mut conn).unwrap();
        let went = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let times = went.clone();
        let again = door.again(|| true, move |away| {
            times.fetch_add(usize::from(away), std::sync::atomic::Ordering::SeqCst);
        });
        let mut served = crate::served::Served::open(conn, offer, Some(again)).unwrap();
        let mut back = Vec::new();
        served.read_to_end(&mut back).unwrap();
        assert!(back == *held);
        assert_eq!(went.load(std::sync::atomic::Ordering::SeqCst), 3);
        served.into_connection().unwrap().finish_with(adb::DONE).unwrap();
        assert_eq!(computer.join().unwrap(), adb::DONE);
    }

    #[test]
    fn what_is_made_comes_whole_and_ends_only_when_it_is_said_to() {
        let held = bytes(3 * PIECE + 17);
        let (mut sent, mut coming) = between();
        let made = held.clone();
        let maker = thread::spawn(move || {
            sent.write_all(&made[..10]).unwrap();
            sent.write_all(&made[10..]).unwrap();
            sent.end().unwrap();
        });
        let mut back = Vec::new();
        coming.read_to_end(&mut back).unwrap();
        maker.join().unwrap();
        assert!(back == held);
    }

    #[test]
    fn a_backup_that_stops_midway_is_no_end_of_it() {
        let (mut sent, mut coming) = between();
        sent.write_all(&bytes(1000)).unwrap();
        drop(sent);
        let mut back = Vec::new();
        let why = coming.read_to_end(&mut back).unwrap_err();
        assert_eq!(back.len(), 1000);
        assert!(why.to_string().contains("stopped before its end"), "{why}");
    }

    #[test]
    fn a_computer_that_goes_frees_the_thread_making_the_backup_however_far_ahead_it_is() {
        let (mut sent, coming) = between();
        let maker = thread::spawn(move || {
            // More than waits between them: the maker is held until the
            // sender goes.
            let piece = bytes(PIECE);
            for _ in 0..PIECES * 3 {
                if let Err(e) = sent.write_all(&piece) {
                    return e;
                }
            }
            panic!("all of it went to no one");
        });
        thread::sleep(Duration::from_millis(300));
        drop(coming);
        assert_eq!(maker.join().unwrap().kind(), ErrorKind::BrokenPipe);
    }

    #[test]
    fn the_backup_is_made_once_and_only_as_it_is_asked_for() {
        let (asked, asks) = asking();
        let mut taking = Taking { file: "2026-12-18_00-30-00.tar".into(), made: 1, asked: Some(asked), taken: false };
        assert_eq!((taking.name(), taking.files()), (FOLDER.to_string(), vec!["2026-12-18_00-30-00.tar".to_string()]));
        assert!(asks.try_recv().is_err(), "nothing is made before it is asked for");
        let mut coming = taking.open("2026-12-18_00-30-00.tar").unwrap();
        let mut sent = super::asked(&asks, &|| false).unwrap().unwrap();
        sent.write_all(b"tar").unwrap();
        sent.end().unwrap();
        let mut back = Vec::new();
        coming.read_to_end(&mut back).unwrap();
        assert_eq!(back, b"tar");
        drop(coming);
        assert!(taking.open("2026-12-18_00-30-00.tar").is_err(), "a second time");
        taking.taken("2026-12-18_00-30-00.tar");
        assert!(taking.taken);
        drop(taking);
        assert!(super::asked(&asks, &|| false).is_err(), "serving over, nothing more is asked");
        let (_asked, asks) = asking();
        assert!(super::asked(&asks, &|| true).unwrap().is_none(), "stopped");
    }
}
