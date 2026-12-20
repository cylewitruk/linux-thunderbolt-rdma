//! Run the actual kernel path code with a deterministic controller in place of
//! the Linux FFI. Each test owns a separate controller on its test thread.

extern crate self as kernel;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr;

use linux_thunderbolt_rdma::frame::{self, BYTES, DEPTH, Header};

/// Linux error numbers used by the shared path.
mod bindings {
    pub const EPROTO: u32 = 71;
    pub const EMSGSIZE: u32 = 90;
}

/// Stand-ins for the kernel allocator, logging and errno wrappers.
mod prelude {
    pub use std::{eprintln as pr_warn, println as pr_info};
    pub struct Errno(i32);
    impl Errno {
        pub const fn to_errno(&self) -> i32 {
            -self.0
        }
    }
    pub const EINVAL: Errno = Errno(22);
    pub const EIO: Errno = Errno(5);
    pub const EAGAIN: Errno = Errno(11);
    pub const ENOMEM: Errno = Errno(12);
    pub const EFAULT: Errno = Errno(14);
    pub const EBUSY: Errno = Errno(16);
    pub const GFP_KERNEL: () = ();
    pub struct KBox<T>(Box<T>);
    impl<T> KBox<T> {
        pub fn new(value: T, _: ()) -> Result<Self, Errno> {
            Ok(Self(Box::new(value)))
        }
    }
    impl<T> std::ops::Deref for KBox<T> {
        type Target = T;
        fn deref(&self) -> &T {
            &self.0
        }
    }
    impl<T> std::ops::DerefMut for KBox<T> {
        fn deref_mut(&mut self) -> &mut T {
            &mut self.0
        }
    }
}

#[path = "../kernel/path.rs"]
mod path;

type Handle = *mut c_void;
const TX: usize = 1;
const RX: usize = 2;

#[derive(Default)]
struct Slot {
    bytes: Vec<u8>,
    header: Header,
    status: i32,
}

#[derive(Default)]
struct Controller {
    rings: usize,
    mappings: Vec<(i32, i32, i32, i32)>,
    tx: Vec<Slot>,
    rx: Vec<Slot>,
    rx_checks: usize,
    free: VecDeque<usize>,
    inflight: VecDeque<usize>,
    events: Vec<String>,
    fail: &'static str,
}

thread_local! {
    static HW: RefCell<Controller> = RefCell::default();
}

/// Record reservation and ring lifetime events for unwind assertions.
fn record(event: &str, id: i32) {
    HW.with_borrow_mut(|hw| hw.events.push(format!("{event}{id}")));
}

#[unsafe(no_mangle)]
extern "C" fn tb_xdomain_alloc_in_hopid(_: Handle, path: i32) -> i32 {
    path + i32::from(HW.with_borrow(|hw| hw.fail == "collision"))
}

#[unsafe(no_mangle)]
extern "C" fn tb_xdomain_release_in_hopid(_: Handle, id: i32) {
    record("release", id);
}

#[unsafe(no_mangle)]
extern "C" fn tb_xdomain_enable_paths(_: Handle, out: i32, tx: i32, input: i32, rx: i32) -> i32 {
    HW.with_borrow_mut(|hw| {
        hw.mappings.push((out, tx, input, rx));
        if hw.fail == "enable" { -5 } else { 0 }
    })
}

#[unsafe(no_mangle)]
extern "C" fn tb_xdomain_disable_paths(_: Handle, out: i32, tx: i32, input: i32, rx: i32) -> i32 {
    HW.with_borrow(|hw| assert!(hw.mappings.contains(&(out, tx, input, rx))));
    record("disable", input);
    HW.with_borrow(|hw| if hw.fail == "timeout" { -110 } else { 0 })
}

#[unsafe(no_mangle)]
extern "C" fn uc_ring(_: Handle, _: i32, tx: i32) -> Handle {
    HW.with_borrow_mut(|hw| {
        if tx >= 0 && hw.fail == "rx_ring" {
            return ptr::null_mut();
        }
        hw.rings += 1;
        ptr::without_provenance_mut(hw.rings)
    })
}

#[unsafe(no_mangle)]
extern "C" fn uc_hop(ring: Handle) -> i32 {
    ring.addr() as i32
}

#[unsafe(no_mangle)]
extern "C" fn tb_ring_start(ring: Handle) {
    record("start", uc_hop(ring));
}

#[unsafe(no_mangle)]
extern "C" fn uc_ring_stop(ring: Handle) {
    record("stop", uc_hop(ring));
}

#[unsafe(no_mangle)]
extern "C" fn tb_ring_free(ring: Handle) {
    record("free", uc_hop(ring));
}

