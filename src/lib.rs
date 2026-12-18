//! One jaccl-rs backend for native Apple RDMA, Linux Thunderbolt UC and TCP.

mod buffer;
#[path = "../kernel/frame.rs"]
pub mod frame;
mod port;
mod region;
mod sender;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, TcpStream};
use std::ptr::NonNull;

use jaccl_rs::{Backend, Destination, Error, Link, RdmaBackend, RdmaLink, Result, wire};
use librdma_rs::Gid;

use buffer::Host;
pub use buffer::{Buffer, Frozen};
use port::Port;
pub use region::{Flight, Region};

// A successful userspace reservation must always fit the kernel ring.
const _: () = assert!(wire::MAX_POSTED_FRAMES <= frame::DEPTH);

/// Transport per local edge, selected during setup.
enum Edge {
    Apple(String),
    #[cfg(target_os = "linux")]
    Service(String, Ipv4Addr),
    Streams(VecDeque<TcpStream>),
}

/// Device names are local. Peers can use different operating systems and names.
#[derive(Default)]
pub struct Fabric {
    edges: HashMap<String, Edge>,
    apple: Option<RdmaBackend>,
}

impl Fabric {
    /// Open paths in shared edge-key order before concurrent rank setup.
    /// Both hosts supply the same keys for edges sharing a cable. Device names
    /// are local. Give each resulting queue to ChannelSetBuilder::connect_with.
    pub fn reserve<K: Ord>(&mut self, edges: BTreeMap<K, &str>) -> Result<BTreeMap<K, Queue>> {
        edges
            .into_iter()
            .map(|(key, name)| Ok((key, self.open(name)?)))
            .collect()
    }

    /// Use the native macOS provider on this edge.
    pub fn apple(&mut self, name: &str, device: &str) {
        self.edges.insert(name.into(), Edge::Apple(device.into()));
    }

    /// Route a peer through its bound Thunderbolt service and the local TB IPv4 address.
    #[cfg(target_os = "linux")]
    pub fn service(&mut self, name: &str, path: &str, address: Ipv4Addr) {
        self.edges
            .insert(name.into(), Edge::Service(path.into(), address));
    }

    /// Supply connected TCP data streams in channel creation order.
    pub fn streams(&mut self, name: &str, streams: impl IntoIterator<Item = TcpStream>) {
        self.edges
            .insert(name.into(), Edge::Streams(streams.into_iter().collect()));
    }
}

/// Convert device errors into transfer errors, separate from JACCL control errors.
fn transfer(error: io::Error) -> Error {
    Error::Transfer(error.to_string())
}

impl Backend for Fabric {
    type Link = Queue;

    fn open(&mut self, name: &str) -> Result<Queue> {
        let (port, qpn, address) = match self.edges.get_mut(name) {
            Some(Edge::Apple(device)) => {
                let provider = match &mut self.apple {
                    Some(provider) => provider,
                    None => self.apple.insert(RdmaBackend::new()?),
                };
                let link = provider.open(device)?;
                return Ok(Queue(Engine::Native(Box::new(link))));
            }
            #[cfg(target_os = "linux")]
            Some(Edge::Service(path, addr)) => {
                let (port, qpn) = Port::device(path).map_err(transfer)?;
                (port, qpn, *addr)
            }
            Some(Edge::Streams(streams)) => {
                let socket = streams
                    .pop_front()
                    .ok_or_else(|| Error::Config(format!("no stream left for {name}")))?;
                (Port::tcp(socket).map_err(transfer)?, 0, Ipv4Addr::LOCALHOST)
            }
            None => return Err(Error::Config(format!("unknown edge {name}"))),
        };
        let local = Destination {
            local_id: 0,
            queue_pair_number: qpn,
            packet_sequence_number: wire::PSN as i32,
            gid: Gid::from_bytes(address.to_ipv6_mapped().octets()),
        };
        Ok(Queue(Engine::Staged(Box::new(Staged {
            port,
            local,
            state: State::Open,
            tx: Pending::default(),
            rx: Pending::default(),
            prefer_rx: true,
        }))))
    }
}

/// One bounded work queue. The buffers own all pending data.
struct Pending<B> {
    items: VecDeque<(B, u64)>,
    frames: usize,
}

impl<B> Default for Pending<B> {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            frames: 0,
        }
    }
}

