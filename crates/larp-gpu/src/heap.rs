//! Adaptive engine heap allocator: RAM-aware, job-limit-aware, and tuned mimalloc.
//!
//! Selects mimalloc automatically on systems with more than 24 GiB of usable
//! physical memory (accounting for Windows Job Object limits) and falls back to
//! the system heap on 16-24 GiB PCs so mimalloc's per-thread arena reserve does
//! not crowd out the title's commit budget. Override with
//! `LARP_ALLOCATOR=auto|system|mimalloc` (and `LARP_MIMALLOC_TUNE=0` to leave
//! mimalloc's default 1000 ms purge delay / whole-page commit).

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::{c_long, c_void};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

unsafe extern "C" {
    fn mi_is_in_heap_region(p: *const c_void) -> bool;
    fn mi_collect(force: bool);
    fn mi_option_set_default(option: i32, value: c_long);
    fn mi_process_info(
        elapsed_msecs: *mut usize,
        user_msecs: *mut usize,
        system_msecs: *mut usize,
        current_rss: *mut usize,
        peak_rss: *mut usize,
        current_commit: *mut usize,
        peak_commit: *mut usize,
        page_faults: *mut usize,
    );
}

const MI_OPTION_PURGE_DELAY: i32 = 15;
const MI_OPTION_PAGE_COMMIT_ON_DEMAND: i32 = 40;

pub(crate) const PURGE_DELAY_MS: c_long = 200;
pub(crate) const ROOMY: u64 = 24 << 30;

static TUNED: AtomicBool = AtomicBool::new(false);
static CHOICE: AtomicU8 = AtomicU8::new(0);
const SYSTEM: u8 = 1;
const MIMALLOC: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    Auto,
    System,
    Mimalloc,
}

pub(crate) fn asked(value: &[u16]) -> Asked {
    let trimmed = unblanked(value);
    if same(trimmed, "system") || same(trimmed, "0") {
        Asked::System
    } else if same(trimmed, "mimalloc") || same(trimmed, "1") {
        Asked::Mimalloc
    } else {
        Asked::Auto
    }
}

pub(crate) fn chooses_mimalloc(
    asked: Asked,
    total: u64,
    emulated: Option<u64>,
    job_limit: Option<u64>,
) -> bool {
    match asked {
        Asked::System => false,
        Asked::Mimalloc => true,
        Asked::Auto => {
            let memory = emulated.map_or(total, |e| e.min(total));
            memory > ROOMY && job_limit.is_none_or(|limit| limit > ROOMY)
        }
    }
}

pub(crate) fn tuned(value: &[u16]) -> bool {
    !same(unblanked(value), "0")
}

fn tune_mimalloc() {
    unsafe {
        mi_option_set_default(MI_OPTION_PURGE_DELAY, PURGE_DELAY_MS);
        mi_option_set_default(MI_OPTION_PAGE_COMMIT_ON_DEMAND, 1);
    }
}

#[inline]
fn on() -> bool {
    match CHOICE.load(Relaxed) {
        SYSTEM => false,
        MIMALLOC => true,
        _ => choose(),
    }
}

#[cold]
fn choose() -> bool {
    let mut value = [0u16; 32];
    let asked = asked(env(&wide::<15>("LARP_ALLOCATOR"), &mut value));
    let mut emulate = [0u16; 32];
    let emulated = mb(env(&wide::<20>("LARP_RAM_EMULATE_MB"), &mut emulate)).map(|mb| mb << 20);
    let mi = chooses_mimalloc(asked, total_memory(), emulated, job_limit());
    if mi {
        let mut tune = [0u16; 8];
        if tuned(env(&wide::<19>("LARP_MIMALLOC_TUNE"), &mut tune)) {
            tune_mimalloc();
            TUNED.store(true, Relaxed);
        }
    }
    let wanted = if mi { MIMALLOC } else { SYSTEM };
    match CHOICE.compare_exchange(0, wanted, Relaxed, Relaxed) {
        Ok(_) => mi,
        Err(stood) => stood == MIMALLOC,
    }
}

/// Logs the chosen engine allocator once tracing is up.
pub fn log_choice() {
    let mi = on();
    let is_tuned = TUNED.load(Relaxed);
    tracing::info!(
        mimalloc = mi,
        tuned = is_tuned,
        "engine heap: {} (LARP_ALLOCATOR=auto|system|mimalloc; auto selects mimalloc above 24 GiB){}",
        if mi { "mimalloc" } else { "system heap" },
        match (mi, is_tuned) {
            (true, true) => "; tuned: 200 ms purge delay, commit-on-demand (LARP_MIMALLOC_TUNE=0 disables)",
            (true, false) => "; untuned (LARP_MIMALLOC_TUNE=0)",
            _ => "",
        }
    );
}

/// Current and peak commit bytes tracked by mimalloc, if mimalloc is active.
pub fn mimalloc_commit() -> Option<(u64, u64)> {
    if CHOICE.load(Relaxed) != MIMALLOC {
        return None;
    }
    let mut v = [0usize; 8];
    let [a, b, c, d, e, f, g, h] = &mut v;
    unsafe { mi_process_info(a, b, c, d, e, f, g, h) };
    Some((v[5] as u64, v[6] as u64))
}

/// Forces mimalloc to purge unused segments back to the OS if active.
pub fn trim() {
    if CHOICE.load(Relaxed) == MIMALLOC {
        unsafe { mi_collect(true) };
    }
}

#[inline]
fn fits_plain(align: usize, size: usize) -> bool {
    align <= 16 && align <= size
}

