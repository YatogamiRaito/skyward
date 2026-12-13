//! The package from the computer, taken in on a thread of its own.
//!
//! With one thread both serving the kernel's reads and taking the package
//! off the cable, the two took turns: while the thread waited for the
//! program that installs to ask again, nothing drained USB or told the
//! computer a block was taken, so the computer sent nothing; a full ROM on
//! the S20 FE spent 157 s on the cable and 141 s waiting for the program,
//! one after the other, 298 s of 303.
//!
//! Here the connection runs on its own thread, the pump: it takes blocks in
//! order ahead of the reads, up to [`READY`] of them, acknowledging each as
//! it comes, so the cable keeps going while the program works. A read takes
//! its block from what is ready, or has the pump bring it and waits; a read
//! elsewhere than where the pump is moves the pump there.

use crate::adb::{Connection, Link, Offer};
use crate::fuse::{Fetched, Source};
use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Instant;

/// How many blocks the pump takes in ahead of the reads: 2 MiB in blocks
/// of 64 KiB, enough for the cable to go on through the program's longest
/// stretches of work between reads.
pub const READY: usize = 32;

#[derive(Default)]
struct State {
    /// The block a read waits for, where it is not ready.
    want: Option<u64>,
    /// Blocks taken in and not read yet, by index.
    ready: BTreeMap<u64, Vec<u8>>,
    /// The next block the pump takes in, unless a read wants another.
    next: u64,
    /// What went wrong on the cable; every read after says it.
    broken: Option<String>,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("the pump's state lock is never poisoned")
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait(state).expect("the pump's state lock is never poisoned")
    }
}

/// The package served by a pump over `L`.
pub struct Pumped<L: Link + Send + 'static> {
    offer: Offer,
    shared: Arc<Shared>,
    /// The connection until the first read starts the pump, which then has
    /// it until stopped.
    idle: Option<Connection<L>>,
    pump: Option<JoinHandle<Connection<L>>>,
    fetched: Option<Fetched>,
}

impl<L: Link + Send + 'static> Pumped<L> {
    pub fn new(conn: Connection<L>, offer: Offer) -> Pumped<L> {
        Pumped {
            offer,
            shared: Arc::new(Shared { state: Mutex::new(State::default()), changed: Condvar::new() }),
            idle: Some(conn),
            pump: None,
            fetched: None,
        }
    }

    /// Stop the pump once what it is bringing has come, and give the
    /// connection back, to end the serving on.
    pub fn into_connection(mut self) -> Connection<L> {
        self.shared.lock().stop = true;
        self.shared.changed.notify_all();
        match (self.idle.take(), self.pump.take()) {
            (Some(conn), _) => conn,
            (None, Some(pump)) => pump.join().expect("the pump does not panic"),
            (None, None) => unreachable!("the connection is idle or with the pump"),
        }
    }

    fn start(&mut self) {
        let Some(mut conn) = self.idle.take() else { return };
        if let Some(fetched) = &self.fetched {
            conn.count_dropped(fetched.clone());
        }
        let shared = self.shared.clone();
        let offer = self.offer;
        let fetched = self.fetched.clone();
        self.pump = Some(
            thread::Builder::new()
                .name("sideload-pump".into())
                .spawn(move || pump(conn, offer, &shared, fetched.as_ref()))
                .expect("the pump thread starts"),
        );
    }

    #[cfg(test)]
    pub(crate) fn ready_now(&self) -> Vec<u64> {
        self.shared.lock().ready.keys().copied().collect()
    }
}

/// Take blocks in until stopped: the one a read wants, or else the next
/// in order while fewer than [`READY`] are waiting to be read.
/// The time it spends taking blocks off the cable is counted into
/// `fetched` as brought between reads.
fn pump<L: Link>(mut conn: Connection<L>, offer: Offer, shared: &Shared, fetched: Option<&Fetched>) -> Connection<L> {
    let blocks = offer.blocks();
    loop {
        let index = {
            let mut s = shared.lock();
            loop {
                if s.stop {
                    return conn;
                }
                if s.broken.is_none() {
                    if let Some(want) = s.want.filter(|w| !s.ready.contains_key(w)) {
                        break want;
                    }
                    // Not again what is ready, as after a read went back.
                    while s.ready.contains_key(&s.next) {
                        s.next += 1;
                    }
                    if s.ready.len() < READY && s.next < blocks {
                        break s.next;
                    }
                }
                s = shared.wait(s);
            }
        };
        let mut block = vec![0; offer.block_len(index)];
        let started = Instant::now();
        let got = conn.fetch(index, &mut block);
        if let Some(fetched) = fetched {
            fetched.brought(started.elapsed().as_nanos() as u64);
        }
        if got.is_ok() {
            // Asks for the blocks after it and takes the next one in; the
            // connection counts that time itself.
            conn.bring_next();
        }
        let mut s = shared.lock();
        match got {
            Ok(()) => {
                s.ready.insert(index, block);
                s.next = index + 1;
            }
            Err(e) => s.broken = Some(e.to_string()),
        }
        drop(s);
        shared.changed.notify_all();
    }
}

impl<L: Link + Send + 'static> Source for Pumped<L> {
    fn read_block(&mut self, index: u64, out: &mut [u8]) -> Result<(), String> {
        self.start();
        let shared = self.shared.clone();
        let mut s = shared.lock();
        loop {
            if let Some(block) = s.ready.remove(&index) {
                if block.len() != out.len() {
                    return Err(format!("block {index}: {} bytes for {}", block.len(), out.len()));
                }
                out.copy_from_slice(&block);
                // What was passed over is of no more use.
                let passed: Vec<u64> = s.ready.range(..index).map(|(&i, _)| i).collect();
                for i in passed {
                    let len = s.ready.remove(&i).map_or(0, |b| b.len());
                    if let Some(fetched) = &self.fetched {
                        fetched.dropped(len);
                    }
                }
                if s.want == Some(index) {
                    s.want = None;
                }
                drop(s);
                shared.changed.notify_all();
                return Ok(());
            }
            if let Some(e) = &s.broken {
                return Err(e.clone());
            }
            if s.want != Some(index) {
                s.want = Some(index);
                shared.changed.notify_all();
            }
            s = shared.wait(s);
        }
    }

    fn count_into(&mut self, fetched: Fetched) {
        self.fetched = Some(fetched);
    }
}
