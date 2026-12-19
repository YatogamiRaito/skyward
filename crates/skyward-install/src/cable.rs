//! The computer's adb on the cable, waited for as [`crate::net`] waits for
//! one on the WLAN: a backup goes to it and comes back from it as over the
//! network, only the link being another.
//!
//! No key is asked to be allowed here, as none is for `adb sideload` on the
//! cable: who holds the cable holds the phone, and started this on its
//! screen.
//!
//! Closing a connection over the network tells the computer so; a cable has
//! nothing of the kind. A computer that stopped in the middle, its adb
//! started over or its command ended, is told by the function going off the
//! port and coming back: it then finds the phone anew and starts over, with
//! nothing left on either side of what went between them before.

use crate::adb::Link;
use crate::usbring::Gate;
use anyhow::Result;
use std::cell::Cell;
use std::io::{self, ErrorKind};
use std::time::{Duration, Instant};

/// How often waiting looks whether it is to stop.
const LOOK: Duration = Duration::from_millis(200);

/// How long a computer that neither says nor takes anything, while it is to,
/// is waited for before it is taken to have gone, as on the WLAN.
const SILENT: Duration = Duration::from_secs(60);

/// The adb function on the phone's USB port.
pub trait Port: Send {
    /// Read what the computer sent next, for as long as `waits` says.
    fn read(&mut self, buf: &mut [u8], waits: &Waits) -> io::Result<usize>;
    /// Write all of `data`, for as long as `waits` says.
    fn write(&mut self, data: &[u8], waits: &Waits) -> io::Result<()>;
    /// Take the function off the port and offer it again.
    fn again(self: Box<Self>) -> Result<Box<dyn Port>>;
    /// Hand the port back to what it offers at rest.
    fn close(self: Box<Self>) -> Result<()>;
}

/// For how long the computer is waited for.
pub struct Waits {
    /// Whether the computer has the function configured, asked for up to
    /// the time given: not while the cable is out.
    configured: Box<dyn Fn(Duration) -> bool + Send>,
    /// Whether waiting is to stop, which then fails with
    /// [`ErrorKind::Interrupted`].
    stop: Box<dyn Fn() -> bool + Send>,
    /// Until when a command is waited for to be run on the computer, where
    /// one is: waiting ends by itself then, with [`ErrorKind::TimedOut`].
    until: Instant,
    /// Whether a command is waited for: the cable may be out meanwhile, and
    /// a computer that says nothing has not gone.
    patient: bool,
    /// When the computer last said or took something, or was first waited
    /// for to.
    moved: Cell<Instant>,
    silent: Duration,
    /// The computer was silent for too long.
    gone: Cell<bool>,
}

impl Waits {
    /// Whether the waiting is over, stopped or out of time.
    fn over(&self) -> io::Result<()> {
        if (self.stop)() {
            return Err(ErrorKind::Interrupted.into());
        }
        if self.patient && Instant::now() >= self.until {
            return Err(io::Error::new(ErrorKind::TimedOut, "no command was run on the computer in time"));
        }
        Ok(())
    }
}

impl Gate for Waits {
    fn ready(&self) -> io::Result<()> {
        loop {
            self.over()?;
            if !self.patient && self.moved.get().elapsed() >= self.silent {
                self.gone.set(true);
                return Err(io::Error::new(ErrorKind::ConnectionAborted, "the computer says nothing any more"));
            }
            if (self.configured)(Duration::ZERO) {
                return Ok(());
            }
            if !self.patient {
                return Err(io::Error::new(ErrorKind::ConnectionAborted, "the cable came out"));
            }
            (self.configured)(LOOK);
        }
    }

    fn settle(&self) {
        std::thread::sleep(Duration::from_millis(10));
    }

    fn moved(&self) {
        self.moved.set(Instant::now());
    }
}

/// The computer's side of a connection on the cable. The port is handed back
/// to what it offers at rest as this is let go.
pub struct Cable {
    /// None where the function did not come back onto the port, which is
    /// then tried again.
    port: Option<Box<dyn Port>>,
    /// Nothing has gone over the function since it came onto the port: a
    /// computer that finds it there has nothing to start over.
    fresh: bool,
    open: Box<dyn FnMut() -> Result<Box<dyn Port>> + Send>,
    waits: Waits,
}

impl Cable {
    /// Offer adb on the port `open` takes, for a computer to have a command
    /// run on it until `wait` has passed, or `stop` says to wait no longer;
    /// `configured` says whether the computer has the function configured.
    pub fn new(
        mut open: impl FnMut() -> Result<Box<dyn Port>> + Send + 'static,
        configured: impl Fn(Duration) -> bool + Send + 'static,
        wait: Duration,
        stop: impl Fn() -> bool + Send + 'static,
    ) -> Result<Cable> {
        let port = open()?;
        let waits = Waits {
            configured: Box::new(configured),
            stop: Box::new(stop),
            until: Instant::now() + wait,
            patient: true,
            moved: Cell::new(Instant::now()),
            silent: SILENT,
            gone: Cell::new(false),
        };
        Ok(Cable { port: Some(port), fresh: true, open: Box::new(open), waits })
    }

