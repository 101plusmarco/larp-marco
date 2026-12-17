//! Off-submit command allocator reset and deferred resource retirement thread.
//!
//! Moves `ID3D12CommandAllocator::Reset()` and finished-submission cleanup off
//! the recording and submitting threads onto a dedicated `"larp-retire"` worker
//! (`LARP_RETIRE_OFF_SUBMIT`, default ON), bounded at [`JOBS_MOST`] queued jobs
//! with automatic inline fallback under extreme backpressure.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Instant;

pub(crate) const JOBS_MOST: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Submitting = 0,
    Other = 1,
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::switch::on_default_true("LARP_RETIRE_OFF_SUBMIT");
        tracing::info!(
            on,
            jobs = JOBS_MOST,
            "finished list retirement: allocator resets off submit/record threads (LARP_RETIRE_OFF_SUBMIT)"
        );
        on
    })
}

thread_local! {
    static SUBMITTING: Cell<u32> = const { Cell::new(0) };
    static ON_THREAD: Cell<bool> = const { Cell::new(false) };
    static RUNNING_FOR: Cell<Origin> = const { Cell::new(Origin::Other) };
    static TIMING: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct Submitting(std::marker::PhantomData<*const ()>);

pub(crate) fn submitting() -> Submitting {
    SUBMITTING.with(|d| d.set(d.get() + 1));
    Submitting(std::marker::PhantomData)
}

impl Drop for Submitting {
    fn drop(&mut self) {
        SUBMITTING.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

pub(crate) fn origin() -> Origin {
    if SUBMITTING.try_with(Cell::get).unwrap_or(0) > 0 {
        Origin::Submitting
    } else {
        Origin::Other
    }
}

fn on_thread() -> bool {
    ON_THREAD.try_with(Cell::get).unwrap_or(false)
}

pub(crate) fn hands_over() -> bool {
    on() && !on_thread() && started()
}

fn slot(on_thread: bool, origin: Origin) -> usize {
    usize::from(on_thread) * 2 + origin as usize
}

static SPENT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static DONE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static FELL_BACK: AtomicU64 = AtomicU64::new(0);
static PENDING: AtomicUsize = AtomicUsize::new(0);
static PENDING_MOST: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn timed<R>(work: impl FnOnce() -> R) -> R {
    if TIMING.try_with(|t| t.replace(true)).unwrap_or(true) {
        return work();
    }
    let at = if on_thread() {
        slot(true, RUNNING_FOR.with(Cell::get))
    } else {
        slot(false, origin())
    };
    let began = Instant::now();
    let made = work();
    SPENT[at].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    DONE[at].fetch_add(1, Relaxed);
    let _ = TIMING.try_with(|t| t.set(false));
    made
}

type Job = (Origin, Box<dyn FnOnce() + Send>);

struct Jobs {
    queue: VecDeque<Job>,
    poked: bool,
}

static JOBS: Mutex<Jobs> = Mutex::new(Jobs {
    queue: VecDeque::new(),
    poked: false,
});
static READY: Condvar = Condvar::new();

fn jobs() -> std::sync::MutexGuard<'static, Jobs> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `job` on the background `"larp-retire"` thread when enabled and under
/// the [`JOBS_MOST`] bound; otherwise runs inline.
pub(crate) fn later(job: impl FnOnce() + Send + 'static) {
    if !hands_over() {
        timed(job);
        return;
    }
    let job: Box<dyn FnOnce() + Send> = Box::new(job);
    let origin = origin();
    let mut waiting = jobs();
    if waiting.queue.len() >= JOBS_MOST {
        drop(waiting);
        FELL_BACK.fetch_add(1, Relaxed);
        timed(job);
        return;
    }
    waiting.queue.push_back((origin, job));
    let now = PENDING.fetch_add(1, SeqCst) + 1;
    PENDING_MOST.fetch_max(now, Relaxed);
    waiting.poked = true;
    drop(waiting);
    READY.notify_one();
}

fn started() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| {
        match std::thread::Builder::new().name("larp-retire".into()).spawn(run) {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "finished list retirement: thread spawn failed, running inline");
                false
            }
        }
    })
}

fn run() {
    ON_THREAD.with(|t| t.set(true));
    loop {
        {
            let mut waiting = jobs();
            while !waiting.poked && waiting.queue.is_empty() {
                waiting = READY.wait(waiting).unwrap_or_else(|e| e.into_inner());
            }
            waiting.poked = false;
        }
        loop {
            let Some((origin, job)) = jobs().queue.pop_front() else {
                break;
            };
            RUNNING_FOR.with(|r| r.set(origin));
            timed(job);
            PENDING.fetch_sub(1, SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn later_executes_jobs_off_calling_thread_and_tracks_origin() {
        let caller = std::thread::current().id();
        let ran = Arc::new(AtomicBool::new(false));
        let off_thread = Arc::new(AtomicBool::new(false));
        let ran_c = ran.clone();
        let off_c = off_thread.clone();
        {
            let _sub = submitting();
            assert_eq!(origin(), Origin::Submitting);
            later(move || {
                off_c.store(std::thread::current().id() != caller, SeqCst);
                ran_c.store(true, SeqCst);
            });
        }
        assert_eq!(origin(), Origin::Other);
        let began = Instant::now();
        while !ran.load(SeqCst) {
            assert!(began.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(off_thread.load(SeqCst));
    }
}
