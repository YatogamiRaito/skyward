//! Reading the adb function's bulk out endpoint with several requests
//! waiting on it at once, the way adbd does (eight of 16 KiB): the USB
//! controller then always has somewhere to put what the computer sends,
//! and the bus does not wait on the phone between one read and the next.
//! [`Writes`] writes the bulk in endpoint the same way.
//!
//! What comes back is given in the order the requests went, whatever order
//! the kernel says they ended in. The kernel's side is behind [`Queue`], so
//! the order and the failures can be tried without a phone.

use std::collections::VecDeque;
use std::io::{self, ErrorKind};
use std::time::Duration;

/// How many reads wait on the endpoint at once, and how big each is:
/// adbd's. A read of 16 KiB is a whole number of USB packets at every
/// speed, so it ends once full, even where the computer sends a block of
/// 64 KiB without a short packet after it.
pub const DEPTH: usize = 8;
pub const READ_SIZE: usize = 16 * 1024;

/// How long one wait for a read lasts before whether to go on waiting is
/// asked again: cancelling, or the cable coming out.
const TICK: Duration = Duration::from_millis(20);

/// Waits for an aborted read's requests to end, at most this many ticks;
/// the kernel ends them as soon as it cancels them.
const DRAIN_TICKS: usize = 250;

/// The kernel's asynchronous reads, or its writes.
pub trait Queue {
    /// Start reading up to `len` bytes into `buf` for `slot`, or writing
    /// the `len` bytes there.
    ///
    /// # Safety
    /// The bytes at `buf` stay in place until the request has ended.
    unsafe fn submit(&mut self, slot: usize, buf: *mut u8, len: usize) -> io::Result<()>;
    /// The requests that ended within `wait`: each slot, and the bytes
    /// that went or an error number below zero.
    fn ended(&mut self, wait: Duration) -> io::Result<Vec<(usize, i64)>>;
    /// Ask the request for `slot` to end at once; it ends as any other
    /// does.
    fn cancel(&mut self, slot: usize);
}

/// Whether reading may go on, asked between waits.
pub trait Gate {
    /// Wait until the function is configured; `Interrupted` where the
    /// person cancelled, `ConnectionAborted` where the cable came out.
    fn ready(&self) -> io::Result<()>;
    /// The function went away before it was heard of: a moment for that.
    fn settle(&self);
    /// The computer took some of what is being written.
    fn moved(&self) {}
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Slot {
    Free,
    Flying,
    Ended(i64),
}

/// The reads waiting on the endpoint, and what came of them. The queue is
/// declared first so that it is dropped, and the reads still waiting end,
/// before the buffers they read into.
pub struct Ring<Q: Queue> {
    queue: Q,
    bufs: Vec<Box<[u8]>>,
    slots: Vec<Slot>,
    /// The slots waiting, or ended and not given yet, in the order their
    /// reads went.
    order: VecDeque<usize>,
    /// The slot being given out: how far, and how much it holds.
    current: Option<(usize, usize, usize)>,
}

impl<Q: Queue> Ring<Q> {
    pub fn new(queue: Q) -> Ring<Q> {
        Ring {
            queue,
            bufs: (0..DEPTH).map(|_| vec![0u8; READ_SIZE].into_boxed_slice()).collect(),
            slots: vec![Slot::Free; DEPTH],
            order: VecDeque::new(),
            current: None,
        }
    }

    /// Read what the computer sent next into `out`.
    pub fn read(&mut self, out: &mut [u8], gate: &impl Gate) -> io::Result<usize> {
        loop {
            if let Some((slot, at, len)) = self.current {
                let n = out.len().min(len - at);
                out[..n].copy_from_slice(&self.bufs[slot][at..at + n]);
                if at + n == len {
                    self.current = None;
                    self.slots[slot] = Slot::Free;
                    // Waiting again at once keeps the endpoint full; a
                    // failure to is met again by the next read.
                    let _ = self.submit_free();
                } else {
                    self.current = Some((slot, at + n, len));
                }
                return Ok(n);
            }
            if let Err(e) = gate.ready() {
                if e.kind() == ErrorKind::ConnectionAborted {
                    self.abort();
                }
                return Err(e);
            }
            self.submit_free()?;
            let front = *self.order.front().expect("reads wait once submitted");
            match self.slots[front] {
                Slot::Ended(res) => {
                    self.order.pop_front();
                    self.slots[front] = Slot::Free;
                    match res {
                        len if len > 0 => {
                            // Kept from going again until given out.
                            self.slots[front] = Slot::Ended(len);
                            self.current = Some((front, 0, len as usize));
                        }
                        // A packet of nothing, which ends a transfer.
                        0 => {}
                        // The endpoint was not enabled yet: nothing read,
                        // so the read goes again behind the others.
                        e if -e == i64::from(libc::EAGAIN) => gate.settle(),
                        e if -e == i64::from(libc::ESHUTDOWN) => {
                            self.abort();
                            return Err(io::Error::from(ErrorKind::ConnectionAborted));
                        }
                        e => {
                            self.abort();
                            return Err(io::Error::from_raw_os_error(-e as i32));
                        }
                    }
                }
                Slot::Flying => self.harvest(TICK)?,
                Slot::Free => unreachable!("a slot in order is never free"),
            }
        }
    }

