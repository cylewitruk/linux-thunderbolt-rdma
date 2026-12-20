//! JACCL queue and buffer behavior across real loopback sockets.

use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jaccl_rs::{Backend, Destination, Link, wire};
use linux_thunderbolt_rdma::{Buffer, Fabric, Queue, frame};

/// Create a pair of connected streams with no port selection race.
fn sockets() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    (client, server)
}

/// Claim and initialize one endpoint.
fn queue(socket: TcpStream) -> Queue {
    let mut fabric = Fabric::default();
    fabric.streams("peer", [socket]);
    let mut queue = fabric.open("peer").unwrap();
    assert!(fabric.open("peer").is_err());
    assert!(queue.check().is_err());
    queue.init().unwrap();
    queue.connect(&Destination::NONE).unwrap();
    assert!(queue.init().is_err());
    queue
}

/// Wait for a bounded set of successful completions.
fn poll(queue: &mut Queue, count: usize, mut check: impl FnMut(u64, Option<(Buffer, usize)>)) {
    let end = Instant::now() + Duration::from_secs(5);
    let mut seen = 0;
    while seen < count {
        seen += queue.poll(1, &mut check).unwrap();
        assert!(Instant::now() < end);
        std::thread::yield_now();
    }
}

#[test]
fn one_way_sends_progress_without_sender_polling() {
    let (a, b) = sockets();
    let (mut a, mut b) = (queue(a), queue(b));
    let mut buf = Buffer::zeroed(4097);
    buf.fill(0x75);
    let frozen = Queue::freeze(buf);
    for i in 0..8 {
        b.post_recv(Buffer::zeroed(8192), i).unwrap();
        a.post_send(&frozen, i + 10).unwrap();
    }
    let mut next = 0;
    poll(&mut b, 8, |tag, data| {
        assert_eq!(tag, next);
        next += 1;
        let (bytes, len) = data.unwrap();
        assert_eq!(len, frozen.len());
        assert_eq!(&bytes[..len], &frozen[..]);
    });
    poll(&mut a, 8, |tag, data| {
        assert_eq!(tag, next + 2);
        next += 1;
        assert!(data.is_none());
    });
    assert!(Queue::try_thaw(frozen).is_ok());
}

#[test]
fn partial_headers_and_payloads_remain_in_the_posted_slot() {
    let (mut raw, socket) = sockets();
    let mut receiver = queue(socket);
    receiver.post_recv(Buffer::zeroed(8), 3).unwrap();
    for piece in [&[0, 0][..], &[0, 5, 1, 2][..], &[3, 4][..]] {
        raw.write_all(piece).unwrap();
        assert_eq!(receiver.poll(1, |_, _| panic!()).unwrap(), 0);
    }
    raw.write_all(&[5]).unwrap();
    poll(&mut receiver, 1, |tag, data| {
        let (buf, n) = data.unwrap();
        assert_eq!(tag, 3);
        assert_eq!(&buf[..n], &[1, 2, 3, 4, 5]);
    });
}

#[test]
fn invalid_receives_and_disconnect_poison_only_the_affected_endpoint() {
    let (x, y) = sockets();
    let (mut good, mut peer) = (queue(x), queue(y));
    for size in [None, Some(0u32), Some(4096), Some(8193)] {
        let (mut raw, socket) = sockets();
        let mut bad = queue(socket);
        bad.post_recv(Buffer::zeroed(8192), 1).unwrap();
        if let Some(size) = size {
            raw.write_all(&size.to_be_bytes()).unwrap();
        }
        drop(raw);
        let until = Instant::now() + Duration::from_secs(2);
        while bad.poll(1, |_, _| panic!()).is_ok() {
            assert!(Instant::now() < until);
        }
        assert!(bad.check().is_err());
    }
    good.post_recv(Buffer::zeroed(1), 2).unwrap();
    peer.post_send(&Queue::freeze(Buffer::zeroed(1)), 4)
        .unwrap();
    poll(&mut good, 1, |_, _| {});
}

#[test]
fn posted_frames_are_bounded_and_close_cancels_a_stalled_send() {
    let (socket, _idle) = sockets();
    let mut link = queue(socket);
    let msg = Queue::freeze(Buffer::zeroed(frame::DEPTH * frame::BYTES));
    link.post_send(&msg, 1).unwrap();
    assert!(link.post_send(&msg, 2).is_err());
    for id in 0..wire::MAX_RECV_WR {
        link.post_recv(Buffer::zeroed(1), u64::from(id)).unwrap();
    }
    assert!(link.post_recv(Buffer::zeroed(1), 88).is_err());
    drop(link);
    assert!(Queue::try_thaw(msg).is_ok());
}

#[test]
fn registered_ranges_are_disjoint_and_hold_their_owner() {
    let mut words = vec![0u64; 8];
    let base = NonNull::from(&mut *words).cast();
    let token = Arc::new(());
    // SAFETY: the moved vector owns all 64 bytes until the last part drops.
    let bytes = unsafe { Queue::register(&[], base, 64, (words, token.clone())).unwrap() };
    let (mut head, mut tail) = Queue::split(bytes, 17);
    head.fill(1);
    tail.fill(2);
    let Err((tail, head)) = Queue::unsplit(tail, head) else {
        panic!("reversed")
    };
    let Ok(joined) = Queue::unsplit(head, tail) else {
        panic!("adjacent")
    };
    assert_eq!(joined[16..19], [1, 2, 2]);
    assert!(Queue::unsplit(joined, Buffer::zeroed(8)).is_err());
    assert_eq!(Arc::strong_count(&token), 1);
}

