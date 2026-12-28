use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use iced::Task;

use leaf_core::notify::ToastItem;
use leaf_core::render::WorkerEvent;

use super::Message;

/// SIGINT/SIGTERM/SIGHUP watcher using a POSIX self-pipe: zero idle polling.
/// First signal writes one byte to wake the watcher thread, which forwards
/// `WorkerEvent::SignalQuit` so the app flushes state and exits cleanly.
/// Second signal while a (possibly hung) flush runs exits immediately via `_exit`.
static SIGNAL_QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SIGNAL_WRITE_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

#[allow(unsafe_code)] // Only async-signal-safe syscalls (`write`, `_exit`) are called here.
extern "C" fn leaf_signal_handler(sig: i32) {
    unsafe extern "C" {
        fn write(fd: i32, buf: *const std::ffi::c_void, count: usize) -> isize;
        fn _exit(status: i32) -> !;
    }
    if SIGNAL_QUIT.swap(true, std::sync::atomic::Ordering::SeqCst) {
        let code = if sig > 0 && sig < 128 { 128 + sig } else { 130 };
        unsafe { _exit(code) }
    }
    let fd = SIGNAL_WRITE_FD.load(std::sync::atomic::Ordering::SeqCst);
    if fd >= 0 {
        let byte: u8 = sig.clamp(0, u8::MAX as i32) as u8;
        let _ = unsafe { write(fd, (&byte as *const u8).cast(), 1) };
    }
}

#[allow(unsafe_code)] // SAFETY arguments documented on each block below.
pub(super) fn install_signal_watcher(tx: futures::channel::mpsc::Sender<WorkerEvent>) {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        unsafe extern "C" {
            fn pipe(fds: *mut i32) -> i32;
            fn read(fd: i32, buf: *mut std::ffi::c_void, count: usize) -> isize;
            fn close(fd: i32) -> i32;
            fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
        }
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid writable 2-element i32 buffer.
        if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
            tracing::error!("failed to create signal self-pipe; signal flush-and-exit disabled");
            return;
        }
        let (read_fd, write_fd) = (fds[0], fds[1]);
        SIGNAL_WRITE_FD.store(write_fd, std::sync::atomic::Ordering::SeqCst);
        // SAFETY: `leaf_signal_handler` only touches atomics, `write(2)`, and `_exit(2)`.
        unsafe {
            signal(1, leaf_signal_handler); // SIGHUP
            signal(2, leaf_signal_handler); // SIGINT
            signal(15, leaf_signal_handler); // SIGTERM
        }
        std::thread::Builder::new()
            .name("leaf-signal-watcher".to_owned())
            .spawn(move || {
                let mut byte = 0u8;
                loop {
                    // SAFETY: `read_fd` is owned exclusively by this thread; `byte` is valid.
                    let n = unsafe { read(read_fd, (&mut byte as *mut u8).cast(), 1) };
                    if n > 0 {
                        tracing::info!(
                            sig = byte,
                            "signal watcher received quit signal; forwarding SignalQuit"
                        );
                        leaf_core::render::pool::send_event(&tx, WorkerEvent::SignalQuit);
                        break;
                    }
                    if n == 0 {
                        break;
                    }
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        if SIGNAL_QUIT.load(std::sync::atomic::Ordering::SeqCst) {
                            leaf_core::render::pool::send_event(&tx, WorkerEvent::SignalQuit);
                            break;
                        }
                        continue;
                    }
                    tracing::warn!(%err, "signal self-pipe read failed");
                    break;
                }
                // SAFETY: closing the read end owned by this thread.
                let _ = unsafe { close(read_fd) };
            })
            .map_err(|e| {
                tracing::error!(%e, "failed to spawn signal watcher; signal flush-and-exit disabled");
                SIGNAL_WRITE_FD.store(-1, std::sync::atomic::Ordering::SeqCst);
                unsafe {
                    let _ = close(read_fd);
                    let _ = close(write_fd);
                }
            })
            .ok();
    });
}

struct SharedTimerEntry {
    deadline: Instant,
    seq: u64,
    tx: futures::channel::oneshot::Sender<()>,
}

impl PartialEq for SharedTimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline && self.seq == other.seq
    }
}

impl Eq for SharedTimerEntry {}

impl PartialOrd for SharedTimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SharedTimerEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deadline
            .cmp(&other.deadline)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

struct SharedTimerState {
    heap: Mutex<BinaryHeap<Reverse<SharedTimerEntry>>>,
    cvar: Condvar,
    next_seq: AtomicU64,
}

fn shared_timer_state() -> &'static Arc<SharedTimerState> {
    static SCHED: OnceLock<Arc<SharedTimerState>> = OnceLock::new();
    SCHED.get_or_init(|| {
        let state = Arc::new(SharedTimerState {
            heap: Mutex::new(BinaryHeap::new()),
            cvar: Condvar::new(),
            next_seq: AtomicU64::new(0),
        });
        let worker_state = Arc::clone(&state);
        std::thread::Builder::new()
            .name("leaf-timer".to_owned())
            .spawn(move || {
                let mut guard = worker_state.heap.lock().expect("timer heap poisoned");
                loop {
                    let now = Instant::now();
                    while let Some(Reverse(top)) = guard.peek() {
                        if top.deadline <= now {
                            let Reverse(expired) = guard.pop().expect("peeked entry");
                            drop(guard);
                            if expired.tx.send(()).is_err() {
                                tracing::warn!(
                                    seq = expired.seq,
                                    "timer receiver dropped before expiry delivery"
                                );
                            }
                            guard = worker_state.heap.lock().expect("timer heap poisoned");
                        } else {
                            break;
                        }
                    }
                    let wait_for = guard
                        .peek()
                        .map(|Reverse(top)| top.deadline.saturating_duration_since(Instant::now()));
                    guard = match wait_for {
                        None => worker_state.cvar.wait(guard).expect("timer condvar wait"),
                        Some(d) => {
                            worker_state
                                .cvar
                                .wait_timeout(guard, d)
                                .expect("timer condvar wait")
                                .0
                        }
                    };
                }
            })
            .expect("failed to spawn leaf-timer thread (all async sleeps depend on it)");
        state
    })
}

pub(super) async fn async_sleep(duration: Duration) {
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let timer_state = shared_timer_state();
    let seq = timer_state.next_seq.fetch_add(1, Ordering::Relaxed);
    let entry = SharedTimerEntry {
        deadline: Instant::now() + duration,
        seq,
        tx,
    };
    {
        let mut guard = timer_state.heap.lock().expect("timer heap poisoned");
        guard.push(Reverse(entry));
        timer_state.cvar.notify_one();
    }
    if rx.await.is_err() {
        tracing::warn!(seq, "async_sleep channel closed before timer fired");
    }
}

/// One-shot delayed message: sleep `delay`, then deliver `value` through `to_message`.
/// Every seq/timer task goes through here so the sleep-and-deliver shape exists once.
pub(super) fn delayed_task<T, M>(delay: Duration, value: T, to_message: fn(T) -> M) -> Task<M>
where
    T: Send + 'static,
    M: Send + 'static,
{
    Task::perform(
        async move {
            async_sleep(delay).await;
            value
        },
        to_message,
    )
}

pub(super) fn spawn_toast_timer(toast: &ToastItem) -> Task<Message> {
    delayed_task(
        Duration::from_millis(toast.duration_ms),
        toast.id,
        Message::DismissToast,
    )
}