    /// Start a read in every free slot.
    fn submit_free(&mut self) -> io::Result<()> {
        for slot in 0..DEPTH {
            if self.slots[slot] != Slot::Free || self.current.is_some_and(|(s, _, _)| s == slot) {
                continue;
            }
            let buf = self.bufs[slot].as_mut_ptr();
            // SAFETY: the buffer is boxed and lives as long as the ring,
            // whose queue ends every read before the buffers go.
            unsafe { self.queue.submit(slot, buf, READ_SIZE)? };
            self.slots[slot] = Slot::Flying;
            self.order.push_back(slot);
        }
        Ok(())
    }

    /// Take the reads that ended within `wait`. One no longer in order,
    /// from before an abort, frees its slot.
    fn harvest(&mut self, wait: Duration) -> io::Result<()> {
        for (slot, res) in self.queue.ended(wait)? {
            self.slots[slot] = if self.order.contains(&slot) { Slot::Ended(res) } else { Slot::Free };
        }
        Ok(())
    }

    /// Give up every read: the cable came out, or the endpoint failed, so
    /// nothing that came after is of use. The reads still waiting are
    /// cancelled and waited for, so none of them later brings something
    /// stale in among what comes next.
    fn abort(&mut self) {
        self.current = None;
        self.order.clear();
        for slot in 0..DEPTH {
            match self.slots[slot] {
                Slot::Flying => self.queue.cancel(slot),
                _ => self.slots[slot] = Slot::Free,
            }
        }
        for _ in 0..DRAIN_TICKS {
            if !self.slots.contains(&Slot::Flying) {
                return;
            }
            if self.harvest(TICK).is_err() {
                return;
            }
        }
    }
}

impl<Q: Queue> Drop for Ring<Q> {
    fn drop(&mut self) {
        for slot in 0..DEPTH {
            if self.slots[slot] == Slot::Flying {
                self.queue.cancel(slot);
            }
        }
    }
}

/// Writing the bulk in endpoint with several requests waiting on it at
/// once. A plain write is copied by the kernel into one stretch of memory
/// as long as it is, and waits in the kernel until the computer has taken
/// all of it, whatever becomes of the computer: good for the few bytes an
/// install answers with, and no way to send a computer a whole phone. Here
/// what is written goes in pieces as adbd's does, whether to go on waiting
/// is asked between them, and a write given up takes back what the
/// computer has not taken. The queue is declared first, as [`Ring`]'s is.
pub struct Writes<Q: Queue> {
    queue: Q,
    bufs: Vec<Box<[u8]>>,
    /// How much each slot writes, of those under way.
    flying: [Option<usize>; DEPTH],
}

impl<Q: Queue> Writes<Q> {
    pub fn new(queue: Q) -> Writes<Q> {
        Writes { queue, bufs: (0..DEPTH).map(|_| vec![0u8; READ_SIZE].into_boxed_slice()).collect(), flying: [None; DEPTH] }
    }

    /// Write `data`, until the computer has taken all of it. One that
    /// fails has sent some of it or none: the computer cannot make sense of
    /// what follows on the same connection, which is taken to be gone.
    pub fn write(&mut self, data: &[u8], gate: &impl Gate) -> io::Result<()> {
        let written = self.pieces(data, gate);
        if written.is_err() {
            self.abort();
        }
        written
    }

