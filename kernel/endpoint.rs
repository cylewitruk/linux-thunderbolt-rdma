// SPDX-License-Identifier: GPL-2.0
//! File ownership, ordered domain work and the mapped transfer boundary.
//! Lock order is peer then endpoint. No worker needs the peer lock.

use core::{mem, ptr};
use kernel::bindings;
use kernel::error::to_result;
use kernel::page::PAGE_SIZE;
use kernel::prelude::*;
use kernel::sync::{Arc, ArcBorrow, CondVar, Mutex, new_condvar, new_mutex};
use kernel::workqueue::{Queue, Work, WorkItem, impl_has_work, new_work};

use crate::frame::{self, BYTES, DEPTH};
use crate::path::{Path, RawArena, RawRing, Span, XDomain};

/// Only the file bridge inspects VMA fields under mmap_lock.
#[repr(C)]
struct Vma {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn tb_xdomain_alloc_out_hopid(xd: *mut XDomain, first: i32) -> i32;
    fn tb_xdomain_release_out_hopid(xd: *mut XDomain, id: i32);
    fn uc_queue(xd: *mut XDomain) -> *mut bindings::workqueue_struct;
    fn uc_pausing() -> bool;
    fn uc_map_pages(ring: *mut RawRing, vma: *mut Vma, area: *mut *mut RawArena) -> i32;
    fn uc_unmap_pages(area: *mut RawArena);
    fn uc_free_pages(area: *mut RawArena);
}

/// One service registration. Old files can survive removal or a suspend cycle.
#[pin_data]
struct Peer {
    /// None prevents both reservations and new domain work.
    #[pin]
    online: Mutex<Option<Online>>,
}

/// Only present while the service owns a live domain.
struct Online {
    /// Borrowed from the service until it finishes draining this set.
    domain: *mut XDomain,
    /// Keeps endpoints alive through removal even during concurrent close.
    files: KVec<Arc<Endpoint>>,
}

// SAFETY: peer mutex protects the domain borrow. Removal detaches the
// complete set and drains it before the service releases the domain.
unsafe impl Send for Online {}

impl Online {
    /// Queue a transition while removal is excluded. A pending invocation
    /// already owns a reference and will observe the transition under io.
    fn submit(&self, ep: &Arc<Endpoint>) {
        // SAFETY: the live domain owns its ordered workqueue.
        let queue = unsafe { Queue::from_raw(uc_queue(self.domain)) };
        let _ = queue.enqueue(ep.clone());
    }

    /// Reserve the ID and rings together, unwinding in reverse on any failure.
    fn open(&mut self, peer: Arc<Peer>, first: i32) -> Result<KBox<OpenFile>> {
        // SAFETY: read-only snapshot of the notifier flag under the peer lock.
        if unsafe { uc_pausing() } {
            return Err(ENODEV);
        }
        self.files.reserve(1, GFP_KERNEL)?;

        // SAFETY: the service holds this domain until offline returns.
        let id = unsafe { tb_xdomain_alloc_out_hopid(self.domain, first) };
        to_result(id)?;
        let output = Output {
            domain: self.domain,
            id,
            first,
        };
        // SAFETY: io owns the path before the output and drops them in that order.
        let path = unsafe { Path::reserve(self.domain, id) }.map_err(|rc| {
            pr_info!("ring reservation failed output={} rc={}\n", id, rc);
            Error::from_errno(rc)
        })?;
        let state = State {
            phase: Phase::Idle(path),
            output: Some(output),
            tx: None,
            rx: None,
        };
        let ep = Arc::pin_init(
            pin_init!(Endpoint {
                io <- new_mutex!(state),
                done <- new_condvar!(),
                work <- new_work!("tb_uc::configure"),
            }),
            GFP_KERNEL,
        )?;
        let file = KBox::new(OpenFile { peer, ep }, GFP_KERNEL)?;
        self.files.push(file.ep.clone(), GFP_KERNEL)?;
        Ok(file)
    }
}