/// Global allocator wrapper selecting tuned mimalloc on >24 GiB systems and the
/// Windows system heap otherwise.
pub struct AdaptiveHeap;

unsafe impl GlobalAlloc for AdaptiveHeap {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if on() {
            unsafe {
                if fits_plain(layout.align(), layout.size()) {
                    libmimalloc_sys::mi_malloc(layout.size()).cast()
                } else {
                    libmimalloc_sys::mi_malloc_aligned(layout.size(), layout.align()).cast()
                }
            }
        } else {
            unsafe { System.alloc(layout) }
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if on() {
            unsafe {
                if fits_plain(layout.align(), layout.size()) {
                    libmimalloc_sys::mi_zalloc(layout.size()).cast()
                } else {
                    libmimalloc_sys::mi_zalloc_aligned(layout.size(), layout.align()).cast()
                }
            }
        } else {
            unsafe { System.alloc_zeroed(layout) }
        }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe {
            if on() && mi_is_in_heap_region(ptr.cast()) {
                libmimalloc_sys::mi_free(ptr.cast());
            } else {
                System.dealloc(ptr, layout);
            }
        }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        unsafe {
            if on() && mi_is_in_heap_region(ptr.cast()) {
                if fits_plain(layout.align(), new_size) {
                    libmimalloc_sys::mi_realloc(ptr.cast(), new_size).cast()
                } else {
                    libmimalloc_sys::mi_realloc_aligned(ptr.cast(), new_size, layout.align()).cast()
                }
            } else {
                System.realloc(ptr, layout, new_size)
            }
        }
    }
}

const fn wide<const N: usize>(name: &str) -> [u16; N] {
    let bytes = name.as_bytes();
    assert!(bytes.len() < N);
    let mut out = [0u16; N];
    let mut i = 0;
    while i < bytes.len() {
        out[i] = bytes[i] as u16;
        i += 1;
    }
    out
}

fn env<'a>(name: &[u16], buffer: &'a mut [u16]) -> &'a [u16] {
    let n = unsafe {
        windows_sys::Win32::System::Environment::GetEnvironmentVariableW(
            name.as_ptr(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
        )
    } as usize;
    if n < buffer.len() {
        &buffer[..n]
    } else {
        &[]
    }
}

fn unblanked(value: &[u16]) -> &[u16] {
    let blank = |c: &u16| *c == u16::from(b' ') || *c == u16::from(b'\t');
    let start = value.iter().position(|c| !blank(c)).unwrap_or(value.len());
    let end = value
        .iter()
        .rposition(|c| !blank(c))
        .map_or(start, |i| i + 1);
    &value[start..end]
}

fn same(value: &[u16], word: &str) -> bool {
    value.len() == word.len()
        && value
            .iter()
            .zip(word.bytes())
            .all(|(&c, w)| u8::try_from(c).is_ok_and(|c| c.eq_ignore_ascii_case(&w)))
}

fn mb(value: &[u16]) -> Option<u64> {
    let digits = unblanked(value);
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0u64, |n, &c| {
        let d = c.checked_sub(u16::from(b'0')).filter(|&d| d < 10)?;
        n.checked_mul(10)?.checked_add(u64::from(d))
    })
}

fn total_memory() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
        m.ullTotalPhys
    } else {
        0
    }
}

fn job_limit() -> Option<u64> {
    use windows_sys::Win32::System::JobObjects::{
        JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        QueryInformationJobObject,
    };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let asked = unsafe {
        QueryInformationJobObject(
            std::ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            std::ptr::null_mut(),
        )
    } != 0;
    if !asked {
        return None;
    }
    let flags = info.BasicLimitInformation.LimitFlags;
    let process = (flags & JOB_OBJECT_LIMIT_PROCESS_MEMORY != 0)
        .then_some(info.ProcessMemoryLimit as u64);
    let job = (flags & JOB_OBJECT_LIMIT_JOB_MEMORY != 0).then_some(info.JobMemoryLimit as u64);
    match (process, job) {
        (Some(p), Some(j)) => Some(p.min(j)),
        (p, j) => p.or(j),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16s(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn allocator_selection_respects_ram_emulation_and_job_limit() {
        assert!(!chooses_mimalloc(Asked::Auto, 16 << 30, None, None));
        assert!(!chooses_mimalloc(Asked::Auto, 24 << 30, None, None));
        assert!(chooses_mimalloc(Asked::Auto, 32 << 30, None, None));
        assert!(!chooses_mimalloc(Asked::Auto, 32 << 30, Some(16 << 30), None));
        assert!(!chooses_mimalloc(Asked::Auto, 64 << 30, None, Some(20 << 30)));
        assert!(chooses_mimalloc(Asked::Mimalloc, 16 << 30, None, None));
        assert!(!chooses_mimalloc(Asked::System, 64 << 30, None, None));
    }

    #[test]
    fn parses_allocator_and_tune_words_with_cmd_padding() {
        assert_eq!(asked(&u16s(" system ")), Asked::System);
        assert_eq!(asked(&u16s("0 ")), Asked::System);
        assert_eq!(asked(&u16s(" MIMALLOC ")), Asked::Mimalloc);
        assert_eq!(asked(&u16s("1")), Asked::Mimalloc);
        assert_eq!(asked(&u16s("auto")), Asked::Auto);
        assert_eq!(asked(&u16s("")), Asked::Auto);
        assert!(!tuned(&u16s("0 ")));
        assert!(tuned(&u16s("1")));
        assert!(tuned(&u16s("")));
    }
}
