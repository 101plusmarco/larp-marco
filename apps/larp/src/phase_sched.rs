//! Dynamic longest-processing-time (LPT) subrender phase scheduling, work
//! stealing, and critical-phase priority boost (`LARP_PHASE_ORDER`,
//! `LARP_PHASE_BOOST`).

use std::cell::Cell;
use std::cmp::Reverse;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use larp_game::mips::CallSite as GuestCall;
use larp_game::phase_queue::{PhaseQueue, for_image};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, SetThreadPriority,
};

const RAISED: i32 = 1;
const UNREAD: i32 = i32::MAX;
const RAISE_FROM: usize = 16;
const HEAVY_US: u32 = 1_200;
const PICK_US: u32 = 3_000;
const MOST_AHEAD: usize = 6;
const IN_ORDER: u32 = 2;
const MOST_THREADS: u32 = 8;
const MOST_SLOTS: usize = 128;
const MOST_QUEUED: usize = 120;
const DURATION_SLOTS: usize = 499;
const SAMPLE_CAP_US: u32 = 50_000;
const MOST_HELD: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    Guest,
    Timed,
    Dynamic,
}

impl Order {
    fn read(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("0" | "fifo") => Self::Guest,
            Some("timed") => Self::Timed,
            _ => Self::Dynamic,
        }
    }
}

fn raise_on(value: Option<&str>, processors: usize) -> bool {
    match value.map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => processors >= RAISE_FROM,
    }
}

#[derive(Clone, Copy)]
struct Layout {
    wait: usize,
    function: usize,
    id: usize,
}

#[derive(Clone, Copy)]
struct Phase {
    ready: bool,
    function: usize,
    id: u32,
}

unsafe fn phase_of(task: usize, layout: &Layout) -> Option<Phase> {
    unsafe {
        let phase = (task as *const usize).read_unaligned();
        if phase == 0 {
            return None;
        }
        let wait = ((phase + layout.wait) as *const usize).read_unaligned();
        let ready = wait == 0 || AtomicI32::from_ptr(wait as *mut i32).load(Ordering::Acquire) < 0;
        let function = ((phase + layout.function) as *const usize).read_unaligned();
        let id = ((phase + layout.id) as *const u32).read_unaligned();
        Some(Phase {
            ready,
            function,
            id,
        })
    }
}

#[derive(Clone, Copy)]
struct Queued {
    ready: bool,
    weight: u32,
}

impl Queued {
    fn ahead_weight(self) -> u32 {
        if self.ready { self.weight } else { 0 }
    }
}

struct Ring<'a> {
    slots: &'a mut [usize],
    read: usize,
    write: usize,
    count: usize,
}

impl Ring<'_> {
    fn slot(&self, k: usize) -> usize {
        (self.read + 1 + k) & (self.slots.len() - 1)
    }

    fn task(&self, k: usize) -> usize {
        self.slots[self.slot(k)]
    }

    fn orderable(&self) -> bool {
        let len = self.slots.len();
        len.is_power_of_two()
            && len <= MOST_SLOTS
            && (2..=MOST_QUEUED).contains(&self.count)
            && (self.read + self.count) % len == self.write % len
    }

    fn wave(&self) -> usize {
        let queued = self.count.min(self.slots.len());
        (0..queued).take_while(|&k| self.task(k) != 0).count()
    }
}

fn order_wave(queued: &[Queued], ahead: usize, order: &mut [u8; MOST_SLOTS]) -> usize {
    let n = queued.len().min(MOST_SLOTS);
    let mut heavy = [0u8; MOST_SLOTS];
    let mut heavies = 0;
    for (i, task) in queued[..n].iter().enumerate() {
        if task.ahead_weight() >= HEAVY_US {
            heavy[heavies] = i as u8;
            heavies += 1;
        }
    }
    heavy[..heavies].sort_unstable_by_key(|&i| (Reverse(queued[usize::from(i)].ahead_weight()), i));
    let went = heavies.min(ahead);
    order[..went].copy_from_slice(&heavy[..went]);
    let mut next = went;
    for i in 0..n as u8 {
        if !heavy[..went].contains(&i) {
            order[next] = i;
            next += 1;
        }
    }
    went
}