/// One advertised outbound HopID. A failed handshake retains its reservation.
struct Output {
    /// Borrowed until retirement, including the firmware handshake.
    domain: *mut XDomain,
    /// Locally allocated path number.
    id: i32,
    /// Apply the same IP reservation to both directions (-1 means any).
    first: i32,
}

// SAFETY: unique reservation, released once while the domain is live.
unsafe impl Send for Output {}

impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: only constructed for a successful allocation.
        unsafe { tb_xdomain_release_out_hopid(self.domain, self.id) };
    }
}

/// File-owned allocation. VMAs pin the file even after the last fd closes.
struct Arena {
    /// C owns the page layout and DMA metadata.
    raw: *mut RawArena,
    /// Bytes addressable by descriptors, excluding page rounding.
    usable: usize,
}

// SAFETY: the allocation is stable and has no thread affinity. Only its
// handle moves. Rust never forms a reference to the shared payload.
unsafe impl Send for Arena {}

impl Drop for Arena {
    fn drop(&mut self) {
        // SAFETY: final file release has drained both rings and all VMAs.
        unsafe { uc_free_pages(self.raw) };
    }
}

impl Arena {
    /// Validate the complete post before submitting its first frame.
    fn span(&self, offset: usize, len: usize, write: bool) -> Result<Span> {
        if len == 0
            || len > self.usable
            || offset > self.usable - len
            || offset % BYTES != 0
            || (!write && len % BYTES != 0)
        {
            return Err(EINVAL);
        }
        // SAFETY: range checked above. State retains both arenas past retirement.
        Ok(unsafe { Span::new(self.raw, offset) })
    }
}

/// A path is owned either by one phase or by a running worker, never both.
enum Phase {
    /// Idle rings, RX mode can still change.
    Idle(KBox<Path>),
    /// RX mode frozen. Work has not started yet.
    Queued(KBox<Path>, u32),
    /// The worker owns both rings during the handshake.
    Connecting,
    /// All data operations are available.
    Active(KBox<Path>),
    /// Setup failed. The original errno is observable through data calls.
    Failed(Error),
    /// STOP requested, eligible for takeover by removal.
    Closing(KBox<Path>),
    /// Exactly one caller is draining the rings.
    Retiring,
    /// STOP is idempotent, including on firmware failure.
    Retired(i32),
}

impl Phase {
    /// Borrow the active path or report the original setup failure.
    fn active(&mut self) -> Result<&mut Path> {
        match self {
            Self::Active(path) => Ok(path),
            Self::Failed(rc) => Err(*rc),
            Self::Closing(_) | Self::Retiring | Self::Retired(_) => Err(ENODEV),
            _ => Err(Error::from_errno(-(bindings::ENOTCONN as i32))),
        }
    }
}

/// All mutable endpoint data, including the choice of mapped RX.
struct State {
    /// Declared before output so allocation failures unwind in order.
    phase: Phase,
    /// Taken by the retiring owner and released after the last ring.
    output: Option<Output>,
    /// Optional transmit storage.
    tx: Option<Arena>,
    /// Optional explicit receive storage.
    rx: Option<Arena>,
}

impl State {
    /// Advertise the local path through handshake failure, until STOP.
    fn id(&self) -> Result<i32> {
        match self.phase {
            Phase::Closing(_) | Phase::Retiring | Phase::Retired(_) => Err(ENODEV),
            _ => self.output.as_ref().map(|output| output.id).ok_or(ENODEV),
        }
    }

    /// Submit or poll a single operation. Only this endpoint is locked.
    fn transfer(
        &mut self,
        data: *mut u8,
        len: usize,
        write: bool,
        offset: Option<usize>,
    ) -> Result<i32> {
        let path = self.phase.active()?;
        let span = if let Some(offset) = offset {
            let area = if write { &self.tx } else { &self.rx };
            Some(area.as_ref().ok_or(EINVAL)?.span(offset, len, write)?)
        } else {
            None
        };
        Ok(path.transfer(data, len, write, span.as_ref()))
    }

