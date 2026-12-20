# Thunderbolt transport measurements

These measurements and digests identify historical development builds.
Mapped tests used the unreleased native Linux provider in jaccl-rs. The
external benchmark harnesses and binaries are outside this source release.

## Rust endpoint ownership

A direct 40 Gb/s link connected an Intel Core i7-1260P running Linux
7.0.0-48-generic to an Apple M4 Max. Only the Linux driver changed. Both
builds kept the 200 ns spacing. Each load used the same release binaries
and Linux CPU 6 in performance mode. A denotes the previous driver and B
the Rust endpoint build with direction-specific DMA mappings. The load
order was ABBA, BAAB, ABBA, BAAB, ABBA.

Times are pooled median / p99 in microseconds, nearest rank. RTT includes
the equal-sized reply. Collective bytes are per rank. Linux timed routed
operations. Calls are per build and transfer mode.

| Operation | Calls | Mapped A (µs) | Mapped B (µs) | Copied A (µs) | Copied B (µs) |
| ---- | ----: | ----: | ----: | ----: | ----: |
| 4 KiB RTT | 10,240 | 9.41 / 19.83 | 9.49 / 16.54 | 9.76 / 22.51 | 9.69 / 21.13 |
| 8 KiB RTT | 20,480 | 13.35 / 20.13 | 13.31 / 17.96 | 13.69 / 18.65 | 13.72 / 17.84 |
| 12 KiB RTT | 10,240 | 21.13 / 33.00 | 21.07 / 33.36 | 21.29 / 26.52 | 21.34 / 28.23 |
| 16 KiB RTT | 10,240 | 20.34 / 29.22 | 20.23 / 26.32 | 21.19 / 26.10 | 21.22 / 28.69 |
| 32 KiB RTT | 10,240 | 35.79 / 49.54 | 35.61 / 47.94 | 36.94 / 45.70 | 37.03 / 52.49 |
| 128 KiB RTT | 10,240 | 97.20 / 126.91 | 96.65 / 114.62 | 116.09 / 141.05 | 116.30 / 141.69 |
| 8 KiB all-gather | 20,480 | 7.15 / 10.35 | 7.16 / 10.30 | 7.57 / 9.58 | 7.55 / 10.10 |
| 128 KiB all-gather | 10,240 | 59.86 / 84.53 | 59.13 / 82.45 | 65.23 / 80.62 | 65.36 / 86.23 |
| 8 KiB u32 sum | 20,480 | 6.94 / 10.17 | 6.94 / 10.31 | 6.96 / 9.54 | 6.94 / 9.48 |
| 128 KiB u32 sum | 10,240 | 58.30 / 83.02 | 57.84 / 82.36 | 66.36 / 88.12 | 66.38 / 83.02 |

For a registered 8 KiB request and 32 KiB reply, the median was 17.38 µs
on both builds. The pooled p99 reached 8.27 ms on A and 1.67 ms on B.
All 698 samples over 500 µs fell in four sessions, two per build. In each
case the Linux peer's next wait-and-reply interval also exceeded 500 µs.
This does not distinguish delayed transmit completion from a delayed
receive or requester scheduling.

Each load ran the route_bench operations with mapped buffers, followed
by slot_latency, then the same routed operations with ordinary copies.
The routed tests used 32 warmups and 1,024 samples per size in the table's
RTT order, repeating 8 KiB last. Final buffers were checked after each
batch. The Apple requester timed registered channels at depth 8 with 64
warmups and 2,048 byte-checked samples. All 60 connections closed with
no pending sends.

Across the routed RTT sizes the median changed by less than 1% in both
modes. At 128 KiB, twice the payload divided by median RTT gives 2.70
and 2.71 GB/s of mapped round-trip payload respectively. Tail changes
varied, including a higher p99 for copied 32 KiB RTTs on B.

A separate channel-only run used BAAB, ABBA, 64 warmups and 8,192 checked
samples per load. Across 32,768 RTTs per build A measured 17.46 / 30.42 µs
and B 17.50 / 30.50 µs. Neither exceeded 500 µs. The intermittent stalls
remain unexplained. The repeat does not replace the mixed-run results.

Source digests use the sorted manifest method below.

