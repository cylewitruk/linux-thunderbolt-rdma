// SPDX-License-Identifier: GPL-2.0
//! An owned pair of NHI rings. Only Linux sees descriptor layouts.

use core::ptr;

use kernel::prelude::*;

use crate::frame::{self, BYTES, DEPTH, Header};

/// Thunderbolt cross-domain link, owned by the service.
#[repr(C)]
pub(super) struct XDomain {
    _private: [u8; 0],
}

/// NHI ring. Its layout belongs to Linux.
#[repr(C)]
pub(super) struct RawRing {
    _private: [u8; 0],
}

/// Callback storage and descriptors belonging to one ring.
#[repr(C)]
struct Pool {
    _private: [u8; 0],
}

/// Mapped memory owned by the open file.
#[repr(C)]
pub(super) struct RawArena {
    _private: [u8; 0],
}

/// Validated range within an arena. The bridge reads this view synchronously.
#[repr(C)]
pub(super) struct Span {
    /// Allocation retained until after the ring is drained.
    area: *mut RawArena,
    /// Frame-aligned start of this transfer.
    offset: usize,
}

impl Span {
    /// # Safety
    /// The caller must bound the entire transfer and keep the allocation mapped
    /// until all submitted descriptors have completed or been stopped.
    pub(super) unsafe fn new(area: *mut RawArena, offset: usize) -> Self {
        Self { area, offset }
    }
}

const _: () = {
    assert!(core::mem::size_of::<Header>() == 4);
    assert!(core::mem::offset_of!(Header, sof) == 2);
    assert!(core::mem::offset_of!(Header, eof) == 3);
    assert!(core::mem::size_of::<Span>() == 2 * core::mem::size_of::<usize>());
};

unsafe extern "C" {
    fn tb_xdomain_alloc_in_hopid(xd: *mut XDomain, path: i32) -> i32;
    fn tb_xdomain_release_in_hopid(xd: *mut XDomain, path: i32);
    #[cfg_attr(uc_loop, link_name = "loop_tb_xdomain_enable_paths")]
    fn tb_xdomain_enable_paths(xd: *mut XDomain, out: i32, tx: i32, input: i32, rx: i32) -> i32;
    #[cfg_attr(uc_loop, link_name = "loop_tb_xdomain_disable_paths")]
    fn tb_xdomain_disable_paths(xd: *mut XDomain, out: i32, tx: i32, input: i32, rx: i32) -> i32;
    #[cfg_attr(uc_loop, link_name = "loop_tb_ring_start")]
    fn tb_ring_start(ring: *mut RawRing);
    fn uc_ring_stop(ring: *mut RawRing);
    #[cfg_attr(uc_loop, link_name = "loop_tb_ring_free")]
    fn tb_ring_free(ring: *mut RawRing);
    fn uc_ring(xd: *mut XDomain, size: i32, tx_hop: i32) -> *mut RawRing;
    fn uc_hop(ring: *mut RawRing) -> i32;
    fn uc_pool(ring: *mut RawRing, count: usize, mapped: bool) -> *mut Pool;
    fn uc_release(ring: *mut RawRing, pool: *mut Pool, count: usize);
    fn uc_space_rx_pair(refill: bool);
    fn uc_enqueue(
        ring: *mut RawRing,
        pool: *mut Pool,
        index: usize,
        header: Header,
        span: *const Span,
        segment: usize,
    ) -> i32;
    fn uc_completed(pool: *mut Pool, index: usize, header: *mut Header) -> i32;
    fn uc_copy(pool: *mut Pool, index: usize, user: *mut u8, size: usize, write: bool) -> i32;
}

/// One NHI ring and its coherent frame storage.
struct Ring {
    raw: *mut RawRing,
    pool: *mut Pool,
    hop: i32,
    started: bool,
}

impl Ring {
    /// A negative peer hop selects TX. RX uses that TX hop for end-to-end credits.
    unsafe fn allocate(xd: *mut XDomain, peer: i32) -> Result<Self, i32> {
        // SAFETY: the service holds xd live until both rings are dropped.
        unsafe {
            let raw = uc_ring(xd, (DEPTH + 1) as i32, peer);
            if raw.is_null() {
                return Err(ENOMEM.to_errno());
            }
            Ok(Self {
                raw,
                pool: ptr::null_mut(),
                hop: uc_hop(raw),
                started: false,
            })
        }
    }

