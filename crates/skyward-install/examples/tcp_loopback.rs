//! Throwaway measurement: serve `adb sideload` over TCP on the host, to see
//! how fast the computer's own adb sends a package when neither USB nor the
//! phone is in the way; or, with `pull <MiB>`, `adb pull files` a file of so
//! many, made as it is sent.
//! Usage: tcp_loopback <address:port> [ahead] [batch] [guarded] [pull <MiB>]
use skyward_install::adb::{self, Connection, Link};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Instant;

struct Tcp(TcpStream);

impl Link for Tcp {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf)? {
            0 => Err(io::Error::from(io::ErrorKind::ConnectionAborted)),
            n => Ok(n),
        }
    }
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.0.write_all(data)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let at = args.get(1).map_or("127.0.0.1:5599", String::as_str);
    if let Some(mib) = args.iter().position(|a| a == "pull").and_then(|k| args.get(k + 1)?.parse().ok()) {
        return pulled(at, mib);
    }
    let ahead: usize = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(adb::AHEAD);
    let guarded = args.iter().any(|a| a == "guarded");
    if guarded {
        let net = skyward_install::net::Network::listen(at.parse().unwrap(), std::time::Duration::from_secs(120), || false).unwrap();
        eprintln!("guarded, listening on {at}");
        let gate = adb::Gate::new(Vec::new(), |key| {
            eprintln!("the computer offers key {} ({}): allowed", key.fingerprint(), key.name);
            true
        });
        let mut conn = Connection::new(net, adb::banner(adb::SIDELOAD, "loopback", "loopback", "loopback")).guarded(gate);
        conn.try_asking(ahead, false);
        serve(&mut conn);
        eprintln!("passed: {}", conn.gate().unwrap().passed());
        return;
    }
    let listener = TcpListener::bind(at).expect("bind");
    eprintln!("listening on {at}, ahead {ahead}");
    loop {
        let (stream, from) = listener.accept().expect("accept");
        stream.set_nodelay(true).unwrap();
        eprintln!("computer at {from}");
        let mut conn = Connection::new(Tcp(stream), adb::banner(adb::SIDELOAD, "loopback", "loopback", "loopback"));
        conn.try_asking(ahead, false);
        serve(&mut conn);
    }
}

/// Files made as they are sent: one of `bytes`, each eight of which count
/// from its start, and a small one after it.
struct Counting {
    bytes: u64,
    started: Option<Instant>,
}

struct Count {
    at: u64,
    of: u64,
}

impl Read for Count {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (self.of - self.at).min(buf.len() as u64) as usize / 8 * 8;
        for (k, eight) in buf[..n].chunks_mut(8).enumerate() {
            eight.copy_from_slice(&(self.at / 8 + k as u64).to_le_bytes());
        }
        self.at += n as u64;
        Ok(n)
    }
}

impl skyward_install::pull::Folder for Counting {
    fn name(&self) -> String {
        "files".into()
    }
    fn files(&self) -> Vec<String> {
        vec!["count.bin".into(), "after.txt".into()]
    }
    fn made(&self) -> u32 {
        1_766_000_000
    }
    fn open(&mut self, name: &str) -> io::Result<Box<dyn Read + '_>> {
        eprintln!("asked for {name}");
        if name == "after.txt" {
            return Ok(Box::new(&b"after it"[..]));
        }
        self.started = Some(Instant::now());
        Ok(Box::new(Count { at: 0, of: self.bytes }))
    }
    fn taken(&mut self, name: &str) {
        if name == "count.bin" {
            let took = self.started.expect("sent before it is taken").elapsed().as_secs_f64();
            eprintln!("{} MiB taken in {took:.2} s = {:.1} MB/s", self.bytes >> 20, self.bytes as f64 / took / 1e6);
        }
    }
}

fn pulled(at: &str, mib: u64) {
    let mut net = skyward_install::net::Network::listen(at.parse().unwrap(), std::time::Duration::from_secs(120), || false).unwrap();
    net.wait_for_command(std::time::Duration::from_secs(120));
    eprintln!("guarded, listening on {at} for adb pull files");
    let gate = adb::Gate::new(Vec::new(), |_| true);
    let mut conn = Connection::new(net, adb::banner(adb::RECOVERY, "loopback", "loopback", "loopback")).guarded(gate);
    loop {
        match conn.accept_service() {
            Ok((adb::Service::Sync, opened)) => {
                conn.take_talking(opened).unwrap();
                conn.link_mut().at_work();
                eprintln!("acknowledgements delayed: {}; payloads of {}", conn.delayed(), conn.payload());
                let ended = skyward_install::pull::serve(&mut conn, &mut Counting { bytes: mib << 20, started: None });
                eprintln!("the computer left: {ended:?}");
                conn.link_mut().wait_for_command(std::time::Duration::from_secs(120));
            }
            Ok((other, opened)) => {
                eprintln!("refused {other:?}");
                conn.refuse(opened).unwrap();
            }
            Err(e) => return eprintln!("over: {e}"),
        }
    }
}

fn serve<L: Link>(conn: &mut Connection<L>) {
    let offer = match conn.accept() {
        Ok(offer) => offer,
        Err(e) => {
            eprintln!("no offer: {e}");
            return;
        }
    };
    let blocks = offer.blocks();
    let started = Instant::now();
    let mut out = vec![0u8; 1 << 22];
    let mut bytes = 0u64;
    for index in 0..blocks {
        let len = offer.block_len(index);
        if let Err(e) = conn.fetch(index, &mut out[..len]) {
            eprintln!("block {index}: {e}");
            break;
        }
        conn.bring_next();
        bytes += len as u64;
    }
    let took = started.elapsed().as_secs_f64();
    let _ = conn.finish();
    println!("{} MiB in {took:.2} s = {:.1} MB/s ({blocks} blocks); {}", bytes >> 20, bytes as f64 / took / 1e6, conn.wire().summary());
}