| Source | SHA-256 |
| ---- | ---- |
| A kernel | `466b6269dd890fd3b694e86cc30ddd8589baabb2f6a0aa2e9aca16aaee0f6208` |
| B kernel | `86b29cb3e4fd26e8aa041cb484e157604cf333f9a0ae3b2aa9eddff7e302a628` |
| jaccl-rs provider | `439a97f310aa23e00b5cc5ddfc631fa182a077a91424a6c110dacc19258781ff` |

## Mapped receive latency

On a direct 40 Gb/s link between an Intel Core i7-1260P running Ubuntu
7.0.0-48-generic and an Apple M4 Max, an isolated two-frame receive
sometimes stalled for about 1 ms. The driver requests a 200 ns gap when
posting exactly two frames to an empty software queue.
A pilot at 80 ns still stalled. Both 160 and 240 ns
avoided the long waits in that sweep. This is an empirical workaround.
A separate diagnostic build had no waits over 500 µs at 100, 140
or 200 ns in 9,216 calls per setting. The requested CPU delay does not
guarantee the interval between writes at the controller. The underlying
cause and results on other hardware remain unverified.

An empty queue means the application has consumed all previous receives.
Completed slots still awaiting consumption count as posted. Routing splits
12 KiB into 8 KiB and 4 KiB. Diagnostic counters confirmed one spaced
pair per call across 3,168 routed 12 KiB operations and no three-frame
posts. A 12 KiB channel slot uses three frames and skips both gaps.

Each cell gives pooled median / p95 / p99 in microseconds on the timing
rank. RTT includes an equal-sized reply. Collective sizes are per rank.

| Operation | Calls per arm | Original | Spaced |
| ---- | ----: | ----: | ----: |
| Routed 8 KiB RTT | 4,096 | 13.82 / 966.44 / 1042.52 | 13.33 / 17.54 / 22.20 |
| Routed 8 KiB all-gather | 4,096 | 7.66 / 982.75 / 1042.04 | 7.21 / 7.91 / 11.40 |
| Routed 8 KiB u32 sum | 4,096 | 7.30 / 967.75 / 1034.35 | 6.96 / 7.75 / 10.10 |
| Routed 12 KiB RTT | 2,048 | 21.91 / 983.60 / 1048.50 | 21.36 / 22.00 / 28.00 |
| Mesh 8 KiB RTT | 2,048 | 15.83 / 20.46 / 1018.71 | 17.46 / 21.00 / 35.83 |
| Registered channel 8 KiB request, 32 KiB reply | 4,096 | 17.79 / 21.00 / 31.88 | 17.75 / 21.71 / 33.12 |

The routed 8 KiB RTT exceeded 500 µs in 279 original calls and zero
spaced calls. Channel performance was similar with
receives already posted. The tests cover two hosts only.

Mesh RTT medians were sensitive to run order. They rose from 15.08 and
15.92 µs to 17.12 and 17.58 µs in the main comparison. A separate
diagnostic module alternated the requested spacing in two four-run blocks
(0/200/200/0 then 200/0/0/200 ns). Two 8 KiB batches per launch yielded
8,192 RTTs per setting. Pooled median / p99 shifted from 14.96 / 1042.79
to 13.88 / 26.50 µs. Only the tail improvement reproduced consistently.

### Method

Build that provider in release mode with mapped buffers and pin the
Linux process to logical CPU 6.
Alternate original, spaced, spaced, original, reloading the module each
time. Use the route_bench operations with 32 warmups and 1,024 samples
per size. Run routed with Linux timing 2, 8, 12, 16, 32 and 8 KiB in
order, then mesh with the Apple host timing 8 and 16 KiB. Check the
final buffers after each batch. Run slot_latency with the Apple requester,
depth 8, 64 warmups and 2,048 byte-checked samples. Compute nearest-rank
percentiles from the raw times.

Source digests over sorted SHA-256 manifests from clean source directories
are listed below. Run the command from each project root.

```sh
for dir in kernel crates/jaccl-rs/src; do
    if test -d "$dir"; then
        find "$dir" -type f | LC_ALL=C sort | xargs shasum -a 256 | shasum -a 256
    fi
done
```