    /// The phone's own port.
    #[cfg(target_os = "android")]
    pub fn open(wait: Duration, stop: impl Fn() -> bool + Send + 'static) -> Result<Cable> {
        let shared = std::sync::Arc::new(crate::ffs::Shared::default());
        let usb = shared.clone();
        Cable::new(move || crate::ffs::port(usb.clone()), move |wait| shared.configured(wait), wait, stop)
    }

    /// A computer has no port of a phone's.
    #[cfg(not(target_os = "android"))]
    pub fn open(_: Duration, _: impl Fn() -> bool + Send + 'static) -> Result<Cable> {
        anyhow::bail!("this host has no USB port to offer adb on")
    }

    /// Wait for a command on the computer, for `wait` at most from now,
    /// until [`at_work`](Cable::at_work) says one is under way.
    pub fn wait_for_command(&mut self, wait: Duration) {
        self.waits.until = Instant::now() + wait;
        self.waits.patient = true;
    }

    /// The computer's command is under way: the cable coming out, or saying
    /// nothing for long, it has gone.
    pub fn at_work(&mut self) {
        self.waits.patient = false;
        self.waits.moved();
    }

    /// Have the computer find the phone anew, where anything went between
    /// them since it last did: a computer already connecting is not cut off.
    pub fn hang_up(&mut self) {
        self.waits.gone.set(false);
        if self.fresh {
            return;
        }
        if let Some(port) = self.port.take() {
            self.fresh = true;
            match port.again() {
                Ok(port) => self.port = Some(port),
                Err(e) => drop(skyward_sys::kmsg(&format!("backup: adb did not come back onto the port: {e:#}"))),
            }
        }
    }

    /// The port, offered adb again where that failed.
    fn port(&mut self) -> io::Result<&mut Box<dyn Port>> {
        while self.port.is_none() {
            self.waits.over()?;
            if !self.waits.patient {
                return Err(ErrorKind::ConnectionAborted.into());
            }
            match (self.open)() {
                Ok(port) => (self.port, self.fresh) = (Some(port), true),
                Err(_) => std::thread::sleep(LOOK),
            }
        }
        Ok(self.port.as_mut().expect("there is one now"))
    }

    /// A computer silent for too long may wake in the middle of what it was
    /// at: it is to start over.
    fn after<T>(&mut self, went: io::Result<T>) -> io::Result<T> {
        if went.is_err() && self.waits.gone.get() {
            self.hang_up();
        }
        went
    }
}

impl Link for Cable {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.port()?;
        self.waits.moved();
        let port = self.port.as_mut().expect("looked for above");
        let read = port.read(buf, &self.waits);
        self.fresh &= read.is_err();
        self.after(read)
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let Some(port) = self.port.as_mut() else { return Err(ErrorKind::ConnectionAborted.into()) };
        self.waits.moved();
        self.fresh = false;
        let written = port.write(data, &self.waits);
        self.after(written)
    }
}