fn reorder_wave(
    ring: &mut Ring<'_>,
    pinned: usize,
    ahead: usize,
    queued: impl Fn(usize) -> Queued,
) -> Option<usize> {
    if !ring.orderable() {
        return None;
    }
    let wave = ring.wave();
    let pinned = pinned.min(wave);
    let n = wave - pinned;
    let mut tasks = [0usize; MOST_SLOTS];
    let mut seen = [Queued { ready: false, weight: 0 }; MOST_SLOTS];
    for k in 0..n {
        tasks[k] = ring.task(pinned + k);
        seen[k] = queued(tasks[k]);
    }
    let mut order = [0u8; MOST_SLOTS];
    let went = order_wave(&seen[..n], ahead, &mut order);
    for k in 0..n {
        let slot = ring.slot(pinned + k);
        ring.slots[slot] = tasks[usize::from(order[k])];
    }
    Some(went)
}

fn pick(ring: &Ring<'_>, queued: impl Fn(usize) -> Queued) -> Option<usize> {
    let head = queued(ring.task(0));
    let mut best: Option<(usize, u32)> = None;
    for k in 1..ring.count.min(ring.slots.len()) {
        let task = ring.task(k);
        if task == 0 {
            break;
        }
        let weight = queued(task).ahead_weight();
        if weight > best.map_or(0, |(_, w)| w) {
            best = Some((k, weight));
        }
    }
    let (place, weight) = best?;
    let over = !head.ready || (weight >= PICK_US && weight > head.weight);
    over.then_some(place)
}

fn bring_to_head(ring: &mut Ring<'_>, k: usize) {
    let task = ring.task(k);
    for j in (1..=k).rev() {
        let (to, from) = (ring.slot(j), ring.slot(j - 1));
        ring.slots[to] = ring.slots[from];
    }
    let head = ring.slot(0);
    ring.slots[head] = task;
}

enum Take {
    Ahead,
    InOrder,
    MayPick,
}

struct Ahead {
    takes: AtomicU32,
    granted: AtomicU32,
    running: AtomicU32,
    threads: AtomicU32,
}

impl Ahead {
    const fn new() -> Self {
        Self {
            takes: AtomicU32::new(0),
            granted: AtomicU32::new(0),
            running: AtomicU32::new(0),
            threads: AtomicU32::new(0),
        }
    }

    fn room(threads: u32, running: u32) -> usize {
        threads.saturating_sub(IN_ORDER).saturating_sub(running) as usize
    }

    fn hand_out(&self, woken: usize, threads: u32) -> (usize, usize) {
        let taken = self.takes.swap(0, Ordering::AcqRel);
        let threads = woken.min(threads as usize).min(MOST_THREADS as usize) as u32;
        self.threads.store(threads, Ordering::Relaxed);
        let pinned = self.granted.load(Ordering::Relaxed).saturating_sub(taken);
        self.granted.store(pinned, Ordering::Relaxed);
        let room = Self::room(threads, self.running.load(Ordering::Acquire));
        (room.min(MOST_AHEAD), pinned as usize)
    }

    fn put_ahead(&self, went: usize) {
        self.granted.fetch_add(went as u32, Ordering::Relaxed);
        self.running.fetch_add(went as u32, Ordering::AcqRel);
    }

    fn take(&self, count: usize) -> Take {
        let taken = self.takes.fetch_add(1, Ordering::Relaxed);
        let threads = self.threads.load(Ordering::Relaxed);
        let running = self.running.load(Ordering::Acquire);
        if taken < self.granted.load(Ordering::Relaxed) {
            Take::Ahead
        } else if count <= 1
            || count > MOST_QUEUED
            || taken < threads
            || Self::room(threads, running) == 0
        {
            Take::InOrder
        } else {
            Take::MayPick
        }
    }

