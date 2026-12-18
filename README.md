# linux-thunderbolt-rdma

**Experimental Linux driver for sending messages to and from a Mac over
Thunderbolt.** The `tb_uc` kernel module speaks the AD/FA57 protocol used
by Apple's RDMA provider. Linux applications open a character device for
each queue pair. They can copy messages with `read` and `write` or map
DMA buffers directly. Both peers must agree on each message’s frame
count. An undersized receive can fail the queue.

```text
Linux application                          macOS application
     │  /dev/tbuc-*                             │  Apple RDMA provider
     │  read, write, ioctl, mmap                │
   tb_uc  ──────── Thunderbolt UC ──────────────┘
```

UC means *unreliable connected*. A completed send frees local storage.
Only the receiver can confirm delivery. Use application acknowledgments
and timeouts, including for the last message before closing a queue.

This is a two-sided SEND/RECV transport. It provides no Linux verbs
provider, one-sided remote memory access or direct GPU DMA. Hardware
tests cover x86-64 Linux with 4 KiB pages and Apple silicon. Some
single-tunnel controllers stopped passing traffic after a successful
session. See [measurements and recovery limits](BENCHMARKS.md).

## Build on Linux

The module uses Rust for the transport and C for interfaces missing from
the kernel's Rust bindings. It builds independently of Cargo. You need
a USB4 kernel with `CONFIG_RUST=y`, matching Rust metadata and the
compiler that built that kernel.

### Standard Kbuild

Use a fully built kernel tree with `CONFIG_USB4=y` or `m`, Rust metadata and
`Module.symvers`. Point `KDIR` at its build output. Pass the same toolchain
options as for the kernel, including `LLVM` when applicable.

```sh
KDIR=/lib/modules/$(uname -r)/build
make -C "$KDIR" M="$PWD/kernel" W=1 modules
make -C "$KDIR" M="$PWD/kernel" W=1 UC_LOOP=1 modules
```

[Upstream CI](scripts/ci-upstream.sh) builds Linux 7.0 from kernel.org and
links both modules against minimal and debug configurations. The debug
build also checks DWARF-based symbol versions. Only load a module built
for the running kernel. For optional signing, set `SIGN_PRIV` and `SIGN_CERT`
to the key and certificate paths, then run `make -C kernel KDIR="$KDIR" sign`
with the same build options.

### Ubuntu packages

For the tested Ubuntu 26.04 kernel (`7.0.0-48-generic`, Rust 1.93.1),
run from the repository root with the matching kernel booted.

```sh
sudo apt install build-essential binutils bindgen libelf-dev flex bison kmod \
    "linux-headers-$(uname -r)" "linux-lib-rust-$(uname -r)" rustc-1.93 rust-1.93-src
bash scripts/ubuntu-kbuild.sh W=1
```

The [Ubuntu helper](scripts/ubuntu-kbuild.sh) selects versioned tools from
`CONFIG_RUSTC_VERSION_TEXT` in the kernel configuration. It produces
`kernel/tb_uc.ko`. Set `KDIR` to target installed headers for a different build.

With Secure Boot and an enrolled Ubuntu module signing key, run
`bash scripts/ubuntu-kbuild.sh W=1 sign`. This writes a separate
copy under `kernel/signed/`. Set `MOK` to the key basename if it differs
from Ubuntu's default. Keep the signing key on the build host.

## Test without a cable

The reference adapter and host-side tests use Rust 1.100.1 via rustup.
Run `cargo nextest run --locked` on Linux or macOS, or use
`cargo test --locked`. The tests exercise framing, queue limits and the
driver's Rust path logic without loading a module.

On Linux, build a separate software controller to exercise the kernel
interface. The following commands assume an enrolled signing key.

```sh
bash scripts/ubuntu-kbuild.sh W=1 UC_LOOP=1 sign
bash scripts/test-loop.sh
```

The script uses sudo to load the stock `thunderbolt` dependency, then
`tb_uc_loop`. It grants the invoking user access to the temporary node
and unloads the loopback module on exit. It checks mapped
transfers, mixed socket and kernel queues, concurrent shutdown, sleep,
simulated unplug and controller removal.
The software controller substitutes in-memory queues for physical DMA.

## Connect a Mac

Use a direct cable between trusted hosts. Keep a separate management
connection available. Enable [RDMA over Thunderbolt on macOS](https://developer.apple.com/documentation/technotes/tn3205-low-latency-communication-with-rdma-over-thunderbolt)
and check `rdma_ctl status`. Start with working Thunderbolt IP in both
directions. On Linux, load the module built for the running kernel.

```sh
sudo modprobe thunderbolt
sudo insmod kernel/signed/tb_uc.ko
sudo dmesg | grep tb_uc | tail
ls -l /dev/tbuc-*
```

Use `kernel/tb_uc.ko` instead if the kernel permits unsigned modules.
A node appears per matching peer service. Grant the application read and
write access to just that node. By default the driver leaves path 8 free
for IP. For firmware with only one tunnel, read the
[single-tunnel limitations](docs/abi.md#single-tunnel-controllers) first.

### Check the physical link

The [pair example](examples/pair.rs) uses the included `linux-thunderbolt-rdma` reference
adapter and published [jaccl-rs 0.3.0](https://docs.rs/jaccl-rs/0.3.0/jaccl_rs/).
Build on **both hosts** with `cargo build --locked --release --example pair`.
Replace the sample addresses and device names below. Here `192.0.2.1` is
the Linux Thunderbolt IPv4 address. The first address on each command
line is the same reachable Linux TCP listener.

Start the listener on Linux.

```sh
./target/release/examples/pair listen 192.0.2.1:5000 /dev/tbuc-0-1.1 192.0.2.1
```

Connect from macOS.

```sh
./target/release/examples/pair connect 192.0.2.1:5000 rdma_en2
```

Both should print `Verified 4096 bytes each way`. TCP carries setup and
acknowledgments. The payloads travel over UC, using ordinary file I/O
on Linux. The listener waits for a connection until interrupted.
Close all queues and mappings before running `sudo rmmod tb_uc`.

### Integrate a client

See the [device interface](docs/abi.md) and
[mapped loopback example](tests/mapped.c) for direct access. The native
Linux provider in the development version of jaccl-rs is unreleased.
The pair example works independently of that provider.

## Further reading

- [Driver design and interoperability evidence](DESIGN.md)
- [Concurrent queue reservations](MULTIPEER.md)
- [Latency and link reliability](BENCHMARKS.md)
- [Source releases](docs/releasing.md)

Licensed under [GPL-2.0-only](LICENSE).