    fn pieces(&mut self, data: &[u8], gate: &impl Gate) -> io::Result<()> {
        let mut pieces = data.chunks(READ_SIZE).peekable();
        loop {
            while let Some(slot) = self.flying.iter().position(Option::is_none)
                && let Some(piece) = pieces.next()
            {
                self.bufs[slot][..piece.len()].copy_from_slice(piece);
                let buf = self.bufs[slot].as_mut_ptr();
                // SAFETY: the buffer is boxed and lives as long as this,
                // whose queue ends every write before the buffers go.
                unsafe { self.queue.submit(slot, buf, piece.len())? };
                self.flying[slot] = Some(piece.len());
            }
            if self.flying == [None; DEPTH] {
                return Ok(());
            }
            let ended = self.queue.ended(TICK)?;
            let some = !ended.is_empty();
            let mut went = Ok(());
            for (slot, res) in ended {
                let len = self.flying[slot].take();
                if went.is_ok() && len.is_some_and(|len| res != len as i64) {
                    went = Err(match -res {
                        // The function is gone, or was not there yet: either
                        // way the pieces after this one may have gone
                        // without it.
                        e if e == i64::from(libc::ESHUTDOWN) || e == i64::from(libc::EAGAIN) => ErrorKind::ConnectionAborted.into(),
                        e if e > 0 => io::Error::from_raw_os_error(e as i32),
                        _ => ErrorKind::WriteZero.into(),
                    });
                }
            }
            went?;
            if some {
                gate.moved();
            }
            // What the computer took to its end has gone, whether or not
            // there is still to be waited: how the work ended is said with
            // a last few bytes once it is stopped.
            if self.flying != [None; DEPTH] || pieces.peek().is_some() {
                gate.ready()?;
            }
        }
    }