    fn picked(&self) {
        self.running.fetch_add(1, Ordering::AcqRel);
    }

    fn finished(&self) {
        let _ = self
            .running
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
    }
}

fn smoothed(last: u32, sample_us: u64) -> u32 {
    let sample = sample_us.min(u64::from(SAMPLE_CAP_US));
    if last == 0 {
        return sample as u32;
    }
    ((u64::from(last) * 7 + sample) / 8) as u32
}

fn duration_key(function_rva: usize, id: u32) -> u64 {
    (1 << 63) | ((function_rva as u64 & 0x7FFF_FFFF) << 32) | u64::from(id)
}

fn duration_slot(keys: &[AtomicU64], key: u64, claim: bool) -> Option<usize> {
    let len = keys.len();
    let start = (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize % len.max(1);
    for probe in 0..len {
        let slot = (start + probe) % len;
        let found = keys[slot].load(Ordering::Acquire);
        if found == key {
            return Some(slot);
        }
        if found != 0 {
            continue;
        }
        if !claim {
            return None;
        }
        match keys[slot].compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Some(slot),
            Err(other) if other == key => return Some(slot),
            Err(_) => {}
        }
    }
    None
}

struct Bound {
    base: usize,
    queue_lock: extern "system" fn(usize) -> usize,
    set_event: extern "system" fn(usize) -> usize,
    run_task: extern "system" fn(usize, usize, usize) -> u64,
    ring: usize,
    ring_len: usize,
    ring_write: usize,
    ring_read: usize,
    ring_count: usize,
    layout: Layout,
    lighting: usize,
    rt_bvh: (usize, u32),
    weights: &'static [(usize, u32)],
    weights_by_id: &'static [(usize, u32, u32)],
    threads: u32,
    raise: bool,
}

impl Bound {
    unsafe fn ring(&self) -> Ring<'static> {
        unsafe {
            Ring {
                slots: std::slice::from_raw_parts_mut(self.ring as *mut usize, self.ring_len),
                read: (self.ring_read as *const u32).read_volatile() as usize,
                write: (self.ring_write as *const u32).read_volatile() as usize,
                count: (self.ring_count as *const u32).read_volatile() as usize,
            }
        }
    }

    fn weight(&self, rva: usize, id: u32) -> u32 {
        if let Some(slot) = duration_slot(&DURATION_KEYS, duration_key(rva, id), false) {
            let measured = DURATIONS[slot].load(Ordering::Relaxed);
            if measured > 0 {
                return measured;
            }
        }
        if let Some(&(_, _, us)) = self
            .weights_by_id
            .iter()
            .find(|&&(f, n, _)| f == rva && n == id)
        {
            return us;
        }
        self.weights
            .iter()
            .find(|&&(f, _)| f == rva)
            .map_or(0, |&(_, us)| us)
    }

    unsafe fn queued(&self, task: usize) -> Queued {
        match unsafe { phase_of(task, &self.layout) } {
            None => Queued { ready: true, weight: 0 },
            Some(p) => Queued {
                ready: p.ready,
                weight: self.weight(p.function.wrapping_sub(self.base), p.id),
            },
        }
    }
}

static BOUND: OnceLock<Bound> = OnceLock::new();
static ORDERING: AtomicBool = AtomicBool::new(false);
static DURATION_KEYS: [AtomicU64; DURATION_SLOTS] = [const { AtomicU64::new(0) }; DURATION_SLOTS];
static DURATIONS: [AtomicU32; DURATION_SLOTS] = [const { AtomicU32::new(0) }; DURATION_SLOTS];
static AHEAD: Ahead = Ahead::new();
static HELD: [AtomicUsize; MOST_HELD] = [const { AtomicUsize::new(0) }; MOST_HELD];
static HELD_LEN: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static RUNS_AHEAD: Cell<bool> = const { Cell::new(false) };
}

