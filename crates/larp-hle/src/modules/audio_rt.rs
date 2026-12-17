//! Real-time audio thread scheduling (MMCSS `"Pro Audio"`), priority
//! demotion protection, and bounded background offload worker pools for
//! Opus decoding and FFT convolution reverb.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};

pub const TIME_CRITICAL: i32 = 15;
const ABOVE_NORMAL: i32 = 1;
const TASK_NAME: &str = "Pro Audio";

type JoinFn = unsafe extern "system" fn(*const u16, *mut u32) -> *mut c_void;
type LeaveFn = unsafe extern "system" fn(*mut c_void) -> i32;
type RankFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;

pub fn realtime_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::switch::on_default_true("LARP_AUDIO_REALTIME");
        tracing::info!(
            on,
            "audio: MMCSS Pro Audio scheduling + TIME_CRITICAL decoders (LARP_AUDIO_REALTIME=0 disables)"
        );
        on
    })
}

pub fn decoder_priority(realtime: bool, asked: Option<&str>) -> i32 {
    match asked.and_then(|v| v.trim().parse::<i32>().ok()) {
        Some(p) => p.clamp(-2, 2),
        None if realtime => TIME_CRITICAL,
        None => ABOVE_NORMAL,
    }
}

pub struct Membership {
    handle: *mut c_void,
    leave: LeaveFn,
}

impl Drop for Membership {
    fn drop(&mut self) {
        // SAFETY: valid MMCSS task handle obtained from AvSetMmThreadCharacteristicsW.
        unsafe { (self.leave)(self.handle) };
    }
}

static AVRT_MISSING: AtomicBool = AtomicBool::new(false);
static MMCSS_JOINED: AtomicU64 = AtomicU64::new(0);
static MMCSS_REFUSED: AtomicU64 = AtomicU64::new(0);

fn avrt_fns() -> Option<(JoinFn, LeaveFn, Option<RankFn>)> {
    static FNS: OnceLock<Option<(usize, usize, usize)>> = OnceLock::new();
    let (join, leave, rank) = (*FNS.get_or_init(|| {
        let name: Vec<u16> = "avrt.dll".encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated system DLL name; handle kept for process lifetime.
        let module: HMODULE = unsafe { LoadLibraryW(name.as_ptr()) };
        if module.is_null() {
            AVRT_MISSING.store(true, Relaxed);
            tracing::warn!("audio: avrt.dll unavailable; MMCSS Pro Audio skipped");
            return None;
        }
        let get = |sym: &std::ffi::CStr| -> usize {
            // SAFETY: valid module handle and NUL-terminated ASCII symbol.
            unsafe { GetProcAddress(module, sym.as_ptr().cast()) }.map_or(0, |f| f as usize)
        };
        let join = get(c"AvSetMmThreadCharacteristicsW");
        let leave = get(c"AvRevertMmThreadCharacteristics");
        let rank = get(c"AvSetMmThreadPriority");
        if join == 0 || leave == 0 {
            AVRT_MISSING.store(true, Relaxed);
            return None;
        }
        Some((join, leave, rank))
    }))?;
    // SAFETY: function pointers retrieved directly from avrt.dll with matching ABIs.
    unsafe {
        Some((
            std::mem::transmute::<usize, JoinFn>(join),
            std::mem::transmute::<usize, LeaveFn>(leave),
            (rank != 0).then(|| std::mem::transmute::<usize, RankFn>(rank)),
        ))
    }
}

/// Joins the calling audio decoder/offload thread to MMCSS `"Pro Audio"` (rank
/// `1` = `AVRT_PRIORITY_HIGH`) and applies `requested` thread priority.
pub fn join_decoder_thread(who: &'static str, requested: i32) -> Option<Membership> {
    if requested != 0 {
        // SAFETY: current thread priority adjustment.
        unsafe { SetThreadPriority(GetCurrentThread(), requested) };
    }
    if !realtime_on() {
        return None;
    }
    let (join, leave, rank) = avrt_fns()?;
    let wide: Vec<u16> = TASK_NAME.encode_utf16().chain([0]).collect();
    let mut task_index = 0u32;
    // SAFETY: NUL-terminated UTF-16 task name and valid out pointer.
    let handle = unsafe { join(wide.as_ptr(), &mut task_index) };
    if handle.is_null() {
        if MMCSS_REFUSED.fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                thread = who,
                error = %std::io::Error::last_os_error(),
                "audio: MMCSS refused Pro Audio membership; keeping OS priority"
            );
        }
        return None;
    }
    if let Some(set_rank) = rank {
        // AVRT_PRIORITY_HIGH (1) for decoder/offload threads.
        unsafe { set_rank(handle, 1) };
    }
    if MMCSS_JOINED.fetch_add(1, Relaxed) < 8 {
        tracing::info!(thread = who, task = TASK_NAME, "audio: joined MMCSS task");
    }
    Some(Membership { handle, leave })
}

// ---------------------------------------------------------------------------
// Bounded MMCSS-backed background audio offload pool (used by DSP & Opus)
// ---------------------------------------------------------------------------

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn offload_switch_on(own_env: &str) -> bool {
    larp_core::switch::on_default_true("LARP_AUDIO_OFFLOAD")
        && larp_core::switch::on_default_true(own_env)
}

