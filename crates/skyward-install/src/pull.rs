//! Files a computer takes from the phone with `adb pull`: the phone's side
//! of adb's sync service, as much of it as that needs.
//!
//! The computer needs nothing but its own adb. It is given one folder,
//! whose files are made as they are sent, so none of them has to fit on the
//! phone, and their sizes are not known before: adb writes what comes until
//! it is told that is all. A file cut off ends adb with an error, and adb
//! asks for none after it, but on Windows it leaves what came of it behind
//! (seen with adb 37.0.1): whether a file is whole has to be told by the
//! file itself, or by one that comes after it.

use crate::adb::{Connection, Error, Link};
use std::io::{self, Read};

/// The requests of the sync service, and what answers them, by the four
/// letters that name each. These are its first version's, which every adb
/// speaks to a phone that offers no later one.
const STAT: &[u8; 4] = b"STAT";
const LIST: &[u8; 4] = b"LIST";
const RECV: &[u8; 4] = b"RECV";
const QUIT: &[u8; 4] = b"QUIT";
const DENT: &[u8; 4] = b"DENT";
const DATA: &[u8; 4] = b"DATA";
const DONE: &[u8; 4] = b"DONE";
const FAIL: &[u8; 4] = b"FAIL";

/// The most of a file one DATA holds.
const DATA_MOST: usize = 64 * 1024;

/// The longest path the computer may ask for, as adbd has it.
const PATH_MOST: usize = 1024;

/// What a folder and a file are to the computer: read-only.
const FOLDER_MODE: u32 = 0o040_555;
const FILE_MODE: u32 = 0o100_444;

/// The folder a computer takes, and the files in it.
pub trait Folder {
    /// Its name, which `adb pull` asks for and the computer keeps it by.
    fn name(&self) -> String;

    /// The files in it, by name, in the order a computer taking the folder
    /// takes them.
    fn files(&self) -> Vec<String>;

    /// When they were made, in Unix seconds.
    fn made(&self) -> u32;

    /// What the file `name` holds, from its start: made afresh each time it
    /// is asked for. Reading fails where it cannot be made, which the
    /// computer is told, and deletes what it has of it.
    fn open(&mut self, name: &str) -> io::Result<Box<dyn Read + '_>>;

    /// The computer took all of the file `name`, as far as the phone can
    /// tell: it asked for the next one, or took its leave.
    fn taken(&mut self, name: &str);
}

/// What a path names.
#[derive(Debug, PartialEq, Eq)]
enum Named {
    Folder,
    File(String),
    Nothing,
}

/// What `path`, as the computer gave it, names of `folder`: the folder by
/// its name, from the top or not, and each file in it.
fn named(path: &str, folder: &dyn Folder) -> Named {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    match parts.as_slice() {
        [top] if *top == folder.name() => Named::Folder,
        [top, file] if *top == folder.name() && folder.files().iter().any(|f| f == file) => Named::File(file.to_string()),
        _ => Named::Nothing,
    }
}

fn words(id: &[u8; 4], numbers: &[u32]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend(numbers.iter().flat_map(|n| n.to_le_bytes()));
    out
}

/// What tells the computer that what it asked for did not go well, and why.
fn failed(why: &str) -> Vec<u8> {
    let mut out = words(FAIL, &[why.len() as u32]);
    out.extend_from_slice(why.as_bytes());
    out
}

/// Serve the computer `folder` on the stream it opened for the sync
/// service, taken with [`Connection::take_talking`], until it takes its
/// leave. An error is the computer's going away
/// or the waiting being stopped; a file that could not be made is told to
/// the computer, and its reason given back once the computer has left.
pub fn serve<L: Link>(conn: &mut Connection<L>, folder: &mut dyn Folder) -> Result<io::Result<()>, Error> {
    // A file all of which was sent is taken once the computer says anything
    // more: it does only once it has written it.
    let mut sent: Option<String> = None;
    let mut went_wrong = Ok(());
    loop {
        let request: [u8; 8] = conn.read_stream(8)?.try_into().expect("as long as asked for");
        let id: &[u8; 4] = request[..4].try_into().expect("four of eight bytes");
        let len = u32::from_le_bytes(request[4..].try_into().expect("four of eight bytes")) as usize;
        if let Some(name) = sent.take() {
            folder.taken(&name);
        }
        if id == QUIT {
            conn.end()?;
            return Ok(went_wrong);
        }
        if len > PATH_MOST {
            return Err(Error::Protocol(format!("a path of {len} bytes")));
        }
        let path = String::from_utf8_lossy(&conn.read_stream(len)?).into_owned();
        let what = named(&path, folder);
        match id {
            STAT => {
                let mode = match &what {
                    Named::Folder => FOLDER_MODE,
                    Named::File(_) => FILE_MODE,
                    // Nothing but zeros is nothing there.
                    Named::Nothing => 0,
                };
                let made = if mode == 0 { 0 } else { folder.made() };
                conn.write_stream(&words(STAT, &[mode, 0, made]))?;
            }
            LIST => {
                let mut out = Vec::new();
                if what == Named::Folder {
                    for name in folder.files() {
                        out.extend(words(DENT, &[FILE_MODE, 0, folder.made(), name.len() as u32]));
                        out.extend_from_slice(name.as_bytes());
                    }
                }
                out.extend(words(DONE, &[0; 4]));
                conn.write_stream(&out)?;
            }
            RECV => match what {
                Named::File(name) => match send(conn, &mut folder.open(&name))? {
                    Ok(()) => sent = Some(name),
                    Err(e) => went_wrong = Err(e),
                },
                _ => conn.write_stream(&failed("No such file"))?,
            },
            _ => {
                // What is not served, such as a file pushed to the phone,
                // ends the stream: what follows the request is not known.
                conn.write_stream(&failed("only adb pull is served"))?;
                conn.end()?;
                return Ok(went_wrong);
            }
        }
    }
}