#[unsafe(no_mangle)]
extern "C" fn uc_pool(ring: Handle, count: usize, _: bool) -> Handle {
    HW.with_borrow_mut(|hw| {
        if hw.fail == "rx_pool" && ring.addr() == RX {
            return ptr::null_mut();
        }
        let slots = if ring.addr() % 2 == TX {
            &mut hw.tx
        } else {
            &mut hw.rx
        };
        slots.resize_with(count, Slot::default);
        ring
    })
}

#[unsafe(no_mangle)]
extern "C" fn uc_release(ring: Handle, _: Handle, _: usize) {
    record("pool", uc_hop(ring));
}

/// Capture the RX depth at the point where hardware would wait.
#[unsafe(no_mangle)]
extern "C" fn uc_space_rx_pair(refill: bool) {
    let kind = if refill { "refill" } else { "gap" };
    record(kind, HW.with_borrow(|hw| hw.free.len()) as i32);
}

#[unsafe(no_mangle)]
extern "C" fn uc_enqueue(
    ring: Handle,
    _: Handle,
    index: usize,
    header: Header,
    _: Handle,
    _: usize,
) -> i32 {
    HW.with_borrow_mut(|hw| {
        if ring.addr() % 2 == TX {
            hw.tx[index].header = header;
            hw.tx[index].status = -11;
            hw.inflight.push_back(index);
        } else {
            if hw.fail == "refill" && index == 3 {
                return -108;
            }
            hw.rx[index].status = -11;
            hw.free.push_back(index);
        }
        0
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn uc_completed(pool: Handle, index: usize, header: *mut Header) -> i32 {
    HW.with_borrow_mut(|hw| {
        let slot = if pool.addr() == TX {
            &hw.tx[index]
        } else {
            hw.rx_checks += 1;
            &hw.rx[index]
        };
        // SAFETY: the production caller passes a live local header for this call.
        unsafe { header.write(slot.header) };
        slot.status
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn uc_copy(
    pool: Handle,
    index: usize,
    user: *mut u8,
    size: usize,
    write: bool,
) -> i32 {
    HW.with_borrow_mut(|hw| {
        if hw.fail == "fault" && index == 1 {
            return -14;
        }
        let slot = if pool.addr() == TX {
            &mut hw.tx[index]
        } else {
            &mut hw.rx[index]
        };
        // SAFETY: tests pass live buffers and the path validates every fragment's length.
        let bytes = unsafe { std::slice::from_raw_parts_mut(user, size) };
        if write {
            slot.bytes = bytes.to_vec();
        } else {
            bytes.copy_from_slice(&slot.bytes);
        }
        0
    })
}

/// A single loopback completion transfers ownership to a posted RX slot.
fn complete() {
    HW.with_borrow_mut(|hw| {
        assert!((1..=DEPTH).contains(&hw.inflight.len()));
        let index = hw.inflight.pop_front().unwrap();
        let rx = hw.free.pop_front().unwrap();
        hw.tx[index].status = 0;
        hw.rx[rx] = Slot {
            bytes: hw.tx[index].bytes.clone(),
            header: hw.tx[index].header,
            status: 0,
        };
    });
}

/// Open one fake domain and let the production Rust code own it until drop.
fn open(fail: &'static str) -> Result<prelude::KBox<path::Path>, i32> {
    open_with_rx(fail, false)
}

/// Choose automatic or explicit RX posting on a fresh mock domain.
fn open_with_rx(fail: &'static str, mapped: bool) -> Result<prelude::KBox<path::Path>, i32> {
    HW.set(Controller {
        fail,
        ..Controller::default()
    });
    // SAFETY: the mock never dereferences xd. State lives in HW on this thread.
    unsafe {
        let mut path = path::Path::reserve(ptr::null_mut(), 9)?;
        assert_eq!(path.tx_ring().addr(), TX);
        path.connect(10, mapped)?;
        Ok(path)
    }
}

/// Distinguish the first mapped post from appends to a populated ring.
#[test]
fn spaces_the_last_pair_of_mapped_refills() {
    for frames in [1, 2, 3, 4, 8, 9, 57, 128] {
        let mut link = open_with_rx("", true).unwrap();
        // SAFETY: the mock controller never dereferences mapped spans.
        let view = unsafe { path::Span::new(ptr::dangling_mut(), 0) };
        let span = Some(&view);

        // Only a bulk refill needs a gap at the end of a populated ring.
        for count in [frames, 2, frames] {
            let len = count * BYTES;
            assert_eq!(link.transfer(ptr::null_mut(), len, false, span), len as i32);
        }

        HW.with_borrow(|hw| {
            assert_eq!(hw.free.len(), 2 * frames + 2);
            let mut expected = vec!["start1".to_owned(), "start2".to_owned()];
            if frames == 2 {
                expected.push("gap1".to_owned());
            } else if frames > 8 {
                expected.push(format!("refill{}", hw.free.len() - 1));
            }
            assert_eq!(hw.events, expected);
        });
    }
}

/// A completed descriptor stays posted until the application consumes it.
#[test]
fn spacing_resumes_after_the_last_completed_receive_is_consumed() {
    let mut link = open_with_rx("", true).unwrap();
    // SAFETY: the mock controller never dereferences mapped spans.
    let view = unsafe { path::Span::new(ptr::dangling_mut(), 0) };
    let span = Some(&view);
    let pair = 2 * BYTES;
    let mut data = vec![0_u8; pair];

    // Post one frame followed by a pair while the first completion is held.
    for len in [BYTES, pair] {
        assert_eq!(link.transfer(ptr::null_mut(), len, false, span), len as i32);
        assert_eq!(
            link.transfer(data.as_mut_ptr(), len, true, None),
            len as i32
        );
        for _ in 0..len / BYTES {
            complete();
        }
    }
    HW.with_borrow(|hw| assert_eq!(hw.events, ["start1", "start2"]));

    // The next isolated pair must be spaced again.
    for len in [BYTES, pair] {
        assert_eq!(link.transfer(ptr::null_mut(), len, false, None), len as i32);
    }
    assert_eq!(
        link.transfer(ptr::null_mut(), pair, false, span),
        pair as i32
    );
    HW.with_borrow(|hw| assert_eq!(hw.events, ["start1", "start2", "gap1"]));
}

#[test]
fn full_window_wraps_and_teardown_drains_before_free() {
    let mut link = open("").unwrap();
    for size in [1, BYTES, BYTES + 1, 8 * BYTES, 9 * BYTES, DEPTH * BYTES, 91] {
        let before = HW.with_borrow(|hw| hw.rx_checks);
        let mut bytes: Vec<_> = (0..size).map(|i| (i ^ (i >> 12)) as u8).collect();
        let mut out = vec![0; size];
        assert_eq!(
            link.transfer(bytes.as_mut_ptr(), size, true, None),
            size as i32
        );
        for pending in (1..=size.div_ceil(BYTES)).rev() {
            assert_eq!(
                link.transfer(ptr::null_mut(), 0, false, None),
                pending as i32
            );
            assert_eq!(link.transfer(out.as_mut_ptr(), size, false, None), -11);
            complete();
        }
        assert_eq!(link.transfer(ptr::null_mut(), 0, false, None), 0);
        assert_eq!(
            link.transfer(out.as_mut_ptr(), size, false, None),
            size as i32
        );
        assert_eq!(out, bytes);

        // One incomplete poll per frame in this schedule, and one successful check.
        let checks = HW.with_borrow(|hw| hw.rx_checks) - before;
        assert_eq!(checks, 2 * size.div_ceil(BYTES));
    }
    drop(link);
    HW.with_borrow(|hw| {
        assert_eq!(hw.free.len(), DEPTH);
        assert_eq!(
            hw.events,
            [
                "start1",
                "start2",
                "stop2",
                "stop1",
                "disable10",
                "pool2",
                "free2",
                "pool1",
                "free1",
                "release10"
            ]
        );
    });
}

#[test]
fn user_faults_do_not_commit_partial_operations() {
    let mut link = open("fault").unwrap();
    let mut data = vec![19; BYTES + 7];
    let mut out = vec![0; BYTES + 7];
    let n = data.len();
    assert_eq!(link.transfer(data.as_mut_ptr(), n, true, None), -14);
    HW.with_borrow_mut(|hw| {
        assert!(hw.inflight.is_empty());
        hw.fail = "";
    });
    assert_eq!(link.transfer(data.as_mut_ptr(), n, true, None), n as i32);
    complete();
    complete();
    HW.with_borrow_mut(|hw| hw.fail = "fault");
    assert_eq!(link.transfer(out.as_mut_ptr(), n, false, None), -14);
    HW.with_borrow_mut(|hw| hw.fail = "");
    assert_eq!(link.transfer(out.as_mut_ptr(), n, false, None), n as i32);
    assert_eq!(data, out);
}

#[test]
fn shorter_retry_rechecks_the_final_marker() {
    let mut link = open("").unwrap();
    let mut buf = vec![3; BYTES + 1];
    let len = buf.len();
    assert_eq!(link.transfer(buf.as_mut_ptr(), len, true, None), len as i32);
    complete();

    assert_eq!(link.transfer(buf.as_mut_ptr(), len, false, None), -11);
    assert_eq!(link.transfer(buf.as_mut_ptr(), BYTES, false, None), -71);
}

#[test]
fn malformed_or_failed_completion_latches_error() {
    for status in [0, -74, -108] {
        let mut link = open("").unwrap();
        let mut out = [0; 16];
        HW.with_borrow_mut(|hw| hw.rx[0].status = status);
        let rc = if status == 0 { -71 } else { status };
        assert_eq!(link.transfer(out.as_mut_ptr(), out.len(), false, None), rc);
        assert_eq!(link.transfer(out.as_mut_ptr(), out.len(), false, None), -5);
    }
}

/// A timeout must reach the caller without issuing a second disconnect on drop.
#[test]
fn disconnect_timeout_is_reported_once() {
    let mut link = open("timeout").unwrap();
    let mut data = [1; BYTES];
    assert_eq!(
        link.transfer(data.as_mut_ptr(), BYTES, true, None),
        BYTES as i32
    );

    assert_eq!(link.disconnect(), -110);
    drop(link);

    HW.with_borrow(|hw| {
        assert_eq!(hw.events.iter().filter(|e| *e == "disable10").count(), 1);
        assert_eq!(hw.events.last().unwrap(), "release10");
    });
}

#[test]
fn setup_failures_release_only_acquired_resources() {
    for (fail, rc) in [
        ("collision", -16),
        ("rx_pool", -12),
        ("refill", -108),
        ("enable", -5),
    ] {
        assert_eq!(open(fail).err(), Some(rc));
        HW.with_borrow(|hw| {
            assert!(!hw.events.iter().any(|e| e.starts_with("disable")));
            let release = if fail == "collision" {
                "release11"
            } else {
                "release10"
            };
            assert_eq!(hw.events.iter().filter(|e| *e == release).count(), 1);
            assert_eq!(
                hw.events.iter().filter(|e| e.starts_with("free")).count(),
                2
            );
            let pools = match fail {
                "collision" => 0,
                "rx_pool" => 1,
                _ => 2,
            };
            assert_eq!(
                hw.events.iter().filter(|e| e.starts_with("pool")).count(),
                pools
            );
        });
    }
}

/// A pending message may cross the ring boundary without overwriting earlier sends.
#[test]
fn multiple_sends_fill_the_ring_and_reuse_only_retired_slots() {
    let mut link = open("").unwrap();
    let mut first = vec![37; BYTES * (DEPTH - 1)];
    let mut next = vec![51; BYTES + 1];
    let mut out = vec![0; first.len()];

    assert_eq!(
        link.transfer(first.as_mut_ptr(), first.len(), true, None),
        first.len() as i32
    );
    assert_eq!(
        link.transfer(next.as_mut_ptr(), next.len(), true, None),
        -11
    );
    complete();
    assert_eq!(
        link.transfer(next.as_mut_ptr(), next.len(), true, None),
        next.len() as i32
    );
    assert_eq!(link.transfer(ptr::null_mut(), 0, false, None), DEPTH as i32);

    for _ in 1..DEPTH - 1 {
        complete();
    }
    assert_eq!(link.transfer(ptr::null_mut(), 0, false, None), 2);
    assert_eq!(
        link.transfer(out.as_mut_ptr(), out.len(), false, None),
        out.len() as i32
    );
    assert_eq!(out, first);

    complete();
    complete();
    assert_eq!(link.transfer(ptr::null_mut(), 0, false, None), 0);
    assert_eq!(
        link.transfer(out.as_mut_ptr(), next.len(), false, None),
        next.len() as i32
    );
    assert_eq!(&out[..next.len()], next);
}

/// Resource order is fixed at reservation, even when the second handshake wins.
#[test]
fn reverse_activation_preserves_ring_assignments() {
    HW.set(Controller::default());
    // SAFETY: the mock domain is thread-local and never dereferences xd.
    unsafe {
        let mut a = path::Path::reserve(ptr::null_mut(), 9).unwrap();
        let mut b = path::Path::reserve(ptr::null_mut(), 10).unwrap();
        HW.with_borrow(|hw| {
            assert_eq!(hw.rings, 4);
            assert!(hw.events.is_empty() && hw.rx.is_empty() && hw.tx.is_empty());
        });

        // The remote endpoint reserved its transmit paths in the opposite order.
        b.connect(9, false).unwrap();
        a.connect(10, false).unwrap();
    }
    HW.with_borrow(|hw| assert_eq!(hw.mappings, [(10, 3, 9, 4), (9, 1, 10, 2)]));
}

/// Unconnected endpoints release only resources they actually acquired.
#[test]
fn dropped_and_partial_reservations_release_only_idle_rings() {
    HW.set(Controller::default());
    // SAFETY: the mock domain does not dereference xd.
    let idle = unsafe { path::Path::reserve(ptr::null_mut(), 9) }.unwrap();
    drop(idle);
    HW.with_borrow(|hw| assert_eq!(hw.events, ["free2", "free1"]));

    assert_eq!(open("rx_ring").err(), Some(-12));
    HW.with_borrow(|hw| assert_eq!(hw.events, ["free1"]));
}