    /// Choose the DMA device while the endpoint lock keeps its ring alive.
    ///
    /// # Safety
    /// The bridge passes a fresh, writable shared VMA of exactly len bytes.
    unsafe fn map(&mut self, vma: *mut Vma, len: usize, rx: bool) -> Result {
        if len > (DEPTH * BYTES).next_multiple_of(PAGE_SIZE) {
            return Err(EINVAL);
        }
        self.id()?;
        let path = match &mut self.phase {
            Phase::Idle(path) => &**path,
            _ if rx => return Err(EBUSY),
            phase => &*phase.active()?,
        };
        let slot = if rx { &mut self.rx } else { &mut self.tx };
        if slot.is_some() {
            return Err(EBUSY);
        }

        let mut raw = ptr::null_mut();
        // SAFETY: the VMA is validated by mmap and the reserved path is locked.
        to_result(unsafe { uc_map_pages(path.tx_ring(), vma, &mut raw) })?;
        *slot = Some(Arena {
            raw,
            usable: len.min(DEPTH * BYTES),
        });
        Ok(())
    }
}

/// A pinned worker owns its own reference until the callback returns.
#[pin_data]
struct Endpoint {
    /// Serializes state transitions and nonblocking transfers.
    #[pin]
    io: Mutex<State>,
    /// Waiters observe completion after the output ID has been released.
    #[pin]
    done: CondVar,
    /// Ordered alongside XDomain unplug.
    #[pin]
    work: Work<Self>,
}

impl_has_work! { impl HasWork<Self> for Endpoint { self.work } }

impl Endpoint {
    /// Wait from process context only, without holding either mutex.
    fn flush(&self) {
        // SAFETY: the Arc pins this initialized work for the whole call.
        unsafe { bindings::flush_work(Work::raw_get(&self.work)) };
    }

    /// Take over pending work on removal. Never flush the domain's own queue.
    /// A queue callback cannot observe Connecting because the same ordered
    /// queue runs activation. Other callers wait without holding domain locks.
    fn retire(&self) -> i32 {
        let mut state = self.io.lock();
        while matches!(state.phase, Phase::Connecting | Phase::Retiring) {
            self.done.wait(&mut state);
        }
        if let Phase::Retired(rc) = state.phase {
            return rc;
        }
        let previous = mem::replace(&mut state.phase, Phase::Retiring);
        let output = state.output.take();
        drop(state);

        // Quiesce descriptors and finish the firmware exchange outside both locks.
        let rc = match previous {
            Phase::Active(mut path) | Phase::Closing(mut path) => path.disconnect(),
            other => {
                drop(other);
                0
            }
        };
        drop(output);

        let mut state = self.io.lock();
        for area in [state.tx.as_ref(), state.rx.as_ref()].into_iter().flatten() {
            // SAFETY: all descriptors are drained. Only the CPU pages
            // remain accessible through the file after this transition.
            unsafe { uc_unmap_pages(area.raw) };
        }
        state.phase = Phase::Retired(rc);
        drop(state);
        self.done.notify_all();
        rc
    }

    /// Activate a fresh reservation. The peer advertises its transmit HopID.
    fn activate(mut path: KBox<Path>, remote: u32, first: i32, mapped: bool) -> Result<KBox<Path>> {
        let id = frame::path(remote).ok_or(EINVAL)?;
        if id < first {
            return Err(EINVAL);
        }
        // SAFETY: only Queued can enter here. On failure path drops immediately.
        unsafe { path.connect(id, mapped) }.map_err(Error::from_errno)?;
        Ok(path)
    }
}

impl WorkItem for Endpoint {
    type Pointer = Arc<Self>;

