# Thunderbolt UC transport for Linux

An experimental Linux peer for Apple's AD/FA57 service. Target Linux 7.0 x86-64
with Rust and USB4, and macOS with Thunderbolt RDMA enabled. Use a direct cable
between trusted test hosts. Keep stock ThunderboltIP for addressing and control.
The driver handles one physical hop. Each
direct edge has its own device, queue pairs and failure state. No routing across
missing physical edges is implicit.

## Layers

- The Linux service publishes the AD property and matches AD, FA57 v1.0.
  Each matched service has its own root-only misc device. Each open reserves
  the first available transmit path starting at 9. This leaves 8 for IP even
  during login. The experimental module option `allow_hop8=1` starts at 8
  instead. The QPN is the path shifted left 8 bits.
  Each QPN advertises its sender’s transmit HopID. Reserve the peer’s
  advertised ID for receive. The two directions can use different IDs.
  Reject a collision even when the allocator offers a higher ID.
  Require QPN bits 0–3 to be zero. Ignore bits 4–7, which have varied
  across Apple ports (observed low bytes `0x10` and `0x20`).
  The software controller cross-wires two ends within one shared ID namespace.
  Reserve both idle NHI rings under the same peer lock as the transmit
  path, before concurrent handshakes. Use the controller's allocator.
  Each unconnected file holds two rings and their interrupt resources.
  Allocate payload pools and start the rings only on validated connect.
  The file's result under its I/O lock gates data access until activation.
  A failed handshake releases the rings and preserves the error for I/O.
  An idle reservation releases its rings on close or removal.
- Rust owns peer admission, file state, the domain worker, path and HopID
  lifetimes, transfers and frame validation. The C bridge registers dynamic
  misc devices, translates file operations, handles service and power callbacks
  and accesses NHI descriptor bitfields, interrupts and DMA primitives.
  Ordinary reads and writes copy through kernel-owned frame buffers.
  A file can map an RX arena before
  connection and a TX arena before or after connection. Mapped RX replaces automatic posting
  with explicit frame-aligned receives, returned only on validated completion.
  Submissions name a checked frame offset and byte count.
  The VMA pins the file, the file owns the allocation, and explicit shutdown
  drains the path even when a buffer outlives the link.
  No physical addresses or arbitrary memory keys are exchanged.
- One descriptor per 4 KiB frame, length zero denotes 4096. Use FRAME mode,
  TX and RX end-to-end credits, SOF 1 and EOF 2 (more) or 3 (final). Accept missing SOF
  on final receives. Check received byte and frame counts against posted capacity.
  With no wire sequence number, a framing error fails the queue. UC gives no
  delivery guarantee. Verify bytes on both ends and complete an application
  round trip before claiming success.
- The reference userspace backend implements jaccl-rs Link and Backend. It owns
  buffers until FIFO completion and polls nonblocking receives. The kernel
  submits native sends inline. Only TCP uses a bounded writer thread to
  progress short writes independently. Use upstream channel setup, credit handling,
  deadlines and framing. One Fabric selects the native RdmaBackend, Linux
  service or supplied TCP sockets per edge. Native edges retain registered
  memory. Staged edges can share those buffers when CPU accessible.
- Test the same userspace code over a local message socket, including loss,
  invalid framing and independent peers. Only a separate physical test proves
  DMA. Compare 4, 8, 16 and 32 KiB and segmented transfers before tuning.
  Registered GPU storage, one-sided operations and an ibverbs provider are
  outside the initial data path.

## Lifetime

A service and its open files share a Rust `Arc<Peer>`. Each file and the
online set hold an `Arc<Endpoint>`. The endpoint has no back-reference.
Take the peer mutex before the endpoint mutex. Data operations take only
the endpoint mutex. Never hold either across the firmware handshake or
a workqueue flush.