/// Send the computer what `from` holds, as many DATA in a write as the
/// computer takes at once: it answers each write before the next, and over a
/// network the answer is long in coming.
fn send<L: Link>(conn: &mut Connection<L>, from: &mut io::Result<Box<dyn Read + '_>>) -> Result<io::Result<()>, Error> {
    let from = match from {
        Ok(from) => from,
        Err(e) => {
            conn.write_stream(&failed(&e.to_string()))?;
            return Ok(Err(io::Error::new(e.kind(), e.to_string())));
        }
    };
    let most = (conn.payload() / (8 + DATA_MOST)).max(1);
    let chunk = DATA_MOST.min(conn.payload() - 8);
    let mut out = Vec::with_capacity(most * (8 + chunk));
    loop {
        let at = out.len();
        out.extend(words(DATA, &[0]));
        out.resize(at + 8 + chunk, 0);
        let n = match fill(from, &mut out[at + 8..]) {
            Ok(n) => n,
            Err(e) => {
                conn.write_stream(&failed(&e.to_string()))?;
                return Ok(Err(e));
            }
        };
        out[at + 4..at + 8].copy_from_slice(&(n as u32).to_le_bytes());
        out.truncate(if n == 0 { at } else { at + 8 + n });
        let ends = n < chunk;
        if ends {
            out.extend(words(DONE, &[0]));
        }
        if ends || out.len() + 8 + chunk > conn.payload() {
            for part in out.chunks(conn.payload()) {
                conn.write_stream(part)?;
            }
            out.clear();
        }
        if ends {
            return Ok(Ok(()));
        }
    }
}

