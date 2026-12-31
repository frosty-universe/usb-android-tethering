//! libusb plumbing for the fast path:
//!
//! * one event thread for the whole process (async completions and hotplug);
//! * hotplug notifications, so waiting for a phone costs no CPU instead of polling;
//! * [`RxRing`]: several bulk-IN transfers always in flight, so the phone never waits for us;
//! * [`TxPool`]: bulk-OUT transfers submitted asynchronously, so sending is pipelined.
//!
//! Transfers are never freed while libusb owns them: shutdown cancels them and waits until
//! every completion callback has run (leaking instead of freeing if that ever times out).

use anyhow::{Result, bail};
use rusb::ffi::{self, constants::*};
use rusb::{DeviceHandle, GlobalContext, Hotplug, HotplugBuilder, UsbContext};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex, Once};
use std::time::{Duration, Instant};

// USB event handling

static CHANGES: Mutex<u64> = Mutex::new(0);
static CHANGED: Condvar = Condvar::new();
static EVENTS_RUNNING: AtomicBool = AtomicBool::new(false);

/// Wakes anyone blocked in [`wait_for_change`] (USB change or shutdown request).
pub fn wake() {
    *CHANGES.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    CHANGED.notify_all();
}

struct Notify;

impl Hotplug<GlobalContext> for Notify {
    fn device_arrived(&mut self, _: rusb::Device<GlobalContext>) {
        wake();
    }
    fn device_left(&mut self, _: rusb::Device<GlobalContext>) {
        wake();
    }
}

/// Asks macOS to keep the calling thread off the efficiency cores (no-op elsewhere).
pub fn prefer_low_latency() {
    #[cfg(target_os = "macos")]
    {
        // Declared here: the libc crate does not bind it.
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
        }
        const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
        // SAFETY: takes two integers and only changes the calling thread.
        let rc = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
        if rc != 0 {
            log::debug!("cannot raise thread QoS (error {rc})");
        }
    }
}

