//! Task-graph join stranded-worker wakeup (`LARP_JOIN_WAKE=1|report|all|0`).
//!
//! Hooks the title's task-graph join on the main frame thread. Whenever the
//! graph still has unfinished work, inspects both title worker pools, detects
//! stranded ready jobs (`ready != 0 && busy < workers`), and invokes the
//! title's pool signal function to wake idle workers.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Once, OnceLock};

use larp_game::task_graph::{CodeRange, TaskGraph, for_image};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

const STRIDE: usize = 0x40;
const RING_BYTES: usize = 0x6008;
const CAPACITY: u32 = 2048;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Report,
    Demand,
    All,
}

impl Mode {
    fn parse(value: &str) -> Result<Option<Self>, &str> {
        match value.trim() {
            "" | "1" => Ok(Some(Self::Demand)),
            "report" => Ok(Some(Self::Report)),
            "all" => Ok(Some(Self::All)),
            "0" => Ok(None),
            other => Err(other),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Report => "report",
            Self::Demand => "1",
            Self::All => "all",
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Pool {
    workers: u32,
    busy: u32,
    ready: u32,
}

impl Pool {
    fn stranded(self) -> bool {
        self.ready != 0 && self.busy < self.workers
    }

    fn target(self, mode: Mode) -> u32 {
        match mode {
            Mode::Report => 0,
            Mode::Demand => (self.busy + self.ready).min(self.workers),
            Mode::All => self.workers,
        }
    }
}

struct Binding {
    frame_return: usize,
    pools: usize,
    signal: unsafe extern "system" fn(usize, u32),
    mode: Mode,
}

static BINDING: OnceLock<Binding> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static FRAME_THREAD: AtomicU32 = AtomicU32::new(0);
static STRANDED_WAKES: AtomicU64 = AtomicU64::new(0);

fn ranges(table: &TaskGraph) -> impl Iterator<Item = CodeRange> {
    [table.finish, table.frame_call, table.signal]
        .into_iter()
        .chain(table.layout)
}

unsafe fn snapshot(base: usize, index: usize) -> Pool {
    let descriptor = base + index * STRIDE;
    let word = |at: usize| unsafe { AtomicU32::from_ptr(at as *mut u32) }.load(Ordering::Acquire);
    let pointer = |at: usize| unsafe { (at as *const usize).read_volatile() };
    let workers = word(descriptor + 0x14);
    let last = word(descriptor + 0x18);
    let flags = pointer(descriptor);
    let queues = pointer(descriptor + 8);
    if word(descriptor + 0x20) != 1
        || word(descriptor + 0x10) != index as u32
        || !(1..=64).contains(&workers)
        || last > 6
        || flags == 0
        || queues == 0
        || (flags | queues) & 3 != 0
    {
        return Pool::default();
    }
    let mut busy = 0;
    for worker in 0..workers as usize {
        match word(flags + worker * 0x40 + 0x10) {
            0 => (),
            1 => busy += 1,
            _ => return Pool::default(),
        }
    }
    let mut ready = 0;
    for level in 0..=last as usize {
        let queue = queues + level * RING_BYTES;
        let head = word(queue + 4);
        let count = word(queue).wrapping_sub(head);
        if count > CAPACITY {
            continue;
        }
        for offset in 0..count.min(workers - ready) {
            let ticket = head.wrapping_add(offset);
            let slot = (ticket % CAPACITY) as usize;
            if word(queue + 8 + slot * 4) != ticket.wrapping_add(1) {
                break;
            }
            ready += 1;
        }
        if ready == workers {
            break;
        }
    }
    Pool {
        workers,
        busy,
        ready,
    }
}

pub fn install(hash: &str, base: usize) {
    let value = std::env::var("LARP_JOIN_WAKE").unwrap_or_default();
    let mode = match Mode::parse(&value) {
        Ok(Some(mode)) => mode,
        Ok(None) => {
            tracing::info!("task graph: join wake off (LARP_JOIN_WAKE=0)");
            return;
        }
        Err(other) => {
            tracing::warn!("task graph: invalid LARP_JOIN_WAKE={other}; disabled");
            return;
        }
    };
    let Some(table) = for_image(hash) else {
        return;
    };
    for range in ranges(table) {
        // SAFETY: checking mapped image bytes before placing detour.
        let found = unsafe { std::slice::from_raw_parts((base + range.rva) as *const u8, range.bytes.len()) };
        if found != range.bytes {
            static WARN: Once = Once::new();
            WARN.call_once(|| {
                tracing::warn!("task graph: join hook skipped (code mismatch at title+{:#x})", range.rva);
            });
            return;
        }
    }
    // SAFETY: exact build verified above; no title code runs yet.
    let res = unsafe {
        larp_loader::detour(
            base + table.finish.rva,
            &table.finish.bytes[..5],
            &[],
            entry as *const () as usize,
            &ORIGINAL,
        )
    };
    match res {
        Ok(()) => {
            let binding = Binding {
                frame_return: base + table.frame_call.rva + table.frame_call.bytes.len(),
                pools: base + table.pools,
                signal: unsafe {
                    std::mem::transmute::<usize, unsafe extern "system" fn(usize, u32)>(
                        base + table.signal.rva,
                    )
                },
                mode,
            };
            let _ = BINDING.set(binding);
            tracing::info!(
                mode = mode.name(),
                "task graph: stranded-worker join wake installed (LARP_JOIN_WAKE=0 disables)"
            );
        }
        Err(e) => tracing::warn!("task graph: join hook skipped ({e})"),
    }
}

#[unsafe(naked)]
unsafe extern "system" fn entry(_graph: usize) -> usize {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {join}", join = sym finish)
}

unsafe extern "system" fn finish(graph: usize, caller: usize) -> usize {
    let original: unsafe extern "system" fn(usize) -> usize =
        unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let run = || unsafe { original(graph) };
    let Some(binding) = BINDING.get() else {
        return run();
    };
    let tid = unsafe { GetCurrentThreadId() };
    if caller == binding.frame_return && FRAME_THREAD.load(Ordering::Relaxed) == 0 {
        let _ = FRAME_THREAD.compare_exchange(0, tid, Ordering::Relaxed, Ordering::Relaxed);
    }
    if tid != FRAME_THREAD.load(Ordering::Relaxed) {
        return run();
    }
    let unfinished = || {
        unsafe { AtomicU32::from_ptr((graph + 0x48) as *mut u32) }.load(Ordering::Acquire) as i32
            > 0
    };
    if unfinished() {
        let saved = unsafe { GetLastError() };
        let pools = [
            unsafe { snapshot(binding.pools, 0) },
            unsafe { snapshot(binding.pools, 1) },
        ];
        if pools.iter().any(|p| p.stranded()) && binding.mode != Mode::Report {
            for (index, pool) in pools.into_iter().enumerate() {
                let target = pool.target(binding.mode);
                if target > pool.busy && unfinished() {
                    unsafe { (binding.signal)(binding.pools + index * STRIDE, target) };
                    STRANDED_WAKES.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        unsafe { SetLastError(saved) };
    }
    run()
}