| Source | SHA-256 |
| ---- | ---- |
| Original kernel | `2081b5cf175354783a2ffdd1d251cf7f3fbf89e0c28b5a422d869e13d9f79767` |
| Spaced kernel | `b6c3b889396da486e4783f4f0f8c2cec5b832c8cfd0a3363921156e24b248fa0` |
| jaccl-rs library | `66947bfe5b0044ad105b079436452c5f91dd7d03dbf3ee1ae6fdb103051c2687` |

### Mapped refills

A mapped receive larger than 32 KiB appended to a nonempty queue requests
a single 400 ns gap before its final descriptor. This keeps small posts
and copied receives outside the refill workaround. The gap targets
replenishment during an active transfer. The measurements do not establish
a benefit for large posts to an empty queue or identify the physical cause.

Both hosts ran two-rank streaming all-gather on the 40 Gb/s link above
with jaccl-rs `4a0d5e4c`, mapped Linux buffers, `SizeClasses::Enabled`
and `StreamWindow::Extended`. Linux ran without CPU pinning. A used the
isolated-pair rule only. B added the refill gap. The module was reloaded
for each run in order ABBA BAAB, with 16 warmups and 512 calls per size.
Each sample uses the longer rank duration. Cells give p50 / nearest-rank
p99 in µs, taking the median of each statistic across the four runs.

| Bytes per rank | A (µs) | B (µs) |
| ---- | ----: | ----: |
| 2,097,120 | 944.0 / 986.8 | 945.5 / 983.8 |
| 2,097,121 | 769.8 / 1,429.8 | 772.5 / 797.4 |
| 2,097,152 | 769.5 / 1,453.1 | 772.6 / 801.4 |
| 2,359,224 | 865.2 / 1,162.3 | 868.1 / 908.1 |
| 4,194,304 | 1,501.3 / 1,862.8 | 1,508.8 / 1,559.8 |
| 8,388,608 | 2,993.7 / 3,604.7 | 2,992.6 / 3,063.0 |

At 2 MiB the median increased by 3.2 µs. A call can refill multiple
times. Of 2,048 calls, 36 on A and none on B exceeded their run median by
more than 500 µs. The gap does not bound worst-case latency.

A separate ABBA check used the same builds with `slot_latency`, eight
queued slots and the Apple requester. Request and reply payloads were
64 bytes smaller than the slot. Each run checked 2,048 replies after
64 warmups. Taking the median of the two run medians per build, RTTs on
A / B were 28.19 / 27.46 µs at 36 KiB, 43.96 / 44.08 µs at 64 KiB
and 80.71 / 80.50 µs at 128 KiB.

The manifest command above gives these kernel source digests.

| Build | SHA-256 |
| ---- | ---- |
| A | `bfec6cbe9116753c1dbb52f9d1dd4b190528d728492fe75a91ae7e3a7522dc96` |
| B | `0680642ced6adef212cbb43b9aed88130cbdda80dfadd9779b07c822aa0fbead` |

### Shared completion queues

A separate prototype published per-direction completion counts and RX
lengths through a read-only page. The mapped client retired successful
operations without a completion syscall. Submission still used the driver.
In the same prototype build, median 8/32 KiB registered RTT from the Apple
host was 17.38 µs polling directly, 17.67 µs with a dedicated kernel
poller and 128.12 µs with interrupt callbacks. Run order was direct,
worker, interrupts, worker, direct with 128 warmups and 8,192 checked
exchanges per launch. The worker consumed over 99% of one additional
logical CPU during those exchanges. Direct polling remains the default.

## Single-tunnel reliability

On a 20 Gb/s single-lane link between Intel Tiger Lake and Apple silicon,
Linux used the spaced kernel above with `allow_hop8=1`, Thunderbolt IP down
and control traffic on Wi-Fi. Two native `--reopen=2` sessions each passed
a 4 KiB exchange in both directions. Two mapped collective checks then
passed with 77 RX and 77 TX frames each and no pending sends. Those checks
added a control handshake after the final barrier and alternated which
peer closed first.

Linux reported a host disconnect 3.17 s after logging the last close.
Controller runtime suspend then timed out. After a stock driver rebind
and cable reconnect, the controller still reported a runtime power error.
Both peers established path 8, but the first registered 8 KiB request
timed out with all three TX frames pending. With the module removed,
stock IP showed carrier on both ends and zero received packets on Linux.
There was no stock data check between the reconnect and the failed request.

