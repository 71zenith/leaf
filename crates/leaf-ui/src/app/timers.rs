use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use iced::Task;

use leaf_core::notify::ToastItem;
use leaf_core::render::WorkerEvent;

use super::Message;

/// SIGINT/SIGTERM watcher: a signal(2) handler flips an atomic flag and a poll thread
/// forwards it as a WorkerEvent so the app flushes state and exits via the normal quit path.
static SIGNAL_QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[allow(unsafe_code)] // _exit is async-signal-safe; see below
extern "C" fn leaf_signal_handler(_sig: i32) {
    // Second signal while a (possibly hung) flush runs: exit immediately via the
    // async-signal-safe _exit instead of requiring SIGKILL.
    if SIGNAL_QUIT.swap(true, std::sync::atomic::Ordering::SeqCst) {
        unsafe extern "C" {
            fn _exit(status: i32) -> !;
        }
        unsafe { _exit(130) }
    }
}

#[allow(unsafe_code)] // SAFETY argument on the block below
pub(super) fn install_signal_watcher(tx: futures::channel::mpsc::Sender<WorkerEvent>) {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        // SAFETY: signal(2) with a handler that only touches an atomic flag is async-signal-safe.
        unsafe {
            unsafe extern "C" {
                fn signal(signum: i32, handler: usize) -> usize;
            }
            signal(2, leaf_signal_handler as *const () as usize); // SIGINT
            signal(15, leaf_signal_handler as *const () as usize); // SIGTERM
        }
        std::thread::Builder::new()
            .name("leaf-signal-watcher".to_owned())
            .spawn(move || {
                loop {
                    if SIGNAL_QUIT.load(std::sync::atomic::Ordering::SeqCst) {
                        tracing::info!("signal watcher detected quit signal; forwarding SignalQuit");
                        leaf_core::render::pool::send_event(&tx, WorkerEvent::SignalQuit);
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            })
            .map_err(|e| {
                tracing::error!(%e, "failed to spawn signal watcher; SIGINT/SIGTERM flush-and-exit disabled");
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