    fn run(this: Arc<Self>) {
        let mut state = this.io.lock();
        if matches!(state.phase, Phase::Closing(_)) {
            drop(state);
            this.retire();
            return;
        }

        // Removal may have taken a queued reservation. Such work is a no-op.
        if !matches!(state.phase, Phase::Queued(..)) {
            return;
        }
        let Some(output) = &state.output else { return };
        let (local, first) = (output.id, output.first);
        let mapped = state.rx.is_some();
        let Phase::Queued(path, remote) = mem::replace(&mut state.phase, Phase::Connecting) else {
            return;
        };
        drop(state);

        let result = Self::activate(path, remote, first, mapped);
        this.io.lock().phase = match result {
            Ok(path) => Phase::Active(path),
            Err(err) => {
                pr_info!(
                    "setup failed output={} remote={:#x} rc={}\n",
                    local,
                    remote,
                    err.to_errno()
                );
                Phase::Failed(err)
            }
        };
        this.done.notify_all();
    }
}

/// One reference from file.private_data. Endpoint never owns its peer.
struct OpenFile {
    /// Survives service deregistration.
    peer: Arc<Peer>,
    /// Pinned until release flushes outstanding work.
    ep: Arc<Endpoint>,
}

impl OpenFile {
    /// Submit exactly one handshake and wait outside the peer lock.
    fn connect(&self, remote: usize) -> Result {
        {
            let online = self.peer.online.lock();
            let online = online.as_ref().ok_or(ENODEV)?;
            let mut state = self.ep.io.lock();
            state.id()?;
            if !matches!(state.phase, Phase::Idle(_)) {
                return Err(Error::from_errno(-(bindings::EALREADY as i32)));
            }
            let remote = u32::try_from(remote).map_err(|_| EINVAL)?;
            if let Phase::Idle(path) = mem::replace(&mut state.phase, Phase::Connecting) {
                state.phase = Phase::Queued(path, remote);
                online.submit(&self.ep);
            }
        }
        self.ep.flush();
        self.ep.io.lock().phase.active().map(|_| ())
    }

    /// Wait for the worker or a racing removal to finish retirement.
    fn stop(&self, last: bool) -> i32 {
        {
            let online = self.peer.online.lock();
            let mut state = self.ep.io.lock();
            let Some(domain) = online.as_ref() else {
                // Removal owns any live path, even if close sees no pending work.
                drop(online);
                drop(state);
                self.ep.flush();
                let mut state = self.ep.io.lock();
                loop {
                    if let Phase::Retired(rc) = state.phase {
                        return rc;
                    }
                    self.ep.done.wait(&mut state);
                }
            };
            match state.phase {
                Phase::Active(_) => {
                    if let Phase::Active(path) = mem::replace(&mut state.phase, Phase::Retiring) {
                        state.phase = Phase::Closing(path);
                        domain.submit(&self.ep);
                    }
                }
                Phase::Closing(_) | Phase::Retiring | Phase::Retired(_) => {}
                _ if !last => return -(bindings::ENOTCONN as i32),
                _ => {}
            }
        }
        self.ep.flush();
        self.ep.retire()
    }
}

/// Publish a new peer. The bridge keeps its reference through deregistration.
///
/// # Safety
/// xd and its ordered queue must remain valid until uc_offline returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_peer_new(xd: *mut XDomain) -> *const Peer {
    let online = Online {
        domain: xd,
        files: KVec::new(),
    };
    let peer = Arc::pin_init(
        pin_init!(Peer {
            online <- new_mutex!(Some(online)),
        }),
        GFP_KERNEL,
    );
    peer.map_or(ptr::null(), Arc::into_raw)
}

/// Release the registration's reference after deregistration or failed publish.
///
/// # Safety
/// ptr is the unique registration reference returned by uc_peer_new.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_peer_put(ptr: *const Peer) {
    // SAFETY: the registration hands back its reference exactly once.
    unsafe { drop(Arc::from_raw(ptr)) };
}