A warm reboot restored stock IP in both directions. With runtime suspend
disabled on the active Linux controller before loading the module, two
native sessions passed again. Registered 8 KiB requests with 32 KiB replies
also passed in both directions. Median RTT was 3.987 ms with Linux
requesting and 3.983 ms with Apple requesting, each over 192 checked
exchanges after 16 warmups.

The ordinary collective check without the extra handshake then passed on
Apple but timed out on Linux after the reductions. Linux recorded 76 RX
and 77 TX frames. Tunnel removal timed out too. Keeping the controller
awake did not prevent the failure. The counters cannot distinguish a
missing frame from a missed completion. Reliable reopening remains unproven.

### Separating delivery, close and reopen

Repeated measurements on the same cable with the same signed driver and
one 20 Gb/s lane in each direction gave two very different results.
The fast runs followed an automatic disconnect and rediscovery. Linux
reported no speed change. The trigger for the change is unknown.

| Operation | Slow median | Fast median |
| ---- | ----: | ----: |
| Registered 8 KiB request, 32 KiB reply, Linux requester | 3,986.78 µs | 33.43 µs |
| Same, Apple requester | 3,983.38 µs | 33.40 µs |
| Routed 4 B request, 4 B reply | 4,000.14 µs | 17.05 µs |
| Routed 128 KiB request, 128 KiB reply | 4,000.17 µs | 153.21 µs |
| Routed barrier | 2,000.06 µs | 6.66 µs |

Each registered run checked 192 exchanges after 16 warmups. Each routed
sweep timed 64 calls per size after eight warmups, then 256 barriers on
the same connection. The table uses the first batch for repeated sizes.
All-gather and sum, which exchange data in both directions concurrently,
also took about 2 ms in the slow sweep. A separate 4 B ping-pong test
measured a median Linux send of 2.002 ms and reply wait of 1.998 ms.
The Apple reply send completed locally in 69 µs.

On a single slow registered connection, adding 0, 500 or 1,000 µs before
either the request or the reply gave median total cycles of 3.987, 3.987
and 4.987 ms respectively, including the pause. The diagnostic alternated
which peer paused, with eight samples per delay and peer. The 1 ms steps
are observable. The measurements do not identify which device schedules
the transfers.

Two more first-session tests isolated the last barrier. Both started
with Linux IP down from boot, after the Apple IP login retries ended.
With immediate teardown, Apple finished the barrier in 2.01 ms. Linux
timed out **inside that barrier** after 8 s, with 76 RX and 77 TX.
On a separate boot, both ranks acknowledged the end of the barrier over
the control connection before either released the queue. Linux then
closed first. Apple spent 19.7 µs in the barrier and Linux spent 1.98 ms.
All 77 frames arrived in each direction. Each host timed its own call.
The handshake and close order changed together.
This supports a teardown race but does not prove where
the frame or its completion was lost.

A separate boot with only the stock drivers reproduced a reopen failure.
The initial connection and two reopens passed 60 pings in total. The
third reopen showed carrier but lost all ten pings. A subsequent attempt
failed address resolution. Conversely, with Linux IP down from boot, UC
also stalled on the first frame of a later session. Neither switching
from IP to UC nor the UC module itself is necessary for a reopen failure.
Test delivery in both directions after idle.

### Checking the link before opening a tunnel

On another cable with the same hosts and ports, the first three consecutive boots
reported one 20 Gb/s lane each way. Stock IP returned every ping before
loading the module. Latency varied by boot.

| Boot | Stock IP mean RTT (1,472 B payload) | Registered median RTT (Linux requester) | Registered median RTT (Apple requester) |
| ---- | ----: | ----: | ----: |
| Initial | 1.595 ms | 1,986.35 µs | 1,984.38 µs |
| First warm reboot | 0.263 ms | 35.15 µs | 31.73 µs |
| Second warm reboot | 1.617 ms | 1,986.80 µs | 1,983.96 µs |

For each boot, Linux sent ten pings at each payload size in order
(56, 1,472, 56 bytes) with a 40 ms interval, MTU 1500 and fragmentation
disabled. Linux then took Thunderbolt IP down and used the same signed
driver with path 8 and Wi-Fi control. Each registered run checked 192
8 KiB requests and 32 KiB replies after 16 warmups.

