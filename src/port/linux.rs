//! Linux file operations for a single queue pair.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;

use super::progress;
use crate::frame;

// _IO('u', 0x40..=0x42 and 0x47), Linux generic ioctl encoding.
const QPN: libc::c_ulong = 0x7540;
const CONNECT: libc::c_ulong = 0x7541;
const DRAIN: libc::c_ulong = 0x7542;
const STOP: libc::c_ulong = 0x7547;

/// Exclusive queue pair with one transmit ring.
pub struct Device {
    file: File,
}

impl Device {
    /// Open a service node. Only the driver allocates physical paths and rings.
    pub fn open(path: &str) -> io::Result<(Self, i32)> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let device = Self { file };
        let qpn = device.control(QPN, 0)?;
        Ok((device, qpn))
    }

    /// All commands take immediate integers.
    fn control(&self, command: libc::c_ulong, arg: u32) -> io::Result<i32> {
        // SAFETY: the live device uses the tb_uc ABI. No command takes a pointer.
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), command, libc::c_ulong::from(arg)) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(rc)
        }
    }

    /// Configure the receive HopID exactly once.
    pub fn connect(&self, remote: i32) -> io::Result<()> {
        let qpn = u32::try_from(remote).map_err(|_| ErrorKind::InvalidData)?;
        if frame::path(qpn).is_none() {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("unrecognized FA57 QPN {qpn:#x}"),
            ));
        }
        self.control(CONNECT, qpn).map(drop)
    }

    /// Reap all available completions, including when probing a quiescent device.
    pub fn pending(&self) -> io::Result<usize> {
        self.control(DRAIN, 0).map(|frames| frames as usize)
    }

    /// Wait for both rings to stop and return the controller's disconnect status.
    pub fn stop(&self) -> io::Result<()> {
        self.control(STOP, 0).map(drop)
    }

    /// Write transfers ownership to a distinct range of the coherent TX ring.
    pub fn post(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.file.write(bytes)? != bytes.len() {
            return Err(ErrorKind::WriteZero.into());
        }
        Ok(())
    }

    /// The kernel does not consume any frame until the entire receive validates.
    pub fn receive(&mut self, bytes: &mut [u8]) -> io::Result<Option<usize>> {
        let n = progress(self.file.read(bytes))?;
        Ok((n != 0).then_some(n))
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::fd::AsRawFd as _;
    use std::sync::Barrier;
    use std::thread;

    use super::Device;
    use crate::frame;

    const NODE: &str = "/dev/tbuc-loop";
    const UNPLUG: libc::c_ulong = 0x7543;
    const SLEEP_WAKE: libc::c_ulong = 0x7544;
    const SEND: libc::c_ulong = 0x7546;
    const REMOVE: libc::c_ulong = 0x754a;

    /// Allocate both transmit addresses before activating either direction.
    fn pair() -> io::Result<(Device, Device)> {
        let (a, local) = Device::open(NODE)?;
        let (b, remote) = Device::open(NODE)?;
        assert_ne!(local, remote);
        assert_eq!(a.control(0x7545, 0)?, frame::DEPTH as i32);
        a.connect(remote)?;
        b.connect(local)?;
        Ok((a, b))
    }

    /// The simulated controller completes synchronously. An undrained final window is a bug.
    fn roundtrip(sender: &mut Device, receiver: &mut Device, size: usize) {
        let bytes: Vec<_> = (0..size).map(|i| (i ^ (i >> 12)) as u8).collect();
        let mut output = vec![0; size.next_multiple_of(frame::BYTES)];
        sender.post(&bytes).unwrap();
        assert_eq!(sender.pending().unwrap(), 0);
        assert_eq!(receiver.receive(&mut output).unwrap(), Some(size));
        assert_eq!(&output[..size], &bytes);
        assert_eq!(receiver.receive(&mut output).unwrap(), None);
    }

    /// Open-sleep races may be rejected before or during path activation.
    fn expect_offline(err: io::Error) {
        assert_eq!(err.raw_os_error(), Some(libc::ENODEV));
    }

    /// Race ordered work against an off-queue controller teardown.
    #[test]
    #[ignore = "requires a fresh signed tb_uc_loop on Linux"]
    fn kernel_controller_remove() {
        let (admin, _) = Device::open(NODE).unwrap();
        let (a, b) = pair().unwrap();
        let (c, _) = Device::open(NODE).unwrap();
        let (_reserved, remote) = Device::open(NODE).unwrap();
        let barrier = Barrier::new(3);

        thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                if let Err(err) = c.connect(remote) {
                    expect_offline(err);
                }
            });
            scope.spawn(|| {
                barrier.wait();
                a.stop().unwrap();
            });
            barrier.wait();
            admin.control(REMOVE, 0).unwrap();
        });

        for device in [a, b, c] {
            expect_offline(device.pending().unwrap_err());
        }
        expect_offline(Device::open(NODE).err().unwrap());
    }

    /// This test invalidates the simulated peer. Unload the loop module after it runs.
    #[test]
    #[ignore = "requires a fresh signed tb_uc_loop on Linux"]
    fn kernel_file_lifecycle() {
        // Side A opens first then second. Side B opens in reverse. Pair by
        // logical queue (a,b) and (c,d), then activate the second pair first.
        let (mut a, qa) = Device::open(NODE).unwrap();
        let (mut c, qc) = Device::open(NODE).unwrap();
        let (mut d, qd) = Device::open(NODE).unwrap();
        let (mut b, qb) = Device::open(NODE).unwrap();
        assert_eq!(
            a.pending().unwrap_err().raw_os_error(),
            Some(libc::ENOTCONN)
        );
        c.connect(qd).unwrap();
        d.connect(qc).unwrap();
        a.connect(qb).unwrap();
        b.connect(qa).unwrap();
        a.post(&[17; 4096]).unwrap();
        c.post(&[23; 4096]).unwrap();
        let mut out = [0; 4096];
        assert_eq!(d.receive(&mut out).unwrap(), Some(out.len()));
        assert_eq!(out, [23; 4096]);
        assert_eq!(b.receive(&mut out).unwrap(), Some(out.len()));
        assert_eq!(out, [17; 4096]);
        c.stop().unwrap();
        c.stop().unwrap();
        expect_offline(c.pending().unwrap_err());
        d.stop().unwrap();
        drop((c, d));

        for n in [
            1,
            4095,
            4096,
            4097,
            8192,
            16384,
            32768,
            frame::DEPTH * frame::BYTES,
            65539,
        ] {
            roundtrip(&mut a, &mut b, n);
            roundtrip(&mut b, &mut a, n);
        }

        // A mismatched receive poisons only its own queue.
        a.post(&[1; 4]).unwrap();
        assert_eq!(
            b.receive(&mut [0; 4097]).unwrap_err().raw_os_error(),
            Some(libc::EPROTO)
        );
        assert_eq!(b.pending().unwrap_err().raw_os_error(), Some(libc::EIO));
        a.pending().unwrap();
        drop((a, b));

        // Keep the receiver's path reserved without connecting it, leaving a send outstanding.
        let (mut pending, _) = Device::open(NODE).unwrap();
        let (reserved, remote) = Device::open(NODE).unwrap();
        pending.connect(remote).unwrap();
        pending.post(&[1; 8192]).unwrap();
        assert_eq!(pending.pending().unwrap(), 2);
        let (collision, reserved_qpn) = Device::open(NODE).unwrap();
        assert_eq!(
            collision.connect(remote).unwrap_err().raw_os_error(),
            Some(libc::EBUSY)
        );
        assert_eq!(
            collision.pending().unwrap_err().raw_os_error(),
            Some(libc::EBUSY)
        );
        assert_eq!(collision.control(super::QPN, 0).unwrap(), reserved_qpn);
        assert_eq!(
            collision.stop().unwrap_err().raw_os_error(),
            Some(libc::ENOTCONN)
        );
        pending.control(SLEEP_WAKE, 0).unwrap();
        expect_offline(pending.pending().unwrap_err());
        expect_offline(reserved.pending().unwrap_err());
        drop((pending, reserved, collision));

        // Race opens and closes separately. The loop controller shares one
        // namespace. Dropping half a pair during another open can recycle its
        // output while the other half still owns the matching input.
        let gate = Barrier::new(5);
        let (admin, _) = Device::open(NODE).unwrap();
        for _ in 0..32 {
            thread::scope(|scope| {
                let mut workers = Vec::new();
                for _ in 0..4 {
                    workers.push(scope.spawn(|| {
                        gate.wait();
                        pair()
                    }));
                }
                gate.wait();
                admin.control(SLEEP_WAKE, 0).unwrap();

                // Keep both ends alive until every open has finished.
                let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
                for result in results {
                    if let Err(err) = result {
                        expect_offline(err);
                    }
                }
            });

            // All STOP callers must observe the same completed retirement
            // even if the ordered pause takes over the queued close.
            let (sender, receiver) = pair().unwrap();
            thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        gate.wait();
                        sender.stop().unwrap();
                        expect_offline(sender.pending().unwrap_err());
                    });
                }
                gate.wait();
                admin.control(SLEEP_WAKE, 0).unwrap();
            });
            sender.stop().unwrap();
            drop((sender, receiver));

            // Fresh pairs must work after every resume. Race their closes
            // against another ordered quiescence with no competing opens.
            let pairs: Vec<_> = (0..4).map(|_| pair().unwrap()).collect();
            thread::scope(|scope| {
                let gate = &gate;
                for endpoints in pairs {
                    scope.spawn(move || {
                        gate.wait();
                        drop(endpoints);
                    });
                }
                gate.wait();
                admin.control(SLEEP_WAKE, 0).unwrap();
            });
        }

        let (mut a, mut b) = pair().unwrap();
        roundtrip(&mut a, &mut b, 32768);
        let (mut blocked, _) = Device::open(NODE).unwrap();
        let (_held, remote) = Device::open(NODE).unwrap();
        blocked.connect(remote).unwrap();
        blocked.post(&[7; 4096]).unwrap();
        assert_eq!(blocked.pending().unwrap(), 1);
        // Keep a mapped transmit outstanding through simulated unplug.
        // SAFETY: this live endpoint has no TX mapping yet. Offset zero
        // selects its exclusive TX storage, independent of host page size.
        let tx = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                frame::BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                blocked.file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(tx, libc::MAP_FAILED);
        assert!(!tx.is_null());
        // SAFETY: the aligned first frame is exclusively owned until SEND.
        unsafe { tx.cast::<u8>().write_bytes(31, frame::BYTES) };
        assert_eq!(
            blocked.control(SEND, frame::BYTES as u32).unwrap(),
            frame::BYTES as i32
        );
        assert_eq!(blocked.pending().unwrap(), 2);

        admin.control(UNPLUG, 0).unwrap();
        expect_offline(a.pending().unwrap_err());
        expect_offline(b.pending().unwrap_err());
        expect_offline(blocked.pending().unwrap_err());
        expect_offline(Device::open(NODE).err().unwrap());
        admin.control(SLEEP_WAKE, 0).unwrap();
        expect_offline(Device::open(NODE).err().unwrap());
        drop(blocked);
        // SAFETY: unplug synchronously drained the queue. The original
        // VMA holds the allocation until this matching munmap.
        unsafe {
            assert_eq!(tx.cast::<u8>().read(), 31);
            assert_eq!(libc::munmap(tx, frame::BYTES), 0);
        }
    }
}