fn bound() -> &'static Bound {
    BOUND.get().expect("phase scheduler bound before detour")
}

extern "system" fn run_task(task: usize, context: usize, async_context: usize) -> u64 {
    let b = bound();
    let phase = (task != 0).then(|| unsafe { phase_of(task, &b.layout) }).flatten();
    let critical = phase.is_some_and(|p| {
        let rva = p.function.wrapping_sub(b.base);
        rva == b.lighting || (rva, p.id) == b.rt_bvh
    });
    let prev_prio = if b.raise && critical {
        let before = unsafe { GetThreadPriority(GetCurrentThread()) };
        if before != UNREAD && before < RAISED {
            if unsafe { SetThreadPriority(GetCurrentThread(), RAISED) } != 0 {
                Some(before)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let started = Instant::now();
    let result = (b.run_task)(task, context, async_context);
    let took = started.elapsed();
    if let Some(before) = prev_prio {
        let err = unsafe { GetLastError() };
        unsafe { SetThreadPriority(GetCurrentThread(), before) };
        unsafe { SetLastError(err) };
    }
    if let Some(phase) = phase {
        let key = duration_key(phase.function.wrapping_sub(b.base), phase.id);
        if let Some(slot) = duration_slot(&DURATION_KEYS, key, true) {
            let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
            let last = DURATIONS[slot].load(Ordering::Relaxed);
            DURATIONS[slot].store(smoothed(last, micros), Ordering::Relaxed);
        }
    }
    if RUNS_AHEAD.replace(false) {
        AHEAD.finished();
    }
    result
}

extern "system" fn hold_wake(event: usize) -> usize {
    let b = bound();
    let held = HELD_LEN.load(Ordering::Relaxed);
    if !ORDERING.load(Ordering::Acquire) || held >= MOST_HELD {
        return (b.set_event)(event);
    }
    HELD[held].store(event, Ordering::Relaxed);
    HELD_LEN.store(held + 1, Ordering::Release);
    1
}

/// Releases any held subrender worker wake events (called when `run_phases` runs).
pub fn set_held_wakes() {
    let held = HELD_LEN.swap(0, Ordering::AcqRel);
    let Some(b) = BOUND.get().filter(|_| held > 0) else {
        return;
    };
    for slot in &HELD[..held.min(MOST_HELD)] {
        let event = slot.swap(0, Ordering::Relaxed);
        if event != 0 {
            (b.set_event)(event);
        }
    }
}

extern "system" fn wave_locked(mutex: usize) -> usize {
    let b = bound();
    let result = (b.queue_lock)(mutex);
    let woken = HELD_LEN.load(Ordering::Acquire);
    if ORDERING.load(Ordering::Acquire) && woken > 0 {
        let (ahead, pinned) = AHEAD.hand_out(woken, b.threads);
        if ahead > 0 {
            let mut ring = unsafe { b.ring() };
            if let Some(went) = reorder_wave(&mut ring, pinned, ahead, |t| unsafe { b.queued(t) }) {
                AHEAD.put_ahead(went);
            }
        }
        set_held_wakes();
    }
    result
}

extern "system" fn pick_locked(mutex: usize) -> usize {
    let b = bound();
    let result = (b.queue_lock)(mutex);
    if ORDERING.load(Ordering::Acquire) {
        let mut ring = unsafe { b.ring() };
        if ring.count > 0 && ring.task(0) != 0 {
            match AHEAD.take(ring.count) {
                Take::Ahead => RUNS_AHEAD.set(true),
                Take::InOrder => {}
                Take::MayPick => {
                    if let Some(place) = pick(&ring, |t| unsafe { b.queued(t) }) {
                        bring_to_head(&mut ring, place);
                        AHEAD.picked();
                        RUNS_AHEAD.set(true);
                    }
                }
            }
        }
    }
    result
}

fn call_target(call: GuestCall) -> usize {
    let [_, b1, b2, b3, b4] = call.bytes;
    (call.rva + 5).wrapping_add_signed(i32::from_le_bytes([b1, b2, b3, b4]) as isize)
}

fn ring_in_place(base: usize, q: &PhaseQueue) -> Result<(), String> {
    for (rva, len) in [
        (q.ring, q.ring_len * 8),
        (q.ring_write, 4),
        (q.ring_read, 4),
        (q.ring_count, 4),
    ] {
        let at = base + rva;
        let mut info = std::mem::MaybeUninit::<MEMORY_BASIC_INFORMATION>::zeroed();
        let size = size_of::<MEMORY_BASIC_INFORMATION>();
        let got = unsafe { VirtualQuery(at as *const _, info.as_mut_ptr(), size) };
        if got < size {
            return Err(format!("title+{rva:#x} cannot be queried"));
        }
        let info = unsafe { info.assume_init() };
        let writable =
            PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY;
        let fits = at + len <= info.BaseAddress as usize + info.RegionSize;
        if info.State != MEM_COMMIT
            || info.Type != MEM_IMAGE
            || info.AllocationBase as usize != base
            || info.Protect & writable == 0
            || info.Protect & PAGE_GUARD != 0
            || !fits
        {
            return Err(format!("title+{rva:#x} not writable image data"));
        }
    }
    Ok(())
}

pub fn install(blake3_hex: &str, base: usize, threads: usize, run_phases_detoured: bool) {
    let Some(q) = for_image(blake3_hex) else {
        return;
    };
    let order = Order::read(std::env::var("LARP_PHASE_ORDER").ok().as_deref());
    let cpus = std::thread::available_parallelism().map_or(8, std::num::NonZeroUsize::get);
    let raise = raise_on(std::env::var("LARP_PHASE_BOOST").ok().as_deref(), cpus);
    if order == Order::Guest && !raise {
        return;
    }
    for (call, target) in [
        (q.run, q.run_task),
        (q.wave_lock, q.queue_lock),
        (q.wake, q.set_event),
        (q.pick_lock, q.queue_lock),
    ] {
        if call_target(call) != target {
            return;
        }
    }
    let bound = Bound {
        base,
        queue_lock: unsafe { std::mem::transmute(base + q.queue_lock) },
        set_event: unsafe { std::mem::transmute(base + q.set_event) },
        run_task: unsafe { std::mem::transmute(base + q.run_task) },
        ring: base + q.ring,
        ring_len: q.ring_len,
        ring_write: base + q.ring_write,
        ring_read: base + q.ring_read,
        ring_count: base + q.ring_count,
        layout: Layout {
            wait: q.phase_wait,
            function: q.phase_function,
            id: q.phase_id,
        },
        lighting: q.lighting,
        rt_bvh: q.rt_bvh,
        weights: q.weights,
        weights_by_id: q.weights_by_id,
        threads: threads as u32,
        raise,
    };
    if BOUND.set(bound).is_err() {
        return;
    }
    if let Err(e) = unsafe {
        larp_loader::call_site(base + q.run.rva, &q.run.bytes, run_task as *const () as usize)
    } {
        tracing::warn!("render phases: task runner call not patched: {e}");
        return;
    }
    let mut ordering = false;
    if order == Order::Dynamic && run_phases_detoured && ring_in_place(base, q).is_ok() {
        let sites = [
            (q.wave_lock, wave_locked as *const () as usize),
            (q.wake, hold_wake as *const () as usize),
            (q.pick_lock, pick_locked as *const () as usize),
        ];
        let mut ok = true;
        for (call, hook) in sites {
            if unsafe { larp_loader::call_site(base + call.rva, &call.bytes, hook) }.is_err() {
                ok = false;
                break;
            }
        }
        if ok {
            ORDERING.store(true, Ordering::Release);
            ordering = true;
        }
    }
    tracing::info!(
        threads,
        ordering,
        raise,
        "render phases: LPT dynamic scheduler installed (LARP_PHASE_ORDER=0 / LARP_PHASE_BOOST=0 disables)"
    );
}