impl<B> Pending<B> {
    /// Account in descriptors as well as messages.
    fn push(&mut self, buf: B, tag: u64, len: usize, depth: u32) -> Result<()> {
        let n =
            frame::count(len).ok_or_else(|| Error::InvalidArgument("invalid UC length".into()))?;
        if self.items.len() >= depth as usize || self.frames + n > wire::MAX_POSTED_FRAMES {
            return Err(Error::Transfer("UC queue full".into()));
        }
        self.frames += n;
        self.items.push_back((buf, tag));
        Ok(())
    }

    /// Retire the submitted capacity, including the short final frame.
    fn retire(&mut self, capacity: usize) -> (B, u64) {
        self.frames -= capacity.div_ceil(frame::BYTES);
        self.items.pop_front().expect("completed the front item")
    }
}

/// A failed UC link must be recreated.
#[derive(PartialEq)]
enum State {
    Open,
    Ready,
    Connected,
    Failed,
}

/// One concrete link type for every edge of a channel set.
pub struct Queue(Engine);

impl Queue {
    /// Release a queue and report Linux service disconnect errors. Call after
    /// verifying delivery. This is not a remote acknowledgement.
    pub fn close(self) -> Result<()> {
        #[cfg(target_os = "linux")]
        if let Engine::Staged(staged) = &self.0
            && let Port::Device(device) = &staged.port
        {
            device.stop().map_err(transfer)?;
        }
        Ok(())
    }
}

/// Device choice is per link. The native leg keeps its own queue and buffer grants.
enum Engine {
    Native(Box<RdmaLink>),
    Staged(Box<Staged>),
}

/// Collect the provider domains that must share the same allocation.
fn native_links<'a>(links: &[&'a Queue]) -> Vec<&'a RdmaLink> {
    links
        .iter()
        .filter_map(|link| match &link.0 {
            Engine::Native(native) => Some(native.as_ref()),
            Engine::Staged(_) => None,
        })
        .collect()
}

/// Host staging for character-device and stream transports.
struct Staged {
    port: Port,
    local: Destination,
    state: State,
    tx: Pending<usize>,
    rx: Pending<Buffer>,
    prefer_rx: bool,
}

impl Staged {
    /// Enforce connection transitions before handing work to the device.
    fn require(&self, state: State) -> Result<()> {
        if self.state != state {
            return Err(Error::Transfer("unexpected queue state".into()));
        }
        Ok(())
    }