#[test]
fn frame_contract_matches_short_final_and_full_descriptor_encoding() {
    use frame::{BYTES, DEPTH, Header};
    // The peer port can vary independently of the reserved path.
    for hop in [8, 9, 10] {
        for suffix in 0..=0xff {
            let expected = (suffix % 16 == 0).then_some(hop as i32);
            assert_eq!(frame::path((hop << 8) | suffix), expected);
        }
    }
    for bad in [0, 0x700, 0x710, 0x720, 0x7f0] {
        assert_eq!(frame::path(bad), None);
    }

    for bad in [0, DEPTH * BYTES + 1, usize::MAX] {
        assert_eq!(frame::count(bad), None);
    }
    for n in 1..=BYTES {
        let mut header = Header::send(n);
        assert_eq!(usize::from(header.size), n % BYTES);
        assert_eq!(header.received(BYTES), Some(n));
        header.sof = 0;
        assert_eq!(header.received(n), Some(n));
        assert_eq!(header.received(n - 1), None);
        assert_eq!(header.received(BYTES + 1), None);
    }
    let mut intermediate = Header::send(BYTES + 1);
    assert_eq!(intermediate.received(BYTES + 1), Some(BYTES));
    intermediate.size = 3;
    assert_eq!(intermediate.received(BYTES + 1), None);
}

/// Give each directed endpoint its own device name and enqueue all requests
/// before serving in reverse edge order. Identical tags stress peer isolation.
fn topology(nodes: usize, edges: &[(usize, usize)], virtual_edges: &[(usize, usize)]) {
    use jaccl_rs::{ChannelOptions, ChannelSetBuilder, MemoryStore, SetupContext};
    use std::net::{IpAddr, Ipv4Addr};
    use std::thread;

    let roster: Vec<_> = (0..nodes).map(|id| id as u64 + 17).collect();
    let mut members: Vec<_> = roster
        .iter()
        .map(|&id| {
            let builder =
                ChannelSetBuilder::new(id, &roster, 1).advertise(IpAddr::V4(Ipv4Addr::LOCALHOST));
            (Fabric::default(), builder)
        })
        .collect();
    for &(a, b) in edges {
        let streams = (!virtual_edges.contains(&(a, b))).then(sockets);
        let (left, right) = streams.unzip();
        for (src, dst, socket) in [(a, b, left), (b, a, right)] {
            let name = format!("from-{src}-to-{dst}");
            let (fabric, builder) = &mut members[src];
            if let Some(socket) = socket {
                fabric.streams(&name, [socket]);
            } else {
                #[cfg(target_os = "linux")]
                fabric.service(&name, "/dev/tbuc-loop", Ipv4Addr::LOCALHOST);
                #[cfg(not(target_os = "linux"))]
                unreachable!("virtual controller requires Linux");
            }
            *builder = builder
                .clone()
                .peer(roster[dst], name, ChannelOptions::default());
        }
    }

    let store = MemoryStore::new();
    let handles: Vec<_> = members
        .into_iter()
        .map(|(mut fabric, builder)| {
            let store = store.clone();
            thread::spawn(move || {
                let cx = SetupContext::new(Some(Instant::now() + Duration::from_secs(10)), None);
                builder.connect(&mut fabric, &store, &cx).unwrap()
            })
        })
        .collect();
    let mut sets: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    let until = Some(Instant::now() + Duration::from_secs(5));
    let mut jobs = vec![];
    for &(a, b) in edges {
        let left = sets[a].take(roster[b]).unwrap();
        let right = sets[b].take(roster[a]).unwrap();
        let request = [a as u8, b as u8];
        let ticket = left.submit(44, &request, until).unwrap();
        jobs.push((left, right, ticket, request));
    }
    for (left, right, ticket, request) in jobs.into_iter().rev() {
        let mut bytes = [0; 2];
        let msg = right.serve(&mut bytes, until).unwrap();
        assert_eq!((msg.tag, msg.len, bytes), (44, 2, request));
        bytes.reverse();
        right
            .reply(msg.request.unwrap(), 55, &bytes, until)
            .unwrap();
        let mut received = [0; 2];
        let reply = left.wait(ticket, &mut received, until).unwrap();
        assert_eq!((reply.tag, reply.len, received), (55, 2, bytes));
    }
    assert!(sets.iter().all(|s| s.peers().next().is_none()));
}

#[test]
fn three_rank_full_mesh() {
    topology(3, &[(0, 1), (1, 2), (2, 0)], &[]);
}

#[test]
fn five_rank_sparse_fabric() {
    topology(5, &[(0, 1), (0, 2), (1, 3), (1, 4)], &[]);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a signed tb_uc_loop on Linux"]
fn mixed_kernel_and_stream_edges() {
    topology(
        5,
        &[(0, 1), (0, 2), (0, 3), (0, 4), (1, 3), (2, 4)],
        &[(0, 1), (0, 3), (2, 4)],
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires the Apple RDMA provider"]
fn native_provider_rejects_an_unknown_edge_without_falling_back() {
    let mut fabric = Fabric::default();
    fabric.apple("native", "no-such-rdma-device");
    let err = fabric.open("native").err().unwrap().to_string();
    assert!(err.contains("no-such-rdma-device"), "{err}");
}
