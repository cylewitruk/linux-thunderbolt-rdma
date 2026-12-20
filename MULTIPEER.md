# Concurrent Thunderbolt peers

## Result

Two native queues and one TCP data edge on one direct cable completed
12 consecutive four-rank runs on the tested driver. The requester alternated
between an Apple M4 Max and an Intel Core i7-1260P running Ubuntu
7.0.0-48-generic. Each run used three separate responding ranks on the
other host. No request or connection was retried by the test harness.

| Final build | Apple asking | Intel asking |
| ---- | ----: | ----: |
| Complete runs | 6 | 6 |
| Verified RPCs | 2,304 | 2,304 |
| Runs with the second path activated first | 4 | 3 |
| Full-size IP echo replies before and after | 48/48 | 48/48 |

The original workload submitted four 8 KiB requests to each peer before
waiting in reverse order for twelve 32 KiB replies. Repeated tags across
peers carried distinct data. Each run checked 32 batches byte for byte.
Both native queues retired 1,152 frames each way per run with no partial
receive or outstanding transmit at close. Four 1,472-byte ICMP payloads
were checked before and after every run. A preceding build passed another
12 alternating runs before adding setup diagnostics and adjusting failure
cleanup. No timing claims are made for these trials.

## Two separate issues

1. **Path assignment.** The original two physical failures logged wire
   path 10 on local ring 2 and path 9 on ring 3. Shared opening order fixed
   the HopIDs, but the racing connection handshakes still chose the rings.
   Reserve the idle pair with the locally advertised HopID. Allocate frame pools and
   enable tunnels only after validation. The final logs show 9 on 2 and
   10 on 3 even when 10 activated first. These numbers come from the test
   hardware. They are never used as a ring selection rule. No payload
   mutex, pacing or serialization between queues was added.
2. **Setup.** A separate side-channel timeout also occurred on a TCP-only
   control. Moving the store to the responding process alone still failed
   once when that process ran on macOS. A fixed store port also collided
   once. The test harness used the Linux service endpoint and advertised
   a dynamically bound port. Hosting `TcpStoreHost` on Linux worked
   consistently on this pair. The cause
   of the intermittent macOS-hosted setup errors remains open.

The earlier loss of full-size stock IP traffic did not recur. This verifies
a mitigation on this pair. It does not isolate a controller, cable or
firmware fault. The known-bad allocation was not deliberately forced on
the live link. Other cables, controllers, sleep and physical hot-unplug
under load remain unqualified.

## Test conditions

The tests used jaccl-rs 0.3.0 and Rust 1.100.1. The external test harness
swapped the asking and serving hosts and used a fresh control port for
each run. Controls exercised TCP alone, one native and two stream peers,
two native peers without stream data, and bursts of one, two and four
requests. The [software controller tests](scripts/test-loop.sh) cover
mixed edges, reverse activation and teardown races without a cable.