/// Starts the event thread and hotplug (idempotent). Returns whether hotplug is available.
pub fn start() -> bool {
    static ONCE: Once = Once::new();
    static HOTPLUG: AtomicBool = AtomicBool::new(false);
    ONCE.call_once(|| {
        let running = std::thread::Builder::new()
            .name("usb-events".into())
            .spawn(|| {
                prefer_low_latency();
                loop {
                    // Blocks until a completion or hotplug event; the timeout is only a backstop.
                    if GlobalContext::default()
                        .handle_events(Some(Duration::from_secs(60)))
                        .is_err()
                    {
                        // An error returns at once; without a pause this would spin a core.
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            })
            .map_err(|e| log::error!("cannot start USB event thread: {e}"))
            .is_ok();
        EVENTS_RUNNING.store(running, Ordering::Release);
        // Without the thread nothing delivers hotplug events, so the caller must poll.
        let ok = running
            && rusb::has_hotplug()
            && HotplugBuilder::new()
                .enumerate(false)
                .register(GlobalContext::default(), Box::new(Notify))
                // The registration lives for the whole process.
                .map(std::mem::forget)
                .is_ok();
        HOTPLUG.store(ok, Ordering::Release);
    });
    HOTPLUG.load(Ordering::Acquire)
}

/// Transfers only complete on the event thread; queuing them without it would leak each session.
fn require_events() -> Result<()> {
    start();
    anyhow::ensure!(
        EVENTS_RUNNING.load(Ordering::Acquire),
        "USB event thread is not running"
    );
    Ok(())
}

/// Blocks until a USB device arrives or leaves, [`wake`] is called, or `timeout` passes.
pub fn wait_for_change(seen: &mut u64, timeout: Duration) {
    let guard = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
    let (guard, _) = CHANGED
        .wait_timeout_while(guard, timeout, |c| *c == *seen)
        .unwrap_or_else(|e| e.into_inner());
    *seen = *guard;
}

pub fn change_count() -> u64 {
    *CHANGES.lock().unwrap_or_else(|e| e.into_inner())
}

// Shared transfer bookkeeping

type Fatal = Box<dyn Fn(&str) + Send + Sync>;
type OnData = Box<dyn Fn(&[u8]) + Send + Sync>;
/// Shared so that the handle cannot close while a ring or pool, even a leaked one, has transfers.
type Handle = Arc<DeviceHandle<GlobalContext>>;
/// Buffers are `Vec`, not `Box`: moving a `Box` re-asserts unique access and would
/// invalidate the pointer libusb holds.
type Transfers = (Vec<*mut ffi::libusb_transfer>, Vec<Vec<u8>>);

fn status_name(s: i32) -> &'static str {
    match s {
        LIBUSB_TRANSFER_ERROR => "transfer error",
        LIBUSB_TRANSFER_TIMED_OUT => "timed out",
        LIBUSB_TRANSFER_STALL => "endpoint stalled",
        LIBUSB_TRANSFER_NO_DEVICE => "device disconnected",
        LIBUSB_TRANSFER_OVERFLOW => "overflow",
        _ => "unknown error",
    }
}

/// Rejects a transfer geometry libusb cannot express (`length` is an `i32`).
fn check_geometry(count: usize, size: usize) -> Result<()> {
    anyhow::ensure!(
        count > 0 && size > 0 && size <= i32::MAX as usize,
        "invalid transfer geometry ({count} × {size} bytes)"
    );
    Ok(())
}

/// Receive transfers give up after this long. Without a timeout a phone that stops sending
/// leaves every transfer queued forever: no completion, no error, and no resubmission, so a
/// wedged endpoint is never recovered. The timeout only bounds how long that goes unnoticed.
/// Generous, because an idle link legitimately sends nothing for many seconds; libusb reports
/// `LIBUSB_TRANSFER_TIMED_OUT`, which [`rx_done`] requeues.
const RX_TIMEOUT_MS: u32 = 30_000;

/// Allocates `count` bulk transfers with `size`-byte buffers on `ep`. `timeout_ms` 0 = forever.
///
/// # Safety
/// `handle` and `user_data` must stay valid until every transfer has been freed (or leaked),
/// and the returned buffers must live at least as long as their transfers.
unsafe fn alloc(
    handle: *mut ffi::libusb_device_handle,
    ep: u8,
    count: usize,
    size: usize,
    timeout_ms: u32,
    cb: ffi::libusb_transfer_cb_fn,
    user_data: *mut c_void,
) -> Result<Transfers> {
    check_geometry(count, size)?;
    let mut ts = Vec::with_capacity(count);
    let mut bufs = Vec::with_capacity(count);
    for _ in 0..count {
        // SAFETY: no preconditions; zero isochronous packets for a bulk transfer.
        let t = unsafe { ffi::libusb_alloc_transfer(0) };
        if t.is_null() {
            // SAFETY: allocated above and never submitted.
            ts.iter()
                .for_each(|&t| unsafe { ffi::libusb_free_transfer(t) });
            bail!("libusb_alloc_transfer failed");
        }
        let mut buf = vec![0u8; size];
        // SAFETY: `t` is non-null, freshly allocated and not yet shared with libusb.
        unsafe {
            (*t).dev_handle = handle;
            (*t).endpoint = ep;
            (*t).transfer_type = LIBUSB_TRANSFER_TYPE_BULK;
            (*t).timeout = timeout_ms;
            (*t).flags = 0;
            (*t).length = size as i32;
            (*t).buffer = buf.as_mut_ptr();
            (*t).callback = cb;
            (*t).user_data = user_data;
            (*t).num_iso_packets = 0;
        }
        ts.push(t);
        bufs.push(buf);
    }
    Ok((ts, bufs))
}

/// Bytes to read out of a completed transfer. Clamped to the buffer: a slice past it is UB.
fn rx_len(actual: i32, capacity: i32) -> usize {
    actual.clamp(0, capacity.max(0)) as usize
}

/// Cancels everything and waits for all callbacks. Returns false if they did not all finish.
fn drain(ts: &[*mut ffi::libusb_transfer], inflight: &AtomicUsize) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        // Repeat the cancel: a receive callback can resubmit just after a single pass.
        for &t in ts {
            // SAFETY: not freed until after drain; libusb locks against a concurrent
            // completion or resubmission.
            unsafe { ffi::libusb_cancel_transfer(t) }; // NOT_FOUND for idle ones is fine
        }
        if inflight.load(Ordering::Acquire) == 0 {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

struct RxShared {
    _handle: Handle,
    stopping: AtomicBool,
    inflight: AtomicUsize,
    on_data: OnData,
    on_fatal: Fatal,
    /// Cancelled or overflowed completions since the last one that made progress.
    barren: AtomicUsize,
}

/// Keeps `count` bulk-IN transfers queued; every completed buffer goes to `on_data` and the
/// transfer is resubmitted. Callbacks run on whichever thread is handling libusb events.
pub struct RxRing {
    shared: Arc<RxShared>,
    ts: Vec<*mut ffi::libusb_transfer>,
    bufs: Vec<Vec<u8>>,
}

// SAFETY: libusb's transfer calls are thread-safe, the ring has no thread affinity, and the
// state shared with callbacks is Send + Sync.
unsafe impl Send for RxRing {}

/// What a completed receive transfer means for the ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RxOutcome {
    /// Data (possibly none) arrived; requeue.
    Data,
    /// Idle, cancelled or oversized burst: the link is fine, requeue.
    Requeue,
    /// A real error: report it and stop.
    Fail,
}

fn rx_outcome(status: i32) -> RxOutcome {
    match status {
        LIBUSB_TRANSFER_COMPLETED => RxOutcome::Data,
        // An idle link: the transfer expired with the phone silent. Requeue it, which is what
        // recovers a stalled endpoint.
        LIBUSB_TRANSFER_TIMED_OUT => RxOutcome::Requeue,
        LIBUSB_TRANSFER_CANCELLED | LIBUSB_TRANSFER_OVERFLOW => RxOutcome::Requeue,
        _ => RxOutcome::Fail,
    }
}

/// Bytes worth delivering. A timed-out transfer can hold whole packets, and the parsers
/// ignore a truncated tail.
fn rx_payload(status: i32, actual: i32, capacity: i32) -> usize {
    match status {
        LIBUSB_TRANSFER_COMPLETED | LIBUSB_TRANSFER_TIMED_OUT => rx_len(actual, capacity),
        _ => 0,
    }
}

/// Far above one abort of the whole ring or a run of oversized bursts.
const MAX_BARREN: usize = 128;

/// True once requeuing has stopped achieving anything: an endpoint that completes every
/// transfer at once with no data would otherwise spin the event thread.
fn rx_stuck(status: i32, barren: &AtomicUsize) -> bool {
    // Relaxed: libusb runs callbacks one at a time, under its event lock.
    if matches!(status, LIBUSB_TRANSFER_CANCELLED | LIBUSB_TRANSFER_OVERFLOW) {
        barren.fetch_add(1, Ordering::Relaxed) + 1 >= MAX_BARREN
    } else {
        barren.store(0, Ordering::Relaxed);
        false
    }
}

extern "system" fn rx_done(t: *mut ffi::libusb_transfer) {
    // SAFETY: libusb has handed `t` back, so until resubmission nothing else writes to it or its
    // buffer. `user_data` outlives it: Drop frees only once `inflight` is 0, else leaks both.
    unsafe {
        let sh = &*((*t).user_data as *const RxShared);
        let status = (*t).status;
        let n = rx_payload(status, (*t).actual_length, (*t).length);
        if n > 0 {
            (sh.on_data)(std::slice::from_raw_parts((*t).buffer, n));
        }
        let stuck = rx_stuck(status, &sh.barren);
        if (stuck || rx_outcome(status) == RxOutcome::Fail)
            && !sh.stopping.swap(true, Ordering::AcqRel)
        {
            (sh.on_fatal)(if stuck {
                "USB receive keeps completing without data"
            } else {
                status_name(status)
            });
        }
        if !sh.stopping.load(Ordering::Acquire) {
            let rc = ffi::libusb_submit_transfer(t);
            if rc == 0 {
                return; // still in flight
            }
            // A transfer the ring cannot requeue is one it never gets back: without this the
            // ring shrinks one buffer at a time until nothing is listening, and the link still
            // looks alive.
            if !sh.stopping.swap(true, Ordering::AcqRel) {
                (sh.on_fatal)(&format!(
                    "cannot requeue USB receive transfer (libusb error {rc})"
                ));
            }
        }
        sh.inflight.fetch_sub(1, Ordering::AcqRel);
    }
}

impl RxRing {
    pub fn start(
        handle: Handle,
        ep: u8,
        count: usize,
        size: usize,
        on_data: impl Fn(&[u8]) + Send + Sync + 'static,
        on_fatal: impl Fn(&str) + Send + Sync + 'static,
    ) -> Result<Self> {
        require_events()?;
        let raw = handle.as_raw();
        let shared = Arc::new(RxShared {
            _handle: handle,
            stopping: AtomicBool::new(false),
            inflight: AtomicUsize::new(0),
            on_data: Box::new(on_data),
            on_fatal: Box::new(on_fatal),
            barren: AtomicUsize::new(0),
        });
        let ud = Arc::as_ptr(&shared) as *mut c_void;
        // SAFETY: the ring owns `shared` (and so the open handle) and the buffers; a leak
        // keeps both alive.
        let (ts, bufs) = unsafe { alloc(raw, ep, count, size, RX_TIMEOUT_MS, rx_done, ud)? };
        for (i, &t) in ts.iter().enumerate() {
            shared.inflight.fetch_add(1, Ordering::AcqRel);
            // SAFETY: fully filled in by `alloc` and submitted once.
            let rc = unsafe { ffi::libusb_submit_transfer(t) };
            if rc != 0 {
                shared.inflight.fetch_sub(1, Ordering::AcqRel);
                // Hand the ring to Drop so the transfers already submitted are cancelled and
                // every allocation (transfers and buffers) is released.
                let ring = RxRing { shared, ts, bufs };
                drop(ring);
                bail!("cannot queue USB receive transfer (libusb error {rc}, after {i} queued)");
            }
        }
        Ok(RxRing { shared, ts, bufs })
    }
}

impl Drop for RxRing {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::Release);
        if drain(&self.ts, &self.shared.inflight) {
            // SAFETY: every callback has run without resubmitting, so libusb owns none.
            self.ts
                .iter()
                .for_each(|&t| unsafe { ffi::libusb_free_transfer(t) });
        } else {
            // libusb still owns some transfers: leak rather than risk a use-after-free.
            log::error!("USB receive transfers did not finish; leaking them");
            std::mem::forget(std::mem::take(&mut self.bufs));
            std::mem::forget(self.shared.clone());
        }
    }
}