impl Drop for Cable {
    fn drop(&mut self) {
        if let Some(Err(e)) = self.port.take().map(Port::close) {
            let _ = skyward_sys::kmsg(&format!("backup: USB not handed back to adb: {e:#}"));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;

    /// What goes over the cable, and how the port stands, for the computer's
    /// side to work from a thread of its own.
    #[derive(Default)]
    pub(crate) struct Wire {
        state: Mutex<State>,
        changed: Condvar,
    }

    #[derive(Default)]
    struct State {
        plugged: bool,
        /// The function is on the port, for which time in turn.
        offered: bool,
        turn: usize,
        to_phone: VecDeque<u8>,
        to_computer: VecDeque<u8>,
        /// How much the computer lets wait for it to take.
        room: usize,
        closed: usize,
        fails: usize,
    }

    /// The computer's end: gone once the function went off the port since it
    /// connected, as a device unplugged is.
    pub(crate) struct Computer {
        wire: Arc<Wire>,
        turn: usize,
    }

    impl Wire {
        pub(crate) fn plugged() -> Arc<Wire> {
            let wire = Arc::new(Wire::default());
            wire.set(|s| (s.plugged, s.room) = (true, 1 << 20));
            wire
        }

        fn set<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
            let out = f(&mut self.state.lock().unwrap());
            self.changed.notify_all();
            out
        }

        fn until<T>(&self, mut f: impl FnMut(&mut State) -> Option<T>) -> T {
            let mut s = self.state.lock().unwrap();
            loop {
                if let Some(out) = f(&mut s) {
                    self.changed.notify_all();
                    return out;
                }
                let (next, waited) = self.changed.wait_timeout(s, Duration::from_secs(30)).unwrap();
                assert!(!waited.timed_out(), "the other side does nothing");
                s = next;
            }
        }

        /// The cable on `wire`, with the silence a computer is taken to have
        /// gone after.
        pub(crate) fn cable(self: &Arc<Wire>, wait: Duration, silent: Duration, stop: impl Fn() -> bool + Send + 'static) -> Cable {
            let (opens, asks) = (self.clone(), self.clone());
            let open = move || {
                opens.set(|s| match s.fails {
                    0 => {
                        assert!(!s.offered, "the port is taken once");
                        (s.offered, s.turn) = (true, s.turn + 1);
                        Ok(Box::new(Fake(opens.clone())) as Box<dyn Port>)
                    }
                    _ => {
                        s.fails -= 1;
                        Err(anyhow::anyhow!("the port is in use"))
                    }
                })
            };
            let configured = move |wait| {
                let s = asks.state.lock().unwrap();
                let (s, _) = asks.changed.wait_timeout_while(s, wait, |s| !(s.plugged && s.offered)).unwrap();
                s.plugged && s.offered
            };
            let mut cable = Cable::new(open, configured, wait, stop).unwrap();
            cable.waits.silent = silent;
            cable
        }

        pub(crate) fn plug(&self, plugged: bool) {
            self.set(|s| s.plugged = plugged);
        }

        pub(crate) fn offered(&self) -> bool {
            self.set(|s| s.offered)
        }

        /// The computer finds the phone on its port, anew after `turn`.
        pub(crate) fn connect(self: &Arc<Wire>, after: usize) -> Computer {
            let turn = self.until(|s| (s.plugged && s.offered && s.turn > after).then_some(s.turn));
            Computer { wire: self.clone(), turn }
        }
    }

    impl Computer {
        pub(crate) fn turn(&self) -> usize {
            self.turn
        }
    }

    impl io::Read for Computer {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let turn = self.turn;
            self.wire.until(|s| {
                if s.turn != turn || !s.offered || !s.plugged {
                    return Some(Err(ErrorKind::ConnectionAborted.into()));
                }
                let n = buf.len().min(s.to_computer.len());
                buf.iter_mut().zip(s.to_computer.drain(..n)).for_each(|(to, b)| *to = b);
                (n > 0).then_some(Ok(n))
            })
        }
    }

    impl io::Write for Computer {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.wire.set(|s| {
                if s.turn != self.turn || !s.offered || !s.plugged {
                    return Err(ErrorKind::ConnectionAborted.into());
                }
                s.to_phone.extend(buf);
                Ok(buf.len())
            })
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct Fake(Arc<Wire>);

    impl Fake {
        fn off(&self) {
            self.0.set(|s| {
                s.offered = false;
                s.to_phone.clear();
                s.to_computer.clear();
            });
        }
    }

    impl Port for Fake {
        fn read(&mut self, buf: &mut [u8], waits: &Waits) -> io::Result<usize> {
            loop {
                waits.ready()?;
                let n = self.0.set(|s| {
                    let n = buf.len().min(s.to_phone.len());
                    buf.iter_mut().zip(s.to_phone.drain(..n)).for_each(|(to, b)| *to = b);
                    n
                });
                if n > 0 {
                    return Ok(n);
                }
                thread::sleep(Duration::from_millis(1));
            }
        }

        fn write(&mut self, mut data: &[u8], waits: &Waits) -> io::Result<()> {
            while !data.is_empty() {
                let n = self.0.set(|s| {
                    let n = data.len().min(s.room.saturating_sub(s.to_computer.len()));
                    s.to_computer.extend(&data[..n]);
                    n
                });
                data = &data[n..];
                if n > 0 {
                    waits.moved();
                } else {
                    waits.ready()?;
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Ok(())
        }

        fn again(self: Box<Self>) -> Result<Box<dyn Port>> {
            self.off();
            self.0.set(|s| match s.fails {
                0 => {
                    (s.offered, s.turn) = (true, s.turn + 1);
                    Ok(Box::new(Fake(self.0.clone())) as Box<dyn Port>)
                }
                _ => {
                    s.fails -= 1;
                    Err(anyhow::anyhow!("the port is in use"))
                }
            })
        }

        fn close(self: Box<Self>) -> Result<()> {
            self.off();
            self.0.set(|s| s.closed += 1);
            Ok(())
        }
    }

    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn a_cable_put_in_later_is_waited_for_and_one_that_comes_out_at_work_is_told() {
        let wire = Wire::plugged();
        wire.set(|s| s.plugged = false);
        let mut cable = wire.cable(LONG, LONG, || false);
        let plugs = wire.clone();
        let computer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            plugs.set(|s| s.plugged = true);
            io::Write::write_all(&mut plugs.connect(0), b"here").unwrap();
        });
        let mut buf = [0u8; 8];
        assert_eq!(cable.read(&mut buf).unwrap(), 4);
        computer.join().unwrap();
        cable.at_work();
        wire.set(|s| s.plugged = false);
        assert_eq!(cable.read(&mut buf).unwrap_err().kind(), ErrorKind::ConnectionAborted);
        assert_eq!(wire.set(|s| s.turn), 1, "nothing is to be done to a port with no cable in it");
        drop(cable);
        assert_eq!(wire.set(|s| (s.closed, s.offered)), (1, false), "the port is handed back");
    }

