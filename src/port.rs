//! Nonblocking message operations. Every call either progresses or returns immediately.

use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;

use crate::{Frozen, frame, sender::Sender};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::Device;

/// Physical UC or a framed stream with the same posted-slot semantics.
pub enum Port {
    #[cfg(target_os = "linux")]
    Device(Device),
    Tcp(Stream, Sender),
}

impl Port {
    /// Wrap an already connected data stream. The JACCL control stream stays separate.
    pub fn tcp(socket: TcpStream) -> io::Result<Self> {
        socket.set_nonblocking(true)?;
        socket.set_nodelay(true)?;
        let sender = Sender::start(Stream::new(socket.try_clone()?))?;
        Ok(Self::Tcp(Stream::new(socket), sender))
    }

    /// Claim one queue pair and return its inbound address.
    #[cfg(target_os = "linux")]
    pub fn device(path: &str) -> io::Result<(Self, i32)> {
        let (device, qpn) = Device::open(path)?;
        Ok((Self::Device(device), qpn))
    }

    /// Start the outbound path using the peer's advertised number.
    pub fn connect(&mut self, qpn: i32) -> io::Result<()> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Device(device) => device.connect(qpn),
            Self::Tcp(..) if qpn == 0 => Ok(()),
            Self::Tcp(..) => Err(io::Error::other("expected a stream peer")),
        }
    }

    /// Probe a quiescent connection for loss.
    pub fn check(&self) -> io::Result<()> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Device(device) => device.pending().map(drop),
            Self::Tcp(stream, _) => progress(stream.socket.peek(&mut [0])).map(drop),
        }
    }

    /// Submit DMA immediately. Only streams need a background writer for short writes.
    pub fn post(&mut self, buf: &Frozen) -> io::Result<()> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Device(device) => device.post(buf),
            Self::Tcp(_, sender) => sender.post(buf),
        }
    }

    /// The front message is complete when only later frames can still be in flight.
    pub fn completed(&self, _later: usize) -> io::Result<bool> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Device(device) => Ok(device.pending()? <= _later),
            Self::Tcp(_, sender) => sender.completed(),
        }
    }

    /// Advance the front receive, retaining any partial bytes in its exclusive buffer.
    pub fn receive(&mut self, bytes: &mut [u8]) -> io::Result<Option<usize>> {
        let n = match self {
            #[cfg(target_os = "linux")]
            Self::Device(device) => device.receive(bytes)?,
            Self::Tcp(stream, _) => stream.receive(bytes)?,
        };
        if let Some(len) = n {
            check_length(len, bytes.len())?;
        }
        Ok(n)
    }
}

/// A short final frame may use less than the entire posted buffer.
fn check_length(len: usize, capacity: usize) -> io::Result<()> {
    if len == 0 || len > capacity || frame::count(len) != frame::count(capacity) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "posted frame count or length mismatch",
        ));
    }
    Ok(())
}

/// A zero-length read or write on a nonempty buffer means the peer is gone.
fn progress(n: io::Result<usize>) -> io::Result<usize> {
    match n {
        Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(0),
        Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
        other => other,
    }
}

/// Exact-length framing for the optional TCP transport, never sent on FA57.
pub struct Stream {
    socket: TcpStream,
    sent: usize,
    received: usize,
    header: [u8; 4],
}

impl Stream {
    /// Each direction tracks its own partial frame.
    fn new(socket: TcpStream) -> Self {
        Self {
            socket,
            sent: 0,
            received: 0,
            header: [0; 4],
        }
    }

    /// Prefix each message with its length. Track partial header and data writes separately.
    pub fn send(&mut self, bytes: &[u8]) -> io::Result<bool> {
        if self.sent < 4 {
            let header = (bytes.len() as u32).to_be_bytes();
            let parts = [
                io::IoSlice::new(&header[self.sent..]),
                io::IoSlice::new(bytes),
            ];
            self.sent += progress(self.socket.write_vectored(&parts))?;
        } else {
            self.sent += progress(self.socket.write(&bytes[self.sent - 4..]))?;
        }
        if self.sent == bytes.len() + 4 {
            self.sent = 0;
            return Ok(true);
        }
        Ok(false)
    }

    /// Reject mismatched lengths before reading into the posted slot.
    fn receive(&mut self, bytes: &mut [u8]) -> io::Result<Option<usize>> {
        if self.received < 4 {
            self.received += progress(self.socket.read(&mut self.header[self.received..]))?;
            if self.received < 4 {
                return Ok(None);
            }
        }
        let len = u32::from_be_bytes(self.header) as usize;
        check_length(len, bytes.len())?;
        self.received += progress(self.socket.read(&mut bytes[self.received - 4..len]))?;
        if self.received == len + 4 {
            self.received = 0;
            return Ok(Some(len));
        }
        Ok(None)
    }
}
