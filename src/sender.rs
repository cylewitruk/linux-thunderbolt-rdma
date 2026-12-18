//! Send progress independent of the application's completion polls.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use jaccl_rs::wire;

use crate::Frozen;
use crate::port::Stream;

/// One FIFO per connection. The queue retains the send tags until retirement.
pub struct Sender {
    work: Option<mpsc::SyncSender<Frozen>>,
    done: mpsc::Receiver<io::Result<()>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Sender {
    /// Start after the control handshake has configured the port.
    pub fn start(mut port: Stream) -> io::Result<Self> {
        let (work, pending) = mpsc::sync_channel::<Frozen>(wire::MAX_SEND_WR as usize);
        let (finished, done) = mpsc::sync_channel(wire::MAX_SEND_WR as usize);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let worker = thread::Builder::new().name("uc-tx".into()).spawn(move || {
            for buf in pending {
                let mut misses = 0;
                let result = loop {
                    if stopping.load(Ordering::Acquire) {
                        return;
                    }
                    match port.send(&buf) {
                        Ok(true) => break Ok(()),
                        Ok(false) if misses < 16 => {
                            misses += 1;
                            thread::yield_now();
                        }
                        Ok(false) => thread::park_timeout(Duration::from_micros(50)),
                        Err(err) => break Err(err),
                    }
                };
                // try_thaw must succeed as soon as the last send completion is visible.
                drop(buf);
                let failed = result.is_err();
                if finished.try_send(result).is_err() || failed {
                    return;
                }
            }
        })?;
        Ok(Self {
            work: Some(work),
            done,
            stop,
            worker: Some(worker),
        })
    }

    /// Hand off a frozen buffer after reserving a work request.
    pub fn post(&self, buf: &Frozen) -> io::Result<()> {
        self.work
            .as_ref()
            .expect("live sender")
            .try_send(buf.clone())
            .map_err(|_| io::Error::other("transmit queue stopped"))
    }

    /// Poll the next completion in posting order.
    pub fn completed(&self) -> io::Result<bool> {
        match self.done.try_recv() {
            Ok(result) => result.map(|()| true),
            Err(mpsc::TryRecvError::Empty) => Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(io::Error::other("transmit worker stopped"))
            }
        }
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        drop(self.work.take());
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}