    /// Take back every write the computer has not taken, and wait for them
    /// to end, so that none of them goes to who connects next.
    fn abort(&mut self) {
        for slot in (0..DEPTH).filter(|&slot| self.flying[slot].is_some()) {
            self.queue.cancel(slot);
        }
        for _ in 0..DRAIN_TICKS {
            if self.flying == [None; DEPTH] {
                return;
            }
            let Ok(ended) = self.queue.ended(TICK) else { return };
            ended.into_iter().for_each(|(slot, _)| self.flying[slot] = None);
        }
    }
}

impl<Q: Queue> Drop for Writes<Q> {
    fn drop(&mut self) {
        for slot in (0..DEPTH).filter(|&slot| self.flying[slot].is_some()) {
            self.queue.cancel(slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// The endpoint written to: the computer takes the pieces in the order
    /// they went, `takes` of them before it takes no more.
    #[derive(Default)]
    struct Taker {
        took: Vec<u8>,
        waiting: VecDeque<(usize, Vec<u8>)>,
        takes: Option<usize>,
        /// Fail the piece that comes after as many as this with the error.
        fail: Option<(usize, i32)>,
        cancelled: Vec<(usize, i64)>,
        most_waiting: usize,
        sizes: Vec<usize>,
    }

    impl Queue for Taker {
        unsafe fn submit(&mut self, slot: usize, buf: *mut u8, len: usize) -> io::Result<()> {
            self.waiting.push_back((slot, unsafe { std::slice::from_raw_parts(buf, len) }.to_vec()));
            self.most_waiting = self.most_waiting.max(self.waiting.len());
            self.sizes.push(len);
            Ok(())
        }

        fn ended(&mut self, _wait: Duration) -> io::Result<Vec<(usize, i64)>> {
            let mut ended = std::mem::take(&mut self.cancelled);
            if self.takes == Some(0) {
                return Ok(ended);
            }
            if let Some((slot, piece)) = self.waiting.pop_front() {
                self.takes = self.takes.map(|n| n - 1);
                match &mut self.fail {
                    Some((0, errno)) => ended.push((slot, -i64::from(*errno))),
                    fail => {
                        if let Some((left, _)) = fail {
                            *left -= 1;
                        }
                        ended.push((slot, piece.len() as i64));
                        self.took.extend(piece);
                    }
                }
            }
            Ok(ended)
        }

        fn cancel(&mut self, slot: usize) {
            if let Some(at) = self.waiting.iter().position(|(s, _)| *s == slot) {
                self.waiting.remove(at);
                self.cancelled.push((slot, -i64::from(libc::ECONNRESET)));
            }
        }
    }

    #[test]
    fn what_is_written_goes_in_order_in_pieces_several_at_once() {
        let mut writes = Writes::new(Taker::default());
        let gate = Open::new();
        let mut sent = Vec::new();
        for (i, len) in [24, 1 << 20, 24, 0, READ_SIZE, READ_SIZE + 1, 24].into_iter().enumerate() {
            let data = bytes(len, i as u8);
            writes.write(&data, &gate).unwrap();
            sent.extend(data);
        }
        assert!(writes.queue.took == sent);
        assert_eq!(writes.queue.most_waiting, DEPTH);
        assert!(writes.queue.sizes.iter().all(|&n| n > 0 && n <= READ_SIZE), "none longer than the kernel finds in one stretch");
    }

    #[test]
    fn a_write_the_computer_does_not_take_is_taken_back_once_waiting_is_given_up() {
        for why in [ErrorKind::Interrupted, ErrorKind::ConnectionAborted] {
            let mut writes = Writes::new(Taker { takes: Some(3), ..Taker::default() });
            // Waiting goes on for a while, and then is given up.
            struct Patience(Cell<usize>, ErrorKind, Cell<usize>);
            impl Gate for Patience {
                fn ready(&self) -> io::Result<()> {
                    self.0.set(self.0.get().saturating_sub(1));
                    if self.0.get() == 0 { Err(self.1.into()) } else { Ok(()) }
                }
                fn settle(&self) {}
                fn moved(&self) {
                    self.2.set(self.2.get() + 1);
                }
            }
            let gate = Patience(Cell::new(20), why, Cell::new(0));
            assert_eq!(writes.write(&bytes(1 << 20, 1), &gate).unwrap_err().kind(), why);
            assert_eq!(gate.2.get(), 3, "told of each piece taken");
            assert!(writes.queue.waiting.is_empty() && writes.flying == [None; DEPTH], "nothing left for who comes next");
            writes.queue.takes = None;
            writes.queue.took.clear();
            writes.write(b"next", &Open::new()).unwrap();
            assert_eq!(writes.queue.took, b"next");
        }
    }

    #[test]
    fn the_cable_out_or_a_failure_in_a_write_ends_it_with_nothing_left_waiting() {
        for (errno, kind) in [(libc::ESHUTDOWN, Some(ErrorKind::ConnectionAborted)), (libc::EAGAIN, Some(ErrorKind::ConnectionAborted)), (libc::EIO, None)] {
            let mut writes = Writes::new(Taker { fail: Some((2, errno)), ..Taker::default() });
            let why = writes.write(&bytes(20 * READ_SIZE, 1), &Open::new()).unwrap_err();
            match kind {
                Some(kind) => assert_eq!(why.kind(), kind),
                None => assert_eq!(why.raw_os_error(), Some(errno)),
            }
            assert!(writes.queue.waiting.is_empty() && writes.flying == [None; DEPTH]);
        }
    }

    /// The endpoint: what the computer sends, cut into the transfers it
    /// ends on, filled into the reads in the order they went; their ends
    /// told in an order of its own.
    #[derive(Default)]
    struct Endpoint {
        /// Each transfer the computer sends.
        sent: VecDeque<Vec<u8>>,
        /// What is left of the transfer being read.
        part: Vec<u8>,
        waiting: VecDeque<(usize, *mut u8, usize)>,
        ended: Vec<(usize, i64)>,
        /// Tell the ends last to first.
        backwards: bool,
        /// Fail every read waiting with this error number, once.
        fail: Option<i32>,
        /// Fail the next read submitted with this error number, at once.
        refuse_next: Option<i32>,
        cancelled: Vec<usize>,
        submitted: usize,
        most_waiting: usize,
    }

    impl Endpoint {
        fn send(&mut self, transfer: &[u8]) {
            self.sent.push_back(transfer.to_vec());
        }

        /// Fill the reads waiting with what was sent, as the controller
        /// does: each read ends when full or when a transfer ends.
        fn run(&mut self) {
            if let Some(errno) = self.fail.take() {
                for (slot, _, _) in self.waiting.drain(..) {
                    self.ended.push((slot, -i64::from(errno)));
                }
                return;
            }
            while let Some(&(slot, buf, len)) = self.waiting.front() {
                if self.part.is_empty() {
                    match self.sent.pop_front() {
                        Some(next) if next.is_empty() => {
                            self.waiting.pop_front();
                            self.ended.push((slot, 0));
                            continue;
                        }
                        Some(next) => self.part = next,
                        None => return,
                    }
                }
                let n = len.min(self.part.len());
                unsafe { std::ptr::copy_nonoverlapping(self.part.as_ptr(), buf, n) };
                self.part.drain(..n);
                self.waiting.pop_front();
                self.ended.push((slot, n as i64));
            }
        }
    }

    impl Queue for Endpoint {
        unsafe fn submit(&mut self, slot: usize, buf: *mut u8, len: usize) -> io::Result<()> {
            self.submitted += 1;
            if let Some(errno) = self.refuse_next.take() {
                self.ended.push((slot, -i64::from(errno)));
                return Ok(());
            }
            self.waiting.push_back((slot, buf, len));
            self.most_waiting = self.most_waiting.max(self.waiting.len());
            Ok(())
        }

        fn ended(&mut self, _wait: Duration) -> io::Result<Vec<(usize, i64)>> {
            self.run();
            let mut ended = std::mem::take(&mut self.ended);
            if self.backwards {
                ended.reverse();
            }
            Ok(ended)
        }

        fn cancel(&mut self, slot: usize) {
            self.cancelled.push(slot);
            if let Some(at) = self.waiting.iter().position(|&(s, _, _)| s == slot) {
                self.waiting.remove(at);
                self.ended.push((slot, -i64::from(libc::ECONNRESET)));
            }
        }
    }

    struct Open {
        result: Cell<Option<ErrorKind>>,
        settled: Cell<usize>,
    }

    impl Open {
        fn new() -> Open {
            Open { result: Cell::new(None), settled: Cell::new(0) }
        }
    }

    impl Gate for Open {
        fn ready(&self) -> io::Result<()> {
            self.result.get().map_or(Ok(()), |kind| Err(io::Error::from(kind)))
        }
        fn settle(&self) {
            self.settled.set(self.settled.get() + 1);
        }
    }

    fn bytes(n: usize, seed: u8) -> Vec<u8> {
        (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    /// Everything the ring gives, read `chunk` bytes at a time, until
    /// `total` bytes have come.
    fn read_all(ring: &mut Ring<Endpoint>, gate: &Open, total: usize, chunk: usize) -> Vec<u8> {
        let mut got = Vec::new();
        let mut buf = vec![0; chunk];
        while got.len() < total {
            let n = ring.read(&mut buf, gate).unwrap();
            got.extend_from_slice(&buf[..n]);
        }
        got
    }

    #[test]
    fn what_the_computer_sends_comes_in_order_whatever_order_the_reads_end_in() {
        for backwards in [false, true] {
            for chunk in [1000, READ_SIZE, 4 * READ_SIZE] {
                let mut sent = Vec::new();
                let mut endpoint = Endpoint { backwards, ..Endpoint::default() };
                for (i, len) in [24, 65536, 24, 8, 24, 65536, 24, 100_000, 24, 3, 0, 24, 65536].into_iter().enumerate() {
                    let transfer = bytes(len, i as u8);
                    endpoint.send(&transfer);
                    sent.extend_from_slice(&transfer);
                }
                let mut ring = Ring::new(endpoint);
                let gate = Open::new();
                assert_eq!(read_all(&mut ring, &gate, sent.len(), chunk), sent, "ends backwards: {backwards}, read {chunk} at a time");
                assert_eq!(ring.queue.most_waiting, DEPTH, "every read waits on the endpoint at once");
            }
        }
    }

    #[test]
    fn a_read_given_out_waits_again_at_once() {
        let mut endpoint = Endpoint::default();
        endpoint.send(&bytes(READ_SIZE * 3, 1));
        let mut ring = Ring::new(endpoint);
        let gate = Open::new();
        read_all(&mut ring, &gate, READ_SIZE, READ_SIZE);
        assert_eq!(ring.queue.submitted, DEPTH + 1, "the slot read went again as soon as it was given");
        assert_eq!(ring.queue.waiting.len(), DEPTH - 2, "two more filled meanwhile");
    }

    #[test]
    fn a_read_before_the_endpoint_works_goes_again_behind_the_others_and_nothing_is_lost() {
        let mut endpoint = Endpoint { refuse_next: Some(libc::EAGAIN), ..Endpoint::default() };
        let sent = bytes(5 * READ_SIZE + 77, 3);
        endpoint.send(&sent);
        let mut ring = Ring::new(endpoint);
        let gate = Open::new();
        assert_eq!(read_all(&mut ring, &gate, sent.len(), READ_SIZE), sent);
        assert_eq!(gate.settled.get(), 1);
    }

    #[test]
    fn the_cable_coming_out_cancels_and_waits_for_every_read_and_then_reading_starts_over() {
        let mut endpoint = Endpoint::default();
        let first = bytes(READ_SIZE + 10, 5);
        endpoint.send(&first);
        let mut ring = Ring::new(endpoint);
        let gate = Open::new();
        assert_eq!(read_all(&mut ring, &gate, READ_SIZE, READ_SIZE), first[..READ_SIZE]);
        ring.queue.fail = Some(libc::ESHUTDOWN);
        let mut buf = vec![0; READ_SIZE];
        // The 10 bytes already come are given, then the reads fail.
        assert_eq!(ring.read(&mut buf, &gate).unwrap(), 10);
        assert_eq!(ring.read(&mut buf, &gate).unwrap_err().kind(), ErrorKind::ConnectionAborted);
        assert!(ring.queue.waiting.is_empty() && !ring.slots.contains(&Slot::Flying), "nothing left waiting");
        let again = bytes(3 * READ_SIZE, 9);
        ring.queue.send(&again);
        assert_eq!(read_all(&mut ring, &gate, again.len(), READ_SIZE), again, "after the cable comes back");
    }

    #[test]
    fn the_cable_out_between_reads_cancels_every_read_waiting() {
        let mut ring = Ring::new(Endpoint::default());
        let gate = Open::new();
        ring.queue.send(&bytes(100, 1));
        let mut buf = vec![0; READ_SIZE];
        assert_eq!(ring.read(&mut buf, &gate).unwrap(), 100);
        gate.result.set(Some(ErrorKind::ConnectionAborted));
        assert_eq!(ring.read(&mut buf, &gate).unwrap_err().kind(), ErrorKind::ConnectionAborted);
        assert_eq!(ring.queue.cancelled.len(), DEPTH, "each read waiting was cancelled");
        assert!(!ring.slots.contains(&Slot::Flying));
    }

    #[test]
    fn cancelling_while_waiting_for_the_computer_leaves_the_reads_waiting() {
        let mut ring = Ring::new(Endpoint::default());
        let gate = Open::new();
        ring.queue.send(&bytes(10, 1));
        let mut buf = vec![0; 64];
        ring.read(&mut buf, &gate).unwrap();
        gate.result.set(Some(ErrorKind::Interrupted));
        assert_eq!(ring.read(&mut buf, &gate).unwrap_err().kind(), ErrorKind::Interrupted);
        assert!(ring.queue.cancelled.is_empty());
        gate.result.set(None);
        ring.queue.send(&bytes(20, 2));
        assert_eq!(ring.read(&mut buf, &gate).unwrap(), 20, "and reading goes on where it was");
    }

    #[test]
    fn a_failed_read_says_its_error_and_the_rest_are_given_up() {
        let mut ring = Ring::new(Endpoint { fail: Some(libc::EIO), ..Endpoint::default() });
        let gate = Open::new();
        let mut buf = vec![0; 64];
        assert_eq!(ring.read(&mut buf, &gate).unwrap_err().raw_os_error(), Some(libc::EIO));
        assert!(!ring.slots.contains(&Slot::Flying));
    }

    #[test]
    fn dropping_the_ring_cancels_every_read_waiting() {
        let cancelled = std::rc::Rc::new(Cell::new(0));
        struct Counting(Endpoint, std::rc::Rc<Cell<usize>>);
        impl Queue for Counting {
            unsafe fn submit(&mut self, slot: usize, buf: *mut u8, len: usize) -> io::Result<()> {
                unsafe { self.0.submit(slot, buf, len) }
            }
            fn ended(&mut self, wait: Duration) -> io::Result<Vec<(usize, i64)>> {
                self.0.ended(wait)
            }
            fn cancel(&mut self, slot: usize) {
                self.1.set(self.1.get() + 1);
                self.0.cancel(slot);
            }
        }
        let mut endpoint = Endpoint::default();
        endpoint.send(&bytes(10, 1));
        let mut ring = Ring::new(Counting(endpoint, cancelled.clone()));
        let mut buf = vec![0; 64];
        ring.read(&mut buf, &Open::new()).unwrap();
        drop(ring);
        assert_eq!(cancelled.get(), DEPTH);
    }
}