    /// Defer coherent payload memory and poll setup until the peer is known.
    fn prepare(&mut self, mapped: bool) -> Result<(), i32> {
        // SAFETY: this is called once while the reserved ring is idle.
        self.pool = unsafe { uc_pool(self.raw, DEPTH, mapped) };
        if self.pool.is_null() {
            return Err(ENOMEM.to_errno());
        }
        Ok(())
    }

    /// Start once after both rings have storage.
    fn start(&mut self) {
        // SAFETY: only called during setup on a freshly allocated ring.
        unsafe { tb_ring_start(self.raw) };
        self.started = true;
    }

    /// Drain outstanding callbacks once, keeping the ring and its HopID reserved.
    fn stop(&mut self) {
        if self.started {
            // SAFETY: the ring and all submitted slots remain owned until drop.
            unsafe { uc_ring_stop(self.raw) };
            self.started = false;
        }
    }

    /// Submit a slot that has never been queued or has completed.
    fn submit(
        &mut self,
        index: usize,
        header: Header,
        span: Option<&Span>,
        segment: usize,
    ) -> Result<(), i32> {
        // SAFETY: all indices wrap at DEPTH and the ring owns this pool.
        checked(unsafe {
            uc_enqueue(
                self.raw,
                self.pool,
                index,
                header,
                span.map_or(ptr::null(), ptr::from_ref),
                segment,
            )
        })
    }

    /// Acquire a callback's completion before accessing descriptor or payload.
    fn completed(&self, index: usize) -> Result<Header, i32> {
        let mut header = Header::default();
        // SAFETY: callers select an outstanding slot in the owned pool.
        checked(unsafe { uc_completed(self.pool, index, &mut header) })?;
        Ok(header)
    }

    /// Stage a frame to or from user memory while owned by the CPU.
    fn copy(&self, index: usize, user: *mut u8, len: usize, write: bool) -> Result<(), i32> {
        // SAFETY: the bridge bounds the copy and only uses user accessors.
        checked(unsafe { uc_copy(self.pool, index, user, len, write) })
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        self.stop();
        // SAFETY: stopping drains callback work before any slot is freed.
        unsafe {
            if !self.pool.is_null() {
                uc_release(self.raw, self.pool, DEPTH);
            }
            tb_ring_free(self.raw);
        }
    }
}

/// Propagate a negative Linux status unchanged.
fn checked(rc: i32) -> Result<(), i32> {
    if rc < 0 { Err(rc) } else { Ok(()) }
}

/// The input reservation is released even on a partial setup failure.
struct Input {
    /// Live until the path has been released.
    domain: *mut XDomain,
    /// Exact transmit HopID advertised by the peer.
    id: i32,
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: constructed only after successful allocation.
        unsafe { tb_xdomain_release_in_hopid(self.domain, self.id) };
    }
}

/// Owned by one file. Operations and destruction are serialized by the endpoint.
pub(super) struct Path {
    /// Retained by the reservation for the lifetime of the rings.
    domain: *mut XDomain,
    rx: Ring,
    tx: Ring,
    /// Set only after the two directions are active.
    input: Option<Input>,
    /// Local transmit HopID held by the endpoint.
    output: i32,
    failed: bool,
    head: usize,
    /// Explicit RX descriptors are posted by the application, never by read.
    mapped_rx: bool,
    /// Occupied RX descriptors starting at head, including completed slots.
    posted: usize,
    /// Full nonfinal RX frames already validated and still owned by the CPU.
    prefix: usize,
    received_frames: u64,
    sent_frames: u64,
    /// TX frames submitted directly from the mapped arena.
    mapped_frames: u64,
    /// Oldest controller-owned transmit slot and the length of its FIFO.
    tx_head: usize,
    pending: usize,
}

// SAFETY: a path is transferred exclusively under the endpoint mutex. IRQ
// callbacks only use the C pool, which ring stop drains before destruction.
unsafe impl Send for Path {}

impl Path {
    /// Borrow the DMA device selector while the endpoint lock excludes retirement.
    pub(super) fn tx_ring(&self) -> *mut RawRing {
        self.tx.raw
    }

