use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use managed::ManagedSlice;

use super::interface::InterfaceInner;
use super::socket_meta::Meta;
use crate::socket::{tcp, AnySocket, PollAt, Socket};
use crate::time::Instant;
use crate::wire::IpEndpoint;

/// aios: for a test kernel: let every socket try to send, and count in `AIOS_MISSED` those that did without being due
pub static AIOS_CHECK: AtomicBool = AtomicBool::new(false);
pub static AIOS_MISSED: AtomicUsize = AtomicUsize::new(0);

/// aios: where the packets for a socket are looked up (`SocketSet::find`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    /// raw, ICMP, DHCP and DNS sockets: few, and each looks at the packet itself
    Other,
    /// A TCP socket that waits for a SYN
    Listen,
    /// The local port
    Udp(u16),
    /// The local and the remote end
    Tcp(IpEndpoint, IpEndpoint),
    /// Takes no packets (a closed TCP socket)
    Closed,
}

impl Key {
    fn of(socket: &Socket) -> Key {
        match socket {
            Socket::Tcp(s) => match (s.state(), s.local_endpoint(), s.remote_endpoint()) {
                (tcp::State::Closed, ..) => Key::Closed,
                (_, Some(local), Some(remote)) => Key::Tcp(local, remote),
                _ => Key::Listen,
            },
            Socket::Udp(s) => Key::Udp(s.endpoint().port),
            _ => Key::Other,
        }
    }
}

/// aios: the tables that spare a walk over every socket for every packet. A socket that somebody could have changed (all
/// that got a `&mut` to it) is in `stale`, and `settle` looks at it again before the tables are used.
#[derive(Debug, Default)]
struct Index {
    keys: BTreeSet<(Key, usize)>,
    /// When a socket has something to do next (`PollAt::Now` is 0)
    due: BTreeSet<(Instant, usize)>,
    stale: Vec<usize>,
    /// Sockets whose packets wait for neighbor discovery
    waiting: BTreeSet<usize>,
    /// Empty slots
    free: Vec<usize>,
    /// Sockets that a packet or a timer changed, since `take_touched`
    touched: Vec<SocketHandle>,
}

/// aios: what the tables of `Index` hold about a socket
#[derive(Debug, Default)]
struct Placed {
    key: Option<Key>,
    due: Option<Instant>,
    stale: bool,
    touched: bool,
}

/// Opaque struct with space for storing one socket.
///
/// This is public so you can use it to allocate space for storing
/// sockets when creating an Interface.
#[derive(Debug, Default)]
pub struct SocketStorage<'a> {
    /// aios: boxed (an item takes 2.7 KB): thousands of sockets are no single block that every growth copies, and what
    /// they took goes back when they are gone
    inner: Option<Box<Item<'a>>>,
}

impl<'a> SocketStorage<'a> {
    pub const EMPTY: Self = Self { inner: None };
}

/// An item of a socket set.
#[derive(Debug)]
pub(crate) struct Item<'a> {
    pub(crate) meta: Meta,
    pub(crate) socket: Socket<'a>,
    at: Placed,
}

/// A handle, identifying a socket in an Interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct SocketHandle(usize);

impl SocketHandle {
    /// aios: the slot in the set, for a table beside it
    pub fn index(&self) -> usize {
        self.0
    }
}

impl fmt::Display for SocketHandle {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// An extensible set of sockets.
///
/// The lifetime `'a` is used when storing a `Socket<'a>`.  If you're using
/// owned buffers for your sockets (passed in as `Vec`s) you can use
/// `SocketSet<'static>`.
#[derive(Debug)]
pub struct SocketSet<'a> {
    sockets: ManagedSlice<'a, SocketStorage<'a>>,
    index: Index,
}

impl<'a> SocketSet<'a> {
    /// Create a socket set using the provided storage.
    pub fn new<SocketsT>(sockets: SocketsT) -> SocketSet<'a>
    where
        SocketsT: Into<ManagedSlice<'a, SocketStorage<'a>>>,
    {
        let sockets = sockets.into();
        // aios: the first slots are taken first
        let free = (0..sockets.len()).rev().filter(|&i| sockets[i].inner.is_none()).collect();
        let index = Index { free, ..Index::default() };
        let mut set = SocketSet { sockets, index };
        for i in 0..set.sockets.len() {
            set.stale(i);
        }
        set
    }

