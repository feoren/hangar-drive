//! Connection slots and deadlines (ADR 0003, section 2: "Slots and deadlines as in Hangar Note's
//! `slots.rs`"), ported unchanged from Hangar Note's `channel/slots.rs` (MIT, same owner), which
//! took them from Hangar's `gate_service.rs`.
//!
//! Until its head is read, a connection holds one of [`MAX_UNAUTHENTICATED`] head slots and has
//! [`HEAD_TIME`] in total for its head, however slowly it sends. With all of them taken, a new
//! connection closes the oldest *silent* one: its grace is over ([`HEAD_GRACE`] for a new
//! connection, [`AFTER_HELLO_GRACE`] for one waiting for its request after a proven hello) and
//! nothing of its head waits unread. Past [`MAX_HEAD_THREADS`] busy head threads with none of them
//! silent, a new connection waits up to [`MAX_HEAD_WAIT`] for one to end and is closed unanswered
//! only then. The request after a proven hello keeps the head thread of its connection
//! ([`HeadSlot::rearm`]), so it never waits for one. A connection leaves its head slot as soon as
//! its head is read, before it is answered, so finished requests never fill the slots. An
//! authenticated request then moves to one of [`MAX_AUTHENTICATED`] slots for its body and answer.

use std::collections::VecDeque;
use std::io::{self, Read};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::lock;

/// Connections whose head is not read yet that may stay silent before the oldest gives way.
pub const MAX_UNAUTHENTICATED: usize = 16;
/// Threads reading a head at once, closed ones that have not noticed yet included.
pub const MAX_HEAD_THREADS: usize = 32;
/// Authenticated requests handled at the same time; one more is answered `busy`.
pub const MAX_AUTHENTICATED: usize = 16;
/// The whole head (request line and headers), however slowly it arrives.
pub const HEAD_TIME: Duration = Duration::from_secs(2);
/// How long a connection may wait silently for its head before a newer one may close it.
pub const HEAD_GRACE: Duration = Duration::from_secs(1);
/// The same for the request that follows a proven hello on its connection: the client sends it
/// as soon as it checked the proof, so a connection that stays silent longer is taken for one
/// that only holds the place.
pub const AFTER_HELLO_GRACE: Duration = Duration::from_millis(250);
/// How long a connection waits for a head thread while every one is busy and none is silent. Each
/// head thread ends within [`HEAD_TIME`] of its start, so one is normally free well before.
pub const MAX_HEAD_WAIT: Duration = HEAD_TIME;
/// How often a connection reading its head looks whether a newer one took its slot, and how often
/// one waiting for a head thread looks again for a silent connection to close.
const HEAD_POLL: Duration = Duration::from_millis(100);

/// One counted slot of the authenticated requests, given back when dropped.
pub struct Slot(Arc<AtomicUsize>);

