//! A file the computer serves with `adb sideload`, read as a file is, from
//! anywhere in it: a backup a computer keeps is read where it lies, with
//! nothing on the computer but its own adb.
//!
//! The computer may go away in the middle: the WLAN drops, the computer
//! sleeps, `adb sideload` is stopped. Work that has begun writing the phone
//! cannot stop there, so a read then waits for the computer to serve the
//! same file again, and goes on from the byte it was at.

use crate::adb::{Connection, Link, Offer, FAILED};
use crate::fuse::Source;
use crate::pump::Pumped;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};

/// How many blocks read one after another tell that the file is read in
/// order from there on, and are worth reading ahead of: one who looks for
/// where something lies reads a block here and a block there.
const IN_ORDER: u32 = 4;

/// How many blocks are taken in ahead then: 32 MiB in blocks of 64 KiB,
/// for the link to go on while what reads the file writes the storage.
const AHEAD: usize = 512;

/// Has the computer serve a file again, once it went away: gives the
/// connection it came back on, with what it offers. An error ends the
/// reading.
pub type Again<L> = Box<dyn FnMut(L) -> io::Result<(Connection<L>, Offer)> + Send>;

enum Way<L: Link + Send + 'static> {
    /// A block is asked for as it is read.
    Asked(Connection<L>),
    /// Blocks are taken in ahead of the reads.
    Pumped(Pumped<L>),
}

impl<L: Link + Send + 'static> Way<L> {
    fn read_block(&mut self, index: u64, out: &mut [u8]) -> Result<(), String> {
        match self {
            Way::Asked(conn) => conn.read_block(index, out),
            Way::Pumped(pumped) => pumped.read_block(index, out),
        }
    }

    fn into_connection(self) -> Connection<L> {
        match self {
            Way::Asked(conn) => conn,
            Way::Pumped(pumped) => pumped.into_connection(),
        }
    }
}

/// The file, read through a connection the computer serves it on.
pub struct Served<L: Link + Send + 'static> {
    offer: Offer,
    /// None only while the computer is away.
    link: Option<Way<L>>,
    again: Option<Again<L>>,
    at: u64,
    /// The block read last, kept for what is read of it next.
    block: Vec<u8>,
    index: Option<u64>,
    in_order: u32,
    /// The file's last block, which tells it from another of its size: a
    /// backup's ends with what it records of itself.
    last: Vec<u8>,
}

fn gone(why: String) -> io::Error {
    io::Error::new(ErrorKind::ConnectionAborted, why)
}

impl<L: Link + Send + 'static> Served<L> {
    /// The file the computer offers on `conn`, its stream taken; `again`
    /// has it served again where the computer goes away.
    pub fn open(mut conn: Connection<L>, offer: Offer, again: Option<Again<L>>) -> io::Result<Served<L>> {
        offer.check_file().map_err(|e| io::Error::new(ErrorKind::InvalidData, e.to_string()))?;
        let last = last_block(&mut conn, offer)?;
        Ok(Served {
            offer,
            link: Some(Way::Asked(conn)),
            again,
            at: 0,
            block: vec![0; offer.block_size as usize],
            index: None,
            in_order: 0,
            last,
        })
    }

    pub fn size(&self) -> u64 {
        self.offer.size
    }

    /// Have `again` ask for the computer from here on.
    pub fn comes_back_with(&mut self, again: Again<L>) {
        self.again = Some(again);
    }

    /// The connection, the file done with: none where the computer went
    /// away and did not come back.
    pub fn into_connection(mut self) -> Option<Connection<L>> {
        self.link.take().map(Way::into_connection)
    }

    /// Wait for the computer to serve the file again. One that serves
    /// another is told it failed, and waited for again.
    fn wait(&mut self) -> io::Result<()> {
        let Some(mut link) = self.link.take().map(|link| link.into_connection().into_link()) else {
            return Err(gone("the computer went away".into()));
        };
        let Some(again) = &mut self.again else { return Err(gone("the computer went away".into())) };
        loop {
            let (mut conn, offer) = again(link)?;
            match offer == self.offer {
                true => match last_block(&mut conn, offer) {
                    Ok(last) if last == self.last => {
                        self.link = Some(Way::Asked(conn));
                        self.in_order = 0;
                        return Ok(());
                    }
                    Ok(_) => drop(conn.finish_with(FAILED)),
                    Err(_) => {}
                },
                false => drop(conn.finish_with(FAILED)),
            }
            link = conn.into_link();
        }
    }

    /// Bring block `index` in, from a computer that came back where it went
    /// away.
    fn bring(&mut self, index: u64) -> io::Result<()> {
        let len = self.offer.block_len(index);
        self.in_order = if self.index.is_some_and(|last| last + 1 == index) { self.in_order + 1 } else { 0 };
        self.index = None;
        loop {
            if self.in_order >= IN_ORDER
                && let Some(Way::Asked(_)) = self.link
                && let Some(Way::Asked(conn)) = self.link.take()
            {
                self.link = Some(Way::Pumped(Pumped::new(conn, self.offer).holding(AHEAD).untraced()));
            }
            let link = self.link.as_mut().ok_or_else(|| gone("the computer went away".into()))?;
            match link.read_block(index, &mut self.block[..len]) {
                Ok(()) => break,
                Err(why) if self.again.is_none() => return Err(gone(why)),
                Err(_) => self.wait()?,
            }
        }
        self.index = Some(index);
        Ok(())
    }
}

