//! A backup a computer keeps, over the WLAN: the phone listens as it does
//! for `adb sideload`, lets in only a computer whose key the screen allows,
//! and gives the backup to `adb pull` as one file, made as it is sent. The
//! same file goes back with `adb sideload`, read where it lies
//! ([`crate::served`]).
//!
//! The backup is made on one thread and sent on another: what is made goes
//! between them a piece at a time, so that no more than [`AHEAD`] waits in
//! memory, and neither side ever takes the other's stopping for the end of
//! the backup.

use crate::adb::{self, Connection, Gate, Offer, Service};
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

/// Who is let in to take a backup or to serve one: only a computer whose
/// key the screen allowed since the recovery started, or allows now.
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
        Ok(self.guard(net))
    }

    fn guard(&self, net: Network) -> Connection<Network> {
        let (door, started) = (self.clone(), Instant::now());
        let gate = Gate::new(net::allowed(), move |key| {
            let _ = skyward_sys::kmsg(&format!("backup: a computer asks to be let in with key {}", key.fingerprint()));
            let Ok(answers) = door.answers.lock() else { return false };
            // An answer to a computer that asked before is none to this one.
            while answers.try_recv().is_ok() {}
            (door.asked)(key.fingerprint(), key.name.clone());
            let allow = net::answer(&answers, &*door.stopped, started + WAIT);
            let _ = skyward_sys::kmsg(&format!("backup: key {} {}", key.fingerprint(), if allow { "allowed" } else { "refused" }));
            allow
        });
        Connection::new(net, self.banner.clone()).guarded(gate)
    }

    /// Wait for the computer to serve a file with `adb sideload`.
    pub fn offered(&self, conn: &mut Connection<Network>) -> Result<Offer, adb::Error> {
        conn.try_asking(adb::NETWORK_AHEAD, false);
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
    pub fn again(self, go_on: impl Fn() -> bool + Send + 'static, away: impl Fn(bool) + Send + 'static) -> Again<Network> {
        Box::new(move |mut net| loop {
            away(true);
            // The computer comes back on a connection of its own.
            net.hang_up();
            net.wait_for_command(WAIT);
            let mut conn = self.guard(net);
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
            net = conn.into_link();
        })
    }
}

/// Keep the computers let in on `conn` as let in until the recovery ends.
fn keep_allowed(conn: &Connection<Network>) {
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
pub fn serve_backup(conn: &mut Connection<Network>, file: &str, made: u32, asked: SyncSender<Sent>) -> Result<()> {
    let mut taking = Taking { file: file.into(), made, asked: Some(asked), taken: false };
    loop {
        let (service, opened) = conn.accept_service().map_err(|e| anyhow!(e).context("wait for adb pull on the WLAN"))?;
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
    use std::thread;

    fn bytes(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8 ^ (i / 4099) as u8).collect()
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
