//! CPU-visible staging buffers with disjoint ownership across splits.

use librdma_rs::{FrozenBuf, RegisteredBuf};
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::slice;
use std::sync::Arc;

/// One contiguous region. The owner is opaque and dropped exactly once.
struct Region {
    ptr: NonNull<u8>,
    _owner: Box<dyn Send>,
}

// SAFETY: the owner can move between threads. Access is through disjoint Host ranges.
unsafe impl Send for Region {}
// SAFETY: the owner is never exposed. The pointer is immutable and shared ranges are frozen.
unsafe impl Sync for Region {}

/// An exclusive range, shareable only behind a read-only reference.
pub struct Host {
    region: Arc<Region>,
    start: usize,
    len: usize,
}

impl Host {
    /// Allocate initialized, eight-byte aligned storage.
    pub fn zeroed(len: usize) -> Self {
        let mut words = vec![0_u64; len.div_ceil(8)];
        let ptr = NonNull::from(&mut *words).cast();
        // SAFETY: the vector retains its allocation and covers len bytes.
        unsafe { Self::owned(ptr, len, words) }
    }

    /// Borrow exclusive access until the last part is dropped.
    ///
    /// # Safety
    /// The memory must meet the jaccl-rs Link::register lifetime and access contract.
    pub unsafe fn owned(ptr: NonNull<u8>, len: usize, owner: impl Send + 'static) -> Self {
        Self {
            region: Arc::new(Region {
                ptr,
                _owner: Box::new(owner),
            }),
            start: 0,
            len,
        }
    }

    /// Split into two disjoint ranges.
    pub fn split(mut self, at: usize) -> (Self, Self) {
        assert!(at <= self.len);
        let rest = Self {
            region: self.region.clone(),
            start: self.start + at,
            len: self.len - at,
        };
        self.len = at;
        (self, rest)
    }

    /// Rejoin only adjacent parts of the same original allocation.
    pub fn join(mut self, right: Self) -> Result<Self, (Self, Self)> {
        if !Arc::ptr_eq(&self.region, &right.region) || self.start + self.len != right.start {
            return Err((self, right));
        }
        self.len += right.len;
        Ok(self)
    }
}

impl Deref for Host {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: construction and split/join preserve the initialized, owned range.
        unsafe { slice::from_raw_parts(self.region.ptr.as_ptr().add(self.start), self.len) }
    }
}

impl DerefMut for Host {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: this exclusive borrow is the only way to mutate this range.
        unsafe { slice::from_raw_parts_mut(self.region.ptr.as_ptr().add(self.start), self.len) }
    }
}

/// A shared allocation is registered on every native link that will use it.
/// Staged links can also copy from or to its CPU-visible bytes.
pub enum Buffer {
    /// Ordinary aligned or caller-owned host memory.
    Host(Host),
    /// Memory registered with the Apple provider.
    Native(RegisteredBuf),
}

impl Buffer {
    /// Allocate ordinary host staging.
    pub fn zeroed(len: usize) -> Self {
        Self::Host(Host::zeroed(len))
    }

    /// Keep the native registration alive across splits.
    pub fn split(self, mid: usize) -> (Self, Self) {
        match self {
            Self::Host(buf) => {
                let (a, b) = buf.split(mid);
                (Self::Host(a), Self::Host(b))
            }
            Self::Native(buf) => {
                let (a, b) = buf.split_at(mid);
                (Self::Native(a), Self::Native(b))
            }
        }
    }

    /// Only rejoin adjacent ranges in the same allocation.
    pub fn join(self, tail: Self) -> Result<Self, (Self, Self)> {
        match (self, tail) {
            (Self::Host(a), Self::Host(b)) => a
                .join(b)
                .map(Self::Host)
                .map_err(|(a, b)| (Self::Host(a), Self::Host(b))),
            (Self::Native(a), Self::Native(b)) => a
                .unsplit(b)
                .map(Self::Native)
                .map_err(|(a, b)| (Self::Native(a), Self::Native(b))),
            other => Err(other),
        }
    }

    /// Share a send until every referencing link completes it.
    pub fn freeze(self) -> Frozen {
        match self {
            Self::Host(buf) => Frozen::Host(Arc::new(buf)),
            Self::Native(buf) => Frozen::Native(buf.freeze()),
        }
    }
}

impl Deref for Buffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Host(buf) => buf,
            Self::Native(buf) => buf,
        }
    }
}

impl DerefMut for Buffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Host(buf) => buf,
            Self::Native(buf) => buf,
        }
    }
}

/// A read-only region held through the last send completion.
#[derive(Clone)]
pub enum Frozen {
    /// Host memory held by staged sends.
    Host(Arc<Host>),
    /// Registered memory shared by any mix of native and staged sends.
    Native(FrozenBuf),
}

impl Frozen {
    /// Recover exclusive access after all sends have retired.
    pub fn try_thaw(self) -> Result<Buffer, Self> {
        match self {
            Self::Host(buf) => Arc::try_unwrap(buf).map(Buffer::Host).map_err(Self::Host),
            Self::Native(buf) => buf.try_thaw().map(Buffer::Native).map_err(Self::Native),
        }
    }
}

impl Deref for Frozen {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Host(buf) => buf,
            Self::Native(buf) => buf,
        }
    }
}