    /// Try both directions, alternating on success to avoid starving a receive.
    fn advance(
        &mut self,
        complete: &mut impl FnMut(u64, Option<(Buffer, usize)>),
    ) -> io::Result<bool> {
        for receive in [self.prefer_rx, !self.prefer_rx] {
            if receive {
                if let Some((buf, _)) = self.rx.items.front_mut() {
                    let capacity = buf.len();
                    if let Some(n) = self.port.receive(buf)? {
                        let (buf, tag) = self.rx.retire(capacity);
                        self.prefer_rx = false;
                        complete(tag, Some((buf, n)));
                        return Ok(true);
                    }
                }
            } else if let Some((buf, _)) = self.tx.items.front() {
                let capacity = *buf;
                let later = self.tx.frames - capacity.div_ceil(frame::BYTES);
                if self.port.completed(later)? {
                    let (_, tag) = self.tx.retire(capacity);
                    self.prefer_rx = true;
                    complete(tag, None);
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Prepare the queue for its destination exchange.
    fn init(&mut self) -> Result<()> {
        self.require(State::Open)?;
        self.state = State::Ready;
        Ok(())
    }

    /// Bind to the exchanged peer and start independent transmit progress.
    fn connect(&mut self, remote: &Destination) -> Result<()> {
        self.require(State::Ready)?;
        self.state = State::Failed;
        self.port
            .connect(remote.queue_pair_number)
            .map_err(transfer)?;
        self.state = State::Connected;
        Ok(())
    }

    /// Surface driver or stream failure even when no work is pending.
    fn check(&self) -> Result<()> {
        self.require(State::Connected)?;
        self.port.check().map_err(transfer)
    }

    /// Reserve the tag before posting the buffer to its transport.
    fn post_send(&mut self, buf: &Frozen, tag: u64) -> Result<()> {
        self.require(State::Connected)?;
        self.tx.push(buf.len(), tag, buf.len(), wire::MAX_SEND_WR)?;
        if let Err(err) = self.port.post(buf) {
            self.state = State::Failed;
            return Err(transfer(err));
        }
        Ok(())
    }

    /// Retain the complete posted capacity until a message arrives.
    fn post_recv(&mut self, buf: Buffer, tag: u64) -> Result<()> {
        self.require(State::Connected)?;
        let len = buf.len();
        self.rx.push(buf, tag, len, wire::MAX_RECV_WR)
    }

    /// Report only completed messages. A broken transport poisons the queue.
    fn poll(
        &mut self,
        max: usize,
        mut complete: impl FnMut(u64, Option<(Buffer, usize)>),
    ) -> Result<usize> {
        self.require(State::Connected)?;
        let mut done = 0;
        while done < max {
            match self.advance(&mut complete) {
                Ok(true) => done += 1,
                Ok(false) => break,
                Err(err) => {
                    self.state = State::Failed;
                    return Err(transfer(err));
                }
            }
        }
        Ok(done)
    }
}

impl Link for Queue {
    type Buf = Buffer;
    type Frozen = Frozen;

    fn alloc(links: &[&Self], len: usize) -> Result<Buffer> {
        let native = native_links(links);
        if native.is_empty() {
            Ok(Buffer::zeroed(len))
        } else {
            RdmaLink::alloc(&native, len).map(Buffer::Native)
        }
    }

    unsafe fn register<O: Send + 'static>(
        links: &[&Self],
        base: NonNull<u8>,
        len: usize,
        owner: O,
    ) -> Result<Buffer> {
        let native = native_links(links);
        // SAFETY: both strategies retain the exclusive range and its owner as required by Link.
        unsafe {
            if native.is_empty() {
                Ok(Buffer::Host(Host::owned(base, len, owner)))
            } else {
                RdmaLink::register(&native, base, len, owner).map(Buffer::Native)
            }
        }
    }

    fn split(buf: Buffer, mid: usize) -> (Buffer, Buffer) {
        buf.split(mid)
    }
    fn unsplit(head: Buffer, tail: Buffer) -> Result<Buffer, (Buffer, Buffer)> {
        head.join(tail)
    }
    fn freeze(buf: Buffer) -> Frozen {
        buf.freeze()
    }
    fn try_thaw(buf: Frozen) -> Result<Buffer, Frozen> {
        buf.try_thaw()
    }

    fn can_post(&self, buf: &Buffer) -> bool {
        match (&self.0, buf) {
            (Engine::Staged(_), _) => true,
            (Engine::Native(link), Buffer::Native(buf)) => link.can_post(buf),
            _ => false,
        }
    }

    fn posted_frames(&self) -> (usize, usize) {
        match &self.0 {
            Engine::Staged(_) => (wire::MAX_POSTED_FRAMES, wire::MAX_POSTED_FRAMES),
            Engine::Native(link) => link.posted_frames(),
        }
    }

    fn destination(&self) -> Result<Destination> {
        match &self.0 {
            Engine::Staged(link) => Ok(link.local),
            Engine::Native(link) => link.destination(),
        }
    }

    fn init(&mut self) -> Result<()> {
        match &mut self.0 {
            Engine::Staged(link) => link.init(),
            Engine::Native(link) => link.init(),
        }
    }

    fn connect(&mut self, remote: &Destination) -> Result<()> {
        match &mut self.0 {
            Engine::Staged(link) => link.connect(remote),
            Engine::Native(link) => link.connect(remote),
        }
    }

    fn check(&self) -> Result<()> {
        match &self.0 {
            Engine::Staged(link) => link.check(),
            Engine::Native(link) => link.check(),
        }
    }

    fn post_send(&mut self, buf: &Frozen, tag: u64) -> Result<()> {
        match (&mut self.0, buf) {
            (Engine::Staged(link), buf) => link.post_send(buf, tag),
            (Engine::Native(link), Frozen::Native(buf)) => link.post_send(buf, tag),
            _ => Err(Error::InvalidArgument(
                "send buffer lacks native registration".into(),
            )),
        }
    }

    fn post_recv(&mut self, buf: Buffer, tag: u64) -> Result<()> {
        match (&mut self.0, buf) {
            (Engine::Staged(link), buf) => link.post_recv(buf, tag),
            (Engine::Native(link), Buffer::Native(buf)) => link.post_recv(buf, tag),
            _ => Err(Error::InvalidArgument(
                "receive buffer lacks native registration".into(),
            )),
        }
    }

    fn poll(
        &mut self,
        max: usize,
        mut complete: impl FnMut(u64, Option<(Buffer, usize)>),
    ) -> Result<usize> {
        match &mut self.0 {
            Engine::Staged(link) => link.poll(max, complete),
            Engine::Native(link) => link.poll(max, |tag, recv| {
                complete(tag, recv.map(|(buf, n)| (Buffer::Native(buf), n)));
            }),
        }
    }
}
