//! Reusable registered sends for jaccl-rs channels across a Linux–Apple edge.

use std::ptr::NonNull;
use std::time::Instant;

use jaccl_rs::channel::HEADER_BYTES;
use jaccl_rs::{Channel, Error, Link, RequestId, Result, Sent, Ticket};

use crate::frame;

/// One outbound region tied to the channel that registered it.
/// Fill the payload, post once and reclaim before writing the next message.
pub struct Region<'a, L: Link + 'static> {
    channel: &'a Channel<L>,
    buf: L::Buf,
}

/// An outbound region, possibly still in use by the provider.
pub struct Flight<'a, L: Link + 'static> {
    channel: &'a Channel<L>,
    storage: Storage<L>,
}

/// Staging releases the caller's buffer immediately.
enum Storage<L: Link> {
    Registered(Sent<L>),
    Copied(L::Buf),
}

/// Avoid stalls observed with tiny tails, including JACCL's one byte of
/// padding to span a slot. Full-slot sends preserve the declared length.
fn usable(bytes: usize) -> bool {
    !matches!(bytes % frame::BYTES, 1..=12)
}

impl<'a, L: Link + 'static> Region<'a, L> {
    /// Register once with enough space for payload, header and negotiated padding.
    pub fn new(channel: &'a Channel<L>, capacity: usize) -> Result<Self> {
        let bytes = capacity
            .checked_add(HEADER_BYTES)
            .ok_or_else(|| Error::InvalidArgument("region length overflow".into()))?;
        let bytes = channel.region_bytes(capacity).unwrap_or(bytes);

        // Align the start for the Apple provider. Keep the initialized vector
        // itself as the owner so its original allocation is released exactly once.
        const ALIGN: usize = 16384;
        let alloc = bytes
            .checked_add(ALIGN - 1)
            .ok_or_else(|| Error::InvalidArgument("region alignment overflow".into()))?;
        let mut owner = Vec::new();
        owner
            .try_reserve_exact(alloc)
            .map_err(|e| Error::Transfer(e.to_string()))?;
        owner.resize(alloc, 0u8);
        let offset = owner.as_ptr().align_offset(ALIGN);
        let ptr = NonNull::from(&mut owner[offset..]).cast();
        // SAFETY: the aligned subrange is initialized and exclusively transferred
        // to the channel registration. Moving the vector preserves its storage.
        let buf = unsafe { Channel::register(&[channel], ptr, bytes, owner) }?;
        Ok(Self { channel, buf })
    }

    /// Write directly into the registered payload area, after the JACCL header.
    pub fn payload(&mut self) -> &mut [u8] {
        &mut self.buf[HEADER_BYTES..]
    }

    /// Whether this message fits and the final frame can use a short send.
    pub fn direct(&self, len: usize) -> bool {
        self.channel
            .region_bytes(len)
            .is_some_and(|n| n <= self.buf.len() && usable(n))
    }

    /// Select the checked payload for a full-slot or segmented send.
    fn bytes(&self, len: usize) -> Result<&[u8]> {
        self.buf[HEADER_BYTES..]
            .get(..len)
            .ok_or_else(|| Error::InvalidArgument("payload exceeds region".into()))
    }

    /// Submit a request from the first `len` payload bytes.
    pub fn submit(
        self,
        tag: u64,
        len: usize,
        until: Option<Instant>,
    ) -> Result<(Ticket, Flight<'a, L>)> {
        let channel = self.channel;
        let (ticket, storage) = if self.direct(len) {
            let (ticket, sent) = channel.submit_region(tag, self.buf, len, until)?;
            (ticket, Storage::Registered(sent))
        } else {
            let ticket = channel.submit(tag, self.bytes(len)?, until)?;
            (ticket, Storage::Copied(self.buf))
        };
        Ok((ticket, Flight { channel, storage }))
    }

    /// Answer a request from the first `len` payload bytes.
    pub fn reply(
        self,
        id: RequestId,
        tag: u64,
        len: usize,
        until: Option<Instant>,
    ) -> Result<Flight<'a, L>> {
        let channel = self.channel;
        let storage = if self.direct(len) {
            Storage::Registered(channel.reply_region(id, tag, self.buf, len, until)?)
        } else {
            channel.reply(id, tag, self.bytes(len)?, until)?;
            Storage::Copied(self.buf)
        };
        Ok(Flight { channel, storage })
    }
}

impl<'a, L: Link + 'static> Flight<'a, L> {
    /// Return exclusive storage when no send still references it.
    pub fn reclaim(self, until: Option<Instant>) -> Result<Region<'a, L>> {
        let buf = match self.storage {
            Storage::Registered(sent) => self.channel.reclaim(sent, until)?,
            Storage::Copied(buf) => buf,
        };
        Ok(Region {
            channel: self.channel,
            buf,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::usable;

    #[test]
    fn short_tails_need_staging_only_at_the_frame_boundary() {
        for base in [0, 4096, 8192, 16384] {
            assert!(usable(base));
            assert!(!usable(base + 1));
            assert!(!usable(base + 12));
            assert!(usable(base + 13));
        }
    }
}