impl Slot {
    pub fn take(counter: &Arc<AtomicUsize>, limit: usize) -> Option<Slot> {
        if counter.fetch_add(1, Ordering::SeqCst) >= limit {
            counter.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Slot(Arc::clone(counter)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Where a connection reading its head stands, shared by its reader and the accept thread.
///
/// The reader takes bytes out of the socket only while it holds them (`HOLDING`, set with a
/// compare and swap after a peek saw them), and the accept thread closes a connection only from
/// `WAITING` with nothing in its socket. So a connection whose head has arrived is never closed as
/// silent, however late its reader runs on a busy machine.
pub struct HeadState(AtomicU8);

impl HeadState {
    const WAITING: u8 = 0;
    const HOLDING: u8 = 1;
    const CLOSED: u8 = 2;

    fn new() -> Self {
        Self(AtomicU8::new(Self::WAITING))
    }

    /// A newer connection took this one's slot.
    pub fn closed(&self) -> bool {
        self.0.load(Ordering::SeqCst) == Self::CLOSED
    }

    /// The reader is done with what it held and waits for more; `false` once closed.
    fn wait(&self) -> bool {
        match self.0.compare_exchange(
            Self::HOLDING,
            Self::WAITING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => true,
            Err(current) => current == Self::WAITING,
        }
    }

    /// The reader saw bytes and is about to take them; `false` once closed.
    fn hold(&self) -> bool {
        match self.0.compare_exchange(
            Self::WAITING,
            Self::HOLDING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => true,
            Err(current) => current == Self::HOLDING,
        }
    }

    /// Closes a waiting connection; `false` when its reader holds bytes (or it is closed).
    fn close_waiting(&self) -> bool {
        self.0
            .compare_exchange(
                Self::WAITING,
                Self::CLOSED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }
}

/// Nothing arrived on `stream` that its reader has not taken yet. Asked only under the [`Heads`]
/// lock for a connection still reading its head, whose reader treats a would-block as a timeout
/// while this switches the socket to non-blocking for a moment. When the socket cannot be asked,
/// it counts as not silent: a request is never cut on a guess.
fn nothing_buffered(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let mut probe = [0u8; 1];
    let empty = match stream.peek(&mut probe) {
        // Closed by the client: nothing will come.
        Ok(0) => true,
        Ok(_) => false,
        Err(error) => error.kind() != io::ErrorKind::Interrupted,
    };
    let _ = stream.set_nonblocking(false);
    empty
}

/// Connections whose head is still being read.
#[derive(Default)]
pub struct Heads {
    next: u64,
    /// The ones holding a slot, oldest first: id, a handle to close it, its state, from when a
    /// newer connection may close it if it is silent.
    open: VecDeque<(u64, TcpStream, Arc<HeadState>, Instant)>,
    /// Threads still reading a head, the closed ones that have not noticed yet included.
    alive: usize,
}

/// The head slots, and the signal a connection waiting for a head thread waits on.
#[derive(Default)]
pub struct HeadSlots {
    list: Mutex<Heads>,
    /// Signalled whenever a head thread ends.
    freed: Condvar,
}

impl HeadSlots {
    fn lock(&self) -> MutexGuard<'_, Heads> {
        lock(&self.list)
    }
}

/// A connection reading its head: one of [`MAX_UNAUTHENTICATED`] slots until the head is read or
/// a newer connection takes the slot.
pub struct HeadSlot {
    heads: Arc<HeadSlots>,
    id: u64,
    pub state: Arc<HeadState>,
}

impl HeadSlot {
    /// A slot for `stream`, which no newer connection closes within `grace` of getting it; with
    /// [`MAX_UNAUTHENTICATED`] or more open, or every head thread busy, the oldest silent
    /// connection whose grace is over is closed for this one. With [`MAX_HEAD_THREADS`] threads
    /// busy and none of them silent, it waits for one to end, at most [`MAX_HEAD_WAIT`]; `None`
    /// (closed unanswered) after that.
    pub fn take(heads: &Arc<HeadSlots>, stream: &TcpStream, grace: Duration) -> Option<Self> {
        let handle = stream.try_clone().ok()?;
        let state = Arc::new(HeadState::new());
        let until = Instant::now() + MAX_HEAD_WAIT;
        let mut list = heads.lock();
        let evicted = loop {
            let now = Instant::now();
            let busy = list.alive >= MAX_HEAD_THREADS;
            let crowded = list.open.len() >= MAX_UNAUTHENTICATED || busy;
            // Oldest first. The grace is checked before the socket is asked.
            let silent = if crowded {
                list.open.iter().position(|(_, other, other_state, from)| {
                    now >= *from && nothing_buffered(other) && other_state.close_waiting()
                })
            } else {
                None
            };
            let evicted = silent.and_then(|at| list.open.remove(at));
            if evicted.is_some() || !busy {
                break evicted;
            }
            let left = until.saturating_duration_since(now);
            if left.is_zero() {
                return None;
            }
            // Woken when a head thread ends; looked at again every HEAD_POLL anyway, since a busy
            // connection may turn silent and its grace run out meanwhile.
            list = heads
                .freed
                .wait_timeout(list, left.min(HEAD_POLL))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        };
        let id = list.next;
        list.next = list.next.wrapping_add(1);
        // The grace counts from now, not from when the wait began.
        list.open
            .push_back((id, handle, Arc::clone(&state), Instant::now() + grace));
        list.alive += 1;
        drop(list);
        if let Some((_, oldest, _, _)) = evicted {
            // Wakes its reader where the platform does; its state ends it within HEAD_POLL.
            let _ = oldest.shutdown(Shutdown::Both);
        }
        Some(Self {
            heads: Arc::clone(heads),
            id,
            state,
        })
    }

    /// The same head thread for the next head on this connection (the request after a proven
    /// hello), once [`HeadSlot::head_read`] took it out of the open slots: it joins them again as
    /// the newest, with a fresh state and `grace`, and keeps its place among the busy head
    /// threads. So it neither waits for a head thread nor gives its own to a newer connection in
    /// between, and closes no other connection. `None` (the slot given back) only when the socket
    /// cannot be cloned.
    pub fn rearm(mut self, stream: &TcpStream, grace: Duration) -> Option<Self> {
        let handle = stream.try_clone().ok()?;
        let state = Arc::new(HeadState::new());
        let mut list = self.heads.lock();
        let id = list.next;
        list.next = list.next.wrapping_add(1);
        // Gone already after head_read; removed here as well, so a slot never stands in the list
        // twice.
        list.open.retain(|(open, _, _, _)| *open != self.id);
        list.open
            .push_back((id, handle, Arc::clone(&state), Instant::now() + grace));
        drop(list);
        self.id = id;
        self.state = state;
        Some(self)
    }

    /// Reading the head is over, read or failed: this connection leaves the slots a newer one may
    /// take, before its request is looked at or answered, so it is never closed while answered.
    /// `false` when a newer one took its slot first (its stream is closed then).
    pub fn head_read(&self) -> bool {
        let mut list = self.heads.lock();
        let before = list.open.len();
        list.open.retain(|(id, _, _, _)| *id != self.id);
        before != list.open.len() && !self.state.closed()
    }
}

impl Drop for HeadSlot {
    fn drop(&mut self) {
        let mut list = self.heads.lock();
        list.open.retain(|(id, _, _, _)| *id != self.id);
        list.alive = list.alive.saturating_sub(1);
        drop(list);
        self.heads.freed.notify_all();
    }
}

/// Reads with one deadline for all reads together: each read may take only the time left, so a
/// client sending a byte now and then cannot stretch a limit meant for the whole request.
pub struct Deadline<'a> {
    stream: &'a TcpStream,
    until: Instant,
    /// Set while the head is read: bytes leave the socket only while they are held
    /// ([`HeadState`]), and reading stops within [`HEAD_POLL`] once a newer connection took this
    /// one's slot.
    head: Option<Arc<HeadState>>,
}

impl<'a> Deadline<'a> {
    pub fn new(stream: &'a TcpStream, limit: Duration) -> Self {
        Self {
            stream,
            until: Instant::now() + limit,
            head: None,
        }
    }

    /// Reading a head that `state` guards.
    pub fn for_head(stream: &'a TcpStream, limit: Duration, state: Arc<HeadState>) -> Self {
        Self {
            head: Some(state),
            ..Self::new(stream, limit)
        }
    }

    /// A fresh total from now, for the next part of the request.
    pub fn restart(&mut self, limit: Duration) {
        self.until = Instant::now() + limit;
        self.head = None;
    }

    /// A fresh total from now for the next head on the same connection, guarded by `state`.
    pub fn watch_head(&mut self, limit: Duration, state: Arc<HeadState>) {
        self.until = Instant::now() + limit;
        self.head = Some(state);
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.head.as_ref().is_some_and(|head| !head.wait()) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let left = self.until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let slice = match self.head {
                Some(_) => left.min(HEAD_POLL),
                None => left,
            };
            self.stream.set_read_timeout(Some(slice))?;
            let mut stream = self.stream;
            let Some(head) = &self.head else {
                return stream.read(buf);
            };
            // Peeked first, so the bytes stay in the socket until they are held: the accept
            // thread sees them there or sees them held, never neither.
            match stream.peek(buf) {
                Ok(0) => return Ok(0),
                Ok(_) if head.hold() => return stream.read(buf),
                Ok(_) => return Err(io::ErrorKind::ConnectionAborted.into()),
                // The accept thread may switch the socket to non-blocking for a moment.
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::net::{Ipv4Addr, TcpListener};

    fn pair(listener: &TcpListener, port: u16) -> (TcpStream, TcpStream) {
        let client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        (client, listener.accept().unwrap().0)
    }

    #[test]
    fn silent_connections_give_way_to_newer_ones() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(HeadSlots::default());
        let mut clients = Vec::new();
        let (client, first_stream) = pair(&listener, port);
        clients.push(client);
        let first = HeadSlot::take(&heads, &first_stream, Duration::ZERO).unwrap();
        assert!(first.head_read());
        // Every slot taken and then some, with no grace: each newcomer closes the oldest one still
        // reading its head, never the one being answered.
        let mut others = Vec::new();
        for _ in 0..2 * MAX_UNAUTHENTICATED {
            let (client, stream) = pair(&listener, port);
            clients.push(client);
            others.push(HeadSlot::take(&heads, &stream, Duration::ZERO).unwrap());
        }
        assert!(!first.state.closed());
        let evicted = others.iter().find(|slot| slot.state.closed()).unwrap();
        assert!(!evicted.head_read());
    }

    #[test]
    fn within_the_grace_nobody_is_closed() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(HeadSlots::default());
        let mut clients = Vec::new();
        let slots: Vec<HeadSlot> = (0..MAX_UNAUTHENTICATED + 4)
            .map(|_| {
                let (client, stream) = pair(&listener, port);
                clients.push(client);
                HeadSlot::take(&heads, &stream, HEAD_GRACE).unwrap()
            })
            .collect();
        assert!(slots.iter().all(|slot| !slot.state.closed()));
    }

    #[test]
    fn a_connection_whose_head_has_arrived_is_never_closed_as_silent() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(HeadSlots::default());
        let mut clients = Vec::new();
        let head = b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let (mut client, unread_stream) = pair(&listener, port);
        client.write_all(head).unwrap();
        clients.push(client);
        let mut probe = [0u8; 1];
        // Blocks until the bytes are there, so no timing decides the outcome.
        assert_eq!(unread_stream.peek(&mut probe).unwrap(), 1);
        let unread = HeadSlot::take(&heads, &unread_stream, Duration::ZERO).unwrap();
        let mut silent = Vec::new();
        for _ in 0..2 * MAX_UNAUTHENTICATED {
            let (client, stream) = pair(&listener, port);
            clients.push(client);
            silent.push(HeadSlot::take(&heads, &stream, Duration::ZERO).unwrap());
        }
        assert!(silent.iter().any(|slot| slot.state.closed()));
        assert!(unread.head_read());
    }

    #[test]
    fn each_connection_keeps_its_own_grace() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(HeadSlots::default());
        let mut clients = Vec::new();
        let mut take = |grace: Duration| {
            let (client, stream) = pair(&listener, port);
            clients.push(client);
            HeadSlot::take(&heads, &stream, grace).unwrap()
        };
        // The oldest is still within its long grace; a younger one with none gives way first.
        let protected = take(HEAD_GRACE);
        let unprotected = take(Duration::ZERO);
        let rest: Vec<HeadSlot> = (0..MAX_UNAUTHENTICATED).map(|_| take(HEAD_GRACE)).collect();
        assert!(!protected.state.closed());
        assert!(unprotected.state.closed());
        assert!(rest.iter().all(|slot| !slot.state.closed()));
    }

    /// Every head thread busy with a head that has fully arrived, so none may be closed as
    /// silent; the clients are kept so the sockets stay open.
    fn busy_heads(
        listener: &TcpListener,
        port: u16,
        heads: &Arc<HeadSlots>,
    ) -> (Vec<TcpStream>, Vec<HeadSlot>) {
        let mut clients = Vec::new();
        let mut slots = Vec::new();
        for _ in 0..MAX_HEAD_THREADS {
            let (mut client, stream) = pair(listener, port);
            client.write_all(b"POST / HTTP/1.1\r\n").unwrap();
            let mut probe = [0u8; 1];
            // Blocks until the bytes are there, so no timing decides the outcome.
            assert_eq!(stream.peek(&mut probe).unwrap(), 1);
            clients.push(client);
            slots.push(HeadSlot::take(heads, &stream, Duration::ZERO).unwrap());
        }
        (clients, slots)
    }

    /// Second security review, N-C, under load: heads that arrived in full are read at once, so a
    /// newcomer waits for the next free head thread instead of being closed unanswered.
    #[test]
    fn a_newcomer_waits_for_a_head_thread_busy_with_an_arrived_head() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(HeadSlots::default());
        let (_clients, mut busy) = busy_heads(&listener, port, &heads);
        let finished = busy.pop().unwrap();
        let reader = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(finished);
        });
        let (_client, stream) = pair(&listener, port);
        let newcomer = HeadSlot::take(&heads, &stream, HEAD_GRACE);
        reader.join().unwrap();
        assert!(newcomer.is_some());
        assert!(busy.iter().all(|slot| !slot.state.closed()));
    }

    /// Security review N1 and N2: with every head thread busy and none of them silent, the
    /// request after a proven hello keeps its connection's head thread at once, instead of
    /// waiting for one that a new connection may take first.
    #[test]
    fn the_request_after_a_hello_keeps_its_head_thread_without_waiting() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(HeadSlots::default());
        let (_clients, mut busy) = busy_heads(&listener, port, &heads);
        let hello = busy.pop().unwrap();
        let (_hello_client, hello_stream) = pair(&listener, port);
        assert!(hello.head_read());
        let old_id = hello.id;
        // A new connection that would take the hello's head thread the moment it is given back,
        // without a race deciding it: a request that gave its thread up would wait and be closed.
        heads.lock().alive += 1;
        let started = Instant::now();
        let request = hello.rearm(&hello_stream, AFTER_HELLO_GRACE).unwrap();
        // Well below a single wait step: it never waited at all.
        assert!(started.elapsed() < HEAD_POLL, "{:?}", started.elapsed());
        assert_ne!(request.id, old_id);
        assert!(!request.state.closed());
        {
            let mut list = heads.lock();
            assert_eq!(list.alive, MAX_HEAD_THREADS + 1);
            list.alive -= 1;
            assert_eq!(list.open.back().map(|(id, _, _, _)| *id), Some(request.id));
            assert!(list.open.iter().all(|(id, _, _, _)| *id != old_id));
            let entries = list.open.iter().filter(|(id, _, _, _)| *id == request.id);
            assert_eq!(entries.count(), 1);
        }
        assert!(busy.iter().all(|slot| !slot.state.closed()));
        // Given back once, when it ends.
        drop(request);
        let list = heads.lock();
        assert_eq!(list.alive, MAX_HEAD_THREADS - 1);
        assert_eq!(list.open.len(), MAX_HEAD_THREADS - 1);
    }

    /// The request after a hello that stays silent past its grace still gives way to a new
    /// connection while every head thread is busy: keeping the thread does not keep the place.
    #[test]
    fn a_silent_request_after_a_hello_gives_way_to_a_newcomer() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(HeadSlots::default());
        let (_clients, mut busy) = busy_heads(&listener, port, &heads);
        let hello = busy.pop().unwrap();
        let (_hello_client, hello_stream) = pair(&listener, port);
        assert!(hello.head_read());
        let request = hello.rearm(&hello_stream, Duration::ZERO).unwrap();
        let (_new_client, new_stream) = pair(&listener, port);
        let started = Instant::now();
        let newcomer = HeadSlot::take(&heads, &new_stream, HEAD_GRACE);
        assert!(newcomer.is_some());
        assert!(started.elapsed() < HEAD_POLL, "{:?}", started.elapsed());
        assert!(request.state.closed());
        assert!(!request.head_read());
        assert!(busy.iter().all(|slot| !slot.state.closed()));
    }

    /// With every head thread busy, none silent and none ending, a new connection is closed
    /// unanswered once its wait is over.
    #[test]
    fn a_newcomer_is_closed_once_its_wait_for_a_head_thread_is_over() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(HeadSlots::default());
        let (_clients, busy) = busy_heads(&listener, port, &heads);
        let (_client, stream) = pair(&listener, port);
        let started = Instant::now();
        let newcomer = HeadSlot::take(&heads, &stream, HEAD_GRACE);
        let waited = started.elapsed();
        assert!(newcomer.is_none());
        assert!(waited >= MAX_HEAD_WAIT, "{waited:?}");
        assert_eq!(heads.lock().alive, MAX_HEAD_THREADS);
        assert!(busy.iter().all(|slot| !slot.state.closed()));
    }

    #[test]
    fn authenticated_slots_are_counted_and_given_back() {
        let counter = Arc::new(AtomicUsize::new(0));
        let held: Vec<Slot> = (0..MAX_AUTHENTICATED)
            .map(|_| Slot::take(&counter, MAX_AUTHENTICATED).unwrap())
            .collect();
        assert!(Slot::take(&counter, MAX_AUTHENTICATED).is_none());
        drop(held);
        assert_eq!(counter.load(Ordering::SeqCst), 0);
    }
}