struct TxShared {
    _handle: Handle,
    stopping: AtomicBool,
    inflight: AtomicUsize,
    /// Preallocated to hold every transfer, so returning one neither blocks nor allocates.
    free: SyncSender<usize>,
    on_fatal: Fatal,
}

impl TxShared {
    fn give_back(&self, t: *mut ffi::libusb_transfer) {
        // try_send: the event thread must never block. It only fails once the pool is gone.
        let _ = self.free.try_send(t as usize);
    }
}

/// A pool of bulk-OUT transfers. [`TxPool::send`] fills a free one and submits it without
/// waiting for completion, so several transmissions overlap on the bus.
pub struct TxPool {
    shared: Arc<TxShared>,
    free: Receiver<usize>,
    ts: Vec<*mut ffi::libusb_transfer>,
    bufs: Vec<Vec<u8>>,
    size: usize,
}

// SAFETY: as for `RxRing`; `&mut self` in `send` keeps buffer access exclusive.
unsafe impl Send for TxPool {}

extern "system" fn tx_done(t: *mut ffi::libusb_transfer) {
    // SAFETY: libusb has handed `t` back and no longer touches it after this callback, so it may
    // be reused at once. `user_data` outlives it: Drop waits for `inflight` 0, else leaks.
    unsafe {
        let sh = &*((*t).user_data as *const TxShared);
        let s = (*t).status;
        if s != LIBUSB_TRANSFER_COMPLETED
            && s != LIBUSB_TRANSFER_CANCELLED
            && !sh.stopping.swap(true, Ordering::AcqRel)
        {
            (sh.on_fatal)(status_name(s));
        }
        sh.give_back(t);
        sh.inflight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The next free transfer. Gives up after `limit`, or within 100 ms of `alive` turning false.
fn wait_free(free: &Receiver<usize>, limit: Duration, alive: impl Fn() -> bool) -> Result<usize> {
    let deadline = Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match free.recv_timeout(left.min(Duration::from_millis(100))) {
            Ok(t) => return Ok(t),
            Err(RecvTimeoutError::Disconnected) => bail!("USB transmit pool closed"),
            Err(RecvTimeoutError::Timeout) if !alive() => bail!("USB link is down"),
            Err(RecvTimeoutError::Timeout) if left.is_zero() => bail!("USB transmit stalled"),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

impl TxPool {
    pub fn new(
        handle: Handle,
        ep: u8,
        count: usize,
        size: usize,
        on_fatal: impl Fn(&str) + Send + Sync + 'static,
    ) -> Result<Self> {
        require_events()?;
        check_geometry(count, size)?;
        let (tx, rx) = mpsc::sync_channel(count);
        let raw = handle.as_raw();
        let shared = Arc::new(TxShared {
            _handle: handle,
            stopping: AtomicBool::new(false),
            inflight: AtomicUsize::new(0),
            free: tx,
            on_fatal: Box::new(on_fatal),
        });
        let ud = Arc::as_ptr(&shared) as *mut c_void;
        // SAFETY: the pool owns `shared` (and so the open handle) and the buffers; a leak
        // keeps both alive.
        let (ts, bufs) = unsafe { alloc(raw, ep, count, size, 0, tx_done, ud)? };
        for &t in &ts {
            shared.give_back(t);
        }
        Ok(TxPool {
            shared,
            free: rx,
            ts,
            bufs,
            size,
        })
    }

    /// Takes a free transfer (waiting while all are busy), lets `fill` write up to `size`
    /// bytes into it, and submits it. `fill` returns the length to send (0 = nothing).
    /// `alive` ends the wait early when the session is over.
    pub fn send(
        &mut self,
        alive: impl Fn() -> bool,
        fill: impl FnOnce(&mut [u8]) -> usize,
    ) -> Result<()> {
        if self.shared.stopping.load(Ordering::Acquire) {
            bail!("USB link is down");
        }
        let t = wait_free(&self.free, Duration::from_secs(5), alive)? as *mut ffi::libusb_transfer;
        // SAFETY: a transfer from `free` is not in flight and `&mut self` makes us its only
        // user; its buffer is `size` bytes.
        let buf = unsafe { std::slice::from_raw_parts_mut((*t).buffer, self.size) };
        let n = fill(buf).min(self.size);
        if n == 0 {
            self.shared.give_back(t);
            return Ok(());
        }
        // SAFETY: still ours until submitted.
        unsafe { (*t).length = n as i32 };
        self.shared.inflight.fetch_add(1, Ordering::AcqRel);
        // SAFETY: filled in above; the buffer is not touched again until `tx_done` returns it.
        let rc = unsafe { ffi::libusb_submit_transfer(t) };
        if rc != 0 {
            self.shared.inflight.fetch_sub(1, Ordering::AcqRel);
            self.shared.give_back(t);
            bail!("USB transmit failed (libusb error {rc})");
        }
        Ok(())
    }
}

impl Drop for TxPool {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::Release);
        if drain(&self.ts, &self.shared.inflight) {
            // SAFETY: every callback has run, so libusb owns none.
            self.ts
                .iter()
                .for_each(|&t| unsafe { ffi::libusb_free_transfer(t) });
        } else {
            log::error!("USB transmit transfers did not finish; leaking them");
            std::mem::forget(std::mem::take(&mut self.bufs));
            std::mem::forget(self.shared.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rx_len_never_exceeds_the_buffer() {
        assert_eq!(rx_len(0, 1024), 0);
        assert_eq!(rx_len(512, 1024), 512);
        assert_eq!(rx_len(1024, 1024), 1024);
        assert_eq!(rx_len(1025, 1024), 1024, "over-report must be clamped");
        assert_eq!(rx_len(i32::MAX, 1024), 1024);
        assert_eq!(rx_len(-1, 1024), 0);
        assert_eq!(rx_len(8, -1), 0);
    }

    #[test]
    fn geometry_rejects_what_libusb_cannot_express() {
        assert!(check_geometry(8, 16384).is_ok());
        assert!(check_geometry(0, 16384).is_err());
        assert!(check_geometry(8, 0).is_err());
        assert!(check_geometry(1, i32::MAX as usize).is_ok());
        assert!(check_geometry(1, i32::MAX as usize + 1).is_err());
    }

    #[test]
    fn rx_outcome_requeues_on_an_idle_link() {
        // A phone that goes quiet must not kill the ring: the transfer is requeued.
        assert_eq!(rx_outcome(LIBUSB_TRANSFER_TIMED_OUT), RxOutcome::Requeue);
        assert_eq!(rx_outcome(LIBUSB_TRANSFER_CANCELLED), RxOutcome::Requeue);
        assert_eq!(rx_outcome(LIBUSB_TRANSFER_OVERFLOW), RxOutcome::Requeue);
        assert_eq!(rx_outcome(LIBUSB_TRANSFER_COMPLETED), RxOutcome::Data);
        assert_eq!(rx_outcome(LIBUSB_TRANSFER_NO_DEVICE), RxOutcome::Fail);
        assert_eq!(rx_outcome(LIBUSB_TRANSFER_STALL), RxOutcome::Fail);
        assert_eq!(rx_outcome(LIBUSB_TRANSFER_ERROR), RxOutcome::Fail);
    }

    #[test]
    fn timed_out_transfer_delivers_what_arrived() {
        assert_eq!(rx_payload(LIBUSB_TRANSFER_TIMED_OUT, 512, 1024), 512);
        assert_eq!(rx_payload(LIBUSB_TRANSFER_TIMED_OUT, 0, 1024), 0);
        assert_eq!(rx_payload(LIBUSB_TRANSFER_COMPLETED, 2048, 1024), 1024);
        assert_eq!(rx_payload(LIBUSB_TRANSFER_CANCELLED, 512, 1024), 0);
        assert_eq!(rx_payload(LIBUSB_TRANSFER_OVERFLOW, 512, 1024), 0);
        assert_eq!(rx_payload(LIBUSB_TRANSFER_ERROR, 512, 1024), 0);
    }

    #[test]
    fn endless_barren_completions_are_bounded() {
        for status in [LIBUSB_TRANSFER_CANCELLED, LIBUSB_TRANSFER_OVERFLOW] {
            let barren = AtomicUsize::new(0);
            for _ in 1..MAX_BARREN {
                assert!(!rx_stuck(status, &barren));
            }
            assert!(rx_stuck(status, &barren));
        }
    }

    #[test]
    fn progress_resets_the_barren_count() {
        for progress in [LIBUSB_TRANSFER_COMPLETED, LIBUSB_TRANSFER_TIMED_OUT] {
            let barren = AtomicUsize::new(MAX_BARREN - 1);
            assert!(!rx_stuck(progress, &barren));
            assert!(!rx_stuck(LIBUSB_TRANSFER_CANCELLED, &barren));
        }
    }

    /// The change counter is process-wide, so the tests that watch it cannot overlap.
    static COUNTER: Mutex<()> = Mutex::new(());

    #[test]
    fn wait_for_change_returns_early_on_wake() {
        let _alone = COUNTER.lock().unwrap_or_else(|e| e.into_inner());
        let mut seen = change_count();
        let before = Instant::now();
        let woken = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            wake();
        });
        wait_for_change(&mut seen, Duration::from_secs(10));
        woken.join().unwrap();
        assert!(
            before.elapsed() < Duration::from_secs(5),
            "did not wake early"
        );
        assert_eq!(seen, change_count());
    }

    #[test]
    fn wait_for_change_times_out_without_a_change() {
        let _alone = COUNTER.lock().unwrap_or_else(|e| e.into_inner());
        let mut seen = change_count();
        let before = Instant::now();
        wait_for_change(&mut seen, Duration::from_millis(20));
        assert!(before.elapsed() >= Duration::from_millis(20));
        assert_eq!(seen, change_count());
    }

    #[test]
    fn waiting_for_a_transfer_ends_with_the_session() {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send(7).unwrap();
        let long = Duration::from_secs(5);
        assert_eq!(wait_free(&rx, long, || true).unwrap(), 7);
        let started = Instant::now();
        assert!(wait_free(&rx, long, || false).is_err());
        assert!(started.elapsed() < Duration::from_secs(2), "stopped early");
        let e = wait_free(&rx, Duration::from_millis(30), || true).unwrap_err();
        assert!(e.to_string().contains("stalled"), "{e}");
    }
}