On the first warm reboot, 20 consecutive sessions completed with no
pending sends at close. The final registered medians were 25.42 µs and
31.79 µs respectively. On the initial boot, the sixth session stalled
before its first completion and stock IP then failed address resolution.

Compare small and full-size pings and check the change in Linux
`rx_crc_errors`. A separate failing link state passed small pings but lost
all full-size pings with RX CRC errors. A low average over successful
small pings can hide that failure. Confirm latency with a checked data
exchange before relying on the link. The sample is too small to set
a general threshold. The trigger for the fast state remains unknown.

### Directional checks

Two slow boots on the same pair showed a periodic delay in one
direction. With the UC module unloaded, each endpoint sent 256-byte
UDP datagrams 2,413 µs apart over stock IP. The receiver measured
successive gaps using its own clock. Each direction used 32 packets
per run, one sender at a time. Across three runs, median gaps on
Apple were 2,413–2,417 µs. On Linux, each run had 24 gaps within 90 µs
of 2 ms and seven within 90 µs of 4 ms. This measures arrival spacing
in userspace, including any scheduling delay.

After a UC stall, Linux failed to resolve the peer address over
stock IP. With a temporary neighbor entry for the verified peer
address, Linux sent four small and four full-size pings. Apple counted
eight incoming packets and 6,448 additional bytes in each direction.
Linux recorded no new received packets. Check both endpoints' counters
when diagnosing a timeout. Local transmit counts cannot establish
delivery.

Reserving idle queues on both endpoints let the active UC tunnel use
matching path IDs 9 and 10 after stalls on 8. Both alternate paths
passed checked exchanges and subsequently stalled on reopening.
Ring indices changed with the path IDs. A fourth queue allocation
failed on Apple. These results do not support automatic path rotation
or retrying application messages.

### Same cable and Apple port

Repeating the directional check with a second Linux host changed the
result. Both ran the same kernel and probe binaries. Each row covers
three runs with 31 arrival gaps per direction per run.

| Linux connection manager | Negotiated width | Apple → Linux gaps within 90 µs of 2,413 µs | Apple → Linux gaps within 90 µs of 2 or 4 ms |
| ---- | ----: | ----: | ----: |
| Firmware | 1 × 20 Gb/s | 0/93 | 93/93 |
| Software | 2 × 20 Gb/s | 84/93 | 0/93 |

In reverse, all 93 gaps on each link were within 90 µs of 2,413 µs.
Both links returned all 180 pings without increasing Linux RX CRC
errors. The second host required reversing the plug at the Linux end
to establish a link. The comparison changes the controller, firmware,
plug orientation and negotiated width together.

On the second host, six consecutive path 8 sessions completed with
zero sends pending at close. Four registered runs used the same
8 KiB request and 32 KiB reply protocol as above. Median RTT ranged
from 20.71 to 21.79 µs across both requester orders. Between the two
pairs, two collective smoke tests each closed with 77 frames in each
direction. After unloading the module and restoring stock IP, all
30 pings returned. A second port-down event in the Apple controller
log during discovery was compatible with two lanes in each direction
on Linux. Check negotiated width and delivery directly.

## Single-tunnel reconnects

An Intel Ice Lake host running Linux 7.0.0-48-generic connected to
Apple silicon over one 20 Gb/s lane. Linux kept Thunderbolt IP down
and used the same signed module with `allow_hop8=1` for 17 mapped and
six copied sessions. Each session opened one queue, exchanged traffic
in both directions and closed with zero pending sends.

| Test interval | Linux TX / RX HopID | Sessions passed |
| ---- | ---- | ----: |
| Before reboot | 8 / 8 | 8/8 |
| After Linux boot, during Apple IP login retries | 8 / 9 | 3/3 |
| After Apple IP login timed out | 8 / 8 | 4/4 |
| After five minutes idle | 8 / 8 | 8/8 |

The controller trace shows two retries of the second teardown command,
one at 8 / 9 after 5.18 s and one at 8 / 8 after 5.07 s. Both completed
and the next session opened without intervention. A separate diagnostic
build forced Linux TX 9 / RX 8 for one successful exchange. These tests
cover sequential connections on one controller.
