# Linux device interface

The [ioctl definitions](../kernel/tb_uc.h) and
[mapped loopback test](../tests/mapped.c) describe the experimental
64-bit Linux interface. All arguments are immediate unsigned long
values. Pass zero for an unused argument. There is no 32-bit compat
handler or runtime ABI negotiation.

## One queue pair per open

1. Open a peer's `/dev/tbuc-*` node with `O_RDWR`. Each open reserves
   a transmit path and two controller rings. For multiple queues on
   one cable, reserve in the same logical order on both hosts.
2. Exchange queue pair numbers (QPNs) over a separate control connection.
   Each QPN shifted right by eight identifies the sender's transmit path.
   The driver reserves that exact path for receive. The two directions
   may differ. Pair each QPN with its logical queue index during setup.
   A valid QPN for the wrong queue can connect to that queue.
   Pass the full QPN unchanged. Linux emits a zero low byte. The driver
   requires bits 0–3 to be zero and ignores bits 4–7, which vary across
   Apple ports (observed low bytes include `0x10` and `0x20`).
3. Map RX now if using explicit receive posting. Connect each endpoint
   once with its peer's QPN. Coordinate readiness before sending.
4. Exchange messages, check completion and confirm remote receipt.
   Stop the queue before releasing the file and mappings.

| Command | Argument | Success |
| ---- | ---- | ---- |
| `UC_QPN` (0x7540) | 0 | Local QPN |
| `UC_CONNECT` (0x7541) | Remote QPN | 0 |
| `UC_DRAIN` (0x7542) | 0 | TX frames still pending |
| `UC_DEPTH` (0x7545) | 0 | Usable frames per direction |
| `UC_SEND` (0x7546) | TX span | Bytes accepted |
| `UC_STOP` (0x7547) | 0 | 0 after retirement |
| `UC_POST_RX` (0x7548) | RX span | Bytes posted |
| `UC_RECV` (0x7549) | Oldest posted capacity in bytes | Received message length |

Before connection or after a failed connect, `UC_STOP` returns `ENOTCONN`.
Close the descriptor and release any mappings to free the reservation.
If `UC_CONNECT` returns `EINVAL`, check the remote QPN in the setup log.
A valid path 8 (for example `0x820`) requires `allow_hop8=1`. A receive
path already held by another queue returns `EBUSY`.

## Frames and completion

One send is one nonempty message. It occupies the ceiling of its size
divided by 4096 in frames. Keep each direction within `UC_DEPTH` frames.
Agree on the exact frame count before receiving. A 4097-byte message
needs a two-frame receive. A mismatched frame count or an ordinary read
with insufficient byte capacity can return `EPROTO` and permanently fail
the queue. Some Apple sends with final frames of 1–12 bytes stalled
during testing. Agree on padding at the application layer.

Ordinary `write` copies into the transmit ring. Without an RX mapping,
the driver keeps receives posted and `read` copies out a validated message.
Data operations return `EAGAIN` for incomplete work or a full queue.
Poll with a deadline. After loss, framing errors or a failed connection,
close and recreate the queue.

## Mapped transfers

Use `MAP_SHARED` with read and write permissions. Each file owns at most
one arena per direction. Map TX at byte offset zero before or after a
successful connection. Map RX at a byte offset of one **host page**
before connecting. Mapping RX replaces automatic posting and `read`.

On 4 KiB hosts each connected queue allocates about 4 MiB per direction
for ordinary I/O. Mapped RX replaces its pool. Mapped TX adds the arena
to the existing TX pool so ordinary writes remain available.

For `UC_SEND` and `UC_POST_RX`, put the frame-aligned byte offset in
the high 32 bits and the byte count in the low 32 bits. RX spans must
cover whole frames. Stay within both the requested mapping and the ring
capacity. The kernel sees a page-rounded mapping and bounds the range
by the smaller of this size and the ring capacity.

- Keep TX data immutable until completion. `UC_DRAIN` returns immediately.
  Zero means all local sends have completed. For FIFO retirement account
  for every later frame, including ordinary writes.
- Post exclusive RX ranges. Pass the oldest posted capacity to `UC_RECV`
  and consume only the returned length. Finish reading before reposting.
- Confirm delivery with the peer before `UC_STOP`. Stop drains callbacks
  and reports the disconnect result. It can be repeated. Mappings retain
  the allocation after closing the descriptor. Unmap both when finished.

## Single-tunnel controllers

The experimental module parameter `allow_hop8=1` lets every port allocate
path 8 in either direction. On a dedicated link, keep the Linux IP interface
administratively down from attachment through shutdown. On single-tunnel
firmware an active IP tunnel blocks RDMA even if another path number is free.
Losing an IP address alone may leave the path reserved. Retain the cable addresses
for GIDs and use a separate network for setup and management.

Allow time for firmware retries during `UC_STOP` or close. A
[second-stage teardown retry](../BENCHMARKS.md#single-tunnel-reconnects)
added about five seconds on one controller.

Reopening failed on some controllers even after successful transfers.
Check delivery in both directions after closing, restoring IP and idling.
Keep physical access available for recovery. See the
[observations](../BENCHMARKS.md#single-tunnel-reliability).