    /// Add a socket to the set, and return its handle.
    ///
    /// # Panics
    /// This function panics if the storage is fixed-size (not a `Vec`) and is full.
    pub fn add<T: AnySocket<'a>>(&mut self, socket: T) -> SocketHandle {
        fn put<'a>(index: usize, slot: &mut SocketStorage<'a>, socket: Socket<'a>) -> SocketHandle {
            net_trace!("[{}]: adding", index);
            let handle = SocketHandle(index);
            let mut meta = Meta::default();
            meta.handle = handle;
            *slot = SocketStorage {
                inner: Some(Box::new(Item { meta, socket, at: Placed::default() })),
            };
            handle
        }

        let socket = socket.upcast();

        if let Some(index) = self.index.free.pop() {
            let handle = put(index, &mut self.sockets[index], socket);
            self.stale(index);
            return handle;
        }

        let handle = match &mut self.sockets {
            ManagedSlice::Borrowed(_) => panic!("adding a socket to a full SocketSet"),
            #[cfg(feature = "alloc")]
            ManagedSlice::Owned(sockets) => {
                sockets.push(SocketStorage { inner: None });
                let index = sockets.len() - 1;
                put(index, &mut sockets[index], socket)
            }
        };
        self.stale(handle.0);
        handle
    }

    /// Get a socket from the set by its handle, as mutable.
    ///
    /// # Panics
    /// This function may panic if the handle does not belong to this socket set
    /// or the socket has the wrong type.
    pub fn get<T: AnySocket<'a>>(&self, handle: SocketHandle) -> &T {
        match self.sockets[handle.0].inner.as_ref() {
            Some(item) => {
                T::downcast(&item.socket).expect("handle refers to a socket of a wrong type")
            }
            None => panic!("handle does not refer to a valid socket"),
        }
    }

    /// Get a mutable socket from the set by its handle, as mutable.
    ///
    /// # Panics
    /// This function may panic if the handle does not belong to this socket set
    /// or the socket has the wrong type.
    pub fn get_mut<T: AnySocket<'a>>(&mut self, handle: SocketHandle) -> &mut T {
        self.stale(handle.0);
        match self.sockets[handle.0].inner.as_mut() {
            Some(item) => T::downcast_mut(&mut item.socket)
                .expect("handle refers to a socket of a wrong type"),
            None => panic!("handle does not refer to a valid socket"),
        }
    }

    /// aios: Whether what the socket has to send waits for neighbor discovery.
    ///
    /// # Panics
    /// This function may panic if the handle does not belong to this socket set.
    pub fn neighbor_pending(&self, handle: SocketHandle) -> bool {
        self.sockets[handle.0]
            .inner
            .as_ref()
            .is_some_and(|item| item.meta.neighbor_pending())
    }

    /// aios: the state of a TCP socket (None: not one, or gone)
    pub fn tcp_state(&self, handle: SocketHandle) -> Option<tcp::State> {
        self.sockets.get(handle.0)?.inner.as_ref()?.socket.tcp_state()
    }

    /// Remove a socket from the set, without changing its state.
    ///
    /// # Panics
    /// This function may panic if the handle does not belong to this socket set.
    pub fn remove(&mut self, handle: SocketHandle) -> Socket<'a> {
        net_trace!("[{}]: removing", handle.0);
        match self.sockets[handle.0].inner.take() {
            Some(item) => {
                // aios: (what is left in `stale` and `touched` finds an empty slot, or the next socket there)
                if let Some(k) = item.at.key {
                    self.index.keys.remove(&(k, handle.0));
                }
                if let Some(t) = item.at.due {
                    self.index.due.remove(&(t, handle.0));
                }
                self.index.waiting.remove(&handle.0);
                self.index.free.push(handle.0);
                item.socket
            }
            None => panic!("handle does not refer to a valid socket"),
        }
    }

    /// Get an iterator to the inner sockets.
    pub fn iter(&self) -> impl Iterator<Item = (SocketHandle, &Socket<'a>)> {
        self.items().map(|i| (i.meta.handle, &i.socket))
    }

    /// Get a mutable iterator to the inner sockets.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (SocketHandle, &mut Socket<'a>)> {
        for i in 0..self.sockets.len() {
            self.stale(i);
        }
        self.sockets
            .iter_mut()
            .filter_map(|x| x.inner.as_deref_mut())
            .map(|i| (i.meta.handle, &mut i.socket))
    }

    /// Iterate every socket in this set.
    pub(crate) fn items(&self) -> impl Iterator<Item = &Item<'a>> + '_ {
        self.sockets.iter().filter_map(|x| x.inner.as_deref())
    }

    /// aios: `f` for the sockets that `which` picks (`iter_mut` looks again at every one)
    pub fn change(&mut self, which: impl Fn(&Socket<'a>) -> bool, f: impl Fn(&mut Socket<'a>)) {
        for i in 0..self.sockets.len() {
            if self.sockets[i].inner.as_ref().is_some_and(|x| which(&x.socket)) {
                self.stale(i);
                self.sockets[i].inner.iter_mut().for_each(|x| f(&mut x.socket));
            }
        }
    }

    /// aios: somebody may change socket `i`
    fn stale(&mut self, i: usize) {
        if let Some(item) = self.sockets[i].inner.as_mut().filter(|x| !x.at.stale) {
            item.at.stale = true;
            self.index.stale.push(i);
        }
    }

    /// aios: look again at the sockets that wait for neighbor discovery: it may have an answer, or have failed
    pub(crate) fn ask_neighbors(&mut self) {
        for i in core::mem::take(&mut self.index.waiting) {
            self.stale(i);
        }
    }

    /// aios: put the sockets that may have changed where they belong in the tables
    pub(crate) fn settle(&mut self, cx: &mut InterfaceInner) {
        while let Some(i) = self.index.stale.pop() {
            let Some(item) = self.sockets[i].inner.as_mut() else {
                continue;
            };
            item.at.stale = false;
            let key = Key::of(&item.socket);
            if item.at.key != Some(key) {
                if let Some(old) = item.at.key.replace(key) {
                    self.index.keys.remove(&(old, i));
                }
                self.index.keys.insert((key, i));
            }
            let at = item.socket.poll_at(cx);
            let due = match item.meta.poll_at(at, |a| cx.has_neighbor(&a)) {
                PollAt::Ingress => None,
                PollAt::Time(t) => Some(t),
                PollAt::Now => Some(Instant::ZERO),
            };
            if item.at.due != due {
                if let Some(old) = core::mem::replace(&mut item.at.due, due) {
                    self.index.due.remove(&(old, i));
                }
                if let Some(new) = due {
                    self.index.due.insert((new, i));
                }
            }
            if item.meta.neighbor_pending() {
                self.index.waiting.insert(i);
            } else {
                self.index.waiting.remove(&i);
            }
        }
    }

    /// aios: the first socket under `key`, in the order of the set, that `f` takes. The set must be settled.
    pub(crate) fn find(
        &mut self,
        key: Key,
        mut f: impl FnMut(&mut Socket<'a>) -> bool,
    ) -> Option<&mut Socket<'a>> {
        let mut from = 0;
        loop {
            let &(_, i) = self
                .index
                .keys
                .range((key, from)..=(key, usize::MAX))
                .next()?;
            from = i + 1;
            if f(&mut self.sockets[i].inner.as_mut()?.socket) {
                self.touch(SocketHandle(i));
                return self.sockets[i].inner.as_mut().map(|x| &mut x.socket);
            }
        }
    }

    /// aios: `f` for every socket under `key`; true if it changed the socket
    pub(crate) fn each(&mut self, key: Key, mut f: impl FnMut(&mut Socket<'a>) -> bool) {
        let mut from = 0;
        while let Some(&(_, i)) = self
            .index
            .keys
            .range((key, from)..=(key, usize::MAX))
            .next()
        {
            from = i + 1;
            if self.sockets[i]
                .inner
                .as_mut()
                .is_some_and(|x| f(&mut x.socket))
            {
                self.touch(SocketHandle(i));
            }
        }
    }

    /// aios: the sockets that have something to do at `now`, in the order of the set. The set must be settled.
    pub(crate) fn due(&self, now: Instant) -> Vec<SocketHandle> {
        let mut v: Vec<SocketHandle> = self
            .index
            .due
            .iter()
            .take_while(|x| x.0 <= now)
            .map(|x| SocketHandle(x.1))
            .collect();
        if AIOS_CHECK.load(Ordering::Relaxed) {
            return self.items().map(|x| x.meta.handle).collect();
        }
        v.sort_unstable();
        v
    }

    /// aios: AIOS_CHECK: a socket sent something at `now`
    pub(crate) fn check_due(&self, handle: SocketHandle, now: Instant) {
        let at = self.sockets[handle.0].inner.as_ref().and_then(|x| x.at.due);
        if at.is_none_or(|t| t > now) {
            AIOS_MISSED.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// aios: AIOS_CHECK: a socket sent nothing. If it was not due, only this check asked it: it must have changed no timer
    pub(crate) fn check_same(&self, handle: SocketHandle, cx: &mut InterfaceInner) {
        if !AIOS_CHECK.load(Ordering::Relaxed) {
            return;
        }
        let Some(item) = self.sockets[handle.0].inner.as_ref() else {
            return;
        };
        if item.at.due.is_none() && !matches!(item.socket.poll_at(cx), PollAt::Ingress) {
            AIOS_MISSED.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// aios: when a socket has something to do next. The set must be settled.
    pub(crate) fn next_due(&self) -> Option<Instant> {
        self.index.due.first().map(|x| x.0)
    }

    /// aios: a socket that the interface lets send
    pub(crate) fn item_mut(&mut self, handle: SocketHandle) -> Option<&mut Item<'a>> {
        self.stale(handle.0);
        self.sockets[handle.0].inner.as_deref_mut()
    }

    /// aios: a packet or a timer changed the socket: for `take_touched`
    pub(crate) fn touch(&mut self, handle: SocketHandle) {
        self.stale(handle.0);
        if let Some(item) = self.sockets[handle.0].inner.as_mut().filter(|x| !x.at.touched) {
            item.at.touched = true;
            self.index.touched.push(handle);
        }
    }

    /// aios: the sockets that the interface changed since the last time (it took a packet for them, sent a datagram of
    /// theirs, or a timer ended them), so that only who waits for them is woken
    pub fn take_touched(&mut self) -> Vec<SocketHandle> {
        let mut v = core::mem::take(&mut self.index.touched);
        v.retain(|h| {
            self.sockets[h.0]
                .inner
                .as_mut()
                .is_some_and(|x| core::mem::take(&mut x.at.touched))
        });
        v
    }
}