fn last_block<L: Link>(conn: &mut Connection<L>, offer: Offer) -> io::Result<Vec<u8>> {
    let index = offer.blocks() - 1;
    let mut last = vec![0; offer.block_len(index)];
    conn.fetch(index, &mut last).map_err(|e| gone(e.to_string()))?;
    Ok(last)
}

impl<L: Link + Send + 'static> Read for Served<L> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.offer.size || buf.is_empty() {
            return Ok(0);
        }
        let size = u64::from(self.offer.block_size);
        let index = self.at / size;
        if self.index != Some(index) {
            self.bring(index)?;
        }
        let within = (self.at % size) as usize;
        let n = buf.len().min(self.offer.block_len(index) - within);
        buf[..n].copy_from_slice(&self.block[within..within + n]);
        self.at += n as u64;
        Ok(n)
    }
}

impl<L: Link + Send + 'static> Seek for Served<L> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let to = match pos {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.offer.size.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = to.ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "before the start of the file"))?;
        Ok(self.at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adb::{self, banner, Header, Packet, CLSE, CNXN, DONE, HEADER_LEN, OKAY, OPEN, WRTE};
    use crate::net::Network;
    use std::collections::VecDeque;
    use std::io::Write;
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    const BLOCK: usize = 65536;
    const MINE: u32 = 9;

    /// `adb sideload` on the computer, of a file that holds `file`, until it
    /// is told to end, which it gives as it was told; or until it has sent
    /// `leaves_after` blocks, when the computer goes away without a word.
    fn sideload(at: SocketAddr, file: Arc<Vec<u8>>, leaves_after: Option<usize>) -> JoinHandle<Option<Vec<u8>>> {
        thread::spawn(move || {
            let mut link = loop {
                match TcpStream::connect(at) {
                    Ok(link) => break link,
                    Err(_) => thread::sleep(Duration::from_millis(20)),
                }
            };
            let send = |link: &mut TcpStream, p: Packet| link.write_all(&p.header(adb::VERSION)).and_then(|()| link.write_all(&p.payload));
            let packet = |link: &mut TcpStream| -> io::Result<(Header, Vec<u8>)> {
                let mut head = [0u8; HEADER_LEN];
                link.read_exact(&mut head)?;
                let head = Header::parse(&head).unwrap();
                let mut said = vec![0u8; head.len as usize];
                link.read_exact(&mut said)?;
                Ok((head, said))
            };
            send(&mut link, Packet::new(CNXN, adb::VERSION, 1 << 20, b"host::".to_vec())).ok()?;
            packet(&mut link).ok()?;
            let service = format!("sideload-host:{}:{BLOCK}\0", file.len());
            send(&mut link, Packet::new(OPEN, MINE, 0, service.into_bytes())).ok()?;
            let phone = packet(&mut link).ok()?.0.arg0;
            let (mut asked, mut sending, mut sent) = (VecDeque::new(), false, 0);
            loop {
                if !sending && let Some(index) = asked.pop_front() {
                    if leaves_after == Some(sent) {
                        return None;
                    }
                    let from: usize = index * BLOCK;
                    let block = file[from..(from + BLOCK).min(file.len())].to_vec();
                    send(&mut link, Packet::new(WRTE, MINE, phone, block)).ok()?;
                    (sending, sent) = (true, sent + 1);
                }
                let (head, said) = packet(&mut link).ok()?;
                match head.command {
                    OKAY => sending = false,
                    WRTE => {
                        send(&mut link, Packet::new(OKAY, MINE, phone, [])).ok()?;
                        if said == DONE || said == FAILED {
                            let _ = packet(&mut link);
                            return Some(said);
                        }
                        asked.extend(said.chunks(8).map(|n| std::str::from_utf8(n).unwrap().parse::<usize>().unwrap()));
                    }
                    CLSE => return None,
                    _ => {}
                }
            }
        })
    }

    fn accept(mut net: Network) -> io::Result<(Connection<Network>, Offer)> {
        net.wait_for_command(Duration::from_secs(20));
        let mut conn = Connection::new(net, banner(adb::RECOVERY, "r8q", "SM-G780G", "r8q"));
        let offer = conn.accept().map_err(|e| match e {
            adb::Error::Interrupted => ErrorKind::Interrupted.into(),
            e => io::Error::other(e.to_string()),
        })?;
        conn.link_mut().at_work();
        Ok((conn, offer))
    }

    fn file(n: usize, seed: u8) -> Arc<Vec<u8>> {
        Arc::new((0..n).map(|i| (i / 3) as u8 ^ (i / 70_001) as u8 ^ seed).collect())
    }

    #[test]
    fn a_file_is_read_on_from_where_it_was_once_the_computer_comes_back_with_it() {
        let held = file(40 * BLOCK * 8 + 17, 0);
        let net = Network::listen((Ipv4Addr::LOCALHOST, 0).into(), Duration::from_secs(20), || false).unwrap();
        let at = net.address().unwrap();
        let first = sideload(at, held.clone(), Some(120));
        let (conn, offer) = accept(net).unwrap();
        let away = Arc::new(AtomicUsize::new(0));
        let (times, same) = (away.clone(), held.clone());
        // Who is at the computer runs the command with another backup, with
        // one of the same size, with the right one, which is cut off again,
        // and with the right one once more.
        let again: Again<Network> = Box::new(move |net| {
            let computer = match times.fetch_add(1, Ordering::SeqCst) {
                0 => sideload(at, file(same.len() + 1, 0), None),
                1 => sideload(at, file(same.len(), 1), None),
                2 => sideload(at, same.clone(), Some(60)),
                _ => sideload(at, same.clone(), None),
            };
            let came = accept(net);
            thread::spawn(move || computer.join());
            came
        });
        let mut served = Served::open(conn, offer, Some(again)).unwrap();
        assert_eq!(served.size(), held.len() as u64);
        let (mut read, mut buf) = (Vec::new(), vec![0u8; 100_003]);
        loop {
            match served.read(&mut buf).unwrap() {
                0 => break,
                n => read.extend_from_slice(&buf[..n]),
            }
        }
        assert!(read == *held, "{} bytes of {}", read.len(), held.len());
        assert_eq!(away.load(Ordering::SeqCst), 4, "asked for again each time, until it was the same file");
        assert_eq!(first.join().unwrap(), None);
        // And from anywhere, as after a check of it all.
        for at in [0u64, 5, held.len() as u64 - 3, BLOCK as u64 * 100 - 2, 1] {
            let mut four = [0u8; 4];
            served.seek(SeekFrom::Start(at)).unwrap();
            let n = served.read(&mut four[..3]).unwrap();
            assert_eq!(&four[..n], &held[at as usize..at as usize + n]);
        }
        let mut conn = served.into_connection().unwrap();
        conn.finish().unwrap();
    }

    #[test]
    fn looking_for_where_things_lie_asks_for_no_more_than_is_read() {
        let held = file(BLOCK * 400, 0);
        let net = Network::listen((Ipv4Addr::LOCALHOST, 0).into(), Duration::from_secs(20), || false).unwrap();
        let computer = sideload(net.address().unwrap(), held.clone(), None);
        let (conn, offer) = accept(net).unwrap();
        let mut served = Served::open(conn, offer, None).unwrap();
        for k in (0..400u64).step_by(40) {
            let mut head = [0u8; 512];
            served.seek(SeekFrom::Start(k * BLOCK as u64 + 100)).unwrap();
            served.read_exact(&mut head).unwrap();
            assert_eq!(head[..], held[k as usize * BLOCK + 100..][..512]);
        }
        let mut conn = served.into_connection().unwrap();
        assert_eq!(conn.wire().asked, 11, "ten of them, and the last one to know the file by");
        conn.finish_with(FAILED).unwrap();
        assert_eq!(computer.join().unwrap().as_deref(), Some(&FAILED[..]));
    }

    #[test]
    fn a_computer_away_ends_the_reading_where_nothing_waits_for_it_or_waiting_is_stopped() {
        let held = file(BLOCK * 50, 0);
        let net = Network::listen((Ipv4Addr::LOCALHOST, 0).into(), Duration::from_secs(20), || false).unwrap();
        sideload(net.address().unwrap(), held.clone(), Some(10));
        let (conn, offer) = accept(net).unwrap();
        let mut served = Served::open(conn, offer, None).unwrap();
        let why = io::copy(&mut served, &mut io::sink()).unwrap_err();
        assert_eq!(why.kind(), ErrorKind::ConnectionAborted);

        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let net = Network::listen((Ipv4Addr::LOCALHOST, 0).into(), Duration::from_secs(20), move || stopped.load(Ordering::SeqCst)).unwrap();
        sideload(net.address().unwrap(), held, Some(10));
        let (conn, offer) = accept(net).unwrap();
        let again: Again<Network> = Box::new(move |net| {
            stop.store(true, Ordering::SeqCst);
            accept(net)
        });
        let mut served = Served::open(conn, offer, Some(again)).unwrap();
        let mut sink = [0u8; 4096];
        let why = loop {
            match served.read(&mut sink) {
                Ok(n) => assert!(n > 0),
                Err(e) => break e,
            }
        };
        assert_eq!(why.kind(), ErrorKind::Interrupted);
        assert!(served.into_connection().is_none());
    }
}
