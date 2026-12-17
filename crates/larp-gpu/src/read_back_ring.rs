//! Lock-free 128-slot persistently mapped readback ring (`LARP_READBACK_RING`).
//!
//! Serves small texture/buffer readbacks (`<= 512 B`) out of a single 64 KiB
//! `D3D12_HEAP_TYPE_READBACK` buffer using atomic bitmask slot allocation,
//! avoiding per-readback committed/placed resource creation and destruction.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_RANGE, ID3D12Resource};

use crate::host::Host;
use crate::hostmem::Pool;

pub(crate) const SLOT_BYTES: u64 = 512;
const SLOTS: usize = 128;
const RING_BYTES: u64 = SLOT_BYTES * SLOTS as u64;
const WORDS: usize = SLOTS / 64;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on_default_true("LARP_READBACK_RING"))
}

pub(crate) struct Ring {
    buffer: ID3D12Resource,
    data: *const u8,
    taken: [AtomicU64; WORDS],
}

// SAFETY: D3D12 readback buffers and their persistent CPU mapping are safe to
// read from disjoint slots synchronized by GPU fences and atomic slot ownership.
unsafe impl Send for Ring {}
unsafe impl Sync for Ring {}

impl Ring {
    pub(crate) fn over(buffer: ID3D12Resource) -> Option<Arc<Ring>> {
        let mut data = std::ptr::null_mut();
        // SAFETY: persistent map with empty CPU read range; individual slot
        // reads invalidate their own subrange before reading.
        unsafe { buffer.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut data)) }.ok()?;
        (!data.is_null()).then(|| {
            Arc::new(Ring {
                buffer,
                data: data.cast_const().cast(),
                taken: [const { AtomicU64::new(0) }; WORDS],
            })
        })
    }

    pub(crate) fn take(self: &Arc<Self>) -> Option<Slot> {
        for (word, bits) in self.taken.iter().enumerate() {
            let mut now = bits.load(Ordering::Relaxed);
            while now != u64::MAX {
                let bit = (!now).trailing_zeros();
                match bits.compare_exchange_weak(
                    now,
                    now | (1u64 << bit),
                    Ordering::Acquire,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        return Some(Slot {
                            ring: self.clone(),
                            index: word as u32 * 64 + bit,
                        });
                    }
                    Err(seen) => now = seen,
                }
            }
        }
        None
    }

    fn give(&self, index: u32) {
        self.taken[index as usize / 64].fetch_and(!(1u64 << (index % 64)), Ordering::Release);
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        // SAFETY: balances the persistent `Map` in `Ring::over`.
        unsafe {
            self.buffer
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }))
        };
    }
}

pub(crate) struct Slot {
    ring: Arc<Ring>,
    index: u32,
}

impl Slot {
    pub(crate) fn buffer(&self) -> &ID3D12Resource {
        &self.ring.buffer
    }

    pub(crate) fn offset(&self) -> u64 {
        u64::from(self.index) * SLOT_BYTES
    }

    /// Reads `len` bytes from this slot after GPU completion (handling D3D12
    /// cache invalidation for the slot's exact subrange).
    pub(crate) fn read_bytes(&self, len: usize) -> Option<Vec<u8>> {
        if len as u64 > SLOT_BYTES {
            return None;
        }
        let at = self.offset() as usize;
        let read = D3D12_RANGE { Begin: at, End: at + len };
        let written = D3D12_RANGE { Begin: 0, End: 0 };
        let mut data = std::ptr::null_mut();
        // SAFETY: slot is exclusively owned and GPU has completed writing into
        // `[at, at + len)`.
        unsafe {
            self.ring.buffer.Map(0, Some(&read), Some(&mut data)).ok()?;
            if data.is_null() {
                self.ring.buffer.Unmap(0, Some(&written));
                return None;
            }
            let bytes = std::slice::from_raw_parts(self.ring.data.add(at), len).to_vec();
            self.ring.buffer.Unmap(0, Some(&written));
            Some(bytes)
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.ring.give(self.index);
    }
}

static RING: OnceLock<Option<Arc<Ring>>> = OnceLock::new();
static SLOT_HITS: AtomicU64 = AtomicU64::new(0);
static RING_FULL: AtomicU64 = AtomicU64::new(0);

fn ring(host: &Host) -> Option<&'static Arc<Ring>> {
    RING.get_or_init(|| {
        let buffer = host.read_back_buffer(Pool::ReadBack, RING_BYTES)?;
        crate::host::name(&buffer, || "small texture readback ring".into());
        Ring::over(buffer)
    })
    .as_ref()
}

/// Allocates a readback destination of `size` bytes: a lock-free ring slot when
/// `size <= SLOT_BYTES` and the ring has room, else a standalone readback buffer.
pub(crate) fn destination(host: &Host, size: u64) -> Option<(ID3D12Resource, Option<Slot>)> {
    if on() && size <= SLOT_BYTES {
        match ring(host).map(Ring::take) {
            Some(Some(slot)) => {
                SLOT_HITS.fetch_add(1, Ordering::Relaxed);
                return Some((slot.buffer().clone(), Some(slot)));
            }
            Some(None) => {
                RING_FULL.fetch_add(1, Ordering::Relaxed);
            }
            None => {}
        }
    }
    host.read_back_buffer(Pool::ReadBack, size).map(|b| (b, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmask_allocator_hands_out_unique_slots_and_recycles_on_release() {
        let taken = [AtomicU64::new(0), AtomicU64::new(0)];
        let take_one = || -> Option<u32> {
            for (w, bits) in taken.iter().enumerate() {
                let mut now = bits.load(Ordering::Relaxed);
                while now != u64::MAX {
                    let bit = (!now).trailing_zeros();
                    if bits
                        .compare_exchange_weak(now, now | (1u64 << bit), Ordering::Acquire, Ordering::Relaxed)
                        .is_ok()
                    {
                        return Some(w as u32 * 64 + bit);
                    }
                    now = bits.load(Ordering::Relaxed);
                }
            }
            None
        };
        let mut all = Vec::new();
        for _ in 0..SLOTS {
            all.push(take_one().expect("slot available"));
        }
        assert!(take_one().is_none(), "ring full at 128 slots");
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), SLOTS);
        // Release slot 73 and confirm it is handed back next.
        taken[73 / 64].fetch_and(!(1u64 << (73 % 64)), Ordering::Release);
        assert_eq!(take_one(), Some(73));
    }
}
