//! Streaming-deadlock `int3` breakpoint recovery at `title+0x2279daa`.
//!
//! On 6-8 GB GPUs or heavy streaming spikes, the title's 3-frame streaming
//! deadlock check hits an `int3` trap at `+0x2279daa` (`0xCC`). When exact
//! surrounding instruction bytes match the known build, stepping `rip += 1`
//! lets the title continue instead of terminating. Controlled by
//! `LARP_FRAME_WATCH_RESUME` (enabled by default).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";
const STOP: usize = 0x2279daa;
const LIMIT: usize = 0x2279b74;
const THREE_FRAMES: [u8; 9] = [0x83, 0xf9, 3, 0x0f, 0x82, 0xc4, 1, 0, 0];
const EXIT: [u8; 12] = [
    0x3c, 1, 0x77, 5, 0xf6, 0xc3, 1, 0x74, 0x97, 0xcc, 0xeb, 0x94,
];

static IMAGE: AtomicUsize = AtomicUsize::new(0);
static RESUMED: AtomicU64 = AtomicU64::new(0);

/// Registers the mapped main title image for streaming-deadlock breakpoint
/// recovery when its build hash matches and `LARP_FRAME_WATCH_RESUME` is on.
pub fn register(base: usize, hash: &blake3::Hash) {
    let enabled = larp_core::switch::on_default_true("LARP_FRAME_WATCH_RESUME");
    let image = if enabled && hash.to_hex().starts_with(BUILD_1_0_2_1) {
        base
    } else {
        0
    };
    IMAGE.store(image, Ordering::Release);
}

pub fn forget(base: usize) {
    let _ = IMAGE.compare_exchange(base, 0, Ordering::AcqRel, Ordering::Acquire);
}

fn matches_at<const N: usize>(address: usize, expected: &[u8; N]) -> bool {
    let mut bytes = [0u8; N];
    let mut copied = 0;
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const _,
            bytes.as_mut_ptr().cast(),
            N,
            &mut copied,
        )
    };
    ok != 0 && copied == N && &bytes == expected
}

pub(crate) fn resume(address: usize, rip: &mut u64) -> bool {
    let base = IMAGE.load(Ordering::Acquire);
    if base == 0 || address.checked_sub(base) != Some(STOP) || *rip != address as u64 {
        return false;
    }
    if !matches_at(base + LIMIT, &THREE_FRAMES) || !matches_at(address - 9, &EXIT) {
        return false;
    }
    *rip += 1;
    let count = RESUMED.fetch_add(1, Ordering::Relaxed) + 1;
    if count == 1 || count.is_power_of_two() {
        tracing::warn!(
            count,
            "streaming deadlock trap at title+{STOP:#x} stepped over (LARP_FRAME_WATCH_RESUME=0 disables)"
        );
    }
    true
}