pub fn threads_for(logical: usize, per: usize, most: usize) -> usize {
    (logical / per.max(1)).clamp(1, most.max(1))
}

pub trait OffloadLane: Send + Sync + 'static {
    fn run_one(&self) -> bool;
}

pub struct OffloadJobs<J> {
    state: Mutex<JobsState<J>>,
    done: Condvar,
}

struct JobsState<J> {
    waiting: VecDeque<J>,
    in_flight: usize,
    scheduled: bool,
}

impl<J> Default for OffloadJobs<J> {
    fn default() -> Self {
        Self {
            state: Mutex::new(JobsState {
                waiting: VecDeque::new(),
                in_flight: 0,
                scheduled: false,
            }),
            done: Condvar::new(),
        }
    }
}

impl<J> OffloadJobs<J> {
    pub fn push(&self, job: J) -> bool {
        let mut s = lock(&self.state);
        s.waiting.push_back(job);
        s.in_flight += 1;
        !std::mem::replace(&mut s.scheduled, true)
    }

    pub fn pop(&self) -> Option<J> {
        lock(&self.state).waiting.pop_front()
    }

    pub fn finish(&self) -> bool {
        let mut s = lock(&self.state);
        s.in_flight = s.in_flight.saturating_sub(1);
        let more = !s.waiting.is_empty();
        s.scheduled = more;
        drop(s);
        self.done.notify_all();
        more
    }

    pub fn wait_below(&self, most: usize, what: &str) -> bool {
        let mut s = lock(&self.state);
        let full = |s: &JobsState<J>| {
            if most == 0 {
                s.in_flight > 0
            } else {
                s.in_flight >= most
            }
        };
        if !full(&s) {
            return false;
        }
        let begun = Instant::now();
        let mut warned = false;
        while full(&s) {
            s = self
                .done
                .wait_timeout(s, Duration::from_millis(500))
                .unwrap_or_else(|e| e.into_inner())
                .0;
            if !warned && begun.elapsed() >= Duration::from_secs(5) {
                warned = true;
                tracing::error!(
                    in_flight = s.in_flight,
                    "audio offload: {what} still waiting after 5 s"
                );
            }
        }
        true
    }
}

pub struct OffloadPool {
    name: &'static str,
    per: usize,
    most: usize,
    ready: Mutex<VecDeque<Arc<dyn OffloadLane>>>,
    wake: Condvar,
    started: OnceLock<usize>,
}

impl OffloadPool {
    pub const fn new(name: &'static str, per: usize, most: usize) -> Self {
        Self {
            name,
            per,
            most,
            ready: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            started: OnceLock::new(),
        }
    }

    pub fn schedule(&'static self, lane: Arc<dyn OffloadLane>) {
        self.start();
        lock(&self.ready).push_back(lane);
        self.wake.notify_one();
    }

    fn start(&'static self) -> usize {
        *self.started.get_or_init(|| {
            let logical = std::thread::available_parallelism()
                .map_or(4, std::num::NonZeroUsize::get);
            let threads = threads_for(logical, self.per, self.most);
            let realtime = realtime_on();
            let priority = decoder_priority(
                realtime,
                std::env::var("LARP_OFFLOAD_PRIORITY").ok().as_deref(),
            );
            tracing::info!(
                pool = self.name,
                threads,
                logical,
                priority,
                realtime,
                "audio offload: started background workers"
            );
            let mut started = 0;
            for i in 0..threads {
                let spawned = std::thread::Builder::new()
                    .name(format!("larp {} {i}", self.name))
                    .spawn(move || self.work(priority));
                match spawned {
                    Ok(_) => started += 1,
                    Err(e) => tracing::warn!(
                        pool = self.name,
                        "audio offload: failed to spawn worker ({e})"
                    ),
                }
            }
            started
        })
    }

    fn work(&'static self, priority: i32) {
        let _mmcss = join_decoder_thread(self.name, priority);
        loop {
            let lane = {
                let mut ready = lock(&self.ready);
                loop {
                    if let Some(lane) = ready.pop_front() {
                        break lane;
                    }
                    ready = self.wake.wait(ready).unwrap_or_else(|e| e.into_inner());
                }
            };
            if lane.run_one() {
                lock(&self.ready).push_back(lane);
                self.wake.notify_one();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_priority_defaults_to_time_critical_with_realtime_and_clamps_overrides() {
        assert_eq!(decoder_priority(true, None), TIME_CRITICAL);
        assert_eq!(decoder_priority(false, None), ABOVE_NORMAL);
        assert_eq!(decoder_priority(true, Some("0")), 0);
        assert_eq!(decoder_priority(true, Some("99")), 2);
        assert_eq!(decoder_priority(true, Some("-9")), -2);
    }

    #[test]
    fn thread_scaling_clamps_to_at_least_one_and_at_most_cap() {
        assert_eq!(threads_for(4, 8, 2), 1);
        assert_eq!(threads_for(16, 8, 2), 2);
        assert_eq!(threads_for(64, 8, 2), 2);
    }
}