    /// Reserve idle ring indices in the order of the outbound HopIDs.
    ///
    /// # Safety
    /// The domain and output reservation must remain live through path drop.
    pub(super) unsafe fn reserve(xd: *mut XDomain, output: i32) -> Result<KBox<Self>, i32> {
        // SAFETY: these rings share the live controller and drop in RX, TX order.
        let tx = unsafe { Ring::allocate(xd, -1) }?;
        // SAFETY: the transmit ring remains live through the receive ring's lifetime.
        let rx = unsafe { Ring::allocate(xd, tx.hop) }?;
        pr_info!("reserved output={} tx={} rx={}\n", output, tx.hop, rx.hop);
        KBox::new(
            Self {
                domain: xd,
                rx,
                tx,
                input: None,
                output,
                failed: false,
                head: 0,
                mapped_rx: false,
                posted: 0,
                prefix: 0,
                received_frames: 0,
                sent_frames: 0,
                mapped_frames: 0,
                tx_head: 0,
                pending: 0,
            },
            GFP_KERNEL,
        )
        .map_err(|_| ENOMEM.to_errno())
    }

    /// The peer advertises its transmit HopID. Reserve that exact receive
    /// path before starting either ring. The allocator can return a higher ID.
    ///
    /// # Safety
    /// The reservation must be fresh. Drop on any error, without retry.
    pub(super) unsafe fn connect(&mut self, remote: i32, mapped_rx: bool) -> Result<(), i32> {
        let xd = self.domain;
        // SAFETY: the workqueue retains the same domain for this path's lifetime.
        let id = unsafe { tb_xdomain_alloc_in_hopid(xd, remote) };
        checked(id)?;
        let input = Input { domain: xd, id };
        if id != remote {
            return Err(EBUSY.to_errno());
        }

        self.mapped_rx = mapped_rx;
        self.tx.prepare(false)?;
        self.rx.prepare(mapped_rx)?;
        self.tx.start();
        self.rx.start();
        if !mapped_rx {
            self.post_receive(DEPTH, None)?;
        }

        // SAFETY: both rings are started and both path IDs belong to this domain.
        checked(unsafe {
            tb_xdomain_enable_paths(xd, self.output, self.tx.hop, remote, self.rx.hop)
        })?;
        self.input = Some(input);
        pr_info!(
            "connected input={} output={} tx={} rx={}\n",
            remote,
            self.output,
            self.tx.hop,
            self.rx.hop
        );
        Ok(())
    }

    /// Reap in order and return the frame count still owned by the controller.
    fn progress(&mut self) -> Result<i32, i32> {
        while self.pending != 0 {
            match self.tx.completed(self.tx_head) {
                Ok(_) => {
                    self.tx_head = (self.tx_head + 1) % DEPTH;
                    self.pending -= 1;
                    self.sent_frames = self.sent_frames.wrapping_add(1);
                }
                Err(rc) if rc == EAGAIN.to_errno() => break,
                Err(rc) => return Err(rc),
            }
        }
        Ok(self.pending as i32)
    }

    /// Reserve the whole message. Mapped sends already reside in DMA memory.
    fn send(
        &mut self,
        user: *mut u8,
        len: usize,
        count: usize,
        span: Option<&Span>,
    ) -> Result<i32, i32> {
        if count > DEPTH - self.pending {
            self.progress()?;
            if count > DEPTH - self.pending {
                return Err(EAGAIN.to_errno());
            }
        }

        let start = (self.tx_head + self.pending) % DEPTH;
        if span.is_none() {
            for i in 0..count {
                let offset = i * BYTES;
                self.tx.copy(
                    (start + i) % DEPTH,
                    user.wrapping_add(offset),
                    (len - offset).min(BYTES),
                    true,
                )?;
            }
        }
        for i in 0..count {
            self.tx
                .submit((start + i) % DEPTH, Header::send(len - i * BYTES), span, i)?;
            self.pending += 1;
        }
        if span.is_some() {
            self.mapped_frames = self.mapped_frames.wrapping_add(count as u64);
        }
        Ok(len as i32)
    }