Setup and active shutdown run on the ordered domain queue. Removal detaches
the whole online set before draining it. A pending worker then finds a retired
endpoint and drops its reference. Final release flushes the worker from process
context. A condition variable synchronizes competing retirements. The first
retirement stops RX then TX, drains callbacks, disconnects, releases the rings
and HopIDs and unmaps DMA. Repeated `UC_STOP` returns the saved result.

The VMA pins the file. Its zeroed pages outlive the DMA mappings, including
through controller removal. Each mapped host page has one DMA address.
TX maps for device reads and RX for device writes. Only pages requiring
synchronization take the explicit sync path. PM and
reboot notifiers drain before device shutdown. The PCI pre-unbind notifier
drains the affected controller before NHI removal takes the domain mutex
outside the ordered queue. Close and recreate channels after sleep or loss.

## Kernel boundary

Linux 7.0 has no Rust service or ring API for Thunderbolt. The Rust misc
registration options require a static name. This driver needs a dynamic
name and parent per service. The bridge also preserves in-atomic user
copies with fault retry outside the endpoint lock. Rust uses typed opaque
pointers for those interfaces and kernel mutexes, work and allocations.

XDomain pointers are borrowed. The service must drain the detached set
before its remove callback returns. The PCI pre-unbind notification and
the late-probe check of `dev->links.status` depend on Linux 7.0 driver-core
ordering. A final close can wait behind other domain work. The software
controller simulates the domain mutex and removal order. It cannot test PCI
notifications, actual controller removal or DMA cache synchronization.

This is an external driver. Upstream submission still needs a supported
TX polling hook in the Thunderbolt core, review of the immediate-argument
ioctls, and lockdep and DMA-debug coverage of physical controller removal.
CI checks compilation and exported symbols. A separate x86-64 QEMU run
on unmodified Linux 7.0 with lockdep, DMA API debugging and DWARF symbol
versions passed the mapped C test, file lifecycle and controller removal
races using the software controller. The VM has no physical NHI. Forced
bounce buffering and strict IOMMU teardown costs remain unmeasured.

## Evidence

- [Linux 7.0 Thunderbolt](https://github.com/torvalds/linux/tree/v7.0/drivers/thunderbolt)
  and the installed kernel headers define the driver ABI and lock ordering.
- The [Linux 7.0 driver core](https://github.com/torvalds/linux/blob/v7.0/drivers/base/dd.c)
  sends the unbind notification before calling the PCI remove method.
- [Apple TN3205](https://developer.apple.com/documentation/technotes/tn3205-low-latency-communication-with-rdma-over-thunderbolt)
  describes the public provider. AD discovery and frame conventions are empirical
  interoperability assumptions from [Hellas](https://github.com/hellas-ai/thunderbolt-ibverbs/tree/96e07252f79fc5dc4cafb4b48eb6e50d7bd2a33e/kernel)
  and its [wire observations](https://blog.hellas.ai/blog/thunderbolt-ibverbs/6-ad-fa57/).
  Verify the path numbering, markers and credit behavior on hardware.
- [jaccl-rs 0.3.0](https://docs.rs/jaccl-rs/0.3.0/jaccl_rs/) is the reference adapter's contract.

## Implementation notes

Perform a no-fault copy while locked. On a user fault, release the lock, fault
the range in and retry without having consumed or submitted any frames.
Query usable frames per direction with `UC_DEPTH` (0x7545) before setup.
The TX ring holds 1023 frames. Reserve the entire message before posting.
Writes copy it first. Mapped sends use the DMA address of each frame directly. DRAIN reports the outstanding frame count. A send has completed
once at most the frames from later messages remain. User queue reservations
cannot exceed ring capacity. After the first interrupt on a dedicated vector,
poll completions from file operations. At stop, exclude that vector while
ending polling and stopping the ring, then balance the IRQ before free.
Shared interrupts retain callback completion.
The reference reports missing SOF on short final frames. Reject wrong
frame counts, CRC flags and overruns. A private checksum header would break
interoperability. Verify exact payloads in the application and document UC loss.
Accept hardware interop only after repeated byte-exact exchanges in both
directions, a segmented request, orderly close and link loss testing.
