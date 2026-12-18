// SPDX-License-Identifier: GPL-2.0
//! FA57 frame rules shared with host-side tests.

/// Descriptor size 0 denotes an entire frame.
pub const BYTES: usize = 4096;
/// Usable descriptors on a 1024-entry ring with one reserved entry.
pub const DEPTH: usize = 1023;
/// The first XDomain data path, also available to UC when IP is down.
pub const FIRST_PATH: i32 = 8;

/// The high bytes select the inbound path. Linux advertises a zero suffix.
/// The Apple provider issued 0x810 without IP, and 0x910 or 0xa10 alongside IP.
pub fn path(qpn: u32) -> Option<i32> {
    let hop = (qpn >> 8) as i32;
    (matches!(qpn & 0xff, 0 | 0x10) && hop >= FIRST_PATH).then_some(hop)
}

/// Number of descriptors for one nonempty message.
pub fn count(len: usize) -> Option<usize> {
    let frames = len.div_ceil(BYTES);
    (1..=DEPTH).contains(&frames).then_some(frames)
}

/// A receive completion detached from Linux descriptor bitfields.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Header {
    /// Twelve-bit NHI length field.
    pub size: u16,
    /// Start marker.
    pub sof: u8,
    /// Continuation or final marker.
    pub eof: u8,
}

impl Header {
    /// Emit one full intermediate or one possibly short final frame.
    pub fn send(remaining: usize) -> Self {
        Self {
            size: (remaining.min(BYTES) % BYTES) as u16,
            sof: 1,
            eof: if remaining > BYTES { 2 } else { 3 },
        }
    }

    /// Enforce one posted receive's exact frame count and byte capacity.
    pub fn received(self, remaining: usize) -> Option<usize> {
        let bytes = if self.size == 0 {
            BYTES
        } else {
            usize::from(self.size)
        };
        let last = remaining <= BYTES;
        let marker = if last { 3 } else { 2 };
        if bytes > remaining || bytes > BYTES || self.eof != marker || self.sof > 1 {
            return None;
        }
        if !last && (bytes != BYTES || self.sof == 0) {
            return None;
        }
        Some(bytes)
    }
}