/// Read into `buf` until it is full or there is no more.
fn fill(from: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        match from.read(&mut buf[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adb::{self, banner, Gate, Header, Packet, Service, CLSE, CNXN, HEADER_LEN, OKAY, OPEN, WRTE};
    use crate::net::Network;
    use std::io::Write;
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};
    use std::thread;
    use std::time::Duration;

    /// The computer's adb, taking files: what it says and hears on the one
    /// stream it opens, each write of either answered before the next.
    struct Computer {
        link: TcpStream,
        phone: u32,
        heard: Vec<u8>,
        /// The largest write that came.
        largest: usize,
    }

    const MINE: u32 = 77;

    impl Computer {
        fn connect(at: SocketAddr, payload: u32) -> Computer {
            let mut c = Computer { link: TcpStream::connect(at).unwrap(), phone: 0, heard: Vec::new(), largest: 0 };
            c.send(Packet::new(CNXN, adb::VERSION, payload, b"host::features=shell_v2,stat_v2".to_vec()));
            let (head, said) = c.packet();
            assert_eq!((head.command, head.arg1), (CNXN, adb::MAX_PAYLOAD));
            assert!(said.starts_with(b"recovery::"), "{}", String::from_utf8_lossy(&said));
            c.send(Packet::new(OPEN, MINE, 0, b"sync:\0".to_vec()));
            let (head, _) = c.packet();
            assert_eq!((head.command, head.arg1), (OKAY, MINE));
            c.phone = head.arg0;
            c
        }

        fn send(&mut self, packet: Packet) {
            self.link.write_all(&packet.header(adb::VERSION)).unwrap();
            self.link.write_all(&packet.payload).unwrap();
        }

        fn packet(&mut self) -> (Header, Vec<u8>) {
            let mut head = [0u8; HEADER_LEN];
            self.link.read_exact(&mut head).unwrap();
            let head = Header::parse(&head).unwrap();
            let mut said = vec![0u8; head.len as usize];
            self.link.read_exact(&mut said).unwrap();
            (head, said)
        }

        /// Ask for `id` of `path`, in one write or in two.
        fn ask(&mut self, id: &[u8; 4], path: &str, in_two: bool) {
            let mut said = words(id, &[path.len() as u32]);
            said.extend_from_slice(path.as_bytes());
            let parts = if in_two { vec![said[..6].to_vec(), said[6..].to_vec()] } else { vec![said] };
            for part in parts {
                self.send(Packet::new(WRTE, MINE, self.phone, part));
                let (head, _) = self.packet();
                assert_eq!(head.command, OKAY, "the phone takes what is asked");
            }
        }

        fn hear(&mut self, len: usize) -> Vec<u8> {
            while self.heard.len() < len {
                let (head, said) = self.packet();
                assert_eq!(head.command, WRTE);
                self.largest = self.largest.max(said.len());
                self.heard.extend(said);
                self.send(Packet::new(OKAY, MINE, self.phone, []));
            }
            self.heard.drain(..len).collect()
        }

        fn number(&mut self) -> usize {
            u32::from_le_bytes(self.hear(4).try_into().unwrap()) as usize
        }

        fn stat(&mut self, path: &str) -> (usize, usize, usize) {
            self.ask(STAT, path, false);
            assert_eq!(self.hear(4), STAT);
            (self.number(), self.number(), self.number())
        }

        fn list(&mut self, path: &str) -> Vec<String> {
            self.ask(LIST, path, true);
            let mut names = Vec::new();
            loop {
                let id = self.hear(4);
                let [_, _, _, len] = [self.number(), self.number(), self.number(), self.number()];
                if id == DONE {
                    return names;
                }
                assert_eq!(id, DENT);
                names.push(String::from_utf8(self.hear(len)).unwrap());
            }
        }

        fn take(&mut self, path: &str) -> Result<Vec<u8>, String> {
            self.ask(RECV, path, false);
            let mut held = Vec::new();
            loop {
                let (id, len) = (self.hear(4), self.number());
                match id.as_slice() {
                    b"DATA" => {
                        assert!(len <= DATA_MOST, "adb takes no more in one DATA");
                        held.extend(self.hear(len));
                    }
                    b"DONE" => return Ok(held),
                    b"FAIL" => return Err(String::from_utf8(self.hear(len)).unwrap()),
                    other => panic!("{other:?}"),
                }
            }
        }

        fn leave(mut self) {
            self.send(Packet::new(WRTE, MINE, self.phone, words(QUIT, &[0])));
            let commands = [self.packet().0.command, self.packet().0.command];
            assert_eq!(commands, [OKAY, CLSE]);
        }
    }

    /// Two files, the first of so many bytes, and one that cannot be made.
    struct Two {
        bytes: usize,
        opened: Vec<String>,
        taken: Vec<String>,
    }

    fn held(bytes: usize) -> Vec<u8> {
        (0..bytes).map(|i| (i % 251) as u8 ^ (i / 65_000) as u8).collect()
    }

    struct Breaks(usize);

    impl Read for Breaks {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.min(buf.len());
            self.0 -= n;
            if n == 0 { Err(io::Error::other("the storage failed")) } else { Ok(n) }
        }
    }

    impl Folder for Two {
        fn name(&self) -> String {
            "backup".into()
        }
        fn files(&self) -> Vec<String> {
            vec!["one.tar".into(), "broken.tar".into(), "two".into()]
        }
        fn made(&self) -> u32 {
            1_766_000_000
        }
        fn open(&mut self, name: &str) -> io::Result<Box<dyn Read + '_>> {
            self.opened.push(name.into());
            Ok(match name {
                "one.tar" => Box::new(io::Cursor::new(held(self.bytes))),
                "broken.tar" => Box::new(Breaks(200_000)),
                _ => Box::new(&b""[..]),
            })
        }
        fn taken(&mut self, name: &str) {
            self.taken.push(name.into());
        }
    }

    /// Serve a folder whose first file is of `bytes` to the computer
    /// `does` it as; gives how serving it ended, and the folder.
    fn served(bytes: usize, does: impl FnOnce(SocketAddr) + Send + 'static) -> (Result<io::Result<()>, Error>, Two) {
        let net = Network::listen((Ipv4Addr::LOCALHOST, 0).into(), Duration::from_secs(10), || false).unwrap();
        let at = net.address().unwrap();
        let computer = thread::spawn(move || does(at));
        let mut conn = Connection::new(net, banner(adb::RECOVERY, "r8q", "SM-G780G", "r8q"));
        let mut two = Two { bytes, opened: Vec::new(), taken: Vec::new() };
        let (service, opened) = conn.accept_service().unwrap();
        assert_eq!(service, Service::Sync);
        conn.take_talking(opened).unwrap();
        let ended = serve(&mut conn, &mut two);
        computer.join().unwrap();
        (ended, two)
    }

    #[test]
    fn a_folder_is_listed_and_its_files_taken_whole_whatever_the_computer_takes_at_once() {
        for (payload, bytes) in [(4096, 300_001), (256 << 10, 3 << 20), (1 << 20, (5 << 20) + 17), (1 << 20, DATA_MOST * 15), (1 << 20, 0), (u32::MAX, 100)] {
            let (ended, two) = served(bytes, move |at| {
                let mut c = Computer::connect(at, payload);
                assert_eq!(c.stat("backup").0, FOLDER_MODE as usize);
                assert_eq!(c.stat("/backup/one.tar"), (FILE_MODE as usize, 0, 1_766_000_000), "a size it cannot know is none");
                assert_eq!(c.stat("/sdcard"), (0, 0, 0), "nothing else is there");
                assert_eq!(c.list("backup/"), ["one.tar", "broken.tar", "two"]);
                assert!(c.take("backup//one.tar").unwrap() == held(bytes), "{bytes} bytes");
                assert_eq!(c.take("backup/two").unwrap(), b"");
                let most = (payload as usize).min(1 << 20);
                assert!(c.largest <= most, "no more than the computer takes: {}", c.largest);
                assert!(bytes < 3 << 20 || c.largest > most / 2, "and as much as it does: {}", c.largest);
                c.leave();
            });
            ended.unwrap().unwrap();
            assert_eq!((two.opened.as_slice(), two.taken.as_slice()), (&["one.tar".to_string(), "two".into()][..], &["one.tar".to_string(), "two".into()][..]));
        }
    }

    #[test]
    fn a_file_that_cannot_be_made_is_told_to_the_computer_and_is_not_taken() {
        let (ended, two) = served(10, |at| {
            let mut c = Computer::connect(at, 1 << 20);
            assert_eq!(c.take("backup/broken.tar").unwrap_err(), "the storage failed");
            assert_eq!(c.take("backup/none").unwrap_err(), "No such file");
            assert_eq!(c.take("backup").unwrap_err(), "No such file");
            c.leave();
        });
        assert_eq!(ended.unwrap().unwrap_err().to_string(), "the storage failed");
        assert!(two.taken.is_empty());
        // Nothing is taken in, such as with adb push.
        let (ended, _) = served(10, |at| {
            let mut c = Computer::connect(at, 1 << 20);
            c.ask(b"SEND", "/sdcard/x,33188", false);
            assert_eq!((c.hear(4), c.number()), (FAIL.to_vec(), "only adb pull is served".len()));
        });
        ended.unwrap().unwrap();
    }

    #[test]
    fn a_computer_that_goes_before_it_has_all_has_not_taken_it() {
        let (ended, two) = served(8 << 20, |at| {
            let mut c = Computer::connect(at, 1 << 20);
            c.ask(RECV, "backup/one.tar", false);
            c.hear(3 << 20);
        });
        assert!(ended.is_err());
        assert_eq!((two.opened, two.taken), (vec!["one.tar".to_string()], Vec::new()));
        // All of it sent, and the computer gone before it said anything
        // more, is not known to be taken.
        let (ended, two) = served(1000, |at| {
            let mut c = Computer::connect(at, 1 << 20);
            c.take("backup/one.tar").unwrap();
        });
        assert!(ended.is_err());
        assert!(two.taken.is_empty());
    }

    #[test]
    fn a_stream_that_talks_hears_nothing_meant_for_another() {
        // A gate that lets no one in serves no one a folder.
        let net = Network::listen((Ipv4Addr::LOCALHOST, 0).into(), Duration::from_millis(400), || false).unwrap();
        let at = net.address().unwrap();
        let computer = thread::spawn(move || {
            let mut link = TcpStream::connect(at).unwrap();
            let open = Packet::new(OPEN, MINE, 0, b"sync:\0".to_vec());
            link.write_all(&open.header(adb::VERSION)).unwrap();
            link.write_all(&open.payload).unwrap();
            let mut head = [0u8; HEADER_LEN];
            link.read_exact(&mut head).unwrap();
            assert_eq!(Header::parse(&head).unwrap().command, CLSE, "refused, as it has not proved who it is");
        });
        let mut conn = Connection::new(net, banner(adb::RECOVERY, "r8q", "SM-G780G", "r8q")).guarded(Gate::new(Vec::new(), |_| false));
        assert!(conn.accept_service().is_err());
        computer.join().unwrap();
    }
}