    #[test]
    fn waiting_for_a_command_ends_when_stopped_and_when_none_is_run_in_time() {
        let wire = Wire::plugged();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let mut cable = wire.cable(LONG, Duration::from_millis(50), move || stopped.load(Ordering::SeqCst));
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            stop.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        assert_eq!(cable.read(&mut [0u8; 4]).unwrap_err().kind(), ErrorKind::Interrupted);
        assert!(started.elapsed() >= Duration::from_millis(350), "one who has yet to type the command has not gone");
        stopper.join().unwrap();
        drop(cable);
        for plugged in [true, false] {
            wire.set(|s| s.plugged = plugged);
            let mut cable = wire.cable(Duration::from_millis(300), LONG, || false);
            assert_eq!(cable.read(&mut [0u8; 4]).unwrap_err().kind(), ErrorKind::TimedOut);
        }
    }

    #[test]
    fn a_computer_silent_at_work_has_gone_and_finds_the_phone_anew() {
        let wire = Wire::plugged();
        let mut cable = wire.cable(LONG, Duration::from_millis(300), || false);
        let mut computer = wire.connect(0);
        io::Write::write_all(&mut computer, b"half of wh").unwrap();
        cable.at_work();
        let mut buf = [0u8; 16];
        assert_eq!(cable.read(&mut buf).unwrap(), 10);
        assert_eq!(cable.read(&mut buf).unwrap_err().kind(), ErrorKind::ConnectionAborted);
        assert!(io::Write::write(&mut computer, b"at it said").is_err(), "what it was at is over");
        let mut computer = wire.connect(computer.turn());
        cable.wait_for_command(LONG);
        io::Write::write_all(&mut computer, b"anew").unwrap();
        assert_eq!(cable.read(&mut buf).unwrap(), 4);
        // And one that takes nothing of what it is sent.
        cable.at_work();
        let started = Instant::now();
        assert_eq!(cable.write(&vec![0u8; 3 << 20]).unwrap_err().kind(), ErrorKind::ConnectionAborted);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(wire.set(|s| s.turn), 3);
        cable.hang_up();
        assert_eq!(wire.set(|s| s.turn), 3, "it found the phone anew already");
    }

    #[test]
    fn a_port_that_does_not_take_the_function_back_is_tried_again() {
        let wire = Wire::plugged();
        let mut cable = wire.cable(LONG, LONG, || false);
        cable.hang_up();
        assert_eq!(wire.set(|s| s.turn), 1, "nothing went over it yet");
        cable.write(b"x").unwrap();
        wire.set(|s| s.fails = 3);
        cable.hang_up();
        assert!(cable.port.is_none());
        assert_eq!(cable.write(b"x").unwrap_err().kind(), ErrorKind::ConnectionAborted);
        let computer = {
            let wire = wire.clone();
            thread::spawn(move || io::Write::write_all(&mut wire.connect(1), b"back").unwrap())
        };
        cable.wait_for_command(LONG);
        assert_eq!(cable.read(&mut [0u8; 8]).unwrap(), 4);
        computer.join().unwrap();
    }

    #[test]
    fn many_stops_are_not_asked_of_a_port_that_works() {
        let wire = Wire::plugged();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let mut cable = wire.cable(LONG, LONG, move || count.fetch_add(1, Ordering::SeqCst) > 1_000_000);
        cable.at_work();
        let mut computer = wire.connect(0);
        let taker = thread::spawn(move || {
            let mut back = vec![0u8; 8 << 20];
            io::Read::read_exact(&mut computer, &mut back).unwrap();
            back
        });
        let sent: Vec<u8> = (0..8 << 20).map(|i: u32| (i % 251) as u8).collect();
        cable.write(&sent).unwrap();
        assert!(taker.join().unwrap() == sent);
    }
}