    /// Append to the RX FIFO without reusing any unconsumed descriptor.
    fn post_receive(&mut self, count: usize, span: Option<&Span>) -> Result<(), i32> {
        if count > DEPTH - self.posted {
            return Err(EAGAIN.to_errno());
        }

        // Keep the extra delay out of short exchanges through 32 KiB.
        let refill = span.is_some() && self.posted != 0 && count > 8;
        let space_tail = refill || (count == 2 && self.posted == 0);
        for i in 0..count {
            self.rx.submit(
                (self.head + self.posted) % DEPTH,
                Header::default(),
                span,
                i,
            )?;
            self.posted += 1;

            // On mapped refills the final receive can stall for ~1 ms.
            // Separate only the last two doorbells, as for isolated pairs.
            if space_tail && i + 2 == count {
                // SAFETY: bounded busy wait, no memory access.
                unsafe { uc_space_rx_pair(refill) };
            }
        }
        Ok(())
    }

    /// Consume only after all frames validate and all copies succeed.
    fn receive(&mut self, user: *mut u8, len: usize, count: usize) -> Result<i32, i32> {
        if count > self.posted {
            return Err(EAGAIN.to_errno());
        }
        // A shorter retry may turn a continuation into the expected final
        // frame. Always recheck that marker and the last frame's capacity.
        let start = self.prefix.min(count - 1);
        let mut total = start * BYTES;
        for i in start..count {
            let index = (self.head + i) % DEPTH;
            let header = self.rx.completed(index)?;
            let Some(bytes) = header.received(len - total) else {
                pr_warn!(
                    "local_tx={} frame={}/{} remaining={} size={} sof={} eof={}\n",
                    self.output,
                    i + 1,
                    count,
                    len - total,
                    header.size,
                    header.sof,
                    header.eof
                );
                return Err(-(kernel::bindings::EPROTO as i32));
            };
            total += bytes;
            if i + 1 < count {
                self.prefix = i + 1;
            }
        }
        if !self.mapped_rx {
            for i in 0..count {
                let offset = i * BYTES;
                self.rx.copy(
                    (self.head + i) % DEPTH,
                    user.wrapping_add(offset),
                    (total - offset).min(BYTES),
                    false,
                )?;
            }
        }
        self.posted -= count;
        self.head = (self.head + count) % DEPTH;
        if !self.mapped_rx {
            self.post_receive(count, None)?;
        }
        self.prefix = 0;
        self.received_frames = self.received_frames.wrapping_add(count as u64);
        Ok(total as i32)
    }

    /// A protocol error poisons this queue. Never deliver a trailing fragment.
    pub(super) fn transfer(
        &mut self,
        user: *mut u8,
        len: usize,
        write: bool,
        span: Option<&Span>,
    ) -> i32 {
        if self.failed || !self.tx.started || self.input.is_none() {
            return EIO.to_errno();
        }
        let result = if user.is_null() && len == 0 {
            self.progress()
        } else if let Some(count) = frame::count(len) {
            if write {
                self.send(user, len, count, span)
            } else if self.mapped_rx != user.is_null() {
                return EINVAL.to_errno();
            } else if span.is_some() {
                self.post_receive(count, span).map(|()| len as i32)
            } else {
                self.receive(user, len, count)
            }
        } else {
            return -(kernel::bindings::EMSGSIZE as i32);
        };
        result.unwrap_or_else(|rc| {
            self.failed = rc != EAGAIN.to_errno() && rc != EFAULT.to_errno();
            rc
        })
    }

    /// Return firmware status to explicit STOP callers. Keep the HopIDs
    /// reserved until the owning path is dropped.
    pub(super) fn disconnect(&mut self) -> i32 {
        if !self.tx.started {
            return 0;
        }

        // Reap locally completed sends before logging outstanding work.
        let _ = self.progress();
        let Some(input) = &self.input else { return 0 };
        pr_info!(
            "closing input={} output={} rx_frames={} tx_frames={} rx_prefix={} tx_pending={} mapped_tx={} mapped_rx={}\n",
            input.id,
            self.output,
            self.received_frames,
            self.sent_frames,
            self.prefix,
            self.pending,
            self.mapped_frames,
            self.mapped_rx
        );
        // Quiesce both rings but retain their IDs through the firmware handshake.
        self.rx.stop();
        self.tx.stop();

        // SAFETY: all resources remain live until after this handshake.
        let rc = unsafe {
            tb_xdomain_disable_paths(
                input.domain,
                self.output,
                self.tx.hop,
                input.id,
                self.rx.hop,
            )
        };
        if rc < 0 {
            pr_warn!("disable paths failed: {}\n", rc);
        }
        rc
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        self.disconnect();
    }
}
