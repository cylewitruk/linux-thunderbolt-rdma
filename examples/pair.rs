//! Send one frame in each direction and confirm delivery over a TCP control socket.

use std::env;
use std::error::Error;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use jaccl_rs::{Backend, Destination, Link};
use linux_thunderbolt_rdma::{Fabric, Queue, frame};

/// Timeout for TCP I/O and for polling completions.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Advance only after both peers have finished the same step.
fn sync(control: &mut TcpStream, token: u8) -> Result<(), Box<dyn Error>> {
    control.write_all(&[token])?;
    let mut reply = [0];
    control.read_exact(&mut reply)?;
    if reply != [token] {
        return Err("control peers disagree on the current transfer".into());
    }
    Ok(())
}

/// Select a local endpoint and exchange one verified message each way.
fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [role, address, device, extra @ ..] = args.as_slice() else {
        return Err("usage: pair listen|connect HOST:PORT DEVICE [LINUX_TB_IPV4]".into());
    };
    let mut fabric = Fabric::default();
    match extra {
        [] => fabric.apple("peer", device),
        #[cfg(target_os = "linux")]
        [ip] => fabric.service("peer", device, ip.parse()?),
        _ => return Err("expected an Apple device or a Linux node and IPv4 address".into()),
    }

    let address = address.parse()?;
    let mut control = match role.as_str() {
        "listen" => TcpListener::bind(address)?.accept()?.0,
        "connect" => TcpStream::connect_timeout(&address, TIMEOUT)?,
        _ => return Err("expected listen or connect".into()),
    };
    control.set_read_timeout(Some(TIMEOUT))?;
    control.set_write_timeout(Some(TIMEOUT))?;

    let mut link = fabric.open("peer")?;
    link.init()?;
    control.write_all(&link.destination()?.encode())?;
    let mut remote = [0; Destination::SIZE];
    control.read_exact(&mut remote)?;
    link.connect(&Destination::decode(&remote))?;

    // Each side posts its receive before either side starts sending.
    let sending = if role == "listen" { 0x55 } else { 0xaa };
    let mut payload = Queue::alloc(&[&link], frame::BYTES)?;
    payload.fill(sending);
    let tx = Queue::freeze(payload);
    let rx = Queue::alloc(&[&link], frame::BYTES)?;
    link.post_recv(rx, 1)?;
    sync(&mut control, 1)?;
    link.post_send(&tx, 2)?;

    let deadline = Instant::now() + TIMEOUT;
    let mut received = None;
    let mut sent = false;
    while !sent || received.is_none() {
        link.poll(2, |tag, data| match (tag, data) {
            (1, Some(message)) => received = Some(message),
            (2, None) => sent = true,
            _ => panic!("unexpected completion"),
        })?;
        if Instant::now() >= deadline {
            return Err("transfer timed out".into());
        }
        thread::yield_now();
    }
    let (rx, len) = received.unwrap();
    if len != frame::BYTES || rx[..len].iter().any(|&byte| byte != !sending) {
        return Err("received incorrect payload".into());
    }

    // Confirm verification before either queue closes. Close the listener first.
    sync(&mut control, 2)?;
    if role == "connect" {
        sync(&mut control, 3)?;
    }
    link.close()?;
    if role == "listen" {
        sync(&mut control, 3)?;
    }
    println!("Verified 4096 bytes each way");
    Ok(())
}