/// Detach without allocating, then retire outside the peer lock.
///
/// # Safety
/// The service holds its registration reference until this drain returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_offline(peer: &Peer) {
    let online = peer.online.lock().take();
    if let Some(online) = online {
        for ep in online.files.iter() {
            ep.retire();
        }
    }
}

/// Allow new reservations after a completed pause. Old endpoints stay retired.
///
/// # Safety
/// The registered service retains xd through the next offline call.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_resume(peer: &Peer, xd: *mut XDomain) {
    peer.online.lock().get_or_insert_with(|| Online {
        domain: xd,
        files: KVec::new(),
    });
}

/// Install one owned file reference.
///
/// # Safety
/// misc_open pins the registration, and out points at a writable file slot.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_open(ptr: *const Peer, first: i32, out: *mut *mut OpenFile) -> i32 {
    // SAFETY: misc_deregister excludes destruction while open runs.
    let peer = unsafe { ArcBorrow::from_raw(ptr) };
    let mut online = peer.online.lock();
    let Some(online) = &mut *online else {
        return ENODEV.to_errno();
    };
    match online.open(peer.into(), first) {
        Ok(file) => {
            // SAFETY: the bridge transfers the slot to file.private_data.
            unsafe { out.write(KBox::into_raw(file)) };
            0
        }
        Err(err) => err.to_errno(),
    }
}

/// Retire before releasing either arena.
///
/// # Safety
/// ptr is handed back exactly once at final release after all VMAs are gone.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_close(ptr: *mut OpenFile) {
    // SAFETY: exclusive ownership of the file allocation returns to Rust.
    let file = unsafe { KBox::from_raw(ptr) };
    file.stop(true);
    let mut online = file.peer.online.lock();
    if let Some(online) = &mut *online {
        if let Some(i) = online.files.iter().position(|ep| Arc::ptr_eq(ep, &file.ep)) {
            let _ = online.files.remove(i);
        }
    }
}

/// Advertised receive path or descriptor count for a live file.
///
/// # Safety
/// The VFS pins the file returned by uc_open for the entire call.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_query(file: &OpenFile, depth: bool) -> i32 {
    file.ep.io.lock().id().map_or_else(
        Error::to_errno,
        |id| if depth { DEPTH as i32 } else { id << 8 },
    )
}

/// Start the ordered setup handshake.
///
/// # Safety
/// The VFS pins the file returned by uc_open for the entire call.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_connect(file: &OpenFile, remote: usize) -> i32 {
    file.connect(remote).map_or_else(Error::to_errno, |()| 0)
}

/// Stop both directions and return the firmware result.
///
/// # Safety
/// The VFS pins the file returned by uc_open for the entire call.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_stop(file: &OpenFile) -> i32 {
    file.stop(false)
}

/// Select RX or TX storage for the validated VMA.
///
/// # Safety
/// The bridge provides the live VMA and its exact length under mmap_lock.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_map(file: &OpenFile, vma: *mut Vma, len: usize, rx: bool) -> i32 {
    // SAFETY: the VMA is only used synchronously under mmap_lock.
    unsafe { file.ep.io.lock().map(vma, len, rx) }.map_or_else(Error::to_errno, |()| 0)
}

/// Copy a message or poll for completion. Never dereference a user pointer.
///
/// # Safety
/// The VFS pins the file returned by uc_open for the entire call.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_transfer(file: &OpenFile, data: *mut u8, len: usize, write: bool) -> i32 {
    file.ep
        .io
        .lock()
        .transfer(data, len, write, None)
        .unwrap_or_else(Error::to_errno)
}

/// Submit a range from a file-owned mapping.
///
/// # Safety
/// The VFS pins the file returned by uc_open for the entire call.
#[unsafe(no_mangle)]
unsafe extern "C" fn uc_post(file: &OpenFile, arg: u64, write: bool) -> i32 {
    let offset = (arg >> 32) as usize;
    file.ep
        .io
        .lock()
        .transfer(ptr::null_mut(), arg as u32 as usize, write, Some(offset))
        .unwrap_or_else(Error::to_errno)
}
